// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::{ffi::c_void, mem::ManuallyDrop};
use std::{
    cell::UnsafeCell,
    sync::{Arc, Condvar, Mutex},
    thread::{self, ThreadId},
};

use windows::{
    Win32::{
        Foundation::{
            DECIMAL, DECIMAL_0, DECIMAL_0_0, DECIMAL_1, DISP_E_PARAMNOTFOUND, FILETIME,
            SysAllocStringLen, VARIANT_BOOL,
        },
        System::{
            Com::{
                BLOB, CY, CoGetContextToken, CoTaskMemAlloc, DISPPARAMS, EXCEPINFO, IDispatch,
                IStream, SAFEARRAY, SAFEARRAYBOUND, STGMEDIUM, STGMEDIUM_0,
                StructuredStorage::{
                    CABOOL, CAC, CACLSID, CADBL, CAFILETIME, CAFLT, CAH, CAI, CAL, CALPWSTR, CAUB,
                    CAUH, CAUI, CAUL, PROPVARIANT, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
                    PropVariantClear,
                },
                TYMED_FILE, TYMED_ISTREAM,
            },
            Ole::{
                ReleaseStgMedium, SafeArrayAccessData, SafeArrayCopy, SafeArrayCreate,
                SafeArrayCreateEx, SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetElemsize,
                SafeArrayGetIID, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayGetVartype,
                SafeArrayUnaccessData,
            },
            Variant::{
                VARENUM, VARIANT, VARIANT_0_0, VARIANT_0_0_0, VT_ARRAY, VT_BLOB, VT_BOOL, VT_BSTR,
                VT_BYREF, VT_CLSID, VT_CY, VT_DATE, VT_DECIMAL, VT_DISPATCH, VT_EMPTY, VT_ERROR,
                VT_FILETIME, VT_I1, VT_I2, VT_I4, VT_I8, VT_INT, VT_LPWSTR, VT_NULL, VT_R4, VT_R8,
                VT_TYPEMASK, VT_UI1, VT_UI2, VT_UI4, VT_UI8, VT_UINT, VT_UNKNOWN, VT_VARIANT,
                VT_VECTOR, VariantClear, VariantCopy, VariantInit,
            },
        },
    },
    core::{BSTR, GUID, IUnknown, Interface, PWSTR},
};

use crate::result;

const E_INVALIDARG: windows_core::HRESULT = windows_core::HRESULT(0x80070057u32 as i32);
const E_OUTOFMEMORY: windows_core::HRESULT = windows_core::HRESULT(0x8007000Eu32 as i32);
const MAX_SAFEARRAY_RANK: usize = 8;
const MAX_VARIANT_INSPECT_DEPTH: usize = 16;
const MAX_SAFEARRAY_INLINE_SCAN_ELEMENTS: usize = 4096;

const _: () = {
    assert!(size_of::<DECIMAL>() == 16);
    assert!(align_of::<DECIMAL>() == 8);
    assert!(std::mem::offset_of!(DECIMAL, wReserved) == 0);
    assert!(std::mem::offset_of!(DECIMAL, Anonymous1) == 2);
    assert!(std::mem::offset_of!(DECIMAL_0_0, sign) == 1);
    assert!(std::mem::offset_of!(DECIMAL, Hi32) == 4);
    assert!(std::mem::offset_of!(DECIMAL, Anonymous2) == 8);
};

fn invalid_argument(message: impl AsRef<str>) -> result::Error {
    result::Error::WindowsError(windows_core::Error::new(E_INVALIDARG, message.as_ref()))
}

fn out_of_memory(message: &'static str) -> result::Error {
    result::Error::WindowsError(windows_core::Error::new(E_OUTOFMEMORY, message))
}

fn windows_error(error: windows_core::Error) -> result::Error {
    result::Error::WindowsError(error)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariantType {
    Empty,
    Null,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    Int,
    UInt,
    F32,
    F64,
    Date,
    Currency,
    Decimal,
    Error,
    Bool,
    Bstr,
    Unknown,
    Dispatch,
    SafeArray(SafeArrayElementType),
}

impl VariantType {
    pub const fn vartype(self) -> u16 {
        match self {
            Self::Empty => VT_EMPTY.0,
            Self::Null => VT_NULL.0,
            Self::I8 => VT_I1.0,
            Self::U8 => VT_UI1.0,
            Self::I16 => VT_I2.0,
            Self::U16 => VT_UI2.0,
            Self::I32 => VT_I4.0,
            Self::U32 => VT_UI4.0,
            Self::I64 => VT_I8.0,
            Self::U64 => VT_UI8.0,
            Self::Int => VT_INT.0,
            Self::UInt => VT_UINT.0,
            Self::F32 => VT_R4.0,
            Self::F64 => VT_R8.0,
            Self::Date => VT_DATE.0,
            Self::Currency => VT_CY.0,
            Self::Decimal => VT_DECIMAL.0,
            Self::Error => VT_ERROR.0,
            Self::Bool => VT_BOOL.0,
            Self::Bstr => VT_BSTR.0,
            Self::Unknown => VT_UNKNOWN.0,
            Self::Dispatch => VT_DISPATCH.0,
            Self::SafeArray(element) => VT_ARRAY.0 | element.vartype(),
        }
    }
}

pub enum VariantData {
    Empty,
    Null,
    I8(i8),
    U8(u8),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    Int(i32),
    UInt(u32),
    F32(f32),
    F64(f64),
    Date(f64),
    Currency(i64),
    Decimal {
        scale: u8,
        sign: bool,
        hi32: u32,
        lo64: u64,
    },
    Error(i32),
    Bool(bool),
    Bstr(String),
    Unknown(Option<IUnknown>),
    Dispatch(Option<IUnknown>),
    SafeArray(SafeArrayValue),
}

impl std::fmt::Debug for VariantData {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => formatter.write_str("Empty"),
            Self::Null => formatter.write_str("Null"),
            Self::I8(value) => formatter.debug_tuple("I8").field(value).finish(),
            Self::U8(value) => formatter.debug_tuple("U8").field(value).finish(),
            Self::I16(value) => formatter.debug_tuple("I16").field(value).finish(),
            Self::U16(value) => formatter.debug_tuple("U16").field(value).finish(),
            Self::I32(value) => formatter.debug_tuple("I32").field(value).finish(),
            Self::U32(value) => formatter.debug_tuple("U32").field(value).finish(),
            Self::I64(value) => formatter.debug_tuple("I64").field(value).finish(),
            Self::U64(value) => formatter.debug_tuple("U64").field(value).finish(),
            Self::Int(value) => formatter.debug_tuple("Int").field(value).finish(),
            Self::UInt(value) => formatter.debug_tuple("UInt").field(value).finish(),
            Self::F32(value) => formatter.debug_tuple("F32").field(value).finish(),
            Self::F64(value) => formatter.debug_tuple("F64").field(value).finish(),
            Self::Date(value) => formatter.debug_tuple("Date").field(value).finish(),
            Self::Currency(value) => formatter.debug_tuple("Currency").field(value).finish(),
            Self::Decimal {
                scale,
                sign,
                hi32,
                lo64,
            } => formatter
                .debug_struct("Decimal")
                .field("scale", scale)
                .field("sign", sign)
                .field("hi32", hi32)
                .field("lo64", lo64)
                .finish(),
            Self::Error(value) => formatter.debug_tuple("Error").field(value).finish(),
            Self::Bool(value) => formatter.debug_tuple("Bool").field(value).finish(),
            Self::Bstr(value) => formatter.debug_tuple("Bstr").field(value).finish(),
            Self::Unknown(value) => formatter
                .debug_tuple("Unknown")
                .field(&value.is_some())
                .finish(),
            Self::Dispatch(value) => formatter
                .debug_tuple("Dispatch")
                .field(&value.is_some())
                .finish(),
            Self::SafeArray(value) => formatter.debug_tuple("SafeArray").field(value).finish(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReentrantLockError {
    Poisoned,
    ActiveNativeCall,
    DepthOverflow,
    NativeCallDepthOverflow,
}

struct ReentrantLockState {
    owner: Option<ThreadId>,
    depth: usize,
    native_call_depth: usize,
    #[cfg(test)]
    waiters: usize,
}

/// Reentrant per-thread lock serializing OLEAUT32's non-thread-safe operations
/// (`VariantCopy`, `SafeArrayAccessData`, `SafeArrayCopy`) across threads while
/// permitting same-thread reentrant reads from synchronous COM callbacks.
///
/// While an owning thread holds an active native COM invocation lock
/// (`native_call_depth > 0`), cross-thread attempts fail closed immediately
/// instead of blocking, preventing cross-thread callback deadlocks.
struct ReentrantThreadLock {
    kind: &'static str,
    state: Mutex<ReentrantLockState>,
    available: Condvar,
}

impl ReentrantThreadLock {
    fn new(kind: &'static str) -> Self {
        Self {
            kind,
            state: Mutex::new(ReentrantLockState {
                owner: None,
                depth: 0,
                native_call_depth: 0,
                #[cfg(test)]
                waiters: 0,
            }),
            available: Condvar::new(),
        }
    }

    #[cfg(test)]
    fn waiter_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .waiters
    }

    fn map_lock_error(&self, error: ReentrantLockError) -> result::Error {
        match error {
            ReentrantLockError::Poisoned => {
                invalid_argument(format!("{} access lock is poisoned", self.kind))
            }
            ReentrantLockError::ActiveNativeCall => invalid_argument(format!(
                "{} is currently locked by an active native COM call on another thread",
                self.kind
            )),
            ReentrantLockError::DepthOverflow => {
                invalid_argument(format!("{} reentrant lock depth overflow", self.kind))
            }
            ReentrantLockError::NativeCallDepthOverflow => {
                invalid_argument(format!("{} native call lock depth overflow", self.kind))
            }
        }
    }

    fn lock(&self) -> result::Result<ReentrantThreadGuard<'_>> {
        self.acquire_raw(false)
            .map_err(|error| self.map_lock_error(error))
    }

    fn lock_for_native_call(&self) -> result::Result<ReentrantThreadGuard<'_>> {
        self.acquire_raw(true)
            .map_err(|error| self.map_lock_error(error))
    }

    /// Pure-Rust lock acquisition that never constructs a `windows_core::Error`
    /// (never invokes `RoOriginateErrorW`/`GetErrorInfo`) and always drops the
    /// internal mutex guard before returning an error or notifying waiters.
    fn acquire_raw(
        &self,
        for_native_call: bool,
    ) -> std::result::Result<ReentrantThreadGuard<'_>, ReentrantLockError> {
        let current = thread::current().id();
        let mut guard = self
            .state
            .lock()
            .map_err(|_| ReentrantLockError::Poisoned)?;
        while let Some(owner) = guard.owner {
            if owner == current {
                break;
            }
            if guard.native_call_depth > 0 {
                drop(guard);
                return Err(ReentrantLockError::ActiveNativeCall);
            }
            #[cfg(test)]
            {
                guard.waiters += 1;
            }
            let wait_result = self.available.wait(guard);
            #[cfg(test)]
            {
                guard = match wait_result {
                    Ok(mut next) => {
                        next.waiters -= 1;
                        next
                    }
                    Err(_) => return Err(ReentrantLockError::Poisoned),
                };
            }
            #[cfg(not(test))]
            {
                guard = wait_result.map_err(|_| ReentrantLockError::Poisoned)?;
            }
        }
        let Some(next_depth) = guard.depth.checked_add(1) else {
            drop(guard);
            return Err(ReentrantLockError::DepthOverflow);
        };
        let mut escalated_to_native_call = false;
        if for_native_call {
            let prev_native_depth = guard.native_call_depth;
            let Some(next_native_depth) = guard.native_call_depth.checked_add(1) else {
                drop(guard);
                return Err(ReentrantLockError::NativeCallDepthOverflow);
            };
            guard.native_call_depth = next_native_depth;
            escalated_to_native_call = prev_native_depth == 0;
        }
        guard.owner = Some(current);
        guard.depth = next_depth;
        drop(guard);
        if escalated_to_native_call {
            self.available.notify_all();
        }
        Ok(ReentrantThreadGuard {
            lock: self,
            native_call: for_native_call,
        })
    }
}

struct ReentrantThreadGuard<'a> {
    lock: &'a ReentrantThreadLock,
    native_call: bool,
}

impl Drop for ReentrantThreadGuard<'_> {
    fn drop(&mut self) {
        let should_notify = {
            let mut guard = self
                .lock
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.depth = guard.depth.saturating_sub(1);
            if self.native_call {
                guard.native_call_depth = guard.native_call_depth.saturating_sub(1);
            }
            if guard.depth == 0 {
                guard.owner = None;
                true
            } else {
                false
            }
        };
        if should_notify {
            self.lock.available.notify_all();
        }
    }
}

struct VariantInner {
    // windows-rs VARIANT::drop calls VariantClear, including on failed out calls.
    raw: UnsafeCell<VARIANT>,
    access_lock: ReentrantThreadLock,
}

pub(crate) struct VariantNativeGuard<'a> {
    _guard: ReentrantThreadGuard<'a>,
    raw: *const VARIANT,
}

impl VariantNativeGuard<'_> {
    pub(crate) fn as_raw(&self) -> *const VARIANT {
        self.raw
    }
}

#[derive(Clone)]
pub struct VariantValue {
    inner: Arc<VariantInner>,
}

impl std::fmt::Debug for VariantValue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VariantValue")
            .field("vartype", &self.vartype())
            .finish()
    }
}

impl VariantValue {
    fn from_initialized(raw: VARIANT) -> Self {
        Self {
            inner: Arc::new(VariantInner {
                raw: UnsafeCell::new(raw),
                access_lock: ReentrantThreadLock::new("VARIANT"),
            }),
        }
    }

    pub(crate) unsafe fn from_owned_raw(raw: VARIANT) -> result::Result<Self> {
        validate_raw_variant(&raw)?;
        Ok(Self::from_initialized(raw))
    }

    unsafe fn record(&self) -> &VARIANT_0_0 {
        unsafe {
            &*((&(*self.raw()).Anonymous.Anonymous as *const ManuallyDrop<VARIANT_0_0>)
                .cast::<VARIANT_0_0>())
        }
    }

    unsafe fn record_mut(&self) -> &mut VARIANT_0_0 {
        unsafe {
            &mut *((&mut (*self.raw_mut()).Anonymous.Anonymous as *mut ManuallyDrop<VARIANT_0_0>)
                .cast::<VARIANT_0_0>())
        }
    }

    unsafe fn payload(&self) -> &VARIANT_0_0_0 {
        unsafe { &self.record().Anonymous }
    }

    unsafe fn payload_mut(&self) -> &mut VARIANT_0_0_0 {
        unsafe { &mut self.record_mut().Anonymous }
    }

    pub fn empty() -> Self {
        Self::from_initialized(unsafe { VariantInit() })
    }

    pub fn null() -> Self {
        let value = Self::empty();
        unsafe { value.set_vartype(VT_NULL) };
        value
    }

    pub fn from_i8(value: i8) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_I1);
            result.payload_mut().cVal = value;
        }
        result
    }

    pub fn from_u8(value: u8) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_UI1);
            result.payload_mut().bVal = value;
        }
        result
    }

    pub fn from_i16(value: i16) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_I2);
            result.payload_mut().iVal = value;
        }
        result
    }

    pub fn from_u16(value: u16) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_UI2);
            result.payload_mut().uiVal = value;
        }
        result
    }

    pub fn from_i32(value: i32) -> Self {
        Self::from_i32_with_type(value, VT_I4)
    }

    pub fn from_int(value: i32) -> Self {
        Self::from_i32_with_type(value, VT_INT)
    }

    fn from_i32_with_type(value: i32, vartype: VARENUM) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(vartype);
            if vartype == VT_INT {
                result.payload_mut().intVal = value;
            } else {
                result.payload_mut().lVal = value;
            }
        }
        result
    }

    pub fn from_u32(value: u32) -> Self {
        Self::from_u32_with_type(value, VT_UI4)
    }

    pub fn from_uint(value: u32) -> Self {
        Self::from_u32_with_type(value, VT_UINT)
    }

    fn from_u32_with_type(value: u32, vartype: VARENUM) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(vartype);
            if vartype == VT_UINT {
                result.payload_mut().uintVal = value;
            } else {
                result.payload_mut().ulVal = value;
            }
        }
        result
    }

    pub fn from_i64(value: i64) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_I8);
            result.payload_mut().llVal = value;
        }
        result
    }

    pub fn from_u64(value: u64) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_UI8);
            result.payload_mut().ullVal = value;
        }
        result
    }

    pub fn from_f32(value: f32) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_R4);
            result.payload_mut().fltVal = value;
        }
        result
    }

    pub fn from_f64(value: f64) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_R8);
            result.payload_mut().dblVal = value;
        }
        result
    }

    /// OLE Automation days relative to 1899-12-30, with no time-zone conversion.
    pub fn date(value: f64) -> result::Result<Self> {
        validate_date(value)?;
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_DATE);
            result.payload_mut().date = value;
        }
        Ok(result)
    }

    /// Signed count of ten-thousandths, not whole currency units.
    pub fn currency(value: i64) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_CY);
            result.payload_mut().cyVal = CY { int64: value };
        }
        result
    }

    pub fn decimal(scale: u8, sign: bool, hi32: u32, lo64: u64) -> result::Result<Self> {
        let fields = DECIMAL_0_0 {
            scale,
            sign: if sign { 0x80 } else { 0 },
        };
        validate_decimal(fields)?;
        let result = Self::empty();
        // Unlike normal payloads, DECIMAL overlays the entire VARIANT header.
        unsafe {
            (*result.raw_mut()).Anonymous.decVal = DECIMAL {
                wReserved: VT_DECIMAL.0,
                Anonymous1: DECIMAL_0 { Anonymous: fields },
                Hi32: hi32,
                Anonymous2: DECIMAL_1 { Lo64: lo64 },
            };
        }
        Ok(result)
    }

    pub fn error(scode: i32) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_ERROR);
            result.payload_mut().scode = scode;
        }
        result
    }

    pub fn missing() -> Self {
        Self::error(DISP_E_PARAMNOTFOUND.0)
    }

    pub fn from_bool(value: bool) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_BOOL);
            result.payload_mut().boolVal = VARIANT_BOOL(if value { -1 } else { 0 });
        }
        result
    }

    pub fn from_bstr(value: &str) -> result::Result<Self> {
        let utf16 = value.encode_utf16().collect::<Vec<_>>();
        let bstr = unsafe { SysAllocStringLen(Some(&utf16)) };
        if bstr.is_empty() && !utf16.is_empty() {
            return Err(out_of_memory("SysAllocStringLen failed for VARIANT"));
        }
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_BSTR);
            result.payload_mut().bstrVal = ManuallyDrop::new(bstr);
        }
        Ok(result)
    }

    pub fn from_unknown(value: Option<&IUnknown>) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_UNKNOWN);
            result.payload_mut().punkVal = ManuallyDrop::new(value.cloned());
        }
        result
    }

    pub fn from_dispatch(value: Option<&IUnknown>) -> result::Result<Self> {
        let dispatch = value
            .map(|value| value.cast::<IDispatch>().map_err(windows_error))
            .transpose()?;
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_DISPATCH);
            result.payload_mut().pdispVal = ManuallyDrop::new(dispatch);
        }
        Ok(result)
    }

    pub fn from_safe_array(value: &SafeArrayValue) -> result::Result<Self> {
        let native = value.lock_read()?;
        let copy = unsafe { SafeArrayCopy(native.as_raw()) }.map_err(windows_error)?;
        let result = Self::empty();
        unsafe {
            result.set_vartype(VARENUM(VT_ARRAY.0 | value.element_type().vartype()));
            result.payload_mut().parray = copy;
        }
        Ok(result)
    }

    pub fn variant_type(&self) -> result::Result<VariantType> {
        validated_variant_type(unsafe { &*self.raw() })
    }

    pub fn vartype(&self) -> u16 {
        unsafe { self.record().vt.0 }
    }

    /// Bounded zero-callback ABI-only check indicating whether this `VARIANT`
    /// may hold COM interface pointers. Never invokes `AddRef`,
    /// `QueryInterface`, `Release`, `VariantCopy`, `SafeArrayAccessData`,
    /// `SafeArrayLock`, or `RoOriginateErrorW`/`GetErrorInfo`.
    ///
    /// Fails closed (`true`) if the internal access lock cannot be acquired,
    /// if the `VARTYPE` or `SAFEARRAY` header is unsupported, or if nested
    /// `SAFEARRAY` inspection exceeds inline depth/element bounds.
    pub fn may_hold_com_interfaces(&self) -> bool {
        let Ok(_access) = self.inner.access_lock.acquire_raw(false) else {
            return true;
        };
        raw_variant_may_hold_com_interfaces_bounded(unsafe { &*self.raw() }, 0)
    }

    pub fn data(&self) -> result::Result<VariantData> {
        let _access = self.inner.access_lock.lock()?;
        let typ = self.variant_type()?;
        let payload = unsafe { self.payload() };
        Ok(match typ {
            VariantType::Empty => VariantData::Empty,
            VariantType::Null => VariantData::Null,
            VariantType::I8 => VariantData::I8(unsafe { payload.cVal }),
            VariantType::U8 => VariantData::U8(unsafe { payload.bVal }),
            VariantType::I16 => VariantData::I16(unsafe { payload.iVal }),
            VariantType::U16 => VariantData::U16(unsafe { payload.uiVal }),
            VariantType::I32 => VariantData::I32(unsafe { payload.lVal }),
            VariantType::U32 => VariantData::U32(unsafe { payload.ulVal }),
            VariantType::I64 => VariantData::I64(unsafe { payload.llVal }),
            VariantType::U64 => VariantData::U64(unsafe { payload.ullVal }),
            VariantType::Int => VariantData::Int(unsafe { payload.intVal }),
            VariantType::UInt => VariantData::UInt(unsafe { payload.uintVal }),
            VariantType::F32 => VariantData::F32(unsafe { payload.fltVal }),
            VariantType::F64 => VariantData::F64(unsafe { payload.dblVal }),
            VariantType::Date => VariantData::Date(unsafe { payload.date }),
            VariantType::Currency => VariantData::Currency(unsafe { payload.cyVal.int64 }),
            VariantType::Error => VariantData::Error(unsafe { payload.scode }),
            VariantType::Decimal => {
                let decimal = unsafe { (*self.raw()).Anonymous.decVal };
                let fields = unsafe { decimal.Anonymous1.Anonymous };
                VariantData::Decimal {
                    scale: fields.scale,
                    sign: fields.sign == 0x80,
                    hi32: decimal.Hi32,
                    lo64: unsafe { decimal.Anonymous2.Lo64 },
                }
            }
            VariantType::Bool => {
                let value = unsafe { payload.boolVal.0 };
                if !matches!(value, 0 | -1) {
                    return Err(invalid_argument(format!(
                        "VARIANT VT_BOOL payload must be 0 or -1, received {value}"
                    )));
                }
                VariantData::Bool(value == -1)
            }
            VariantType::Bstr => {
                let value = unsafe { &payload.bstrVal };
                VariantData::Bstr(value.to_string())
            }
            VariantType::Unknown => {
                let value = unsafe { &payload.punkVal };
                VariantData::Unknown(value.as_ref().cloned())
            }
            VariantType::Dispatch => {
                let value = unsafe { &payload.pdispVal };
                VariantData::Dispatch(
                    value
                        .as_ref()
                        .map(|value| value.cast::<IUnknown>().map_err(windows_error))
                        .transpose()?,
                )
            }
            VariantType::SafeArray(element) => {
                let array = unsafe { payload.parray };
                let copy = unsafe { SafeArrayCopy(array) }.map_err(windows_error)?;
                VariantData::SafeArray(unsafe {
                    SafeArrayValue::from_owned_raw(copy, Some(element), None)?
                })
            }
        })
    }

    pub(crate) fn validate_supported(&self) -> result::Result<()> {
        self.variant_type().map(|_| ())
    }

    pub(crate) fn copy_raw(&self) -> result::Result<VARIANT> {
        let _access = self.inner.access_lock.lock()?;
        self.validate_supported()?;
        let mut copy = unsafe { VariantInit() };
        if let Err(error) = unsafe { VariantCopy(&mut copy, self.raw()) } {
            let _ = unsafe { VariantClear(&mut copy) };
            return Err(windows_error(error));
        }
        Ok(copy)
    }

    pub(crate) fn lock_native(&self) -> result::Result<VariantNativeGuard<'_>> {
        let guard = self.inner.access_lock.lock_for_native_call()?;
        Ok(VariantNativeGuard {
            _guard: guard,
            raw: self.raw(),
        })
    }

    pub(crate) fn identity(&self) -> usize {
        self.raw() as usize
    }

    pub(crate) fn raw(&self) -> *const VARIANT {
        self.inner.raw.get()
    }

    pub(crate) fn raw_mut(&self) -> *mut VARIANT {
        self.inner.raw.get()
    }

    unsafe fn set_vartype(&self, vartype: VARENUM) {
        unsafe { self.record_mut().vt = vartype };
    }
}

pub(crate) struct VariantCopyValue {
    raw: VARIANT,
}

impl VariantCopyValue {
    pub(crate) fn new(value: &VariantValue) -> result::Result<Self> {
        Ok(Self {
            raw: value.copy_raw()?,
        })
    }

    pub(crate) fn as_ref(&self) -> &VARIANT {
        &self.raw
    }

    pub(crate) fn into_raw(self) -> VARIANT {
        let this = ManuallyDrop::new(self);
        unsafe { std::ptr::read(&this.raw) }
    }
}

impl Drop for VariantCopyValue {
    fn drop(&mut self) {
        let _ = unsafe { VariantClear(&mut self.raw) };
    }
}

pub(crate) struct VariantArrayCopyValue {
    raw: Box<[VARIANT]>,
}

impl VariantArrayCopyValue {
    pub(crate) fn new(values: &[VariantValue]) -> result::Result<Self> {
        let mut raw: Vec<VARIANT> = Vec::with_capacity(values.len());
        for value in values {
            match value.copy_raw() {
                Ok(value) => raw.push(value),
                Err(error) => {
                    for value in &mut raw {
                        let _ = unsafe { VariantClear(value) };
                    }
                    return Err(error);
                }
            }
        }
        Ok(Self {
            raw: raw.into_boxed_slice(),
        })
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut VARIANT {
        self.raw.as_mut_ptr()
    }

    pub(crate) fn len(&self) -> usize {
        self.raw.len()
    }
}

impl Drop for VariantArrayCopyValue {
    fn drop(&mut self) {
        for value in &mut self.raw {
            let _ = unsafe { VariantClear(value) };
        }
    }
}

pub(crate) fn variant_size() -> usize {
    std::mem::size_of::<VARIANT>()
}

pub(crate) fn variant_alignment() -> usize {
    std::mem::align_of::<VARIANT>()
}

pub(crate) unsafe fn initialize_variant_slot(slot: *mut std::ffi::c_void) {
    unsafe { slot.cast::<VARIANT>().write(VariantInit()) };
}

pub(crate) unsafe fn clear_variant_slot(slot: *mut std::ffi::c_void) {
    let _ = unsafe { VariantClear(slot.cast::<VARIANT>()) };
}

pub(crate) unsafe fn validate_variant_slot(slot: *const std::ffi::c_void) -> result::Result<()> {
    unsafe { validate_raw_variant(&*slot.cast::<VARIANT>()) }
}

pub(crate) unsafe fn take_variant_slot(
    slot: *mut std::ffi::c_void,
) -> result::Result<VariantValue> {
    let raw = unsafe { slot.cast::<VARIANT>().read() };
    unsafe { slot.cast::<VARIANT>().write(VariantInit()) };
    unsafe { VariantValue::from_owned_raw(raw) }
}

pub(crate) unsafe fn copy_variant_slot(
    slot: *const std::ffi::c_void,
) -> result::Result<VariantValue> {
    if slot.is_null() {
        return Err(invalid_argument("VARIANT pointer cannot be null"));
    }
    unsafe { validate_variant_slot(slot)? };
    let mut copy = unsafe { VariantInit() };
    if let Err(error) = unsafe { VariantCopy(&mut copy, slot.cast::<VARIANT>()) } {
        let _ = unsafe { VariantClear(&mut copy) };
        return Err(windows_error(error));
    }
    unsafe { VariantValue::from_owned_raw(copy) }
}

fn validate_raw_variant(raw: &VARIANT) -> result::Result<()> {
    validated_variant_type(raw).map(|_| ())
}

fn validate_date(value: f64) -> result::Result<()> {
    // Years 100..=9999. The fractional part of a negative DATE is time of day.
    if !(value > -657435.0 && value < 2958466.0) {
        return Err(invalid_argument(
            "DATE must be finite and in years 100 through 9999",
        ));
    }
    Ok(())
}

fn validate_decimal(fields: DECIMAL_0_0) -> result::Result<()> {
    if fields.scale > 28 || !matches!(fields.sign, 0 | 0x80) {
        return Err(invalid_argument(
            "DECIMAL requires scale 0..=28 and sign 0 or 0x80",
        ));
    }
    Ok(())
}

fn validated_variant_type(raw: &VARIANT) -> result::Result<VariantType> {
    let record = unsafe {
        &*((&raw.Anonymous.Anonymous as *const ManuallyDrop<VARIANT_0_0>).cast::<VARIANT_0_0>())
    };
    let typ = variant_type(record.vt.0)?;
    match typ {
        VariantType::Date => validate_date(unsafe { record.Anonymous.date })?,
        VariantType::Decimal => {
            validate_decimal(unsafe { raw.Anonymous.decVal.Anonymous1.Anonymous })?
        }
        _ => {}
    }
    Ok(typ)
}

struct DispatchParamsInner {
    raw: UnsafeCell<DISPPARAMS>,
    arguments: Box<[VARIANT]>,
    named_dispids: Box<[i32]>,
    access_lock: ReentrantThreadLock,
}

pub(crate) struct DispatchParamsNativeGuard<'a> {
    _guard: ReentrantThreadGuard<'a>,
    raw: *mut DISPPARAMS,
}

impl DispatchParamsNativeGuard<'_> {
    pub(crate) fn as_raw(&self) -> *mut DISPPARAMS {
        self.raw
    }
}

impl Drop for DispatchParamsInner {
    fn drop(&mut self) {
        for argument in &mut self.arguments {
            let _ = unsafe { VariantClear(argument) };
        }
    }
}

#[derive(Clone)]
pub struct DispatchParamsValue {
    inner: Arc<DispatchParamsInner>,
}

impl std::fmt::Debug for DispatchParamsValue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DispatchParamsValue")
            .field("argument_count", &self.argument_count())
            .field("named_dispids", &self.named_dispids())
            .finish()
    }
}

impl DispatchParamsValue {
    pub fn new(arguments: &[VariantValue], named_dispids: &[i32]) -> result::Result<Self> {
        if named_dispids.len() > arguments.len() {
            return Err(invalid_argument(format!(
                "DISPPARAMS named DISPID count {} exceeds argument count {}",
                named_dispids.len(),
                arguments.len()
            )));
        }
        for argument in arguments {
            argument.validate_supported()?;
        }
        let argument_count = u32::try_from(arguments.len())
            .map_err(|_| invalid_argument("DISPPARAMS argument count exceeds UINT"))?;
        let named_count = u32::try_from(named_dispids.len())
            .map_err(|_| invalid_argument("DISPPARAMS named DISPID count exceeds UINT"))?;

        let mut native_arguments = Vec::with_capacity(arguments.len());
        for argument in arguments.iter().rev() {
            match argument.copy_raw() {
                Ok(argument) => native_arguments.push(argument),
                Err(error) => {
                    for argument in &mut native_arguments {
                        let _ = unsafe { VariantClear(argument) };
                    }
                    return Err(error);
                }
            }
        }
        let mut native_arguments = native_arguments.into_boxed_slice();
        let mut native_named_dispids = named_dispids
            .iter()
            .rev()
            .copied()
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let raw = DISPPARAMS {
            rgvarg: if native_arguments.is_empty() {
                std::ptr::null_mut()
            } else {
                native_arguments.as_mut_ptr()
            },
            rgdispidNamedArgs: if native_named_dispids.is_empty() {
                std::ptr::null_mut()
            } else {
                native_named_dispids.as_mut_ptr()
            },
            cArgs: argument_count,
            cNamedArgs: named_count,
        };
        Ok(Self {
            inner: Arc::new(DispatchParamsInner {
                raw: UnsafeCell::new(raw),
                arguments: native_arguments,
                named_dispids: native_named_dispids,
                access_lock: ReentrantThreadLock::new("DISPPARAMS"),
            }),
        })
    }

    pub fn argument_count(&self) -> usize {
        self.inner.arguments.len()
    }

    /// Bounded zero-callback ABI-only inspection (O(n) in top-level argument
    /// count, with bounded pure-ABI inspection of nested `SAFEARRAY`s)
    /// indicating whether any contained argument may hold a COM interface
    /// pointer. Never invokes COM methods or `RoOriginateErrorW`/`GetErrorInfo`.
    ///
    /// Fails closed (`true`) if the internal access lock cannot be acquired.
    pub fn may_hold_com_interfaces(&self) -> bool {
        let Ok(_access) = self.inner.access_lock.acquire_raw(false) else {
            return true;
        };
        self.inner
            .arguments
            .iter()
            .any(|raw| raw_variant_may_hold_com_interfaces_bounded(raw, 0))
    }

    #[doc(hidden)]
    pub fn arguments(&self) -> result::Result<Vec<VariantValue>> {
        let _access = self.inner.access_lock.lock()?;
        self.inner
            .arguments
            .iter()
            .rev()
            .map(|argument| {
                let copy = VariantValue::empty();
                unsafe { VariantCopy(copy.raw_mut(), argument) }.map_err(windows_error)?;
                copy.validate_supported()?;
                Ok(copy)
            })
            .collect()
    }

    pub fn named_dispids(&self) -> Vec<i32> {
        self.inner.named_dispids.iter().rev().copied().collect()
    }

    pub(crate) fn lock_native(&self) -> result::Result<DispatchParamsNativeGuard<'_>> {
        let guard = self.inner.access_lock.lock_for_native_call()?;
        Ok(DispatchParamsNativeGuard {
            _guard: guard,
            raw: self.raw_mut(),
        })
    }

    pub(crate) fn identity(&self) -> usize {
        self.raw_mut() as usize
    }

    pub(crate) fn raw_mut(&self) -> *mut DISPPARAMS {
        self.inner.raw.get()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExcepInfoValue {
    code: u16,
    source: Option<String>,
    description: Option<String>,
    help_file: Option<String>,
    help_context: u32,
    scode: i32,
}

impl ExcepInfoValue {
    pub fn code(&self) -> u16 {
        self.code
    }

    pub fn source(&self) -> Option<&str> {
        self.source.as_deref()
    }

    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    pub fn help_file(&self) -> Option<&str> {
        self.help_file.as_deref()
    }

    pub fn help_context(&self) -> u32 {
        self.help_context
    }

    pub fn scode(&self) -> i32 {
        self.scode
    }

    pub(crate) fn is_meaningful(&self) -> bool {
        self.code != 0
            || self.source.is_some()
            || self.description.is_some()
            || self.help_file.is_some()
            || self.help_context != 0
            || self.scode != 0
    }
}

pub(crate) struct ExcepInfoOutput {
    raw: EXCEPINFO,
    deferred_invoked: bool,
}

impl ExcepInfoOutput {
    pub(crate) fn new() -> Self {
        Self {
            raw: EXCEPINFO::default(),
            deferred_invoked: false,
        }
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut EXCEPINFO {
        &mut self.raw
    }

    fn invoke_deferred(&mut self) -> result::Result<()> {
        let Some(deferred) = self.raw.pfnDeferredFillIn.take() else {
            return Ok(());
        };
        if self.deferred_invoked {
            return Err(invalid_argument(
                "EXCEPINFO deferred fill callback was installed more than once",
            ));
        }
        self.deferred_invoked = true;
        let hr = unsafe { deferred(&mut self.raw) };
        if self.raw.pfnDeferredFillIn.take().is_some() {
            return Err(invalid_argument(
                "EXCEPINFO deferred fill callback installed another callback",
            ));
        }
        hr.ok().map_err(windows_error)
    }

    pub(crate) fn into_value(mut self) -> result::Result<ExcepInfoValue> {
        self.invoke_deferred()?;
        if self.raw.wReserved != 0 || !self.raw.pvReserved.is_null() {
            return Err(invalid_argument(
                "EXCEPINFO reserved fields must be zero/null",
            ));
        }
        let source = take_excep_bstr(&mut self.raw.bstrSource)?;
        let description = take_excep_bstr(&mut self.raw.bstrDescription)?;
        let help_file = take_excep_bstr(&mut self.raw.bstrHelpFile)?;
        Ok(ExcepInfoValue {
            code: self.raw.wCode,
            source,
            description,
            help_file,
            help_context: self.raw.dwHelpContext,
            scode: self.raw.scode,
        })
    }
}

impl Drop for ExcepInfoOutput {
    fn drop(&mut self) {
        drop_excep_bstr(&mut self.raw.bstrSource);
        drop_excep_bstr(&mut self.raw.bstrDescription);
        drop_excep_bstr(&mut self.raw.bstrHelpFile);
        self.raw.pfnDeferredFillIn = None;
    }
}

fn take_excep_bstr(value: &mut ManuallyDrop<BSTR>) -> result::Result<Option<String>> {
    let owned = unsafe { ManuallyDrop::take(value) };
    *value = ManuallyDrop::new(BSTR::new());
    let raw = owned.into_raw();
    if raw.is_null() {
        return Ok(None);
    }
    let owned = unsafe { BSTR::from_raw(raw) };
    String::try_from(&owned)
        .map(Some)
        .map_err(|_| invalid_argument("EXCEPINFO contains an invalid UTF-16 BSTR"))
}

fn drop_excep_bstr(value: &mut ManuallyDrop<BSTR>) {
    let owned = unsafe { ManuallyDrop::take(value) };
    *value = ManuallyDrop::new(BSTR::new());
    drop(owned);
}

fn decode_safe_array_element_type(vartype: u16) -> Option<SafeArrayElementType> {
    Some(match vartype {
        value if value == VT_I1.0 => SafeArrayElementType::I8,
        value if value == VT_UI1.0 => SafeArrayElementType::U8,
        value if value == VT_I2.0 => SafeArrayElementType::I16,
        value if value == VT_UI2.0 => SafeArrayElementType::U16,
        value if value == VT_I4.0 => SafeArrayElementType::I32,
        value if value == VT_UI4.0 => SafeArrayElementType::U32,
        value if value == VT_I8.0 => SafeArrayElementType::I64,
        value if value == VT_UI8.0 => SafeArrayElementType::U64,
        value if value == VT_R4.0 => SafeArrayElementType::F32,
        value if value == VT_R8.0 => SafeArrayElementType::F64,
        value if value == VT_BOOL.0 => SafeArrayElementType::Bool,
        value if value == VT_BSTR.0 => SafeArrayElementType::Bstr,
        value if value == VT_UNKNOWN.0 => SafeArrayElementType::Unknown,
        value if value == VT_DISPATCH.0 => SafeArrayElementType::Dispatch,
        value if value == VT_VARIANT.0 => SafeArrayElementType::Variant,
        _ => return None,
    })
}

fn decode_variant_type(vartype: u16) -> Option<VariantType> {
    if vartype & VT_BYREF.0 != 0 {
        return None;
    }
    if vartype & VT_ARRAY.0 != 0 {
        if vartype & !(VT_ARRAY.0 | VT_TYPEMASK.0) != 0 {
            return None;
        }
        return decode_safe_array_element_type(vartype & VT_TYPEMASK.0).map(VariantType::SafeArray);
    }
    Some(match vartype {
        value if value == VT_EMPTY.0 => VariantType::Empty,
        value if value == VT_NULL.0 => VariantType::Null,
        value if value == VT_I1.0 => VariantType::I8,
        value if value == VT_UI1.0 => VariantType::U8,
        value if value == VT_I2.0 => VariantType::I16,
        value if value == VT_UI2.0 => VariantType::U16,
        value if value == VT_I4.0 => VariantType::I32,
        value if value == VT_UI4.0 => VariantType::U32,
        value if value == VT_I8.0 => VariantType::I64,
        value if value == VT_UI8.0 => VariantType::U64,
        value if value == VT_INT.0 => VariantType::Int,
        value if value == VT_UINT.0 => VariantType::UInt,
        value if value == VT_R4.0 => VariantType::F32,
        value if value == VT_R8.0 => VariantType::F64,
        value if value == VT_DATE.0 => VariantType::Date,
        value if value == VT_CY.0 => VariantType::Currency,
        value if value == VT_DECIMAL.0 => VariantType::Decimal,
        value if value == VT_ERROR.0 => VariantType::Error,
        value if value == VT_BOOL.0 => VariantType::Bool,
        value if value == VT_BSTR.0 => VariantType::Bstr,
        value if value == VT_UNKNOWN.0 => VariantType::Unknown,
        value if value == VT_DISPATCH.0 => VariantType::Dispatch,
        _ => return None,
    })
}

/// Bounded zero-callback pure-ABI inspection of a raw `SAFEARRAY` indicating
/// whether it may hold COM interface pointers. Never calls `AddRef`,
/// `QueryInterface`, `Release`, `SafeArrayAccessData`, `SafeArrayLock`, or
/// `RoOriginateErrorW`/`GetErrorInfo`.
///
/// Fails closed (`true`) on invalid ranks (`cDims == 0 || cDims > MAX_SAFEARRAY_RANK`),
/// arithmetic overflow, mismatched `cbElements`, invalid `pvData`, scan/depth
/// bound overflow, or unsupported nested `VARTYPE`s.
fn raw_safe_array_may_hold_com_interfaces(
    parray: *mut SAFEARRAY,
    element_type: SafeArrayElementType,
    depth: usize,
) -> bool {
    if parray.is_null() {
        return false;
    }
    match element_type {
        SafeArrayElementType::I8
        | SafeArrayElementType::U8
        | SafeArrayElementType::I16
        | SafeArrayElementType::U16
        | SafeArrayElementType::I32
        | SafeArrayElementType::U32
        | SafeArrayElementType::I64
        | SafeArrayElementType::U64
        | SafeArrayElementType::F32
        | SafeArrayElementType::F64
        | SafeArrayElementType::Bool
        | SafeArrayElementType::Bstr => return false,
        SafeArrayElementType::Unknown
        | SafeArrayElementType::Dispatch
        | SafeArrayElementType::Variant => {}
    }

    let c_dims = unsafe { (*parray).cDims } as usize;
    if c_dims == 0 || c_dims > MAX_SAFEARRAY_RANK {
        return true;
    }
    let bounds_offset = std::mem::offset_of!(SAFEARRAY, rgsabound);
    let bounds_ptr = unsafe {
        parray
            .cast::<u8>()
            .add(bounds_offset)
            .cast::<SAFEARRAYBOUND>()
    };
    let mut total_elements = 1usize;
    for dim in 0..c_dims {
        let count = unsafe { (*bounds_ptr.add(dim)).cElements } as usize;
        let Some(next) = total_elements.checked_mul(count) else {
            return true;
        };
        total_elements = next;
    }
    if total_elements == 0 {
        return false;
    }
    if depth >= MAX_VARIANT_INSPECT_DEPTH || total_elements > MAX_SAFEARRAY_INLINE_SCAN_ELEMENTS {
        return true;
    }

    let cb_elements = unsafe { (*parray).cbElements } as usize;
    let pv_data = unsafe { (*parray).pvData };
    match element_type {
        SafeArrayElementType::Unknown | SafeArrayElementType::Dispatch => {
            let elem_size = std::mem::size_of::<*mut c_void>();
            let elem_align = std::mem::align_of::<*mut c_void>();
            if cb_elements != elem_size
                || pv_data.is_null()
                || !(pv_data as usize).is_multiple_of(elem_align)
                || total_elements
                    .checked_mul(elem_size)
                    .is_none_or(|bytes| bytes > isize::MAX as usize)
            {
                return true;
            }
            let slots = unsafe {
                std::slice::from_raw_parts(pv_data.cast::<*mut c_void>(), total_elements)
            };
            slots.iter().any(|ptr| !ptr.is_null())
        }
        SafeArrayElementType::Variant => {
            let elem_size = std::mem::size_of::<VARIANT>();
            let elem_align = std::mem::align_of::<VARIANT>();
            if cb_elements != elem_size
                || pv_data.is_null()
                || !(pv_data as usize).is_multiple_of(elem_align)
                || total_elements
                    .checked_mul(elem_size)
                    .is_none_or(|bytes| bytes > isize::MAX as usize)
            {
                return true;
            }
            let slots =
                unsafe { std::slice::from_raw_parts(pv_data.cast::<VARIANT>(), total_elements) };
            slots
                .iter()
                .any(|slot| raw_variant_may_hold_com_interfaces_bounded(slot, depth + 1))
        }
        _ => false,
    }
}

/// Bounded zero-callback pure-ABI inspection of a raw `VARIANT` indicating
/// whether it may hold COM interface pointers. Never calls `AddRef`,
/// `QueryInterface`, `Release`, `VariantCopy`, `SafeArrayAccessData`,
/// `SafeArrayLock`, or `RoOriginateErrorW`/`GetErrorInfo`.
///
/// Fails closed (`true`) on unknown/unsupported `VARTYPE`s, invalid array
/// headers, or nested `SAFEARRAY` scan/depth bound overflow.
fn raw_variant_may_hold_com_interfaces_bounded(raw: &VARIANT, depth: usize) -> bool {
    let record = unsafe {
        &*((&raw.Anonymous.Anonymous as *const ManuallyDrop<VARIANT_0_0>).cast::<VARIANT_0_0>())
    };
    match decode_variant_type(record.vt.0) {
        Some(
            VariantType::Empty
            | VariantType::Null
            | VariantType::I8
            | VariantType::U8
            | VariantType::I16
            | VariantType::U16
            | VariantType::I32
            | VariantType::U32
            | VariantType::Int
            | VariantType::UInt
            | VariantType::I64
            | VariantType::U64
            | VariantType::F32
            | VariantType::F64
            | VariantType::Date
            | VariantType::Currency
            | VariantType::Decimal
            | VariantType::Error
            | VariantType::Bool
            | VariantType::Bstr,
        ) => false,
        Some(VariantType::Unknown) => unsafe { record.Anonymous.punkVal.is_some() },
        Some(VariantType::Dispatch) => unsafe { record.Anonymous.pdispVal.is_some() },
        Some(VariantType::SafeArray(element_type)) => {
            let parray = unsafe { record.Anonymous.parray };
            raw_safe_array_may_hold_com_interfaces(parray, element_type, depth)
        }
        None => true,
    }
}

fn variant_type(vartype: u16) -> result::Result<VariantType> {
    if let Some(typ) = decode_variant_type(vartype) {
        return Ok(typ);
    }
    if vartype & VT_BYREF.0 != 0 {
        return Err(invalid_argument(format!(
            "VARIANT BYREF combinations are not supported (VARTYPE 0x{vartype:04x})"
        )));
    }

    if vartype & VT_ARRAY.0 != 0 {
        if vartype & !(VT_ARRAY.0 | VT_TYPEMASK.0) != 0 {
            return Err(invalid_argument(format!(
                "unsupported VARIANT array flags in VARTYPE 0x{vartype:04x}"
            )));
        }

        return SafeArrayElementType::from_vartype(vartype & VT_TYPEMASK.0)
            .map(VariantType::SafeArray);
    }
    Err(invalid_argument(format!(
        "unsupported VARIANT VARTYPE 0x{vartype:04x}"
    )))
}

#[cfg(test)]
pub(super) unsafe fn set_variant_vartype_for_test(raw: *mut VARIANT, vartype: u16) {
    let record = unsafe {
        &mut *((&mut (*raw).Anonymous.Anonymous as *mut ManuallyDrop<VARIANT_0_0>)
            .cast::<VARIANT_0_0>())
    };
    record.vt = VARENUM(vartype);
}

#[cfg(test)]
pub(super) unsafe fn variant_vartype_for_test(raw: *const VARIANT) -> u16 {
    let record = unsafe {
        &*((&(*raw).Anonymous.Anonymous as *const ManuallyDrop<VARIANT_0_0>).cast::<VARIANT_0_0>())
    };
    record.vt.0
}

#[cfg(test)]
pub(super) unsafe fn variant_i32_for_test(raw: *const VARIANT) -> i32 {
    let record = unsafe {
        &*((&(*raw).Anonymous.Anonymous as *const ManuallyDrop<VARIANT_0_0>).cast::<VARIANT_0_0>())
    };
    assert_eq!(record.vt, VT_I4);
    unsafe { record.Anonymous.lVal }
}

#[cfg(test)]
pub(super) unsafe fn variant_bstr_for_test(raw: *const VARIANT) -> String {
    let record = unsafe {
        &*((&(*raw).Anonymous.Anonymous as *const ManuallyDrop<VARIANT_0_0>).cast::<VARIANT_0_0>())
    };
    assert_eq!(record.vt, VT_BSTR);
    unsafe { record.Anonymous.bstrVal.to_string() }
}

#[cfg(test)]
pub(super) unsafe fn variant_unknown_is_non_null_for_test(raw: *const VARIANT) -> bool {
    let record = unsafe {
        &*((&(*raw).Anonymous.Anonymous as *const ManuallyDrop<VARIANT_0_0>).cast::<VARIANT_0_0>())
    };
    assert_eq!(record.vt, VT_UNKNOWN);
    unsafe { record.Anonymous.punkVal.is_some() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafeArrayElementType {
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
    Bool,
    Bstr,
    Unknown,
    Dispatch,
    Variant,
}

impl SafeArrayElementType {
    pub const fn vartype(self) -> u16 {
        match self {
            Self::I8 => VT_I1.0,
            Self::U8 => VT_UI1.0,
            Self::I16 => VT_I2.0,
            Self::U16 => VT_UI2.0,
            Self::I32 => VT_I4.0,
            Self::U32 => VT_UI4.0,
            Self::I64 => VT_I8.0,
            Self::U64 => VT_UI8.0,
            Self::F32 => VT_R4.0,
            Self::F64 => VT_R8.0,
            Self::Bool => VT_BOOL.0,
            Self::Bstr => VT_BSTR.0,
            Self::Unknown => VT_UNKNOWN.0,
            Self::Dispatch => VT_DISPATCH.0,
            Self::Variant => VT_VARIANT.0,
        }
    }

    fn element_size(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 | Self::Bool => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::I64 | Self::U64 | Self::F64 => 8,
            Self::Bstr | Self::Unknown | Self::Dispatch => std::mem::size_of::<usize>(),
            Self::Variant => std::mem::size_of::<VARIANT>(),
        }
    }

    fn element_alignment(self) -> usize {
        match self {
            Self::I8 | Self::U8 => std::mem::align_of::<u8>(),
            Self::I16 | Self::U16 | Self::Bool => std::mem::align_of::<u16>(),
            Self::I32 | Self::U32 | Self::F32 => std::mem::align_of::<u32>(),
            Self::I64 | Self::U64 | Self::F64 => std::mem::align_of::<u64>(),
            Self::Bstr | Self::Unknown | Self::Dispatch => std::mem::align_of::<usize>(),
            Self::Variant => std::mem::align_of::<VARIANT>(),
        }
    }

    fn from_vartype(vartype: u16) -> result::Result<Self> {
        decode_safe_array_element_type(vartype).ok_or_else(|| {
            invalid_argument(format!(
                "unsupported SAFEARRAY element VARTYPE 0x{vartype:04x}"
            ))
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafeArrayBound {
    lower_bound: i32,
    length: u32,
}

impl SafeArrayBound {
    pub fn new(lower_bound: i32, length: u32) -> result::Result<Self> {
        let exclusive_upper = i64::from(lower_bound) + i64::from(length);
        if exclusive_upper > i64::from(i32::MAX) + 1 || (length == 0 && lower_bound == i32::MIN) {
            return Err(invalid_argument(
                "SAFEARRAY bound cannot be represented by SafeArrayGetUBound",
            ));
        }
        Ok(Self {
            lower_bound,
            length,
        })
    }

    pub const fn lower_bound(self) -> i32 {
        self.lower_bound
    }

    pub const fn length(self) -> u32 {
        self.length
    }
}

#[derive(Clone)]
pub enum SafeArrayElementValue {
    I8(i8),
    U8(u8),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    F32(f32),
    F64(f64),
    Bool(bool),
    Bstr(String),
    Unknown(Option<IUnknown>),
    Dispatch(Option<IUnknown>),
    Variant(VariantValue),
}

impl std::fmt::Debug for SafeArrayElementValue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::I8(value) => formatter.debug_tuple("I8").field(value).finish(),
            Self::U8(value) => formatter.debug_tuple("U8").field(value).finish(),
            Self::I16(value) => formatter.debug_tuple("I16").field(value).finish(),
            Self::U16(value) => formatter.debug_tuple("U16").field(value).finish(),
            Self::I32(value) => formatter.debug_tuple("I32").field(value).finish(),
            Self::U32(value) => formatter.debug_tuple("U32").field(value).finish(),
            Self::I64(value) => formatter.debug_tuple("I64").field(value).finish(),
            Self::U64(value) => formatter.debug_tuple("U64").field(value).finish(),
            Self::F32(value) => formatter.debug_tuple("F32").field(value).finish(),
            Self::F64(value) => formatter.debug_tuple("F64").field(value).finish(),
            Self::Bool(value) => formatter.debug_tuple("Bool").field(value).finish(),
            Self::Bstr(value) => formatter.debug_tuple("Bstr").field(value).finish(),
            Self::Unknown(value) => formatter
                .debug_tuple("Unknown")
                .field(&value.is_some())
                .finish(),
            Self::Dispatch(value) => formatter
                .debug_tuple("Dispatch")
                .field(&value.is_some())
                .finish(),
            Self::Variant(value) => formatter.debug_tuple("Variant").field(value).finish(),
        }
    }
}

struct SafeArrayInner {
    raw: *mut SAFEARRAY,
    element_type: SafeArrayElementType,
    interface_iid: Option<GUID>,
    bounds: Vec<SafeArrayBound>,
    length: usize,
    access_lock: ReentrantThreadLock,
}

pub(crate) struct SafeArrayNativeGuard<'a> {
    _guard: ReentrantThreadGuard<'a>,
    raw: *mut SAFEARRAY,
}

impl SafeArrayNativeGuard<'_> {
    pub(crate) fn as_raw(&self) -> *mut SAFEARRAY {
        self.raw
    }
}

impl Drop for SafeArrayInner {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            let _ = unsafe { SafeArrayDestroy(self.raw) };
            self.raw = std::ptr::null_mut();
        }
    }
}

#[derive(Clone)]
pub struct SafeArrayValue {
    inner: Arc<SafeArrayInner>,
}

impl std::fmt::Debug for SafeArrayValue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SafeArrayValue")
            .field("element_type", &self.element_type())
            .field("bounds", &self.bounds())
            .field("length", &self.len())
            .finish()
    }
}

struct SafeArrayDataGuard {
    array: *mut SAFEARRAY,
    data: *mut c_void,
}

impl SafeArrayDataGuard {
    unsafe fn new(array: *mut SAFEARRAY) -> result::Result<Self> {
        let mut data = std::ptr::null_mut();
        unsafe { SafeArrayAccessData(array, &mut data) }.map_err(windows_error)?;
        Ok(Self { array, data })
    }

    fn finish(mut self) -> result::Result<()> {
        let array = std::mem::replace(&mut self.array, std::ptr::null_mut());
        unsafe { SafeArrayUnaccessData(array) }.map_err(windows_error)
    }
}

impl Drop for SafeArrayDataGuard {
    fn drop(&mut self) {
        if !self.array.is_null() {
            let _ = unsafe { SafeArrayUnaccessData(self.array) };
            self.array = std::ptr::null_mut();
        }
    }
}

pub(crate) struct SafeArrayOutput {
    raw: *mut SAFEARRAY,
}

impl SafeArrayOutput {
    pub(crate) fn new() -> Self {
        Self {
            raw: std::ptr::null_mut(),
        }
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut *mut SAFEARRAY {
        &mut self.raw
    }

    pub(crate) fn is_null(&self) -> bool {
        self.raw.is_null()
    }

    pub(crate) fn into_value(
        mut self,
        expected: Option<SafeArrayElementType>,
        expected_interface_iid: Option<GUID>,
    ) -> result::Result<SafeArrayValue> {
        let raw = std::mem::replace(&mut self.raw, std::ptr::null_mut());
        unsafe { SafeArrayValue::from_owned_raw(raw, expected, expected_interface_iid) }
    }
}

impl Drop for SafeArrayOutput {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            let _ = unsafe { SafeArrayDestroy(self.raw) };
            self.raw = std::ptr::null_mut();
        }
    }
}

impl SafeArrayValue {
    pub fn new(
        element_type: SafeArrayElementType,
        bounds: Vec<SafeArrayBound>,
        elements: Vec<SafeArrayElementValue>,
    ) -> result::Result<Self> {
        Self::new_with_identity(element_type, None, bounds, elements)
    }

    pub fn new_interface(
        iid: GUID,
        bounds: Vec<SafeArrayBound>,
        elements: Vec<SafeArrayElementValue>,
    ) -> result::Result<Self> {
        if iid == GUID::zeroed() {
            return Err(invalid_argument("SAFEARRAY interface IID must not be zero"));
        }
        let elements = elements
            .into_iter()
            .map(|element| match element {
                SafeArrayElementValue::Unknown(Some(value)) => {
                    let mut queried = std::ptr::null_mut();
                    unsafe { value.query(&iid, &mut queried) }
                        .ok()
                        .map_err(windows_error)?;
                    Ok(SafeArrayElementValue::Unknown(Some(unsafe {
                        IUnknown::from_raw(queried)
                    })))
                }
                SafeArrayElementValue::Unknown(None) => Ok(SafeArrayElementValue::Unknown(None)),
                _ => Err(invalid_argument(
                    "typed interface SAFEARRAY values require VT_UNKNOWN elements",
                )),
            })
            .collect::<result::Result<Vec<_>>>()?;
        Self::new_with_identity(SafeArrayElementType::Unknown, Some(iid), bounds, elements)
    }

    fn new_with_identity(
        element_type: SafeArrayElementType,
        interface_iid: Option<GUID>,
        bounds: Vec<SafeArrayBound>,
        elements: Vec<SafeArrayElementValue>,
    ) -> result::Result<Self> {
        if interface_iid.is_some() && element_type != SafeArrayElementType::Unknown {
            return Err(invalid_argument(
                "exact interface IID is valid only for VT_UNKNOWN SAFEARRAY elements",
            ));
        }
        validate_safearray_bounds(&bounds)?;
        let length = bounds.iter().try_fold(1usize, |total, bound| {
            total
                .checked_mul(bound.length as usize)
                .ok_or_else(|| invalid_argument("SAFEARRAY element count overflows"))
        })?;
        validate_contiguous_size(length, element_type.element_size(), "SAFEARRAY")?;
        if elements.len() != length {
            return Err(invalid_argument(format!(
                "SAFEARRAY bounds require {length} element(s), received {}",
                elements.len()
            )));
        }
        for element in &elements {
            if safe_array_element_type(element) != element_type {
                return Err(invalid_argument(format!(
                    "SAFEARRAY element type mismatch: expected {element_type:?}, received {:?}",
                    safe_array_element_type(element)
                )));
            }
        }
        let native_bounds = bounds
            .iter()
            .map(|bound| SAFEARRAYBOUND {
                cElements: bound.length,
                lLbound: bound.lower_bound,
            })
            .collect::<Vec<_>>();
        let raw = unsafe {
            if let Some(iid) = interface_iid.as_ref() {
                SafeArrayCreateEx(
                    VARENUM(element_type.vartype()),
                    native_bounds.len() as u32,
                    native_bounds.as_ptr(),
                    (iid as *const GUID).cast(),
                )
            } else {
                SafeArrayCreate(
                    VARENUM(element_type.vartype()),
                    native_bounds.len() as u32,
                    native_bounds.as_ptr(),
                )
            }
        };
        if raw.is_null() {
            return Err(out_of_memory("SafeArrayCreate failed"));
        }
        let output = SafeArrayOutput { raw };
        {
            let guard = unsafe { SafeArrayDataGuard::new(raw)? };
            let write_result = write_safe_array_elements(guard.data, element_type, &elements);
            let unlock_result = guard.finish();
            write_result?;
            unlock_result?;
        }
        output.into_value(Some(element_type), interface_iid)
    }

    pub(crate) unsafe fn from_owned_raw(
        raw: *mut SAFEARRAY,
        expected: Option<SafeArrayElementType>,
        expected_interface_iid: Option<GUID>,
    ) -> result::Result<Self> {
        if raw.is_null() {
            return Err(invalid_argument("owned SAFEARRAY output is null"));
        }
        let mut owner = SafeArrayOutput { raw };
        let vartype = unsafe { SafeArrayGetVartype(raw) }
            .map_err(windows_error)?
            .0;
        let element_type = SafeArrayElementType::from_vartype(vartype)?;
        if expected.is_some_and(|expected| expected != element_type) {
            return Err(invalid_argument(format!(
                "SAFEARRAY VARTYPE mismatch: expected {:?}, received {element_type:?}",
                expected.unwrap()
            )));
        }
        if expected_interface_iid.is_some() && element_type != SafeArrayElementType::Unknown {
            return Err(invalid_argument(
                "exact SAFEARRAY interface IID requires VT_UNKNOWN elements",
            ));
        }
        let descriptor_interface_iid = if element_type == SafeArrayElementType::Unknown {
            match unsafe { SafeArrayGetIID(raw) } {
                Ok(iid) if iid != GUID::zeroed() => Some(iid),
                Ok(_) if expected_interface_iid.is_none() => None,
                Err(error) if error.code() == E_INVALIDARG => None,
                Err(error) => return Err(windows_error(error)),
                Ok(_) => {
                    return Err(invalid_argument(
                        "SAFEARRAY descriptor has no exact interface IID",
                    ));
                }
            }
        } else {
            None
        };
        if let Some(expected_iid) = expected_interface_iid {
            match descriptor_interface_iid {
                Some(actual_iid) if actual_iid == expected_iid || actual_iid == IUnknown::IID => {}
                None => {}
                Some(actual_iid) => {
                    return Err(invalid_argument(format!(
                        "SAFEARRAY interface IID mismatch: expected {expected_iid:?}, received {actual_iid:?}"
                    )));
                }
            }
        }
        let rank = unsafe { SafeArrayGetDim(raw) } as usize;
        if rank == 0 || rank > MAX_SAFEARRAY_RANK {
            return Err(invalid_argument(format!(
                "SAFEARRAY rank {rank} is unsupported; supported ranks are 1 through {MAX_SAFEARRAY_RANK}"
            )));
        }
        let element_size = unsafe { SafeArrayGetElemsize(raw) } as usize;
        if element_size != element_type.element_size() {
            return Err(invalid_argument(format!(
                "SAFEARRAY element width mismatch: VARTYPE {element_type:?} requires {} bytes, descriptor reports {element_size}",
                element_type.element_size()
            )));
        }
        let mut bounds = Vec::with_capacity(rank);
        for dimension in 1..=rank {
            let lower =
                unsafe { SafeArrayGetLBound(raw, dimension as u32) }.map_err(windows_error)?;
            let upper =
                unsafe { SafeArrayGetUBound(raw, dimension as u32) }.map_err(windows_error)?;
            let length = if upper < lower {
                0
            } else {
                u32::try_from(i64::from(upper) - i64::from(lower) + 1)
                    .map_err(|_| invalid_argument("SAFEARRAY bound length exceeds u32"))?
            };
            bounds.push(SafeArrayBound::new(lower, length)?);
        }
        let length = bounds.iter().try_fold(1usize, |total, bound| {
            total
                .checked_mul(bound.length as usize)
                .ok_or_else(|| invalid_argument("SAFEARRAY element count overflows"))
        })?;
        validate_contiguous_size(length, element_size, "SAFEARRAY")?;
        {
            let guard = unsafe { SafeArrayDataGuard::new(raw)? };
            let validation_result = validate_data_pointer(
                length,
                guard.data,
                element_type.element_alignment(),
                "SAFEARRAY",
            )
            .and_then(|_| {
                if let Some(expected_iid) = expected_interface_iid {
                    validate_safe_array_interface_elements(guard.data, length, expected_iid)?;
                }
                Ok(())
            });
            let unlock_result = guard.finish();
            validation_result?;
            unlock_result?;
        }
        owner.raw = std::ptr::null_mut();
        Ok(Self {
            inner: Arc::new(SafeArrayInner {
                raw,
                element_type,
                interface_iid: expected_interface_iid.or(descriptor_interface_iid),
                bounds,
                length,
                access_lock: ReentrantThreadLock::new("SAFEARRAY"),
            }),
        })
    }

    pub fn element_type(&self) -> SafeArrayElementType {
        self.inner.element_type
    }

    pub fn interface_iid(&self) -> Option<GUID> {
        self.inner.interface_iid
    }

    pub fn bounds(&self) -> &[SafeArrayBound] {
        &self.inner.bounds
    }

    pub fn len(&self) -> usize {
        self.inner.length
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bounded zero-callback pure-ABI check indicating whether this `SAFEARRAY`
    /// may hold COM interface pointers. Never invokes `AddRef`,
    /// `QueryInterface`, `Release`, `SafeArrayAccessData`, `SafeArrayLock`, or
    /// `RoOriginateErrorW`/`GetErrorInfo`.
    ///
    /// Fails closed (`true`) if the internal access lock cannot be acquired,
    /// if the array header is invalid, if scan/depth bounds are exceeded, or if
    /// any nested element has an unsupported `VARTYPE`.
    pub fn may_hold_com_interfaces(&self) -> bool {
        let Ok(_access) = self.inner.access_lock.acquire_raw(false) else {
            return true;
        };
        raw_safe_array_may_hold_com_interfaces(self.inner.raw, self.inner.element_type, 0)
    }

    pub fn elements(&self) -> result::Result<Vec<SafeArrayElementValue>> {
        let _access = self.inner.access_lock.lock()?;
        let guard = unsafe { SafeArrayDataGuard::new(self.inner.raw)? };
        let read_result =
            read_safe_array_elements(guard.data, self.inner.element_type, self.inner.length);
        let unlock_result = guard.finish();
        let values = read_result?;
        unlock_result?;
        Ok(values)
    }

    pub(crate) fn lock_read(&self) -> result::Result<SafeArrayNativeGuard<'_>> {
        let guard = self.inner.access_lock.lock()?;
        Ok(SafeArrayNativeGuard {
            _guard: guard,
            raw: self.inner.raw,
        })
    }

    pub(crate) fn lock_native(&self) -> result::Result<SafeArrayNativeGuard<'_>> {
        let guard = self.inner.access_lock.lock_for_native_call()?;
        Ok(SafeArrayNativeGuard {
            _guard: guard,
            raw: self.inner.raw,
        })
    }

    pub(crate) fn identity(&self) -> usize {
        self.inner.raw as usize
    }
}

fn validate_safe_array_interface_elements(
    data: *mut c_void,
    length: usize,
    expected_iid: GUID,
) -> result::Result<()> {
    if length == 0 {
        return Ok(());
    }
    let elements = data.cast::<*mut c_void>();
    for index in 0..length {
        let raw = unsafe { *elements.add(index) };
        let Some(value) = (unsafe { IUnknown::from_raw_borrowed(&raw) }) else {
            continue;
        };
        let mut queried = std::ptr::null_mut();
        let query_result = unsafe { value.query(&expected_iid, &mut queried) }.ok();
        if let Err(error) = query_result {
            if !queried.is_null() {
                drop(unsafe { IUnknown::from_raw(queried) });
            }
            return Err(invalid_argument(format!(
                "SAFEARRAY interface element {index} does not support expected IID {expected_iid:?}: {error}"
            )));
        }
        if queried.is_null() {
            return Err(invalid_argument(format!(
                "SAFEARRAY interface element {index} returned null for expected IID {expected_iid:?}"
            )));
        }
        drop(unsafe { IUnknown::from_raw(queried) });
    }
    Ok(())
}

fn validate_safearray_bounds(bounds: &[SafeArrayBound]) -> result::Result<()> {
    if bounds.is_empty() || bounds.len() > MAX_SAFEARRAY_RANK {
        return Err(invalid_argument(format!(
            "SAFEARRAY ranks must be between 1 and {MAX_SAFEARRAY_RANK}"
        )));
    }
    Ok(())
}

fn safe_array_element_type(value: &SafeArrayElementValue) -> SafeArrayElementType {
    match value {
        SafeArrayElementValue::I8(_) => SafeArrayElementType::I8,
        SafeArrayElementValue::U8(_) => SafeArrayElementType::U8,
        SafeArrayElementValue::I16(_) => SafeArrayElementType::I16,
        SafeArrayElementValue::U16(_) => SafeArrayElementType::U16,
        SafeArrayElementValue::I32(_) => SafeArrayElementType::I32,
        SafeArrayElementValue::U32(_) => SafeArrayElementType::U32,
        SafeArrayElementValue::I64(_) => SafeArrayElementType::I64,
        SafeArrayElementValue::U64(_) => SafeArrayElementType::U64,
        SafeArrayElementValue::F32(_) => SafeArrayElementType::F32,
        SafeArrayElementValue::F64(_) => SafeArrayElementType::F64,
        SafeArrayElementValue::Bool(_) => SafeArrayElementType::Bool,
        SafeArrayElementValue::Bstr(_) => SafeArrayElementType::Bstr,
        SafeArrayElementValue::Unknown(_) => SafeArrayElementType::Unknown,
        SafeArrayElementValue::Dispatch(_) => SafeArrayElementType::Dispatch,
        SafeArrayElementValue::Variant(_) => SafeArrayElementType::Variant,
    }
}

fn write_safe_array_elements(
    data: *mut c_void,
    element_type: SafeArrayElementType,
    values: &[SafeArrayElementValue],
) -> result::Result<()> {
    if values.is_empty() {
        return Ok(());
    }
    if data.is_null() {
        return Err(invalid_argument(
            "SafeArrayAccessData returned null storage for a non-empty array",
        ));
    }
    validate_data_pointer(
        values.len(),
        data,
        element_type.element_alignment(),
        "SAFEARRAY",
    )?;
    unsafe {
        macro_rules! write_plain {
            ($variant:ident, $native:ty) => {{
                let output = data.cast::<$native>();
                for (index, value) in values.iter().enumerate() {
                    let SafeArrayElementValue::$variant(value) = value else {
                        unreachable!("validated SAFEARRAY element kind")
                    };
                    output.add(index).write(*value);
                }
            }};
        }
        match element_type {
            SafeArrayElementType::I8 => write_plain!(I8, i8),
            SafeArrayElementType::U8 => write_plain!(U8, u8),
            SafeArrayElementType::I16 => write_plain!(I16, i16),
            SafeArrayElementType::U16 => write_plain!(U16, u16),
            SafeArrayElementType::I32 => write_plain!(I32, i32),
            SafeArrayElementType::U32 => write_plain!(U32, u32),
            SafeArrayElementType::I64 => write_plain!(I64, i64),
            SafeArrayElementType::U64 => write_plain!(U64, u64),
            SafeArrayElementType::F32 => write_plain!(F32, f32),
            SafeArrayElementType::F64 => write_plain!(F64, f64),
            SafeArrayElementType::Bool => {
                let output = data.cast::<VARIANT_BOOL>();
                for (index, value) in values.iter().enumerate() {
                    let SafeArrayElementValue::Bool(value) = value else {
                        unreachable!("validated SAFEARRAY element kind")
                    };
                    output
                        .add(index)
                        .write(VARIANT_BOOL(if *value { -1 } else { 0 }));
                }
            }
            SafeArrayElementType::Bstr => {
                let output = data.cast::<BSTR>();
                for (index, value) in values.iter().enumerate() {
                    let SafeArrayElementValue::Bstr(value) = value else {
                        unreachable!("validated SAFEARRAY element kind")
                    };
                    let utf16 = value.encode_utf16().collect::<Vec<_>>();
                    let bstr = SysAllocStringLen(Some(&utf16));
                    if bstr.is_empty() && !utf16.is_empty() {
                        return Err(out_of_memory(
                            "SysAllocStringLen failed for SAFEARRAY element",
                        ));
                    }
                    output.add(index).write(bstr);
                }
            }
            SafeArrayElementType::Unknown => {
                let output = data.cast::<*mut c_void>();
                for (index, value) in values.iter().enumerate() {
                    let SafeArrayElementValue::Unknown(value) = value else {
                        unreachable!("validated SAFEARRAY element kind")
                    };
                    output.add(index).write(
                        value
                            .as_ref()
                            .map_or(std::ptr::null_mut(), |value| value.clone().into_raw()),
                    );
                }
            }
            SafeArrayElementType::Dispatch => {
                let output = data.cast::<*mut c_void>();
                for (index, value) in values.iter().enumerate() {
                    let SafeArrayElementValue::Dispatch(value) = value else {
                        unreachable!("validated SAFEARRAY element kind")
                    };
                    let dispatch = value
                        .as_ref()
                        .map(|value| value.cast::<IDispatch>().map_err(windows_error))
                        .transpose()?;
                    output
                        .add(index)
                        .write(dispatch.map_or(std::ptr::null_mut(), |value| value.into_raw()));
                }
            }
            SafeArrayElementType::Variant => {
                let output = data.cast::<VARIANT>();
                for (index, value) in values.iter().enumerate() {
                    let SafeArrayElementValue::Variant(value) = value else {
                        unreachable!("validated SAFEARRAY element kind")
                    };
                    output.add(index).write(value.copy_raw()?);
                }
            }
        }
    }
    Ok(())
}

fn read_safe_array_elements(
    data: *mut c_void,
    element_type: SafeArrayElementType,
    length: usize,
) -> result::Result<Vec<SafeArrayElementValue>> {
    if length == 0 {
        return Ok(Vec::new());
    }
    if data.is_null() {
        return Err(invalid_argument(
            "SafeArrayAccessData returned null storage for a non-empty array",
        ));
    }
    validate_contiguous_size(length, element_type.element_size(), "SAFEARRAY")?;
    validate_data_pointer(length, data, element_type.element_alignment(), "SAFEARRAY")?;
    let mut values = Vec::with_capacity(length);
    unsafe {
        for index in 0..length {
            values.push(match element_type {
                SafeArrayElementType::I8 => {
                    SafeArrayElementValue::I8(*data.cast::<i8>().add(index))
                }
                SafeArrayElementType::U8 => {
                    SafeArrayElementValue::U8(*data.cast::<u8>().add(index))
                }
                SafeArrayElementType::I16 => {
                    SafeArrayElementValue::I16(*data.cast::<i16>().add(index))
                }
                SafeArrayElementType::U16 => {
                    SafeArrayElementValue::U16(*data.cast::<u16>().add(index))
                }
                SafeArrayElementType::I32 => {
                    SafeArrayElementValue::I32(*data.cast::<i32>().add(index))
                }
                SafeArrayElementType::U32 => {
                    SafeArrayElementValue::U32(*data.cast::<u32>().add(index))
                }
                SafeArrayElementType::I64 => {
                    SafeArrayElementValue::I64(*data.cast::<i64>().add(index))
                }
                SafeArrayElementType::U64 => {
                    SafeArrayElementValue::U64(*data.cast::<u64>().add(index))
                }
                SafeArrayElementType::F32 => {
                    SafeArrayElementValue::F32(*data.cast::<f32>().add(index))
                }
                SafeArrayElementType::F64 => {
                    SafeArrayElementValue::F64(*data.cast::<f64>().add(index))
                }
                SafeArrayElementType::Bool => {
                    let value = (*data.cast::<VARIANT_BOOL>().add(index)).0;
                    if !matches!(value, 0 | -1) {
                        return Err(invalid_argument(format!(
                            "SAFEARRAY VT_BOOL element must be 0 or -1, received {value}"
                        )));
                    }
                    SafeArrayElementValue::Bool(value == -1)
                }
                SafeArrayElementType::Bstr => {
                    let value = &*data.cast::<BSTR>().add(index);
                    SafeArrayElementValue::Bstr(value.to_string())
                }
                SafeArrayElementType::Unknown => {
                    let raw = *data.cast::<*mut c_void>().add(index);
                    let value = IUnknown::from_raw_borrowed(&raw).cloned();
                    SafeArrayElementValue::Unknown(value)
                }
                SafeArrayElementType::Dispatch => {
                    let raw = *data.cast::<*mut c_void>().add(index);
                    let value = IDispatch::from_raw_borrowed(&raw)
                        .map(|value| value.cast::<IUnknown>().map_err(windows_error))
                        .transpose()?;
                    SafeArrayElementValue::Dispatch(value)
                }
                SafeArrayElementType::Variant => {
                    let mut copy = VariantInit();
                    VariantCopy(&mut copy, data.cast::<VARIANT>().add(index))
                        .map_err(windows_error)?;
                    let value = VariantValue::from_initialized(copy);
                    value.validate_supported()?;
                    SafeArrayElementValue::Variant(value)
                }
            });
        }
    }
    Ok(values)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropVariantType {
    Empty,
    Null,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    Int,
    UInt,
    F32,
    F64,
    Bool,
    String,
    Guid,
    FileTime,
    Blob,
    Vector(PropVariantVectorType),
}

impl PropVariantType {
    pub const fn vartype(self) -> u16 {
        match self {
            Self::Empty => VT_EMPTY.0,
            Self::Null => VT_NULL.0,
            Self::I8 => VT_I1.0,
            Self::U8 => VT_UI1.0,
            Self::I16 => VT_I2.0,
            Self::U16 => VT_UI2.0,
            Self::I32 => VT_I4.0,
            Self::U32 => VT_UI4.0,
            Self::I64 => VT_I8.0,
            Self::U64 => VT_UI8.0,
            Self::Int => VT_INT.0,
            Self::UInt => VT_UINT.0,
            Self::F32 => VT_R4.0,
            Self::F64 => VT_R8.0,
            Self::Bool => VT_BOOL.0,
            Self::String => VT_LPWSTR.0,
            Self::Guid => VT_CLSID.0,
            Self::FileTime => VT_FILETIME.0,
            Self::Blob => VT_BLOB.0,
            Self::Vector(element) => VT_VECTOR.0 | element.vartype(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropVariantVectorType {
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
    Bool,
    String,
    Guid,
    FileTime,
}

impl PropVariantVectorType {
    pub const fn vartype(self) -> u16 {
        match self {
            Self::I8 => VT_I1.0,
            Self::U8 => VT_UI1.0,
            Self::I16 => VT_I2.0,
            Self::U16 => VT_UI2.0,
            Self::I32 => VT_I4.0,
            Self::U32 => VT_UI4.0,
            Self::I64 => VT_I8.0,
            Self::U64 => VT_UI8.0,
            Self::F32 => VT_R4.0,
            Self::F64 => VT_R8.0,
            Self::Bool => VT_BOOL.0,
            Self::String => VT_LPWSTR.0,
            Self::Guid => VT_CLSID.0,
            Self::FileTime => VT_FILETIME.0,
        }
    }
}

#[derive(Debug, Clone)]
pub enum PropVariantData {
    Empty,
    Null,
    I8(i8),
    U8(u8),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    Int(i32),
    UInt(u32),
    F32(f32),
    F64(f64),
    Bool(bool),
    String(String),
    Guid(GUID),
    FileTime(u64),
    Blob(Vec<u8>),
    Vector(PropVariantVector),
}

#[derive(Debug, Clone)]
pub enum PropVariantVector {
    I8(Vec<i8>),
    U8(Vec<u8>),
    I16(Vec<i16>),
    U16(Vec<u16>),
    I32(Vec<i32>),
    U32(Vec<u32>),
    I64(Vec<i64>),
    U64(Vec<u64>),
    F32(Vec<f32>),
    F64(Vec<f64>),
    Bool(Vec<bool>),
    String(Vec<String>),
    Guid(Vec<GUID>),
    FileTime(Vec<u64>),
}

struct PropVariantInner {
    raw: UnsafeCell<PROPVARIANT>,
}

// The PROPVARIANT is immutable after publication. Native mutation is limited
// to fresh output storage before the Arc is returned to callers.
unsafe impl Send for PropVariantInner {}
unsafe impl Sync for PropVariantInner {}

impl Drop for PropVariantInner {
    fn drop(&mut self) {
        let _ = unsafe { PropVariantClear(self.raw.get()) };
    }
}

#[derive(Clone)]
pub struct PropVariantValue {
    inner: Arc<PropVariantInner>,
}

impl std::fmt::Debug for PropVariantValue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PropVariantValue")
            .field("vartype", &self.vartype())
            .finish()
    }
}

impl PropVariantValue {
    fn init() -> PROPVARIANT {
        // PropVariantInit is an inline Windows SDK helper that zero-initializes
        // the complete PROPVARIANT, including VT_EMPTY.
        unsafe { std::mem::zeroed() }
    }

    fn from_initialized(raw: PROPVARIANT) -> Self {
        Self {
            inner: Arc::new(PropVariantInner {
                raw: UnsafeCell::new(raw),
            }),
        }
    }

    unsafe fn record(&self) -> &PROPVARIANT_0_0 {
        unsafe {
            &*((&(*self.raw()).Anonymous.Anonymous as *const ManuallyDrop<PROPVARIANT_0_0>)
                .cast::<PROPVARIANT_0_0>())
        }
    }

    unsafe fn record_mut(&self) -> &mut PROPVARIANT_0_0 {
        unsafe {
            &mut *((&mut (*self.raw_mut()).Anonymous.Anonymous
                as *mut ManuallyDrop<PROPVARIANT_0_0>)
                .cast::<PROPVARIANT_0_0>())
        }
    }

    unsafe fn payload(&self) -> &PROPVARIANT_0_0_0 {
        unsafe { &self.record().Anonymous }
    }

    unsafe fn payload_mut(&self) -> &mut PROPVARIANT_0_0_0 {
        unsafe { &mut self.record_mut().Anonymous }
    }

    pub fn empty() -> Self {
        Self::from_initialized(Self::init())
    }

    pub fn null() -> Self {
        let result = Self::empty();
        unsafe { result.set_vartype(VT_NULL) };
        result
    }

    pub fn from_i8(value: i8) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_I1);
            result.payload_mut().cVal = value;
        }
        result
    }

    pub fn from_u8(value: u8) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_UI1);
            result.payload_mut().bVal = value;
        }
        result
    }

    pub fn from_i16(value: i16) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_I2);
            result.payload_mut().iVal = value;
        }
        result
    }

    pub fn from_u16(value: u16) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_UI2);
            result.payload_mut().uiVal = value;
        }
        result
    }

    pub fn from_i32(value: i32) -> Self {
        Self::from_i32_with_type(value, VT_I4)
    }

    pub fn from_int(value: i32) -> Self {
        Self::from_i32_with_type(value, VT_INT)
    }

    fn from_i32_with_type(value: i32, vartype: VARENUM) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(vartype);
            if vartype == VT_INT {
                result.payload_mut().intVal = value;
            } else {
                result.payload_mut().lVal = value;
            }
        }
        result
    }

    pub fn from_u32(value: u32) -> Self {
        Self::from_u32_with_type(value, VT_UI4)
    }

    pub fn from_uint(value: u32) -> Self {
        Self::from_u32_with_type(value, VT_UINT)
    }

    fn from_u32_with_type(value: u32, vartype: VARENUM) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(vartype);
            if vartype == VT_UINT {
                result.payload_mut().uintVal = value;
            } else {
                result.payload_mut().ulVal = value;
            }
        }
        result
    }

    pub fn from_i64(value: i64) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_I8);
            result.payload_mut().hVal = value;
        }
        result
    }

    pub fn from_u64(value: u64) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_UI8);
            result.payload_mut().uhVal = value;
        }
        result
    }

    pub fn from_f32(value: f32) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_R4);
            result.payload_mut().fltVal = value;
        }
        result
    }

    pub fn from_f64(value: f64) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_R8);
            result.payload_mut().dblVal = value;
        }
        result
    }

    pub fn from_bool(value: bool) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_BOOL);
            result.payload_mut().boolVal = VARIANT_BOOL(if value { -1 } else { 0 });
        }
        result
    }

    pub fn from_string(value: &str) -> result::Result<Self> {
        let string = allocate_cotaskmem_wide(value)?;
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_LPWSTR);
            result.payload_mut().pwszVal = string;
        }
        Ok(result)
    }

    pub fn from_guid(value: GUID) -> result::Result<Self> {
        let ptr = unsafe { CoTaskMemAlloc(std::mem::size_of::<GUID>()) }.cast::<GUID>();
        if ptr.is_null() {
            return Err(out_of_memory("CoTaskMemAlloc failed for PROPVARIANT GUID"));
        }
        unsafe { ptr.write(value) };
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_CLSID);
            result.payload_mut().puuid = ptr;
        }
        Ok(result)
    }

    pub fn from_filetime(value: u64) -> Self {
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_FILETIME);
            result.payload_mut().filetime = u64_to_filetime(value);
        }
        result
    }

    pub fn from_blob(value: &[u8]) -> result::Result<Self> {
        let length = u32::try_from(value.len())
            .map_err(|_| invalid_argument("PROPVARIANT blob length exceeds u32"))?;
        let ptr = allocate_cotaskmem_bytes(value)?;
        let result = Self::empty();
        unsafe {
            result.set_vartype(VT_BLOB);
            result.payload_mut().blob = BLOB {
                cbSize: length,
                pBlobData: ptr,
            };
        }
        Ok(result)
    }

    pub fn from_vector(value: PropVariantVector) -> result::Result<Self> {
        let result = Self::empty();
        write_propvariant_vector(&result, value)?;
        Ok(result)
    }

    pub fn vartype(&self) -> u16 {
        unsafe { self.record().vt.0 }
    }

    pub fn propvariant_type(&self) -> result::Result<PropVariantType> {
        propvariant_type(self.vartype())
    }

    /// Zero-callback pure-ABI check indicating whether this `PROPVARIANT` may
    /// hold COM interface pointers or an unsupported `VARTYPE`. Never invokes
    /// COM methods or `RoOriginateErrorW`/`GetErrorInfo`.
    pub fn may_hold_com_interfaces(&self) -> bool {
        !matches!(
            decode_propvariant_type(self.vartype()),
            Some(
                PropVariantType::Empty
                    | PropVariantType::Null
                    | PropVariantType::I8
                    | PropVariantType::U8
                    | PropVariantType::I16
                    | PropVariantType::U16
                    | PropVariantType::I32
                    | PropVariantType::U32
                    | PropVariantType::Int
                    | PropVariantType::UInt
                    | PropVariantType::I64
                    | PropVariantType::U64
                    | PropVariantType::F32
                    | PropVariantType::F64
                    | PropVariantType::Bool
                    | PropVariantType::String
                    | PropVariantType::Guid
                    | PropVariantType::FileTime
                    | PropVariantType::Blob
                    | PropVariantType::Vector(
                        PropVariantVectorType::I8
                            | PropVariantVectorType::U8
                            | PropVariantVectorType::I16
                            | PropVariantVectorType::U16
                            | PropVariantVectorType::I32
                            | PropVariantVectorType::U32
                            | PropVariantVectorType::I64
                            | PropVariantVectorType::U64
                            | PropVariantVectorType::F32
                            | PropVariantVectorType::F64
                            | PropVariantVectorType::Bool
                            | PropVariantVectorType::String
                            | PropVariantVectorType::Guid
                            | PropVariantVectorType::FileTime
                    )
            )
        )
    }

    pub fn data(&self) -> result::Result<PropVariantData> {
        let typ = self.propvariant_type()?;
        let payload = unsafe { self.payload() };
        Ok(match typ {
            PropVariantType::Empty => PropVariantData::Empty,
            PropVariantType::Null => PropVariantData::Null,
            PropVariantType::I8 => PropVariantData::I8(unsafe { payload.cVal }),
            PropVariantType::U8 => PropVariantData::U8(unsafe { payload.bVal }),
            PropVariantType::I16 => PropVariantData::I16(unsafe { payload.iVal }),
            PropVariantType::U16 => PropVariantData::U16(unsafe { payload.uiVal }),
            PropVariantType::I32 => PropVariantData::I32(unsafe { payload.lVal }),
            PropVariantType::U32 => PropVariantData::U32(unsafe { payload.ulVal }),
            PropVariantType::I64 => PropVariantData::I64(unsafe { payload.hVal }),
            PropVariantType::U64 => PropVariantData::U64(unsafe { payload.uhVal }),
            PropVariantType::Int => PropVariantData::Int(unsafe { payload.intVal }),
            PropVariantType::UInt => PropVariantData::UInt(unsafe { payload.uintVal }),
            PropVariantType::F32 => PropVariantData::F32(unsafe { payload.fltVal }),
            PropVariantType::F64 => PropVariantData::F64(unsafe { payload.dblVal }),
            PropVariantType::Bool => {
                let value = unsafe { payload.boolVal.0 };
                if !matches!(value, 0 | -1) {
                    return Err(invalid_argument(format!(
                        "PROPVARIANT VT_BOOL payload must be 0 or -1, received {value}"
                    )));
                }
                PropVariantData::Bool(value == -1)
            }
            PropVariantType::String => {
                PropVariantData::String(read_wide_string(unsafe { payload.pwszVal })?)
            }
            PropVariantType::Guid => {
                let ptr = unsafe { payload.puuid };
                if ptr.is_null() {
                    return Err(invalid_argument("PROPVARIANT VT_CLSID pointer is null"));
                }
                PropVariantData::Guid(unsafe { *ptr })
            }
            PropVariantType::FileTime => {
                PropVariantData::FileTime(filetime_to_u64(unsafe { payload.filetime }))
            }
            PropVariantType::Blob => {
                let blob = unsafe { payload.blob };
                if blob.cbSize > 0 && blob.pBlobData.is_null() {
                    return Err(invalid_argument(
                        "PROPVARIANT VT_BLOB has a null pointer with non-zero length",
                    ));
                }
                PropVariantData::Blob(if blob.cbSize == 0 {
                    Vec::new()
                } else {
                    validate_contiguous_size(blob.cbSize as usize, 1, "PROPVARIANT blob")?;
                    unsafe {
                        std::slice::from_raw_parts(blob.pBlobData, blob.cbSize as usize).to_vec()
                    }
                })
            }
            PropVariantType::Vector(element) => {
                PropVariantData::Vector(read_propvariant_vector(payload, element)?)
            }
        })
    }

    pub(crate) fn validate_supported(&self) -> result::Result<()> {
        self.propvariant_type().map(|_| ())
    }

    pub(crate) fn raw(&self) -> *const PROPVARIANT {
        self.inner.raw.get()
    }

    pub(crate) fn raw_mut(&self) -> *mut PROPVARIANT {
        self.inner.raw.get()
    }

    unsafe fn set_vartype(&self, vartype: VARENUM) {
        unsafe { self.record_mut().vt = vartype };
    }
}

fn decode_propvariant_vector_type(vartype: u16) -> Option<PropVariantVectorType> {
    Some(match vartype {
        value if value == VT_I1.0 => PropVariantVectorType::I8,
        value if value == VT_UI1.0 => PropVariantVectorType::U8,
        value if value == VT_I2.0 => PropVariantVectorType::I16,
        value if value == VT_UI2.0 => PropVariantVectorType::U16,
        value if value == VT_I4.0 => PropVariantVectorType::I32,
        value if value == VT_UI4.0 => PropVariantVectorType::U32,
        value if value == VT_I8.0 => PropVariantVectorType::I64,
        value if value == VT_UI8.0 => PropVariantVectorType::U64,
        value if value == VT_R4.0 => PropVariantVectorType::F32,
        value if value == VT_R8.0 => PropVariantVectorType::F64,
        value if value == VT_BOOL.0 => PropVariantVectorType::Bool,
        value if value == VT_LPWSTR.0 => PropVariantVectorType::String,
        value if value == VT_CLSID.0 => PropVariantVectorType::Guid,
        value if value == VT_FILETIME.0 => PropVariantVectorType::FileTime,
        _ => return None,
    })
}

fn decode_propvariant_type(vartype: u16) -> Option<PropVariantType> {
    if vartype & VT_BYREF.0 != 0 {
        return None;
    }
    if vartype & VT_VECTOR.0 != 0 {
        if vartype & !(VT_VECTOR.0 | VT_TYPEMASK.0) != 0 {
            return None;
        }
        return decode_propvariant_vector_type(vartype & VT_TYPEMASK.0)
            .map(PropVariantType::Vector);
    }
    Some(match vartype {
        value if value == VT_EMPTY.0 => PropVariantType::Empty,
        value if value == VT_NULL.0 => PropVariantType::Null,
        value if value == VT_I1.0 => PropVariantType::I8,
        value if value == VT_UI1.0 => PropVariantType::U8,
        value if value == VT_I2.0 => PropVariantType::I16,
        value if value == VT_UI2.0 => PropVariantType::U16,
        value if value == VT_I4.0 => PropVariantType::I32,
        value if value == VT_UI4.0 => PropVariantType::U32,
        value if value == VT_I8.0 => PropVariantType::I64,
        value if value == VT_UI8.0 => PropVariantType::U64,
        value if value == VT_INT.0 => PropVariantType::Int,
        value if value == VT_UINT.0 => PropVariantType::UInt,
        value if value == VT_R4.0 => PropVariantType::F32,
        value if value == VT_R8.0 => PropVariantType::F64,
        value if value == VT_BOOL.0 => PropVariantType::Bool,
        value if value == VT_LPWSTR.0 => PropVariantType::String,
        value if value == VT_CLSID.0 => PropVariantType::Guid,
        value if value == VT_FILETIME.0 => PropVariantType::FileTime,
        value if value == VT_BLOB.0 => PropVariantType::Blob,
        _ => return None,
    })
}

fn propvariant_type(vartype: u16) -> result::Result<PropVariantType> {
    if let Some(typ) = decode_propvariant_type(vartype) {
        return Ok(typ);
    }
    if vartype & VT_BYREF.0 != 0 {
        return Err(invalid_argument(format!(
            "PROPVARIANT BYREF combinations are not supported (VARTYPE 0x{vartype:04x})"
        )));
    }
    if vartype & VT_VECTOR.0 != 0 {
        if vartype & !(VT_VECTOR.0 | VT_TYPEMASK.0) != 0 {
            return Err(invalid_argument(format!(
                "unsupported PROPVARIANT vector flags in VARTYPE 0x{vartype:04x}"
            )));
        }
        return propvariant_vector_type(vartype & VT_TYPEMASK.0).map(PropVariantType::Vector);
    }
    Err(invalid_argument(format!(
        "unsupported PROPVARIANT VARTYPE 0x{vartype:04x}"
    )))
}

fn propvariant_vector_type(vartype: u16) -> result::Result<PropVariantVectorType> {
    if let Some(typ) = decode_propvariant_vector_type(vartype) {
        return Ok(typ);
    }
    if vartype == VT_VARIANT.0 {
        return Err(invalid_argument(
            "nested VT_VECTOR | VT_VARIANT PROPVARIANT values are not supported",
        ));
    }
    Err(invalid_argument(format!(
        "unsupported PROPVARIANT vector element VARTYPE 0x{vartype:04x}"
    )))
}

fn write_propvariant_vector(
    output: &PropVariantValue,
    vector: PropVariantVector,
) -> result::Result<()> {
    unsafe {
        macro_rules! write_plain_vector {
            ($values:expr, $vt:expr, $ca:ident, $native:ty, $container:ident) => {{
                let values = $values;
                let count = u32::try_from(values.len())
                    .map_err(|_| invalid_argument("PROPVARIANT vector length exceeds u32"))?;
                let ptr = allocate_cotaskmem_slice::<$native>(values.len())?;
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(values.as_ptr(), ptr, values.len());
                }
                output.set_vartype(VARENUM(VT_VECTOR.0 | $vt.0));
                output.payload_mut().$ca = $container {
                    cElems: count,
                    pElems: ptr,
                };
            }};
        }
        match vector {
            PropVariantVector::I8(values) => {
                let count = u32::try_from(values.len())
                    .map_err(|_| invalid_argument("PROPVARIANT vector length exceeds u32"))?;
                let ptr = allocate_cotaskmem_slice::<i8>(values.len())?;
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(values.as_ptr(), ptr, values.len());
                }
                output.set_vartype(VARENUM(VT_VECTOR.0 | VT_I1.0));
                output.payload_mut().cac = CAC {
                    cElems: count,
                    pElems: windows_core::PSTR(ptr.cast()),
                };
            }
            PropVariantVector::U8(values) => {
                write_plain_vector!(values, VT_UI1, caub, u8, CAUB)
            }
            PropVariantVector::I16(values) => {
                write_plain_vector!(values, VT_I2, cai, i16, CAI)
            }
            PropVariantVector::U16(values) => {
                write_plain_vector!(values, VT_UI2, caui, u16, CAUI)
            }
            PropVariantVector::I32(values) => {
                write_plain_vector!(values, VT_I4, cal, i32, CAL)
            }
            PropVariantVector::U32(values) => {
                write_plain_vector!(values, VT_UI4, caul, u32, CAUL)
            }
            PropVariantVector::I64(values) => {
                write_plain_vector!(values, VT_I8, cah, i64, CAH)
            }
            PropVariantVector::U64(values) => {
                write_plain_vector!(values, VT_UI8, cauh, u64, CAUH)
            }
            PropVariantVector::F32(values) => {
                write_plain_vector!(values, VT_R4, caflt, f32, CAFLT)
            }
            PropVariantVector::F64(values) => {
                write_plain_vector!(values, VT_R8, cadbl, f64, CADBL)
            }
            PropVariantVector::Bool(values) => {
                let count = u32::try_from(values.len())
                    .map_err(|_| invalid_argument("PROPVARIANT vector length exceeds u32"))?;
                let ptr = allocate_cotaskmem_slice::<VARIANT_BOOL>(values.len())?;
                for (index, value) in values.iter().enumerate() {
                    ptr.add(index)
                        .write(VARIANT_BOOL(if *value { -1 } else { 0 }));
                }
                output.set_vartype(VARENUM(VT_VECTOR.0 | VT_BOOL.0));
                output.payload_mut().cabool = CABOOL {
                    cElems: count,
                    pElems: ptr,
                };
            }
            PropVariantVector::String(values) => {
                let count = u32::try_from(values.len())
                    .map_err(|_| invalid_argument("PROPVARIANT vector length exceeds u32"))?;
                let ptr = allocate_cotaskmem_slice::<PWSTR>(values.len())?;
                if !ptr.is_null() {
                    std::ptr::write_bytes(ptr, 0, values.len());
                }
                output.set_vartype(VARENUM(VT_VECTOR.0 | VT_LPWSTR.0));
                output.payload_mut().calpwstr = CALPWSTR {
                    cElems: count,
                    pElems: ptr,
                };
                for (index, value) in values.iter().enumerate() {
                    ptr.add(index).write(allocate_cotaskmem_wide(value)?);
                }
            }
            PropVariantVector::Guid(values) => {
                let count = u32::try_from(values.len())
                    .map_err(|_| invalid_argument("PROPVARIANT vector length exceeds u32"))?;
                let ptr = allocate_cotaskmem_slice::<GUID>(values.len())?;
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(values.as_ptr(), ptr, values.len());
                }
                output.set_vartype(VARENUM(VT_VECTOR.0 | VT_CLSID.0));
                output.payload_mut().cauuid = CACLSID {
                    cElems: count,
                    pElems: ptr,
                };
            }
            PropVariantVector::FileTime(values) => {
                let count = u32::try_from(values.len())
                    .map_err(|_| invalid_argument("PROPVARIANT vector length exceeds u32"))?;
                let ptr = allocate_cotaskmem_slice::<FILETIME>(values.len())?;
                for (index, value) in values.iter().enumerate() {
                    ptr.add(index).write(u64_to_filetime(*value));
                }
                output.set_vartype(VARENUM(VT_VECTOR.0 | VT_FILETIME.0));
                output.payload_mut().cafiletime = CAFILETIME {
                    cElems: count,
                    pElems: ptr,
                };
            }
        }
    }
    Ok(())
}

fn read_propvariant_vector(
    payload: &windows::Win32::System::Com::StructuredStorage::PROPVARIANT_0_0_0,
    typ: PropVariantVectorType,
) -> result::Result<PropVariantVector> {
    unsafe {
        macro_rules! read_plain_vector {
            ($ca:ident, $variant:ident, $native:ty) => {{
                let ca = payload.$ca;
                let length = validate_vector_pointer(ca.cElems, ca.pElems.cast::<$native>())?;
                PropVariantVector::$variant(if length == 0 {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(ca.pElems.cast::<$native>(), length).to_vec()
                })
            }};
        }
        Ok(match typ {
            PropVariantVectorType::I8 => {
                let ca = payload.cac;
                let length = validate_vector_pointer(ca.cElems, ca.pElems.0.cast::<i8>())?;
                PropVariantVector::I8(if length == 0 {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(ca.pElems.0.cast::<i8>(), length).to_vec()
                })
            }
            PropVariantVectorType::U8 => read_plain_vector!(caub, U8, u8),
            PropVariantVectorType::I16 => read_plain_vector!(cai, I16, i16),
            PropVariantVectorType::U16 => read_plain_vector!(caui, U16, u16),
            PropVariantVectorType::I32 => read_plain_vector!(cal, I32, i32),
            PropVariantVectorType::U32 => read_plain_vector!(caul, U32, u32),
            PropVariantVectorType::I64 => read_plain_vector!(cah, I64, i64),
            PropVariantVectorType::U64 => read_plain_vector!(cauh, U64, u64),
            PropVariantVectorType::F32 => read_plain_vector!(caflt, F32, f32),
            PropVariantVectorType::F64 => read_plain_vector!(cadbl, F64, f64),
            PropVariantVectorType::Bool => {
                let ca = payload.cabool;
                let length = validate_vector_pointer(ca.cElems, ca.pElems)?;
                let mut values = Vec::with_capacity(length);
                let elements = if length == 0 {
                    &[]
                } else {
                    std::slice::from_raw_parts(ca.pElems, length)
                };
                for value in elements {
                    if !matches!(value.0, 0 | -1) {
                        return Err(invalid_argument(format!(
                            "PROPVARIANT vector VT_BOOL element must be 0 or -1, received {}",
                            value.0
                        )));
                    }
                    values.push(value.0 == -1);
                }
                PropVariantVector::Bool(values)
            }
            PropVariantVectorType::String => {
                let ca = payload.calpwstr;
                let length = validate_vector_pointer(ca.cElems, ca.pElems)?;
                let mut values = Vec::with_capacity(length);
                let elements = if length == 0 {
                    &[]
                } else {
                    std::slice::from_raw_parts(ca.pElems, length)
                };
                for value in elements {
                    values.push(read_wide_string(*value)?);
                }
                PropVariantVector::String(values)
            }
            PropVariantVectorType::Guid => {
                let ca = payload.cauuid;
                let length = validate_vector_pointer(ca.cElems, ca.pElems)?;
                PropVariantVector::Guid(if length == 0 {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(ca.pElems, length).to_vec()
                })
            }
            PropVariantVectorType::FileTime => {
                let ca = payload.cafiletime;
                let length = validate_vector_pointer(ca.cElems, ca.pElems)?;
                let elements = if length == 0 {
                    &[]
                } else {
                    std::slice::from_raw_parts(ca.pElems, length)
                };
                PropVariantVector::FileTime(elements.iter().copied().map(filetime_to_u64).collect())
            }
        })
    }
}

fn validate_vector_pointer<T>(count: u32, ptr: *const T) -> result::Result<usize> {
    let length = count as usize;
    validate_contiguous_size(length, std::mem::size_of::<T>(), "PROPVARIANT vector")?;
    validate_data_pointer(
        length,
        ptr.cast_mut().cast(),
        std::mem::align_of::<T>(),
        "PROPVARIANT vector",
    )?;
    Ok(length)
}

fn validate_contiguous_size(
    length: usize,
    element_size: usize,
    name: &str,
) -> result::Result<usize> {
    let byte_length = length
        .checked_mul(element_size)
        .ok_or_else(|| invalid_argument(format!("{name} byte length overflows")))?;
    if byte_length > isize::MAX as usize {
        return Err(invalid_argument(format!(
            "{name} byte length exceeds the addressable slice limit"
        )));
    }
    Ok(byte_length)
}

fn validate_data_pointer(
    length: usize,
    ptr: *mut c_void,
    alignment: usize,
    name: &str,
) -> result::Result<()> {
    if length == 0 {
        return Ok(());
    }
    if ptr.is_null() {
        return Err(invalid_argument(format!(
            "{name} has a null pointer with non-zero length"
        )));
    }
    if ptr as usize % alignment != 0 {
        return Err(invalid_argument(format!(
            "{name} pointer does not satisfy {alignment}-byte alignment"
        )));
    }
    Ok(())
}

/// The sole release obligation for a file or stream. Copies passed to SetData
/// are borrowed descriptors, never additional owners of the same file.
pub(super) struct OwnedMedium {
    raw: STGMEDIUM,
    owner: Option<(ThreadId, usize)>,
}

impl OwnedMedium {
    fn apartment() -> result::Result<(ThreadId, usize)> {
        Ok((
            thread::current().id(),
            unsafe { CoGetContextToken() }.map_err(result::Error::WindowsError)?,
        ))
    }

    pub(super) fn file(path: &str) -> result::Result<Self> {
        if !std::path::Path::new(path).is_absolute() {
            return Err(invalid_argument("TYMED_FILE requires an absolute path"));
        }
        Ok(Self {
            raw: STGMEDIUM {
                tymed: TYMED_FILE.0 as u32,
                u: STGMEDIUM_0 {
                    lpszFileName: allocate_cotaskmem_wide(path)?,
                },
                ..Default::default()
            },
            owner: None,
        })
    }

    pub(super) fn stream(source: &IUnknown) -> result::Result<Self> {
        let owner = Self::apartment()?;
        let stream = source
            .cast::<IStream>()
            .map_err(result::Error::WindowsError)?;
        Ok(Self {
            raw: STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: STGMEDIUM_0 {
                    pstm: ManuallyDrop::new(Some(stream)),
                },
                ..Default::default()
            },
            owner: Some(owner),
        })
    }

    pub(super) fn adopt(raw: &mut STGMEDIUM) -> result::Result<Self> {
        let owner = if raw.tymed == TYMED_ISTREAM.0 as u32 {
            if unsafe { raw.u.pstm.is_none() } {
                return Err(invalid_argument("TYMED_ISTREAM returned a null stream"));
            }
            Some(Self::apartment()?)
        } else if raw.tymed == TYMED_FILE.0 as u32 {
            let path = read_wide_string(unsafe { raw.u.lpszFileName })?;
            if !std::path::Path::new(&path).is_absolute() {
                return Err(invalid_argument("TYMED_FILE returned an invalid path"));
            }
            None
        } else {
            return Err(invalid_argument("Unsupported STGMEDIUM tymed"));
        };
        Ok(Self {
            raw: std::mem::take(raw),
            owner,
        })
    }

    pub(super) fn tymed(&self) -> u32 {
        self.raw.tymed
    }

    pub(super) fn borrow(&self) -> result::Result<STGMEDIUM> {
        if let Some(owner) = self.owner
            && Self::apartment()? != owner
        {
            return Err(invalid_argument(
                "IStream requires its owning COM apartment",
            ));
        }
        Ok(self.raw.clone())
    }

    pub(super) fn to_stream(&self) -> result::Result<IUnknown> {
        if self.owner.is_none() {
            return Err(invalid_argument("Expected TYMED_ISTREAM"));
        }
        let raw = self.borrow()?;
        let stream = unsafe { raw.u.pstm.as_ref() }.expect("validated stream");
        // Keep the IStream vtable, not the canonical IUnknown pointer.
        Ok(stream.clone().into())
    }

    pub(super) fn file_path(&self) -> result::Result<String> {
        if self.raw.tymed != TYMED_FILE.0 as u32 {
            return Err(invalid_argument("Expected TYMED_FILE"));
        }
        read_wide_string(unsafe { self.raw.u.lpszFileName })
    }
}

impl Drop for OwnedMedium {
    fn drop(&mut self) {
        // Host finalizers must route streams back to their owner. Never call
        // through an apartment pointer after its context has been torn down.
        if self.owner.is_none() || Self::apartment().ok() == self.owner {
            unsafe { ReleaseStgMedium(&mut self.raw) };
        }
    }
}

fn allocate_cotaskmem_wide(value: &str) -> result::Result<PWSTR> {
    if value.encode_utf16().any(|unit| unit == 0) {
        return Err(invalid_argument(
            "LPWSTR values cannot contain embedded NUL characters",
        ));
    }
    let bytes = validate_contiguous_size(value.encode_utf16().count() + 1, 2, "LPWSTR")?;
    let ptr = unsafe { CoTaskMemAlloc(bytes) }.cast::<u16>();
    if ptr.is_null() {
        return Err(out_of_memory("CoTaskMemAlloc failed for LPWSTR"));
    }
    for (index, unit) in value.encode_utf16().chain(Some(0)).enumerate() {
        unsafe { ptr.add(index).write(unit) };
    }
    Ok(PWSTR(ptr))
}

fn read_wide_string(value: PWSTR) -> result::Result<String> {
    if value.is_null() {
        return Ok(String::new());
    }
    let mut length = 0usize;
    unsafe {
        while *value.0.add(length) != 0 {
            length = length
                .checked_add(1)
                .ok_or_else(|| invalid_argument("PROPVARIANT string length overflows"))?;
        }
        String::from_utf16(std::slice::from_raw_parts(value.0, length))
            .map_err(|_| invalid_argument("PROPVARIANT string is not valid UTF-16"))
    }
}

fn allocate_cotaskmem_bytes(value: &[u8]) -> result::Result<*mut u8> {
    if value.is_empty() {
        return Ok(std::ptr::null_mut());
    }
    let ptr = unsafe { CoTaskMemAlloc(value.len()) }.cast::<u8>();
    if ptr.is_null() {
        return Err(out_of_memory("CoTaskMemAlloc failed for PROPVARIANT blob"));
    }
    unsafe { std::ptr::copy_nonoverlapping(value.as_ptr(), ptr, value.len()) };
    Ok(ptr)
}

unsafe fn allocate_cotaskmem_slice<T>(length: usize) -> result::Result<*mut T> {
    if length == 0 {
        return Ok(std::ptr::null_mut());
    }
    let bytes = validate_contiguous_size(length, std::mem::size_of::<T>(), "PROPVARIANT vector")?;
    let ptr = unsafe { CoTaskMemAlloc(bytes) }.cast::<T>();
    if ptr.is_null() {
        Err(out_of_memory(
            "CoTaskMemAlloc failed for PROPVARIANT vector",
        ))
    } else {
        Ok(ptr)
    }
}

fn u64_to_filetime(value: u64) -> FILETIME {
    FILETIME {
        dwLowDateTime: value as u32,
        dwHighDateTime: (value >> 32) as u32,
    }
}

fn filetime_to_u64(value: FILETIME) -> u64 {
    u64::from(value.dwLowDateTime) | (u64::from(value.dwHighDateTime) << 32)
}

pub(crate) fn cleanup_safearray(raw: *mut c_void) {
    if !raw.is_null() {
        let _ = unsafe { SafeArrayDestroy(raw.cast()) };
    }
}

pub(crate) fn cleanup_variant(raw: *mut c_void) {
    if !raw.is_null() {
        let _ = unsafe { VariantClear(raw.cast()) };
    }
}

pub(crate) fn cleanup_propvariant(raw: *mut c_void) {
    if !raw.is_null() {
        let _ = unsafe { PropVariantClear(raw.cast()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};

    unsafe fn variant_i32(raw: *const VARIANT) -> i32 {
        let record = unsafe {
            &*((&(*raw).Anonymous.Anonymous as *const ManuallyDrop<VARIANT_0_0>)
                .cast::<VARIANT_0_0>())
        };
        assert_eq!(record.vt, VT_I4);
        unsafe { record.Anonymous.lVal }
    }

    #[test]
    fn automation_compound_abi_matches_windows_rs() {
        assert_eq!(offset_of!(DISPPARAMS, rgvarg), 0);
        assert_eq!(
            offset_of!(DISPPARAMS, rgdispidNamedArgs),
            size_of::<usize>()
        );
        assert_eq!(offset_of!(DISPPARAMS, cArgs), size_of::<usize>() * 2);
        assert_eq!(
            offset_of!(DISPPARAMS, cNamedArgs),
            size_of::<usize>() * 2 + 4
        );

        assert_eq!(offset_of!(EXCEPINFO, wCode), 0);
        assert_eq!(offset_of!(EXCEPINFO, wReserved), 2);
        assert_eq!(offset_of!(EXCEPINFO, bstrSource), size_of::<usize>());
        assert_eq!(
            offset_of!(EXCEPINFO, bstrDescription),
            size_of::<usize>() * 2
        );
        assert_eq!(offset_of!(EXCEPINFO, bstrHelpFile), size_of::<usize>() * 3);
        assert_eq!(offset_of!(EXCEPINFO, dwHelpContext), size_of::<usize>() * 4);

        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!((size_of::<DISPPARAMS>(), align_of::<DISPPARAMS>()), (24, 8));
            assert_eq!((size_of::<EXCEPINFO>(), align_of::<EXCEPINFO>()), (64, 8));
            assert_eq!(offset_of!(EXCEPINFO, pvReserved), 40);
            assert_eq!(offset_of!(EXCEPINFO, pfnDeferredFillIn), 48);
            assert_eq!(offset_of!(EXCEPINFO, scode), 56);
        }
        #[cfg(target_pointer_width = "32")]
        {
            assert_eq!((size_of::<DISPPARAMS>(), align_of::<DISPPARAMS>()), (16, 4));
            assert_eq!((size_of::<EXCEPINFO>(), align_of::<EXCEPINFO>()), (32, 4));
            assert_eq!(offset_of!(EXCEPINFO, pvReserved), 20);
            assert_eq!(offset_of!(EXCEPINFO, pfnDeferredFillIn), 24);
            assert_eq!(offset_of!(EXCEPINFO, scode), 28);
        }
    }

    #[test]
    fn dispatch_params_reverses_arguments_and_named_dispids_in_stable_storage() {
        let value = DispatchParamsValue::new(
            &[
                VariantValue::from_i32(10),
                VariantValue::from_i32(20),
                VariantValue::from_i32(30),
            ],
            &[100, 200],
        )
        .unwrap();
        let raw = unsafe { &*value.raw_mut() };
        assert_eq!((raw.cArgs, raw.cNamedArgs), (3, 2));
        assert!(!raw.rgvarg.is_null());
        assert!(!raw.rgdispidNamedArgs.is_null());
        assert_eq!(
            unsafe { std::slice::from_raw_parts(raw.rgdispidNamedArgs, raw.cNamedArgs as usize) },
            &[200, 100]
        );
        assert_eq!(unsafe { variant_i32(raw.rgvarg) }, 30);
        assert_eq!(unsafe { variant_i32(raw.rgvarg.add(1)) }, 20);
        assert_eq!(unsafe { variant_i32(raw.rgvarg.add(2)) }, 10);
        assert_eq!(
            unsafe { raw.rgvarg.add(1).byte_offset_from(raw.rgvarg) },
            size_of::<VARIANT>() as isize
        );

        let clone = value.clone();
        assert_eq!(clone.raw_mut(), value.raw_mut());
        assert_eq!(clone.named_dispids(), [100, 200]);
        assert!(DispatchParamsValue::new(&[VariantValue::empty()], &[1, 2]).is_err());
    }

    #[test]
    fn variant_bool_uses_automation_true() {
        let value = VariantValue::from_bool(true);
        assert_eq!(value.vartype(), VT_BOOL.0);
        assert!(matches!(value.data().unwrap(), VariantData::Bool(true)));
        assert_eq!(unsafe { value.payload().boolVal.0 }, -1);
    }

    #[test]
    fn automation_scalars_preserve_exact_native_values() {
        for value in [
            VariantValue::date(-657434.75).unwrap(),
            VariantValue::currency(i64::MIN),
            VariantValue::decimal(28, true, u32::MAX, u64::MAX).unwrap(),
            VariantValue::error(i32::MAX),
            VariantValue::missing(),
        ] {
            assert!(!value.may_hold_com_interfaces());
            let copy = unsafe { VariantValue::from_owned_raw(value.copy_raw().unwrap()) }.unwrap();
            assert_eq!(copy.vartype(), value.vartype());
            match copy.data().unwrap() {
                VariantData::Date(date) => assert_eq!(date, -657434.75),
                VariantData::Currency(cy) => assert_eq!(cy, i64::MIN),
                VariantData::Decimal {
                    scale,
                    sign,
                    hi32,
                    lo64,
                } => {
                    assert_eq!((scale, sign, hi32, lo64), (28, true, u32::MAX, u64::MAX));
                    let bytes = unsafe { std::slice::from_raw_parts(copy.raw().cast::<u8>(), 16) };
                    assert_eq!(&bytes[..4], &[14, 0, 28, 0x80]);
                }
                VariantData::Error(code) => assert!(matches!(code, i32::MAX | -2147352572)),
                other => panic!("unexpected {other:?}"),
            }
            let mut raw = copy.copy_raw().unwrap();
            unsafe { VariantClear(&mut raw) }.unwrap();
        }
        for date in [f64::NAN, f64::INFINITY, -657435.0, 2958466.0] {
            assert!(VariantValue::date(date).is_err());
        }
        assert!(VariantValue::decimal(29, false, 0, 0).is_err());
        let invalid = VariantValue::decimal(0, false, 0, 0).unwrap();
        unsafe {
            (*invalid.raw_mut())
                .Anonymous
                .decVal
                .Anonymous1
                .Anonymous
                .sign = 1
        };
        assert!(invalid.validate_supported().is_err());
    }

    #[test]
    fn byref_and_next_unsupported_variant_fail_closed() {
        assert!(variant_type(VT_BYREF.0 | VT_I4.0).is_err());
        assert!(variant_type(windows::Win32::System::Variant::VT_RECORD.0).is_err());
    }

    #[test]
    fn safearray_preserves_bounds_and_typed_elements() {
        let array = SafeArrayValue::new(
            SafeArrayElementType::I32,
            vec![
                SafeArrayBound::new(-2, 2).unwrap(),
                SafeArrayBound::new(5, 2).unwrap(),
            ],
            vec![
                SafeArrayElementValue::I32(1),
                SafeArrayElementValue::I32(2),
                SafeArrayElementValue::I32(3),
                SafeArrayElementValue::I32(4),
            ],
        )
        .unwrap();
        let native = array.lock_native().unwrap();
        let (mut lower, mut upper) = unsafe {
            (
                SafeArrayGetLBound(native.as_raw(), 1).unwrap(),
                SafeArrayGetUBound(native.as_raw(), 1).unwrap(),
            )
        };
        assert_eq!((lower, upper), (-2, -1));
        (lower, upper) = unsafe {
            (
                SafeArrayGetLBound(native.as_raw(), 2).unwrap(),
                SafeArrayGetUBound(native.as_raw(), 2).unwrap(),
            )
        };
        assert_eq!((lower, upper), (5, 6));
        drop(native);
        assert_eq!(array.bounds()[0], SafeArrayBound::new(-2, 2).unwrap());
        assert_eq!(array.bounds()[1], SafeArrayBound::new(5, 2).unwrap());
        assert!(matches!(
            array.elements().unwrap().as_slice(),
            [
                SafeArrayElementValue::I32(1),
                SafeArrayElementValue::I32(2),
                SafeArrayElementValue::I32(3),
                SafeArrayElementValue::I32(4)
            ]
        ));
    }

    #[test]
    fn safearray_rejects_mismatched_elements_and_rank() {
        assert!(
            SafeArrayValue::new(
                SafeArrayElementType::I32,
                vec![SafeArrayBound::new(0, 1).unwrap()],
                vec![SafeArrayElementValue::U32(1)],
            )
            .is_err()
        );
        assert!(SafeArrayValue::new(SafeArrayElementType::I32, vec![], vec![],).is_err());
        assert!(SafeArrayBound::new(i32::MAX, 2).is_err());
        assert!(SafeArrayBound::new(i32::MIN, 0).is_err());
    }

    #[test]
    fn propvariant_scalar_owned_and_vector_values_roundtrip() {
        let string = PropVariantValue::from_string("dynwinrt").unwrap();
        assert!(matches!(
            string.data().unwrap(),
            PropVariantData::String(value) if value == "dynwinrt"
        ));

        let guid = GUID::from_u128(0x11223344_5566_7788_99aa_bbccddeeff00);
        let vector = PropVariantValue::from_vector(PropVariantVector::Guid(vec![guid])).unwrap();
        assert!(matches!(
            vector.data().unwrap(),
            PropVariantData::Vector(PropVariantVector::Guid(values)) if values == vec![guid]
        ));

        let bools = PropVariantValue::from_vector(PropVariantVector::Bool(Vec::new())).unwrap();
        assert!(matches!(
            bools.data().unwrap(),
            PropVariantData::Vector(PropVariantVector::Bool(values)) if values.is_empty()
        ));
        let strings = PropVariantValue::from_vector(PropVariantVector::String(Vec::new())).unwrap();
        assert!(matches!(
            strings.data().unwrap(),
            PropVariantData::Vector(PropVariantVector::String(values)) if values.is_empty()
        ));
        let filetimes =
            PropVariantValue::from_vector(PropVariantVector::FileTime(Vec::new())).unwrap();
        assert!(matches!(
            filetimes.data().unwrap(),
            PropVariantData::Vector(PropVariantVector::FileTime(values)) if values.is_empty()
        ));
    }

    #[test]
    fn propvariant_vectors_copy_native_elements_and_use_null_empty_storage() {
        macro_rules! check {
            ($kind:ident, $field:ident, $values:expr) => {{
                let expected = $values;
                let value = PropVariantValue::from_vector(PropVariantVector::$kind(expected.clone())).unwrap();
                let copied = value.data().unwrap();
                drop(value);
                assert!(matches!(copied, PropVariantData::Vector(PropVariantVector::$kind(v)) if v == expected));
                let empty = PropVariantValue::from_vector(PropVariantVector::$kind(vec![])).unwrap();
                let ca = unsafe { empty.payload().$field };
                assert_eq!(ca.cElems, 0);
                assert!(ca.pElems.is_null());
                assert!(matches!(empty.data().unwrap(), PropVariantData::Vector(PropVariantVector::$kind(v)) if v.is_empty()));
            }};
        }
        check!(String, calpwstr, vec![String::new(), "a\u{1f600}".into()]);
        check!(U8, caub, vec![0, u8::MAX]);
        check!(I32, cal, vec![i32::MIN, i32::MAX]);
        check!(U32, caul, vec![0, u32::MAX]);
        check!(I64, cah, vec![i64::MIN, i64::MAX]);
        check!(U64, cauh, vec![0, u64::MAX]);
        check!(F64, cadbl, vec![-1.5, f64::MAX]);
        check!(Bool, cabool, vec![true, false]);
        check!(FileTime, cafiletime, vec![0, u64::MAX]);
        check!(
            Guid,
            cauuid,
            vec![GUID::from_u128(1), GUID::from_u128(u128::MAX)]
        );
        assert!(validate_vector_pointer::<u64>(1, std::ptr::null()).is_err());
        assert!(validate_vector_pointer::<u64>(1, std::ptr::dangling::<u8>().cast()).is_err());
        assert!(unsafe { allocate_cotaskmem_slice::<GUID>(usize::MAX) }.is_err());
    }

    #[test]
    fn propvariant_nested_vector_fails_closed() {
        assert!(propvariant_type(VT_VECTOR.0 | VT_VARIANT.0).is_err());
        assert!(propvariant_type(windows::Win32::System::Variant::VT_STREAM.0).is_err());
    }

    #[test]
    fn propvariant_strings_reject_embedded_nuls() {
        assert!(PropVariantValue::from_string("before\0after").is_err());
        assert!(
            PropVariantValue::from_vector(PropVariantVector::String(vec![
                "valid".into(),
                "bad\0value".into(),
            ]))
            .is_err()
        );
    }

    #[test]
    fn reentrant_locks_allow_same_thread_and_fail_closed_cross_thread_during_native_call() {
        let sa = SafeArrayValue::new(
            SafeArrayElementType::I32,
            vec![SafeArrayBound::new(0, 2).unwrap()],
            vec![
                SafeArrayElementValue::I32(10),
                SafeArrayElementValue::I32(20),
            ],
        )
        .unwrap();
        let var = VariantValue::from_safe_array(&sa).unwrap();
        let dp = DispatchParamsValue::new(std::slice::from_ref(&var), &[]).unwrap();

        // Hold native-call locks on the current thread
        let _sa_guard = sa.lock_native().unwrap();
        let _var_guard = var.lock_native().unwrap();
        let _dp_guard = dp.lock_native().unwrap();

        // Same-thread reentrant reads succeed immediately
        assert_eq!(sa.elements().unwrap().len(), 2);
        assert!(matches!(var.data().unwrap(), VariantData::SafeArray(_)));
        let copied = var.copy_raw().unwrap();
        let _ = unsafe { VariantClear(&mut { copied }) };
        assert_eq!(dp.arguments().unwrap().len(), 1);

        // Cross-thread reads fail closed immediately (no hang / deadlock!)
        let sa_ptr = &sa as *const SafeArrayValue as usize;
        let var_ptr = &var as *const VariantValue as usize;
        let dp_ptr = &dp as *const DispatchParamsValue as usize;
        let worker = std::thread::spawn(move || {
            let sa_ref = unsafe { &*(sa_ptr as *const SafeArrayValue) };
            let var_ref = unsafe { &*(var_ptr as *const VariantValue) };
            let dp_ref = unsafe { &*(dp_ptr as *const DispatchParamsValue) };
            let e1 = sa_ref.elements().unwrap_err();
            assert!(e1.message().contains("active native COM call"));
            let e2 = var_ref.data().unwrap_err();
            assert!(e2.message().contains("active native COM call"));
            let e3 = var_ref.copy_raw().unwrap_err();
            assert!(e3.message().contains("active native COM call"));
            let e4 = dp_ref.arguments().unwrap_err();
            assert!(e4.message().contains("active native COM call"));
        });
        worker.join().unwrap();
    }

    #[test]
    fn reentrant_native_call_escalation_wakes_and_fails_closed_waiting_threads() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let lock = Arc::new(ReentrantThreadLock::new("SAFEARRAY"));
        let read_guard = lock.lock().unwrap();

        let (done_tx1, done_rx1) = mpsc::channel();
        let waiter_lock1 = Arc::clone(&lock);
        let waiter1 = std::thread::spawn(move || {
            let result = waiter_lock1.lock();
            let _ = done_tx1.send(result.err().map(|err| err.message()));
        });

        let (done_tx2, done_rx2) = mpsc::channel();
        let waiter_lock2 = Arc::clone(&lock);
        let waiter2 = std::thread::spawn(move || {
            let result = waiter_lock2.lock_for_native_call();
            let _ = done_tx2.send(result.err().map(|err| err.message()));
        });

        // Deterministically wait until both contenders are parked on the Condvar.
        let deadline = Instant::now() + Duration::from_secs(5);
        while lock.waiter_count() < 2 {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for contender threads to park on ReentrantThreadLock"
            );
            std::thread::yield_now();
        }

        // Reentrantly escalate native_call_depth 0 -> 1 on Thread A; both parked
        // waiters must wake promptly and fail closed while Thread A still holds
        // both guards.
        let native_guard = lock.lock_for_native_call().unwrap();

        for (label, rx) in [("ordinary lock", done_rx1), ("native call lock", done_rx2)] {
            let msg = rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap_or_else(|_| {
                    panic!("{label} contender did not wake promptly on 0 -> 1 native_call_depth escalation")
                })
                .unwrap_or_else(|| panic!("{label} contender unexpectedly acquired lock"));
            assert!(
                msg.contains("active native COM call"),
                "unexpected error for {label}: {msg}"
            );
        }

        waiter1.join().unwrap();
        waiter2.join().unwrap();
        drop(native_guard);
        drop(read_guard);
    }

    #[test]
    fn variant_and_dispatch_params_may_hold_com_interfaces_is_zero_callback_and_accurate() {
        use std::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};
        use windows::Win32::Foundation::{E_NOINTERFACE, E_NOTIMPL, E_POINTER};
        use windows::Win32::System::Com::{IDispatch_Vtbl, ITypeInfo};
        use windows::Win32::System::Variant::VT_DATE;
        use windows_core::{HRESULT, IUnknown_Vtbl, PCWSTR};

        #[repr(C)]
        struct ProbeDispatch {
            vtable: *const IDispatch_Vtbl,
            ref_count: AtomicU32,
            qi_calls: Arc<AtomicU32>,
            addref_calls: Arc<AtomicU32>,
            release_calls: Arc<AtomicU32>,
        }

        unsafe extern "system" fn probe_qi(
            this: *mut c_void,
            iid: *const GUID,
            out: *mut *mut c_void,
        ) -> HRESULT {
            let obj = unsafe { &*this.cast::<ProbeDispatch>() };
            obj.qi_calls.fetch_add(1, AtomicOrdering::SeqCst);
            if out.is_null() {
                return E_POINTER;
            }
            if !iid.is_null() {
                let requested = unsafe { *iid };
                if requested == IUnknown::IID || requested == IDispatch::IID {
                    unsafe {
                        probe_addref(this);
                        *out = this;
                    }
                    return HRESULT(0);
                }
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }

        unsafe extern "system" fn probe_addref(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<ProbeDispatch>() };
            obj.addref_calls.fetch_add(1, AtomicOrdering::SeqCst);
            obj.ref_count.fetch_add(1, AtomicOrdering::SeqCst) + 1
        }

        unsafe extern "system" fn probe_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<ProbeDispatch>() };
            obj.release_calls.fetch_add(1, AtomicOrdering::SeqCst);
            let remaining = obj.ref_count.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if remaining == 0 {
                drop(unsafe { Box::from_raw(this.cast::<ProbeDispatch>()) });
            }
            remaining
        }

        unsafe extern "system" fn probe_get_type_info_count(
            _this: *mut c_void,
            pctinfo: *mut u32,
        ) -> HRESULT {
            if !pctinfo.is_null() {
                unsafe { *pctinfo = 0 };
            }
            E_NOTIMPL
        }

        unsafe extern "system" fn probe_get_type_info(
            _this: *mut c_void,
            _itinfo: u32,
            _lcid: u32,
            pptinfo: *mut *mut c_void,
        ) -> HRESULT {
            if !pptinfo.is_null() {
                unsafe { *pptinfo = std::ptr::null_mut() };
            }
            let _ = std::mem::size_of::<ITypeInfo>();
            E_NOTIMPL
        }

        unsafe extern "system" fn probe_get_ids_of_names(
            _this: *mut c_void,
            _riid: *const GUID,
            _rgsznames: *const PCWSTR,
            _cnames: u32,
            _lcid: u32,
            _rgdispid: *mut i32,
        ) -> HRESULT {
            E_NOTIMPL
        }

        unsafe extern "system" fn probe_invoke(
            _this: *mut c_void,
            _dispidmember: i32,
            _riid: *const GUID,
            _lcid: u32,
            _wflags: windows::Win32::System::Com::DISPATCH_FLAGS,
            _pdispparams: *const DISPPARAMS,
            _pvarresult: *mut VARIANT,
            _pexcepinfo: *mut EXCEPINFO,
            _puargerr: *mut u32,
        ) -> HRESULT {
            E_NOTIMPL
        }

        static PROBE_DISPATCH_VTBL: IDispatch_Vtbl = IDispatch_Vtbl {
            base__: IUnknown_Vtbl {
                QueryInterface: probe_qi,
                AddRef: probe_addref,
                Release: probe_release,
            },
            GetTypeInfoCount: probe_get_type_info_count,
            GetTypeInfo: probe_get_type_info,
            GetIDsOfNames: probe_get_ids_of_names,
            Invoke: probe_invoke,
        };

        let qi_calls = Arc::new(AtomicU32::new(0));
        let addref_calls = Arc::new(AtomicU32::new(0));
        let release_calls = Arc::new(AtomicU32::new(0));
        let raw = Box::into_raw(Box::new(ProbeDispatch {
            vtable: &PROBE_DISPATCH_VTBL,
            ref_count: AtomicU32::new(1),
            qi_calls: Arc::clone(&qi_calls),
            addref_calls: Arc::clone(&addref_calls),
            release_calls: Arc::clone(&release_calls),
        }))
        .cast::<c_void>();
        let unk = unsafe { IUnknown::from_raw(raw) };

        // Scalars & null interface variants -> false
        assert!(!VariantValue::empty().may_hold_com_interfaces());
        assert!(!VariantValue::null().may_hold_com_interfaces());
        assert!(!VariantValue::from_i32(7).may_hold_com_interfaces());
        assert!(
            !VariantValue::from_bstr("hi")
                .unwrap()
                .may_hold_com_interfaces()
        );
        let var_unk_null = VariantValue::from_unknown(None);
        let var_disp_null = VariantValue::from_dispatch(None).unwrap();
        assert!(!var_unk_null.may_hold_com_interfaces());
        assert!(!var_disp_null.may_hold_com_interfaces());

        // Non-null VT_UNKNOWN / VT_DISPATCH -> true with ZERO COM callbacks!
        let var_unk = VariantValue::from_unknown(Some(&unk));
        let var_disp = VariantValue::from_dispatch(Some(&unk)).unwrap();
        let dp_null_only = DispatchParamsValue::new(
            &[
                var_unk_null.clone(),
                var_disp_null.clone(),
                VariantValue::from_i32(7),
            ],
            &[],
        )
        .unwrap();
        let dp_with_com =
            DispatchParamsValue::new(&[var_unk_null.clone(), var_unk.clone()], &[]).unwrap();

        qi_calls.store(0, AtomicOrdering::SeqCst);
        addref_calls.store(0, AtomicOrdering::SeqCst);
        release_calls.store(0, AtomicOrdering::SeqCst);

        assert!(var_unk.may_hold_com_interfaces());
        assert!(var_disp.may_hold_com_interfaces());
        assert!(!dp_null_only.may_hold_com_interfaces());
        assert!(dp_with_com.may_hold_com_interfaces());

        assert_eq!(qi_calls.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(addref_calls.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(release_calls.load(AtomicOrdering::SeqCst), 0);

        // Scalar SAFEARRAY in VARIANT -> false
        let sa_i32 = SafeArrayValue::new(
            SafeArrayElementType::I32,
            vec![SafeArrayBound::new(0, 2).unwrap()],
            vec![SafeArrayElementValue::I32(1), SafeArrayElementValue::I32(2)],
        )
        .unwrap();
        assert!(
            !VariantValue::from_safe_array(&sa_i32)
                .unwrap()
                .may_hold_com_interfaces()
        );

        // Empty 1D and 2D SAFEARRAY(VARIANT) / SAFEARRAY(UNKNOWN) in VARIANT -> false
        let sa_empty_var_1d = SafeArrayValue::new(
            SafeArrayElementType::Variant,
            vec![SafeArrayBound::new(0, 0).unwrap()],
            vec![],
        )
        .unwrap();
        let sa_empty_var_2d = SafeArrayValue::new(
            SafeArrayElementType::Variant,
            vec![
                SafeArrayBound::new(0, 3).unwrap(),
                SafeArrayBound::new(0, 0).unwrap(),
            ],
            vec![],
        )
        .unwrap();
        let sa_empty_unk = SafeArrayValue::new(
            SafeArrayElementType::Unknown,
            vec![SafeArrayBound::new(0, 0).unwrap()],
            vec![],
        )
        .unwrap();
        assert!(
            !VariantValue::from_safe_array(&sa_empty_var_1d)
                .unwrap()
                .may_hold_com_interfaces()
        );
        assert!(
            !VariantValue::from_safe_array(&sa_empty_var_2d)
                .unwrap()
                .may_hold_com_interfaces()
        );
        assert!(
            !VariantValue::from_safe_array(&sa_empty_unk)
                .unwrap()
                .may_hold_com_interfaces()
        );

        // Pure-scalar / null-interface / nested pure-scalar SAFEARRAY(VARIANT) -> false (zero callbacks!)
        let sa_scalar_var = SafeArrayValue::new(
            SafeArrayElementType::Variant,
            vec![SafeArrayBound::new(0, 2).unwrap()],
            vec![
                SafeArrayElementValue::Variant(VariantValue::from_i32(7)),
                SafeArrayElementValue::Variant(VariantValue::from_unknown(None)),
            ],
        )
        .unwrap();
        let var_nested_scalar = VariantValue::from_safe_array(&sa_scalar_var).unwrap();
        let sa_nested_scalar = SafeArrayValue::new(
            SafeArrayElementType::Variant,
            vec![SafeArrayBound::new(0, 1).unwrap()],
            vec![SafeArrayElementValue::Variant(var_nested_scalar.clone())],
        )
        .unwrap();
        let sa_unk_nulls = SafeArrayValue::new(
            SafeArrayElementType::Unknown,
            vec![SafeArrayBound::new(0, 2).unwrap()],
            vec![
                SafeArrayElementValue::Unknown(None),
                SafeArrayElementValue::Unknown(None),
            ],
        )
        .unwrap();
        assert!(!sa_scalar_var.may_hold_com_interfaces());
        assert!(!var_nested_scalar.may_hold_com_interfaces());
        assert!(!sa_nested_scalar.may_hold_com_interfaces());
        assert!(!sa_unk_nulls.may_hold_com_interfaces());

        // Mixed SAFEARRAY(VARIANT) [scalar, non_null_unk] & SAFEARRAY(IUnknown) [None, Some(&unk)] -> true (zero callbacks!)
        let sa_mixed_var = SafeArrayValue::new(
            SafeArrayElementType::Variant,
            vec![SafeArrayBound::new(0, 2).unwrap()],
            vec![
                SafeArrayElementValue::Variant(VariantValue::from_i32(7)),
                SafeArrayElementValue::Variant(var_unk.clone()),
            ],
        )
        .unwrap();
        let var_mixed_sa = VariantValue::from_safe_array(&sa_mixed_var).unwrap();
        let sa_unk_non_null = SafeArrayValue::new(
            SafeArrayElementType::Unknown,
            vec![SafeArrayBound::new(0, 2).unwrap()],
            vec![
                SafeArrayElementValue::Unknown(None),
                SafeArrayElementValue::Unknown(Some(unk.clone())),
            ],
        )
        .unwrap();

        qi_calls.store(0, AtomicOrdering::SeqCst);
        addref_calls.store(0, AtomicOrdering::SeqCst);
        release_calls.store(0, AtomicOrdering::SeqCst);

        assert!(sa_mixed_var.may_hold_com_interfaces());
        assert!(var_mixed_sa.may_hold_com_interfaces());
        assert!(sa_unk_non_null.may_hold_com_interfaces());
        assert_eq!(qi_calls.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(addref_calls.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(release_calls.load(AtomicOrdering::SeqCst), 0);

        // A DATE inside SAFEARRAY(VARIANT) has no interface ownership.
        let sa_with_date = SafeArrayValue::new(
            SafeArrayElementType::Variant,
            vec![SafeArrayBound::new(0, 2).unwrap()],
            vec![
                SafeArrayElementValue::Variant(VariantValue::from_i32(1)),
                SafeArrayElementValue::Variant(VariantValue::from_i32(2)),
            ],
        )
        .unwrap();
        unsafe {
            let guard = SafeArrayDataGuard::new(sa_with_date.inner.raw).unwrap();
            let first = &mut *guard.data.cast::<VARIANT>();
            set_variant_vartype_for_test(first, VT_DATE.0);
            guard.finish().unwrap();
        }
        assert!(!sa_with_date.may_hold_com_interfaces());

        // Oversized SAFEARRAY(VARIANT) (> MAX_SAFEARRAY_INLINE_SCAN_ELEMENTS) fails closed -> true
        let oversized_count = MAX_SAFEARRAY_INLINE_SCAN_ELEMENTS + 1;
        let sa_oversized = SafeArrayValue::new(
            SafeArrayElementType::Variant,
            vec![SafeArrayBound::new(0, oversized_count as u32).unwrap()],
            (0..oversized_count)
                .map(|_| SafeArrayElementValue::Variant(VariantValue::from_i32(1)))
                .collect(),
        )
        .unwrap();
        assert!(sa_oversized.may_hold_com_interfaces());

        // PROPVARIANT: supported scalar/vector -> false; unsupported VT_DATE -> true
        assert!(!PropVariantValue::from_u32(42).may_hold_com_interfaces());
        assert!(
            !PropVariantValue::from_string("ok")
                .unwrap()
                .may_hold_com_interfaces()
        );
        let pv_unsupported = PropVariantValue::empty();
        unsafe { pv_unsupported.set_vartype(VT_DATE) };
        assert!(pv_unsupported.may_hold_com_interfaces());

        // Verify ZERO RoOriginateErrorW / GetErrorInfo side effects on unsupported VARTYPE,
        // rank-0 SAFEARRAY, unsupported PROPVARIANT, and contended lock_native()!
        windows_link::link!("oleaut32.dll" "system" fn SetErrorInfo(
            reserved: u32,
            error_info: *mut c_void
        ) -> HRESULT);
        windows_link::link!("oleaut32.dll" "system" fn GetErrorInfo(
            reserved: u32,
            error_info: *mut *mut c_void
        ) -> HRESULT);
        windows_link::link!("oleaut32.dll" "system" fn CreateErrorInfo(
            create_error_info: *mut *mut c_void
        ) -> HRESULT);

        let mut raw_date = unsafe { VariantInit() };
        unsafe { set_variant_vartype_for_test(&mut raw_date, VT_DATE.0) };

        let mut rank0_sa: SAFEARRAY = unsafe { std::mem::zeroed() };
        rank0_sa.cDims = 0;
        let mut raw_rank0_var = ManuallyDrop::new(unsafe { VariantInit() });
        unsafe {
            let record = &mut *((&mut raw_rank0_var.Anonymous.Anonymous
                as *mut ManuallyDrop<VARIANT_0_0>)
                .cast::<VARIANT_0_0>());
            record.vt = VARENUM(VT_ARRAY.0 | VT_VARIANT.0);
            record.Anonymous.parray = &mut rank0_sa;
        }

        let var_contended = VariantValue::from_i32(9);
        let sa_contended = SafeArrayValue::new(
            SafeArrayElementType::I32,
            vec![SafeArrayBound::new(0, 1).unwrap()],
            vec![SafeArrayElementValue::I32(1)],
        )
        .unwrap();
        let dp_contended =
            DispatchParamsValue::new(std::slice::from_ref(&var_contended), &[]).unwrap();
        let _var_guard = var_contended.lock_native().unwrap();
        let _sa_guard = sa_contended.lock_native().unwrap();
        let _dp_guard = dp_contended.lock_native().unwrap();

        let var_c_ptr = &var_contended as *const VariantValue as usize;
        let sa_c_ptr = &sa_contended as *const SafeArrayValue as usize;
        let dp_c_ptr = &dp_contended as *const DispatchParamsValue as usize;
        let raw_date_ptr = &raw_date as *const VARIANT as usize;
        let raw_rank0_ptr = (&*raw_rank0_var) as *const VARIANT as usize;
        let pv_u_ptr = &pv_unsupported as *const PropVariantValue as usize;

        std::thread::spawn(move || {
            let mut apt =
                crate::com::enter_com_apartment(crate::com::ApartmentType::SingleThreaded)
                    .expect("enter STA")
                    .into_explicit();

            let check_all = || {
                assert!(!raw_variant_may_hold_com_interfaces_bounded(
                    unsafe { &*(raw_date_ptr as *const VARIANT) },
                    0
                ));
                assert!(raw_variant_may_hold_com_interfaces_bounded(
                    unsafe { &*(raw_rank0_ptr as *const VARIANT) },
                    0
                ));
                assert!(
                    unsafe { &*(pv_u_ptr as *const PropVariantValue) }.may_hold_com_interfaces()
                );
                assert!(unsafe { &*(var_c_ptr as *const VariantValue) }.may_hold_com_interfaces());
                assert!(unsafe { &*(sa_c_ptr as *const SafeArrayValue) }.may_hold_com_interfaces());
                assert!(
                    unsafe { &*(dp_c_ptr as *const DispatchParamsValue) }.may_hold_com_interfaces()
                );
            };

            // (a) With cleared TLS IErrorInfo, GetErrorInfo(0) must still return None (S_FALSE).
            assert_eq!(unsafe { SetErrorInfo(0, std::ptr::null_mut()) }, HRESULT(0));
            check_all();
            let mut out_err = std::ptr::null_mut();
            let hr = unsafe { GetErrorInfo(0, &mut out_err) };
            assert_eq!(hr, HRESULT(1), "expected S_FALSE with empty TLS IErrorInfo");
            assert!(out_err.is_null());

            // (b) With a live sentinel IErrorInfo installed in TLS, classifiers must NOT
            //     call RoOriginateErrorW or GetErrorInfo (sentinel pointer stays intact!).
            let mut create_raw = std::ptr::null_mut();
            assert_eq!(unsafe { CreateErrorInfo(&mut create_raw) }, HRESULT(0));
            let create_unk = unsafe { IUnknown::from_raw(create_raw) };
            let sentinel: windows::Win32::System::Com::IErrorInfo =
                create_unk.cast().expect("QI IErrorInfo");
            let sentinel_raw = sentinel.as_raw();
            assert_eq!(unsafe { SetErrorInfo(0, sentinel_raw) }, HRESULT(0));

            check_all();

            let mut taken_raw = std::ptr::null_mut();
            assert_eq!(unsafe { GetErrorInfo(0, &mut taken_raw) }, HRESULT(0));
            assert_eq!(
                taken_raw, sentinel_raw,
                "may_hold_com_interfaces() must not disturb thread-local IErrorInfo"
            );
            drop(unsafe { IUnknown::from_raw(taken_raw) });
            drop(sentinel);
            drop(create_unk);
            apt.dispose().expect("dispose STA");
        })
        .join()
        .unwrap();

        drop(_dp_guard);
        drop(_sa_guard);
        drop(_var_guard);
        let _ = unsafe { VariantClear(&mut raw_date) };

        drop(sa_oversized);
        drop(sa_with_date);
        drop(sa_unk_non_null);
        drop(var_mixed_sa);
        drop(sa_mixed_var);
        drop(sa_unk_nulls);
        drop(sa_nested_scalar);
        drop(var_nested_scalar);
        drop(sa_scalar_var);
        drop(dp_with_com);
        drop(dp_null_only);
        drop(var_disp);
        drop(var_unk);
        drop(unk);
    }
}
