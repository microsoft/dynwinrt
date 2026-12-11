// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::ffi::c_void;
use std::alloc::Layout;
use std::mem::MaybeUninit;
use std::sync::Arc;
use windows_core::{HSTRING, IUnknown, Interface};

use super::arena::StructLayout;
use super::type_handle::TypeHandle;
use super::type_kind::TypeKind;

const INLINE_STORAGE_BYTES: usize = 32;
const INLINE_STORAGE_ALIGN: usize = 8;

/// Aligned 32-byte inline buffer guaranteeing 8-byte alignment across x64, i686, and aarch64.
///
/// Uses `MaybeUninit<u8>` instead of `[u64; 4]` so native WinRT/COM writes that leave
/// struct padding bytes uninitialized remain sound across Rust moves and clones.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct InlineBytes([MaybeUninit<u8>; INLINE_STORAGE_BYTES]);

impl InlineBytes {
    #[inline]
    const fn zeroed() -> Self {
        Self([MaybeUninit::new(0); INLINE_STORAGE_BYTES])
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.0.as_ptr().cast::<u8>()
    }

    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast::<u8>()
    }
}

const _: () = {
    assert!(std::mem::size_of::<InlineBytes>() == INLINE_STORAGE_BYTES);
    assert!(std::mem::align_of::<InlineBytes>() == INLINE_STORAGE_ALIGN);
};

enum StructStorage {
    /// Inline aligned buffer for values with `size <= 32 && align <= 8`.
    Inline(InlineBytes),
    /// Heap-allocated buffer for values with `size > 32 || align > 8`, or when
    /// an internal FFI bridge requires address stability across moves.
    Heap {
        ptr: *mut u8,
        layout: Layout,
        /// When true, the immediate `.clone()` preserves heap backing (resetting
        /// the flag to false on the clone). Used by `native_call.rs` for `InOut`
        /// struct parameters passed to `call.rs` before P4 unifies out-slots.
        preserve_heap_on_clone: bool,
    },
}

impl StructStorage {
    #[inline]
    fn fits_inline(layout: Layout) -> bool {
        layout.size() <= INLINE_STORAGE_BYTES && layout.align() <= INLINE_STORAGE_ALIGN
    }

    #[inline]
    fn alloc_zeroed(layout: Layout) -> windows_core::Result<Self> {
        if Self::fits_inline(layout) {
            return Ok(Self::Inline(InlineBytes::zeroed()));
        }
        Self::alloc_heap_zeroed(layout, false)
    }

    #[cold]
    fn alloc_heap_zeroed(
        layout: Layout,
        preserve_heap_on_clone: bool,
    ) -> windows_core::Result<Self> {
        if layout.size() == 0 {
            return Ok(Self::Inline(InlineBytes::zeroed()));
        }
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        if ptr.is_null() {
            return Err(windows_core::Error::from_hresult(windows_core::HRESULT(
                0x8007000Eu32 as i32,
            )));
        }
        Ok(Self::Heap {
            ptr,
            layout,
            preserve_heap_on_clone,
        })
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        match self {
            Self::Inline(bytes) => bytes.as_ptr(),
            Self::Heap { ptr, .. } => *ptr,
        }
    }

    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        match self {
            Self::Inline(bytes) => bytes.as_mut_ptr(),
            Self::Heap { ptr, .. } => *ptr,
        }
    }

    #[cfg(test)]
    fn is_inline(&self) -> bool {
        matches!(self, Self::Inline(_))
    }
}

/// Release non-blittable fields (HString, COM pointers, nested structs) in a struct buffer.
/// Called by Drop and before overwriting. Recurses lock-free via pre-resolved `StructLayout`.
unsafe fn release_non_blittable_fields(layout: &StructLayout, ptr: *const u8) {
    if !layout.has_non_blittable {
        return;
    }
    for (i, &kind) in layout.field_kinds.iter().enumerate() {
        if !kind.needs_drop_recursive() {
            continue;
        }
        let offset = layout.field_offsets[i];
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
                    if let Some(child) = layout.nested_struct_layouts[i].as_deref() {
                        release_non_blittable_fields(child, ptr.add(offset));
                    }
                }
                _ => {}
            }
        }
    }
}

/// Duplicate non-blittable fields (HString, COM pointers, nested structs) after a memcpy.
/// The source retains its references; the destination gets new ones.
/// Recurses lock-free via pre-resolved `StructLayout`.
unsafe fn duplicate_non_blittable_fields(layout: &StructLayout, ptr: *mut u8) {
    if !layout.has_non_blittable {
        return;
    }
    for (i, &kind) in layout.field_kinds.iter().enumerate() {
        if !kind.needs_drop_recursive() {
            continue;
        }
        let offset = layout.field_offsets[i];
        unsafe {
            match kind {
                TypeKind::HString => {
                    let raw = *(ptr.add(offset) as *const *mut c_void);
                    if !raw.is_null() {
                        let hstr: &windows_core::HSTRING =
                            &*((&raw) as *const *mut c_void as *const windows_core::HSTRING);
                        let cloned: *mut c_void = std::mem::transmute(hstr.clone());
                        (ptr.add(offset) as *mut *mut c_void).write(cloned);
                    }
                }
                kind if kind.is_com_pointer() => {
                    let raw = *(ptr.add(offset) as *const *mut c_void);
                    if !raw.is_null() {
                        let obj = IUnknown::from_raw_borrowed(&raw).unwrap().clone();
                        (ptr.add(offset) as *mut *mut c_void).write(obj.into_raw());
                    }
                }
                TypeKind::Struct(_) => {
                    if let Some(child) = layout.nested_struct_layouts[i].as_deref() {
                        duplicate_non_blittable_fields(child, ptr.add(offset));
                    }
                }
                _ => {}
            }
        }
    }
}

/// A dynamically-typed value matching a struct layout from the registry.
///
/// Uses lock-free immutable `Arc<StructLayout>` metadata and an inline 32-byte
/// aligned buffer (heap fallback only when `size > 32 || align > 8`).
pub struct ValueTypeData {
    type_handle: TypeHandle,
    struct_layout: Option<Arc<StructLayout>>,
    storage: StructStorage,
}

impl std::fmt::Debug for ValueTypeData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ValueTypeData")
            .field("type_handle", &self.type_handle)
            .field("ptr", &self.as_ptr())
            .finish()
    }
}

impl ValueTypeData {
    #[inline]
    fn from_parts(
        type_handle: TypeHandle,
        struct_layout: Option<Arc<StructLayout>>,
        storage: StructStorage,
    ) -> Self {
        Self {
            type_handle,
            struct_layout,
            storage,
        }
    }

    #[inline]
    fn resolve_layout(handle: &TypeHandle) -> (Option<Arc<StructLayout>>, Layout) {
        match handle.kind() {
            TypeKind::Struct(id) => {
                let struct_layout = handle.table.get_struct_layout(id);
                let layout = struct_layout.layout;
                (Some(struct_layout), layout)
            }
            _ => (None, handle.layout()),
        }
    }

    #[inline]
    pub(crate) fn try_new(handle: &TypeHandle) -> windows_core::Result<Self> {
        let (struct_layout, layout) = Self::resolve_layout(handle);
        let storage = StructStorage::alloc_zeroed(layout)?;
        Ok(Self::from_parts(handle.clone(), struct_layout, storage))
    }

    #[inline]
    pub(crate) fn new(handle: &TypeHandle) -> Self {
        let (struct_layout, layout) = Self::resolve_layout(handle);
        let storage = if StructStorage::fits_inline(layout) {
            StructStorage::Inline(InlineBytes::zeroed())
        } else {
            StructStorage::alloc_heap_zeroed(layout, false)
                .expect("ValueTypeData allocation failed")
        };
        Self::from_parts(handle.clone(), struct_layout, storage)
    }

    /// Construct a zeroed struct whose byte storage is heap-allocated when `size > 0`.
    ///
    /// Used by `ParameterType::default_struct_value` because `call.rs` captures
    /// `val.as_ptr()` before moving `val` into `struct_out_values`.
    pub(crate) fn new_heap_backed(handle: &TypeHandle) -> Self {
        let (struct_layout, layout) = Self::resolve_layout(handle);
        let storage = StructStorage::alloc_heap_zeroed(layout, false)
            .expect("ValueTypeData heap allocation failed");
        Self::from_parts(handle.clone(), struct_layout, storage)
    }

    /// Clone into heap-backed storage whose next `.clone()` stays heap-backed.
    ///
    /// Used by `native_call.rs` for `[in, out]` WinRT struct parameters because
    /// `call.rs` clones the input struct and captures `val.as_ptr()` before moving
    /// `val` into `struct_out_values`.
    pub(crate) fn clone_heap_backed_for_ffi(&self) -> Self {
        let layout = self.byte_layout();
        let mut storage = StructStorage::alloc_heap_zeroed(layout, true)
            .expect("ValueTypeData heap clone allocation failed");
        if layout.size() > 0 {
            unsafe {
                std::ptr::copy_nonoverlapping(self.as_ptr(), storage.as_mut_ptr(), layout.size());
                if let Some(struct_layout) = &self.struct_layout
                    && struct_layout.has_non_blittable
                {
                    duplicate_non_blittable_fields(struct_layout, storage.as_mut_ptr());
                }
            }
        }
        Self::from_parts(
            self.type_handle.clone(),
            self.struct_layout.clone(),
            storage,
        )
    }

    #[cfg(test)]
    pub(crate) fn is_inline(&self) -> bool {
        self.storage.is_inline()
    }

    #[inline]
    fn byte_layout(&self) -> Layout {
        if let Some(layout) = &self.struct_layout {
            layout.layout
        } else {
            self.type_handle.layout()
        }
    }

    #[inline]
    fn byte_len(&self) -> usize {
        self.byte_layout().size()
    }

    #[inline]
    fn require_struct_layout(&self) -> &StructLayout {
        self.struct_layout
            .as_deref()
            .unwrap_or_else(|| panic!("type {:?} has no fields", self.type_handle.kind()))
    }

    pub fn type_handle(&self) -> &TypeHandle {
        &self.type_handle
    }

    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self.storage.as_ptr()
    }

    #[inline]
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.storage.as_mut_ptr()
    }

    fn checked_field_info(&self, index: usize) -> crate::result::Result<(TypeKind, usize)> {
        let Some(layout) = self.struct_layout.as_deref() else {
            return Err(crate::result::Error::ExpectStructTypeError(
                self.type_handle.kind(),
            ));
        };
        let field_count = layout.field_kinds.len();
        if index >= field_count {
            return Err(crate::result::Error::IndexOutOfBounds {
                index,
                len: field_count,
            });
        }
        Ok((layout.field_kinds[index], layout.field_offsets[index]))
    }

    pub fn field_type_checked(&self, index: usize) -> crate::result::Result<TypeHandle> {
        let (kind, _) = self.checked_field_info(index)?;
        Ok(self.type_handle.table.make(kind))
    }

    pub fn field_kind_checked(&self, index: usize) -> crate::result::Result<TypeKind> {
        self.checked_field_info(index).map(|(kind, _)| kind)
    }

    pub(crate) unsafe fn copy_to_abi(&self, result: *mut c_void) {
        let size = self.byte_len();
        if size == 0 {
            return;
        }

        unsafe {
            std::ptr::copy_nonoverlapping(self.as_ptr(), result as *mut u8, size);
        }
        if let Some(layout) = &self.struct_layout
            && layout.has_non_blittable
        {
            unsafe {
                duplicate_non_blittable_fields(layout, result as *mut u8);
            }
        }
    }

    /// Transfer already-prepared field ownership without calling native code.
    /// `result` must be uninitialized storage for this exact struct layout.
    pub(crate) unsafe fn move_to_abi(mut self, result: *mut c_void) {
        let size = self.byte_len();
        if size != 0 {
            unsafe {
                std::ptr::copy_nonoverlapping(self.as_ptr(), result.cast(), size);
                std::ptr::write_bytes(self.as_mut_ptr(), 0, size);
            }
        }
    }

    #[inline]
    pub fn get_field<T: Copy>(&self, index: usize) -> T {
        let layout = self.require_struct_layout();
        let offset = layout.field_offsets[index];
        assert_eq!(
            std::mem::size_of::<T>(),
            layout.field_sizes[index],
            "get_field<T> size mismatch"
        );
        unsafe { (self.as_ptr().add(offset) as *const T).read() }
    }

    #[inline]
    pub fn set_field<T: Copy>(&mut self, index: usize, value: T) {
        let layout = self.require_struct_layout();
        let offset = layout.field_offsets[index];
        assert_eq!(
            std::mem::size_of::<T>(),
            layout.field_sizes[index],
            "set_field<T> size mismatch"
        );
        unsafe { (self.as_mut_ptr().add(offset) as *mut T).write(value) }
    }

    pub fn get_field_hstring(&self, index: usize) -> crate::result::Result<HSTRING> {
        let (field_kind, offset) = self.checked_field_info(index)?;
        if field_kind != TypeKind::HString {
            return Err(crate::result::Error::InvalidType(
                TypeKind::HString,
                field_kind,
            ));
        }
        let raw = unsafe { *(self.as_ptr().add(offset) as *const *mut c_void) };
        if raw.is_null() {
            Ok(HSTRING::new())
        } else {
            let value: &HSTRING = unsafe { &*((&raw) as *const *mut c_void as *const HSTRING) };
            Ok(value.clone())
        }
    }

    pub fn set_field_hstring(&mut self, index: usize, value: HSTRING) -> crate::result::Result<()> {
        let (field_kind, offset) = self.checked_field_info(index)?;
        if field_kind != TypeKind::HString {
            return Err(crate::result::Error::InvalidType(
                TypeKind::HString,
                field_kind,
            ));
        }
        let field = unsafe { &mut *(self.as_mut_ptr().add(offset) as *mut *mut c_void) };
        let old_raw = std::mem::replace(field, unsafe { std::mem::transmute(value) });
        if !old_raw.is_null() {
            let _old_value: HSTRING = unsafe { std::mem::transmute(old_raw) };
        }
        Ok(())
    }

    pub fn get_field_object(&self, index: usize) -> crate::result::Result<Option<IUnknown>> {
        let (field_kind, offset) = self.checked_field_info(index)?;
        if !field_kind.is_com_pointer() {
            return Err(crate::result::Error::expect_object_type(field_kind));
        }
        let raw = unsafe { *(self.as_ptr().add(offset) as *const *mut c_void) };
        if raw.is_null() {
            Ok(None)
        } else {
            Ok(unsafe { IUnknown::from_raw_borrowed(&raw) }.map(Clone::clone))
        }
    }

    pub fn set_field_object(
        &mut self,
        index: usize,
        value: Option<&IUnknown>,
    ) -> crate::result::Result<()> {
        let (field_kind, offset) = self.checked_field_info(index)?;
        if !field_kind.is_com_pointer() {
            return Err(crate::result::Error::expect_object_type(field_kind));
        }
        let new_raw = if let Some(object) = value {
            let iid = if field_kind == TypeKind::Object {
                windows_core::IInspectable::IID
            } else {
                self.type_handle.table.iid_kind(field_kind).ok_or_else(|| {
                    crate::result::Error::NotAnInterface(
                        self.type_handle.table.signature_string_kind(field_kind),
                    )
                })?
            };
            let mut queried = std::ptr::null_mut();
            let hr = unsafe { object.query(&iid, &mut queried) };
            if hr.is_err() {
                if !queried.is_null() {
                    unsafe { drop(IUnknown::from_raw(queried)) };
                }
                hr.ok()?;
            }
            queried
        } else {
            std::ptr::null_mut()
        };
        let field = unsafe { &mut *(self.as_mut_ptr().add(offset) as *mut *mut c_void) };
        let old_raw = std::mem::replace(field, new_raw);
        if !old_raw.is_null() {
            unsafe { drop(IUnknown::from_raw(old_raw)) };
        }
        Ok(())
    }

    /// Construct an owned struct from logical WinRT field values in declaration
    /// order, coercing scalars and QueryInterfacing reference fields. Partial
    /// progress drops cleanly via RAII if any later field fails validation.
    pub fn try_from_fields(
        handle: &TypeHandle,
        fields: &[crate::WinRTValue],
    ) -> windows_core::Result<Self> {
        let invalid = |message: String| {
            windows_core::Error::new(windows_core::HRESULT(0x80070057u32 as i32), &message)
        };
        let map_err = |error: crate::result::Error| match error {
            crate::result::Error::WindowsError(error) => error,
            other => invalid(other.message()),
        };
        let TypeKind::Struct(id) = handle.kind() else {
            return Err(invalid(format!(
                "Expected a struct type, found {:?}",
                handle.kind()
            )));
        };
        let struct_layout = handle.table.get_struct_layout(id);
        let expected_count = struct_layout.field_kinds.len();
        if fields.len() != expected_count {
            return Err(invalid(format!(
                "Struct {} requires {expected_count} field(s), received {}",
                handle.signature_string(),
                fields.len()
            )));
        }
        let storage = StructStorage::alloc_zeroed(struct_layout.layout)?;
        let mut data = Self::from_parts(handle.clone(), Some(Arc::clone(&struct_layout)), storage);
        for (index, value) in fields.iter().enumerate() {
            let field_kind = struct_layout.field_kinds[index];
            if field_kind.is_com_pointer() {
                if value.is_null_object() {
                    data.set_field_object(index, None).map_err(map_err)?;
                } else if matches!(value, crate::WinRTValue::RawPtr(_)) {
                    return Err(invalid(format!(
                        "Struct field {index} ({}): raw pointers are not valid COM references",
                        handle.table.signature_string_kind(field_kind)
                    )));
                } else {
                    let object = value.as_object().ok_or_else(|| {
                        invalid(format!(
                            "Struct field {index} expected {}, received {:?}",
                            handle.table.signature_string_kind(field_kind),
                            value.get_type_kind()
                        ))
                    })?;
                    data.set_field_object(index, Some(&object))
                        .map_err(map_err)?;
                }
                continue;
            }
            let field_type = handle.table.make(field_kind);
            let coerced = crate::native_call::coerce_scalar_input(&field_type, value)?;
            let value = coerced.as_ref().unwrap_or(value);
            match (field_kind, value) {
                (TypeKind::Bool, crate::WinRTValue::Bool(v)) => data.set_field(index, u8::from(*v)),
                (TypeKind::I8, crate::WinRTValue::I8(v)) => data.set_field(index, *v),
                (TypeKind::U8, crate::WinRTValue::U8(v)) => data.set_field(index, *v),
                (TypeKind::I16, crate::WinRTValue::I16(v)) => data.set_field(index, *v),
                (TypeKind::U16 | TypeKind::Char16, crate::WinRTValue::U16(v)) => {
                    data.set_field(index, *v)
                }
                (
                    TypeKind::I32 | TypeKind::Enum(_) | TypeKind::HResult,
                    crate::WinRTValue::I32(v),
                ) => data.set_field(index, *v),
                (TypeKind::Enum(_), crate::WinRTValue::Enum { value, .. }) => {
                    data.set_field(index, *value)
                }
                (TypeKind::U32 | TypeKind::Enum(_), crate::WinRTValue::U32(v)) => {
                    data.set_field(index, *v)
                }
                (TypeKind::HResult, crate::WinRTValue::HResult(v)) => data.set_field(index, v.0),
                (TypeKind::I64, crate::WinRTValue::I64(v)) => data.set_field(index, *v),
                (TypeKind::U64, crate::WinRTValue::U64(v)) => data.set_field(index, *v),
                (TypeKind::F32, crate::WinRTValue::F32(v)) => data.set_field(index, *v),
                (TypeKind::F64, crate::WinRTValue::F64(v)) => data.set_field(index, *v),
                (TypeKind::Guid, crate::WinRTValue::Guid(v)) => data.set_field(index, *v),
                (TypeKind::HString, crate::WinRTValue::HString(v)) => {
                    data.set_field_hstring(index, v.clone()).map_err(map_err)?;
                }
                (TypeKind::Struct(_), crate::WinRTValue::Struct(v)) => {
                    data.set_field_struct_checked(index, v).map_err(map_err)?;
                }
                _ => {
                    return Err(invalid(format!(
                        "Struct field {index} expected {}, received {:?}",
                        field_type.signature_string(),
                        value.get_type_kind()
                    )));
                }
            }
        }
        Ok(data)
    }

    pub fn get_field_struct(&self, index: usize) -> ValueTypeData {
        self.get_field_struct_checked(index)
            .expect("get_field_struct failed")
    }

    pub fn get_field_struct_checked(&self, index: usize) -> crate::result::Result<ValueTypeData> {
        let Some(layout) = self.struct_layout.as_deref() else {
            return Err(crate::result::Error::ExpectStructTypeError(
                self.type_handle.kind(),
            ));
        };
        let field_count = layout.field_kinds.len();
        if index >= field_count {
            return Err(crate::result::Error::IndexOutOfBounds {
                index,
                len: field_count,
            });
        }
        let field_kind = layout.field_kinds[index];
        if !matches!(field_kind, TypeKind::Struct(_)) {
            return Err(crate::result::Error::ExpectStructTypeError(field_kind));
        }
        let offset = layout.field_offsets[index];
        let child_layout = layout.nested_struct_layouts[index]
            .as_ref()
            .expect("nested struct layout must exist for Struct field");
        let child_handle = self.type_handle.table.make(field_kind);
        let mut storage = StructStorage::alloc_zeroed(child_layout.layout)
            .expect("ValueTypeData nested struct allocation failed");
        let size = child_layout.layout.size();
        if size > 0 {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.as_ptr().add(offset),
                    storage.as_mut_ptr(),
                    size,
                );
                if child_layout.has_non_blittable {
                    duplicate_non_blittable_fields(child_layout, storage.as_mut_ptr());
                }
            }
        }
        Ok(Self::from_parts(
            child_handle,
            Some(Arc::clone(child_layout)),
            storage,
        ))
    }

    pub fn set_field_struct(&mut self, index: usize, value: &ValueTypeData) {
        self.set_field_struct_checked(index, value)
            .expect("set_field_struct failed");
    }

    pub fn set_field_struct_checked(
        &mut self,
        index: usize,
        value: &ValueTypeData,
    ) -> crate::result::Result<()> {
        let Some(layout) = self.struct_layout.as_deref() else {
            return Err(crate::result::Error::ExpectStructTypeError(
                self.type_handle.kind(),
            ));
        };
        let field_count = layout.field_kinds.len();
        if index >= field_count {
            return Err(crate::result::Error::IndexOutOfBounds {
                index,
                len: field_count,
            });
        }
        let field_kind = layout.field_kinds[index];
        if !matches!(field_kind, TypeKind::Struct(_)) {
            return Err(crate::result::Error::ExpectStructTypeError(field_kind));
        }
        if field_kind != value.type_handle.kind() {
            return Err(crate::result::Error::InvalidType(
                field_kind,
                value.type_handle.kind(),
            ));
        }
        let offset = layout.field_offsets[index];
        let child_layout = layout.nested_struct_layouts[index]
            .as_deref()
            .expect("nested struct layout must exist for Struct field");
        let size = child_layout.layout.size();
        debug_assert_eq!(size, value.byte_len(), "set_field_struct size mismatch");
        if size > 0 {
            let dst = unsafe { self.storage.as_mut_ptr().add(offset) };
            unsafe {
                if child_layout.has_non_blittable {
                    release_non_blittable_fields(child_layout, dst);
                }
                std::ptr::copy_nonoverlapping(value.as_ptr(), dst, size);
                if child_layout.has_non_blittable {
                    duplicate_non_blittable_fields(child_layout, dst);
                }
            }
        }
        Ok(())
    }

    pub fn call_method_struct_to_object(
        &self,
        obj_raw: *mut std::ffi::c_void,
        method_index: usize,
    ) -> windows_core::Result<windows_core::IUnknown> {
        use crate::call::get_vtable_function_ptr;
        use libffi::middle::{CodePtr, Type, arg};

        let fptr = get_vtable_function_ptr(obj_raw, method_index);
        let cif = crate::native_call::system_cif(
            vec![
                Type::pointer(),
                self.type_handle.libffi_type(),
                Type::pointer(),
            ],
            Type::i32(),
        );

        let mut out: *mut std::ffi::c_void = std::ptr::null_mut();
        let data_ref = unsafe { &*self.as_ptr() };
        let hr: windows_core::HRESULT = unsafe {
            cif.call(
                CodePtr(fptr),
                &[arg(&obj_raw), arg(data_ref), arg(&(&mut out))],
            )
        };
        if hr.is_err() {
            if !out.is_null() {
                drop(unsafe { windows_core::IUnknown::from_raw(out) });
            }
            hr.ok()?;
        }
        if out.is_null() {
            return Err(windows_core::Error::from_hresult(windows_core::HRESULT(
                0x80004003u32 as i32,
            )));
        }
        Ok(unsafe { windows_core::IUnknown::from_raw(out as _) })
    }
}

impl Drop for ValueTypeData {
    fn drop(&mut self) {
        if let Some(layout) = &self.struct_layout
            && layout.has_non_blittable
            && layout.layout.size() > 0
        {
            unsafe { release_non_blittable_fields(layout, self.storage.as_ptr()) };
        }
        if let StructStorage::Heap { ptr, layout, .. } = self.storage
            && layout.size() > 0
        {
            unsafe { std::alloc::dealloc(ptr, layout) };
        }
    }
}

impl Clone for ValueTypeData {
    fn clone(&self) -> Self {
        let mut storage = match &self.storage {
            StructStorage::Inline(bytes) => StructStorage::Inline(*bytes),
            StructStorage::Heap {
                ptr,
                layout,
                preserve_heap_on_clone,
            } => {
                if layout.size() == 0 {
                    StructStorage::Inline(InlineBytes::zeroed())
                } else if !*preserve_heap_on_clone && StructStorage::fits_inline(*layout) {
                    let mut inline = InlineBytes::zeroed();
                    unsafe {
                        std::ptr::copy_nonoverlapping(*ptr, inline.as_mut_ptr(), layout.size());
                    }
                    StructStorage::Inline(inline)
                } else {
                    let dst = unsafe { std::alloc::alloc(*layout) };
                    assert!(!dst.is_null(), "ValueTypeData clone allocation failed");
                    unsafe {
                        std::ptr::copy_nonoverlapping(*ptr, dst, layout.size());
                    }
                    StructStorage::Heap {
                        ptr: dst,
                        layout: *layout,
                        preserve_heap_on_clone: false,
                    }
                }
            }
        };
        if let Some(layout) = &self.struct_layout
            && layout.has_non_blittable
            && layout.layout.size() > 0
        {
            unsafe { duplicate_non_blittable_fields(layout, storage.as_mut_ptr()) };
        }
        Self::from_parts(
            self.type_handle.clone(),
            self.struct_layout.clone(),
            storage,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata_table::MetadataTable;
    use crate::metadata_table::TypeKind;

    #[test]
    fn hstring_field_round_trips_overwrites_and_clones() {
        let table = MetadataTable::new();
        let typ = table.struct_type("Test.HStringField", &[table.i32_type(), table.hstring()]);
        let mut value = typ.default_value();

        value.set_field_hstring(1, HSTRING::from("first")).unwrap();
        assert_eq!(value.get_field_hstring(1).unwrap(), "first");

        value.set_field_hstring(1, HSTRING::from("second")).unwrap();
        assert_eq!(value.get_field_hstring(1).unwrap(), "second");

        let clone = value.clone();
        drop(value);
        assert_eq!(clone.get_field_hstring(1).unwrap(), "second");
    }

    #[test]
    fn hstring_field_access_rejects_other_types() {
        let table = MetadataTable::new();
        let typ = table.struct_type("Test.NotHString", &[table.i32_type()]);
        let mut value = typ.default_value();

        assert!(value.get_field_hstring(0).is_err());
        assert!(value.set_field_hstring(0, HSTRING::from("wrong")).is_err());
    }

    #[test]
    fn checked_field_access_reports_invalid_indices_and_non_struct_values() {
        let table = MetadataTable::new();
        let typ = table.struct_type("Test.CheckedFieldAccess", &[table.i32_type()]);
        let value = typ.default_value();

        assert!(matches!(
            value.field_type_checked(1),
            Err(crate::result::Error::IndexOutOfBounds { index: 1, len: 1 })
        ));
        assert!(matches!(
            value.get_field_struct_checked(0),
            Err(crate::result::Error::ExpectStructTypeError(TypeKind::I32))
        ));

        let non_struct = table.i32_type().default_value();
        assert!(matches!(
            non_struct.field_type_checked(0),
            Err(crate::result::Error::ExpectStructTypeError(TypeKind::I32))
        ));
    }

    #[test]
    fn inline_vs_heap_storage_thresholds_alignment_and_arena_overflow() {
        let table = MetadataTable::new();

        // <= 32B and align <= 8 must stay inline across default_value and Clone.
        let point = table.struct_type("Test.Point", &[table.f32_type(), table.f32_type()]);
        let rect = table.struct_type(
            "Test.Rect",
            &[
                table.f32_type(),
                table.f32_type(),
                table.f32_type(),
                table.f32_type(),
            ],
        );
        let geo = table.struct_type(
            "Test.BasicGeoposition",
            &[table.f64_type(), table.f64_type(), table.f64_type()],
        );
        let thickness = table.struct_type(
            "Test.Thickness",
            &[
                table.f64_type(),
                table.f64_type(),
                table.f64_type(),
                table.f64_type(),
            ],
        );
        assert_eq!(point.size_of(), 8);
        assert_eq!(rect.size_of(), 16);
        assert_eq!(geo.size_of(), 24);
        assert_eq!(thickness.size_of(), 32);

        for ty in [&point, &rect, &geo, &thickness] {
            let val = ty.default_value();
            assert!(
                val.is_inline(),
                "{} must use inline storage",
                ty.signature_string()
            );
            assert_eq!((val.as_ptr() as usize) % ty.align_of(), 0);
            let cloned = val.clone();
            assert!(cloned.is_inline());
            assert_eq!((cloned.as_ptr() as usize) % ty.align_of(), 0);
        }

        // > 32B must fall back to aligned heap storage.
        let large_40 = table.struct_type(
            "Test.Large40",
            &[
                table.f64_type(),
                table.f64_type(),
                table.f64_type(),
                table.f64_type(),
                table.f64_type(),
            ],
        );
        assert_eq!(large_40.size_of(), 40);
        let mut large_val = large_40.default_value();
        assert!(!large_val.is_inline(), "40B struct must use heap storage");
        assert_eq!((large_val.as_ptr() as usize) % 8, 0);
        large_val.set_field(0, 1.5f64);
        large_val.set_field(4, -9.25f64);
        let large_clone = large_val.clone();
        assert!(!large_clone.is_inline());
        assert_eq!(large_clone.get_field::<f64>(0), 1.5f64);
        assert_eq!(large_clone.get_field::<f64>(4), -9.25f64);

        // align > 8 must also force heap storage even when size <= 32.
        let align16_layout = Layout::from_size_align(16, 16).unwrap();
        let align16 = StructStorage::alloc_zeroed(align16_layout).unwrap();
        assert!(!align16.is_inline(), "align > 8 must use heap storage");
        assert_eq!((align16.as_ptr() as usize) % 16, 0);
        if let StructStorage::Heap { ptr, layout, .. } = align16 {
            unsafe { std::alloc::dealloc(ptr, layout) };
        }

        // Exercise StructArena overflow beyond 64 fast slots.
        let mut overflow_types = Vec::new();
        for i in 0..72u32 {
            let t = table.struct_type(
                &format!("Test.OverflowStruct{i}"),
                &[table.u32_type(), table.u64_type()],
            );
            overflow_types.push(t);
        }
        let mut last = overflow_types[71].default_value();
        assert!(last.is_inline());
        last.set_field(0, 71u32);
        last.set_field(1, 0x1122_3344_5566_7788u64);
        assert_eq!(last.get_field::<u32>(0), 71u32);
        assert_eq!(last.get_field::<u64>(1), 0x1122_3344_5566_7788u64);
    }

    #[test]
    fn non_blittable_inline_heap_and_nested_structs_balance_refcounts_and_release_table() {
        use std::sync::atomic::{AtomicU32, Ordering};

        #[repr(C)]
        struct RefCountedCom {
            vtable: *const [*mut c_void; 3],
            refs: AtomicU32,
        }

        unsafe extern "system" fn qi(
            this: *mut c_void,
            iid: *const windows_core::GUID,
            out: *mut *mut c_void,
        ) -> windows_core::HRESULT {
            if unsafe { *iid } == IUnknown::IID
                || unsafe { *iid } == windows_core::IInspectable::IID
            {
                let obj = unsafe { &*(this.cast::<RefCountedCom>()) };
                obj.refs.fetch_add(1, Ordering::SeqCst);
                unsafe { *out = this };
                windows_core::HRESULT(0)
            } else {
                unsafe { *out = std::ptr::null_mut() };
                windows_core::HRESULT(0x80004002u32 as i32)
            }
        }

        unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
            let obj = unsafe { &*(this.cast::<RefCountedCom>()) };
            obj.refs.fetch_add(1, Ordering::SeqCst) + 1
        }

        unsafe extern "system" fn release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*(this.cast::<RefCountedCom>()) };
            obj.refs.fetch_sub(1, Ordering::SeqCst) - 1
        }

        let vtable: [*mut c_void; 3] = [
            qi as *mut c_void,
            add_ref as *mut c_void,
            release as *mut c_void,
        ];
        let com_a = Box::new(RefCountedCom {
            vtable: &vtable,
            refs: AtomicU32::new(1),
        });
        let com_b = Box::new(RefCountedCom {
            vtable: &vtable,
            refs: AtomicU32::new(1),
        });
        let unk_a =
            unsafe { IUnknown::from_raw((&*com_a as *const RefCountedCom).cast_mut().cast()) };
        let unk_b =
            unsafe { IUnknown::from_raw((&*com_b as *const RefCountedCom).cast_mut().cast()) };

        let table = MetadataTable::new();
        let weak_table = Arc::downgrade(&table);

        // Inline non-blittable struct (24B on x64, 12B on x86).
        let inner = table.struct_type(
            "Test.InlineNonBlittable",
            &[table.i32_type(), table.hstring(), table.object()],
        );
        // Heap non-blittable nested struct (> 32B on x64 and x86).
        let outer_heap = table.struct_type(
            "Test.HeapNestedNonBlittable",
            &[
                table.f64_type(),
                table.f64_type(),
                table.f64_type(),
                table.f64_type(),
                inner.clone(),
            ],
        );
        assert!(inner.contains_com_references());
        assert!(outer_heap.contains_com_references());

        {
            let mut v = inner.default_value();
            assert!(v.is_inline());
            v.set_field(0, 42i32);
            v.set_field_hstring(1, HSTRING::from("alpha")).unwrap();
            v.set_field_object(2, Some(&unk_a)).unwrap();
            assert_eq!(com_a.refs.load(Ordering::SeqCst), 2);

            // Overwriting releases com_a and acquires com_b.
            v.set_field_object(2, Some(&unk_b)).unwrap();
            assert_eq!(com_a.refs.load(Ordering::SeqCst), 1);
            assert_eq!(com_b.refs.load(Ordering::SeqCst), 2);

            // Inline clone duplicates both HSTRING and COM ref.
            let v_clone = v.clone();
            assert!(v_clone.is_inline());
            assert_eq!(com_b.refs.load(Ordering::SeqCst), 3);

            // Store inside heap outer struct, overwrite, clone, read back.
            let mut o = outer_heap.default_value();
            assert!(!o.is_inline());
            o.set_field_struct_checked(4, &v).unwrap();
            assert_eq!(com_b.refs.load(Ordering::SeqCst), 4);

            // Overwrite nested struct with one holding com_a.
            v.set_field_hstring(1, HSTRING::from("beta")).unwrap();
            v.set_field_object(2, Some(&unk_a)).unwrap();
            assert_eq!(com_a.refs.load(Ordering::SeqCst), 2);
            assert_eq!(com_b.refs.load(Ordering::SeqCst), 3);

            o.set_field_struct_checked(4, &v).unwrap();
            assert_eq!(com_a.refs.load(Ordering::SeqCst), 3);
            assert_eq!(com_b.refs.load(Ordering::SeqCst), 2);

            let o_clone = o.clone();
            assert!(!o_clone.is_inline());
            assert_eq!(com_a.refs.load(Ordering::SeqCst), 4);

            let extracted = o_clone.get_field_struct_checked(4).unwrap();
            assert!(extracted.is_inline());
            assert_eq!(extracted.get_field::<i32>(0), 42);
            assert_eq!(extracted.get_field_hstring(1).unwrap(), "beta");
            assert_eq!(com_a.refs.load(Ordering::SeqCst), 5);

            drop(v_clone);
            drop(v);
            drop(o);
            drop(o_clone);
            drop(extracted);
        }

        // All struct-owned COM refs must have been released back to the local handles.
        assert_eq!(com_a.refs.load(Ordering::SeqCst), 1);
        assert_eq!(com_b.refs.load(Ordering::SeqCst), 1);
        drop(unk_a);
        drop(unk_b);
        assert_eq!(com_a.refs.load(Ordering::SeqCst), 0);
        assert_eq!(com_b.refs.load(Ordering::SeqCst), 0);

        // Dropping types and table must leave zero Arc cycles.
        drop(inner);
        drop(outer_heap);
        drop(table);
        assert!(weak_table.upgrade().is_none());
    }

    #[test]
    fn padded_inline_struct_preserves_fields_across_uninit_padding_moves_and_clones() {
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

        let table = MetadataTable::new();
        let padded_type = table.struct_type(
            "Test.PaddedInline",
            &[
                table.u8_type(),
                table.i32_type(),
                table.u8_type(),
                table.i64_type(),
            ],
        );
        assert_eq!(padded_type.size_of(), std::mem::size_of::<PaddedNative>());
        assert_eq!(padded_type.align_of(), std::mem::align_of::<PaddedNative>());
        assert_eq!(
            padded_type.field_offset(0),
            std::mem::offset_of!(PaddedNative, a)
        );
        assert_eq!(
            padded_type.field_offset(1),
            std::mem::offset_of!(PaddedNative, b)
        );
        assert_eq!(
            padded_type.field_offset(2),
            std::mem::offset_of!(PaddedNative, c)
        );
        assert_eq!(
            padded_type.field_offset(3),
            std::mem::offset_of!(PaddedNative, d)
        );

        // Build a native struct whose padding bytes are genuinely uninitialized.
        let mut uninit_src = MaybeUninit::<PaddedNative>::uninit();
        unsafe {
            let ptr = uninit_src.as_mut_ptr();
            std::ptr::addr_of_mut!((*ptr).a).write(0x5A);
            std::ptr::addr_of_mut!((*ptr).b).write(-0x1234_5678);
            std::ptr::addr_of_mut!((*ptr).c).write(0xC3);
            std::ptr::addr_of_mut!((*ptr).d).write(0x0123_4567_89AB_CDEF);
        }

        let mut val = padded_type.default_value();
        assert!(val.is_inline());
        assert_eq!((val.as_ptr() as usize) % 8, 0);
        unsafe {
            std::ptr::copy_nonoverlapping(
                uninit_src.as_ptr().cast::<u8>(),
                val.as_mut_ptr(),
                std::mem::size_of::<PaddedNative>(),
            );
        }

        // Move by value, clone, and read back all fields.
        fn move_and_clone(moved: ValueTypeData) -> (ValueTypeData, ValueTypeData) {
            let cloned = moved.clone();
            (moved, cloned)
        }
        let (moved, cloned) = move_and_clone(val);
        for candidate in [&moved, &cloned] {
            assert!(candidate.is_inline());
            assert_eq!((candidate.as_ptr() as usize) % 8, 0);
            assert_eq!(candidate.get_field::<u8>(0), 0x5A);
            assert_eq!(candidate.get_field::<i32>(1), -0x1234_5678);
            assert_eq!(candidate.get_field::<u8>(2), 0xC3);
            assert_eq!(candidate.get_field::<i64>(3), 0x0123_4567_89AB_CDEF);
        }

        // Also exercise heap-backed -> inline transition on Clone with uninitialized padding
        // and copy_to_abi roundtrip back into a native MaybeUninit<PaddedNative>.
        let mut heap_val = ValueTypeData::new_heap_backed(&padded_type);
        assert!(!heap_val.is_inline());
        unsafe {
            std::ptr::copy_nonoverlapping(
                uninit_src.as_ptr().cast::<u8>(),
                heap_val.as_mut_ptr(),
                std::mem::size_of::<PaddedNative>(),
            );
        }
        let inline_from_heap = heap_val.clone();
        assert!(inline_from_heap.is_inline());
        let mut abi_dst = MaybeUninit::<PaddedNative>::uninit();
        unsafe { inline_from_heap.copy_to_abi(abi_dst.as_mut_ptr().cast()) };
        let abi_dst = unsafe { abi_dst.assume_init() };
        assert_eq!(abi_dst.a, 0x5A);
        assert_eq!(abi_dst.b, -0x1234_5678);
        assert_eq!(abi_dst.c, 0xC3);
        assert_eq!(abi_dst.d, 0x0123_4567_89AB_CDEF);
    }
}
