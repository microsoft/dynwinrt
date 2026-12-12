// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::alloc::Layout;
use std::sync::Arc;

use windows_core::{GUID, IUnknown, Interface};

use crate::abi::{AbiType, AbiValue};
use crate::signature::MethodSignature;
use crate::value::WinRTValue;

use super::MetadataTable;
use super::method_handle::MethodHandle;
use super::type_kind::*;
use super::value_data::ValueTypeData;

/// A handle to a type in the MetadataTable. Carries an `Arc<MetadataTable>` so it
/// can query layout and create values without needing a separate table reference.
#[derive(Clone)]
pub struct TypeHandle {
    pub(crate) table: Arc<MetadataTable>,
    pub(crate) kind: TypeKind,
}

impl std::fmt::Debug for TypeHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TypeHandle")
            .field("kind", &self.kind)
            .finish()
    }
}

impl PartialEq for TypeHandle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.table, &other.table) && self.kind == other.kind
    }
}

impl Eq for TypeHandle {}

impl TypeHandle {
    // -----------------------------------------------------------------------
    // Accessors
    // -----------------------------------------------------------------------

    pub fn kind(&self) -> TypeKind {
        self.kind
    }

    /// Resolve a named enum to its I32/U32 storage kind; other kinds are unchanged.
    pub fn underlying_kind(&self) -> TypeKind {
        self.table.underlying_kind(self.kind)
    }

    pub fn table(&self) -> &Arc<MetadataTable> {
        &self.table
    }

    // -----------------------------------------------------------------------
    // Builder: add method to interface
    // -----------------------------------------------------------------------

    /// Add a method to this interface. Only valid for Interface types.
    /// Returns self for chaining.
    ///
    /// Every parameter type must belong to this interface's MetadataTable,
    /// including when the method name is already registered. The signature's
    /// constructor table need not match if its actual parameter types do.
    ///
    /// # Panics
    ///
    /// Panics if this is not an interface or a parameter belongs to another
    /// table. Foreign parameters are rejected before changing the method table.
    pub fn add_method(self, name: &str, sig: MethodSignature) -> Self {
        match self.kind {
            TypeKind::Interface(iid) => {
                self.table.add_method_to_interface(&iid, name, sig);
                self
            }
            _ => panic!(
                "add_method: TypeHandle is not an Interface, got {:?}",
                self.kind
            ),
        }
    }

    // -----------------------------------------------------------------------
    // Method access
    // -----------------------------------------------------------------------

    /// Get a MethodHandle by vtable index (6 = first user method).
    #[inline]
    pub fn method(&self, vtable_index: usize) -> Option<MethodHandle> {
        match self.kind {
            TypeKind::Interface(iid) => self.table.method_by_vtable_index(&iid, vtable_index),
            _ => None,
        }
    }

    /// Get a MethodHandle by method name.
    pub fn method_by_name(&self, name: &str) -> Option<MethodHandle> {
        match self.kind {
            TypeKind::Interface(iid) => self.table.method_by_name(&iid, name),
            _ => None,
        }
    }

    // -----------------------------------------------------------------------
    // Struct layout
    // -----------------------------------------------------------------------

    pub fn size_of(&self) -> usize {
        self.table.size_of_kind(self.kind)
    }

    pub fn align_of(&self) -> usize {
        self.table.align_of_kind(self.kind)
    }

    pub fn layout(&self) -> Layout {
        self.table.layout_of_kind(self.kind)
    }

    pub fn field_count(&self) -> usize {
        self.table.field_count_kind(self.kind)
    }

    pub fn field_offset(&self, index: usize) -> usize {
        self.table.field_offset_kind(self.kind, index)
    }

    pub fn field_type(&self, index: usize) -> TypeHandle {
        TypeHandle {
            table: Arc::clone(&self.table),
            kind: self.table.field_kind(self.kind, index),
        }
    }

    /// Whether a value with this declared layout can own COM references.
    pub fn contains_com_references(&self) -> bool {
        match self.kind {
            kind if kind.is_com_pointer() => true,
            TypeKind::ArrayOfIUnknown => true,
            TypeKind::Struct(id) => self.table.struct_contains_com_refs(id),
            TypeKind::Array(_) => self.array_element_type().contains_com_references(),
            _ => false,
        }
    }

    /// Create a zero-initialized ValueTypeData. Only valid for Struct types.
    #[inline]
    pub fn default_value(&self) -> ValueTypeData {
        ValueTypeData::new(self)
    }

    // -----------------------------------------------------------------------
    // Type methods
    // -----------------------------------------------------------------------

    pub fn abi_type(&self) -> AbiType {
        match self.underlying_kind() {
            TypeKind::Bool => AbiType::Bool,
            TypeKind::I8 => AbiType::I8,
            TypeKind::U8 => AbiType::U8,
            TypeKind::I16 => AbiType::I16,
            TypeKind::U16 | TypeKind::Char16 => AbiType::U16,
            TypeKind::I32 | TypeKind::HResult => AbiType::I32,
            TypeKind::U32 => AbiType::U32,
            TypeKind::I64 => AbiType::I64,
            TypeKind::U64 => AbiType::U64,
            TypeKind::F32 => AbiType::F32,
            TypeKind::F64 => AbiType::F64,
            TypeKind::Guid => AbiType::Guid,

            TypeKind::HString
            | TypeKind::Object
            | TypeKind::Interface(_)
            | TypeKind::Delegate(_)
            | TypeKind::RuntimeClass(_)
            | TypeKind::Parameterized(_)
            | TypeKind::IAsyncAction
            | TypeKind::IAsyncActionWithProgress(_)
            | TypeKind::IAsyncOperation(_)
            | TypeKind::IAsyncOperationWithProgress(_)
            | TypeKind::OutValue(_)
            | TypeKind::ArrayOfIUnknown => AbiType::Ptr,

            TypeKind::Generic { piid, .. } => {
                panic!("Cannot get ABI type for uninstantiated Generic({:?})", piid)
            }

            TypeKind::Struct(_) => {
                panic!("Struct types do not have a simple AbiType; use libffi_type() instead")
            }

            TypeKind::Array(_) => {
                panic!(
                    "Array types expand to multiple ABI parameters; cannot map to single AbiType"
                )
            }
            TypeKind::Enum(_) => unreachable!("enum backing types are scalar"),
        }
    }

    pub fn libffi_type(&self) -> libffi::middle::Type {
        match self.kind {
            TypeKind::Struct(_) => self.table.libffi_type_kind(self.kind),
            TypeKind::Array(_) => {
                panic!("Array types expand to multiple libffi types")
            }
            _ => self.abi_type().libffi_type(),
        }
    }

    pub fn is_async(&self) -> bool {
        match self.kind {
            TypeKind::IAsyncAction
            | TypeKind::IAsyncActionWithProgress(_)
            | TypeKind::IAsyncOperation(_)
            | TypeKind::IAsyncOperationWithProgress(_) => true,
            TypeKind::Parameterized(idx) => {
                let (generic_def, _) = self.table.get_parameterized(idx);
                is_async_piid(generic_def)
            }
            _ => false,
        }
    }

    pub(crate) fn normalized_async_type(&self) -> crate::result::Result<Self> {
        let normalized = match self.kind {
            TypeKind::IAsyncAction
            | TypeKind::IAsyncActionWithProgress(_)
            | TypeKind::IAsyncOperation(_)
            | TypeKind::IAsyncOperationWithProgress(_) => Ok(self.clone()),
            TypeKind::Parameterized(idx) => {
                let (generic_def, args) = self.table.get_parameterized(idx);
                normalize_async_type(generic_def, &args, &self.table)
            }
            _ => Err(invalid_async_type()),
        }?;
        normalized
            .table
            .try_closed_signature_string_kind(normalized.kind)?;
        Ok(normalized)
    }

    /// Reverse-lookup an enum member name from its i32 value.
    /// Returns None if not an Enum type or no member matches.
    pub fn enum_member_name(&self, value: i32) -> Option<String> {
        match self.kind {
            TypeKind::Enum(idx) => self.table.get_enum_member_name(idx, value),
            _ => None,
        }
    }

    /// Create a typed enum value, rejecting values outside its declared backing range.
    pub fn enum_value(&self, value: i64) -> crate::result::Result<WinRTValue> {
        let bits = match (self.kind, self.underlying_kind()) {
            (TypeKind::Enum(_), TypeKind::I32) => i32::try_from(value).ok(),
            (TypeKind::Enum(_), TypeKind::U32) => u32::try_from(value).ok().map(|v| v as i32),
            _ => None,
        }
        .ok_or_else(|| {
            crate::result::Error::WindowsError(windows_core::Error::new(
                windows_core::HRESULT(0x80070057u32 as i32),
                &format!("Value {value} is not valid for enum type {:?}", self.kind),
            ))
        })?;
        Ok(WinRTValue::Enum {
            value: bits,
            type_handle: self.clone(),
        })
    }

    pub fn signature_string(&self) -> String {
        self.table.signature_string_kind(self.kind)
    }

    pub fn iid(&self) -> Option<GUID> {
        self.table.iid_kind(self.kind)
    }

    pub fn completed_handler_iid(&self) -> Option<GUID> {
        self.table.completed_handler_iid_kind(self.kind)
    }

    pub fn progress_handler_iid(&self) -> Option<GUID> {
        self.table.progress_handler_iid_kind(self.kind)
    }

    pub fn is_array(&self) -> bool {
        matches!(self.kind, TypeKind::Array(_))
    }

    pub fn array_element_type(&self) -> TypeHandle {
        match self.kind {
            TypeKind::Array(idx) => {
                let inner = self.table.get_inner_type(idx);
                TypeHandle {
                    table: self.table.clone(),
                    kind: inner,
                }
            }
            _ => panic!(
                "array_element_type called on non-array type {:?}",
                self.kind
            ),
        }
    }

    pub fn element_size(&self) -> usize {
        self.table.size_of_kind(self.kind)
    }

    pub fn default_winrt_value(&self) -> WinRTValue {
        match self.kind {
            TypeKind::Bool => WinRTValue::Bool(false),
            TypeKind::I8 => WinRTValue::I8(0),
            TypeKind::U8 => WinRTValue::U8(0),
            TypeKind::I16 => WinRTValue::I16(0),
            TypeKind::U16 | TypeKind::Char16 => WinRTValue::U16(0),
            TypeKind::I32 => WinRTValue::I32(0),
            TypeKind::Enum(_) => WinRTValue::Enum {
                value: 0,
                type_handle: self.clone(),
            },
            TypeKind::U32 => WinRTValue::U32(0),
            TypeKind::I64 => WinRTValue::I64(0),
            TypeKind::U64 => WinRTValue::U64(0),
            TypeKind::F32 => WinRTValue::F32(0.0),
            TypeKind::F64 => WinRTValue::F64(0.0),

            // COM pointer types: use RawPtr(null) as out-buffer.
            // We must NOT use IUnknown::from_raw(null) because it is UB — the null
            // vtable pointer triggers undefined behavior under release optimizations.
            // After the COM call writes a valid pointer, from_out() wraps it properly.
            TypeKind::Object
            | TypeKind::Interface(_)
            | TypeKind::Delegate(_)
            | TypeKind::RuntimeClass(_)
            | TypeKind::Parameterized(_)
            | TypeKind::IAsyncAction
            | TypeKind::IAsyncActionWithProgress(_)
            | TypeKind::IAsyncOperation(_)
            | TypeKind::IAsyncOperationWithProgress(_) => WinRTValue::RawPtr(std::ptr::null_mut()),

            TypeKind::HString => WinRTValue::HString(windows_core::HSTRING::new()),
            TypeKind::Guid => WinRTValue::Guid(windows_core::GUID::zeroed()),
            TypeKind::HResult => WinRTValue::HResult(windows_core::HRESULT(0)),

            TypeKind::OutValue(_) => WinRTValue::OutValue(std::ptr::null_mut(), self.clone()),

            TypeKind::Generic { piid, .. } => {
                panic!("Cannot create default value for Generic({:?})", piid)
            }

            TypeKind::ArrayOfIUnknown => WinRTValue::ArrayOfIUnknown(
                crate::value::ArrayOfIUnknownData(windows::core::Array::new()),
            ),

            TypeKind::Struct(_) => WinRTValue::Struct(self.default_value()),

            TypeKind::Array(_) => WinRTValue::Array(crate::array::ArrayData::empty(self.clone())),
        }
    }

    /// Convert a raw output pointer into a `WinRTValue`.
    ///
    /// For COM object types, returns a fail-closed `WinRTValue::Object` with
    /// unknown provenance (`known_iid == GUID::zeroed()`, `is_inspectable == false`)
    /// so external callers cannot fabricate verified provenance without `QueryInterface`.
    pub fn from_out(&self, ptr: *mut std::ffi::c_void) -> crate::result::Result<WinRTValue> {
        unsafe { self.from_out_inner(ptr, false, false) }
    }

    /// Convert a raw pointer written by a native COM/WinRT `[out]` ABI slot
    /// matching `self.kind` into a `WinRTValue` with verified provenance.
    ///
    /// # Safety
    /// - `ptr` MUST be a valid `+1` pointer (or null) written by a native
    ///   COM/WinRT method whose ABI `[out]` parameter contract matches `self.kind`
    ///   and `winrt_interface_context`.
    pub(crate) unsafe fn from_out_verified(
        &self,
        ptr: *mut std::ffi::c_void,
        winrt_interface_context: bool,
    ) -> crate::result::Result<WinRTValue> {
        unsafe { self.from_out_inner(ptr, true, winrt_interface_context) }
    }

    unsafe fn from_out_inner(
        &self,
        ptr: *mut std::ffi::c_void,
        verified_abi: bool,
        winrt_interface_context: bool,
    ) -> crate::result::Result<WinRTValue> {
        unsafe {
            match self.kind {
                TypeKind::Bool => Ok(WinRTValue::Bool(*(ptr as *mut u8) != 0)),
                TypeKind::I8 => Ok(WinRTValue::I8(*(ptr as *mut i8))),
                TypeKind::U8 => Ok(WinRTValue::U8(*(ptr as *mut u8))),
                TypeKind::I16 => Ok(WinRTValue::I16(*(ptr as *mut i16))),
                TypeKind::U16 | TypeKind::Char16 => Ok(WinRTValue::U16(*(ptr as *mut u16))),
                TypeKind::I32 => Ok(WinRTValue::I32(*(ptr as *mut i32))),
                TypeKind::Enum(_) => Ok(WinRTValue::Enum {
                    value: *(ptr as *mut i32),
                    type_handle: self.clone(),
                }),
                TypeKind::U32 => Ok(WinRTValue::U32(*(ptr as *mut u32))),
                TypeKind::I64 => Ok(WinRTValue::I64(*(ptr as *mut i64))),
                TypeKind::U64 => Ok(WinRTValue::U64(*(ptr as *mut u64))),
                TypeKind::F32 => Ok(WinRTValue::F32(*(ptr as *mut f32))),
                TypeKind::F64 => Ok(WinRTValue::F64(*(ptr as *mut f64))),

                TypeKind::Object
                | TypeKind::Interface(_)
                | TypeKind::Delegate(_)
                | TypeKind::RuntimeClass(_) => {
                    if ptr.is_null() {
                        Ok(WinRTValue::Null)
                    } else if verified_abi {
                        let (known_iid, is_inspectable) = self
                            .table
                            .output_provenance_for_kind(self.kind, winrt_interface_context);
                        Ok(WinRTValue::object_from_verified_abi(
                            IUnknown::from_raw(ptr),
                            known_iid,
                            is_inspectable,
                        ))
                    } else {
                        Ok(WinRTValue::object(IUnknown::from_raw(ptr)))
                    }
                }

                TypeKind::HString => Ok(WinRTValue::HString(std::mem::transmute(ptr))),

                TypeKind::HResult => Ok(WinRTValue::HResult(windows_core::HRESULT(
                    *(ptr as *mut i32),
                ))),

                TypeKind::Parameterized(idx) => {
                    if ptr.is_null() {
                        return Ok(WinRTValue::Null);
                    }
                    let (generic_def, args) = self.table.get_parameterized(idx);
                    if is_async_piid(generic_def) {
                        let raw = IUnknown::from_raw(ptr);
                        let iid = self.iid().unwrap();
                        make_async_value_from_kind(raw, generic_def, iid, &args, &self.table)
                    } else if verified_abi {
                        let (known_iid, is_inspectable) = self
                            .table
                            .output_provenance_for_kind(self.kind, winrt_interface_context);
                        Ok(WinRTValue::object_from_verified_abi(
                            IUnknown::from_raw(ptr),
                            known_iid,
                            is_inspectable,
                        ))
                    } else {
                        Ok(WinRTValue::object(IUnknown::from_raw(ptr)))
                    }
                }

                TypeKind::IAsyncAction
                | TypeKind::IAsyncActionWithProgress(_)
                | TypeKind::IAsyncOperation(_)
                | TypeKind::IAsyncOperationWithProgress(_) => {
                    if ptr.is_null() {
                        return Ok(WinRTValue::Null);
                    }
                    let raw = IUnknown::from_raw(ptr);
                    let info: windows_future::IAsyncInfo = raw
                        .cast()
                        .map_err(|e| crate::result::Error::WindowsError(e))?;
                    Ok(WinRTValue::Async(crate::value::AsyncInfo {
                        info,
                        async_type: self.clone(),
                    }))
                }

                _ => Err(crate::result::Error::InvalidTypeAbiToWinRT(
                    self.kind,
                    AbiType::Ptr,
                )),
            }
        }
    }

    /// Convert a raw `AbiValue` output into a `WinRTValue`.
    ///
    /// For COM object types, returns a fail-closed `WinRTValue::Object` with
    /// unknown provenance (`known_iid == GUID::zeroed()`, `is_inspectable == false`)
    /// so external callers cannot fabricate verified provenance without `QueryInterface`.
    pub fn from_out_value(&self, out: &AbiValue) -> crate::result::Result<WinRTValue> {
        unsafe { self.from_out_value_inner(out, false, false) }
    }

    /// Convert an `AbiValue` written by a native COM/WinRT `[out]` or direct
    /// return ABI slot matching `self.kind` into a `WinRTValue` with verified provenance.
    ///
    /// # Safety
    /// - Pointer values in `out` MUST be valid `+1` pointers (or null) written
    ///   by a native COM/WinRT method whose ABI contract matches `self.kind` and
    ///   `winrt_interface_context`.
    pub(crate) unsafe fn from_out_value_verified(
        &self,
        out: &AbiValue,
        winrt_interface_context: bool,
    ) -> crate::result::Result<WinRTValue> {
        unsafe { self.from_out_value_inner(out, true, winrt_interface_context) }
    }

    unsafe fn from_out_value_inner(
        &self,
        out: &AbiValue,
        verified_abi: bool,
        winrt_interface_context: bool,
    ) -> crate::result::Result<WinRTValue> {
        use crate::result::Error;
        match (self.kind, out) {
            (TypeKind::Bool, AbiValue::Bool(v)) => Ok(WinRTValue::Bool(*v != 0)),
            (TypeKind::I8, AbiValue::I8(v)) => Ok(WinRTValue::I8(*v)),
            (TypeKind::U8, AbiValue::U8(v)) => Ok(WinRTValue::U8(*v)),
            (TypeKind::I16, AbiValue::I16(v)) => Ok(WinRTValue::I16(*v)),
            (TypeKind::U16 | TypeKind::Char16, AbiValue::U16(v)) => Ok(WinRTValue::U16(*v)),
            (TypeKind::I32, AbiValue::I32(v)) => Ok(WinRTValue::I32(*v)),
            (TypeKind::Enum(_), AbiValue::I32(v)) if self.underlying_kind() == TypeKind::I32 => {
                Ok(WinRTValue::Enum {
                    value: *v,
                    type_handle: self.clone(),
                })
            }
            (TypeKind::Enum(_), AbiValue::U32(v)) if self.underlying_kind() == TypeKind::U32 => {
                Ok(WinRTValue::Enum {
                    value: *v as i32,
                    type_handle: self.clone(),
                })
            }
            (TypeKind::U32, AbiValue::U32(v)) => Ok(WinRTValue::U32(*v)),
            (TypeKind::I64, AbiValue::I64(v)) => Ok(WinRTValue::I64(*v)),
            (TypeKind::U64, AbiValue::U64(v)) => Ok(WinRTValue::U64(*v)),
            (TypeKind::F32, AbiValue::F32(v)) => Ok(WinRTValue::F32(*v)),
            (TypeKind::F64, AbiValue::F64(v)) => Ok(WinRTValue::F64(*v)),
            (TypeKind::Guid, AbiValue::Guid(v)) => Ok(WinRTValue::Guid(*v)),

            (
                TypeKind::Object
                | TypeKind::Interface(_)
                | TypeKind::Delegate(_)
                | TypeKind::RuntimeClass(_),
                AbiValue::Pointer(p),
            ) => {
                if p.is_null() {
                    Ok(WinRTValue::Null)
                } else if verified_abi {
                    let (known_iid, is_inspectable) = self
                        .table
                        .output_provenance_for_kind(self.kind, winrt_interface_context);
                    Ok(unsafe {
                        WinRTValue::object_from_verified_abi(
                            IUnknown::from_raw(*p),
                            known_iid,
                            is_inspectable,
                        )
                    })
                } else {
                    Ok(WinRTValue::object(unsafe { IUnknown::from_raw(*p) }))
                }
            }

            (TypeKind::HString, AbiValue::Pointer(p)) => {
                Ok(WinRTValue::HString(unsafe { core::mem::transmute(*p) }))
            }

            (TypeKind::HResult, AbiValue::I32(hr)) => {
                Ok(WinRTValue::HResult(windows_core::HRESULT(*hr)))
            }

            (TypeKind::Parameterized(idx), AbiValue::Pointer(p)) => {
                if p.is_null() {
                    return Ok(WinRTValue::Null);
                }
                let (generic_def, args) = self.table.get_parameterized(idx);
                if is_async_piid(generic_def) {
                    let raw = unsafe { IUnknown::from_raw(*p) };
                    let iid = self.iid().unwrap();
                    make_async_value_from_kind(raw, generic_def, iid, &args, &self.table)
                } else if verified_abi {
                    let (known_iid, is_inspectable) = self
                        .table
                        .output_provenance_for_kind(self.kind, winrt_interface_context);
                    Ok(unsafe {
                        WinRTValue::object_from_verified_abi(
                            IUnknown::from_raw(*p),
                            known_iid,
                            is_inspectable,
                        )
                    })
                } else {
                    Ok(WinRTValue::object(unsafe { IUnknown::from_raw(*p) }))
                }
            }

            (
                TypeKind::IAsyncAction
                | TypeKind::IAsyncActionWithProgress(_)
                | TypeKind::IAsyncOperation(_)
                | TypeKind::IAsyncOperationWithProgress(_),
                AbiValue::Pointer(_),
            ) => match out {
                AbiValue::Pointer(p) => unsafe {
                    self.from_out_inner(*p, verified_abi, winrt_interface_context)
                },
                _ => unreachable!(),
            },

            (TypeKind::OutValue(_), _) => Err(Error::InvalidNestedOutType(self.kind)),
            _ => Err(Error::InvalidTypeAbiToWinRT(self.kind, out.abi_type())),
        }
    }
}

// ===========================================================================
// Free functions (async helpers)
// ===========================================================================

fn is_async_piid(generic_def: TypeKind) -> bool {
    let piid = match generic_def {
        TypeKind::Generic { piid, .. } => piid,
        TypeKind::Interface(iid) => iid,
        _ => return false,
    };
    piid == IASYNC_ACTION
        || piid == IASYNC_OPERATION
        || piid == IASYNC_ACTION_WITH_PROGRESS
        || piid == IASYNC_OPERATION_WITH_PROGRESS
}

fn make_async_value_from_kind(
    raw: IUnknown,
    generic_def: TypeKind,
    _iid: GUID,
    args: &[TypeKind],
    table: &Arc<MetadataTable>,
) -> crate::result::Result<WinRTValue> {
    let async_type = normalize_async_type(generic_def, args, table)?;

    let info: windows_future::IAsyncInfo = raw
        .cast()
        .map_err(|e| crate::result::Error::WindowsError(e))?;

    Ok(WinRTValue::Async(crate::value::AsyncInfo {
        info,
        async_type,
    }))
}

fn normalize_async_type(
    generic_def: TypeKind,
    args: &[TypeKind],
    table: &Arc<MetadataTable>,
) -> crate::result::Result<TypeHandle> {
    let (piid, declared_arity) = match generic_def {
        TypeKind::Generic { piid, arity } => (piid, Some(arity as usize)),
        TypeKind::Interface(iid) => (iid, None),
        _ => return Err(invalid_async_type()),
    };
    if declared_arity.is_some_and(|arity| arity != args.len()) {
        return Err(invalid_async_type());
    }

    match (piid, args) {
        (IASYNC_ACTION, []) => Ok(table.async_action()),
        (IASYNC_OPERATION, [result]) => Ok(table.async_operation(&table.make(*result))),
        (IASYNC_ACTION_WITH_PROGRESS, [progress]) => {
            Ok(table.async_action_with_progress(&table.make(*progress)))
        }
        (IASYNC_OPERATION_WITH_PROGRESS, [result, progress]) => {
            Ok(table.async_operation_with_progress(&table.make(*result), &table.make(*progress)))
        }
        _ => Err(invalid_async_type()),
    }
}

fn invalid_async_type() -> crate::result::Error {
    crate::result::Error::WindowsError(windows_core::Error::new(
        windows_core::HRESULT(0x80070057u32 as i32),
        "Invalid WinRT async type",
    ))
}
