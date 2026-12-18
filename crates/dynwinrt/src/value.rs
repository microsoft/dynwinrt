// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use libffi::middle::Arg;
use windows_core::{GUID, IInspectable, IUnknown, Interface};
use windows_future::IAsyncInfo;

use crate::{
    metadata_table::{TypeHandle, TypeKind},
    result,
};

/// A COM interface pointer paired with verified interface provenance.
///
/// # Soundness invariants
/// - `known_iid == GUID::zeroed()` means the interface IID is unknown/unverified.
/// - `is_inspectable` is `true` **only** when the pointer is positively proven
///   to implement `IInspectable`. WinRT delegates and Classic COM interfaces are
///   `IUnknown`-rooted and MUST leave `is_inspectable == false` unless positively
///   proven otherwise.
/// - When `known_iid == GUID::zeroed()`, `is_inspectable` is forced to `false` so
///   unknown pointers always fail closed to `QueryInterface`.
/// - Verified `(known_iid, is_inspectable)` provenance is constructed ONLY from
///   four indisputable runtime-proven sources:
///   1. Live `QueryInterface(&iid)` (`ComObject::query_interface`, `WinRTValue::cast`,
///      `com::query_interface`, `coerce_input_object`).
///   2. Windows OS activation APIs with exact IID (`ro_get_activation_factory_2`,
///      `co_create_instance`, `co_get_class_object`, `co_get_malloc`).
///   3. Statically-typed `windows-rs` `T: Interface` objects (`box_property_value`,
///      `copy_to_ibuffer`, `box_ireference`).
///   4. Our own Rust `IInspectable`-rooted COM collection implementations
///      (`create_vector_value_from_values`, `create_map_value_from_values`).
///   Caller-authored FFI method outputs, dynamic delegates, and raw arrays remain
///   fail-closed unverified (`GUID::zeroed()`, `false`).
#[derive(Debug, Clone)]
pub struct ComObject {
    raw: IUnknown,
    // Declaration order keeps the native subsystem alive through Release.
    subsystem: Option<std::sync::Arc<crate::win32::subsystem::SubsystemRetention>>,
    factory_origin: bool,
    known_iid: GUID,
    is_inspectable: bool,
}

/// Preserve managed ownership when a query would otherwise dereference to `IUnknown`.
pub trait ComQuerySource {
    fn unknown(&self) -> &IUnknown;
    fn retention(&self) -> Option<std::sync::Arc<crate::win32::subsystem::SubsystemRetention>>;
    fn factory_origin(&self) -> bool {
        false
    }
}

impl ComQuerySource for IUnknown {
    fn unknown(&self) -> &IUnknown {
        self
    }
    fn retention(&self) -> Option<std::sync::Arc<crate::win32::subsystem::SubsystemRetention>> {
        None
    }
}

impl ComQuerySource for ComObject {
    fn unknown(&self) -> &IUnknown {
        &self.raw
    }
    fn retention(&self) -> Option<std::sync::Arc<crate::win32::subsystem::SubsystemRetention>> {
        self.subsystem_retention()
    }
    fn factory_origin(&self) -> bool {
        self.factory_origin
    }
}

impl ComObject {
    /// Wrap an `IUnknown` with unknown/unverified interface provenance (fail-closed).
    #[inline]
    pub const fn new(raw: IUnknown) -> Self {
        Self {
            raw,
            subsystem: None,
            factory_origin: false,
            known_iid: GUID::zeroed(),
            is_inspectable: false,
        }
    }

    /// Acquire a `ComObject` with verified provenance by executing a live
    /// `QueryInterface(iid)` on `source`.
    ///
    /// Sets `known_iid = *iid` and marks `is_inspectable = (*iid == IInspectable::IID)`.
    /// Never infers or inherits `is_inspectable` across arbitrary `QueryInterface` calls.
    /// Pass `&ComObject` directly to preserve its lease. For a windows-rs
    /// cast, specify the target explicitly: `&x.cast::<IUnknown>().unwrap()`.
    pub fn query_interface(source: &impl ComQuerySource, iid: &GUID) -> result::Result<Self> {
        let retention = source.retention();
        let factory_origin = source.factory_origin();
        let source = source.unknown();
        if source.as_raw().is_null() {
            return Err(result::Error::WindowsError(
                windows_core::Error::from_hresult(windows_core::HRESULT(0x80004003_u32 as i32)),
            ));
        }
        let mut result = std::ptr::null_mut();
        let hr = unsafe { source.query(iid, &mut result) };
        if hr.is_err() {
            if !result.is_null() {
                unsafe { drop(IUnknown::from_raw(result)) };
            }
            hr.ok()?;
        }
        if result.is_null() {
            return Err(result::Error::WindowsError(
                windows_core::Error::from_hresult(windows_core::HRESULT(0x80004002_u32 as i32)),
            ));
        }
        // Safety: `QueryInterface(iid)` succeeded and returned a non-null `+1`
        // pointer implementing `*iid`; `is_inspectable` is true only when `*iid`
        // is literally `IInspectable::IID`.
        Ok(unsafe {
            Self::from_verified_abi(IUnknown::from_raw(result), *iid, *iid == IInspectable::IID)
        }
        .with_subsystem_lease(retention, factory_origin))
    }

    /// Wrap an `IUnknown` whose interface provenance was verified at a native
    /// ABI boundary (`QueryInterface` or typed `[out]` / return slot).
    ///
    /// Fails closed when `known_iid == GUID::zeroed()` (`is_inspectable` forced
    /// to `false`). Honors the caller's verified `is_inspectable` flag without
    /// promoting non-`IInspectable` IIDs (such as `IActivationFactory::IID`) from
    /// `false` to `true`.
    ///
    /// # Safety
    /// - If `known_iid != GUID::zeroed()`, `raw` MUST be a valid interface
    ///   pointer whose vtable conforms to `known_iid` (so native calls expecting
    ///   `known_iid` may pass `raw` directly without calling `QueryInterface`).
    /// - If `is_inspectable` is `true`, `raw`'s vtable MUST inherit
    ///   `IInspectable` (slots 0..=5 valid as `IInspectable`), because callers
    ///   expecting `IInspectable` may pass `raw` without calling `QueryInterface`.
    #[inline]
    pub(crate) unsafe fn from_verified_abi(
        raw: IUnknown,
        known_iid: GUID,
        is_inspectable: bool,
    ) -> Self {
        let is_inspectable = if known_iid == GUID::zeroed() {
            false
        } else {
            is_inspectable || known_iid == IInspectable::IID
        };
        Self {
            raw,
            subsystem: None,
            factory_origin: false,
            known_iid,
            is_inspectable,
        }
    }

    /// Carry the factory lifetime alongside a new interface view of this object.
    pub fn subsystem_retention(
        &self,
    ) -> Option<std::sync::Arc<crate::win32::subsystem::SubsystemRetention>> {
        self.subsystem.clone()
    }

    pub fn with_subsystem_retention(
        self,
        retention: Option<std::sync::Arc<crate::win32::subsystem::SubsystemRetention>>,
    ) -> Self {
        self.with_subsystem_lease(retention, false)
    }

    /// Only the audited factory identity may receive subsystem-dependent inputs.
    /// A method result can retain the subsystem without sharing that identity.
    pub fn factory_origin(&self) -> bool {
        self.factory_origin
    }

    /// Restore a managed lease. Preserve factory origin only for the same COM identity.
    pub fn with_subsystem_lease(
        mut self,
        retention: Option<std::sync::Arc<crate::win32::subsystem::SubsystemRetention>>,
        factory_origin: bool,
    ) -> Self {
        if self.subsystem.is_none() {
            self.factory_origin = retention.is_some() && factory_origin;
            self.subsystem = retention;
        }
        self
    }

    /// Borrow the underlying `IUnknown` smart pointer.
    #[inline]
    pub fn as_unknown(&self) -> &IUnknown {
        &self.raw
    }

    /// Unwrap the underlying `IUnknown` smart pointer, discarding provenance.
    #[inline]
    pub fn into_unknown(self) -> IUnknown {
        self.raw
    }

    /// Verified IID for this interface pointer, or `GUID::zeroed()` when unknown.
    #[inline]
    pub const fn known_iid(&self) -> GUID {
        self.known_iid
    }

    /// Verified IID as `Option<GUID>`, returning `None` when unknown (`GUID::zeroed()`).
    #[inline]
    pub fn known_iid_opt(&self) -> Option<GUID> {
        (self.known_iid != GUID::zeroed()).then_some(self.known_iid)
    }

    /// True only when this interface pointer is proven to inherit `IInspectable`.
    #[inline]
    pub const fn is_inspectable(&self) -> bool {
        self.is_inspectable
    }

    /// True when this pointer is proven to satisfy `expected_iid` without
    /// requiring `QueryInterface`.
    #[inline]
    pub fn matches_iid(&self, expected_iid: &GUID) -> bool {
        if *expected_iid == GUID::zeroed() {
            return false;
        }
        (self.known_iid != GUID::zeroed() && self.known_iid == *expected_iid)
            || (self.is_inspectable && *expected_iid == IInspectable::IID)
    }
}

impl std::ops::Deref for ComObject {
    type Target = IUnknown;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.raw
    }
}

impl From<IUnknown> for ComObject {
    #[inline]
    fn from(raw: IUnknown) -> Self {
        Self::new(raw)
    }
}

impl From<ComObject> for IUnknown {
    #[inline]
    fn from(object: ComObject) -> Self {
        object.raw
    }
}

#[derive(Debug)]
pub struct ArrayOfIUnknownData(pub windows::core::Array<IUnknown>);

pub use crate::array::ArrayData;

impl Clone for ArrayOfIUnknownData {
    fn clone(&self) -> Self {
        let mut arr = windows::core::Array::<IUnknown>::with_len(self.0.len());
        for i in 0..self.0.len() {
            arr[i] = self.0[i].clone();
        }
        ArrayOfIUnknownData(arr)
    }
}

/// Metadata for a dynamic WinRT async operation.
#[derive(Debug, Clone)]
pub struct AsyncInfo {
    pub info: IAsyncInfo,
    pub async_type: TypeHandle,
}

impl AsyncInfo {
    pub fn iid(&self) -> GUID {
        self.async_type.iid().expect("async type must have IID")
    }

    pub fn handler_iid(&self) -> GUID {
        self.async_type
            .completed_handler_iid()
            .expect("async type must have handler IID")
    }

    pub fn result_type(&self) -> Option<TypeHandle> {
        match self.async_type.kind() {
            TypeKind::IAsyncOperation(_idx) | TypeKind::IAsyncOperationWithProgress(_idx) => {
                let inner = match self.async_type.kind() {
                    TypeKind::IAsyncOperation(idx) => self.async_type.table().get_inner_type(idx),
                    TypeKind::IAsyncOperationWithProgress(idx) => {
                        self.async_type.table().get_inner_type_pair(idx).0
                    }
                    _ => unreachable!(),
                };
                Some(self.async_type.table().make(inner))
            }
            _ => None,
        }
    }

    pub fn progress_type(&self) -> Option<TypeHandle> {
        match self.async_type.kind() {
            TypeKind::IAsyncActionWithProgress(idx) => {
                let inner = self.async_type.table().get_inner_type(idx);
                Some(self.async_type.table().make(inner))
            }
            TypeKind::IAsyncOperationWithProgress(idx) => {
                let (_, progress) = self.async_type.table().get_inner_type_pair(idx);
                Some(self.async_type.table().make(progress))
            }
            _ => None,
        }
    }

    pub fn progress_handler_iid(&self) -> Option<GUID> {
        self.async_type.progress_handler_iid()
    }

    pub fn id(&self) -> result::Result<u32> {
        self.info.Id().map_err(result::Error::WindowsError)
    }

    pub fn status(&self) -> result::Result<windows_future::AsyncStatus> {
        self.info.Status().map_err(result::Error::WindowsError)
    }

    pub fn error_code(&self) -> result::Result<windows_core::HRESULT> {
        self.info.ErrorCode().map_err(result::Error::WindowsError)
    }

    pub fn is_started(&self) -> result::Result<bool> {
        Ok(self.status()? == windows_future::AsyncStatus::Started)
    }

    pub fn is_terminal(&self) -> result::Result<bool> {
        Ok(self.status()? != windows_future::AsyncStatus::Started)
    }

    pub fn is_agile(&self) -> bool {
        self.info.cast::<windows_core::imp::IAgileObject>().is_ok()
    }

    pub fn close(&self) -> result::Result<()> {
        self.info.Close().map_err(result::Error::WindowsError)
    }

    /// Register a progress handler on a WithProgress async operation (vtable index 6 = put_Progress).
    pub fn set_progress_handler(&self, handler: &IUnknown) -> result::Result<()> {
        match self.async_type.kind() {
            TypeKind::IAsyncActionWithProgress(_) | TypeKind::IAsyncOperationWithProgress(_) => {
                let iid = self.iid();
                let mut concrete_ptr = std::ptr::null_mut();
                unsafe { self.info.query(&iid, &mut concrete_ptr) }
                    .ok()
                    .map_err(result::Error::WindowsError)?;
                let concrete = unsafe { IUnknown::from_raw(concrete_ptr) };
                // put_Progress is at vtable index 6 for WithProgress types
                // (IUnknown[0-2], IInspectable[3-5], put_Progress[6])
                let hr = crate::call::call_winrt_method_1(6, concrete.as_raw(), handler.as_raw());
                hr.ok().map_err(result::Error::WindowsError)?;
                Ok(())
            }
            _ => Err(result::Error::WindowsError(
                windows_core::Error::from_hresult(windows_core::HRESULT(0x80070057u32 as i32)),
            )),
        }
    }

    /// Cancel the async operation. Causes the operation to transition to
    /// `AsyncStatus::Canceled` (asynchronously); subsequent awaits will reject
    /// with `Error::Canceled`.
    ///
    /// Calling cancel on an already-completed or already-canceled operation is
    /// a no-op (success).
    pub fn cancel(&self) -> result::Result<()> {
        self.info.Cancel().map_err(result::Error::WindowsError)
    }
}

#[derive(Debug, Clone)]
pub enum WinRTValue {
    Bool(bool),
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
    Object(ComObject),
    /// Null COM object pointer. Separate from Object because IUnknown::from_raw(null)
    /// crashes on clone/drop (dereferences null vtable pointer).
    Null,
    HString(windows_core::HSTRING),
    HResult(windows_core::HRESULT),
    Guid(windows_core::GUID),
    /// Raw pointer buffer for COM out-parameters. Avoids IUnknown::from_raw(null) UB.
    /// COM writes a valid pointer into this slot; after the call, from_out() wraps it.
    RawPtr(*mut std::ffi::c_void),
    OutValue(*mut std::ffi::c_void, TypeHandle),
    Async(AsyncInfo),
    ArrayOfIUnknown(ArrayOfIUnknownData),
    Enum {
        /// Raw 32-bit representation; signedness comes from type_handle.
        value: i32,
        type_handle: TypeHandle,
    },
    Struct(crate::metadata_table::ValueTypeData),
    Array(ArrayData),
}
unsafe impl Send for WinRTValue {}
unsafe impl Sync for WinRTValue {}

impl WinRTValue {
    /// Construct a `WinRTValue::Object` with unknown/unverified provenance (fail-closed).
    #[inline]
    pub const fn object(raw: IUnknown) -> Self {
        Self::Object(ComObject::new(raw))
    }

    /// Query `source` for `iid` via `QueryInterface` and wrap the result with
    /// verified provenance.
    /// Pass `&ComObject` directly to preserve its lease, or use an explicit
    /// `&x.cast::<IUnknown>().unwrap()` instead of `&x.cast().unwrap()`.
    #[inline]
    pub fn query_interface(source: &impl ComQuerySource, iid: &GUID) -> result::Result<Self> {
        ComObject::query_interface(source, iid).map(Self::Object)
    }

    /// Construct a `WinRTValue::Object` from an ABI-verified interface pointer.
    ///
    /// # Safety
    /// Same safety contract as [`ComObject::from_verified_abi`].
    #[inline]
    pub(crate) unsafe fn object_from_verified_abi(
        raw: IUnknown,
        known_iid: GUID,
        is_inspectable: bool,
    ) -> Self {
        Self::Object(unsafe { ComObject::from_verified_abi(raw, known_iid, is_inspectable) })
    }

    pub fn from_activation_factory(name: &windows::core::HSTRING) -> result::Result<WinRTValue> {
        crate::roapi::ro_get_activation_factory_2(name)
    }

    pub fn as_hstring(&self) -> Option<windows::core::HSTRING> {
        match self {
            WinRTValue::HString(hstr) => Some((*hstr).clone()),
            _ => None,
        }
    }

    pub fn as_enum_number(&self) -> Option<i64> {
        match self {
            Self::Enum { value, type_handle } => match type_handle.underlying_kind() {
                TypeKind::I32 => Some(i64::from(*value)),
                TypeKind::U32 => Some(i64::from(*value as u32)),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn as_i32(&self) -> Option<i32> {
        match self {
            WinRTValue::Bool(b) => Some(*b as i32),
            WinRTValue::I8(v) => Some(*v as i32),
            WinRTValue::U8(v) => Some(*v as i32),
            WinRTValue::I16(v) => Some(*v as i32),
            WinRTValue::U16(v) => Some(*v as i32),
            WinRTValue::I32(v) => Some(*v),
            WinRTValue::U32(v) => Some(*v as i32),
            WinRTValue::Enum { value, .. } => Some(*value),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<IUnknown> {
        match self {
            WinRTValue::Object(obj) => {
                if obj.as_raw().is_null() {
                    None
                } else {
                    Some(obj.as_unknown().clone())
                }
            }
            WinRTValue::Async(a) => Some(a.info.cast().ok()?),
            _ => None,
        }
    }

    /// Returns true if this value is a null COM object pointer.
    pub fn is_null_object(&self) -> bool {
        matches!(self, WinRTValue::Null)
    }

    /// Whether this owned value contains a COM reference, including nested
    /// array elements or struct fields.
    pub fn contains_com_references(&self) -> bool {
        match self {
            Self::Object(_) | Self::Async(_) | Self::ArrayOfIUnknown(_) => true,
            Self::Struct(data) => data.type_handle().contains_com_references(),
            Self::Array(data) => data.contains_com_references(),
            _ => false,
        }
    }

    /// If this is an Object wrapping a null IUnknown, replace with Null to prevent
    /// crash on clone/drop (IUnknown::from_raw(null) is invalid).
    pub fn sanitize_null_object(&mut self) {
        let is_null = matches!(self, WinRTValue::Object(o) if o.as_raw().is_null());
        if is_null {
            // mem::forget the null IUnknown to prevent Drop from calling Release on null
            let old = std::mem::replace(self, WinRTValue::Null);
            if let WinRTValue::Object(o) = old {
                std::mem::forget(o.into_unknown());
            }
        }
    }

    pub fn cast(&self, iid: &GUID) -> result::Result<WinRTValue> {
        match self {
            WinRTValue::Object(obj) => Self::query_interface(obj, iid),
            WinRTValue::Async(info) => {
                if info.info.as_raw().is_null() {
                    return Err(result::Error::WindowsError(
                        windows_core::Error::from_hresult(windows_core::HRESULT(
                            0x80004003_u32 as i32,
                        )),
                    ));
                }
                let mut result = std::ptr::null_mut();
                let hr = unsafe { info.info.query(iid, &mut result) };
                if hr.is_err() {
                    if !result.is_null() {
                        unsafe { drop(IUnknown::from_raw(result)) };
                    }
                    hr.ok()?;
                }
                if result.is_null() {
                    return Err(result::Error::WindowsError(
                        windows_core::Error::from_hresult(windows_core::HRESULT(
                            0x80004002_u32 as i32,
                        )),
                    ));
                }
                // Safety: `IAsyncInfo::query(iid)` succeeded and returned a
                // non-null `+1` pointer implementing `*iid`.
                Ok(unsafe {
                    WinRTValue::object_from_verified_abi(
                        IUnknown::from_raw(result),
                        *iid,
                        *iid == IInspectable::IID,
                    )
                })
            }
            _ => Err(result::Error::ExpectObjectTypeError(self.get_type_kind())),
        }
    }

    /// Compare two WinRT object (or null) values using canonical COM `IUnknown` identity.
    ///
    /// Both `Null` (or null `Object` pointers) return `Ok(true)`; one null and one live
    /// object return `Ok(false)`. Two live objects are queried for `IID_IUnknown` and
    /// their canonical `IUnknown*` addresses are compared. Non-object, non-null values
    /// return `Err(Error::ExpectObjectTypeError)`.
    pub fn same_object(&self, other: &Self) -> result::Result<bool> {
        enum ObjectOperand<'a> {
            Null,
            Object(&'a IUnknown),
            Async(&'a windows_future::IAsyncInfo),
        }

        fn classify(value: &WinRTValue) -> result::Result<ObjectOperand<'_>> {
            match value {
                WinRTValue::Null => Ok(ObjectOperand::Null),
                WinRTValue::Object(obj) => {
                    if obj.as_raw().is_null() {
                        Ok(ObjectOperand::Null)
                    } else {
                        Ok(ObjectOperand::Object(obj))
                    }
                }
                WinRTValue::Async(info) => {
                    if info.info.as_raw().is_null() {
                        Ok(ObjectOperand::Null)
                    } else {
                        Ok(ObjectOperand::Async(&info.info))
                    }
                }
                _ => Err(result::Error::ExpectObjectTypeError(value.get_type_kind())),
            }
        }

        fn query_canonical_unknown(operand: &ObjectOperand<'_>) -> result::Result<IUnknown> {
            let mut ptr = std::ptr::null_mut();
            let hr = match operand {
                ObjectOperand::Object(obj) => unsafe { obj.query(&IUnknown::IID, &mut ptr) },
                ObjectOperand::Async(info) => unsafe { info.query(&IUnknown::IID, &mut ptr) },
                ObjectOperand::Null => unreachable!(),
            };
            hr.ok()?;
            if ptr.is_null() {
                return Err(result::Error::WindowsError(
                    windows_core::Error::from_hresult(windows_core::HRESULT(0x80004003_u32 as i32)),
                ));
            }
            Ok(unsafe { IUnknown::from_raw(ptr) })
        }

        let a = classify(self)?;
        let b = classify(other)?;
        match (&a, &b) {
            (ObjectOperand::Null, ObjectOperand::Null) => Ok(true),
            (ObjectOperand::Null, _) | (_, ObjectOperand::Null) => Ok(false),
            _ => {
                let unk_a = query_canonical_unknown(&a)?;
                let unk_b = query_canonical_unknown(&b)?;
                Ok(unk_a.as_raw() == unk_b.as_raw())
            }
        }
    }

    pub fn get_type_kind(&self) -> TypeKind {
        match self {
            WinRTValue::Bool(_) => TypeKind::Bool,
            WinRTValue::I8(_) => TypeKind::I8,
            WinRTValue::U8(_) => TypeKind::U8,
            WinRTValue::I16(_) => TypeKind::I16,
            WinRTValue::U16(_) => TypeKind::U16,
            WinRTValue::I32(_) => TypeKind::I32,
            WinRTValue::Enum { type_handle, .. } => type_handle.kind(),
            WinRTValue::U32(_) => TypeKind::U32,
            WinRTValue::I64(_) => TypeKind::I64,
            WinRTValue::U64(_) => TypeKind::U64,
            WinRTValue::F32(_) => TypeKind::F32,
            WinRTValue::F64(_) => TypeKind::F64,
            WinRTValue::Object(_) | WinRTValue::Null | WinRTValue::RawPtr(_) => TypeKind::Object,
            WinRTValue::HString(_) => TypeKind::HString,
            WinRTValue::HResult(_) => TypeKind::HResult,
            WinRTValue::Guid(_) => TypeKind::Guid,
            WinRTValue::OutValue(_, handle) => handle.kind(),
            WinRTValue::Async(_) => TypeKind::Object,
            WinRTValue::ArrayOfIUnknown(_) => TypeKind::ArrayOfIUnknown,
            WinRTValue::Struct(data) => data.type_handle().kind(),
            WinRTValue::Array(data) => data.element_type.kind(),
        }
    }

    pub fn out_ptr(&mut self) -> *mut std::ffi::c_void {
        match self {
            WinRTValue::Bool(v) => v as *mut bool as _,
            WinRTValue::I8(v) => v as *mut i8 as _,
            WinRTValue::U8(v) => v as *mut u8 as _,
            WinRTValue::I16(v) => v as *mut i16 as _,
            WinRTValue::U16(v) => v as *mut u16 as _,
            WinRTValue::I32(v) => v as *mut i32 as _,
            WinRTValue::Enum { value, .. } => value as *mut i32 as _,
            WinRTValue::U32(v) => v as *mut u32 as _,
            WinRTValue::I64(v) => v as *mut i64 as _,
            WinRTValue::U64(v) => v as *mut u64 as _,
            WinRTValue::F32(v) => v as *mut f32 as _,
            WinRTValue::F64(v) => v as *mut f64 as _,
            WinRTValue::HString(s) => s as *mut windows_core::HSTRING as _,
            WinRTValue::Object(o) => {
                o.known_iid = GUID::zeroed();
                o.is_inspectable = false;
                &mut o.raw as *mut IUnknown as _
            }
            WinRTValue::HResult(hr) => hr as *mut windows_core::HRESULT as _,
            WinRTValue::Guid(g) => g as *mut windows_core::GUID as _,
            WinRTValue::RawPtr(p) => p as *mut *mut std::ffi::c_void as *mut std::ffi::c_void,
            WinRTValue::OutValue(ptr, _) => *ptr,
            WinRTValue::ArrayOfIUnknown(data) => data.0.as_ptr() as *mut std::ffi::c_void,
            WinRTValue::Null => panic!("Cannot get out_ptr for Null value"),
            WinRTValue::Async(_) => panic!("Cannot get out_ptr for async value"),
            WinRTValue::Struct(data) => data.as_mut_ptr() as *mut std::ffi::c_void,
            WinRTValue::Array(_) => {
                panic!("Cannot get out_ptr for Array; arrays expand to two ABI parameters")
            }
        }
    }

    pub fn libffi_arg(&self) -> Arg<'_> {
        use libffi::middle::arg;
        match &self {
            WinRTValue::Bool(v) => arg(v),
            WinRTValue::I8(v) => arg(v),
            WinRTValue::U8(v) => arg(v),
            WinRTValue::I16(v) => arg(v),
            WinRTValue::U16(v) => arg(v),
            WinRTValue::I32(v) => arg(v),
            WinRTValue::Enum { value, .. } => arg(value),
            WinRTValue::U32(v) => arg(v),
            WinRTValue::I64(v) => arg(v),
            WinRTValue::U64(v) => arg(v),
            WinRTValue::F32(v) => arg(v),
            WinRTValue::F64(v) => arg(v),
            WinRTValue::Object(p) => arg(&p.raw),
            WinRTValue::HString(hstr) => arg(hstr),
            WinRTValue::HResult(hr) => arg(hr),
            WinRTValue::Guid(g) => arg(g),
            WinRTValue::RawPtr(p) => arg(p),
            WinRTValue::OutValue(p, _) => arg(p),
            WinRTValue::Null => arg(&std::ptr::null::<std::ffi::c_void>()),
            WinRTValue::Async(_) => panic!("Cannot pass async value as libffi arg"),
            WinRTValue::ArrayOfIUnknown(data) => arg(&data.0),
            WinRTValue::Struct(data) => unsafe { arg(&*data.as_ptr()) },
            WinRTValue::Array(_) => {
                panic!("Cannot pass Array as single libffi arg; arrays expand to two args")
            }
        }
    }

    pub fn as_array(&self) -> Option<&ArrayData> {
        match self {
            WinRTValue::Array(data) => Some(data),
            _ => None,
        }
    }

    pub fn as_struct(&self) -> Option<&crate::metadata_table::ValueTypeData> {
        match self {
            WinRTValue::Struct(data) => Some(data),
            _ => None,
        }
    }

    pub fn as_struct_mut(&mut self) -> Option<&mut crate::metadata_table::ValueTypeData> {
        match self {
            WinRTValue::Struct(data) => Some(data),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata_table::MetadataTable;
    use windows::core::HSTRING;

    fn create_test_uri(raw: &str) -> WinRTValue {
        let table = MetadataTable::new();
        let factory = WinRTValue::from_activation_factory(&HSTRING::from("Windows.Foundation.Uri"))
            .expect("activate Uri factory");
        let factory_iid = GUID::from_u128(0x44A9796F_723E_4FDF_A218_033E75B0C084);
        let factory_iface = table
            .register_interface("IUriRuntimeClassFactory", factory_iid)
            .add_method(
                "CreateUri",
                crate::MethodSignature::new(&table)
                    .add_in(table.hstring())
                    .add_out(table.object()),
            );
        let cast_factory = factory.cast(&factory_iid).expect("cast Uri factory");
        factory_iface
            .method(6)
            .expect("CreateUri method")
            .invoke(
                cast_factory.as_object().unwrap().as_raw(),
                &[WinRTValue::HString(HSTRING::from(raw))],
            )
            .expect("CreateUri")
            .into_iter()
            .next()
            .expect("Uri return value")
    }

    #[test]
    fn same_object_handles_canonical_identity_nulls_and_non_objects() {
        assert!(WinRTValue::Null.same_object(&WinRTValue::Null).unwrap());

        let uri1 = create_test_uri("https://example.com/a");
        let uri2 = create_test_uri("https://example.com/a");

        // Distinct interface views of the same COM object have identical canonical IUnknown.
        let iuri_iid = GUID::from_u128(0x9E365E57_48B2_4160_956F_C7385120BBFC);
        let istringable_iid = GUID::from_u128(0x96369F54_8EB6_48F0_ABCE_C1B211E627C3);
        let as_iuri = uri1.cast(&iuri_iid).expect("cast to IUriRuntimeClass");
        let as_stringable = uri1.cast(&istringable_iid).expect("cast to IStringable");

        assert!(uri1.same_object(&uri1).unwrap());
        assert!(as_iuri.same_object(&as_stringable).unwrap());
        assert!(uri1.same_object(&as_stringable).unwrap());
        assert!(!uri1.same_object(&uri2).unwrap());
        assert!(!as_iuri.same_object(&uri2).unwrap());

        assert!(!uri1.same_object(&WinRTValue::Null).unwrap());
        assert!(!WinRTValue::Null.same_object(&uri1).unwrap());

        assert!(matches!(
            WinRTValue::I32(1).same_object(&uri1),
            Err(result::Error::ExpectObjectTypeError(TypeKind::I32))
        ));
        assert!(matches!(
            WinRTValue::Null.same_object(&WinRTValue::HString(HSTRING::from("hi"))),
            Err(result::Error::ExpectObjectTypeError(TypeKind::HString))
        ));
    }
}
