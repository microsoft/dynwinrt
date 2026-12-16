// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::ffi::c_void;
use std::alloc::Layout;
use std::borrow::Cow;
use std::ptr::NonNull;
use std::sync::Arc;
use windows_core::{IUnknown, Interface};

use crate::metadata_table::{TypeHandle, TypeKind};
use crate::value::WinRTValue;

/// Immutable, aligned raw byte backing for blittable WinRT arrays.
///
/// # Safety
/// - `as_ptr()` must remain valid for reads of `byte_len()` bytes for the
///   lifetime of `&self`.
/// - When `byte_len() > 0`, `as_ptr()` must be non-null and aligned to at least
///   `alignment()` (a power of two).
/// - The exposed bytes must remain immutable for the lifetime of the backing.
/// - Dropping the backing must be safe from any thread without COM apartment
///   requirements.
pub unsafe trait RawArrayBacking: Send + Sync {
    fn as_ptr(&self) -> *const u8;
    fn byte_len(&self) -> usize;
    fn alignment(&self) -> usize;
}

struct AlignedRawBuffer {
    ptr: NonNull<u8>,
    layout: Layout,
}

// Safety: AlignedRawBuffer owns immutable blittable bytes with no COM references.
unsafe impl Send for AlignedRawBuffer {}
unsafe impl Sync for AlignedRawBuffer {}

impl AlignedRawBuffer {
    fn alloc_copied(bytes: &[u8], align: usize) -> crate::result::Result<Self> {
        let align = align.max(1);
        if bytes.is_empty() {
            let layout = Layout::from_size_align(0, align).map_err(|_| {
                crate::result::Error::WindowsError(windows_core::Error::new(
                    windows_core::HRESULT(0x80070057u32 as i32),
                    "invalid array element alignment",
                ))
            })?;
            // Safety: `align >= 1` guarantees a non-null dangling pointer.
            let ptr = unsafe { NonNull::new_unchecked(std::ptr::without_provenance_mut(align)) };
            return Ok(Self { ptr, layout });
        }
        let layout = Layout::from_size_align(bytes.len(), align).map_err(|_| {
            crate::result::Error::WindowsError(windows_core::Error::new(
                windows_core::HRESULT(0x80070057u32 as i32),
                "array byte length overflows allocation layout",
            ))
        })?;
        let raw = unsafe { std::alloc::alloc(layout) };
        let Some(ptr) = NonNull::new(raw) else {
            return Err(crate::result::Error::WindowsError(
                windows_core::Error::from_hresult(windows_core::HRESULT(0x8007000Eu32 as i32)),
            ));
        };
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.as_ptr(), bytes.len());
        }
        Ok(Self { ptr, layout })
    }

    fn alloc_with<E>(
        byte_len: usize,
        align: usize,
        fill: impl FnOnce(*mut u8, usize) -> std::result::Result<(), E>,
    ) -> std::result::Result<crate::result::Result<Self>, E> {
        let align = align.max(1);
        if byte_len == 0 {
            let layout = match Layout::from_size_align(0, align) {
                Ok(layout) => layout,
                Err(_) => {
                    return Ok(Err(crate::result::Error::WindowsError(
                        windows_core::Error::new(
                            windows_core::HRESULT(0x80070057u32 as i32),
                            "invalid array element alignment",
                        ),
                    )));
                }
            };
            // Safety: `align >= 1` guarantees a non-null dangling pointer.
            let ptr = unsafe { NonNull::new_unchecked(std::ptr::without_provenance_mut(align)) };
            return Ok(Ok(Self { ptr, layout }));
        }
        let layout = match Layout::from_size_align(byte_len, align) {
            Ok(layout) => layout,
            Err(_) => {
                return Ok(Err(crate::result::Error::WindowsError(
                    windows_core::Error::new(
                        windows_core::HRESULT(0x80070057u32 as i32),
                        "array byte length overflows allocation layout",
                    ),
                )));
            }
        };
        let raw = unsafe { std::alloc::alloc(layout) };
        let Some(ptr) = NonNull::new(raw) else {
            return Ok(Err(crate::result::Error::WindowsError(
                windows_core::Error::from_hresult(windows_core::HRESULT(0x8007000Eu32 as i32)),
            )));
        };
        let buffer = Self { ptr, layout };
        fill(buffer.ptr.as_ptr(), byte_len)?;
        Ok(Ok(buffer))
    }

    fn alloc_bools(values: &[bool]) -> crate::result::Result<Self> {
        let layout = Layout::from_size_align(values.len(), 1).map_err(|_| {
            crate::result::Error::WindowsError(windows_core::Error::new(
                windows_core::HRESULT(0x80070057u32 as i32),
                "array byte length overflows allocation layout",
            ))
        })?;
        if values.is_empty() {
            return Ok(Self {
                ptr: NonNull::dangling(),
                layout,
            });
        }
        let raw = unsafe { std::alloc::alloc(layout) };
        let Some(ptr) = NonNull::new(raw) else {
            return Err(crate::result::Error::WindowsError(
                windows_core::Error::from_hresult(windows_core::HRESULT(0x8007000Eu32 as i32)),
            ));
        };
        unsafe {
            for (index, &value) in values.iter().enumerate() {
                ptr.as_ptr().add(index).write(u8::from(value));
            }
        }
        Ok(Self { ptr, layout })
    }
}

impl Drop for AlignedRawBuffer {
    fn drop(&mut self) {
        if self.layout.size() > 0 {
            unsafe { std::alloc::dealloc(self.ptr.as_ptr(), self.layout) };
        }
    }
}

unsafe impl RawArrayBacking for AlignedRawBuffer {
    fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }

    fn byte_len(&self) -> usize {
        self.layout.size()
    }

    fn alignment(&self) -> usize {
        self.layout.align()
    }
}

struct CoTaskMemBacking {
    ptr: NonNull<u8>,
    byte_len: usize,
    alignment: usize,
}

// Safety: CoTaskMemBacking owns immutable strictly-blittable COM-free bytes;
// CoTaskMemFree is process-heap backed and safe from any thread without COM apartments.
unsafe impl Send for CoTaskMemBacking {}
unsafe impl Sync for CoTaskMemBacking {}

impl Drop for CoTaskMemBacking {
    fn drop(&mut self) {
        unsafe {
            windows::Win32::System::Com::CoTaskMemFree(Some(self.ptr.as_ptr().cast()));
        }
    }
}

unsafe impl RawArrayBacking for CoTaskMemBacking {
    fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }

    fn byte_len(&self) -> usize {
        self.byte_len
    }

    fn alignment(&self) -> usize {
        self.alignment
    }
}

/// Owned read-only lease over the contiguous ABI bytes of a strictly-blittable
/// [`ArrayData`]. Shares `ArrayBuffer::Raw` storage in O(1) via `Arc`.
pub struct RawArrayLease {
    _owner: Option<Arc<dyn RawArrayBacking>>,
    ptr: *const u8,
    len: usize,
    element_size: usize,
}

// Safety: `RawArrayBacking` is `Send + Sync` and immutable; when `_owner` is
// `None`, `len == 0` and `ptr` is an aligned non-null dangling pointer.
unsafe impl Send for RawArrayLease {}
unsafe impl Sync for RawArrayLease {}

impl RawArrayLease {
    /// Non-null, element-aligned pointer to the contiguous ABI bytes.
    pub fn as_ptr(&self) -> *const u8 {
        self.ptr
    }

    /// Number of elements in the array.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// ABI byte size of one element.
    pub fn element_size(&self) -> usize {
        self.element_size
    }

    /// Total byte length (`len * element_size`).
    pub fn byte_len(&self) -> usize {
        self.len * self.element_size
    }
}

fn collect_bool_offsets(element_type: &TypeHandle, base_offset: usize, offsets: &mut Vec<usize>) {
    match element_type.kind() {
        TypeKind::Bool => offsets.push(base_offset),
        TypeKind::Struct(_) => {
            for index in 0..element_type.field_count() {
                let field_type = element_type.field_type(index);
                if contains_bool(&field_type) {
                    let offset = base_offset + element_type.field_offset(index);
                    collect_bool_offsets(&field_type, offset, offsets);
                }
            }
        }
        _ => {}
    }
}

unsafe fn normalize_bool_bytes_raw(element_type: &TypeHandle, ptr: *mut u8, len: usize) {
    if len == 0 || !contains_bool(element_type) {
        return;
    }
    if element_type.kind() == TypeKind::Bool {
        for index in 0..len {
            unsafe {
                let slot = ptr.add(index);
                *slot = u8::from(*slot != 0);
            }
        }
        return;
    }
    let elem_size = element_type.element_size();
    let mut offsets = Vec::new();
    collect_bool_offsets(element_type, 0, &mut offsets);
    for index in 0..len {
        let elem_base = index * elem_size;
        for &rel in &offsets {
            unsafe {
                let slot = ptr.add(elem_base + rel);
                *slot = u8::from(*slot != 0);
            }
        }
    }
}

/// True when `element_type` is `Bool` or a struct containing a `Bool` field
/// (recursively). Such types require canonical 0/1 byte normalization.
pub(crate) fn contains_bool(element_type: &TypeHandle) -> bool {
    match element_type.kind() {
        TypeKind::Bool => true,
        TypeKind::Struct(_) => (0..element_type.field_count())
            .any(|index| contains_bool(&element_type.field_type(index))),
        _ => false,
    }
}

/// True when `element_type` has a self-contained, drop-free, COM-free ABI layout
/// that can be stored directly as contiguous raw bytes.
pub fn is_strictly_blittable_type(element_type: &TypeHandle) -> bool {
    is_strictly_blittable(element_type)
}

pub(crate) fn is_strictly_blittable(element_type: &TypeHandle) -> bool {
    match element_type.kind() {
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
        | TypeKind::Guid
        | TypeKind::Enum(_) => true,
        TypeKind::Struct(_) => {
            element_type.size_of() > 0
                && element_type.align_of().is_power_of_two()
                && (0..element_type.field_count())
                    .all(|index| is_strictly_blittable(&element_type.field_type(index)))
        }
        _ => false,
    }
}

// ======================================================================
// Struct field helpers for array element Drop/Clone
// ======================================================================

/// Check if a struct TypeHandle has any non-blittable fields (recursively).
fn has_struct_non_blittable_fields(handle: &TypeHandle) -> bool {
    let count = handle.field_count();
    for i in 0..count {
        let kind = handle.table().field_kind(handle.kind(), i);
        if kind.needs_drop() {
            return true;
        }
        if let TypeKind::Struct(_) = kind {
            let field_handle = handle.field_type(i);
            if has_struct_non_blittable_fields(&field_handle) {
                return true;
            }
        }
    }
    false
}

unsafe fn release_struct_fields_prefix(handle: &TypeHandle, ptr: *const u8, field_limit: usize) {
    for i in (0..field_limit).rev() {
        let kind = handle.table().field_kind(handle.kind(), i);
        if !kind.needs_drop_recursive() {
            continue;
        }
        let offset = handle.field_offset(i);
        unsafe {
            match kind {
                TypeKind::HString => {
                    let raw = *(ptr.add(offset) as *const *mut c_void);
                    if !raw.is_null() {
                        let _hstr: windows_core::HSTRING = std::mem::transmute(raw);
                    }
                }
                kind if kind.is_com_pointer() => {
                    let raw = *(ptr.add(offset) as *const *mut c_void);
                    if !raw.is_null() {
                        let _obj = IUnknown::from_raw(raw);
                    }
                }
                TypeKind::Struct(_) => {
                    let field_handle = handle.field_type(i);
                    release_struct_fields(&field_handle, ptr.add(offset));
                }
                _ => {}
            }
        }
    }
}

/// Release non-blittable fields inside a struct stored in a raw buffer.
/// Recursively handles nested structs. Does NOT free the buffer itself.
unsafe fn release_struct_fields(handle: &TypeHandle, ptr: *const u8) {
    unsafe { release_struct_fields_prefix(handle, ptr, handle.field_count()) };
}

/// Duplicate non-blittable fields inside a struct in a raw buffer (after memcpy).
/// Recursively handles nested structs. On failure at field `i`, releases all
/// already-duplicated fields `0..i` of this element before returning `Err`.
unsafe fn duplicate_struct_fields(
    handle: &TypeHandle,
    ptr: *mut u8,
) -> std::result::Result<(), windows_core::HRESULT> {
    let count = handle.field_count();
    for i in 0..count {
        let kind = handle.table().field_kind(handle.kind(), i);
        if !kind.needs_drop_recursive() {
            continue;
        }
        let offset = handle.field_offset(i);
        let step: std::result::Result<(), windows_core::HRESULT> = unsafe {
            match kind {
                TypeKind::HString => {
                    let raw = *(ptr.add(offset) as *const *mut c_void);
                    if !raw.is_null() {
                        let hstr: &windows_core::HSTRING =
                            &*((&raw) as *const *mut c_void as *const windows_core::HSTRING);
                        let cloned: *mut c_void = std::mem::transmute(hstr.clone());
                        (ptr.add(offset) as *mut *mut c_void).write(cloned);
                    }
                    Ok(())
                }
                kind if kind.is_com_pointer() => {
                    let raw = *(ptr.add(offset) as *const *mut c_void);
                    if !raw.is_null() {
                        match crate::com_helpers::com_to_usize(raw) {
                            Ok(cloned) => {
                                (ptr.add(offset) as *mut *mut c_void).write(cloned as *mut c_void);
                                Ok(())
                            }
                            Err(hr) => Err(hr),
                        }
                    } else {
                        Ok(())
                    }
                }
                TypeKind::Struct(_) => {
                    let field_handle = handle.field_type(i);
                    duplicate_struct_fields(&field_handle, ptr.add(offset))
                }
                _ => Ok(()),
            }
        };
        if let Err(hr) = step {
            unsafe { release_struct_fields_prefix(handle, ptr, i) };
            return Err(hr);
        }
    }
    Ok(())
}

/// How the array data is stored.
enum ArrayBuffer {
    /// User-built array (for PassArray). Elements are owned WinRTValues.
    /// Serialized to raw bytes only at FFI call time.
    Values(Vec<WinRTValue>),
    /// Immutable contiguous ABI-formatted bytes for strictly blittable,
    /// drop-free element types (scalars, enums, HRESULT, GUID, blittable structs).
    /// Clone is O(1) via Arc and guaranteed aligned to `element_type.align_of()`.
    Raw {
        ptr: *const u8,
        len: usize,
        _owner: Arc<dyn RawArrayBacking>,
    },
    /// WinRT-allocated buffer (ReceiveArray / FillArray).
    /// Owns the buffer AND the element references.
    /// Drop releases non-blittable elements, then CoTaskMemFree.
    CoTaskMem { ptr: *mut c_void, len: usize },
}

impl std::fmt::Debug for ArrayBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ArrayBuffer::Values(v) => write!(f, "Values({} elements)", v.len()),
            ArrayBuffer::Raw { ptr, len, .. } => write!(f, "Raw({:p}, {} elements)", ptr, len),
            ArrayBuffer::CoTaskMem { ptr, len } => {
                write!(f, "CoTaskMem({:p}, {} elements)", ptr, len)
            }
        }
    }
}

/// Holds a dynamically-typed WinRT array.
///
/// Three representations:
/// - `Values`: owned `Vec<WinRTValue>`, used for non-blittable / legacy caller arrays.
///   Clone/Drop delegate to WinRTValue which handles refcounting automatically.
/// - `Raw`: immutable `Arc`-owned aligned contiguous ABI bytes for blittable types.
///   Clone is O(1) and PassArray borrows the buffer without repacking.
/// - `CoTaskMem`: raw byte buffer from WinRT (ReceiveArray/FillArray).
///   Clone/Drop manually handle per-element refcounting on raw bytes.
pub struct ArrayData {
    pub element_type: TypeHandle,
    buffer: ArrayBuffer,
}

impl std::fmt::Debug for ArrayData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArrayData")
            .field("element_type", &self.element_type)
            .field("buffer", &self.buffer)
            .finish()
    }
}

impl ArrayData {
    pub fn empty(element_type: TypeHandle) -> Self {
        ArrayData {
            element_type,
            buffer: ArrayBuffer::CoTaskMem {
                ptr: std::ptr::null_mut(),
                len: 0,
            },
        }
    }

    /// Create an ArrayData from owned WinRTValues.
    /// Used for PassArray in-params. The values are cloned and owned by this ArrayData.
    pub fn from_values(element_type: TypeHandle, values: &[WinRTValue]) -> Self {
        ArrayData {
            element_type,
            buffer: ArrayBuffer::Values(values.to_vec()),
        }
    }

    /// Validate a Python-facing WinRT array before taking independent
    /// ownership of its elements. Nested arrays have no supported element ABI.
    pub fn try_from_values(
        element_type: TypeHandle,
        values: &[WinRTValue],
    ) -> windows_core::Result<Self> {
        if matches!(
            element_type.kind(),
            TypeKind::Array(_)
                | TypeKind::ArrayOfIUnknown
                | TypeKind::Generic { .. }
                | TypeKind::OutValue(_)
        ) {
            return Err(windows_core::Error::new(
                windows_core::HRESULT(0x80070057u32 as i32),
                "nested WinRT arrays or ABI-only element types have no supported array element contract",
            ));
        }
        for (index, value) in values.iter().enumerate() {
            if matches!(
                value,
                WinRTValue::Array(_)
                    | WinRTValue::ArrayOfIUnknown(_)
                    | WinRTValue::RawPtr(_)
                    | WinRTValue::OutValue(..)
            ) {
                return Err(windows_core::Error::new(
                    windows_core::HRESULT(0x80070057u32 as i32),
                    &format!(
                        "Array element {index}: nested WinRT arrays or raw ABI values are unsupported"
                    ),
                ));
            }
            crate::native_call::validate_array_element(&element_type, value, index)?;
        }
        let mut prepared = Vec::with_capacity(values.len());
        for (index, value) in values.iter().enumerate() {
            let coerced =
                crate::native_call::coerce_input_object(&element_type, value).map_err(|error| {
                    windows_core::Error::new(
                        error.code(),
                        &format!("Array element {index}: {}", error.message()),
                    )
                })?;
            prepared.push(coerced.unwrap_or_else(|| value.clone()));
        }
        if is_strictly_blittable(&element_type) {
            if prepared.is_empty() {
                return Ok(Self::empty(element_type));
            }
            let mut serialized = serialize_to_buffer(&element_type, &prepared);
            unsafe {
                normalize_bool_bytes_raw(&element_type, serialized.as_mut_ptr(), prepared.len());
            }
            let owner = Arc::new(
                AlignedRawBuffer::alloc_copied(&serialized, element_type.align_of()).map_err(
                    |error| match error {
                        crate::result::Error::WindowsError(err) => err,
                        other => windows_core::Error::new(
                            windows_core::HRESULT(0x80070057u32 as i32),
                            &other.message(),
                        ),
                    },
                )?,
            );
            let ptr = owner.as_ptr();
            return Ok(ArrayData {
                element_type,
                buffer: ArrayBuffer::Raw {
                    ptr,
                    len: prepared.len(),
                    _owner: owner,
                },
            });
        }
        Ok(Self::from_owned_values(element_type, prepared))
    }

    /// Inspect the owned values as well as the declared element type: internal
    /// arrays may carry a mismatched payload even if metadata claims a scalar.
    pub fn contains_com_references(&self) -> bool {
        match &self.buffer {
            // Raw storage can only be constructed for strictly blittable, COM-free types.
            ArrayBuffer::Raw { .. } => false,
            ArrayBuffer::Values(values) => {
                self.element_type.contains_com_references()
                    || values.iter().any(WinRTValue::contains_com_references)
            }
            ArrayBuffer::CoTaskMem { .. } => self.element_type.contains_com_references(),
        }
    }

    pub(crate) fn from_owned_values(element_type: TypeHandle, values: Vec<WinRTValue>) -> Self {
        Self {
            element_type,
            buffer: ArrayBuffer::Values(values),
        }
    }

    /// Create an ArrayData backed by an immutable external raw byte owner
    /// (for example, an immutable Python `bytes` object).
    ///
    /// Rejects non-blittable types, `Bool` and structs containing `Bool` fields
    /// (which require normalized 0/1 bytes), misaligned pointers, and byte
    /// lengths not divisible by `element_size`.
    pub fn from_raw_backing(
        element_type: TypeHandle,
        backing: Arc<dyn RawArrayBacking>,
    ) -> crate::result::Result<Self> {
        if !is_strictly_blittable(&element_type) || contains_bool(&element_type) {
            return Err(crate::result::Error::WindowsError(
                windows_core::Error::new(
                    windows_core::HRESULT(0x80070057u32 as i32),
                    "external raw array backing requires a non-bool strictly blittable element type",
                ),
            ));
        }
        let elem_size = element_type.element_size();
        let required_align = element_type.align_of();
        let byte_len = backing.byte_len();
        if elem_size == 0 || !byte_len.is_multiple_of(elem_size) {
            return Err(crate::result::Error::WindowsError(
                windows_core::Error::new(
                    windows_core::HRESULT(0x80070057u32 as i32),
                    "raw array backing byte length is not a multiple of the element size",
                ),
            ));
        }
        let len = byte_len / elem_size;
        if len == 0 {
            return Ok(Self::empty(element_type));
        }
        let ptr = backing.as_ptr();
        if ptr.is_null()
            || backing.alignment() < required_align
            || !(ptr as usize).is_multiple_of(required_align)
        {
            return Err(crate::result::Error::WindowsError(
                windows_core::Error::new(
                    windows_core::HRESULT(0x80070057u32 as i32),
                    "raw array backing pointer is null or under-aligned for the element type",
                ),
            ));
        }
        Ok(ArrayData {
            element_type,
            buffer: ArrayBuffer::Raw {
                ptr,
                len,
                _owner: backing,
            },
        })
    }

    fn from_scalar_slice<T: Copy>(
        element_type: TypeHandle,
        values: &[T],
    ) -> crate::result::Result<Self> {
        let elem_size = element_type.element_size();
        debug_assert_eq!(std::mem::size_of::<T>(), elem_size);
        if values.is_empty() {
            return Ok(Self::empty(element_type));
        }
        let byte_len = values.len().checked_mul(elem_size).ok_or_else(|| {
            crate::result::Error::WindowsError(windows_core::Error::new(
                windows_core::HRESULT(0x80070057u32 as i32),
                "array byte length overflows usize",
            ))
        })?;
        let align = element_type.align_of().max(std::mem::align_of::<T>());
        let raw_bytes =
            unsafe { std::slice::from_raw_parts(values.as_ptr().cast::<u8>(), byte_len) };
        let owner = Arc::new(AlignedRawBuffer::alloc_copied(raw_bytes, align)?);
        let ptr = owner.as_ptr();
        Ok(ArrayData {
            element_type,
            buffer: ArrayBuffer::Raw {
                ptr,
                len: values.len(),
                _owner: owner,
            },
        })
    }

    pub fn from_bool_slice(
        element_type: TypeHandle,
        values: &[bool],
    ) -> crate::result::Result<Self> {
        if element_type.kind() != TypeKind::Bool {
            return Err(crate::result::Error::InvalidType(
                TypeKind::Bool,
                element_type.kind(),
            ));
        }
        if values.is_empty() {
            return Ok(Self::empty(element_type));
        }
        let owner = Arc::new(AlignedRawBuffer::alloc_bools(values)?);
        let ptr = owner.as_ptr();
        Ok(ArrayData {
            element_type,
            buffer: ArrayBuffer::Raw {
                ptr,
                len: values.len(),
                _owner: owner,
            },
        })
    }

    pub fn from_i8_slice(element_type: TypeHandle, values: &[i8]) -> crate::result::Result<Self> {
        if element_type.kind() != TypeKind::I8 {
            return Err(crate::result::Error::InvalidType(
                TypeKind::I8,
                element_type.kind(),
            ));
        }
        Self::from_scalar_slice(element_type, values)
    }

    pub fn from_u8_slice(element_type: TypeHandle, values: &[u8]) -> crate::result::Result<Self> {
        if element_type.kind() != TypeKind::U8 {
            return Err(crate::result::Error::InvalidType(
                TypeKind::U8,
                element_type.kind(),
            ));
        }
        Self::from_scalar_slice(element_type, values)
    }

    pub fn from_i16_slice(element_type: TypeHandle, values: &[i16]) -> crate::result::Result<Self> {
        if element_type.kind() != TypeKind::I16 {
            return Err(crate::result::Error::InvalidType(
                TypeKind::I16,
                element_type.kind(),
            ));
        }
        Self::from_scalar_slice(element_type, values)
    }

    pub fn from_u16_slice(element_type: TypeHandle, values: &[u16]) -> crate::result::Result<Self> {
        if !matches!(element_type.kind(), TypeKind::U16 | TypeKind::Char16) {
            return Err(crate::result::Error::InvalidType(
                TypeKind::U16,
                element_type.kind(),
            ));
        }
        Self::from_scalar_slice(element_type, values)
    }

    pub fn from_i32_slice(element_type: TypeHandle, values: &[i32]) -> crate::result::Result<Self> {
        if !matches!(
            element_type.underlying_kind(),
            TypeKind::I32 | TypeKind::HResult
        ) {
            return Err(crate::result::Error::InvalidType(
                TypeKind::I32,
                element_type.kind(),
            ));
        }
        Self::from_scalar_slice(element_type, values)
    }

    pub fn from_u32_slice(element_type: TypeHandle, values: &[u32]) -> crate::result::Result<Self> {
        if element_type.underlying_kind() != TypeKind::U32 {
            return Err(crate::result::Error::InvalidType(
                TypeKind::U32,
                element_type.kind(),
            ));
        }
        Self::from_scalar_slice(element_type, values)
    }

    pub fn from_i64_slice(element_type: TypeHandle, values: &[i64]) -> crate::result::Result<Self> {
        if element_type.kind() != TypeKind::I64 {
            return Err(crate::result::Error::InvalidType(
                TypeKind::I64,
                element_type.kind(),
            ));
        }
        Self::from_scalar_slice(element_type, values)
    }

    pub fn from_u64_slice(element_type: TypeHandle, values: &[u64]) -> crate::result::Result<Self> {
        if element_type.kind() != TypeKind::U64 {
            return Err(crate::result::Error::InvalidType(
                TypeKind::U64,
                element_type.kind(),
            ));
        }
        Self::from_scalar_slice(element_type, values)
    }

    pub fn from_f32_slice(element_type: TypeHandle, values: &[f32]) -> crate::result::Result<Self> {
        if element_type.kind() != TypeKind::F32 {
            return Err(crate::result::Error::InvalidType(
                TypeKind::F32,
                element_type.kind(),
            ));
        }
        Self::from_scalar_slice(element_type, values)
    }

    pub fn from_f64_slice(element_type: TypeHandle, values: &[f64]) -> crate::result::Result<Self> {
        if element_type.kind() != TypeKind::F64 {
            return Err(crate::result::Error::InvalidType(
                TypeKind::F64,
                element_type.kind(),
            ));
        }
        Self::from_scalar_slice(element_type, values)
    }

    /// Copy `len` strictly blittable elements from an ABI source pointer into
    /// contiguous aligned storage. Normalizes `Bool` elements and nested `Bool`
    /// struct fields to `0` or `1`.
    pub(crate) unsafe fn from_blittable_abi_copy(
        element_type: TypeHandle,
        source: *const u8,
        len: usize,
    ) -> crate::result::Result<Self> {
        debug_assert!(is_strictly_blittable(&element_type));
        if len == 0 {
            return Ok(Self::empty(element_type));
        }
        let elem_size = element_type.element_size();
        let byte_len = len.checked_mul(elem_size).ok_or_else(|| {
            crate::result::Error::WindowsError(windows_core::Error::new(
                windows_core::HRESULT(0x80070057u32 as i32),
                "array byte length overflows usize",
            ))
        })?;
        let Ok(buffer) = AlignedRawBuffer::alloc_with(
            byte_len,
            element_type.align_of(),
            |dst, count| -> std::result::Result<(), std::convert::Infallible> {
                unsafe {
                    std::ptr::copy_nonoverlapping(source, dst, count);
                    normalize_bool_bytes_raw(&element_type, dst, len);
                }
                Ok(())
            },
        );
        let buffer = buffer?;
        let owner = Arc::new(buffer);
        let ptr = owner.as_ptr();
        Ok(ArrayData {
            element_type,
            buffer: ArrayBuffer::Raw {
                ptr,
                len,
                _owner: owner,
            },
        })
    }

    /// Allocate contiguous aligned storage for `len` strictly-blittable elements
    /// and populate it via a single caller-supplied write (`fill`), normalizing
    /// `Bool` elements and nested `Bool` struct fields to `0`/`1` in place.
    ///
    /// # Safety
    /// Whenever `fill(dst, count)` returns `Ok(())`, it must have initialized all
    /// `count` bytes in `dst[0..count]`.
    pub unsafe fn from_aligned_bytes_with<E>(
        element_type: TypeHandle,
        len: usize,
        fill: impl FnOnce(*mut u8, usize) -> std::result::Result<(), E>,
    ) -> std::result::Result<crate::result::Result<Self>, E> {
        if !is_strictly_blittable(&element_type) {
            return Ok(Err(crate::result::Error::WindowsError(
                windows_core::Error::new(
                    windows_core::HRESULT(0x80070057u32 as i32),
                    "from_aligned_bytes_with requires a strictly blittable element type",
                ),
            )));
        }
        if len == 0 {
            return Ok(Ok(Self::empty(element_type)));
        }
        let elem_size = element_type.element_size();
        let Some(byte_len) = len.checked_mul(elem_size) else {
            return Ok(Err(crate::result::Error::WindowsError(
                windows_core::Error::new(
                    windows_core::HRESULT(0x80070057u32 as i32),
                    "array byte length overflows usize",
                ),
            )));
        };
        let buffer = match AlignedRawBuffer::alloc_with(byte_len, element_type.align_of(), fill)? {
            Ok(buffer) => buffer,
            Err(error) => return Ok(Err(error)),
        };
        unsafe {
            normalize_bool_bytes_raw(&element_type, buffer.ptr.as_ptr(), len);
        }
        let owner = Arc::new(buffer);
        let ptr = owner.as_ptr();
        Ok(Ok(ArrayData {
            element_type,
            buffer: ArrayBuffer::Raw {
                ptr,
                len,
                _owner: owner,
            },
        }))
    }

    /// True when this array's element type is strictly blittable (drop-free,
    /// COM-free, self-contained contiguous ABI layout).
    pub fn is_strictly_blittable(&self) -> bool {
        is_strictly_blittable(&self.element_type)
    }

    /// Acquire a read-only contiguous lease over this array's ABI bytes.
    ///
    /// Zero-copy (`Arc::clone`) for `Raw`-backed arrays (including strictly
    /// blittable `from_*`, `try_from_values`, and `CoTaskMem` arrays). Rejects
    /// non-blittable element types.
    pub fn acquire_raw_lease(&self) -> crate::result::Result<RawArrayLease> {
        if !is_strictly_blittable(&self.element_type) {
            return Err(crate::result::Error::WindowsError(
                windows_core::Error::new(
                    windows_core::HRESULT(0x80070057u32 as i32),
                    format!(
                        "array element type {:?} is not strictly blittable",
                        self.element_type.kind()
                    ),
                ),
            ));
        }
        let elem_size = self.element_type.element_size();
        let align = self.element_type.align_of().max(1);
        if elem_size == 0 || !align.is_power_of_two() {
            return Err(crate::result::Error::WindowsError(
                windows_core::Error::new(
                    windows_core::HRESULT(0x80070057u32 as i32),
                    "invalid blittable element layout",
                ),
            ));
        }
        let len = self.len();
        if len == 0 {
            return Ok(RawArrayLease {
                _owner: None,
                ptr: std::ptr::without_provenance(align),
                len: 0,
                element_size: elem_size,
            });
        }
        match &self.buffer {
            ArrayBuffer::Raw { ptr, len, _owner } => Ok(RawArrayLease {
                _owner: Some(Arc::clone(_owner)),
                ptr: *ptr,
                len: *len,
                element_size: elem_size,
            }),
            ArrayBuffer::CoTaskMem { ptr, len } => {
                let Some(byte_len) = len.checked_mul(elem_size) else {
                    return Err(crate::result::Error::WindowsError(
                        windows_core::Error::new(
                            windows_core::HRESULT(0x80070057u32 as i32),
                            "array byte length overflows usize",
                        ),
                    ));
                };
                if ptr.is_null() {
                    return Err(crate::result::Error::WindowsError(
                        windows_core::Error::new(
                            windows_core::HRESULT(0x80004003u32 as i32),
                            "non-empty CoTaskMem array has a null pointer",
                        ),
                    ));
                }
                let Ok(copied) = AlignedRawBuffer::alloc_with(
                    byte_len,
                    align,
                    |dst, count| -> std::result::Result<(), std::convert::Infallible> {
                        unsafe {
                            std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), dst, count);
                            normalize_bool_bytes_raw(&self.element_type, dst, *len);
                        }
                        Ok(())
                    },
                );
                let copied = copied?;
                let owner: Arc<dyn RawArrayBacking> = Arc::new(copied);
                let out_ptr = owner.as_ptr();
                Ok(RawArrayLease {
                    _owner: Some(owner),
                    ptr: out_ptr,
                    len: *len,
                    element_size: elem_size,
                })
            }
            ArrayBuffer::Values(values) => {
                for (index, value) in values.iter().enumerate() {
                    crate::native_call::validate_array_element(&self.element_type, value, index)
                        .map_err(crate::result::Error::WindowsError)?;
                }
                let mut serialized = serialize_to_buffer(&self.element_type, values);
                unsafe {
                    normalize_bool_bytes_raw(
                        &self.element_type,
                        serialized.as_mut_ptr(),
                        values.len(),
                    );
                }
                let owner: Arc<dyn RawArrayBacking> =
                    Arc::new(AlignedRawBuffer::alloc_copied(&serialized, align)?);
                let out_ptr = owner.as_ptr();
                Ok(RawArrayLease {
                    _owner: Some(owner),
                    ptr: out_ptr,
                    len: values.len(),
                    element_size: elem_size,
                })
            }
        }
    }

    /// Wrap a CoTaskMem-allocated buffer (ReceiveArray or FillArray pattern).
    /// ArrayData takes ownership and will CoTaskMemFree on drop.
    pub(crate) fn from_cotaskmem(
        element_type: TypeHandle,
        data_ptr: *mut c_void,
        len: usize,
    ) -> Self {
        if len == 0 {
            if !data_ptr.is_null() {
                unsafe {
                    windows::Win32::System::Com::CoTaskMemFree(Some(data_ptr));
                }
            }
            return Self::empty(element_type);
        }
        if let Some(non_null) = NonNull::new(data_ptr.cast::<u8>())
            && is_strictly_blittable(&element_type)
        {
            let elem_size = element_type.element_size();
            let align = element_type.align_of().max(1);
            let raw_ptr = non_null.as_ptr();
            if elem_size > 0
                && (raw_ptr as usize).is_multiple_of(align)
                && let Some(byte_len) = len.checked_mul(elem_size)
                && byte_len <= isize::MAX as usize
            {
                unsafe {
                    normalize_bool_bytes_raw(&element_type, raw_ptr, len);
                }
                let owner: Arc<dyn RawArrayBacking> = Arc::new(CoTaskMemBacking {
                    ptr: non_null,
                    byte_len,
                    alignment: align,
                });
                return ArrayData {
                    element_type,
                    buffer: ArrayBuffer::Raw {
                        ptr: raw_ptr,
                        len,
                        _owner: owner,
                    },
                };
            }
        }
        ArrayData {
            element_type,
            buffer: ArrayBuffer::CoTaskMem { ptr: data_ptr, len },
        }
    }

    pub fn len(&self) -> usize {
        match &self.buffer {
            ArrayBuffer::Values(v) => v.len(),
            ArrayBuffer::Raw { len, .. } | ArrayBuffer::CoTaskMem { len, .. } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// True when the backing storage already holds validated, ABI-formatted
    /// contiguous bytes (`Raw` or `CoTaskMem`), rather than boxed `WinRTValue`s.
    pub(crate) fn is_raw_or_cotaskmem(&self) -> bool {
        !matches!(self.buffer, ArrayBuffer::Values(_))
    }

    /// Return the contiguous ABI-formatted byte buffer when backed by `Raw` or `CoTaskMem`.
    pub fn as_raw_bytes(&self) -> Option<&[u8]> {
        let elem_size = self.element_type.element_size();
        match &self.buffer {
            ArrayBuffer::Raw { ptr, len, .. } => {
                if *len == 0 {
                    Some(&[])
                } else {
                    let byte_len = len.checked_mul(elem_size)?;
                    Some(unsafe { std::slice::from_raw_parts(*ptr, byte_len) })
                }
            }
            ArrayBuffer::CoTaskMem { ptr, len } => {
                if *len == 0 || ptr.is_null() {
                    Some(&[])
                } else {
                    let byte_len = len.checked_mul(elem_size)?;
                    Some(unsafe { std::slice::from_raw_parts(*ptr as *const u8, byte_len) })
                }
            }
            ArrayBuffer::Values(_) => None,
        }
    }

    // ------------------------------------------------------------------
    // Blittable element access — zero-copy slice (Raw & CoTaskMem)
    // ------------------------------------------------------------------

    /// Return the raw buffer as a typed slice. Valid for `Raw` and `CoTaskMem`-backed
    /// arrays with blittable types where `size_of::<T>() == element_type.element_size()`.
    ///
    /// # Safety
    /// Caller must ensure T matches the actual element layout.
    pub unsafe fn as_typed_slice<T: Copy>(&self) -> &[T] {
        match &self.buffer {
            ArrayBuffer::CoTaskMem { .. } | ArrayBuffer::Raw { .. } => {
                assert_eq!(
                    std::mem::size_of::<T>(),
                    self.element_type.element_size(),
                    "as_typed_slice<T> size mismatch"
                );
                unsafe { self.try_as_typed_slice::<T>() }
                    .expect("as_typed_slice<T> buffer alignment mismatch")
            }
            ArrayBuffer::Values(_) => {
                panic!("as_typed_slice not available for Values arrays; use get() instead")
            }
        }
    }

    /// Return the raw buffer as a typed slice when this array is backed by
    /// contiguous aligned storage (`Raw` or `CoTaskMem`) and the requested
    /// element width and alignment match.
    ///
    /// # Safety
    /// Caller must ensure `T` matches the semantic element type.
    pub unsafe fn try_as_typed_slice<T: Copy>(&self) -> Option<&[T]> {
        if std::mem::size_of::<T>() != self.element_type.element_size() {
            return None;
        }
        let (ptr, len) = match &self.buffer {
            ArrayBuffer::CoTaskMem { ptr, len } => (*ptr as *const u8, *len),
            ArrayBuffer::Raw { ptr, len, .. } => (*ptr, *len),
            ArrayBuffer::Values(_) => return None,
        };
        if len == 0 {
            return Some(&[]);
        }
        if ptr.is_null() || !(ptr as usize).is_multiple_of(std::mem::align_of::<T>()) {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts(ptr as *const T, len) })
    }

    // ------------------------------------------------------------------
    // Per-element access (works for all types)
    // ------------------------------------------------------------------

    /// Read element at `index` as a WinRTValue.
    /// For Values arrays, returns a clone of the stored value.
    /// For Raw and CoTaskMem arrays, reads from raw bytes (AddRef / DuplicateString as needed).
    pub fn get(&self, index: usize) -> WinRTValue {
        self.try_get(index)
            .unwrap_or_else(|error| panic!("ArrayData::get failed: {}", error.message()))
    }

    /// Fallible element access that reports invalid indices instead of panicking.
    pub fn try_get(&self, index: usize) -> crate::result::Result<WinRTValue> {
        let len = self.len();
        if index >= len {
            return Err(crate::result::Error::IndexOutOfBounds { index, len });
        }
        match &self.buffer {
            ArrayBuffer::Values(v) => Ok(v[index].clone()),
            ArrayBuffer::Raw { ptr, .. } => self.get_from_raw(index, *ptr),
            ArrayBuffer::CoTaskMem { ptr, .. } => {
                if ptr.is_null() {
                    return Err(crate::result::Error::WindowsError(
                        windows_core::Error::from_hresult(crate::com_helpers::E_POINTER),
                    ));
                }
                self.get_from_raw(index, *ptr as *const u8)
            }
        }
    }

    /// Read element from a raw byte buffer (CoTaskMem path).
    fn get_from_raw(&self, index: usize, base: *const u8) -> crate::result::Result<WinRTValue> {
        let elem_size = self.element_type.element_size();
        unsafe {
            Ok(match self.element_type.kind() {
                TypeKind::Bool => WinRTValue::Bool(*base.add(index * elem_size) != 0),
                TypeKind::I8 => WinRTValue::I8(*(base.add(index * elem_size) as *const i8)),
                TypeKind::U8 => WinRTValue::U8(*base.add(index * elem_size)),
                TypeKind::I16 => WinRTValue::I16(*(base.add(index * elem_size) as *const i16)),
                TypeKind::U16 | TypeKind::Char16 => {
                    WinRTValue::U16(*(base.add(index * elem_size) as *const u16))
                }
                TypeKind::I32 => WinRTValue::I32(*(base.add(index * elem_size) as *const i32)),
                TypeKind::Enum(_) => WinRTValue::Enum {
                    value: *(base.add(index * elem_size) as *const i32),
                    type_handle: self.element_type.clone(),
                },
                TypeKind::HResult => WinRTValue::HResult(windows_core::HRESULT(
                    *(base.add(index * elem_size) as *const i32),
                )),
                TypeKind::U32 => WinRTValue::U32(*(base.add(index * elem_size) as *const u32)),
                TypeKind::I64 => WinRTValue::I64(*(base.add(index * elem_size) as *const i64)),
                TypeKind::U64 => WinRTValue::U64(*(base.add(index * elem_size) as *const u64)),
                TypeKind::F32 => WinRTValue::F32(*(base.add(index * elem_size) as *const f32)),
                TypeKind::F64 => WinRTValue::F64(*(base.add(index * elem_size) as *const f64)),
                TypeKind::Guid => {
                    let guid = *(base.add(index * 16) as *const windows_core::GUID);
                    WinRTValue::Guid(guid)
                }
                TypeKind::HString => {
                    let raw = *(base.add(index * elem_size) as *const *mut c_void);
                    // Duplicate: read the handle and clone it (bumps refcount)
                    let hstr: &windows_core::HSTRING =
                        &*((&raw) as *const *mut c_void as *const windows_core::HSTRING);
                    WinRTValue::HString(hstr.clone())
                }
                kind if kind.is_com_pointer() => {
                    let raw = *(base.add(index * elem_size) as *const *mut c_void);
                    if raw.is_null() {
                        WinRTValue::Null
                    } else {
                        // from_raw takes ownership, but we want a clone — so AddRef first
                        let Some(borrowed) = IUnknown::from_raw_borrowed(&raw) else {
                            return Err(crate::result::Error::WindowsError(
                                windows_core::Error::from_hresult(crate::com_helpers::E_UNEXPECTED),
                            ));
                        };
                        let obj = borrowed.clone();
                        if self.element_type.is_async() {
                            self.element_type.from_out(obj.into_raw())?
                        } else {
                            // Fail closed: `ArrayData::element_type` is publicly mutable,
                            // so raw elements must never derive trusted provenance from it.
                            WinRTValue::object(obj)
                        }
                    }
                }
                TypeKind::Struct(_) => {
                    let sz = self.element_type.size_of();
                    let mut vd = self.element_type.default_value();
                    std::ptr::copy_nonoverlapping(base.add(index * sz), vd.as_mut_ptr(), sz);
                    // Duplicate non-blittable fields so the returned copy owns its own references
                    if has_struct_non_blittable_fields(&self.element_type)
                        && let Err(hr) =
                            duplicate_struct_fields(&self.element_type, vd.as_mut_ptr())
                    {
                        std::ptr::write_bytes(vd.as_mut_ptr(), 0, sz);
                        return Err(crate::result::Error::WindowsError(
                            windows_core::Error::from_hresult(hr),
                        ));
                    }
                    WinRTValue::Struct(vd)
                }
                other => return Err(crate::result::Error::UnsupportedCollectionElement(other)),
            })
        }
    }

    // ------------------------------------------------------------------
    // Convenience typed getters
    // ------------------------------------------------------------------

    /// Read an `i32`-compatible element (plain `i32`, signed enum, or `HRESULT`).
    pub fn get_i32(&self, index: usize) -> crate::result::Result<i32> {
        let len = self.len();
        if index >= len {
            return Err(crate::result::Error::IndexOutOfBounds { index, len });
        }

        match self.element_type.underlying_kind() {
            TypeKind::I32 | TypeKind::HResult => {}
            other => {
                return Err(crate::result::Error::InvalidType(TypeKind::I32, other));
            }
        }

        match self.try_get(index)? {
            WinRTValue::I32(value) => Ok(value),
            WinRTValue::Enum { value, .. } => Ok(value),
            WinRTValue::HResult(value) => Ok(value.0),
            other => Err(crate::result::Error::InvalidType(
                TypeKind::I32,
                other.get_type_kind(),
            )),
        }
    }

    /// Read a `u32` element or an enum with a UInt32 backing type.
    pub fn get_u32(&self, index: usize) -> crate::result::Result<u32> {
        let len = self.len();
        if index >= len {
            return Err(crate::result::Error::IndexOutOfBounds { index, len });
        }
        if self.element_type.underlying_kind() != TypeKind::U32 {
            return Err(crate::result::Error::InvalidType(
                TypeKind::U32,
                self.element_type.kind(),
            ));
        }
        match self.try_get(index)? {
            WinRTValue::U32(value) => Ok(value),
            WinRTValue::Enum { value, type_handle }
                if type_handle.underlying_kind() == TypeKind::U32 =>
            {
                Ok(value as u32)
            }
            other => Err(crate::result::Error::InvalidType(
                TypeKind::U32,
                other.get_type_kind(),
            )),
        }
    }

    // ------------------------------------------------------------------
    // ABI serialization (for PassArray FFI calls)
    // ------------------------------------------------------------------

    /// Borrow or serialize elements as contiguous ABI bytes for PassArray FFI calls.
    /// Zero-copy for `Raw` and `CoTaskMem` arrays; serializes `Values` on demand.
    pub(crate) fn as_abi_bytes(&self) -> Cow<'_, [u8]> {
        if let Some(raw) = self.as_raw_bytes() {
            Cow::Borrowed(raw)
        } else {
            match &self.buffer {
                ArrayBuffer::Values(values) => {
                    Cow::Owned(serialize_to_buffer(&self.element_type, values))
                }
                ArrayBuffer::Raw { .. } | ArrayBuffer::CoTaskMem { .. } => unreachable!(),
            }
        }
    }

    /// Serialize elements to a contiguous owned byte buffer for PassArray ABI.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn serialize_for_abi(&self) -> Vec<u8> {
        self.as_abi_bytes().into_owned()
    }
}

// ======================================================================
// Drop — release non-blittable elements, then free the buffer
// ======================================================================

/// Free a raw `CoTaskMemAlloc` array buffer without wrapping it into
/// [`ArrayData::from_cotaskmem`] (so strictly-blittable buffers are never read
/// or normalized on error cleanup paths).
///
/// For non-blittable element types (`HString`, COM pointers, non-blittable
/// structs), releases any non-null element references in `0..len` before
/// calling `CoTaskMemFree`.
pub(crate) unsafe fn free_cotaskmem_buffer(
    element_type: &TypeHandle,
    ptr: *mut c_void,
    len: usize,
) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        release_cotaskmem_elements(element_type, ptr, 0..len);
        windows::Win32::System::Com::CoTaskMemFree(Some(ptr));
    }
}

/// # Safety
/// `range` must be initialized or zeroed, owned by the caller, and excluded
/// from any subsequent element cleanup. The allocation itself stays live.
pub(crate) unsafe fn release_cotaskmem_elements(
    element_type: &TypeHandle,
    ptr: *mut c_void,
    range: std::ops::Range<usize>,
) {
    if !range.is_empty() && !is_strictly_blittable(element_type) {
        let base = ptr as *const u8;
        let elem_size = element_type.element_size();
        let kind = element_type.kind();
        match kind {
            TypeKind::HString => {
                for i in range {
                    unsafe {
                        let raw = *(base.add(i * elem_size) as *const *mut c_void);
                        if !raw.is_null() {
                            let _hstr: windows_core::HSTRING = std::mem::transmute(raw);
                        }
                    }
                }
            }
            kind if kind.is_com_pointer() => {
                for i in range {
                    unsafe {
                        let raw = *(base.add(i * elem_size) as *const *mut c_void);
                        if !raw.is_null() {
                            let _obj = IUnknown::from_raw(raw);
                        }
                    }
                }
            }
            TypeKind::Struct(_) => {
                for i in range {
                    unsafe {
                        let elem_ptr = base.add(i * elem_size);
                        release_struct_fields(element_type, elem_ptr);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Cleanup-only RAII guard for a `CoTaskMemAlloc` buffer held across a native
/// FillArray call. On error/drop, frees the buffer via [`free_cotaskmem_buffer`]
/// without reading/normalizing blittable bytes; after `hr.ok()?` succeeds,
/// [`Self::into_array_data`] transfers ownership into [`ArrayData::from_cotaskmem`].
pub(crate) struct CoTaskMemAllocGuard {
    element_type: TypeHandle,
    ptr: *mut c_void,
    len: usize,
}

impl CoTaskMemAllocGuard {
    pub(crate) fn new(element_type: TypeHandle, ptr: *mut c_void, len: usize) -> Self {
        Self {
            element_type,
            ptr,
            len,
        }
    }

    pub(crate) fn into_array_data(mut self) -> ArrayData {
        let ptr = std::mem::replace(&mut self.ptr, std::ptr::null_mut());
        ArrayData::from_cotaskmem(self.element_type.clone(), ptr, self.len)
    }
}

impl Drop for CoTaskMemAllocGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            let ptr = std::mem::replace(&mut self.ptr, std::ptr::null_mut());
            unsafe { free_cotaskmem_buffer(&self.element_type, ptr, self.len) };
        }
    }
}

impl Drop for ArrayData {
    fn drop(&mut self) {
        // Values: Vec<WinRTValue> drops automatically, WinRTValue handles Release/DeleteString.
        // We only need manual cleanup for CoTaskMem.
        let buffer = std::mem::replace(
            &mut self.buffer,
            ArrayBuffer::CoTaskMem {
                ptr: std::ptr::null_mut(),
                len: 0,
            },
        );

        if let ArrayBuffer::CoTaskMem { ptr, len } = buffer {
            unsafe { free_cotaskmem_buffer(&self.element_type, ptr, len) };
        }
        // ArrayBuffer::Values / ArrayBuffer::Raw drop automatically here.
    }
}

// ======================================================================
// Clone
// ======================================================================

impl Clone for ArrayData {
    fn clone(&self) -> Self {
        match &self.buffer {
            ArrayBuffer::Values(v) => ArrayData {
                element_type: self.element_type.clone(),
                buffer: ArrayBuffer::Values(v.clone()),
            },
            ArrayBuffer::Raw { ptr, len, _owner } => ArrayData {
                element_type: self.element_type.clone(),
                buffer: ArrayBuffer::Raw {
                    ptr: *ptr,
                    len: *len,
                    _owner: Arc::clone(_owner),
                },
            },
            ArrayBuffer::CoTaskMem { ptr, len } => {
                if *len == 0 || ptr.is_null() {
                    return ArrayData::empty(self.element_type.clone());
                }

                let elem_size = self.element_type.element_size();
                let total_bytes = *len * elem_size;
                let base = *ptr as *const u8;

                let new_ptr = unsafe { windows::Win32::System::Com::CoTaskMemAlloc(total_bytes) };
                assert!(
                    !new_ptr.is_null(),
                    "CoTaskMemAlloc failed in ArrayData::clone"
                );
                let new_buf = new_ptr as *mut u8;

                let kind = self.element_type.kind();
                match kind {
                    TypeKind::HString => {
                        unsafe { std::ptr::write_bytes(new_buf, 0, total_bytes) };
                        for i in 0..*len {
                            unsafe {
                                let raw = *(base.add(i * elem_size) as *const *mut c_void);
                                if !raw.is_null() {
                                    let hstr: &windows_core::HSTRING = &*((&raw)
                                        as *const *mut c_void
                                        as *const windows_core::HSTRING);
                                    let cloned: *mut c_void = std::mem::transmute(hstr.clone());
                                    (new_buf.add(i * elem_size) as *mut *mut c_void).write(cloned);
                                }
                            }
                        }
                    }
                    kind if kind.is_com_pointer() => {
                        unsafe { std::ptr::write_bytes(new_buf, 0, total_bytes) };
                        for i in 0..*len {
                            unsafe {
                                let raw = *(base.add(i * elem_size) as *const *mut c_void);
                                if let Some(borrowed) = IUnknown::from_raw_borrowed(&raw) {
                                    let obj = borrowed.clone();
                                    (new_buf.add(i * elem_size) as *mut *mut c_void)
                                        .write(obj.into_raw());
                                }
                            }
                        }
                    }
                    TypeKind::Struct(_) if has_struct_non_blittable_fields(&self.element_type) => {
                        // memcpy all elements first, then duplicate non-blittable fields per element
                        unsafe { std::ptr::copy_nonoverlapping(base, new_buf, total_bytes) };
                        for i in 0..*len {
                            if unsafe {
                                duplicate_struct_fields(
                                    &self.element_type,
                                    new_buf.add(i * elem_size),
                                )
                            }
                            .is_err()
                            {
                                unsafe {
                                    std::ptr::write_bytes(
                                        new_buf.add(i * elem_size),
                                        0,
                                        (*len - i) * elem_size,
                                    );
                                    free_cotaskmem_buffer(&self.element_type, new_ptr, i);
                                }
                                return ArrayData::empty(self.element_type.clone());
                            }
                        }
                    }
                    _ => {
                        unsafe { std::ptr::copy_nonoverlapping(base, new_buf, total_bytes) };
                    }
                }

                ArrayData {
                    element_type: self.element_type.clone(),
                    buffer: ArrayBuffer::CoTaskMem {
                        ptr: new_ptr,
                        len: *len,
                    },
                }
            }
        }
    }
}

// ======================================================================
// Serialization — WinRTValue → raw bytes for PassArray ABI
// ======================================================================

fn serialize_to_buffer(element_type: &TypeHandle, values: &[WinRTValue]) -> Vec<u8> {
    let elem_size = element_type.element_size();
    let mut buffer = Vec::with_capacity(values.len() * elem_size);
    for elem in values {
        match elem {
            WinRTValue::Bool(v) => buffer.push(*v as u8),
            WinRTValue::I8(v) => buffer.extend_from_slice(&v.to_ne_bytes()),
            WinRTValue::U8(v) => buffer.push(*v),
            WinRTValue::I16(v) => buffer.extend_from_slice(&v.to_ne_bytes()),
            WinRTValue::U16(v) => buffer.extend_from_slice(&v.to_ne_bytes()),
            WinRTValue::I32(v) => buffer.extend_from_slice(&v.to_ne_bytes()),
            WinRTValue::Enum { value, .. } => buffer.extend_from_slice(&value.to_ne_bytes()),
            WinRTValue::HResult(value) => buffer.extend_from_slice(&value.0.to_ne_bytes()),
            WinRTValue::U32(v) => buffer.extend_from_slice(&v.to_ne_bytes()),
            WinRTValue::I64(v) => buffer.extend_from_slice(&v.to_ne_bytes()),
            WinRTValue::U64(v) => buffer.extend_from_slice(&v.to_ne_bytes()),
            WinRTValue::F32(v) => buffer.extend_from_slice(&v.to_ne_bytes()),
            WinRTValue::F64(v) => buffer.extend_from_slice(&v.to_ne_bytes()),
            WinRTValue::Object(obj) => {
                buffer.extend_from_slice(&(obj.as_raw() as usize).to_ne_bytes());
            }
            WinRTValue::Null if element_type.kind().is_com_pointer() => {
                buffer.extend_from_slice(&0usize.to_ne_bytes());
            }
            WinRTValue::HString(s) => {
                let raw: usize = unsafe { std::mem::transmute_copy(s) };
                buffer.extend_from_slice(&raw.to_ne_bytes());
            }
            WinRTValue::Guid(g) => {
                let bytes: &[u8; 16] =
                    unsafe { &*(g as *const windows_core::GUID as *const [u8; 16]) };
                buffer.extend_from_slice(bytes);
            }
            WinRTValue::Struct(vd) => {
                let size = vd.type_handle().size_of();
                let src = unsafe { std::slice::from_raw_parts(vd.as_ptr(), size) };
                buffer.extend_from_slice(src);
            }
            _ => panic!(
                "Unsupported array element type for serialization: {:?}",
                elem
            ),
        }
    }
    buffer
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata_table::MetadataTable;
    use crate::{
        MethodSignature, WinRtImplementation, WinRtImplementationPlan, WinRtInterfaceDefinition,
        WinRtMethodDefinition, WinRtThreadingPolicy,
    };
    use std::sync::Arc;
    use windows::Foundation::IStringable;

    fn stringable_owner(table: &Arc<MetadataTable>) -> windows_core::Result<WinRtImplementation> {
        let signature = MethodSignature::new(table).add_out(table.hstring());
        let plan = WinRtImplementationPlan::new(
            vec![WinRtInterfaceDefinition {
                name: "Windows.Foundation.IStringable".into(),
                interface_type: table.interface(IStringable::IID),
                required_iids: vec![],
                methods: vec![WinRtMethodDefinition {
                    name: "ToString".into(),
                    vtable_index: 6,
                    signature,
                }],
            }],
            WinRtThreadingPolicy::OwnerThread,
        )?;
        WinRtImplementation::new(
            plan,
            Arc::new(|_, _, _| Ok(vec![WinRTValue::HString("array".into())])),
            Some("DynWinRt.Tests.Array"),
        )
    }

    #[test]
    fn checked_elements_reject_mismatched_and_nested_payloads_before_ownership()
    -> windows_core::Result<()> {
        let table = MetadataTable::new();
        let owner = stringable_owner(&table)?;
        let source = owner.to_value()?;
        let wrong = ArrayData::try_from_values(table.i32_type(), &[source.clone()])
            .expect_err("COM input cannot be stored as I32");
        assert_eq!(wrong.code().0, 0x80070057u32 as i32);
        assert!(wrong.message().contains("Array element 0"));

        let inner = WinRTValue::Array(ArrayData::from_values(
            table.object(),
            std::slice::from_ref(&source),
        ));
        for (element, values) in [
            (table.array(&table.object()), vec![]),
            (table.array(&table.object()), vec![inner.clone()]),
            (table.i32_type(), vec![inner]),
        ] {
            let error = ArrayData::try_from_values(element, &values)
                .expect_err("nested arrays have no WinRT element ABI");
            assert_eq!(error.code().0, 0x80070057u32 as i32);
            assert!(error.message().contains("nested WinRT arrays"));
        }
        assert!(
            ArrayData::try_from_values(
                table.object(),
                &[WinRTValue::RawPtr(1usize as *mut c_void)]
            )
            .is_err()
        );
        assert!(source.as_object().is_some());
        Ok(())
    }

    #[test]
    fn checked_elements_preserve_typed_qi_null_enum_char16_and_structs() -> windows_core::Result<()>
    {
        let table = MetadataTable::new();
        let owner = stringable_owner(&table)?;
        let source = owner.to_value()?;
        let expected: IStringable = source.as_object().unwrap().cast()?;
        assert_ne!(source.as_object().unwrap().as_raw(), expected.as_raw());

        let typed = ArrayData::try_from_values(
            table.interface(IStringable::IID),
            &[source.clone(), WinRTValue::Null],
        )?;
        assert_eq!(typed.len(), 2);
        assert_eq!(
            typed.get(0).as_object().unwrap().as_raw(),
            expected.as_raw()
        );
        assert!(typed.get(1).is_null_object());
        assert!(typed.contains_com_references());

        let signed = table.enum_type("Tests.ArrayEnum", vec![("One".to_string(), 1)]);
        let enumeration = ArrayData::try_from_values(signed, &[WinRTValue::I32(1)])?;
        assert_eq!(enumeration.get(0).as_i32(), Some(1));
        let char16 =
            ArrayData::try_from_values(table.char16_type(), &[WinRTValue::U16('x' as u16)])?;
        assert_eq!(char16.get(0).as_i32(), Some('x' as i32));
        let hresult = ArrayData::try_from_values(table.hresult(), &[WinRTValue::I32(-1)])?;
        assert_eq!(hresult.get_i32(0).unwrap(), -1);

        let struct_type = table.struct_type("Tests.ArrayObjectField", &[table.object()]);
        let mut struct_value = struct_type.default_value();
        struct_value
            .set_field_object(0, source.as_object().as_ref())
            .expect("matching Object field");
        let structs = ArrayData::try_from_values(struct_type, &[WinRTValue::Struct(struct_value)])?;
        assert!(structs.contains_com_references());
        Ok(())
    }

    #[test]
    fn actual_payloads_keep_mislabeled_arrays_visible_to_scope_tracking() -> windows_core::Result<()>
    {
        let table = MetadataTable::new();
        let owner = stringable_owner(&table)?;
        let source = owner.to_value()?;
        let mislabeled = ArrayData::from_values(table.i32_type(), &[source.clone()]);
        assert!(mislabeled.contains_com_references());
        assert!(WinRTValue::Array(mislabeled).contains_com_references());

        let inner = WinRTValue::Array(ArrayData::from_values(table.object(), &[source]));
        let nested = ArrayData::from_values(table.i32_type(), &[inner]);
        assert!(nested.contains_com_references());
        assert!(WinRTValue::Array(nested).contains_com_references());
        assert!(!ArrayData::empty(table.i32_type()).contains_com_references());
        assert!(
            ArrayData::empty(table.array(&table.object())).contains_com_references(),
            "CoTaskMem-backed arrays still rely on their declared ABI layout"
        );
        Ok(())
    }

    #[test]
    fn test_null_com_element_returns_null_variant() {
        // Verify that reading a null COM pointer from a CoTaskMem array
        // returns WinRTValue::Null, not WinRTValue::Object(null).
        let table = MetadataTable::new();
        let elem = table.object();
        let elem_size = std::mem::size_of::<*mut c_void>();
        let len = 2usize;
        let total = len * elem_size;
        let ptr = unsafe { windows::Win32::System::Com::CoTaskMemAlloc(total) as *mut c_void };
        assert!(!ptr.is_null());
        // Zero the buffer — all elements are null pointers
        unsafe { std::ptr::write_bytes(ptr as *mut u8, 0, total) };

        let array = ArrayData::from_cotaskmem(elem, ptr, len);
        let val = array.get(0);
        assert!(
            val.is_null_object(),
            "Expected WinRTValue::Null for null COM element, got {:?}",
            val
        );
        let val1 = array.get(1);
        assert!(
            val1.is_null_object(),
            "Expected WinRTValue::Null for null COM element, got {:?}",
            val1
        );
    }

    #[test]
    fn test_null_com_element_serializes_as_null_pointer() {
        let table = MetadataTable::new();
        let array = ArrayData::from_values(table.object(), &[WinRTValue::Null]);
        assert_eq!(array.serialize_for_abi(), 0usize.to_ne_bytes());

        let async_array = ArrayData::from_values(table.async_action(), &[WinRTValue::Null]);
        assert_eq!(async_array.serialize_for_abi(), 0usize.to_ne_bytes());
    }

    #[test]
    fn test_try_get_reports_out_of_bounds() {
        let table = MetadataTable::new();
        let array = ArrayData::from_values(table.i32_type(), &[WinRTValue::I32(17)]);

        assert_eq!(array.try_get(0).unwrap().as_i32(), Some(17));
        assert!(matches!(
            array.try_get(1),
            Err(crate::result::Error::IndexOutOfBounds { index: 1, len: 1 })
        ));
    }

    #[test]
    fn test_get_i32_reports_invalid_index_and_type_for_values() {
        let table = MetadataTable::new();
        let array = ArrayData::from_values(table.i32_type(), &[WinRTValue::I32(17)]);
        assert_eq!(array.get_i32(0).unwrap(), 17);
        assert!(matches!(
            array.get_i32(1),
            Err(crate::result::Error::IndexOutOfBounds { index: 1, len: 1 })
        ));

        let wrong_type = ArrayData::from_values(table.u32_type(), &[WinRTValue::U32(17)]);
        assert!(matches!(
            wrong_type.get_i32(0),
            Err(crate::result::Error::InvalidType(
                TypeKind::I32,
                TypeKind::U32
            ))
        ));
    }

    #[test]
    fn test_get_i32_accepts_hresult_values() {
        let table = MetadataTable::new();
        let value = windows_core::HRESULT(0x80004005u32 as i32);
        let array = ArrayData::from_values(table.hresult(), &[WinRTValue::HResult(value)]);

        assert_eq!(array.get_i32(0).unwrap(), value.0);
        assert_eq!(array.serialize_for_abi(), value.0.to_ne_bytes());
    }

    #[test]
    fn test_get_i32_reports_invalid_index_and_type_for_cotaskmem() {
        let table = MetadataTable::new();
        let len = 1usize;
        let total = std::mem::size_of::<i32>() * len;
        let ptr = unsafe { windows::Win32::System::Com::CoTaskMemAlloc(total) as *mut i32 };
        assert!(!ptr.is_null());
        unsafe { ptr.write(17) };

        let array = ArrayData::from_cotaskmem(table.i32_type(), ptr.cast(), len);
        assert_eq!(array.get_i32(0).unwrap(), 17);
        assert!(matches!(
            array.get_i32(1),
            Err(crate::result::Error::IndexOutOfBounds { index: 1, len: 1 })
        ));

        let wrong_ptr = unsafe { windows::Win32::System::Com::CoTaskMemAlloc(total) as *mut u32 };
        assert!(!wrong_ptr.is_null());
        unsafe { wrong_ptr.write(17) };

        let wrong_type = ArrayData::from_cotaskmem(table.u32_type(), wrong_ptr.cast(), len);
        assert!(matches!(
            wrong_type.get_i32(0),
            Err(crate::result::Error::InvalidType(
                TypeKind::I32,
                TypeKind::U32
            ))
        ));
    }

    /// P1: CoTaskMem array of structs with HString fields — Clone/Drop must recurse.
    #[test]
    fn test_struct_array_with_hstring_clone_drop() {
        let table = MetadataTable::new();
        // Struct with one HString field (pointer-sized)
        let stype = table.struct_type("Test.NamedItem", &[table.hstring()]);
        let elem_size = stype.element_size();

        // Allocate a CoTaskMem buffer for 2 elements
        let len = 2usize;
        let total = len * elem_size;
        let ptr = unsafe { windows::Win32::System::Com::CoTaskMemAlloc(total) as *mut c_void };
        assert!(!ptr.is_null());
        unsafe { std::ptr::write_bytes(ptr as *mut u8, 0, total) };

        // Write HStrings into the buffer
        let hstr1 = windows_core::HSTRING::from("item_one");
        let hstr2 = windows_core::HSTRING::from("item_two");
        unsafe {
            let base = ptr as *mut u8;
            let raw1: *mut c_void = std::mem::transmute(hstr1);
            let raw2: *mut c_void = std::mem::transmute(hstr2);
            (base as *mut *mut c_void).write(raw1);
            (base.add(elem_size) as *mut *mut c_void).write(raw2);
        }

        let array = ArrayData::from_cotaskmem(stype, ptr, len);

        // Read elements
        let v0 = array.get(0);
        let _v1 = array.get(1);
        if let WinRTValue::Struct(s0) = &v0 {
            let raw: *mut c_void = s0.get_field(0);
            assert!(!raw.is_null(), "field 0 should be non-null HString");
        } else {
            panic!("Expected Struct, got {:?}", v0);
        }

        // Clone the array — this exercises recursive struct field duplication
        let cloned = array.clone();
        assert_eq!(cloned.len(), 2);

        // Drop both — if recursive release is broken, this would crash or leak
        drop(cloned);
        drop(array);
    }

    #[test]
    fn raw_scalar_arrays_share_storage_on_clone_and_borrow_for_abi() -> crate::result::Result<()> {
        let table = MetadataTable::new();
        let bytes = [0u8, 1, 2, 0xff, 0x80, 42];
        let u8_arr = ArrayData::from_u8_slice(table.u8_type(), &bytes)?;
        assert_eq!(u8_arr.len(), bytes.len());
        assert!(!u8_arr.contains_com_references());
        assert!(matches!(u8_arr.as_abi_bytes(), Cow::Borrowed(slice) if slice == bytes));
        assert_eq!(
            unsafe { u8_arr.try_as_typed_slice::<u8>() },
            Some(&bytes[..])
        );

        let cloned = u8_arr.clone();
        assert_eq!(
            u8_arr.as_raw_bytes().unwrap().as_ptr(),
            cloned.as_raw_bytes().unwrap().as_ptr(),
            "Raw array clone must share backing storage via Arc without copying bytes"
        );
        assert_eq!(cloned.get(3).as_i32(), Some(0xff));

        let floats = [1.25f64, -3.5, 42.0];
        let f64_arr = ArrayData::from_f64_slice(table.f64_type(), &floats)?;
        assert_eq!(
            unsafe { f64_arr.try_as_typed_slice::<f64>() },
            Some(&floats[..])
        );
        assert_eq!(
            (f64_arr.as_raw_bytes().unwrap().as_ptr() as usize) % std::mem::align_of::<f64>(),
            0,
            "Raw f64 array must satisfy f64 alignment"
        );

        let bools = [true, false, true];
        let bool_arr = ArrayData::from_bool_slice(table.bool_type(), &bools)?;
        assert_eq!(bool_arr.as_raw_bytes(), Some(&[1u8, 0, 1][..]));
        assert!(matches!(bool_arr.get(0), WinRTValue::Bool(true)));
        assert!(matches!(bool_arr.get(1), WinRTValue::Bool(false)));

        let signed_enum = table.enum_type("Tests.RawEnum", vec![("A".into(), 7)]);
        let enum_arr = ArrayData::from_i32_slice(signed_enum, &[7, -1])?;
        assert_eq!(enum_arr.get_i32(0)?, 7);
        assert_eq!(enum_arr.get_i32(1)?, -1);

        let empty = ArrayData::from_u8_slice(table.u8_type(), &[])?;
        assert!(empty.is_empty());
        assert_eq!(unsafe { empty.try_as_typed_slice::<u8>() }, Some(&[][..]));
        assert!(matches!(empty.as_abi_bytes(), Cow::Borrowed(&[])));
        Ok(())
    }

    #[test]
    fn external_raw_backing_validates_type_alignment_and_length() -> crate::result::Result<()> {
        struct SliceBacking {
            data: Vec<u8>,
            offset: usize,
            align: usize,
        }
        unsafe impl RawArrayBacking for SliceBacking {
            fn as_ptr(&self) -> *const u8 {
                unsafe { self.data.as_ptr().add(self.offset) }
            }
            fn byte_len(&self) -> usize {
                self.data.len() - self.offset
            }
            fn alignment(&self) -> usize {
                self.align
            }
        }

        let table = MetadataTable::new();
        let backing = Arc::new(SliceBacking {
            data: vec![10, 20, 30, 40],
            offset: 0,
            align: 1,
        });
        let raw_ptr = backing.as_ptr();
        let array = ArrayData::from_raw_backing(table.u8_type(), backing)?;
        assert_eq!(array.as_raw_bytes().unwrap().as_ptr(), raw_ptr);
        assert_eq!(array.as_raw_bytes().unwrap(), &[10, 20, 30, 40]);

        // Reject Bool (unnormalized bytes), HString (non-blittable), misaligned u32, and bad length
        let bool_backing = Arc::new(SliceBacking {
            data: vec![2],
            offset: 0,
            align: 1,
        });
        assert!(ArrayData::from_raw_backing(table.bool_type(), bool_backing).is_err());

        let hstr_backing = Arc::new(SliceBacking {
            data: vec![0; std::mem::size_of::<usize>()],
            offset: 0,
            align: std::mem::align_of::<usize>(),
        });
        assert!(ArrayData::from_raw_backing(table.hstring(), hstr_backing).is_err());

        let misaligned = Arc::new(SliceBacking {
            data: vec![0; 8],
            offset: 1,
            align: 1,
        });
        assert!(ArrayData::from_raw_backing(table.u32_type(), misaligned).is_err());

        let bad_len = Arc::new(SliceBacking {
            data: vec![0; 5],
            offset: 0,
            align: 4,
        });
        assert!(ArrayData::from_raw_backing(table.u32_type(), bad_len).is_err());

        // Reject structs containing Bool fields (directly or nested), while
        // allowing strictly-blittable non-bool POD structs.
        let bool_struct = table.struct_type(
            "Tests.BoolFieldStruct",
            &[table.i32_type(), table.bool_type()],
        );
        let nested_bool_struct =
            table.struct_type("Tests.NestedBoolStruct", &[bool_struct.clone()]);
        assert!(contains_bool(&bool_struct));
        assert!(contains_bool(&nested_bool_struct));
        let bool_struct_backing: Arc<dyn RawArrayBacking> =
            Arc::new(AlignedRawBuffer::alloc_copied(
                &vec![2u8; bool_struct.size_of()],
                bool_struct.align_of(),
            )?);
        assert!(ArrayData::from_raw_backing(bool_struct, bool_struct_backing).is_err());
        let nested_backing: Arc<dyn RawArrayBacking> = Arc::new(AlignedRawBuffer::alloc_copied(
            &vec![2u8; nested_bool_struct.size_of()],
            nested_bool_struct.align_of(),
        )?);
        assert!(ArrayData::from_raw_backing(nested_bool_struct, nested_backing).is_err());

        let pod_struct =
            table.struct_type("Tests.PodI32F32", &[table.i32_type(), table.f32_type()]);
        assert!(!contains_bool(&pod_struct));
        let mut pod_bytes = Vec::with_capacity(8);
        pod_bytes.extend_from_slice(&42i32.to_ne_bytes());
        pod_bytes.extend_from_slice(&3.5f32.to_ne_bytes());
        let pod_backing: Arc<dyn RawArrayBacking> = Arc::new(AlignedRawBuffer::alloc_copied(
            &pod_bytes,
            pod_struct.align_of(),
        )?);
        let pod_array = ArrayData::from_raw_backing(pod_struct, pod_backing)?;
        assert_eq!(pod_array.len(), 1);
        let WinRTValue::Struct(elem) = pod_array.get(0) else {
            panic!("expected Struct element");
        };
        assert_eq!(elem.get_field::<i32>(0), 42);
        assert_eq!(elem.get_field::<f32>(1), 3.5);
        Ok(())
    }

    #[test]
    fn direct_pass_array_0_out_writes_raw_bytes_to_data_writer() -> crate::result::Result<()> {
        let table = MetadataTable::new();
        let writer = windows::Storage::Streams::DataWriter::new()?;
        let writer_obj: IUnknown = writer.cast()?;
        let idata_writer = table.register_interface(
            "Tests.IDataWriterWriteBytes",
            windows_core::GUID::from_u128(0x64b89265_d341_4922_b38a_dd4af8808c4e),
        );
        // WriteBytes is at vtable index 12 (slots 6..11 precede it).
        let write_bytes = MethodSignature::new(&table)
            .add_in(table.array(&table.u8_type()))
            .build(12);
        let payload: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();
        let raw_array = ArrayData::from_u8_slice(table.u8_type(), &payload)?;
        let out = write_bytes.call_dynamic(writer_obj.as_raw(), &[WinRTValue::Array(raw_array)])?;
        assert!(out.is_empty());
        let _ = idata_writer;

        let ibuffer = writer.DetachBuffer()?;
        let ibuffer_value = WinRTValue::object(ibuffer.cast()?);
        assert_eq!(crate::copy_from_ibuffer(&ibuffer_value)?, payload);
        Ok(())
    }

    #[test]
    fn bool_slice_and_abi_copy_normalize_raw_bytes() -> crate::result::Result<()> {
        let table = MetadataTable::new();
        let empty = ArrayData::from_bool_slice(table.bool_type(), &[])?;
        assert!(empty.is_empty());
        assert_eq!(empty.as_raw_bytes(), Some(&[][..]));
        assert!(ArrayData::from_bool_slice(table.u8_type(), &[true]).is_err());

        let from_slice =
            ArrayData::from_bool_slice(table.bool_type(), &[false, true, true, false])?;
        assert_eq!(from_slice.as_raw_bytes(), Some(&[0u8, 1, 1, 0][..]));
        assert!(matches!(from_slice.get(0), WinRTValue::Bool(false)));
        assert!(matches!(from_slice.get(1), WinRTValue::Bool(true)));

        let raw_non_canonical = [0u8, 2, 0xff, 0, 1];
        let normalized = unsafe {
            ArrayData::from_blittable_abi_copy(
                table.bool_type(),
                raw_non_canonical.as_ptr(),
                raw_non_canonical.len(),
            )?
        };
        assert_eq!(normalized.as_raw_bytes(), Some(&[0u8, 1, 1, 0, 1][..]));
        assert!(matches!(normalized.get(0), WinRTValue::Bool(false)));
        assert!(matches!(normalized.get(1), WinRTValue::Bool(true)));
        assert!(matches!(normalized.get(2), WinRTValue::Bool(true)));
        assert!(matches!(normalized.get(3), WinRTValue::Bool(false)));
        assert!(matches!(normalized.get(4), WinRTValue::Bool(true)));
        Ok(())
    }

    #[test]
    fn cotaskmem_blittable_and_try_from_values_share_raw_lease_and_normalize_nested_bools()
    -> crate::result::Result<()> {
        let table = MetadataTable::new();

        // 1. CoTaskMem strictly-blittable array is stored in Raw and shares Arc on clone & lease.
        let count = 3usize;
        let total = count * std::mem::size_of::<i32>();
        let ptr = unsafe { windows::Win32::System::Com::CoTaskMemAlloc(total) as *mut i32 };
        assert!(!ptr.is_null());
        unsafe {
            ptr.add(0).write(11);
            ptr.add(1).write(-22);
            ptr.add(2).write(33);
        }
        let arr = ArrayData::from_cotaskmem(table.i32_type(), ptr.cast(), count);
        let cloned = arr.clone();
        let lease = arr.acquire_raw_lease()?;
        assert_eq!(lease.len(), 3);
        assert_eq!(lease.element_size(), 4);
        assert_eq!(lease.byte_len(), 12);
        assert_eq!(lease.as_ptr(), ptr.cast::<u8>());
        assert_eq!(cloned.as_raw_bytes().unwrap().as_ptr(), ptr.cast::<u8>());
        drop(arr);
        drop(cloned);
        // Lease alone keeps CoTaskMem memory alive until dropped.
        let readback = unsafe { std::slice::from_raw_parts(lease.as_ptr().cast::<i32>(), 3) };
        assert_eq!(readback, &[11, -22, 33]);
        drop(lease);

        // 2. try_from_values stores strictly-blittable structs in Raw with O(1) lease.
        let point_type = table.struct_type("Tests.RawPoint", &[table.f32_type(), table.f32_type()]);
        let mut p0 = point_type.default_value();
        p0.set_field(0, 1.5f32);
        p0.set_field(1, -2.5f32);
        let points =
            ArrayData::try_from_values(point_type.clone(), &[WinRTValue::Struct(p0)]).unwrap();
        assert!(points.is_raw_or_cotaskmem());
        let point_lease = points.acquire_raw_lease()?;
        assert_eq!(point_lease.len(), 1);
        assert_eq!(point_lease.element_size(), 8);
        assert_eq!(
            point_lease.as_ptr(),
            points.as_raw_bytes().unwrap().as_ptr()
        );

        // 3. from_aligned_bytes_with normalizes nested Bool fields inside padded structs.
        let inner = table.struct_type("Tests.InnerBoolPod", &[table.bool_type(), table.u16_type()]);
        let outer = table.struct_type(
            "Tests.OuterBoolPod",
            &[table.u32_type(), inner.clone(), table.bool_type()],
        );
        let elem_size = outer.size_of();
        let mut raw = vec![0u8; elem_size * 2];
        let inner_off = outer.field_offset(1);
        let inner_bool_off = inner_off + inner.field_offset(0);
        let inner_u16_off = inner_off + inner.field_offset(1);
        let outer_bool_off = outer.field_offset(2);
        // Element 0: non-canonical bools (0x7f, 0xff)
        raw[0..4].copy_from_slice(&42u32.to_ne_bytes());
        raw[inner_bool_off] = 0x7f;
        raw[inner_u16_off..inner_u16_off + 2].copy_from_slice(&0x1234u16.to_ne_bytes());
        raw[outer_bool_off] = 0xff;
        // Element 1: zero bools
        raw[elem_size..elem_size + 4].copy_from_slice(&99u32.to_ne_bytes());
        raw[elem_size + inner_bool_off] = 0;
        raw[elem_size + outer_bool_off] = 0;

        let ingested = unsafe {
            ArrayData::from_aligned_bytes_with(
                outer.clone(),
                2,
                |dst, count| -> std::result::Result<(), &'static str> {
                    assert_eq!(count, raw.len());
                    std::ptr::copy_nonoverlapping(raw.as_ptr(), dst, count);
                    Ok(())
                },
            )
        }
        .unwrap()?;
        let bytes = ingested.as_raw_bytes().unwrap();
        assert_eq!(bytes[inner_bool_off], 1);
        assert_eq!(bytes[outer_bool_off], 1);
        assert_eq!(bytes[elem_size + inner_bool_off], 0);
        assert_eq!(bytes[elem_size + outer_bool_off], 0);

        // 4. Empty strictly-blittable array produces non-null aligned lease; non-blittable fails.
        let empty_lease = ArrayData::empty(table.f64_type()).acquire_raw_lease()?;
        assert!(empty_lease.is_empty());
        assert!(!empty_lease.as_ptr().is_null());
        assert_eq!((empty_lease.as_ptr() as usize) % 8, 0);
        assert_eq!(empty_lease.element_size(), 8);
        assert!(
            ArrayData::empty(table.hstring())
                .acquire_raw_lease()
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn direct_fill_array_normalizes_native_bools_post_call_and_frees_without_reading_on_error()
    -> crate::result::Result<()> {
        use crate::com_helpers::{E_FAIL, S_OK};
        use windows_core::HRESULT;

        #[repr(C)]
        struct FillBoolVtbl {
            base: [usize; 6],
            fill_bools: unsafe extern "system" fn(*mut c_void, u32, *mut u8) -> HRESULT,
            fill_bools_1in: unsafe extern "system" fn(*mut c_void, i32, u32, *mut u8) -> HRESULT,
            fill_bools_err: unsafe extern "system" fn(*mut c_void, u32, *mut u8) -> HRESULT,
            receive_bools_err:
                unsafe extern "system" fn(*mut c_void, *mut u32, *mut *mut c_void) -> HRESULT,
        }

        #[repr(C)]
        struct MockFillTarget {
            vtbl: *const FillBoolVtbl,
        }

        unsafe extern "system" fn fill_bools(_: *mut c_void, len: u32, buf: *mut u8) -> HRESULT {
            let values = [0x00u8, 0x02, 0xFF, 0x00, 0x7F];
            for i in 0..(len as usize).min(values.len()) {
                unsafe { buf.add(i).write(values[i]) };
            }
            S_OK
        }

        unsafe extern "system" fn fill_bools_1in(
            _: *mut c_void,
            tag: i32,
            len: u32,
            buf: *mut u8,
        ) -> HRESULT {
            assert_eq!(tag, 7);
            let values = [0xFEu8, 0x00, 0x03];
            for i in 0..(len as usize).min(values.len()) {
                unsafe { buf.add(i).write(values[i]) };
            }
            S_OK
        }

        unsafe extern "system" fn fill_bools_err(_: *mut c_void, _: u32, _: *mut u8) -> HRESULT {
            E_FAIL
        }

        unsafe extern "system" fn receive_bools_err(
            _: *mut c_void,
            out_len: *mut u32,
            out_ptr: *mut *mut c_void,
        ) -> HRESULT {
            // Simulate a callee returning a bogus huge length alongside a small
            // uninitialized CoTaskMem buffer on failure; cleanup must only call
            // CoTaskMemFree and must NOT dereference `0..out_len`.
            unsafe {
                let ptr = windows::Win32::System::Com::CoTaskMemAlloc(4);
                assert!(!ptr.is_null());
                *out_len = 0x1000_0000;
                *out_ptr = ptr;
            }
            E_FAIL
        }

        const VTBL: FillBoolVtbl = FillBoolVtbl {
            base: [0; 6],
            fill_bools,
            fill_bools_1in,
            fill_bools_err,
            receive_bools_err,
        };

        let mut target = MockFillTarget { vtbl: &VTBL };
        let raw_target = (&mut target as *mut MockFillTarget).cast::<c_void>();
        let table = MetadataTable::new();
        let bool_arr_ty = table.array(&table.bool_type());

        // 1. DirectFillArray normalizes non-canonical native Bool bytes after S_OK.
        let m_fill = MethodSignature::new(&table)
            .add_out_fill(bool_arr_ty.clone())
            .build(6);
        let prealloc = ArrayData::from_bool_slice(table.bool_type(), &[false; 5])?;
        let out = m_fill.call_dynamic(raw_target, &[WinRTValue::Array(prealloc)])?;
        let filled = out[0].as_array().expect("filled bool array");
        assert_eq!(filled.as_raw_bytes(), Some(&[0u8, 1, 1, 0, 1][..]));

        // 2. Direct1InFillArray normalizes non-canonical native Bool bytes after S_OK.
        let m_fill_1in = MethodSignature::new(&table)
            .add_in(table.i32_type())
            .add_out_fill(bool_arr_ty.clone())
            .build(7);
        let prealloc3 = ArrayData::from_bool_slice(table.bool_type(), &[false; 3])?;
        let out = m_fill_1in.call_dynamic(
            raw_target,
            &[WinRTValue::I32(7), WinRTValue::Array(prealloc3)],
        )?;
        let filled1 = out[0].as_array().expect("filled 1-in bool array");
        assert_eq!(filled1.as_raw_bytes(), Some(&[1u8, 0, 1][..]));

        // 3. DirectFillArray on E_FAIL frees cleanly via CoTaskMemAllocGuard.
        let m_fill_err = MethodSignature::new(&table)
            .add_out_fill(bool_arr_ty.clone())
            .build(8);
        let prealloc2 = ArrayData::from_bool_slice(table.bool_type(), &[false; 2])?;
        assert!(
            m_fill_err
                .call_dynamic(raw_target, &[WinRTValue::Array(prealloc2)])
                .is_err()
        );

        // 4. DirectReceiveArray on E_FAIL with bogus huge length frees without reading memory.
        let m_recv_err = MethodSignature::new(&table).add_out(bool_arr_ty).build(9);
        assert!(m_recv_err.call_dynamic(raw_target, &[]).is_err());
        Ok(())
    }

    #[test]
    fn mutating_array_element_type_cannot_forge_com_provenance() -> crate::result::Result<()> {
        let table = MetadataTable::new();
        let forged_iid = windows_core::GUID::from_u128(0xdeadbeef_1234_5678_9abc_def012345678);
        let uri = windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com"))?;
        let raw_unk: IUnknown = uri.cast()?;

        let slot_size = std::mem::size_of::<*mut c_void>();
        let ptr = unsafe { windows::Win32::System::Com::CoTaskMemAlloc(slot_size) };
        assert!(!ptr.is_null());
        unsafe {
            ptr.cast::<*mut c_void>().write(raw_unk.into_raw());
        }

        let mut arr = ArrayData::from_cotaskmem(table.interface(IUnknown::IID), ptr, 1);

        // Even after mutating `pub element_type` to Object or an arbitrary interface IID,
        // `ArrayData::get` must fail closed with unknown provenance (GUID::zeroed(), false).
        arr.element_type = table.object();
        let from_object = arr.get(0);
        let WinRTValue::Object(obj_after_object) = from_object else {
            panic!("expected WinRTValue::Object");
        };
        assert_eq!(obj_after_object.known_iid(), windows_core::GUID::zeroed());
        assert!(!obj_after_object.is_inspectable());

        arr.element_type = table.interface(forged_iid);
        let from_iface = arr.get(0);
        let WinRTValue::Object(obj_after_iface) = from_iface else {
            panic!("expected WinRTValue::Object");
        };
        assert_eq!(obj_after_iface.known_iid(), windows_core::GUID::zeroed());
        assert!(!obj_after_iface.is_inspectable());
        Ok(())
    }

    #[test]
    fn cotaskmem_null_pointer_returns_e_pointer_and_com_struct_array_clones_cleanly()
    -> crate::result::Result<()> {
        let table = MetadataTable::new();

        // Non-empty CoTaskMem array with null pointer fails closed with E_POINTER instead of UB/panic.
        let bad = ArrayData::from_cotaskmem(table.object(), std::ptr::null_mut(), 1);
        let err = bad
            .try_get(0)
            .expect_err("null CoTaskMem pointer must fail");
        assert!(matches!(
            err,
            crate::result::Error::WindowsError(ref win_err)
                if win_err.code() == crate::com_helpers::E_POINTER
        ));

        // CoTaskMem struct array with a COM field (both non-null and null) reads and clones cleanly.
        let struct_type = table.struct_type("Tests.ComFieldArrayElem", &[table.object()]);
        let uri = windows::Foundation::Uri::CreateUri(windows_core::h!("https://example.com"))?;
        let raw_unk: IUnknown = uri.cast()?;
        let elem_size = struct_type.size_of();
        let ptr = unsafe { windows::Win32::System::Com::CoTaskMemAlloc(elem_size * 2) };
        assert!(!ptr.is_null());
        unsafe {
            std::ptr::write_bytes(ptr.cast::<u8>(), 0, elem_size * 2);
            ptr.cast::<*mut c_void>().write(raw_unk.into_raw());
        }
        let arr = ArrayData::from_cotaskmem(struct_type, ptr, 2);
        let cloned = arr.clone();
        let WinRTValue::Struct(s0) = cloned.try_get(0)? else {
            panic!("expected struct element 0");
        };
        let WinRTValue::Struct(s1) = cloned.try_get(1)? else {
            panic!("expected struct element 1");
        };
        assert!(!s0.get_field::<*mut c_void>(0).is_null());
        assert!(s1.get_field::<*mut c_void>(0).is_null());
        Ok(())
    }
}
