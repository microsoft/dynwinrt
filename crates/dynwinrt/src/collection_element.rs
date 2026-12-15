// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(unsafe_op_in_unsafe_fn)]
//! Compiled element descriptors and contiguous aligned storage for WinRT collections.
//!
//! `ElementSpec` is compiled once from a `TypeHandle` and retains no
//! `Arc<MetadataTable>`. `ElementStorage` keeps the `Vec<usize>` fast path for
//! single-word ABI elements and uses a single contiguous `Layout`-aligned byte
//! buffer (`AlignedElementBuffer`) for all `LibffiByValue` elements.

use core::ffi::c_void;
use std::alloc::Layout;
use std::ptr::NonNull;
use std::sync::Arc;

use libffi::middle::Type;
use windows_core::{GUID, HRESULT, HSTRING, IUnknown, Interface};

use crate::com_helpers::{
    E_OUTOFMEMORY, E_POINTER, E_UNEXPECTED, com_to_usize, com_usize_addref_out, com_usize_release,
};
use crate::native_callback::CallbackAbiType;
use crate::{Error, Result, TypeHandle, TypeKind, ValueTypeData, WinRTValue};

windows_link::link!(
    "api-ms-win-core-winrt-string-l1-1-0.dll" "system"
    fn WindowsDuplicateString(string: *mut c_void, new_string: *mut *mut c_void) -> HRESULT
);
windows_link::link!(
    "api-ms-win-core-winrt-string-l1-1-0.dll" "system"
    fn WindowsDeleteString(string: *mut c_void) -> HRESULT
);

#[cfg(test)]
thread_local! {
    static FAIL_HSTRING_DUPLICATE_AFTER: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) struct ScopedHStringDuplicateFault;

#[cfg(test)]
impl ScopedHStringDuplicateFault {
    pub(crate) fn fail_after(successful_calls: usize) -> Self {
        FAIL_HSTRING_DUPLICATE_AFTER.set(Some(successful_calls));
        Self
    }
}

#[cfg(test)]
impl Drop for ScopedHStringDuplicateFault {
    fn drop(&mut self) {
        FAIL_HSTRING_DUPLICATE_AFTER.set(None);
    }
}

#[cfg(test)]
fn should_fail_hstring_duplicate_for_test() -> bool {
    FAIL_HSTRING_DUPLICATE_AFTER.with(|cell| match cell.get() {
        Some(0) => {
            cell.set(None);
            true
        }
        Some(remaining) => {
            cell.set(Some(remaining - 1));
            false
        }
        None => false,
    })
}

unsafe fn duplicate_hstring_checked(raw: *mut c_void) -> std::result::Result<*mut c_void, HRESULT> {
    if raw.is_null() {
        return Ok(std::ptr::null_mut());
    }
    #[cfg(test)]
    if should_fail_hstring_duplicate_for_test() {
        return Err(E_OUTOFMEMORY);
    }
    let mut duplicated = std::ptr::null_mut();
    let hr = WindowsDuplicateString(raw, &mut duplicated);
    if hr.is_err() {
        return Err(hr);
    }
    Ok(duplicated)
}

unsafe fn delete_hstring_raw(raw: *mut c_void) {
    if !raw.is_null() {
        let _ = WindowsDeleteString(raw);
    }
}

// ======================================================================
// Target ABI classification
// ======================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CollectionTarget {
    X86,
    X64,
    Arm64,
    Unsupported,
}

impl CollectionTarget {
    pub(crate) fn current() -> Self {
        match std::env::consts::ARCH {
            "x86" => Self::X86,
            "x86_64" => Self::X64,
            "aarch64" => Self::Arm64,
            _ => Self::Unsupported,
        }
    }

    pub(crate) fn word_size(self) -> usize {
        match self {
            Self::X86 => 4,
            Self::X64 | Self::Arm64 => 8,
            Self::Unsupported => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArgumentAbi {
    DirectWord,
    IndirectPointer,
    MultipleWords,
    FloatingAggregate,
    Unsupported,
}

// Windows ARM64 classifies HFAs before applying the >16-byte indirect rule.
fn aggregate_abi(target: CollectionTarget, size: usize, hfa: bool) -> ArgumentAbi {
    if size == 0 {
        return ArgumentAbi::Unsupported;
    }
    match target {
        CollectionTarget::X86 if size <= 4 => ArgumentAbi::DirectWord,
        CollectionTarget::X86 => ArgumentAbi::MultipleWords,
        CollectionTarget::X64 if matches!(size, 1 | 2 | 4 | 8) => ArgumentAbi::DirectWord,
        CollectionTarget::X64 => ArgumentAbi::IndirectPointer,
        CollectionTarget::Arm64 if hfa => ArgumentAbi::FloatingAggregate,
        CollectionTarget::Arm64 if size <= 8 => ArgumentAbi::DirectWord,
        CollectionTarget::Arm64 if size <= 16 => ArgumentAbi::MultipleWords,
        CollectionTarget::Arm64 => ArgumentAbi::IndirectPointer,
        CollectionTarget::Unsupported => ArgumentAbi::Unsupported,
    }
}

// ======================================================================
// Layer 1: ElementSpec (metadata-compiled, holds no Arc<MetadataTable>)
// ======================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WordKind {
    Value,
    HString,
    Object,
    RawObject,
    EmptyOnly,
}

#[derive(Clone, Debug)]
pub(crate) struct LibffiElementAbi {
    pub(crate) callback_abi: CallbackAbiType,
    pub(crate) libffi_type: Type,
}

// Safety: `libffi::middle::Type` graphs are immutable after construction.
unsafe impl Send for LibffiElementAbi {}
unsafe impl Sync for LibffiElementAbi {}

impl LibffiElementAbi {
    pub(crate) fn as_callback_pair(&self) -> (CallbackAbiType, Type) {
        (self.callback_abi.clone(), self.libffi_type.clone())
    }
}

#[derive(Clone, Debug)]
pub(crate) enum ElementAbi {
    WordFastPath(WordKind),
    LibffiByValue(Arc<LibffiElementAbi>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnedFieldKind {
    HString,
    ComPointer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OwnedFieldOp {
    pub(crate) offset: usize,
    pub(crate) kind: OwnedFieldKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EqFieldKind {
    U8,
    U16,
    U32,
    U64,
    F32,
    F64,
    Guid,
    HString,
    ComPointer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EqFieldOp {
    pub(crate) offset: usize,
    pub(crate) kind: EqFieldKind,
}

impl EqFieldOp {
    #[inline]
    fn byte_len(self) -> usize {
        match self.kind {
            EqFieldKind::U8 => 1,
            EqFieldKind::U16 => 2,
            EqFieldKind::U32 | EqFieldKind::F32 => 4,
            EqFieldKind::U64 | EqFieldKind::F64 => 8,
            EqFieldKind::Guid => 16,
            EqFieldKind::HString | EqFieldKind::ComPointer => size_of::<*mut c_void>(),
        }
    }

    #[inline]
    unsafe fn read_ptr<const N: usize>(&self, ptr: *const u8) -> [u8; N] {
        ptr.add(self.offset).cast::<[u8; N]>().read_unaligned()
    }

    unsafe fn equal_non_com_ptr(&self, left: *const u8, right: *const u8) -> bool {
        match self.kind {
            EqFieldKind::U8 => left.add(self.offset).read() == right.add(self.offset).read(),
            EqFieldKind::U16 => {
                u16::from_ne_bytes(self.read_ptr(left)) == u16::from_ne_bytes(self.read_ptr(right))
            }
            EqFieldKind::U32 => {
                u32::from_ne_bytes(self.read_ptr(left)) == u32::from_ne_bytes(self.read_ptr(right))
            }
            EqFieldKind::U64 => {
                u64::from_ne_bytes(self.read_ptr(left)) == u64::from_ne_bytes(self.read_ptr(right))
            }
            EqFieldKind::F32 => {
                f32::from_ne_bytes(self.read_ptr(left)) == f32::from_ne_bytes(self.read_ptr(right))
            }
            EqFieldKind::F64 => {
                f64::from_ne_bytes(self.read_ptr(left)) == f64::from_ne_bytes(self.read_ptr(right))
            }
            EqFieldKind::Guid => self.read_ptr::<16>(left) == self.read_ptr::<16>(right),
            EqFieldKind::HString => {
                let left_raw = left.add(self.offset).cast::<*mut c_void>().read_unaligned();
                let right_raw = right
                    .add(self.offset)
                    .cast::<*mut c_void>()
                    .read_unaligned();
                if left_raw == right_raw {
                    return true;
                }
                let left_h: &HSTRING = &*(&left_raw as *const *mut c_void as *const HSTRING);
                let right_h: &HSTRING = &*(&right_raw as *const *mut c_void as *const HSTRING);
                left_h == right_h
            }
            EqFieldKind::ComPointer => {
                unreachable!("equal_non_com_ptr called on EqFieldKind::ComPointer")
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct IReferenceValueSpec {
    pub(crate) ireference_iid: GUID,
    pub(crate) inner_spec: Arc<ElementSpec>,
}

#[derive(Clone, Debug)]
pub(crate) struct ComEqFieldSpec {
    pub(crate) offset: usize,
    pub(crate) ireference: Option<Arc<IReferenceValueSpec>>,
}

/// Immutable, metadata-compiled descriptor for one collection element type.
///
/// Holds no `Arc<MetadataTable>`, allowing collections, snapshots, and iterators
/// to outlive the `MetadataTable` that produced them.
#[derive(Clone, Debug)]
pub(crate) struct ElementSpec {
    layout: Layout,
    abi: ElementAbi,
    owned_fields: Arc<[OwnedFieldOp]>,
    eq_fields: Arc<[EqFieldOp]>,
    com_eq_fields: Arc<[ComEqFieldSpec]>,
}

impl ElementSpec {
    pub(crate) fn layout(&self) -> Layout {
        self.layout
    }

    pub(crate) fn element_size(&self) -> usize {
        self.layout.size()
    }

    pub(crate) fn is_libffi(&self) -> bool {
        matches!(self.abi, ElementAbi::LibffiByValue(_))
    }

    pub(crate) fn libffi_abi(&self) -> Option<&LibffiElementAbi> {
        match &self.abi {
            ElementAbi::LibffiByValue(abi) => Some(abi),
            ElementAbi::WordFastPath(_) => None,
        }
    }

    pub(crate) fn word_kind(&self) -> Option<WordKind> {
        match self.abi {
            ElementAbi::WordFastPath(kind) => Some(kind),
            ElementAbi::LibffiByValue(_) => None,
        }
    }

    pub(crate) fn is_hstring(&self) -> bool {
        self.word_kind() == Some(WordKind::HString)
    }

    pub(crate) fn is_object(&self) -> bool {
        matches!(
            self.word_kind(),
            Some(WordKind::Object | WordKind::RawObject)
        )
    }

    pub(crate) fn is_empty_only(&self) -> bool {
        self.word_kind() == Some(WordKind::EmptyOnly)
    }

    pub(crate) fn is_pod(&self) -> bool {
        self.owned_fields.is_empty()
    }

    pub(crate) fn contains_com_references(&self) -> bool {
        self.is_object()
            || self
                .owned_fields
                .iter()
                .any(|op| op.kind == OwnedFieldKind::ComPointer)
    }

    /// Number of COM equality slots per element (`0` for scalars, `HSTRING`,
    /// POD structs, `HSTRING`-only structs, and metadata-free `RawObject`;
    /// `1` for checked `WordKind::Object`; `N` for structs with `N`
    /// `EqFieldKind::ComPointer` fields).
    #[inline]
    pub(crate) fn com_eq_field_count(&self) -> usize {
        self.com_eq_fields.len()
    }

    /// Descriptor for metadata-free `unsafe create_vector` and `unsafe create_map`.
    /// Compares COM pointers strictly by raw pointer identity without `QueryInterface`.
    pub(crate) fn raw_object() -> Self {
        Self {
            layout: Layout::new::<*mut c_void>(),
            abi: ElementAbi::WordFastPath(WordKind::RawObject),
            owned_fields: Arc::from([]),
            eq_fields: Arc::from([]),
            com_eq_fields: Arc::from([]),
        }
    }

    /// Descriptor for metadata-free `unsafe create_value_vector`.
    /// Preserves the exact documented size/empty limits and packed-byte equality.
    pub(crate) fn raw_value(size: usize, empty: bool) -> Self {
        assert!(
            size > 0,
            "create_value_vector: element size must be nonzero"
        );
        let target = CollectionTarget::current();
        let kind = match aggregate_abi(target, size, false) {
            ArgumentAbi::DirectWord => WordKind::Value,
            ArgumentAbi::IndirectPointer if empty && size > target.word_size() => {
                WordKind::EmptyOnly
            }
            _ => panic!("create_value_vector: element size has no supported collection ABI"),
        };
        Self {
            layout: Layout::from_size_align(size, 1).expect("valid raw value size"),
            abi: ElementAbi::WordFastPath(kind),
            owned_fields: Arc::from([]),
            eq_fields: Arc::from([]),
            com_eq_fields: Arc::from([]),
        }
    }

    /// Read a single-word ABI element from `src` without ever reading
    /// uninitialized struct padding bytes.
    ///
    /// For pointer-sized `HString`/`Object`/`RawObject` words, reads via
    /// `*mut c_void` to preserve pointer provenance. For `WordFastPath` structs
    /// (`!self.eq_fields.is_empty()`), copies only initialized field ranges
    /// into a zeroed `[u8; size_of::<usize>()]` so padding and high bytes are
    /// always initialized `0u8`.
    pub(crate) unsafe fn read_word_from_abi(&self, src: *const u8) -> usize {
        debug_assert!(!self.is_libffi());
        let size = self.layout.size();
        debug_assert!(size <= size_of::<usize>());
        if matches!(
            self.word_kind(),
            Some(WordKind::HString | WordKind::Object | WordKind::RawObject)
        ) {
            return src.cast::<*mut c_void>().read_unaligned() as usize;
        }
        let mut bytes = [0u8; size_of::<usize>()];
        if self.eq_fields.is_empty() {
            std::ptr::copy_nonoverlapping(src, bytes.as_mut_ptr(), size);
        } else {
            for field in self.eq_fields.iter() {
                let len = field.byte_len();
                debug_assert!(field.offset + len <= size);
                std::ptr::copy_nonoverlapping(
                    src.add(field.offset),
                    bytes.as_mut_ptr().add(field.offset),
                    len,
                );
            }
        }
        usize::from_ne_bytes(bytes)
    }

    pub(crate) unsafe fn borrow_from_libffi(&self, ptr: *const c_void) -> BorrowedItem {
        if self.is_libffi() {
            BorrowedItem::Bytes(ptr.cast::<u8>())
        } else {
            BorrowedItem::Word(self.read_word_from_abi(ptr.cast::<u8>()))
        }
    }

    /// Copy `count` contiguous native slots from `src` to `dst`, duplicating
    /// all HSTRING fields across all slots before AddRef'ing any COM fields.
    /// On failure, rolls back all duplicated HSTRINGs and zeroes `dst` without
    /// ever invoking COM `AddRef` or `Release`.
    pub(crate) unsafe fn clone_abi_slice(
        &self,
        src: *const u8,
        dst: *mut u8,
        count: usize,
    ) -> std::result::Result<(), HRESULT> {
        if count == 0 {
            return Ok(());
        }
        let stride = self.layout.size();
        let total_bytes = count.checked_mul(stride).ok_or(E_OUTOFMEMORY)?;
        std::ptr::copy_nonoverlapping(src, dst, total_bytes);
        if self.owned_fields.is_empty() {
            return Ok(());
        }
        // Phase 1: duplicate all HSTRING fields across all `count` slots first.
        // If any duplication fails, roll back only HSTRINGs (WindowsDeleteString
        // never invokes user COM Release) and zero `dst`.
        for slot_idx in 0..count {
            let slot_base = dst.add(slot_idx * stride);
            for (op_idx, op) in self.owned_fields.iter().enumerate() {
                if op.kind != OwnedFieldKind::HString {
                    continue;
                }
                let field = slot_base.add(op.offset).cast::<*mut c_void>();
                let raw = field.read_unaligned();
                if raw.is_null() {
                    continue;
                }
                match duplicate_hstring_checked(raw) {
                    Ok(duplicated) => field.write_unaligned(duplicated),
                    Err(hr) => {
                        for prev in self.owned_fields[..op_idx].iter().rev() {
                            if prev.kind == OwnedFieldKind::HString {
                                self.release_owned_field(slot_base.add(prev.offset), prev.kind);
                            }
                        }
                        for prev_slot in (0..slot_idx).rev() {
                            let prev_base = dst.add(prev_slot * stride);
                            for prev in self.owned_fields.iter().rev() {
                                if prev.kind == OwnedFieldKind::HString {
                                    self.release_owned_field(prev_base.add(prev.offset), prev.kind);
                                }
                            }
                        }
                        std::ptr::write_bytes(dst, 0, total_bytes);
                        return Err(hr);
                    }
                }
            }
        }
        // Phase 2: all fallible HSTRING duplications succeeded; AddRef COM fields.
        for slot_idx in 0..count {
            let slot_base = dst.add(slot_idx * stride);
            for op in self.owned_fields.iter() {
                if op.kind != OwnedFieldKind::ComPointer {
                    continue;
                }
                let field = slot_base.add(op.offset).cast::<*mut c_void>();
                let raw = field.read_unaligned();
                if let Some(borrowed) = IUnknown::from_raw_borrowed(&raw) {
                    let cloned = borrowed.clone();
                    field.write_unaligned(cloned.into_raw());
                }
            }
        }
        Ok(())
    }

    pub(crate) unsafe fn clone_abi_to_slot(
        &self,
        src: *const u8,
        dst: *mut u8,
    ) -> std::result::Result<(), HRESULT> {
        self.clone_abi_slice(src, dst, 1)
    }

    pub(crate) unsafe fn release_slot(&self, slot: *const u8) {
        for op in self.owned_fields.iter().rev() {
            self.release_owned_field(slot.add(op.offset), op.kind);
        }
    }

    unsafe fn release_owned_field(&self, field_ptr: *const u8, kind: OwnedFieldKind) {
        let raw = field_ptr.cast::<*mut c_void>().read_unaligned();
        if raw.is_null() {
            return;
        }
        match kind {
            OwnedFieldKind::HString => delete_hstring_raw(raw),
            OwnedFieldKind::ComPointer => {
                drop(IUnknown::from_raw(raw));
            }
        }
    }

    /// Returns `true` only for key types with a value-consistent hash function.
    ///
    /// `WordKind::Object` and `EqFieldKind::ComPointer` MUST return `false`:
    /// two distinct raw pointers can compare equal via canonical COM `IUnknown`
    /// identity or boxed `IPropertyValue` string equivalence, so raw-pointer
    /// hashing would break `MapKeyIndex` / linear-scan consistency.
    pub(crate) fn supports_map_hash_index(&self) -> bool {
        if self.eq_fields.is_empty() {
            matches!(self.word_kind(), Some(WordKind::HString | WordKind::Value))
        } else {
            self.eq_fields.len() == 1
                && matches!(
                    self.eq_fields[0].kind,
                    EqFieldKind::U8
                        | EqFieldKind::U16
                        | EqFieldKind::U32
                        | EqFieldKind::U64
                        | EqFieldKind::F32
                        | EqFieldKind::F64
                        | EqFieldKind::Guid
                )
        }
    }

    unsafe fn hash_single_eq_field<H: std::hash::Hasher>(
        field: EqFieldOp,
        ptr: *const u8,
        hasher: &mut H,
    ) -> bool {
        use std::hash::Hash;
        match field.kind {
            EqFieldKind::U8 => ptr.add(field.offset).read().hash(hasher),
            EqFieldKind::U16 => u16::from_ne_bytes(field.read_ptr(ptr)).hash(hasher),
            EqFieldKind::U32 => u32::from_ne_bytes(field.read_ptr(ptr)).hash(hasher),
            EqFieldKind::U64 => u64::from_ne_bytes(field.read_ptr(ptr)).hash(hasher),
            EqFieldKind::F32 => {
                let value = f32::from_ne_bytes(field.read_ptr(ptr));
                if value.is_nan() {
                    return false;
                }
                let canonical = if value == 0.0 { 0u32 } else { value.to_bits() };
                canonical.hash(hasher);
            }
            EqFieldKind::F64 => {
                let value = f64::from_ne_bytes(field.read_ptr(ptr));
                if value.is_nan() {
                    return false;
                }
                let canonical = if value == 0.0 { 0u64 } else { value.to_bits() };
                canonical.hash(hasher);
            }
            EqFieldKind::Guid => field.read_ptr::<16>(ptr).as_slice().hash(hasher),
            EqFieldKind::HString | EqFieldKind::ComPointer => return false,
        }
        true
    }

    pub(crate) unsafe fn hash_word(
        &self,
        word: usize,
        state: &std::collections::hash_map::RandomState,
    ) -> Option<u64> {
        use std::hash::{BuildHasher, Hash, Hasher};
        let mut hasher = state.build_hasher();
        if !self.eq_fields.is_empty() {
            debug_assert_eq!(self.eq_fields.len(), 1);
            let bytes = word.to_ne_bytes();
            if !Self::hash_single_eq_field(self.eq_fields[0], bytes.as_ptr(), &mut hasher) {
                return None;
            }
            return Some(hasher.finish());
        }
        match self.word_kind() {
            Some(WordKind::HString) => {
                if word == 0 {
                    (&[] as &[u16]).hash(&mut hasher);
                } else {
                    let ptr = word as *mut c_void;
                    let hstr: &HSTRING = &*(&ptr as *const *mut c_void as *const HSTRING);
                    let wide: &[u16] = hstr;
                    wide.hash(&mut hasher);
                }
                Some(hasher.finish())
            }
            Some(WordKind::Value) => {
                normalize_value_word(word, self.layout.size()).hash(&mut hasher);
                Some(hasher.finish())
            }
            _ => None,
        }
    }

    pub(crate) unsafe fn hash_bytes(
        &self,
        ptr: *const u8,
        state: &std::collections::hash_map::RandomState,
    ) -> Option<u64> {
        use std::hash::{BuildHasher, Hasher};
        debug_assert!(!ptr.is_null());
        debug_assert_eq!(self.eq_fields.len(), 1);
        let mut hasher = state.build_hasher();
        if !Self::hash_single_eq_field(self.eq_fields[0], ptr, &mut hasher) {
            return None;
        }
        Some(hasher.finish())
    }

    pub(crate) unsafe fn words_equal(&self, left: usize, right: usize) -> bool {
        if !self.eq_fields.is_empty() {
            let left_bytes = left.to_ne_bytes();
            let right_bytes = right.to_ne_bytes();
            return self
                .eq_fields
                .iter()
                .all(|field| field.equal_non_com_ptr(left_bytes.as_ptr(), right_bytes.as_ptr()));
        }
        match self.word_kind() {
            Some(WordKind::HString) => {
                if left == 0 || right == 0 {
                    return left == right;
                }
                let left_ptr = left as *mut c_void;
                let right_ptr = right as *mut c_void;
                let left: &HSTRING = &*(&left_ptr as *const *mut c_void as *const HSTRING);
                let right: &HSTRING = &*(&right_ptr as *const *mut c_void as *const HSTRING);
                left == right
            }
            Some(WordKind::Value | WordKind::EmptyOnly) => {
                normalize_value_word(left, self.layout.size())
                    == normalize_value_word(right, self.layout.size())
            }
            Some(WordKind::Object) => {
                let ireference = self
                    .com_eq_fields
                    .first()
                    .and_then(|field| field.ireference.as_deref());
                com_objects_equal_with_spec(left as *mut c_void, right as *mut c_void, ireference)
            }
            Some(WordKind::RawObject) => left == right,
            None => unreachable!("words_equal called on LibffiByValue spec"),
        }
    }

    pub(crate) unsafe fn bytes_equal(&self, left: *const u8, right: *const u8) -> bool {
        debug_assert!(!left.is_null());
        debug_assert!(!right.is_null());
        debug_assert!(!self.eq_fields.is_empty());
        let mut com_idx = 0usize;
        for field in self.eq_fields.iter() {
            let matched = if field.kind == EqFieldKind::ComPointer {
                let left_raw = left
                    .add(field.offset)
                    .cast::<*mut c_void>()
                    .read_unaligned();
                let right_raw = right
                    .add(field.offset)
                    .cast::<*mut c_void>()
                    .read_unaligned();
                let ireference = self.com_eq_fields[com_idx].ireference.as_deref();
                com_idx += 1;
                com_objects_equal_with_spec(left_raw, right_raw, ireference)
            } else {
                field.equal_non_com_ptr(left, right)
            };
            if !matched {
                return false;
            }
        }
        true
    }

    /// Pure in-memory struct comparison using pre-resolved `ComObjectIdentity`
    /// entries (zero COM vtable calls, safe while holding a collection mutex).
    unsafe fn bytes_equal_with_identities(
        &self,
        left: *const u8,
        left_ids: &[ComObjectIdentity],
        right: *const u8,
        right_ids: &[ComObjectIdentity],
    ) -> bool {
        debug_assert!(!left.is_null());
        debug_assert!(!right.is_null());
        debug_assert_eq!(left_ids.len(), self.com_eq_fields.len());
        debug_assert_eq!(right_ids.len(), self.com_eq_fields.len());
        let mut com_idx = 0usize;
        for field in self.eq_fields.iter() {
            let matched = if field.kind == EqFieldKind::ComPointer {
                let eq = left_ids[com_idx].equal(&right_ids[com_idx]);
                com_idx += 1;
                eq
            } else {
                field.equal_non_com_ptr(left, right)
            };
            if !matched {
                return false;
            }
        }
        true
    }

    /// Pure in-memory struct comparison using pre-resolved `&ComObjectIdentity`
    /// references (zero COM vtable calls, safe while holding a collection mutex).
    unsafe fn bytes_equal_with_identity_refs(
        &self,
        left: *const u8,
        left_ids: &[ComObjectIdentity],
        right: *const u8,
        right_ids: &[&ComObjectIdentity],
    ) -> bool {
        debug_assert!(!left.is_null());
        debug_assert!(!right.is_null());
        debug_assert_eq!(left_ids.len(), self.com_eq_fields.len());
        debug_assert_eq!(right_ids.len(), self.com_eq_fields.len());
        let mut com_idx = 0usize;
        for field in self.eq_fields.iter() {
            let matched = if field.kind == EqFieldKind::ComPointer {
                let eq = left_ids[com_idx].equal(right_ids[com_idx]);
                com_idx += 1;
                eq
            } else {
                field.equal_non_com_ptr(left, right)
            };
            if !matched {
                return false;
            }
        }
        true
    }

    pub(crate) unsafe fn write_word_out(
        &self,
        raw: usize,
        dst: *mut u8,
    ) -> std::result::Result<(), HRESULT> {
        match self.word_kind() {
            Some(WordKind::HString) => match duplicate_hstring_checked(raw as *mut c_void) {
                Ok(duplicated) => {
                    dst.cast::<*mut c_void>().write_unaligned(duplicated);
                    Ok(())
                }
                Err(hr) => {
                    dst.cast::<*mut c_void>()
                        .write_unaligned(std::ptr::null_mut());
                    Err(hr)
                }
            },
            Some(WordKind::Object | WordKind::RawObject) => match com_usize_addref_out(raw) {
                Ok(ptr) => {
                    dst.cast::<*mut c_void>().write_unaligned(ptr);
                    Ok(())
                }
                Err(hr) => {
                    dst.cast::<*mut c_void>()
                        .write_unaligned(std::ptr::null_mut());
                    Err(hr)
                }
            },
            Some(WordKind::Value) => {
                std::ptr::copy_nonoverlapping(
                    (&raw as *const usize).cast::<u8>(),
                    dst,
                    self.layout.size(),
                );
                Ok(())
            }
            Some(WordKind::EmptyOnly) | None => {
                unreachable!("write_word_out called on non-word storage");
            }
        }
    }

    pub(crate) unsafe fn clone_word(&self, raw: usize) -> std::result::Result<usize, HRESULT> {
        match self.word_kind() {
            Some(WordKind::HString) => {
                duplicate_hstring_checked(raw as *mut c_void).map(|ptr| ptr as usize)
            }
            Some(WordKind::Object | WordKind::RawObject) => com_to_usize(raw as *mut c_void),
            Some(WordKind::Value | WordKind::EmptyOnly) => Ok(raw),
            None => unreachable!("clone_word called on LibffiByValue spec"),
        }
    }

    pub(crate) unsafe fn store_abi_word(&self, raw: usize) -> std::result::Result<usize, HRESULT> {
        match self.word_kind() {
            Some(WordKind::HString) => {
                duplicate_hstring_checked(raw as *mut c_void).map(|ptr| ptr as usize)
            }
            Some(WordKind::Object | WordKind::RawObject) => com_to_usize(raw as *mut c_void),
            Some(WordKind::Value) => {
                if self.eq_fields.is_empty() {
                    Ok(normalize_value_word(raw, self.layout.size()))
                } else {
                    let bytes = raw.to_ne_bytes();
                    Ok(self.read_word_from_abi(bytes.as_ptr()))
                }
            }
            Some(WordKind::EmptyOnly) | None => {
                unreachable!("store_abi_word called on non-word storage");
            }
        }
    }

    pub(crate) unsafe fn release_word(&self, raw: usize) {
        match self.word_kind() {
            Some(WordKind::HString) => delete_hstring_raw(raw as *mut c_void),
            Some(WordKind::Object | WordKind::RawObject) => com_usize_release(raw),
            Some(WordKind::Value | WordKind::EmptyOnly) => {}
            None => unreachable!("release_word called on LibffiByValue spec"),
        }
    }
}

pub(crate) fn vec_with_capacity<T>(cap: usize) -> std::result::Result<Vec<T>, HRESULT> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(cap).map_err(|_| E_OUTOFMEMORY)?;
    Ok(vec)
}

fn normalize_value_word(value: usize, elem_size: usize) -> usize {
    if elem_size == 0 || elem_size >= size_of::<usize>() {
        value
    } else {
        value & ((1usize << (elem_size * 8)) - 1)
    }
}

// ======================================================================
// Metadata compilation -> ElementPlan
// ======================================================================

#[derive(Clone, Copy)]
struct StructLayout {
    size: usize,
    align: usize,
    homogeneous: Option<(TypeKind, usize)>,
    has_owned_fields: bool,
}

fn struct_layout(typ: &TypeHandle, depth: usize) -> Result<StructLayout> {
    let unsupported = || Error::UnsupportedCollectionElement(typ.kind());
    if depth > 64 {
        return Err(unsupported());
    }
    if let Some(size) = typ.kind().primitive_size() {
        let align = typ.align_of();
        if align == 0 || !align.is_power_of_two() || size % align != 0 {
            return Err(unsupported());
        }
        return Ok(StructLayout {
            size,
            align,
            homogeneous: match typ.kind() {
                TypeKind::F32 | TypeKind::F64 => Some((typ.kind(), 1)),
                _ => None,
            },
            has_owned_fields: false,
        });
    }
    if typ.kind() == TypeKind::HString {
        return Ok(StructLayout {
            size: size_of::<*mut c_void>(),
            align: align_of::<*mut c_void>(),
            homogeneous: None,
            has_owned_fields: true,
        });
    }
    if typ.kind().is_com_pointer() {
        if typ.kind() != TypeKind::Object
            && typ
                .table()
                .try_iid_kind_pure(typ.kind())
                .is_none_or(|iid| iid == windows_core::GUID::zeroed())
        {
            return Err(unsupported());
        }
        return Ok(StructLayout {
            size: size_of::<*mut c_void>(),
            align: align_of::<*mut c_void>(),
            homogeneous: None,
            has_owned_fields: true,
        });
    }
    if !matches!(typ.kind(), TypeKind::Struct(_)) || typ.field_count() == 0 {
        return Err(unsupported());
    }
    let mut end = 0usize;
    let mut align = 1usize;
    let mut homogeneous = None;
    let mut has_owned_fields = false;
    for index in 0..typ.field_count() {
        let field = struct_layout(&typ.field_type(index), depth + 1)?;
        let offset = end
            .checked_next_multiple_of(field.align)
            .ok_or_else(unsupported)?;
        if typ.field_offset(index) != offset {
            return Err(unsupported());
        }
        end = offset.checked_add(field.size).ok_or_else(unsupported)?;
        align = align.max(field.align);
        has_owned_fields |= field.has_owned_fields;
        homogeneous = if index == 0 {
            field.homogeneous
        } else {
            match (homogeneous, field.homogeneous) {
                (Some((left, count)), Some((right, added))) if left == right => {
                    Some((left, count.saturating_add(added)))
                }
                _ => None,
            }
        };
    }
    let size = end
        .checked_next_multiple_of(align)
        .ok_or_else(unsupported)?;
    if size == 0 || size != typ.size_of() || align != typ.align_of() {
        return Err(unsupported());
    }
    let homogeneous =
        (!has_owned_fields)
            .then_some(homogeneous)
            .flatten()
            .filter(|(kind, count)| {
                (1..=4).contains(count)
                    && kind
                        .primitive_size()
                        .and_then(|width| width.checked_mul(*count))
                        == Some(size)
            });
    Ok(StructLayout {
        size,
        align,
        homogeneous,
        has_owned_fields,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ComFieldValidation {
    offset: usize,
    expected_iid: GUID,
}

fn ireference_inner_type(typ: &TypeHandle) -> Option<(GUID, TypeHandle)> {
    let TypeKind::Parameterized(idx) = typ.kind() else {
        return None;
    };
    let (generic_def, args) = typ.table().get_parameterized(idx);
    let piid = match generic_def {
        TypeKind::Generic { piid, arity } if arity == 1 && args.len() == 1 => piid,
        TypeKind::Interface(iid) if args.len() == 1 => iid,
        _ => return None,
    };
    if piid != crate::metadata_table::IREFERENCE {
        return None;
    }
    let iid = typ
        .table()
        .try_iid_kind_pure(typ.kind())
        .filter(|iid| *iid != GUID::zeroed())?;
    let inner = typ.table().make(args[0]);
    Some((iid, inner))
}

fn compile_ireference_spec(
    typ: &TypeHandle,
    target: CollectionTarget,
    depth: usize,
) -> Result<Option<Arc<IReferenceValueSpec>>> {
    let Some((ireference_iid, inner)) = ireference_inner_type(typ) else {
        return Ok(None);
    };
    if depth >= 64 {
        return Err(Error::UnsupportedCollectionElement(typ.kind()));
    }
    let inner_plan = ElementPlan::for_target_with_depth(&inner, target, depth + 1)?;
    Ok(Some(Arc::new(IReferenceValueSpec {
        ireference_iid,
        inner_spec: Arc::new(inner_plan.spec),
    })))
}

#[allow(clippy::too_many_arguments)]
fn collect_struct_ops(
    typ: &TypeHandle,
    target: CollectionTarget,
    offset: usize,
    size: usize,
    depth: usize,
    eq_fields: &mut Vec<EqFieldOp>,
    owned_fields: &mut Vec<OwnedFieldOp>,
    com_validations: &mut Vec<ComFieldValidation>,
    com_eq_fields: &mut Vec<ComEqFieldSpec>,
) -> Result<()> {
    let unsupported = || Error::UnsupportedCollectionElement(typ.kind());
    if depth > 64
        || offset
            .checked_add(typ.size_of())
            .is_none_or(|end| end > size)
    {
        return Err(unsupported());
    }
    let kind = match typ.kind() {
        TypeKind::Struct(_) => {
            if typ.field_count() == 0 {
                return Err(unsupported());
            }
            for index in 0..typ.field_count() {
                let field_offset = offset
                    .checked_add(typ.field_offset(index))
                    .ok_or_else(unsupported)?;
                collect_struct_ops(
                    &typ.field_type(index),
                    target,
                    field_offset,
                    size,
                    depth + 1,
                    eq_fields,
                    owned_fields,
                    com_validations,
                    com_eq_fields,
                )?;
            }
            return Ok(());
        }
        TypeKind::Bool | TypeKind::I8 | TypeKind::U8 => EqFieldKind::U8,
        TypeKind::I16 | TypeKind::U16 | TypeKind::Char16 => EqFieldKind::U16,
        TypeKind::I32 | TypeKind::U32 | TypeKind::Enum(_) | TypeKind::HResult => EqFieldKind::U32,
        TypeKind::I64 | TypeKind::U64 => EqFieldKind::U64,
        TypeKind::F32 => EqFieldKind::F32,
        TypeKind::F64 => EqFieldKind::F64,
        TypeKind::Guid => EqFieldKind::Guid,
        TypeKind::HString => {
            owned_fields.push(OwnedFieldOp {
                offset,
                kind: OwnedFieldKind::HString,
            });
            EqFieldKind::HString
        }
        kind if kind.is_com_pointer() => {
            let expected_iid = if kind == TypeKind::Object {
                windows_core::IInspectable::IID
            } else {
                typ.table()
                    .try_iid_kind_pure(kind)
                    .filter(|iid| *iid != GUID::zeroed())
                    .ok_or_else(unsupported)?
            };
            let ireference = compile_ireference_spec(typ, target, depth)?;
            owned_fields.push(OwnedFieldOp {
                offset,
                kind: OwnedFieldKind::ComPointer,
            });
            com_validations.push(ComFieldValidation {
                offset,
                expected_iid,
            });
            com_eq_fields.push(ComEqFieldSpec { offset, ireference });
            EqFieldKind::ComPointer
        }
        _ => return Err(unsupported()),
    };
    if eq_fields.len() >= size {
        return Err(unsupported());
    }
    eq_fields.push(EqFieldOp { offset, kind });
    Ok(())
}

fn build_libffi_abi(typ: &TypeHandle, closed_signature: String, size: usize) -> LibffiElementAbi {
    let callback_abi = match typ.underlying_kind() {
        TypeKind::I8 => CallbackAbiType::I8,
        TypeKind::Bool | TypeKind::U8 => CallbackAbiType::U8,
        TypeKind::I16 => CallbackAbiType::I16,
        TypeKind::U16 | TypeKind::Char16 => CallbackAbiType::U16,
        TypeKind::I32 | TypeKind::HResult => CallbackAbiType::I32,
        TypeKind::U32 => CallbackAbiType::U32,
        TypeKind::I64 => CallbackAbiType::I64,
        TypeKind::U64 => CallbackAbiType::U64,
        TypeKind::F32 => CallbackAbiType::F32,
        TypeKind::F64 => CallbackAbiType::F64,
        TypeKind::Guid => CallbackAbiType::Guid,
        TypeKind::Struct(_) => CallbackAbiType::NativeStruct(closed_signature, size),
        _ => CallbackAbiType::Pointer,
    };
    LibffiElementAbi {
        callback_abi,
        libffi_type: typ.libffi_type(),
    }
}

/// Construction-time planner that binds a `TypeHandle` to its compiled
/// `ElementSpec` and validates Rust/JS/Python `WinRTValue` inputs before
/// publication. Dropped as soon as collection construction finishes.
pub(crate) struct ElementPlan {
    typ: TypeHandle,
    spec: ElementSpec,
    arg_abi: LibffiElementAbi,
    com_validations: Vec<ComFieldValidation>,
}

impl ElementPlan {
    pub(crate) fn new(typ: &TypeHandle) -> Result<Self> {
        Self::for_target(typ, CollectionTarget::current())
    }

    pub(crate) fn for_target(typ: &TypeHandle, target: CollectionTarget) -> Result<Self> {
        Self::for_target_with_depth(typ, target, 0)
    }

    fn for_target_with_depth(
        typ: &TypeHandle,
        target: CollectionTarget,
        depth: usize,
    ) -> Result<Self> {
        let unsupported = || Error::UnsupportedCollectionElement(typ.kind());
        if target == CollectionTarget::Unsupported
            || depth > 64
            || !typ
                .table()
                .is_valid_closed_winrt_type_kind(typ.kind(), depth)
        {
            return Err(unsupported());
        }
        let closed_signature = typ
            .table()
            .try_closed_signature_string_kind(typ.kind())
            .map_err(|_| unsupported())?;

        let (
            layout,
            use_libffi,
            word_kind,
            eq_fields,
            owned_fields,
            com_validations,
            com_eq_fields,
        ) = match typ.kind() {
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
            | TypeKind::Enum(_)
            | TypeKind::HResult => {
                let size = typ.size_of();
                let align = typ.align_of();
                let layout = Layout::from_size_align(size, align).map_err(|_| unsupported())?;
                if size <= target.word_size() {
                    (
                        layout,
                        false,
                        Some(WordKind::Value),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                    )
                } else {
                    let eq = vec![EqFieldOp {
                        offset: 0,
                        kind: EqFieldKind::U64,
                    }];
                    (layout, true, None, eq, Vec::new(), Vec::new(), Vec::new())
                }
            }
            TypeKind::F32 => (
                Layout::new::<f32>(),
                true,
                None,
                vec![EqFieldOp {
                    offset: 0,
                    kind: EqFieldKind::F32,
                }],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            ),
            TypeKind::F64 => (
                Layout::new::<f64>(),
                true,
                None,
                vec![EqFieldOp {
                    offset: 0,
                    kind: EqFieldKind::F64,
                }],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            ),
            TypeKind::Guid => (
                Layout::new::<GUID>(),
                true,
                None,
                vec![EqFieldOp {
                    offset: 0,
                    kind: EqFieldKind::Guid,
                }],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            ),
            TypeKind::HString => (
                Layout::new::<*mut c_void>(),
                false,
                Some(WordKind::HString),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            ),
            kind if kind.is_com_pointer() => {
                if kind != TypeKind::Object
                    && typ
                        .table()
                        .try_iid_kind_pure(kind)
                        .is_none_or(|iid| iid == windows_core::GUID::zeroed())
                {
                    return Err(unsupported());
                }
                let ireference = compile_ireference_spec(typ, target, depth)?;
                (
                    Layout::new::<*mut c_void>(),
                    false,
                    Some(WordKind::Object),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    vec![ComEqFieldSpec {
                        offset: 0,
                        ireference,
                    }],
                )
            }
            TypeKind::Struct(_) => {
                let info = struct_layout(typ, depth).map_err(|_| unsupported())?;
                let layout =
                    Layout::from_size_align(info.size, info.align).map_err(|_| unsupported())?;
                let mut eq = Vec::new();
                let mut owned = Vec::new();
                let mut com_checks = Vec::new();
                let mut com_eq = Vec::new();
                collect_struct_ops(
                    typ,
                    target,
                    0,
                    info.size,
                    depth,
                    &mut eq,
                    &mut owned,
                    &mut com_checks,
                    &mut com_eq,
                )
                .map_err(|_| unsupported())?;
                let use_libffi = if !owned.is_empty() {
                    // All non-POD structs use LibffiByValue + AlignedElementBuffer.
                    true
                } else {
                    match aggregate_abi(target, info.size, info.homogeneous.is_some()) {
                        ArgumentAbi::DirectWord => false,
                        ArgumentAbi::IndirectPointer
                        | ArgumentAbi::MultipleWords
                        | ArgumentAbi::FloatingAggregate => true,
                        ArgumentAbi::Unsupported => return Err(unsupported()),
                    }
                };
                let word_kind = (!use_libffi).then_some(WordKind::Value);
                (layout, use_libffi, word_kind, eq, owned, com_checks, com_eq)
            }
            _ => return Err(unsupported()),
        };

        let arg_abi = build_libffi_abi(typ, closed_signature, layout.size());
        let abi = match (use_libffi, word_kind) {
            (false, Some(kind)) => ElementAbi::WordFastPath(kind),
            (true, _) => ElementAbi::LibffiByValue(Arc::new(arg_abi.clone())),
            (false, None) => return Err(unsupported()),
        };

        let spec = ElementSpec {
            layout,
            abi,
            owned_fields: Arc::from(owned_fields),
            eq_fields: Arc::from(eq_fields),
            com_eq_fields: Arc::from(com_eq_fields),
        };
        Ok(Self {
            typ: typ.clone(),
            spec,
            arg_abi,
            com_validations,
        })
    }

    pub(crate) fn spec(&self) -> &ElementSpec {
        &self.spec
    }

    pub(crate) fn arg_abi(&self) -> &LibffiElementAbi {
        &self.arg_abi
    }

    /// Validate a caller-supplied `WinRTValue` without allocating per-element
    /// heap storage.
    pub(crate) fn validate_input<'a>(&self, item: &'a WinRTValue) -> Result<ValidatedInput<'a>> {
        if self.spec.is_object() {
            if item.is_null_object() {
                return Ok(ValidatedInput::Object(None));
            }
            let coerced = crate::native_call::coerce_input_object(&self.typ, item)?;
            let effective = coerced.as_ref().unwrap_or(item);
            let WinRTValue::Object(object) = effective else {
                return Err(Error::InvalidCollectionValue(
                    "an object implementing the declared interface",
                ));
            };
            return Ok(ValidatedInput::Object(Some(object.as_unknown().clone())));
        }
        if self.spec.is_hstring() {
            let WinRTValue::HString(value) = item else {
                return Err(Error::InvalidCollectionValue("HSTRING"));
            };
            return Ok(ValidatedInput::HString(value.clone()));
        }

        let coerced = crate::native_call::coerce_scalar_input(&self.typ, item)?;
        let effective = coerced.as_ref().unwrap_or(item);

        if matches!(self.typ.kind(), TypeKind::Struct(_)) {
            let WinRTValue::Struct(data) = item else {
                return Err(Error::InvalidCollectionValue(
                    "the exact declared struct layout",
                ));
            };
            let actual = data.type_handle();
            if actual != &self.typ
                || actual.size_of() != self.spec.element_size()
                || actual.align_of() != self.spec.layout().align()
            {
                return Err(Error::InvalidCollectionValue(
                    "the exact declared struct layout",
                ));
            }
            if self.spec.is_libffi() {
                if self.com_validations.is_empty() {
                    return Ok(ValidatedInput::BorrowedStruct(data));
                }
                let has_non_null_com = self.com_validations.iter().any(|check| unsafe {
                    !data
                        .as_ptr()
                        .add(check.offset)
                        .cast::<*mut c_void>()
                        .read_unaligned()
                        .is_null()
                });
                if !has_non_null_com {
                    return Ok(ValidatedInput::BorrowedStruct(data));
                }
                let staged = self.stage_validated_com_struct(data)?;
                return Ok(ValidatedInput::OwnedStruct(staged));
            }
            return Ok(ValidatedInput::Word(unsafe {
                self.spec.read_word_from_abi(data.as_ptr())
            }));
        }

        if self.spec.is_libffi() {
            let mut bytes = [0u8; 16];
            let len = match (self.typ.kind(), effective) {
                (TypeKind::F32, WinRTValue::F32(value)) => {
                    bytes[..4].copy_from_slice(&value.to_ne_bytes());
                    4
                }
                (TypeKind::F64, WinRTValue::F64(value)) => {
                    bytes[..8].copy_from_slice(&value.to_ne_bytes());
                    8
                }
                (TypeKind::I64, WinRTValue::I64(value)) => {
                    bytes[..8].copy_from_slice(&value.to_ne_bytes());
                    8
                }
                (TypeKind::U64, WinRTValue::U64(value)) => {
                    bytes[..8].copy_from_slice(&value.to_ne_bytes());
                    8
                }
                (TypeKind::Guid, WinRTValue::Guid(value)) => {
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            std::ptr::from_ref(value).cast::<u8>(),
                            bytes.as_mut_ptr(),
                            16,
                        );
                    }
                    16
                }
                _ => {
                    return Err(Error::InvalidCollectionValue(
                        "the declared collection element type",
                    ));
                }
            };
            return Ok(ValidatedInput::InlineBytes { bytes, len });
        }

        let word = match effective {
            WinRTValue::Bool(value) => usize::from(*value),
            WinRTValue::I8(value) => *value as usize,
            WinRTValue::U8(value) => *value as usize,
            WinRTValue::I16(value) => *value as usize,
            WinRTValue::U16(value) => *value as usize,
            WinRTValue::I32(value) => *value as usize,
            WinRTValue::U32(value) => *value as usize,
            WinRTValue::I64(value) => *value as usize,
            WinRTValue::U64(value) => *value as usize,
            WinRTValue::Enum { value, .. } => *value as usize,
            WinRTValue::HResult(value) => value.0 as usize,
            _ => {
                return Err(Error::InvalidCollectionValue(
                    "the declared collection element type",
                ));
            }
        };
        Ok(ValidatedInput::Word(normalize_value_word(
            word,
            self.spec.element_size(),
        )))
    }

    fn stage_validated_com_struct(&self, data: &ValueTypeData) -> Result<AlignedElementBuffer> {
        let mut staged = AlignedElementBuffer::with_capacity(self.spec.clone(), 1)
            .map_err(|hr| Error::WindowsError(windows_core::Error::from_hresult(hr)))?;
        let size = self.spec.element_size();
        let dst = staged.ptr.as_ptr();
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), dst, size);
            for (index, op) in self.spec.owned_fields.iter().enumerate() {
                let slot = dst.add(op.offset).cast::<*mut c_void>();
                let raw = slot.read_unaligned();
                if raw.is_null() {
                    continue;
                }
                let step_result: std::result::Result<(), HRESULT> = match op.kind {
                    OwnedFieldKind::HString => match duplicate_hstring_checked(raw) {
                        Ok(duplicated) => {
                            slot.write_unaligned(duplicated);
                            Ok(())
                        }
                        Err(hr) => Err(hr),
                    },
                    OwnedFieldKind::ComPointer => {
                        let Some(expected_iid) = self
                            .com_validations
                            .iter()
                            .find(|check| check.offset == op.offset)
                            .map(|check| check.expected_iid)
                        else {
                            for prev in self.spec.owned_fields[..index].iter().rev() {
                                self.spec
                                    .release_owned_field(dst.add(prev.offset), prev.kind);
                            }
                            std::ptr::write_bytes(dst, 0, size);
                            return Err(Error::WindowsError(windows_core::Error::from_hresult(
                                E_UNEXPECTED,
                            )));
                        };
                        let Some(borrowed) = IUnknown::from_raw_borrowed(&raw) else {
                            continue;
                        };
                        let mut queried = std::ptr::null_mut();
                        let hr = borrowed.query(&expected_iid, &mut queried);
                        if hr.is_err() {
                            if !queried.is_null() {
                                drop(IUnknown::from_raw(queried));
                            }
                            Err(hr)
                        } else if queried.is_null() {
                            Err(E_POINTER)
                        } else {
                            slot.write_unaligned(queried);
                            Ok(())
                        }
                    }
                };
                if let Err(hr) = step_result {
                    for prev in self.spec.owned_fields[..index].iter().rev() {
                        self.spec
                            .release_owned_field(dst.add(prev.offset), prev.kind);
                    }
                    std::ptr::write_bytes(dst, 0, size);
                    return Err(Error::WindowsError(windows_core::Error::from_hresult(hr)));
                }
            }
        }
        staged.len = 1;
        Ok(staged)
    }
}

pub(crate) enum ValidatedInput<'a> {
    Word(usize),
    HString(HSTRING),
    Object(Option<IUnknown>),
    InlineBytes { bytes: [u8; 16], len: usize },
    BorrowedStruct(&'a ValueTypeData),
    OwnedStruct(AlignedElementBuffer),
}

impl ValidatedInput<'_> {
    pub(crate) fn as_borrowed(&self) -> BorrowedItem {
        match self {
            Self::Word(word) => BorrowedItem::Word(*word),
            Self::HString(value) => {
                BorrowedItem::Word(unsafe { std::mem::transmute_copy::<HSTRING, usize>(value) })
            }
            Self::Object(object) => {
                BorrowedItem::Word(object.as_ref().map_or(0, |obj| obj.as_raw() as usize))
            }
            Self::InlineBytes { bytes, .. } => BorrowedItem::Bytes(bytes.as_ptr()),
            Self::BorrowedStruct(data) => BorrowedItem::Bytes(data.as_ptr()),
            Self::OwnedStruct(buf) => BorrowedItem::Bytes(buf.ptr.as_ptr()),
        }
    }

    fn into_raw_word(self) -> usize {
        match self {
            Self::Word(word) => word,
            Self::HString(value) => {
                let raw: *mut c_void = unsafe { std::mem::transmute(value) };
                raw as usize
            }
            Self::Object(object) => object.map_or(0, |obj| obj.into_raw() as usize),
            Self::InlineBytes { .. } | Self::BorrowedStruct(_) | Self::OwnedStruct(_) => {
                unreachable!("into_raw_word called on byte-backed validated input")
            }
        }
    }

    fn as_byte_ptr(&self) -> *const u8 {
        match self {
            Self::InlineBytes { bytes, len } => {
                debug_assert!(*len > 0);
                bytes.as_ptr()
            }
            Self::BorrowedStruct(data) => data.as_ptr(),
            Self::OwnedStruct(buf) => buf.ptr.as_ptr(),
            Self::Word(_) | Self::HString(_) | Self::Object(_) => {
                unreachable!("as_byte_ptr called on word-backed validated input")
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum BorrowedItem {
    Word(usize),
    Bytes(*const u8),
}

impl BorrowedItem {
    #[inline]
    pub(crate) fn is_null_bytes(self) -> bool {
        matches!(self, Self::Bytes(ptr) if ptr.is_null())
    }
}

// ======================================================================
// Layer 2: Contiguous Aligned Storage (AlignedElementBuffer & ElementStorage)
// ======================================================================

/// Single contiguous `Layout`-aligned byte buffer storing `LibffiByValue` elements.
///
/// Stride equals `spec.layout().size()`, which is guaranteed to be a nonzero
/// multiple of `spec.layout().align()`.
pub(crate) struct AlignedElementBuffer {
    ptr: NonNull<u8>,
    len: usize,
    cap: usize,
    spec: ElementSpec,
}

// Safety: Owns native ABI element storage matching WinRT's agile collection contract.
unsafe impl Send for AlignedElementBuffer {}
unsafe impl Sync for AlignedElementBuffer {}

impl AlignedElementBuffer {
    pub(crate) fn new(spec: ElementSpec) -> Self {
        let align = spec.layout().align().max(1);
        debug_assert!(spec.layout().size() > 0);
        debug_assert_eq!(spec.layout().size() % align, 0);
        // Safety: `align >= 1` guarantees a non-null dangling pointer.
        let ptr = unsafe { NonNull::new_unchecked(std::ptr::without_provenance_mut(align)) };
        Self {
            ptr,
            len: 0,
            cap: 0,
            spec,
        }
    }

    pub(crate) fn with_capacity(
        spec: ElementSpec,
        cap: usize,
    ) -> std::result::Result<Self, HRESULT> {
        if cap == 0 {
            return Ok(Self::new(spec));
        }
        let alloc_layout = Self::allocation_layout(&spec, cap)?;
        let raw = unsafe { std::alloc::alloc(alloc_layout) };
        let Some(ptr) = NonNull::new(raw) else {
            return Err(E_OUTOFMEMORY);
        };
        Ok(Self {
            ptr,
            len: 0,
            cap,
            spec,
        })
    }

    fn allocation_layout(spec: &ElementSpec, cap: usize) -> std::result::Result<Layout, HRESULT> {
        let stride = spec.layout().size();
        let align = spec.layout().align();
        let bytes = cap.checked_mul(stride).ok_or(E_OUTOFMEMORY)?;
        if bytes > isize::MAX as usize {
            return Err(E_OUTOFMEMORY);
        }
        Layout::from_size_align(bytes, align).map_err(|_| E_OUTOFMEMORY)
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub(crate) fn stride(&self) -> usize {
        self.spec.layout().size()
    }

    #[inline]
    unsafe fn slot_ptr(&self, index: usize) -> *const u8 {
        debug_assert!(index < self.len);
        self.ptr.as_ptr().add(index * self.stride())
    }

    #[inline]
    unsafe fn slot_mut_ptr(&mut self, index: usize) -> *mut u8 {
        debug_assert!(index < self.cap);
        self.ptr.as_ptr().add(index * self.stride())
    }

    fn reserve_one(&mut self) -> std::result::Result<(), HRESULT> {
        if self.len < self.cap {
            return Ok(());
        }
        let new_cap = if self.cap == 0 {
            4
        } else {
            self.cap.checked_mul(2).ok_or(E_OUTOFMEMORY)?
        };
        let new_layout = Self::allocation_layout(&self.spec, new_cap)?;
        let raw = if self.cap == 0 {
            unsafe { std::alloc::alloc(new_layout) }
        } else {
            let old_layout = Self::allocation_layout(&self.spec, self.cap)?;
            unsafe { std::alloc::realloc(self.ptr.as_ptr(), old_layout, new_layout.size()) }
        };
        let Some(ptr) = NonNull::new(raw) else {
            return Err(E_OUTOFMEMORY);
        };
        self.ptr = ptr;
        self.cap = new_cap;
        Ok(())
    }

    pub(crate) unsafe fn push_from_abi(
        &mut self,
        src: *const u8,
    ) -> std::result::Result<(), HRESULT> {
        self.reserve_one()?;
        let dst = self.slot_mut_ptr(self.len);
        self.spec.clone_abi_to_slot(src, dst)?;
        self.len += 1;
        Ok(())
    }

    pub(crate) unsafe fn push_reserved_bytes(&mut self, src: *const u8) {
        debug_assert!(self.len < self.cap);
        debug_assert!(self.spec.is_pod());
        std::ptr::copy_nonoverlapping(src, self.slot_mut_ptr(self.len), self.stride());
        self.len += 1;
    }

    pub(crate) unsafe fn insert_reserved_bytes(&mut self, index: usize, src: *const u8) {
        debug_assert!(index <= self.len);
        debug_assert!(self.len < self.cap);
        debug_assert!(self.spec.is_pod());
        let stride = self.stride();
        let shifted = self.len - index;
        if shifted > 0 {
            let from = self.ptr.as_ptr().add(index * stride);
            let to = from.add(stride);
            std::ptr::copy(from, to, shifted * stride);
        }
        std::ptr::copy_nonoverlapping(src, self.slot_mut_ptr(index), stride);
        self.len += 1;
    }

    pub(crate) unsafe fn replace_bytes(&mut self, index: usize, src: *const u8) {
        debug_assert!(index < self.len);
        debug_assert!(self.spec.is_pod());
        std::ptr::copy_nonoverlapping(src, self.slot_mut_ptr(index), self.stride());
    }

    pub(crate) unsafe fn replace_from_abi(
        &mut self,
        index: usize,
        src: *const u8,
    ) -> std::result::Result<OwnedElement, HRESULT> {
        debug_assert!(index < self.len);
        let stride = self.stride();
        if self.spec.is_pod() {
            std::ptr::copy_nonoverlapping(src, self.slot_mut_ptr(index), stride);
            return Ok(OwnedElement::None);
        }
        let mut staged = Self::with_capacity(self.spec.clone(), 1)?;
        staged.push_from_abi(src)?;
        let slot = self.slot_mut_ptr(index);
        std::ptr::swap_nonoverlapping(slot, staged.ptr.as_ptr(), stride);
        Ok(OwnedElement::Aligned(staged))
    }

    pub(crate) unsafe fn push_owned_slot(
        &mut self,
        staged: Self,
    ) -> std::result::Result<(), (HRESULT, Self)> {
        if let Err(hr) = self.reserve_one() {
            return Err((hr, staged));
        }
        self.push_reserved_owned_slot(staged);
        Ok(())
    }

    pub(crate) unsafe fn push_reserved_owned_slot(&mut self, mut staged: Self) {
        debug_assert_eq!(staged.len, 1);
        debug_assert!(self.len < self.cap);
        let stride = self.stride();
        std::ptr::copy_nonoverlapping(staged.ptr.as_ptr(), self.slot_mut_ptr(self.len), stride);
        staged.len = 0;
        self.len += 1;
    }

    pub(crate) unsafe fn insert_reserved_owned_slot(&mut self, index: usize, mut staged: Self) {
        debug_assert!(index <= self.len);
        debug_assert_eq!(staged.len, 1);
        debug_assert!(self.len < self.cap);
        let stride = self.stride();
        let shifted = self.len - index;
        if shifted > 0 {
            let from = self.ptr.as_ptr().add(index * stride);
            let to = from.add(stride);
            std::ptr::copy(from, to, shifted * stride);
        }
        std::ptr::copy_nonoverlapping(staged.ptr.as_ptr(), self.slot_mut_ptr(index), stride);
        staged.len = 0;
        self.len += 1;
    }

    pub(crate) unsafe fn replace_with_owned_slot(
        &mut self,
        index: usize,
        staged: Self,
    ) -> OwnedElement {
        debug_assert!(index < self.len);
        debug_assert_eq!(staged.len, 1);
        let stride = self.stride();
        std::ptr::swap_nonoverlapping(self.slot_mut_ptr(index), staged.ptr.as_ptr(), stride);
        OwnedElement::Aligned(staged)
    }

    pub(crate) unsafe fn remove_with_slot(
        &mut self,
        index: usize,
        slot: Option<Self>,
    ) -> OwnedElement {
        debug_assert!(index < self.len);
        let stride = self.stride();
        let shifted = self.len - index - 1;
        let removed = if self.spec.is_pod() {
            OwnedElement::None
        } else if let Some(mut single) = slot {
            debug_assert!(single.cap >= 1 && single.len == 0);
            std::ptr::copy_nonoverlapping(self.slot_ptr(index), single.ptr.as_ptr(), stride);
            single.len = 1;
            OwnedElement::Aligned(single)
        } else {
            self.spec.release_slot(self.slot_ptr(index));
            OwnedElement::None
        };
        if shifted > 0 {
            let dst = self.ptr.as_ptr().add(index * stride);
            let src = dst.add(stride);
            std::ptr::copy(src, dst, shifted * stride);
        }
        self.len -= 1;
        removed
    }

    pub(crate) unsafe fn try_pop_owned(&mut self) -> std::result::Result<OwnedElement, HRESULT> {
        if self.len == 0 {
            return Err(E_UNEXPECTED);
        }
        let mut single = Self::with_capacity(self.spec.clone(), 1)?;
        let last = self.len - 1;
        std::ptr::copy_nonoverlapping(self.slot_ptr(last), single.ptr.as_ptr(), self.stride());
        single.len = 1;
        self.len = last;
        Ok(OwnedElement::Aligned(single))
    }

    pub(crate) unsafe fn clone_element(
        &self,
        index: usize,
    ) -> std::result::Result<OwnedElement, HRESULT> {
        debug_assert!(index < self.len);
        let mut single = Self::with_capacity(self.spec.clone(), 1)?;
        single.push_from_abi(self.slot_ptr(index))?;
        Ok(OwnedElement::Aligned(single))
    }

    pub(crate) fn try_clone(&self) -> std::result::Result<Self, HRESULT> {
        let mut copy = Self::with_capacity(self.spec.clone(), self.len)?;
        if self.len == 0 {
            return Ok(copy);
        }
        // Two-phase clone_abi_slice duplicates all HSTRINGs before AddRef'ing any
        // COM fields, so failure leaves `copy.len == 0` with zero COM Releases.
        unsafe {
            self.spec
                .clone_abi_slice(self.ptr.as_ptr(), copy.ptr.as_ptr(), self.len)?;
        }
        copy.len = self.len;
        Ok(copy)
    }

    pub(crate) unsafe fn from_abi_array(
        spec: ElementSpec,
        count: usize,
        src: *const u8,
    ) -> std::result::Result<Self, HRESULT> {
        let mut buf = Self::with_capacity(spec, count)?;
        if count == 0 {
            return Ok(buf);
        }
        buf.spec.clone_abi_slice(src, buf.ptr.as_ptr(), count)?;
        buf.len = count;
        Ok(buf)
    }

    pub(crate) unsafe fn write_out(
        &self,
        index: usize,
        dst: *mut u8,
    ) -> std::result::Result<(), HRESULT> {
        debug_assert!(index < self.len);
        self.spec.clone_abi_to_slot(self.slot_ptr(index), dst)
    }

    pub(crate) unsafe fn write_many_out(
        &self,
        start: usize,
        count: usize,
        dst: *mut u8,
    ) -> std::result::Result<(), HRESULT> {
        if count == 0 {
            return Ok(());
        }
        self.spec.clone_abi_slice(self.slot_ptr(start), dst, count)
    }

    pub(crate) unsafe fn position(&self, needle: *const u8) -> Option<usize> {
        for i in 0..self.len {
            if self.spec.bytes_equal(self.slot_ptr(i), needle) {
                return Some(i);
            }
        }
        None
    }
}

impl Drop for AlignedElementBuffer {
    fn drop(&mut self) {
        if !self.spec.is_pod() {
            for i in 0..self.len {
                unsafe { self.spec.release_slot(self.slot_ptr(i)) };
            }
        }
        if self.cap > 0
            && let Ok(layout) = Self::allocation_layout(&self.spec, self.cap)
        {
            unsafe { std::alloc::dealloc(self.ptr.as_ptr(), layout) };
        }
    }
}

pub(crate) struct OwnedWord {
    raw: usize,
    spec: ElementSpec,
}

impl OwnedWord {
    fn new(raw: usize, spec: ElementSpec) -> Self {
        Self { raw, spec }
    }

    fn into_raw(mut self) -> usize {
        std::mem::replace(&mut self.raw, 0)
    }
}

impl Drop for OwnedWord {
    fn drop(&mut self) {
        if self.raw != 0 {
            unsafe { self.spec.release_word(self.raw) };
            self.raw = 0;
        }
    }
}

/// Owned single-element storage for `IKeyValuePair<K,V>` and lock-free release
/// of removed/displaced items.
pub(crate) enum OwnedElement {
    None,
    Word(OwnedWord),
    Aligned(AlignedElementBuffer),
}

impl OwnedElement {
    pub(crate) fn word(raw: usize, spec: ElementSpec) -> Self {
        Self::Word(OwnedWord::new(raw, spec))
    }

    pub(crate) unsafe fn from_abi(
        spec: &ElementSpec,
        item: BorrowedItem,
    ) -> std::result::Result<Self, HRESULT> {
        match (spec.is_libffi(), item) {
            (false, BorrowedItem::Word(word)) => {
                Ok(Self::word(spec.store_abi_word(word)?, spec.clone()))
            }
            (true, BorrowedItem::Bytes(ptr)) => {
                let mut single = AlignedElementBuffer::with_capacity(spec.clone(), 1)?;
                single.push_from_abi(ptr)?;
                Ok(Self::Aligned(single))
            }
            _ => unreachable!("mismatched BorrowedItem for OwnedElement::from_abi"),
        }
    }

    pub(crate) fn contains_com_references(&self) -> bool {
        match self {
            Self::None => false,
            Self::Word(word) => word.spec.contains_com_references(),
            Self::Aligned(buf) => buf.spec.contains_com_references(),
        }
    }

    pub(crate) fn as_borrowed(&self) -> BorrowedItem {
        match self {
            Self::None => unreachable!("as_borrowed called on empty OwnedElement"),
            Self::Word(word) => BorrowedItem::Word(word.raw),
            Self::Aligned(buf) => BorrowedItem::Bytes(buf.ptr.as_ptr()),
        }
    }

    pub(crate) unsafe fn write_out(&self, dst: *mut u8) -> std::result::Result<(), HRESULT> {
        match self {
            Self::None => unreachable!("write_out called on empty OwnedElement"),
            Self::Word(word) => word.spec.write_word_out(word.raw, dst),
            Self::Aligned(buf) => buf.write_out(0, dst),
        }
    }
}

#[repr(C)]
struct IReferenceVtbl {
    base: crate::com_helpers::IInspectableVtbl,
    get_value: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
}

/// Immutable, pre-extracted value payload of a WinRT `IReference<T>` object.
///
/// Extracted strictly outside collection mutexes so locked equality searches
/// perform only pure in-memory comparisons and snapshot cloning
/// (`ComObjectIdentity::try_clone`) is an O(1) infallible `Arc::clone` that
/// never invokes `IUnknown::Release()` under lock.
pub(crate) struct OwnedIReferenceValue {
    element: OwnedElement,
    com_identities: ResolvedComIdentities,
}

impl std::fmt::Debug for OwnedIReferenceValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnedIReferenceValue")
            .field(
                "is_libffi",
                &matches!(self.element, OwnedElement::Aligned(_)),
            )
            .field("com_identities", &self.com_identities.as_slice().len())
            .finish()
    }
}

impl OwnedIReferenceValue {
    #[inline]
    pub(crate) fn equal(&self, other: &Self) -> bool {
        match (&self.element, &other.element) {
            (OwnedElement::Word(left), OwnedElement::Word(right)) => {
                let spec = &left.spec;
                if spec.com_eq_field_count() > 0 {
                    match (
                        self.com_identities.as_slice(),
                        other.com_identities.as_slice(),
                    ) {
                        ([l], [r]) => l.equal(r),
                        _ => false,
                    }
                } else {
                    unsafe { spec.words_equal(left.raw, right.raw) }
                }
            }
            (OwnedElement::Aligned(left), OwnedElement::Aligned(right)) => {
                let spec = &left.spec;
                if left.len() != 1 || right.len() != 1 {
                    return false;
                }
                unsafe {
                    if spec.com_eq_field_count() > 0 {
                        spec.bytes_equal_with_identities(
                            left.slot_ptr(0),
                            self.com_identities.as_slice(),
                            right.slot_ptr(0),
                            other.com_identities.as_slice(),
                        )
                    } else {
                        spec.bytes_equal(left.slot_ptr(0), right.slot_ptr(0))
                    }
                }
            }
            _ => false,
        }
    }
}

/// Pre-resolved equality identity for one COM pointer slot (`WordKind::Object`
/// or `EqFieldKind::ComPointer`).
///
/// Resolved strictly outside collection mutexes so lookups and writes under
/// lock perform only pure in-memory comparisons with zero COM callbacks
/// (`QueryInterface`, `IPropertyValue`, `IReference<T>::get_Value`, `Release`).
#[derive(Clone, Debug)]
pub(crate) struct ComObjectIdentity {
    raw_ptr: usize,
    canonical_iunknown: usize,
    boxed_string: Option<HSTRING>,
    ireference_value: Option<Arc<OwnedIReferenceValue>>,
}

impl ComObjectIdentity {
    pub(crate) const NULL: Self = Self {
        raw_ptr: 0,
        canonical_iunknown: 0,
        boxed_string: None,
        ireference_value: None,
    };

    /// Resolve equality identity for a COM pointer slot, additionally reading
    /// `IReference<T>::get_Value` (vtable slot 6) when `ireference` is `Some`.
    ///
    /// Fails fast with `E_FAIL` if the same raw pointer is already being probed
    /// on the current thread (preventing unbounded recursion when an unstored
    /// object's `QueryInterface` or `get_Value` re-enters `IndexOf` / `HasKey` /
    /// `Lookup` / `Append` / `Insert` on `self`).
    pub(crate) unsafe fn resolve_with_spec(
        raw: *mut c_void,
        ireference: Option<&IReferenceValueSpec>,
    ) -> std::result::Result<Self, HRESULT> {
        if raw.is_null() {
            return Ok(Self::NULL);
        }
        let _probe_guard = ActiveComProbeGuard::enter(raw as usize)?;
        let canonical_iunknown =
            query_canonical_iunknown(raw).map_or(0, |unk| unk.as_raw() as usize);
        let (boxed_string, ireference_value) = if let Some(ref_spec) = ireference {
            (None, Some(read_ireference_value(raw, ref_spec)?))
        } else {
            (boxed_hstring(raw), None)
        };
        Ok(Self {
            raw_ptr: raw as usize,
            canonical_iunknown,
            boxed_string,
            ireference_value,
        })
    }

    pub(crate) fn try_clone(&self) -> std::result::Result<Self, HRESULT> {
        let boxed_string = match &self.boxed_string {
            None => None,
            Some(hstr) => {
                let raw: *mut c_void = unsafe { std::mem::transmute_copy(hstr) };
                let duplicated = unsafe { duplicate_hstring_checked(raw)? };
                Some(unsafe { std::mem::transmute::<*mut c_void, HSTRING>(duplicated) })
            }
        };
        Ok(Self {
            raw_ptr: self.raw_ptr,
            canonical_iunknown: self.canonical_iunknown,
            boxed_string,
            ireference_value: self.ireference_value.clone(),
        })
    }

    /// Pure in-memory comparison (zero COM vtable calls, zero `Release`s).
    #[inline]
    pub(crate) fn equal(&self, other: &Self) -> bool {
        if self.raw_ptr == 0 && other.raw_ptr == 0 {
            return true;
        }
        if self.raw_ptr == 0 || other.raw_ptr == 0 {
            return false;
        }
        if let (Some(left), Some(right)) = (&self.ireference_value, &other.ireference_value) {
            return left.equal(right);
        }
        if self.ireference_value.is_some() || other.ireference_value.is_some() {
            return false;
        }
        if self.raw_ptr == other.raw_ptr {
            return true;
        }
        if self.canonical_iunknown != 0 && self.canonical_iunknown == other.canonical_iunknown {
            return true;
        }
        match (&self.boxed_string, &other.boxed_string) {
            (Some(left), Some(right)) => left == right,
            _ => false,
        }
    }
}

/// Pre-resolved COM identities for one element or search needle (zero heap
/// allocation for 0 or 1 COM equality fields).
pub(crate) enum ResolvedComIdentities {
    None,
    One(ComObjectIdentity),
    Many(Vec<ComObjectIdentity>),
}

impl ResolvedComIdentities {
    #[inline]
    pub(crate) fn as_slice(&self) -> &[ComObjectIdentity] {
        match self {
            Self::None => &[],
            Self::One(id) => std::slice::from_ref(id),
            Self::Many(ids) => ids.as_slice(),
        }
    }

    /// Resolve COM identities for `item` strictly outside any collection mutex.
    pub(crate) unsafe fn resolve_borrowed(
        spec: &ElementSpec,
        item: BorrowedItem,
    ) -> std::result::Result<Self, HRESULT> {
        let count = spec.com_eq_field_count();
        if count == 0 {
            return Ok(Self::None);
        }
        match (spec.is_libffi(), item) {
            (false, BorrowedItem::Word(word)) => {
                debug_assert_eq!(count, 1);
                Ok(Self::One(ComObjectIdentity::resolve_with_spec(
                    word as *mut c_void,
                    spec.com_eq_fields[0].ireference.as_deref(),
                )?))
            }
            (true, BorrowedItem::Bytes(ptr)) => {
                if ptr.is_null() {
                    return Err(E_POINTER);
                }
                if count == 1 {
                    let field = &spec.com_eq_fields[0];
                    let raw = ptr.add(field.offset).cast::<*mut c_void>().read_unaligned();
                    Ok(Self::One(ComObjectIdentity::resolve_with_spec(
                        raw,
                        field.ireference.as_deref(),
                    )?))
                } else {
                    let mut ids = vec_with_capacity(count)?;
                    for field in spec.com_eq_fields.iter() {
                        let raw = ptr.add(field.offset).cast::<*mut c_void>().read_unaligned();
                        ids.push(ComObjectIdentity::resolve_with_spec(
                            raw,
                            field.ireference.as_deref(),
                        )?);
                    }
                    Ok(Self::Many(ids))
                }
            }
            _ => Err(E_UNEXPECTED),
        }
    }
}

/// Borrowed view of a pre-resolved search needle for pure in-memory lookups.
#[derive(Clone, Copy)]
pub(crate) struct NeedleRef<'a> {
    pub(crate) item: BorrowedItem,
    pub(crate) com_identities: &'a [ComObjectIdentity],
}

/// Pre-resolved search needle constructed strictly outside collection mutexes
/// so locked lookups perform only pure in-memory comparisons.
pub(crate) struct ResolvedNeedle {
    item: BorrowedItem,
    com_identities: ResolvedComIdentities,
}

impl ResolvedNeedle {
    pub(crate) unsafe fn resolve(
        spec: &ElementSpec,
        item: BorrowedItem,
    ) -> std::result::Result<Self, HRESULT> {
        let com_identities = ResolvedComIdentities::resolve_borrowed(spec, item)?;
        Ok(Self {
            item,
            com_identities,
        })
    }

    #[inline]
    pub(crate) fn as_ref(&self) -> NeedleRef<'_> {
        NeedleRef {
            item: self.item,
            com_identities: self.com_identities.as_slice(),
        }
    }

    pub(crate) fn into_identities(self) -> ResolvedComIdentities {
        self.com_identities
    }
}

/// Displaced or removed element plus its sidecar identities, returned from
/// under a collection mutex so both COM `Release` and `HSTRING` teardown happen
/// strictly after unlocking.
pub(crate) struct DisplacedElement {
    _element: OwnedElement,
    _identities: ResolvedComIdentities,
}

/// Pre-staged element prepared outside any collection mutex so all fallible
/// HSTRING duplication, COM `AddRef`/rollback, and canonical COM identity
/// resolution happen lock-free.
pub(crate) struct StagedElement {
    payload: StagedPayload,
    identities: ResolvedComIdentities,
}

enum StagedPayload {
    PodBytes(*const u8),
    Owned(OwnedElement),
}

impl StagedElement {
    /// Stage an element and eagerly resolve its COM equality identities
    /// strictly outside any collection mutex.
    pub(crate) unsafe fn stage(
        spec: &ElementSpec,
        item: BorrowedItem,
    ) -> std::result::Result<Self, HRESULT> {
        let mut staged = Self::stage_untracked(spec, item)?;
        staged.resolve_identities(spec)?;
        Ok(staged)
    }

    /// Stage an element without resolving COM equality identities (used for
    /// untracked `IMap` values, and for staging `IMap` keys before values so
    /// value-staging failure rolls back the key without wasted `QueryInterface`).
    pub(crate) unsafe fn stage_untracked(
        spec: &ElementSpec,
        item: BorrowedItem,
    ) -> std::result::Result<Self, HRESULT> {
        if spec.is_libffi() && spec.is_pod() {
            let BorrowedItem::Bytes(ptr) = item else {
                unreachable!("mismatched BorrowedItem for POD aligned element");
            };
            return Ok(Self {
                payload: StagedPayload::PodBytes(ptr),
                identities: ResolvedComIdentities::None,
            });
        }
        let owned = OwnedElement::from_abi(spec, item)?;
        Ok(Self {
            payload: StagedPayload::Owned(owned),
            identities: ResolvedComIdentities::None,
        })
    }

    /// Borrow the owned staged payload (safe because `self` owns a `+1` ref on
    /// every COM field).
    pub(crate) fn as_borrowed(&self) -> BorrowedItem {
        match &self.payload {
            StagedPayload::PodBytes(ptr) => BorrowedItem::Bytes(*ptr),
            StagedPayload::Owned(OwnedElement::Word(word)) => BorrowedItem::Word(word.raw),
            StagedPayload::Owned(OwnedElement::Aligned(buf)) => {
                BorrowedItem::Bytes(buf.ptr.as_ptr())
            }
            StagedPayload::Owned(OwnedElement::None) => {
                unreachable!("StagedElement cannot contain OwnedElement::None")
            }
        }
    }

    /// Eagerly resolve COM identities for `self` strictly outside any mutex.
    pub(crate) unsafe fn resolve_identities(
        &mut self,
        spec: &ElementSpec,
    ) -> std::result::Result<(), HRESULT> {
        self.identities = ResolvedComIdentities::resolve_borrowed(spec, self.as_borrowed())?;
        Ok(())
    }

    /// Borrow `self` as a pre-resolved [`NeedleRef`] without cloning any
    /// `HSTRING` payloads.
    #[inline]
    pub(crate) fn as_needle_ref(&self) -> NeedleRef<'_> {
        NeedleRef {
            item: self.as_borrowed(),
            com_identities: self.identities.as_slice(),
        }
    }
}

/// Pre-allocated single-element removal slot prepared outside any collection
/// mutex so removing a non-POD aligned element and its sidecar identities under
/// lock is infallible and performs zero drops or allocations.
pub(crate) struct RemovalSlot {
    aligned: Option<AlignedElementBuffer>,
    identities: Vec<ComObjectIdentity>,
}

impl RemovalSlot {
    pub(crate) fn prepare(spec: &ElementSpec) -> std::result::Result<Self, HRESULT> {
        Self::prepare_with_tracking(spec, true)
    }

    pub(crate) fn prepare_untracked(spec: &ElementSpec) -> std::result::Result<Self, HRESULT> {
        Self::prepare_with_tracking(spec, false)
    }

    fn prepare_with_tracking(
        spec: &ElementSpec,
        track_com_identities: bool,
    ) -> std::result::Result<Self, HRESULT> {
        let aligned = if spec.is_libffi() && !spec.is_pod() {
            Some(AlignedElementBuffer::with_capacity(spec.clone(), 1)?)
        } else {
            None
        };
        let count = if track_com_identities {
            spec.com_eq_field_count()
        } else {
            0
        };
        let identities = if count > 1 {
            vec_with_capacity(count)?
        } else {
            Vec::new()
        };
        Ok(Self {
            aligned,
            identities,
        })
    }
}

enum StorageBuffer {
    Words {
        items: Vec<usize>,
        spec: ElementSpec,
    },
    Aligned(AlignedElementBuffer),
}

impl Drop for StorageBuffer {
    fn drop(&mut self) {
        if let Self::Words { items, spec } = self {
            for &raw in items.iter() {
                unsafe { spec.release_word(raw) };
            }
            items.clear();
        }
    }
}

/// Unified collection storage: `Vec<usize>` fast path for `WordFastPath`
/// elements and contiguous `AlignedElementBuffer` for `LibffiByValue` elements,
/// paired with a flat parallel `com_identities` sidecar of eagerly pre-resolved
/// `ComObjectIdentity` entries (empty whenever `spec.com_eq_field_count() == 0`
/// or untracked) so locked lookups perform only pure in-memory comparisons.
pub(crate) struct ElementStorage {
    buffer: StorageBuffer,
    com_identities: Vec<ComObjectIdentity>,
    track_com_identities: bool,
}

impl ElementStorage {
    pub(crate) fn with_capacity(
        spec: ElementSpec,
        cap: usize,
    ) -> std::result::Result<Self, HRESULT> {
        Self::with_capacity_tracking(spec, cap, true)
    }

    pub(crate) fn with_capacity_untracked(
        spec: ElementSpec,
        cap: usize,
    ) -> std::result::Result<Self, HRESULT> {
        Self::with_capacity_tracking(spec, cap, false)
    }

    fn with_capacity_tracking(
        spec: ElementSpec,
        cap: usize,
        track_com_identities: bool,
    ) -> std::result::Result<Self, HRESULT> {
        let com_count = if track_com_identities {
            spec.com_eq_field_count()
        } else {
            0
        };
        let com_identities = if com_count > 0 && cap > 0 {
            let id_cap = cap.checked_mul(com_count).ok_or(E_OUTOFMEMORY)?;
            vec_with_capacity(id_cap)?
        } else {
            Vec::new()
        };
        let buffer = if spec.is_libffi() {
            StorageBuffer::Aligned(AlignedElementBuffer::with_capacity(spec, cap)?)
        } else {
            StorageBuffer::Words {
                items: vec_with_capacity(cap)?,
                spec,
            }
        };
        Ok(Self {
            buffer,
            com_identities,
            track_com_identities,
        })
    }

    pub(crate) fn from_raw_words(items: Vec<usize>, spec: ElementSpec) -> Self {
        debug_assert!(!spec.is_libffi());
        debug_assert_eq!(spec.com_eq_field_count(), 0);
        Self {
            buffer: StorageBuffer::Words { items, spec },
            com_identities: Vec::new(),
            track_com_identities: true,
        }
    }

    pub(crate) fn from_objects_untracked(objects: Vec<IUnknown>) -> Self {
        let items = objects
            .into_iter()
            .map(|obj| obj.into_raw() as usize)
            .collect();
        Self {
            buffer: StorageBuffer::Words {
                items,
                spec: ElementSpec::raw_object(),
            },
            com_identities: Vec::new(),
            track_com_identities: false,
        }
    }

    pub(crate) fn try_from_objects_untracked(
        objects: Vec<IUnknown>,
    ) -> std::result::Result<Self, HRESULT> {
        let mut items = vec_with_capacity(objects.len())?;
        for obj in objects {
            items.push(obj.into_raw() as usize);
        }
        Ok(Self {
            buffer: StorageBuffer::Words {
                items,
                spec: ElementSpec::raw_object(),
            },
            com_identities: Vec::new(),
            track_com_identities: false,
        })
    }

    #[inline]
    fn effective_com_eq_count(&self) -> usize {
        if self.track_com_identities {
            self.spec().com_eq_field_count()
        } else {
            0
        }
    }

    pub(crate) fn spec(&self) -> &ElementSpec {
        match &self.buffer {
            StorageBuffer::Words { spec, .. } => spec,
            StorageBuffer::Aligned(buf) => &buf.spec,
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        match &self.buffer {
            StorageBuffer::Words { items, .. } => items.len(),
            StorageBuffer::Aligned(buf) => buf.len(),
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn reserve_one(&mut self) -> std::result::Result<(), HRESULT> {
        let com_count = self.effective_com_eq_count();
        if com_count > 0 {
            self.com_identities
                .try_reserve(com_count)
                .map_err(|_| E_OUTOFMEMORY)?;
        }
        match &mut self.buffer {
            StorageBuffer::Words { items, .. } => items.try_reserve(1).map_err(|_| E_OUTOFMEMORY),
            StorageBuffer::Aligned(buf) => buf.reserve_one(),
        }
    }

    pub(crate) fn push_validated(
        &mut self,
        input: ValidatedInput<'_>,
    ) -> std::result::Result<(), HRESULT> {
        let com_count = self.effective_com_eq_count();
        let identities = if com_count == 0 {
            ResolvedComIdentities::None
        } else {
            unsafe { ResolvedComIdentities::resolve_borrowed(self.spec(), input.as_borrowed())? }
        };
        self.push_validated_with_identities(input, identities)
    }

    pub(crate) fn push_validated_with_identities(
        &mut self,
        input: ValidatedInput<'_>,
        identities: ResolvedComIdentities,
    ) -> std::result::Result<(), HRESULT> {
        let com_count = self.effective_com_eq_count();
        if com_count > 0 {
            self.com_identities
                .try_reserve(com_count)
                .map_err(|_| E_OUTOFMEMORY)?;
        }
        match (&mut self.buffer, input) {
            (StorageBuffer::Words { items, .. }, input) => {
                items.try_reserve(1).map_err(|_| E_OUTOFMEMORY)?;
                items.push(input.into_raw_word());
            }
            (StorageBuffer::Aligned(buf), ValidatedInput::OwnedStruct(staged)) => unsafe {
                buf.push_owned_slot(staged).map_err(|(hr, _)| hr)?;
            },
            (StorageBuffer::Aligned(buf), input) => unsafe {
                buf.push_from_abi(input.as_byte_ptr())?;
            },
        }
        self.push_identity_batch_reserved(identities);
        debug_assert_eq!(self.com_identities.len(), self.len() * com_count);
        Ok(())
    }

    pub(crate) fn replace_from_validated(
        &mut self,
        index: usize,
        input: ValidatedInput<'_>,
    ) -> std::result::Result<DisplacedElement, HRESULT> {
        let com_count = self.effective_com_eq_count();
        let batch = if com_count == 0 {
            ResolvedComIdentities::None
        } else {
            unsafe { ResolvedComIdentities::resolve_borrowed(self.spec(), input.as_borrowed())? }
        };
        let displaced_element = match (&mut self.buffer, input) {
            (StorageBuffer::Words { items, spec }, input) => {
                let old = std::mem::replace(&mut items[index], input.into_raw_word());
                OwnedElement::word(old, spec.clone())
            }
            (StorageBuffer::Aligned(buf), ValidatedInput::OwnedStruct(staged)) => unsafe {
                buf.replace_with_owned_slot(index, staged)
            },
            (StorageBuffer::Aligned(buf), input) => unsafe {
                buf.replace_from_abi(index, input.as_byte_ptr())?
            },
        };
        let displaced_identities = self.replace_identity_batch_infallible(index, batch);
        debug_assert_eq!(self.com_identities.len(), self.len() * com_count);
        Ok(DisplacedElement {
            _element: displaced_element,
            _identities: displaced_identities,
        })
    }

    fn push_identity_batch_reserved(&mut self, batch: ResolvedComIdentities) {
        match batch {
            ResolvedComIdentities::None => {}
            ResolvedComIdentities::One(id) => self.com_identities.push(id),
            ResolvedComIdentities::Many(ids) => self.com_identities.extend(ids),
        }
    }

    fn insert_identity_batch_reserved(&mut self, index: usize, batch: ResolvedComIdentities) {
        let count = self.effective_com_eq_count();
        match batch {
            ResolvedComIdentities::None => {}
            ResolvedComIdentities::One(id) => {
                debug_assert_eq!(count, 1);
                self.com_identities.insert(index, id);
            }
            ResolvedComIdentities::Many(ids) => {
                debug_assert_eq!(ids.len(), count);
                let pos = index * count;
                self.com_identities.splice(pos..pos, ids);
            }
        }
    }

    fn replace_identity_batch_infallible(
        &mut self,
        index: usize,
        batch: ResolvedComIdentities,
    ) -> ResolvedComIdentities {
        let count = self.effective_com_eq_count();
        match batch {
            ResolvedComIdentities::None => ResolvedComIdentities::None,
            ResolvedComIdentities::One(id) => {
                debug_assert_eq!(count, 1);
                let old = std::mem::replace(&mut self.com_identities[index], id);
                ResolvedComIdentities::One(old)
            }
            ResolvedComIdentities::Many(mut ids) => {
                debug_assert_eq!(ids.len(), count);
                let base = index * count;
                for (offset, incoming) in ids.iter_mut().enumerate() {
                    std::mem::swap(&mut self.com_identities[base + offset], incoming);
                }
                ResolvedComIdentities::Many(ids)
            }
        }
    }

    /// Move a pre-staged element into the back of `self`. Caller must have
    /// already succeeded on [`Self::reserve_one`].
    pub(crate) unsafe fn push_staged_reserved(&mut self, staged: StagedElement) {
        match (&mut self.buffer, staged.payload) {
            (
                StorageBuffer::Words { items, .. },
                StagedPayload::Owned(OwnedElement::Word(word)),
            ) => {
                items.push(word.into_raw());
            }
            (StorageBuffer::Aligned(buf), StagedPayload::PodBytes(ptr)) => {
                buf.push_reserved_bytes(ptr);
            }
            (StorageBuffer::Aligned(buf), StagedPayload::Owned(OwnedElement::Aligned(single))) => {
                buf.push_reserved_owned_slot(single);
            }
            _ => unreachable!("mismatched StagedElement for push_staged_reserved"),
        }
        self.push_identity_batch_reserved(staged.identities);
        debug_assert_eq!(
            self.com_identities.len(),
            self.len() * self.effective_com_eq_count()
        );
    }

    /// Move a pre-staged element at `index`. Caller must have already checked
    /// `index <= self.len()` and succeeded on [`Self::reserve_one`].
    pub(crate) unsafe fn insert_staged_reserved(&mut self, index: usize, staged: StagedElement) {
        match (&mut self.buffer, staged.payload) {
            (
                StorageBuffer::Words { items, .. },
                StagedPayload::Owned(OwnedElement::Word(word)),
            ) => {
                items.insert(index, word.into_raw());
            }
            (StorageBuffer::Aligned(buf), StagedPayload::PodBytes(ptr)) => {
                buf.insert_reserved_bytes(index, ptr);
            }
            (StorageBuffer::Aligned(buf), StagedPayload::Owned(OwnedElement::Aligned(single))) => {
                buf.insert_reserved_owned_slot(index, single);
            }
            _ => unreachable!("mismatched StagedElement for insert_staged_reserved"),
        }
        self.insert_identity_batch_reserved(index, staged.identities);
        debug_assert_eq!(
            self.com_identities.len(),
            self.len() * self.effective_com_eq_count()
        );
    }

    /// Swap a pre-staged element into `index` without allocating and return the
    /// displaced element so the caller can drop it after releasing any mutex.
    pub(crate) unsafe fn replace_staged_infallible(
        &mut self,
        index: usize,
        staged: StagedElement,
    ) -> DisplacedElement {
        let element = match (&mut self.buffer, staged.payload) {
            (
                StorageBuffer::Words { items, spec },
                StagedPayload::Owned(OwnedElement::Word(word)),
            ) => {
                let old = std::mem::replace(&mut items[index], word.into_raw());
                OwnedElement::word(old, spec.clone())
            }
            (StorageBuffer::Aligned(buf), StagedPayload::PodBytes(ptr)) => {
                buf.replace_bytes(index, ptr);
                OwnedElement::None
            }
            (StorageBuffer::Aligned(buf), StagedPayload::Owned(OwnedElement::Aligned(single))) => {
                buf.replace_with_owned_slot(index, single)
            }
            _ => unreachable!("mismatched StagedElement for replace_staged_infallible"),
        };
        let identities = self.replace_identity_batch_infallible(index, staged.identities);
        debug_assert_eq!(
            self.com_identities.len(),
            self.len() * self.effective_com_eq_count()
        );
        DisplacedElement {
            _element: element,
            _identities: identities,
        }
    }

    pub(crate) fn remove_with_slot(
        &mut self,
        index: usize,
        mut slot: RemovalSlot,
    ) -> DisplacedElement {
        let element = match &mut self.buffer {
            StorageBuffer::Words { items, spec } => {
                let raw = items.remove(index);
                OwnedElement::word(raw, spec.clone())
            }
            StorageBuffer::Aligned(buf) => unsafe { buf.remove_with_slot(index, slot.aligned) },
        };
        let count = self.effective_com_eq_count();
        let identities = if count == 0 {
            ResolvedComIdentities::None
        } else if count == 1 {
            ResolvedComIdentities::One(self.com_identities.remove(index))
        } else {
            let start = index * count;
            slot.identities
                .extend(self.com_identities.drain(start..start + count));
            ResolvedComIdentities::Many(slot.identities)
        };
        debug_assert_eq!(self.com_identities.len(), self.len() * count);
        DisplacedElement {
            _element: element,
            _identities: identities,
        }
    }

    pub(crate) fn pop_with_slot(&mut self, slot: RemovalSlot) -> Option<DisplacedElement> {
        if self.is_empty() {
            None
        } else {
            Some(self.remove_with_slot(self.len() - 1, slot))
        }
    }

    pub(crate) fn try_pop_owned(&mut self) -> std::result::Result<OwnedElement, HRESULT> {
        let element = match &mut self.buffer {
            StorageBuffer::Words { items, spec } => {
                let Some(raw) = items.pop() else {
                    return Err(E_UNEXPECTED);
                };
                OwnedElement::word(raw, spec.clone())
            }
            StorageBuffer::Aligned(buf) => unsafe { buf.try_pop_owned()? },
        };
        let count = self.effective_com_eq_count();
        if count > 0 {
            let new_len = self.com_identities.len().saturating_sub(count);
            self.com_identities.truncate(new_len);
        }
        Ok(element)
    }

    pub(crate) fn take_all(&mut self) -> Self {
        let spec = self.spec().clone();
        let track_com_identities = self.track_com_identities;
        let replacement = Self {
            buffer: if spec.is_libffi() {
                StorageBuffer::Aligned(AlignedElementBuffer::new(spec))
            } else {
                StorageBuffer::Words {
                    items: Vec::new(),
                    spec,
                }
            },
            com_identities: Vec::new(),
            track_com_identities,
        };
        std::mem::replace(self, replacement)
    }

    /// Clone all stored elements and (when tracked) their identity sidecar.
    /// Never invokes `IUnknown::Release()` on failure, making it safe to call
    /// while holding a collection mutex.
    pub(crate) fn try_clone(&self) -> std::result::Result<Self, HRESULT> {
        self.try_clone_with_tracking(self.track_com_identities)
    }

    /// Clone all stored elements without copying the COM identity sidecar
    /// (used for `IIterator<T>` snapshots, which never perform equality lookups).
    pub(crate) fn try_clone_without_identities(&self) -> std::result::Result<Self, HRESULT> {
        self.try_clone_with_tracking(false)
    }

    fn try_clone_with_tracking(
        &self,
        track_com_identities: bool,
    ) -> std::result::Result<Self, HRESULT> {
        // Clone the COM-free identity sidecar FIRST so failure never drops a
        // cloned COM-bearing `StorageBuffer` while holding a collection mutex.
        let mut cloned_identities = if !track_com_identities || self.com_identities.is_empty() {
            Vec::new()
        } else {
            vec_with_capacity(self.com_identities.len())?
        };
        if track_com_identities {
            for slot in &self.com_identities {
                cloned_identities.push(slot.try_clone()?);
            }
        }

        let cloned_buffer = match &self.buffer {
            StorageBuffer::Words { items, spec } => {
                let mut cloned = StorageBuffer::Words {
                    items: vec_with_capacity(items.len())?,
                    spec: spec.clone(),
                };
                for &raw in items {
                    let copied = unsafe { spec.clone_word(raw)? };
                    if let StorageBuffer::Words { items: dst, .. } = &mut cloned {
                        dst.push(copied);
                    }
                }
                cloned
            }
            StorageBuffer::Aligned(buf) => StorageBuffer::Aligned(buf.try_clone()?),
        };
        Ok(Self {
            buffer: cloned_buffer,
            com_identities: cloned_identities,
            track_com_identities,
        })
    }

    #[cfg(test)]
    pub(crate) fn com_identities_len(&self) -> usize {
        self.com_identities.len()
    }

    pub(crate) fn clone_element(&self, index: usize) -> std::result::Result<OwnedElement, HRESULT> {
        match &self.buffer {
            StorageBuffer::Words { items, spec } => Ok(OwnedElement::word(
                unsafe { spec.clone_word(items[index])? },
                spec.clone(),
            )),
            StorageBuffer::Aligned(buf) => unsafe { buf.clone_element(index) },
        }
    }

    pub(crate) unsafe fn from_abi_array(
        spec: ElementSpec,
        count: usize,
        src: *const u8,
    ) -> std::result::Result<Self, HRESULT> {
        let com_count = spec.com_eq_field_count();
        let mut com_identities = if com_count > 0 && count > 0 {
            let total = count.checked_mul(com_count).ok_or(E_OUTOFMEMORY)?;
            vec_with_capacity(total)?
        } else {
            Vec::new()
        };

        if spec.is_libffi() {
            let buf = AlignedElementBuffer::from_abi_array(spec, count, src)?;
            if com_count > 0 {
                for i in 0..buf.len() {
                    let slot_ptr = buf.slot_ptr(i);
                    for field in buf.spec.com_eq_fields.iter() {
                        let raw = slot_ptr
                            .add(field.offset)
                            .cast::<*mut c_void>()
                            .read_unaligned();
                        com_identities.push(ComObjectIdentity::resolve_with_spec(
                            raw,
                            field.ireference.as_deref(),
                        )?);
                    }
                }
            }
            return Ok(Self {
                buffer: StorageBuffer::Aligned(buf),
                com_identities,
                track_com_identities: true,
            });
        }
        let stride = spec.element_size();
        let mut buffer = StorageBuffer::Words {
            items: vec_with_capacity(count)?,
            spec: spec.clone(),
        };
        for i in 0..count {
            let slot = src.add(i * stride);
            let raw = match spec.word_kind() {
                Some(
                    WordKind::Value | WordKind::HString | WordKind::Object | WordKind::RawObject,
                ) => spec.read_word_from_abi(slot),
                Some(WordKind::EmptyOnly) | None => {
                    unreachable!("from_abi_array called on EmptyOnly storage")
                }
            };
            let stored = spec.store_abi_word(raw)?;
            if let StorageBuffer::Words { items, .. } = &mut buffer {
                items.push(stored);
            }
            if com_count > 0 {
                com_identities.push(ComObjectIdentity::resolve_with_spec(
                    stored as *mut c_void,
                    spec.com_eq_fields[0].ireference.as_deref(),
                )?);
            }
        }
        Ok(Self {
            buffer,
            com_identities,
            track_com_identities: true,
        })
    }

    pub(crate) unsafe fn write_out(
        &self,
        index: usize,
        dst: *mut u8,
    ) -> std::result::Result<(), HRESULT> {
        match &self.buffer {
            StorageBuffer::Words { items, spec } => spec.write_word_out(items[index], dst),
            StorageBuffer::Aligned(buf) => buf.write_out(index, dst),
        }
    }

    pub(crate) unsafe fn write_many_out(
        &self,
        start: usize,
        count: usize,
        dst: *mut u8,
    ) -> std::result::Result<(), HRESULT> {
        match &self.buffer {
            StorageBuffer::Words { items, spec } => {
                if count == 0 {
                    return Ok(());
                }
                let stride = spec.element_size();
                for (offset, &raw) in items[start..start + count].iter().enumerate() {
                    if let Err(hr) = spec.write_word_out(raw, dst.add(offset * stride)) {
                        for prev in (0..offset).rev() {
                            if spec.is_hstring() || spec.is_object() {
                                let prev_raw = dst
                                    .add(prev * stride)
                                    .cast::<*mut c_void>()
                                    .read_unaligned();
                                spec.release_word(prev_raw as usize);
                            }
                        }
                        std::ptr::write_bytes(dst, 0, count * stride);
                        return Err(hr);
                    }
                }
                Ok(())
            }
            StorageBuffer::Aligned(buf) => buf.write_many_out(start, count, dst),
        }
    }

    /// Pure in-memory lookup that reuses already-cached `ComObjectIdentity`
    /// entries whenever every non-null COM field in `needle` already appears as
    /// an exact raw pointer in `self.com_identities` (zero COM vtable calls,
    /// exact lowest-index semantics).
    ///
    /// Returns:
    /// - `Some(Some(idx))`: definitively found at lowest index `idx`,
    /// - `Some(None)`: definitively not present,
    /// - `None`: at least one non-null COM field of `needle` is not currently
    ///   stored as an exact raw pointer and must be resolved outside the lock.
    pub(crate) unsafe fn try_position_cached(&self, needle: BorrowedItem) -> Option<Option<usize>> {
        if self.is_empty() {
            return Some(None);
        }
        match (&self.buffer, needle) {
            (StorageBuffer::Words { items, spec }, BorrowedItem::Word(word)) => {
                if self.effective_com_eq_count() == 0 {
                    return Some(
                        items
                            .iter()
                            .position(|&stored| spec.words_equal(stored, word)),
                    );
                }
                debug_assert_eq!(self.com_identities.len(), items.len());
                let cached_id = if word == 0 {
                    &ComObjectIdentity::NULL
                } else {
                    self.com_identities.iter().find(|id| id.raw_ptr == word)?
                };
                Some(
                    self.com_identities
                        .iter()
                        .position(|stored| stored.equal(cached_id)),
                )
            }
            (StorageBuffer::Aligned(buf), BorrowedItem::Bytes(ptr)) => {
                let count = self.effective_com_eq_count();
                if count == 0 {
                    return Some(buf.position(ptr));
                }
                if count == 1 {
                    let raw = ptr
                        .add(buf.spec.com_eq_fields[0].offset)
                        .cast::<*mut c_void>()
                        .read_unaligned() as usize;
                    let cached_id = if raw == 0 {
                        &ComObjectIdentity::NULL
                    } else {
                        self.com_identities.iter().find(|id| id.raw_ptr == raw)?
                    };
                    for i in 0..buf.len() {
                        let stored_ids = &self.com_identities[i..i + 1];
                        if buf.spec.bytes_equal_with_identities(
                            buf.slot_ptr(i),
                            stored_ids,
                            ptr,
                            std::slice::from_ref(cached_id),
                        ) {
                            return Some(Some(i));
                        }
                    }
                    return Some(None);
                }
                let mut cached_ids: Vec<&ComObjectIdentity> = Vec::new();
                cached_ids.try_reserve_exact(count).ok()?;
                for (field_idx, field) in buf.spec.com_eq_fields.iter().enumerate() {
                    let raw = ptr.add(field.offset).cast::<*mut c_void>().read_unaligned() as usize;
                    let cached_id = if raw == 0 {
                        &ComObjectIdentity::NULL
                    } else {
                        // Restrict lookup to the same field slot so fields with different
                        // `IReferenceValueSpec` descriptors never cross-reuse cached identities.
                        self.com_identities
                            .iter()
                            .skip(field_idx)
                            .step_by(count)
                            .find(|id| id.raw_ptr == raw)?
                    };
                    cached_ids.push(cached_id);
                }
                for i in 0..buf.len() {
                    let stored_ids = &self.com_identities[i * count..(i + 1) * count];
                    if buf.spec.bytes_equal_with_identity_refs(
                        buf.slot_ptr(i),
                        stored_ids,
                        ptr,
                        &cached_ids,
                    ) {
                        return Some(Some(i));
                    }
                }
                Some(None)
            }
            _ => unreachable!("mismatched BorrowedItem for ElementStorage::try_position_cached"),
        }
    }

    /// Pure in-memory lookup using eagerly pre-resolved sidecar identities and
    /// a pre-resolved [`NeedleRef`] (zero COM vtable calls, lock-safe).
    pub(crate) unsafe fn position(&self, needle: NeedleRef<'_>) -> Option<usize> {
        match (&self.buffer, needle.item) {
            (StorageBuffer::Words { items, spec }, BorrowedItem::Word(word)) => {
                if self.effective_com_eq_count() > 0 {
                    let [needle_id] = needle.com_identities else {
                        return None;
                    };
                    debug_assert_eq!(self.com_identities.len(), items.len());
                    self.com_identities
                        .iter()
                        .position(|stored| stored.equal(needle_id))
                } else {
                    items
                        .iter()
                        .position(|&stored| spec.words_equal(stored, word))
                }
            }
            (StorageBuffer::Aligned(buf), BorrowedItem::Bytes(ptr)) => {
                let count = self.effective_com_eq_count();
                if count == 0 {
                    return buf.position(ptr);
                }
                if needle.com_identities.len() != count {
                    return None;
                }
                for i in 0..buf.len() {
                    let stored_ids = &self.com_identities[i * count..(i + 1) * count];
                    if buf.spec.bytes_equal_with_identities(
                        buf.slot_ptr(i),
                        stored_ids,
                        ptr,
                        needle.com_identities,
                    ) {
                        return Some(i);
                    }
                }
                None
            }
            _ => unreachable!("mismatched BorrowedItem for ElementStorage::position"),
        }
    }

    pub(crate) fn supports_map_hash_index(&self) -> bool {
        self.spec().supports_map_hash_index()
    }

    pub(crate) unsafe fn hash_map_key(
        &self,
        needle: BorrowedItem,
        state: &std::collections::hash_map::RandomState,
    ) -> Option<u64> {
        match (&self.buffer, needle) {
            (StorageBuffer::Words { spec, .. }, BorrowedItem::Word(word)) => {
                spec.hash_word(word, state)
            }
            (StorageBuffer::Aligned(buf), BorrowedItem::Bytes(ptr)) => {
                buf.spec.hash_bytes(ptr, state)
            }
            _ => unreachable!("mismatched BorrowedItem for ElementStorage::hash_map_key"),
        }
    }

    pub(crate) unsafe fn hash_map_key_at(
        &self,
        index: usize,
        state: &std::collections::hash_map::RandomState,
    ) -> Option<u64> {
        match &self.buffer {
            StorageBuffer::Words { items, spec } => spec.hash_word(items[index], state),
            StorageBuffer::Aligned(buf) => buf.spec.hash_bytes(buf.slot_ptr(index), state),
        }
    }

    /// Pure in-memory key comparison used only by `MapKeyIndex::find` (which is
    /// disabled whenever `spec.com_eq_field_count() > 0`).
    pub(crate) unsafe fn key_equals_at(&self, index: usize, needle: BorrowedItem) -> bool {
        debug_assert_eq!(self.spec().com_eq_field_count(), 0);
        match (&self.buffer, needle) {
            (StorageBuffer::Words { items, spec }, BorrowedItem::Word(word)) => {
                spec.words_equal(items[index], word)
            }
            (StorageBuffer::Aligned(buf), BorrowedItem::Bytes(ptr)) => {
                buf.spec.bytes_equal(buf.slot_ptr(index), ptr)
            }
            _ => unreachable!("mismatched BorrowedItem for ElementStorage::key_equals_at"),
        }
    }
}

/// Query a non-null COM pointer for its canonical `IUnknown` identity interface.
///
/// Panic-free: returns `None` if `raw` is null or if `QueryInterface(IID_IUnknown)`
/// fails or returns a null interface pointer.
unsafe fn query_canonical_iunknown(raw: *mut c_void) -> Option<IUnknown> {
    if raw.is_null() {
        return None;
    }
    let borrowed = IUnknown::from_raw_borrowed(&raw)?;
    let mut unk = std::ptr::null_mut();
    let hr = borrowed.query(&IUnknown::IID, &mut unk);
    if hr.is_ok() && !unk.is_null() {
        Some(IUnknown::from_raw(unk))
    } else {
        if !unk.is_null() {
            drop(IUnknown::from_raw(unk));
        }
        None
    }
}

/// Extract the `HSTRING` payload when `raw` is a non-null COM object
/// implementing `IPropertyValue` with `PropertyType::String`.
///
/// Panic-free and free of `windows_core::Error` / TLS `IErrorInfo` side effects:
/// uses raw `QueryInterface` and `IPropertyValue_Vtbl` calls so failed probes
/// never invoke `RoOriginateErrorW` / `GetErrorInfo`.
unsafe fn boxed_hstring(raw: *mut c_void) -> Option<HSTRING> {
    if raw.is_null() {
        return None;
    }
    let object = IUnknown::from_raw_borrowed(&raw)?;
    let mut pv_raw = std::ptr::null_mut();
    let hr = object.query(&windows::Foundation::IPropertyValue::IID, &mut pv_raw);
    if hr.is_err() || pv_raw.is_null() {
        if !pv_raw.is_null() {
            drop(IUnknown::from_raw(pv_raw));
        }
        return None;
    }
    let _pv_guard = IUnknown::from_raw(pv_raw);
    let vtbl = &**(pv_raw as *const *const windows::Foundation::IPropertyValue_Vtbl);
    let mut prop_type = windows::Foundation::PropertyType::Empty;
    if (vtbl.Type)(pv_raw, &mut prop_type).is_err()
        || prop_type != windows::Foundation::PropertyType::String
    {
        return None;
    }
    let mut hstr_raw = std::ptr::null_mut();
    if (vtbl.GetString)(pv_raw, &mut hstr_raw).is_err() {
        delete_hstring_raw(hstr_raw);
        return None;
    }
    Some(std::mem::transmute::<*mut c_void, HSTRING>(hstr_raw))
}

thread_local! {
    static ACTIVE_COM_PROBES: std::cell::RefCell<Vec<usize>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

struct ActiveComProbeGuard {
    raw: usize,
}

impl ActiveComProbeGuard {
    fn enter(raw: usize) -> std::result::Result<Self, HRESULT> {
        let entered = ACTIVE_COM_PROBES.try_with(|probes| {
            let Ok(mut list) = probes.try_borrow_mut() else {
                return Err(crate::com_helpers::E_FAIL);
            };
            if list.contains(&raw) {
                return Err(crate::com_helpers::E_FAIL);
            }
            list.try_reserve(1).map_err(|_| E_OUTOFMEMORY)?;
            list.push(raw);
            Ok(())
        });
        match entered {
            Ok(Ok(())) => Ok(Self { raw }),
            Ok(Err(hr)) => Err(hr),
            Err(_) => Err(crate::com_helpers::E_FAIL),
        }
    }
}

impl Drop for ActiveComProbeGuard {
    fn drop(&mut self) {
        let _ = ACTIVE_COM_PROBES.try_with(|probes| {
            if let Ok(mut list) = probes.try_borrow_mut()
                && let Some(pos) = list.iter().rposition(|&entry| entry == self.raw)
            {
                list.remove(pos);
            }
        });
    }
}

/// Query `raw` for `ref_spec.ireference_iid` and extract its boxed `T` via
/// `IReference<T>::get_Value` (vtable slot 6) strictly outside any collection
/// mutex.
///
/// Panic-free and free of `windows_core::Error` / TLS `IErrorInfo` side effects:
/// fails closed with an error `HRESULT` when `QueryInterface(IReference<T>)` or
/// `get_Value` fails, on reentrant probe rejection (`E_FAIL`), or on allocation
/// failure (`E_OUTOFMEMORY`), so an `IReference<T>` slot can never degrade into
/// a mismatched identity and create duplicate keys in `IMap`.
unsafe fn read_ireference_value(
    raw: *mut c_void,
    ref_spec: &IReferenceValueSpec,
) -> std::result::Result<Arc<OwnedIReferenceValue>, HRESULT> {
    let Some(object) = IUnknown::from_raw_borrowed(&raw) else {
        return Err(E_POINTER);
    };
    let mut ref_ptr = std::ptr::null_mut();
    let hr = object.query(&ref_spec.ireference_iid, &mut ref_ptr);
    if hr.is_err() || ref_ptr.is_null() {
        if !ref_ptr.is_null() {
            drop(IUnknown::from_raw(ref_ptr));
        }
        return Err(if hr.is_err() {
            hr
        } else {
            crate::com_helpers::E_NOINTERFACE
        });
    }
    let _ref_guard = IUnknown::from_raw(ref_ptr);
    let _ref_probe_guard = if ref_ptr as usize != raw as usize {
        Some(ActiveComProbeGuard::enter(ref_ptr as usize)?)
    } else {
        None
    };

    let vtbl = &**(ref_ptr as *const *const IReferenceVtbl);
    let inner_spec = &ref_spec.inner_spec;
    let element = if inner_spec.is_libffi() {
        let mut buf = AlignedElementBuffer::with_capacity((**inner_spec).clone(), 1)?;
        std::ptr::write_bytes(buf.ptr.as_ptr(), 0, inner_spec.element_size());
        let hr = (vtbl.get_value)(ref_ptr, buf.ptr.as_ptr().cast::<c_void>());
        if hr.is_err() {
            return Err(hr);
        }
        buf.len = 1;
        OwnedElement::Aligned(buf)
    } else {
        debug_assert!(
            inner_spec.layout().size() <= size_of::<usize>()
                && inner_spec.layout().align() <= align_of::<usize>()
        );
        let mut word_buf = std::mem::MaybeUninit::<usize>::zeroed();
        let hr = (vtbl.get_value)(ref_ptr, word_buf.as_mut_ptr().cast::<c_void>());
        if hr.is_err() {
            return Err(hr);
        }
        let word = inner_spec.read_word_from_abi(word_buf.as_ptr().cast::<u8>());
        OwnedElement::word(word, (**inner_spec).clone())
    };
    let com_identities =
        ResolvedComIdentities::resolve_borrowed(inner_spec, element.as_borrowed())?;
    Ok(Arc::new(OwnedIReferenceValue {
        element,
        com_identities,
    }))
}

/// Canonical WinRT collection equality for COM interface / `Object` (`IInspectable`)
/// elements, map keys, and COM-pointer struct fields:
///
/// 1. Null handling: both null are equal; null and non-null are never equal.
/// 2. `IReference<T>` value equality (when `ireference` is `Some`): extracts the
///    boxed `T` via `IReference<T>::get_Value` and compares by `T`'s semantic
///    `ElementSpec` value equality (including IEEE 754 float `+0.0 == -0.0` /
///    `NaN != NaN`, `HSTRING` content equality, and padding-ignoring structs).
/// 3. Fast path: identical raw pointers are equal.
/// 4. Canonical COM `IUnknown` identity: two distinct interface pointers or
///    tear-offs to the same WinRT object compare equal when `QueryInterface`
///    for `IID_IUnknown` returns the same canonical identity pointer.
/// 5. Explicit boxed `IPropertyValue` string equivalence (for non-`IReference`
///    `Object`/interface slots): two distinct `IPropertyValue` objects whose
///    `Type()` is `PropertyType::String` compare equal when their `HSTRING`
///    payloads are equal (supporting XAML `ResourceDictionary`
///    `IMap<Object, Object>` string-key lookups).
///
/// Panic-free even if `QueryInterface`, `IPropertyValue`, or `IReference<T>`
/// methods fail.
#[cfg(test)]
pub(crate) unsafe fn com_objects_equal(left: *mut c_void, right: *mut c_void) -> bool {
    com_objects_equal_with_spec(left, right, None)
}

unsafe fn com_objects_equal_with_spec(
    left: *mut c_void,
    right: *mut c_void,
    ireference: Option<&IReferenceValueSpec>,
) -> bool {
    if left.is_null() && right.is_null() {
        return true;
    }
    if left.is_null() || right.is_null() {
        return false;
    }
    if ireference.is_none() && left == right {
        return true;
    }
    let Ok(left_id) = ComObjectIdentity::resolve_with_spec(left, ireference) else {
        return false;
    };
    if left == right {
        return left_id.equal(&left_id);
    }
    let Ok(right_id) = ComObjectIdentity::resolve_with_spec(right, ireference) else {
        return false;
    };
    left_id.equal(&right_id)
}

// ======================================================================
// Unit tests
// ======================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MetadataTable, map::create_map_from_values, vector::create_vector_from_values};

    fn word(bytes: &[u8]) -> usize {
        let mut storage = [0; size_of::<usize>()];
        storage[..bytes.len()].copy_from_slice(bytes);
        usize::from_ne_bytes(storage)
    }

    fn assert_fields_equal(typ: &TypeHandle, left: &[u8], right: &[u8], expected: bool) {
        let plan = ElementPlan::new(typ).unwrap();
        assert_eq!(left.len(), typ.size_of());
        assert_eq!(right.len(), typ.size_of());
        let actual = unsafe {
            if plan.spec().is_libffi() {
                plan.spec().bytes_equal(left.as_ptr(), right.as_ptr())
            } else {
                plan.spec().words_equal(word(left), word(right))
            }
        };
        assert_eq!(actual, expected);
    }

    #[test]
    fn element_spec_is_send_sync_and_releases_metadata_table() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<ElementSpec>();
        assert_send_sync::<AlignedElementBuffer>();
        assert_send_sync::<ElementStorage>();
        assert_send_sync::<OwnedElement>();

        let (spec, weak) = {
            let table = MetadataTable::new();
            let typ = table.struct_type("Test.Detached", &[table.f64_type(), table.guid_type()]);
            let plan = ElementPlan::new(&typ).unwrap();
            (plan.spec().clone(), Arc::downgrade(&table))
        };
        assert!(weak.upgrade().is_none());
        assert!(spec.is_libffi());
        assert_eq!(spec.element_size(), 24);
    }

    #[test]
    fn struct_equality_ignores_nested_internal_and_tail_padding() {
        let table = MetadataTable::new();
        let internal =
            table.struct_type("Test.InternalPadding", &[table.u8_type(), table.u16_type()]);
        let tail = table.struct_type("Test.TailPadding", &[table.u16_type(), table.u8_type()]);
        for (inner, left, right, changed) in [
            (
                internal,
                [7, 0, 0x34, 0x12],
                [7, 0xff, 0x34, 0x12],
                [8, 0, 0x34, 0x12],
            ),
            (
                tail,
                [0x34, 0x12, 7, 0],
                [0x34, 0x12, 7, 0xff],
                [0x34, 0x12, 8, 0],
            ),
        ] {
            let nested = table.struct_type(&format!("Test.Nested{inner:?}"), &[inner]);
            assert_fields_equal(&nested, &left, &right, true);
            assert_fields_equal(&nested, &left, &changed, false);
            if size_of::<usize>() > left.len() {
                let plan = ElementPlan::new(&nested).unwrap();
                let mut high_bits = [0xff; size_of::<usize>()];
                high_bits[..right.len()].copy_from_slice(&right);
                assert!(unsafe {
                    plan.spec()
                        .words_equal(word(&left), usize::from_ne_bytes(high_bits))
                });
            }
        }
        let inner = table.struct_type("Test.OffsetInner", &[table.u16_type(), table.u8_type()]);
        let outer = table.struct_type(
            "Test.OffsetOuter",
            &[table.u8_type(), inner, table.u8_type()],
        );
        let left = [1, 0, 2, 3, 4, 0, 5, 0];
        let right = [1, 0xff, 2, 3, 4, 0xff, 5, 0xff];
        assert_fields_equal(&outer, &left, &right, true);
        for offset in [0, 2, 3, 4, 6] {
            let mut changed = right;
            changed[offset] ^= 1;
            assert_fields_equal(&outer, &left, &changed, false);
        }
        let large = table.struct_type(
            "Test.LargePadding",
            &[table.u8_type(), table.f64_type(), table.u8_type()],
        );
        assert_eq!(large.size_of(), 24);
        let mut a = [0u8; 24];
        let mut b = [0xffu8; 24];
        a[0] = 0x42;
        b[0] = 0x42;
        a[8..16].copy_from_slice(&0.0f64.to_ne_bytes());
        b[8..16].copy_from_slice(&(-0.0f64).to_ne_bytes());
        a[16] = 0x99;
        b[16] = 0x99;
        assert_fields_equal(&large, &a, &b, true);
        b[16] = 0x98;
        assert_fields_equal(&large, &a, &b, false);
    }

    #[test]
    fn struct_and_scalar_equality_use_floating_leaf_values_without_normalizing_bits() {
        let table = MetadataTable::new();
        let inner = table.struct_type("Test.InnerFloat", &[table.f32_type()]);
        let typ = table.struct_type("Test.NestedFloat", &[inner]);
        for target in [
            CollectionTarget::X86,
            CollectionTarget::X64,
            CollectionTarget::Arm64,
        ] {
            let plan = ElementPlan::for_target(&typ, target).unwrap();
            let nan = f32::from_bits(0x7fc0_0001);
            for (left, right, expected) in [
                (0.0f32, -0.0f32, true),
                (-0.0, 0.0, true),
                (2.0, 2.0, true),
                (2.0, 3.0, false),
                (f32::INFINITY, f32::INFINITY, true),
                (nan, nan, false),
                (nan, f32::from_bits(0x7fc0_0002), false),
            ] {
                let actual = unsafe {
                    if plan.spec().is_libffi() {
                        plan.spec()
                            .bytes_equal(left.to_ne_bytes().as_ptr(), right.to_ne_bytes().as_ptr())
                    } else {
                        plan.spec()
                            .words_equal(word(&left.to_ne_bytes()), word(&right.to_ne_bytes()))
                    }
                };
                assert_eq!(actual, expected);
            }
        }
        let f32_plan = ElementPlan::new(&table.f32_type()).unwrap();
        assert!(f32_plan.spec().is_libffi());
        assert!(unsafe {
            f32_plan.spec().bytes_equal(
                0.0f32.to_ne_bytes().as_ptr(),
                (-0.0f32).to_ne_bytes().as_ptr(),
            )
        });
        assert!(!unsafe {
            f32_plan.spec().bytes_equal(
                f32::NAN.to_ne_bytes().as_ptr(),
                f32::NAN.to_ne_bytes().as_ptr(),
            )
        });

        let f64_plan = ElementPlan::new(&table.f64_type()).unwrap();
        assert!(f64_plan.spec().is_libffi());
        assert!(unsafe {
            f64_plan.spec().bytes_equal(
                0.0f64.to_ne_bytes().as_ptr(),
                (-0.0f64).to_ne_bytes().as_ptr(),
            )
        });
        assert!(!unsafe {
            f64_plan.spec().bytes_equal(
                f64::NAN.to_ne_bytes().as_ptr(),
                f64::NAN.to_ne_bytes().as_ptr(),
            )
        });
    }

    #[test]
    fn target_abi_classification_selects_word_fast_path_or_libffi() {
        let table = MetadataTable::new();
        for typ in [table.f32_type(), table.f64_type(), table.guid_type()] {
            for target in [
                CollectionTarget::X86,
                CollectionTarget::X64,
                CollectionTarget::Arm64,
            ] {
                let plan = ElementPlan::for_target(&typ, target).unwrap();
                assert!(plan.spec().is_libffi());
            }
        }
        for typ in [table.i64_type(), table.u64_type()] {
            assert!(
                ElementPlan::for_target(&typ, CollectionTarget::X86)
                    .unwrap()
                    .spec()
                    .is_libffi()
            );
            assert!(
                !ElementPlan::for_target(&typ, CollectionTarget::X64)
                    .unwrap()
                    .spec()
                    .is_libffi()
            );
            assert!(
                !ElementPlan::for_target(&typ, CollectionTarget::Arm64)
                    .unwrap()
                    .spec()
                    .is_libffi()
            );
        }
        let point = table.struct_type(
            "Windows.Foundation.Point",
            &[table.f32_type(), table.f32_type()],
        );
        assert!(
            ElementPlan::for_target(&point, CollectionTarget::X86)
                .unwrap()
                .spec()
                .is_libffi()
        );
        assert!(
            !ElementPlan::for_target(&point, CollectionTarget::X64)
                .unwrap()
                .spec()
                .is_libffi()
        );
        assert!(
            ElementPlan::for_target(&point, CollectionTarget::Arm64)
                .unwrap()
                .spec()
                .is_libffi()
        );

        let point_int = table.struct_type(
            "Windows.Graphics.PointInt32",
            &[table.i32_type(), table.i32_type()],
        );
        assert!(
            ElementPlan::for_target(&point_int, CollectionTarget::X86)
                .unwrap()
                .spec()
                .is_libffi()
        );
        assert!(
            !ElementPlan::for_target(&point_int, CollectionTarget::X64)
                .unwrap()
                .spec()
                .is_libffi()
        );
        assert!(
            !ElementPlan::for_target(&point_int, CollectionTarget::Arm64)
                .unwrap()
                .spec()
                .is_libffi()
        );

        let odd3 = table.struct_type("Test.Odd3", &vec![table.u8_type(); 3]);
        assert!(
            !ElementPlan::for_target(&odd3, CollectionTarget::X86)
                .unwrap()
                .spec()
                .is_libffi()
        );
        assert!(
            ElementPlan::for_target(&odd3, CollectionTarget::X64)
                .unwrap()
                .spec()
                .is_libffi()
        );
        assert!(
            !ElementPlan::for_target(&odd3, CollectionTarget::Arm64)
                .unwrap()
                .spec()
                .is_libffi()
        );

        let rect = table.struct_type("Windows.Foundation.Rect", &vec![table.f32_type(); 4]);
        for target in [
            CollectionTarget::X86,
            CollectionTarget::X64,
            CollectionTarget::Arm64,
        ] {
            assert!(
                ElementPlan::for_target(&rect, target)
                    .unwrap()
                    .spec()
                    .is_libffi()
            );
        }
        assert!(ElementPlan::for_target(&rect, CollectionTarget::Unsupported).is_err());
    }

    #[test]
    fn recursive_layout_distinguishes_hfa_from_mixed_and_five_members() {
        let table = MetadataTable::new();
        for float in [table.f32_type(), table.f64_type()] {
            for count in 1..=5 {
                let inner = table.struct_type(
                    &format!("Test.Float{float:?}.{count}"),
                    &vec![float.clone(); count],
                );
                let nested = table.struct_type(
                    &format!("Test.Nested{float:?}.{count}"),
                    std::slice::from_ref(&inner),
                );
                for typ in [inner, nested] {
                    let layout = struct_layout(&typ, 0).unwrap();
                    assert_eq!(layout.homogeneous.is_some(), count <= 4);
                    let arm = ElementPlan::for_target(&typ, CollectionTarget::Arm64).unwrap();
                    assert!(arm.spec().is_libffi());
                }
            }
        }
        let mixed = table.struct_type("Test.Mixed", &[table.f32_type(), table.i32_type()]);
        assert!(struct_layout(&mixed, 0).unwrap().homogeneous.is_none());
        assert!(
            !ElementPlan::for_target(&mixed, CollectionTarget::Arm64)
                .unwrap()
                .spec()
                .is_libffi()
        );
    }

    #[test]
    fn admits_non_pod_structs_and_rejects_incomplete_or_zero_iid_fields() {
        let table = MetadataTable::new();
        for (index, (field, expected_kind)) in [
            (table.hstring(), OwnedFieldKind::HString),
            (table.object(), OwnedFieldKind::ComPointer),
            (
                table.interface(windows::Foundation::IStringable::IID),
                OwnedFieldKind::ComPointer,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let direct = table.struct_type(&format!("Test.Owned{index}"), &[field]);
            let nested = table.struct_type(
                &format!("Test.NestedOwned{index}"),
                &[table.u8_type(), direct.clone()],
            );
            for (typ, expected_offset) in [(direct, 0usize), (nested, size_of::<*mut c_void>())] {
                for target in [
                    CollectionTarget::X86,
                    CollectionTarget::X64,
                    CollectionTarget::Arm64,
                ] {
                    let plan = ElementPlan::for_target(&typ, target).unwrap();
                    assert!(plan.spec().is_libffi());
                    assert!(!plan.spec().is_pod());
                    assert_eq!(
                        plan.spec().owned_fields.as_ref(),
                        &[OwnedFieldOp {
                            offset: expected_offset,
                            kind: expected_kind,
                        }]
                    );
                }
                assert!(create_vector_from_values(&[], &typ, table.vector_iids(&typ)).is_ok());
                assert!(
                    create_map_from_values(
                        &[],
                        &typ,
                        &table.i32_type(),
                        table.map_iids(&typ, &table.i32_type())
                    )
                    .is_ok()
                );
                assert!(
                    create_map_from_values(
                        &[],
                        &table.i32_type(),
                        &typ,
                        table.map_iids(&table.i32_type(), &typ)
                    )
                    .is_ok()
                );
            }
        }
        // Zero-IID interface field inside a struct must still be rejected.
        let zero_iface = table.struct_type(
            "Test.ZeroIid",
            &[table.interface(windows_core::GUID::zeroed())],
        );
        let nested_zero = table.struct_type("Test.NestedZeroIid", &[zero_iface.clone()]);
        for typ in [zero_iface, nested_zero] {
            for target in [
                CollectionTarget::X86,
                CollectionTarget::X64,
                CollectionTarget::Arm64,
            ] {
                assert!(ElementPlan::for_target(&typ, target).is_err());
            }
            assert!(create_vector_from_values(&[], &typ, table.vector_iids(&typ)).is_err());
        }
        assert!(ElementPlan::new(&table.struct_type("Test.Empty", &[])).is_err());
        for kind in [
            TypeKind::ArrayOfIUnknown,
            TypeKind::Generic {
                piid: windows_core::GUID::zeroed(),
                arity: 1,
            },
        ] {
            assert!(ElementPlan::new(&table.make(kind)).is_err());
        }
        assert!(ElementPlan::new(&table.array(&table.i32_type())).is_err());
        let with_array_iunk = table.struct_type(
            "Test.WithArrayOfIUnknown",
            &[table.make(TypeKind::ArrayOfIUnknown)],
        );
        assert!(ElementPlan::new(&with_array_iunk).is_err());
    }

    #[test]
    fn exact_struct_identity_precedes_byte_copy() {
        let table = MetadataTable::new();
        let expected = table.struct_type("Test.Expected", &[table.u16_type(), table.u16_type()]);
        let plan = ElementPlan::new(&expected).unwrap();
        let other_table = MetadataTable::new();
        for actual in [
            table.struct_type("Test.Other", &[table.u16_type(), table.u16_type()]),
            table.struct_type("Test.Smaller", &[table.u8_type()]),
            other_table.struct_type(
                "Test.Expected",
                &[other_table.u16_type(), other_table.u16_type()],
            ),
        ] {
            let value = WinRTValue::Struct(actual.default_value());
            assert!(plan.validate_input(&value).is_err());
            assert!(
                create_vector_from_values(
                    std::slice::from_ref(&value),
                    &expected,
                    table.vector_iids(&expected)
                )
                .is_err()
            );
            assert!(
                create_map_from_values(
                    &[(WinRTValue::I32(1), value)],
                    &table.i32_type(),
                    &expected,
                    table.map_iids(&table.i32_type(), &expected)
                )
                .is_err()
            );
        }
        assert!(plan.validate_input(&WinRTValue::I32(0)).is_err());
        assert!(
            plan.validate_input(&WinRTValue::Struct(expected.default_value()))
                .is_ok()
        );
        assert!(
            ElementPlan::new(&table.i32_type())
                .unwrap()
                .validate_input(&WinRTValue::Struct(expected.default_value()))
                .is_err()
        );
    }

    #[test]
    fn checked_scalar_aliases_do_not_silently_narrow() {
        let table = MetadataTable::new();
        for (typ, good, bad) in [
            (table.i8_type(), -128, 128),
            (table.u8_type(), 255, 257),
            (table.char16_type(), 65535, 65536),
        ] {
            let plan = ElementPlan::new(&typ).unwrap();
            assert!(plan.validate_input(&WinRTValue::I32(good)).is_ok());
            assert!(plan.validate_input(&WinRTValue::I32(bad)).is_err());
            if typ.kind() != TypeKind::I8 {
                assert!(plan.validate_input(&WinRTValue::I32(-1)).is_err());
            }
        }
        assert!(
            ElementPlan::new(&table.char16_type())
                .unwrap()
                .validate_input(&WinRTValue::U16(65))
                .is_ok()
        );
        assert!(
            ElementPlan::new(&table.u16_type())
                .unwrap()
                .validate_input(&WinRTValue::I32(1))
                .is_err()
        );
        assert!(
            ElementPlan::new(&table.bool_type())
                .unwrap()
                .validate_input(&WinRTValue::I32(1))
                .is_err()
        );
        let expected = table.enum_type("Test.Enum", vec![]);
        let other = table.enum_type("Test.OtherEnum", vec![]);
        let plan = ElementPlan::new(&expected).unwrap();
        assert!(plan.validate_input(&WinRTValue::I32(i32::MAX)).is_ok());
        assert!(
            plan.validate_input(&WinRTValue::Enum {
                value: 7,
                type_handle: expected
            })
            .is_ok()
        );
        assert!(
            plan.validate_input(&WinRTValue::Enum {
                value: 7,
                type_handle: other
            })
            .is_err()
        );
    }

    #[test]
    fn com_objects_equal_enforces_canonical_iunknown_boxed_string_and_qi_failure_safety() {
        use crate::com_helpers::E_FAIL;
        use windows::Foundation::{IStringable, PropertyValue, Uri};

        crate::test_apartment::initialize_mta();

        // 1. Null and identical-pointer fast paths.
        assert!(unsafe { com_objects_equal(std::ptr::null_mut(), std::ptr::null_mut()) });

        let uri_a = Uri::CreateUri(windows_core::h!("https://example.com/same")).unwrap();
        let uri_b = Uri::CreateUri(windows_core::h!("https://example.com/same")).unwrap();
        let stringable_a: IStringable = uri_a.cast().unwrap();
        assert_ne!(
            uri_a.as_raw(),
            stringable_a.as_raw(),
            "Uri default interface and IStringable should have distinct raw pointers"
        );

        assert!(!unsafe { com_objects_equal(uri_a.as_raw(), std::ptr::null_mut()) });
        assert!(!unsafe { com_objects_equal(std::ptr::null_mut(), uri_a.as_raw()) });
        assert!(unsafe { com_objects_equal(uri_a.as_raw(), uri_a.as_raw()) });

        // 2. Canonical COM IUnknown identity: distinct interfaces on the same Uri match.
        assert!(unsafe { com_objects_equal(uri_a.as_raw(), stringable_a.as_raw()) });
        assert!(unsafe { com_objects_equal(stringable_a.as_raw(), uri_a.as_raw()) });

        // Distinct WinRT objects with identical state do NOT compare equal.
        assert!(!unsafe { com_objects_equal(uri_a.as_raw(), uri_b.as_raw()) });

        // 3. Explicit boxed IPropertyValue string equivalence (PropertyType::String only).
        let box_s1 = PropertyValue::CreateString(windows_core::h!("resource-key")).unwrap();
        let box_s2 = PropertyValue::CreateString(windows_core::h!("resource-key")).unwrap();
        let box_s3 = PropertyValue::CreateString(windows_core::h!("other-key")).unwrap();
        let box_empty1 = PropertyValue::CreateString(windows_core::h!("")).unwrap();
        let box_empty2 = PropertyValue::CreateString(windows_core::h!("")).unwrap();
        assert_ne!(box_s1.as_raw(), box_s2.as_raw());
        assert!(unsafe { com_objects_equal(box_s1.as_raw(), box_s2.as_raw()) });
        assert!(!unsafe { com_objects_equal(box_s1.as_raw(), box_s3.as_raw()) });
        assert!(unsafe { com_objects_equal(box_empty1.as_raw(), box_empty2.as_raw()) });
        assert!(!unsafe { com_objects_equal(box_empty1.as_raw(), std::ptr::null_mut()) });
        assert!(!unsafe { com_objects_equal(box_s1.as_raw(), uri_a.as_raw()) });

        // Non-string IPropertyValue instances compare only by canonical COM identity.
        let box_i1 = PropertyValue::CreateInt32(42).unwrap();
        let box_i2 = PropertyValue::CreateInt32(42).unwrap();
        assert_ne!(box_i1.as_raw(), box_i2.as_raw());
        assert!(!unsafe { com_objects_equal(box_i1.as_raw(), box_i2.as_raw()) });
        assert!(unsafe { com_objects_equal(box_i1.as_raw(), box_i1.as_raw()) });

        // 4. Panic-free behavior when QueryInterface fails or returns S_OK with null *ppv.
        #[repr(C)]
        struct BrokenVtbl {
            qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
            add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
            release: unsafe extern "system" fn(*mut c_void) -> u32,
        }
        #[repr(C)]
        struct BrokenCom {
            vtbl: *const BrokenVtbl,
        }
        unsafe extern "system" fn qi_fail(
            _: *mut c_void,
            _: *const GUID,
            ppv: *mut *mut c_void,
        ) -> HRESULT {
            if !ppv.is_null() {
                *ppv = std::ptr::null_mut();
            }
            E_FAIL
        }
        unsafe extern "system" fn qi_ok_null(
            _: *mut c_void,
            _: *const GUID,
            ppv: *mut *mut c_void,
        ) -> HRESULT {
            if !ppv.is_null() {
                *ppv = std::ptr::null_mut();
            }
            crate::com_helpers::S_OK
        }
        unsafe extern "system" fn noop_ref(_: *mut c_void) -> u32 {
            1
        }
        static FAIL_VTBL: BrokenVtbl = BrokenVtbl {
            qi: qi_fail,
            add_ref: noop_ref,
            release: noop_ref,
        };
        static NULL_VTBL: BrokenVtbl = BrokenVtbl {
            qi: qi_ok_null,
            add_ref: noop_ref,
            release: noop_ref,
        };
        let mut broken_fail = BrokenCom { vtbl: &FAIL_VTBL };
        let mut broken_null = BrokenCom { vtbl: &NULL_VTBL };
        let fail_ptr = (&mut broken_fail as *mut BrokenCom).cast::<c_void>();
        let null_ptr = (&mut broken_null as *mut BrokenCom).cast::<c_void>();
        assert!(unsafe { com_objects_equal(fail_ptr, fail_ptr) });
        assert!(!unsafe { com_objects_equal(fail_ptr, null_ptr) });
        assert!(!unsafe { com_objects_equal(fail_ptr, box_s1.as_raw()) });
        assert!(!unsafe { com_objects_equal(null_ptr, uri_a.as_raw()) });

        // 5. Struct COM fields (`EqFieldKind::ComPointer`) share the exact same contract,
        //    and COM key types are explicitly excluded from MapKeyIndex.
        let table = MetadataTable::new();
        let tagged = table.struct_type("Test.TaggedObject", &[table.object(), table.i32_type()]);
        let tagged_plan = ElementPlan::new(&tagged).unwrap();
        assert!(
            !ElementPlan::new(&table.object())
                .unwrap()
                .spec()
                .supports_map_hash_index()
        );
        assert!(
            !ElementPlan::new(&table.interface(IStringable::IID))
                .unwrap()
                .spec()
                .supports_map_hash_index()
        );
        assert!(!tagged_plan.spec().supports_map_hash_index());

        let pack = |ptr: *mut c_void, tag: i32| {
            let mut bytes = vec![0u8; tagged.size_of()];
            bytes[..size_of::<*mut c_void>()].copy_from_slice(&(ptr as usize).to_ne_bytes());
            let tag_off = tagged.field_offset(1);
            bytes[tag_off..tag_off + 4].copy_from_slice(&tag.to_ne_bytes());
            bytes
        };
        let left = pack(uri_a.as_raw(), 7);
        let right_same_obj = pack(stringable_a.as_raw(), 7);
        let right_diff_tag = pack(stringable_a.as_raw(), 8);
        let right_diff_obj = pack(uri_b.as_raw(), 7);
        assert!(unsafe {
            tagged_plan
                .spec()
                .bytes_equal(left.as_ptr(), right_same_obj.as_ptr())
        });
        assert!(!unsafe {
            tagged_plan
                .spec()
                .bytes_equal(left.as_ptr(), right_diff_tag.as_ptr())
        });
        assert!(!unsafe {
            tagged_plan
                .spec()
                .bytes_equal(left.as_ptr(), right_diff_obj.as_ptr())
        });
        let left_box = pack(box_s1.as_raw(), 3);
        let right_box = pack(box_s2.as_raw(), 3);
        assert!(unsafe {
            tagged_plan
                .spec()
                .bytes_equal(left_box.as_ptr(), right_box.as_ptr())
        });
    }

    #[test]
    fn ireference_element_spec_releases_metadata_table_and_enforces_value_equality() {
        use crate::metadata_table::IREFERENCE;
        use crate::reference::box_ireference;

        crate::test_apartment::initialize_mta();

        // 1. IReference<T> ElementSpec (top-level and inside a struct) holds no Arc<MetadataTable>.
        let (ref_spec, struct_spec, weak) = {
            let table = MetadataTable::new();
            let iref_gen = table.generic(IREFERENCE, 1);
            let iref_i32 = table.parameterized(&iref_gen, &[table.i32_type()]);
            let holder = table.struct_type("Test.RefHolderDetached", &[iref_i32.clone()]);
            let ref_plan = ElementPlan::new(&iref_i32).unwrap();
            let holder_plan = ElementPlan::new(&holder).unwrap();
            assert!(!ref_plan.spec().supports_map_hash_index());
            assert!(!holder_plan.spec().supports_map_hash_index());
            (
                ref_plan.spec().clone(),
                holder_plan.spec().clone(),
                Arc::downgrade(&table),
            )
        };
        assert!(weak.upgrade().is_none());
        assert_eq!(ref_spec.com_eq_field_count(), 1);
        assert_eq!(struct_spec.com_eq_field_count(), 1);

        // 2. Invalid inner T (empty struct) inside IReference<T> fails closed.
        let table = MetadataTable::new();
        let iref_gen = table.generic(IREFERENCE, 1);
        let empty_struct = table.struct_type("Test.EmptyForRef", &[]);
        let bad_iref = table.parameterized(&iref_gen, &[empty_struct]);
        assert!(ElementPlan::new(&bad_iref).is_err());

        // 3. IReference<f64> value equality: +0.0 == -0.0, NaN != NaN (even same raw pointer),
        //    null == null, null != non-null.
        let iref_f64 = table.parameterized(&iref_gen, &[table.f64_type()]);
        let f64_plan = ElementPlan::new(&iref_f64).unwrap();
        let pos_zero = box_ireference(WinRTValue::F64(0.0), table.f64_type()).unwrap();
        let neg_zero = box_ireference(WinRTValue::F64(-0.0), table.f64_type()).unwrap();
        let nan_a = box_ireference(WinRTValue::F64(f64::NAN), table.f64_type()).unwrap();
        let nan_b = box_ireference(WinRTValue::F64(f64::NAN), table.f64_type()).unwrap();
        let p0 = pos_zero.as_object().unwrap().as_raw() as usize;
        let n0 = neg_zero.as_object().unwrap().as_raw() as usize;
        let na = nan_a.as_object().unwrap().as_raw() as usize;
        let nb = nan_b.as_object().unwrap().as_raw() as usize;
        assert_ne!(p0, n0);
        unsafe {
            assert!(f64_plan.spec().words_equal(0, 0));
            assert!(!f64_plan.spec().words_equal(0, p0));
            assert!(!f64_plan.spec().words_equal(p0, 0));
            assert!(f64_plan.spec().words_equal(p0, n0));
            assert!(!f64_plan.spec().words_equal(na, nb));
            assert!(!f64_plan.spec().words_equal(na, na));
        }

        // 4. Multi-COM-field struct mixing `Object` and `IReference<i32>` must NOT
        //    cross-reuse cached identities across distinct field slots in try_position_cached.
        let iref_i32 = table.parameterized(&iref_gen, &[table.i32_type()]);
        let mixed = table.struct_type("Test.MixedObjectAndRef", &[table.object(), iref_i32]);
        let mixed_plan = ElementPlan::new(&mixed).unwrap();
        let box7_a = box_ireference(WinRTValue::I32(7), table.i32_type()).unwrap();
        let box7_b = box_ireference(WinRTValue::I32(7), table.i32_type()).unwrap();
        let mut stored_struct = mixed.default_value();
        stored_struct
            .set_field_object(0, Some(&box7_a.as_object().unwrap()))
            .unwrap();
        stored_struct
            .set_field_object(1, Some(&box7_b.as_object().unwrap()))
            .unwrap();
        let mut storage = ElementStorage::with_capacity(mixed_plan.spec().clone(), 1).unwrap();
        let stored_val = WinRTValue::Struct(stored_struct);
        let validated = mixed_plan.validate_input(&stored_val).unwrap();
        storage.push_validated(validated).unwrap();

        // Needle places `box7_a` in field 1 (IReference<i32>) and `box7_a` in field 0 (Object).
        // Field 1 has never stored `box7_a`'s raw pointer, so try_position_cached must miss
        // (`None`) and full resolution must match by value (`box7_a` == `box7_b` as IReference<i32>)!
        let mut needle_struct = mixed.default_value();
        needle_struct
            .set_field_object(0, Some(&box7_a.as_object().unwrap()))
            .unwrap();
        needle_struct
            .set_field_object(1, Some(&box7_a.as_object().unwrap()))
            .unwrap();
        let needle_item = BorrowedItem::Bytes(needle_struct.as_ptr());
        assert_eq!(unsafe { storage.try_position_cached(needle_item) }, None);
        let resolved = unsafe { ResolvedNeedle::resolve(mixed_plan.spec(), needle_item) }.unwrap();
        assert_eq!(unsafe { storage.position(resolved.as_ref()) }, Some(0));
    }

    #[test]
    fn padded_struct_ireference_and_direct_collections_never_read_uninit_padding() {
        use crate::com_helpers::{IInspectableVtbl, S_OK};
        use crate::map::{MapVtbl, create_map_from_values};
        use crate::metadata_table::IREFERENCE;
        use crate::vector::{VectorViewVtbl, VectorVtbl, create_vector_from_values};
        use std::mem::MaybeUninit;
        use std::sync::atomic::{AtomicUsize, Ordering};

        crate::test_apartment::initialize_mta();

        #[derive(Clone, Copy)]
        enum PaddingMode {
            Uninit,
            Pattern(u8),
        }

        trait PaddedStructFields: Sized + Copy + 'static {
            fn write_only_fields(dst: *mut Self, a: u8, b: u64);
            fn new_maybe_uninit(a: u8, b: u64, mode: PaddingMode) -> MaybeUninit<Self> {
                let mut value = MaybeUninit::<Self>::uninit();
                if let PaddingMode::Pattern(pat) = mode {
                    unsafe {
                        std::ptr::write_bytes(
                            value.as_mut_ptr().cast::<u8>(),
                            pat,
                            size_of::<Self>(),
                        );
                    }
                }
                Self::write_only_fields(value.as_mut_ptr(), a, b);
                value
            }
            fn check_zero_padding_bytes(word_bytes: &[u8]);
        }

        // Size 4, align 2, 1 padding byte at offset 1 -> WordFastPath on both x64 and i686.
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct TinyPadded {
            a: u8,
            b: u16,
        }
        assert_eq!(size_of::<TinyPadded>(), 4);
        assert_eq!(align_of::<TinyPadded>(), 2);
        impl PaddedStructFields for TinyPadded {
            fn write_only_fields(dst: *mut Self, a: u8, b: u64) {
                unsafe {
                    std::ptr::addr_of_mut!((*dst).a).write(a);
                    std::ptr::addr_of_mut!((*dst).b).write(b as u16);
                }
            }
            fn check_zero_padding_bytes(word_bytes: &[u8]) {
                assert_eq!(word_bytes[1], 0);
                for &hi in &word_bytes[4..] {
                    assert_eq!(hi, 0);
                }
            }
        }

        // Size 8, align 4, 3 padding bytes at offsets 1..4 -> WordFastPath on x64, LibffiByValue on i686.
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct SmallPadded {
            a: u8,
            b: u32,
        }
        assert_eq!(size_of::<SmallPadded>(), 8);
        assert_eq!(align_of::<SmallPadded>(), 4);
        impl PaddedStructFields for SmallPadded {
            fn write_only_fields(dst: *mut Self, a: u8, b: u64) {
                unsafe {
                    std::ptr::addr_of_mut!((*dst).a).write(a);
                    std::ptr::addr_of_mut!((*dst).b).write(b as u32);
                }
            }
            fn check_zero_padding_bytes(word_bytes: &[u8]) {
                assert_eq!(&word_bytes[1..4], &[0, 0, 0]);
            }
        }

        // Size 16, align 8, 7 padding bytes at offsets 1..8 -> LibffiByValue on both x64 and i686.
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct LargePadded {
            a: u8,
            b: u64,
        }
        assert_eq!(size_of::<LargePadded>(), 16);
        assert_eq!(align_of::<LargePadded>(), 8);
        impl PaddedStructFields for LargePadded {
            fn write_only_fields(dst: *mut Self, a: u8, b: u64) {
                unsafe {
                    std::ptr::addr_of_mut!((*dst).a).write(a);
                    std::ptr::addr_of_mut!((*dst).b).write(b);
                }
            }
            fn check_zero_padding_bytes(_word_bytes: &[u8]) {}
        }

        #[repr(C)]
        struct PaddedRef<T: PaddedStructFields> {
            vtable: *const IReferenceVtbl,
            ref_count: windows_core::imp::RefCount,
            iid: GUID,
            a: u8,
            b: u64,
            mode: PaddingMode,
            drops: Arc<AtomicUsize>,
            _marker: std::marker::PhantomData<T>,
        }

        impl<T: PaddedStructFields> PaddedRef<T> {
            const VTBL: IReferenceVtbl = IReferenceVtbl {
                base: IInspectableVtbl {
                    base: windows_core::IUnknown_Vtbl {
                        QueryInterface: Self::qi,
                        AddRef: Self::add_ref,
                        Release: Self::release,
                    },
                    get_iids: Self::get_iids,
                    get_runtime_class_name: Self::get_runtime_class_name,
                    get_trust_level: Self::get_trust_level,
                },
                get_value: Self::get_value,
            };

            fn create(
                iid: GUID,
                a: u8,
                b: u64,
                mode: PaddingMode,
                drops: Arc<AtomicUsize>,
            ) -> IUnknown {
                let raw = Box::into_raw(Box::new(Self {
                    vtable: &Self::VTBL,
                    ref_count: windows_core::imp::RefCount::new(1),
                    iid,
                    a,
                    b,
                    mode,
                    drops,
                    _marker: std::marker::PhantomData,
                }));
                unsafe { IUnknown::from_raw(raw.cast::<c_void>()) }
            }

            unsafe extern "system" fn qi(
                this: *mut c_void,
                iid: *const GUID,
                ppv: *mut *mut c_void,
            ) -> HRESULT {
                if !ppv.is_null() {
                    *ppv = std::ptr::null_mut();
                }
                if this.is_null() || iid.is_null() || ppv.is_null() {
                    return E_POINTER;
                }
                let me = &*(this as *const Self);
                let iid = &*iid;
                if *iid == IUnknown::IID
                    || *iid == windows_core::IInspectable::IID
                    || *iid == me.iid
                {
                    me.ref_count.add_ref();
                    *ppv = this;
                    S_OK
                } else {
                    crate::com_helpers::E_NOINTERFACE
                }
            }

            unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
                (&*(this as *const Self)).ref_count.add_ref()
            }

            unsafe extern "system" fn release(this: *mut c_void) -> u32 {
                let rem = (&*(this as *const Self)).ref_count.release();
                if rem == 0 {
                    let boxed = Box::from_raw(this as *mut Self);
                    boxed.drops.fetch_add(1, Ordering::SeqCst);
                }
                rem
            }

            unsafe extern "system" fn get_iids(
                _: *mut c_void,
                count: *mut u32,
                iids: *mut *mut GUID,
            ) -> HRESULT {
                if !count.is_null() {
                    *count = 0;
                }
                if !iids.is_null() {
                    *iids = std::ptr::null_mut();
                }
                S_OK
            }

            unsafe extern "system" fn get_runtime_class_name(
                _: *mut c_void,
                name: *mut *mut c_void,
            ) -> HRESULT {
                if !name.is_null() {
                    *name = std::ptr::null_mut();
                }
                S_OK
            }

            unsafe extern "system" fn get_trust_level(_: *mut c_void, level: *mut i32) -> HRESULT {
                if !level.is_null() {
                    *level = 0;
                }
                S_OK
            }

            unsafe extern "system" fn get_value(this: *mut c_void, out: *mut c_void) -> HRESULT {
                if this.is_null() || out.is_null() {
                    return E_POINTER;
                }
                let me = &*(this as *const Self);
                // Construct a MaybeUninit<T> with ONLY fields written (leaving padding bytes
                // genuinely uninitialized in Uninit mode or stained in Pattern mode) and copy
                // across ABI memory just like a C++/WinRT struct copy.
                let src = T::new_maybe_uninit(me.a, me.b, me.mode);
                std::ptr::copy_nonoverlapping(
                    src.as_ptr().cast::<u8>(),
                    out.cast::<u8>(),
                    size_of::<T>(),
                );
                S_OK
            }
        }

        fn exercise_padded_struct<T: PaddedStructFields>(
            table: &Arc<MetadataTable>,
            struct_ty: &TypeHandle,
            expect_libffi: bool,
        ) {
            let plan = ElementPlan::new(struct_ty).unwrap();
            assert_eq!(plan.spec().is_libffi(), expect_libffi);
            assert_eq!(plan.spec().element_size(), size_of::<T>());

            // 1. Direct padding-safe read_word_from_abi / borrow_from_libffi / from_abi_array /
            //    position / index_of / insert / lookup / has_key on uninitialized-padding structs.
            let uninit_a = T::new_maybe_uninit(7, 0x1234, PaddingMode::Uninit);
            let pattern_aa = T::new_maybe_uninit(7, 0x1234, PaddingMode::Pattern(0xAA));
            let pattern_55 = T::new_maybe_uninit(7, 0x1234, PaddingMode::Pattern(0x55));
            let diff_val = T::new_maybe_uninit(7, 0x1235, PaddingMode::Uninit);

            if !expect_libffi {
                let word_uninit = unsafe {
                    plan.spec()
                        .read_word_from_abi(uninit_a.as_ptr().cast::<u8>())
                };
                let word_aa = unsafe {
                    plan.spec()
                        .read_word_from_abi(pattern_aa.as_ptr().cast::<u8>())
                };
                T::check_zero_padding_bytes(&word_uninit.to_ne_bytes());
                T::check_zero_padding_bytes(&word_aa.to_ne_bytes());
                assert_eq!(word_uninit, word_aa);
            }

            let borrowed_uninit =
                unsafe { plan.spec().borrow_from_libffi(uninit_a.as_ptr().cast()) };
            let borrowed_aa = unsafe { plan.spec().borrow_from_libffi(pattern_aa.as_ptr().cast()) };
            let borrowed_55 = unsafe { plan.spec().borrow_from_libffi(pattern_55.as_ptr().cast()) };
            let borrowed_diff = unsafe { plan.spec().borrow_from_libffi(diff_val.as_ptr().cast()) };

            let abi_pair = [uninit_a, diff_val];
            let storage = unsafe {
                ElementStorage::from_abi_array(
                    plan.spec().clone(),
                    abi_pair.len(),
                    abi_pair.as_ptr().cast::<u8>(),
                )
            }
            .unwrap();
            for (needle, expected) in [
                (borrowed_uninit, Some(0)),
                (borrowed_aa, Some(0)),
                (borrowed_55, Some(0)),
                (borrowed_diff, Some(1)),
            ] {
                assert_eq!(
                    unsafe { storage.try_position_cached(needle) },
                    Some(expected)
                );
                let resolved = unsafe { ResolvedNeedle::resolve(plan.spec(), needle) }.unwrap();
                assert_eq!(unsafe { storage.position(resolved.as_ref()) }, expected);
            }

            // Direct IVector<T> and IMap<T, i32> via MethodHandle + ValueTypeData with stained padding.
            let make_val = |a: u8, b: u64, pat: u8| {
                let mut data = struct_ty.default_value();
                let src = T::new_maybe_uninit(a, b, PaddingMode::Pattern(pat));
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        src.as_ptr().cast::<u8>(),
                        data.as_mut_ptr(),
                        size_of::<T>(),
                    );
                }
                WinRTValue::Struct(data)
            };
            let vec_iids = table.vector_iids(struct_ty);
            let direct_vec = create_vector_from_values(
                &[make_val(7, 0x1234, 0xAA)],
                struct_ty,
                vec_iids.clone(),
            )
            .unwrap();
            let mut vec_ptr = std::ptr::null_mut();
            unsafe { direct_vec.query(&vec_iids.vector, &mut vec_ptr) }
                .ok()
                .unwrap();
            let vec_guard = unsafe { IUnknown::from_raw(vec_ptr) };
            let vec_vtbl = unsafe { &**(vec_ptr as *const *const VectorVtbl) };
            // ReplaceAll directly from MaybeUninit ABI array with uninitialized padding bytes!
            assert_eq!(
                unsafe { (vec_vtbl.replace_all)(vec_ptr, 2, abi_pair.as_ptr().cast()) },
                S_OK
            );
            let vec_iface = table
                .register_interface(
                    &format!("IVector_Padded_{}", size_of::<T>()),
                    vec_iids.vector,
                )
                .add_method(
                    "GetAt",
                    crate::MethodSignature::new(table)
                        .add_in(table.u32_type())
                        .add_out(struct_ty.clone()),
                )
                .add_method(
                    "GetSize",
                    crate::MethodSignature::new(table).add_out(table.u32_type()),
                )
                .add_method(
                    "GetView",
                    crate::MethodSignature::new(table).add_out(table.object()),
                )
                .add_method(
                    "IndexOf",
                    crate::MethodSignature::new(table)
                        .add_in(struct_ty.clone())
                        .add_out(table.u32_type())
                        .add_out(table.bool_type()),
                );
            let idx_res = vec_iface
                .method(9)
                .unwrap()
                .invoke(vec_ptr, &[make_val(7, 0x1234, 0x55)])
                .unwrap();
            assert!(matches!(
                idx_res.as_slice(),
                [WinRTValue::U32(0), WinRTValue::Bool(true)]
            ));
            let idx_diff = vec_iface
                .method(9)
                .unwrap()
                .invoke(vec_ptr, &[make_val(7, 0x1235, 0xEE)])
                .unwrap();
            assert!(matches!(
                idx_diff.as_slice(),
                [WinRTValue::U32(1), WinRTValue::Bool(true)]
            ));
            drop((vec_guard, direct_vec));

            let map_iids = table.map_iids(struct_ty, &table.i32_type());
            let direct_map = create_map_from_values(
                &[
                    (make_val(7, 0x1234, 0xAA), WinRTValue::I32(10)),
                    (make_val(7, 0x1234, 0x55), WinRTValue::I32(20)),
                ],
                struct_ty,
                &table.i32_type(),
                map_iids.clone(),
            )
            .unwrap();
            let mut map_ptr = std::ptr::null_mut();
            unsafe { direct_map.query(&map_iids.map, &mut map_ptr) }
                .ok()
                .unwrap();
            let map_guard = unsafe { IUnknown::from_raw(map_ptr) };
            let map_iface = table
                .register_interface(&format!("IMap_Padded_{}", size_of::<T>()), map_iids.map)
                .add_method(
                    "Lookup",
                    crate::MethodSignature::new(table)
                        .add_in(struct_ty.clone())
                        .add_out(table.i32_type()),
                )
                .add_method(
                    "GetSize",
                    crate::MethodSignature::new(table).add_out(table.u32_type()),
                )
                .add_method(
                    "HasKey",
                    crate::MethodSignature::new(table)
                        .add_in(struct_ty.clone())
                        .add_out(table.bool_type()),
                )
                .add_method(
                    "GetView",
                    crate::MethodSignature::new(table).add_out(table.object()),
                )
                .add_method(
                    "Insert",
                    crate::MethodSignature::new(table)
                        .add_in(struct_ty.clone())
                        .add_in(table.i32_type())
                        .add_out(table.bool_type()),
                );
            assert!(matches!(
                map_iface
                    .method(7)
                    .unwrap()
                    .invoke(map_ptr, &[])
                    .unwrap()
                    .as_slice(),
                [WinRTValue::U32(1)]
            ));
            assert!(matches!(
                map_iface
                    .method(8)
                    .unwrap()
                    .invoke(map_ptr, &[make_val(7, 0x1234, 0x33)])
                    .unwrap()
                    .as_slice(),
                [WinRTValue::Bool(true)]
            ));
            assert!(matches!(
                map_iface
                    .method(6)
                    .unwrap()
                    .invoke(map_ptr, &[make_val(7, 0x1234, 0x33)])
                    .unwrap()
                    .as_slice(),
                [WinRTValue::I32(20)]
            ));
            assert!(matches!(
                map_iface
                    .method(10)
                    .unwrap()
                    .invoke(map_ptr, &[make_val(7, 0x1234, 0x99), WinRTValue::I32(30)])
                    .unwrap()
                    .as_slice(),
                [WinRTValue::Bool(true)]
            ));
            assert!(matches!(
                map_iface
                    .method(6)
                    .unwrap()
                    .invoke(map_ptr, &[make_val(7, 0x1234, 0x00)])
                    .unwrap()
                    .as_slice(),
                [WinRTValue::I32(30)]
            ));
            drop((map_guard, direct_map));

            // 2. IVector<IReference<T>> and IMap<IReference<T>, i32> with uninitialized-padding
            //    and pattern-stained-padding custom IReference<T> COM fixtures.
            let iref_gen = table.generic(IREFERENCE, 1);
            let iref_ty = table.parameterized(&iref_gen, std::slice::from_ref(struct_ty));
            let iref_iid = iref_ty.iid().unwrap();
            let drops = Arc::new(AtomicUsize::new(0));
            let r_uninit_1 =
                PaddedRef::<T>::create(iref_iid, 7, 0x1234, PaddingMode::Uninit, drops.clone());
            let r_uninit_2 =
                PaddedRef::<T>::create(iref_iid, 7, 0x1234, PaddingMode::Uninit, drops.clone());
            let r_pat_aa = PaddedRef::<T>::create(
                iref_iid,
                7,
                0x1234,
                PaddingMode::Pattern(0xAA),
                drops.clone(),
            );
            let r_pat_55 = PaddedRef::<T>::create(
                iref_iid,
                7,
                0x1234,
                PaddingMode::Pattern(0x55),
                drops.clone(),
            );
            let r_diff =
                PaddedRef::<T>::create(iref_iid, 7, 0x1235, PaddingMode::Uninit, drops.clone());

            let iref_vec_iids = table.vector_iids(&iref_ty);
            let iref_vec = create_vector_from_values(
                &[WinRTValue::object(r_uninit_1.clone())],
                &iref_ty,
                iref_vec_iids.clone(),
            )
            .unwrap();
            let mut iv_ptr = std::ptr::null_mut();
            unsafe { iref_vec.query(&iref_vec_iids.vector, &mut iv_ptr) }
                .ok()
                .unwrap();
            let iv_guard = unsafe { IUnknown::from_raw(iv_ptr) };
            let iv_vtbl = unsafe { &**(iv_ptr as *const *const VectorVtbl) };

            for (probe, expected_found) in [
                (&r_uninit_2, true),
                (&r_pat_aa, true),
                (&r_pat_55, true),
                (&r_diff, false),
            ] {
                let mut idx = 99u32;
                let mut found = !expected_found;
                assert_eq!(
                    unsafe { (iv_vtbl.index_of)(iv_ptr, probe.as_raw(), &mut idx, &mut found) },
                    S_OK
                );
                assert_eq!(found, expected_found);
                assert_eq!(idx, 0);
            }
            assert_eq!(unsafe { (iv_vtbl.append)(iv_ptr, r_diff.as_raw()) }, S_OK);
            let mut snap_ptr = std::ptr::null_mut();
            assert_eq!(unsafe { (iv_vtbl.get_view)(iv_ptr, &mut snap_ptr) }, S_OK);
            let snap_guard = unsafe { IUnknown::from_raw(snap_ptr) };
            let snap_vtbl = unsafe { &**(snap_ptr as *const *const VectorViewVtbl) };
            let mut idx = 0u32;
            let mut found = false;
            assert_eq!(
                unsafe { (snap_vtbl.index_of)(snap_ptr, r_pat_55.as_raw(), &mut idx, &mut found) },
                S_OK
            );
            assert!(found && idx == 0);
            drop((snap_guard, iv_guard, iref_vec));

            let iref_map_iids = table.map_iids(&iref_ty, &table.i32_type());
            let iref_map = create_map_from_values(
                &[
                    (WinRTValue::object(r_uninit_1.clone()), WinRTValue::I32(100)),
                    (WinRTValue::object(r_pat_aa.clone()), WinRTValue::I32(200)),
                ],
                &iref_ty,
                &table.i32_type(),
                iref_map_iids.clone(),
            )
            .unwrap();
            let mut im_ptr = std::ptr::null_mut();
            unsafe { iref_map.query(&iref_map_iids.map, &mut im_ptr) }
                .ok()
                .unwrap();
            let im_guard = unsafe { IUnknown::from_raw(im_ptr) };
            let im_vtbl = unsafe { &**(im_ptr as *const *const MapVtbl) };
            let mut size = 0u32;
            assert_eq!(unsafe { (im_vtbl.get_size)(im_ptr, &mut size) }, S_OK);
            assert_eq!(size, 1);

            let mut has = false;
            assert_eq!(
                unsafe { (im_vtbl.has_key)(im_ptr, r_pat_55.as_raw(), &mut has) },
                S_OK
            );
            assert!(has);
            let mut out_val = 0i32;
            assert_eq!(
                unsafe {
                    (im_vtbl.lookup)(
                        im_ptr,
                        r_uninit_2.as_raw(),
                        (&mut out_val as *mut i32).cast(),
                    )
                },
                S_OK
            );
            assert_eq!(out_val, 200);

            let mut replaced = false;
            assert_eq!(
                unsafe {
                    (im_vtbl.insert)(
                        im_ptr,
                        r_pat_55.as_raw(),
                        300usize as *mut c_void,
                        &mut replaced,
                    )
                },
                S_OK
            );
            assert!(replaced);
            assert_eq!(unsafe { (im_vtbl.get_size)(im_ptr, &mut size) }, S_OK);
            assert_eq!(size, 1);
            assert_eq!(
                unsafe {
                    (im_vtbl.lookup)(
                        im_ptr,
                        r_uninit_2.as_raw(),
                        (&mut out_val as *mut i32).cast(),
                    )
                },
                S_OK
            );
            assert_eq!(out_val, 300);

            assert_eq!(
                unsafe {
                    (im_vtbl.insert)(
                        im_ptr,
                        r_diff.as_raw(),
                        400usize as *mut c_void,
                        &mut replaced,
                    )
                },
                S_OK
            );
            assert!(!replaced);
            assert_eq!(unsafe { (im_vtbl.get_size)(im_ptr, &mut size) }, S_OK);
            assert_eq!(size, 2);

            drop((im_guard, iref_map));
            drop((r_uninit_1, r_uninit_2, r_pat_aa, r_pat_55, r_diff));
            assert_eq!(drops.load(Ordering::SeqCst), 5);
        }

        let table = MetadataTable::new();
        let tiny_ty = table.struct_type("Test.TinyPadded", &[table.u8_type(), table.u16_type()]);
        let small_ty = table.struct_type("Test.SmallPadded", &[table.u8_type(), table.u32_type()]);
        let large_ty = table.struct_type("Test.LargePadded", &[table.u8_type(), table.u64_type()]);

        exercise_padded_struct::<TinyPadded>(&table, &tiny_ty, false);
        exercise_padded_struct::<SmallPadded>(&table, &small_ty, cfg!(target_pointer_width = "32"));
        exercise_padded_struct::<LargePadded>(&table, &large_ty, true);
    }

    #[test]
    fn ireference_get_value_and_qi_failures_propagate_without_duplicate_keys() {
        use crate::com_helpers::{E_FAIL, E_NOINTERFACE, IInspectableVtbl, S_OK};
        use crate::map::{
            MapViewVtbl, MapVtbl, create_map_from_values, create_map_view_from_values,
        };
        use crate::metadata_table::IREFERENCE;
        use crate::reference::box_ireference;
        use crate::vector::{VectorViewVtbl, VectorVtbl, create_vector_from_values};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use windows::Foundation::{IReference, Uri};
        use windows_collections::IMap;

        crate::test_apartment::initialize_mta();

        // Dual-vtable IReference<i32> whose get_Value succeeds `remaining_ok` times then fails
        // with E_FAIL. Primary and secondary pointers share canonical IUnknown identity.
        #[repr(C)]
        struct FlakyRef {
            vtable_primary: *const IReferenceVtbl,
            vtable_secondary: *const IReferenceVtbl,
            ref_count: windows_core::imp::RefCount,
            iid: GUID,
            value: i32,
            ok_calls: usize,
            get_value_calls: AtomicUsize,
            drops: Arc<AtomicUsize>,
        }

        impl FlakyRef {
            const PRIMARY_VTBL: IReferenceVtbl = IReferenceVtbl {
                base: IInspectableVtbl {
                    base: windows_core::IUnknown_Vtbl {
                        QueryInterface: Self::qi_primary,
                        AddRef: Self::add_ref_primary,
                        Release: Self::release_primary,
                    },
                    get_iids: Self::get_iids,
                    get_runtime_class_name: Self::get_runtime_class_name,
                    get_trust_level: Self::get_trust_level,
                },
                get_value: Self::get_value_primary,
            };

            const SECONDARY_VTBL: IReferenceVtbl = IReferenceVtbl {
                base: IInspectableVtbl {
                    base: windows_core::IUnknown_Vtbl {
                        QueryInterface: Self::qi_secondary,
                        AddRef: Self::add_ref_secondary,
                        Release: Self::release_secondary,
                    },
                    get_iids: Self::get_iids,
                    get_runtime_class_name: Self::get_runtime_class_name,
                    get_trust_level: Self::get_trust_level,
                },
                get_value: Self::get_value_secondary,
            };

            fn create(
                iid: GUID,
                value: i32,
                ok_calls: usize,
                drops: Arc<AtomicUsize>,
            ) -> (IUnknown, *mut c_void) {
                let raw = Box::into_raw(Box::new(Self {
                    vtable_primary: &Self::PRIMARY_VTBL,
                    vtable_secondary: &Self::SECONDARY_VTBL,
                    ref_count: windows_core::imp::RefCount::new(1),
                    iid,
                    value,
                    ok_calls,
                    get_value_calls: AtomicUsize::new(0),
                    drops,
                }));
                let primary = raw.cast::<c_void>();
                let secondary = unsafe { (raw as *const *const c_void).add(1) as *mut c_void };
                (unsafe { IUnknown::from_raw(primary) }, secondary)
            }

            unsafe fn qi_common(
                me: &Self,
                identity: *mut c_void,
                iid: *const GUID,
                ppv: *mut *mut c_void,
            ) -> HRESULT {
                if !ppv.is_null() {
                    *ppv = std::ptr::null_mut();
                }
                if iid.is_null() || ppv.is_null() {
                    return E_POINTER;
                }
                let iid = &*iid;
                if *iid == IUnknown::IID
                    || *iid == windows_core::IInspectable::IID
                    || *iid == me.iid
                {
                    me.ref_count.add_ref();
                    *ppv = identity;
                    S_OK
                } else {
                    E_NOINTERFACE
                }
            }

            unsafe fn get_value_common(me: &Self, out: *mut c_void) -> HRESULT {
                if out.is_null() {
                    return E_POINTER;
                }
                let call_idx = me.get_value_calls.fetch_add(1, Ordering::SeqCst);
                if call_idx < me.ok_calls {
                    out.cast::<i32>().write_unaligned(me.value);
                    S_OK
                } else {
                    E_FAIL
                }
            }

            unsafe extern "system" fn qi_primary(
                this: *mut c_void,
                iid: *const GUID,
                ppv: *mut *mut c_void,
            ) -> HRESULT {
                Self::qi_common(&*(this as *const Self), this, iid, ppv)
            }

            unsafe extern "system" fn add_ref_primary(this: *mut c_void) -> u32 {
                (&*(this as *const Self)).ref_count.add_ref()
            }

            unsafe extern "system" fn release_primary(this: *mut c_void) -> u32 {
                let rem = (&*(this as *const Self)).ref_count.release();
                if rem == 0 {
                    let boxed = Box::from_raw(this as *mut Self);
                    boxed.drops.fetch_add(1, Ordering::SeqCst);
                }
                rem
            }

            unsafe extern "system" fn get_value_primary(
                this: *mut c_void,
                out: *mut c_void,
            ) -> HRESULT {
                Self::get_value_common(&*(this as *const Self), out)
            }

            unsafe extern "system" fn qi_secondary(
                this: *mut c_void,
                iid: *const GUID,
                ppv: *mut *mut c_void,
            ) -> HRESULT {
                let base = (this as *const *const c_void).sub(1) as *mut Self;
                Self::qi_common(&*base, base.cast::<c_void>(), iid, ppv)
            }

            unsafe extern "system" fn add_ref_secondary(this: *mut c_void) -> u32 {
                let base = (this as *const *const c_void).sub(1) as *const Self;
                (&*base).ref_count.add_ref()
            }

            unsafe extern "system" fn release_secondary(this: *mut c_void) -> u32 {
                let base = (this as *const *const c_void).sub(1) as *mut Self;
                let rem = (&*base).ref_count.release();
                if rem == 0 {
                    let boxed = Box::from_raw(base);
                    boxed.drops.fetch_add(1, Ordering::SeqCst);
                }
                rem
            }

            unsafe extern "system" fn get_value_secondary(
                this: *mut c_void,
                out: *mut c_void,
            ) -> HRESULT {
                let base = (this as *const *const c_void).sub(1) as *const Self;
                Self::get_value_common(&*base, out)
            }

            unsafe extern "system" fn get_iids(
                _: *mut c_void,
                count: *mut u32,
                iids: *mut *mut GUID,
            ) -> HRESULT {
                if !count.is_null() {
                    *count = 0;
                }
                if !iids.is_null() {
                    *iids = std::ptr::null_mut();
                }
                S_OK
            }

            unsafe extern "system" fn get_runtime_class_name(
                _: *mut c_void,
                name: *mut *mut c_void,
            ) -> HRESULT {
                if !name.is_null() {
                    *name = std::ptr::null_mut();
                }
                S_OK
            }

            unsafe extern "system" fn get_trust_level(_: *mut c_void, level: *mut i32) -> HRESULT {
                if !level.is_null() {
                    *level = 0;
                }
                S_OK
            }
        }

        let table = MetadataTable::new();
        let iref_i32 = table.parameterized(&table.generic(IREFERENCE, 1), &[table.i32_type()]);
        let iref_iid = iref_i32.iid().unwrap();
        let map_iids = table.map_iids(&iref_i32, &table.i32_type());
        let vec_iids = table.vector_iids(&iref_i32);

        // 1. create_map_from_values([(r, 1), (r, 2)]) and create_map_view_from_values([(r, 1), (r, 2)])
        //    must return Err(E_FAIL) when the 2nd get_Value fails (no duplicate keys, no leaks).
        {
            let drops = Arc::new(AtomicUsize::new(0));
            let (r, _) = FlakyRef::create(iref_iid, 7, 1, drops.clone());
            let err = create_map_from_values(
                &[
                    (WinRTValue::object(r.clone()), WinRTValue::I32(1)),
                    (WinRTValue::object(r.clone()), WinRTValue::I32(2)),
                ],
                &iref_i32,
                &table.i32_type(),
                map_iids.clone(),
            )
            .unwrap_err();
            let Error::WindowsError(win_err) = err else {
                panic!("expected WindowsError(E_FAIL), got {err:?}");
            };
            assert_eq!(win_err.code(), E_FAIL);
            drop(r);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
        {
            let drops = Arc::new(AtomicUsize::new(0));
            let (r, _) = FlakyRef::create(iref_iid, 7, 1, drops.clone());
            let err = create_map_view_from_values(
                &[
                    (WinRTValue::object(r.clone()), WinRTValue::I32(1)),
                    (WinRTValue::object(r.clone()), WinRTValue::I32(2)),
                ],
                &iref_i32,
                &table.i32_type(),
                map_iids.clone(),
            )
            .unwrap_err();
            let Error::WindowsError(win_err) = err else {
                panic!("expected WindowsError(E_FAIL), got {err:?}");
            };
            assert_eq!(win_err.code(), E_FAIL);
            drop(r);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }

        // 2. Insert(r_primary, 1) succeeds (Size == 1), then Insert(r_secondary, 2) on the same
        //    COM object returns E_FAIL and leaves the map unchanged with zero duplicate keys.
        let drops_primary = Arc::new(AtomicUsize::new(0));
        let drops_fail = Arc::new(AtomicUsize::new(0));
        let (r_primary, r_secondary) = FlakyRef::create(iref_iid, 7, 1, drops_primary.clone());
        let (r_always_fail, _) = FlakyRef::create(iref_iid, 7, 0, drops_fail.clone());
        let box7 = box_ireference(WinRTValue::I32(7), table.i32_type()).unwrap();

        let raw_map =
            create_map_from_values(&[], &iref_i32, &table.i32_type(), map_iids.clone()).unwrap();
        let map: IMap<IReference<i32>, i32> = raw_map.cast().unwrap();
        let mut map_ptr = std::ptr::null_mut();
        unsafe { raw_map.query(&map_iids.map, &mut map_ptr) }
            .ok()
            .unwrap();
        let map_guard = unsafe { IUnknown::from_raw(map_ptr) };
        let map_vtbl = unsafe { &**(map_ptr as *const *const MapVtbl) };

        // Empty-map Insert with failing get_Value fails closed and leaves map empty.
        let mut replaced = true;
        assert_eq!(
            unsafe {
                (map_vtbl.insert)(
                    map_ptr,
                    r_always_fail.as_raw(),
                    99usize as *mut c_void,
                    &mut replaced,
                )
            },
            E_FAIL
        );
        assert_eq!(map.Size().unwrap(), 0);

        // First insert succeeds with get_Value -> Ok(7).
        assert_eq!(
            unsafe {
                (map_vtbl.insert)(
                    map_ptr,
                    r_primary.as_raw(),
                    std::ptr::without_provenance_mut(1),
                    &mut replaced,
                )
            },
            S_OK
        );
        assert!(!replaced);
        assert_eq!(map.Size().unwrap(), 1);

        // Second insert via distinct interface pointer on the SAME object triggers 2nd get_Value
        // -> E_FAIL, leaving Size == 1 and value == 1 with zero duplicate keys!
        assert_eq!(
            unsafe {
                (map_vtbl.insert)(map_ptr, r_secondary, 2usize as *mut c_void, &mut replaced)
            },
            E_FAIL
        );
        assert_eq!(map.Size().unwrap(), 1);
        let mut out_val = 0i32;
        assert_eq!(
            unsafe {
                (map_vtbl.lookup)(
                    map_ptr,
                    box7.as_object().unwrap().as_raw(),
                    (&mut out_val as *mut i32).cast(),
                )
            },
            S_OK
        );
        assert_eq!(out_val, 1);

        // First() iteration yields exactly 1 entry (zero duplicate keys).
        let iter = map.First().unwrap();
        assert!(iter.HasCurrent().unwrap());
        assert_eq!(iter.Current().unwrap().Value().unwrap(), 1);
        assert!(!iter.MoveNext().unwrap());
        drop(iter);

        // HasKey / Lookup / Remove on IMap and IMapView propagate E_FAIL on failing get_Value.
        let mut has = true;
        assert_eq!(
            unsafe { (map_vtbl.has_key)(map_ptr, r_always_fail.as_raw(), &mut has) },
            E_FAIL
        );
        assert_eq!(
            unsafe {
                (map_vtbl.lookup)(
                    map_ptr,
                    r_always_fail.as_raw(),
                    (&mut out_val as *mut i32).cast(),
                )
            },
            E_FAIL
        );
        assert_eq!(
            unsafe { (map_vtbl.remove)(map_ptr, r_always_fail.as_raw()) },
            E_FAIL
        );
        assert_eq!(map.Size().unwrap(), 1);

        let mut view_ptr = std::ptr::null_mut();
        assert_eq!(unsafe { (map_vtbl.get_view)(map_ptr, &mut view_ptr) }, S_OK);
        let view_guard = unsafe { IUnknown::from_raw(view_ptr) };
        let view_vtbl = unsafe { &**(view_ptr as *const *const MapViewVtbl) };
        assert_eq!(
            unsafe { (view_vtbl.has_key)(view_ptr, r_always_fail.as_raw(), &mut has) },
            E_FAIL
        );
        assert_eq!(
            unsafe {
                (view_vtbl.lookup)(
                    view_ptr,
                    r_always_fail.as_raw(),
                    (&mut out_val as *mut i32).cast(),
                )
            },
            E_FAIL
        );

        // Cached exact-pointer re-insert on r_primary replaces cleanly without duplicating keys.
        assert_eq!(
            unsafe {
                (map_vtbl.insert)(
                    map_ptr,
                    r_primary.as_raw(),
                    2usize as *mut c_void,
                    &mut replaced,
                )
            },
            S_OK
        );
        assert!(replaced);
        assert_eq!(map.Size().unwrap(), 1);
        assert_eq!(
            unsafe {
                (map_vtbl.lookup)(
                    map_ptr,
                    r_primary.as_raw(),
                    (&mut out_val as *mut i32).cast(),
                )
            },
            S_OK
        );
        assert_eq!(out_val, 2);

        // 3. IVector<IReference<i32>> and IVectorView<IReference<i32>> propagate E_FAIL without
        //    mutating the vector.
        let vec_err = create_vector_from_values(
            &[WinRTValue::object(r_always_fail.clone())],
            &iref_i32,
            vec_iids.clone(),
        )
        .unwrap_err();
        let Error::WindowsError(vec_win_err) = vec_err else {
            panic!("expected WindowsError(E_FAIL), got {vec_err:?}");
        };
        assert_eq!(vec_win_err.code(), E_FAIL);

        let raw_vec =
            create_vector_from_values(std::slice::from_ref(&box7), &iref_i32, vec_iids.clone())
                .unwrap();
        let mut vec_ptr = std::ptr::null_mut();
        unsafe { raw_vec.query(&vec_iids.vector, &mut vec_ptr) }
            .ok()
            .unwrap();
        let vec_guard = unsafe { IUnknown::from_raw(vec_ptr) };
        let vec_vtbl = unsafe { &**(vec_ptr as *const *const VectorVtbl) };

        let mut idx = 0u32;
        let mut found = false;
        assert_eq!(
            unsafe { (vec_vtbl.index_of)(vec_ptr, r_always_fail.as_raw(), &mut idx, &mut found) },
            E_FAIL
        );
        assert_eq!(
            unsafe { (vec_vtbl.append)(vec_ptr, r_always_fail.as_raw()) },
            E_FAIL
        );
        assert_eq!(
            unsafe { (vec_vtbl.insert_at)(vec_ptr, 0, r_always_fail.as_raw()) },
            E_FAIL
        );
        assert_eq!(
            unsafe { (vec_vtbl.set_at)(vec_ptr, 0, r_always_fail.as_raw()) },
            E_FAIL
        );
        let bad_replace = [box7.as_object().unwrap().as_raw(), r_always_fail.as_raw()];
        assert_eq!(
            unsafe { (vec_vtbl.replace_all)(vec_ptr, 2, bad_replace.as_ptr()) },
            E_FAIL
        );
        let mut vec_size = 0u32;
        assert_eq!(unsafe { (vec_vtbl.get_size)(vec_ptr, &mut vec_size) }, S_OK);
        assert_eq!(vec_size, 1);

        let mut vec_view_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (vec_vtbl.get_view)(vec_ptr, &mut vec_view_ptr) },
            S_OK
        );
        let vec_view_guard = unsafe { IUnknown::from_raw(vec_view_ptr) };
        let vec_view_vtbl = unsafe { &**(vec_view_ptr as *const *const VectorViewVtbl) };
        assert_eq!(
            unsafe {
                (vec_view_vtbl.index_of)(vec_view_ptr, r_always_fail.as_raw(), &mut idx, &mut found)
            },
            E_FAIL
        );

        // 4. Non-IReference COM objects in an IReference<i32> slot fail closed with E_NOINTERFACE
        //    (including QI returning S_OK with null *ppv), while null remains a valid None value.
        let uri = Uri::CreateUri(windows_core::h!("https://example.com/not-iref")).unwrap();
        assert_eq!(
            unsafe {
                (map_vtbl.insert)(map_ptr, uri.as_raw(), 5usize as *mut c_void, &mut replaced)
            },
            E_NOINTERFACE
        );
        assert_eq!(
            unsafe { (map_vtbl.has_key)(map_ptr, uri.as_raw(), &mut has) },
            E_NOINTERFACE
        );
        assert_eq!(
            unsafe { (map_vtbl.lookup)(map_ptr, uri.as_raw(), (&mut out_val as *mut i32).cast()) },
            E_NOINTERFACE
        );
        assert_eq!(
            unsafe { (map_vtbl.remove)(map_ptr, uri.as_raw()) },
            E_NOINTERFACE
        );
        assert_eq!(
            unsafe { (vec_vtbl.append)(vec_ptr, uri.as_raw()) },
            E_NOINTERFACE
        );
        assert_eq!(
            unsafe { (vec_vtbl.index_of)(vec_ptr, uri.as_raw(), &mut idx, &mut found) },
            E_NOINTERFACE
        );
        assert_eq!(map.Size().unwrap(), 1);
        assert_eq!(unsafe { (vec_vtbl.get_size)(vec_ptr, &mut vec_size) }, S_OK);
        assert_eq!(vec_size, 1);

        // Broken COM object whose QI returns S_OK with null *ppv -> E_NOINTERFACE.
        // Broken COM object whose QI returns E_FAIL with non-null *ppv -> releases *ppv & E_FAIL.
        #[repr(C)]
        struct BrokenQiObj {
            vtbl: *const windows_core::IUnknown_Vtbl,
            ref_count: windows_core::imp::RefCount,
            return_hr: HRESULT,
            write_self: bool,
            drops: Arc<AtomicUsize>,
        }
        impl BrokenQiObj {
            const VTBL: windows_core::IUnknown_Vtbl = windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi,
                AddRef: Self::add_ref,
                Release: Self::release,
            };
            fn create(return_hr: HRESULT, write_self: bool, drops: Arc<AtomicUsize>) -> IUnknown {
                let raw = Box::into_raw(Box::new(Self {
                    vtbl: &Self::VTBL,
                    ref_count: windows_core::imp::RefCount::new(1),
                    return_hr,
                    write_self,
                    drops,
                }));
                unsafe { IUnknown::from_raw(raw.cast::<c_void>()) }
            }
            unsafe extern "system" fn qi(
                this: *mut c_void,
                _: *const GUID,
                ppv: *mut *mut c_void,
            ) -> HRESULT {
                let me = &*(this as *const Self);
                if !ppv.is_null() {
                    if me.write_self {
                        me.ref_count.add_ref();
                        *ppv = this;
                    } else {
                        *ppv = std::ptr::null_mut();
                    }
                }
                me.return_hr
            }
            unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
                (&*(this as *const Self)).ref_count.add_ref()
            }
            unsafe extern "system" fn release(this: *mut c_void) -> u32 {
                let rem = (&*(this as *const Self)).ref_count.release();
                if rem == 0 {
                    let boxed = Box::from_raw(this as *mut Self);
                    boxed.drops.fetch_add(1, Ordering::SeqCst);
                }
                rem
            }
        }
        let broken_drops = Arc::new(AtomicUsize::new(0));
        let ok_null = BrokenQiObj::create(S_OK, false, broken_drops.clone());
        let err_nonnull = BrokenQiObj::create(E_FAIL, true, broken_drops.clone());
        let iref_plan = ElementPlan::new(&iref_i32).unwrap();
        let ref_spec = iref_plan.spec().com_eq_fields[0]
            .ireference
            .as_deref()
            .unwrap();
        assert_eq!(
            unsafe { ComObjectIdentity::resolve_with_spec(ok_null.as_raw(), Some(ref_spec)) }
                .unwrap_err(),
            E_NOINTERFACE
        );
        assert_eq!(
            unsafe { ComObjectIdentity::resolve_with_spec(err_nonnull.as_raw(), Some(ref_spec)) }
                .unwrap_err(),
            E_FAIL
        );
        drop((ok_null, err_nonnull));
        assert_eq!(broken_drops.load(Ordering::SeqCst), 2);

        // Null in an IReference<i32> slot remains a valid None value.
        assert_eq!(
            unsafe {
                (map_vtbl.insert)(
                    map_ptr,
                    std::ptr::null_mut(),
                    77usize as *mut c_void,
                    &mut replaced,
                )
            },
            S_OK
        );
        assert!(!replaced);
        assert_eq!(map.Size().unwrap(), 2);

        drop((
            vec_view_guard,
            vec_guard,
            raw_vec,
            view_guard,
            map_guard,
            map,
            raw_map,
            r_primary,
            r_always_fail,
        ));
        assert_eq!(drops_primary.load(Ordering::SeqCst), 1, "r_primary leaked");
        assert_eq!(drops_fail.load(Ordering::SeqCst), 1, "r_always_fail leaked");
    }

    #[test]
    fn collections_reject_wrong_arity_and_nested_wrong_arity_generics_without_panicking() {
        use crate::map::{create_map_value_from_values, create_map_view_value_from_values};
        use crate::metadata_table::{IMAP, IREFERENCE, IVECTOR};
        use crate::vector::create_vector_value_from_values;

        let table = MetadataTable::new();
        let u = table.i32_type();
        let control_map_iids = table.map_iids(&u, &u);
        let control_vec_iids = table.vector_iids(&u);

        let bad_ivector = table.parameterized(&table.generic(IVECTOR, 2), &[u.clone(), u.clone()]);
        let wrap = |t: &TypeHandle| {
            table.parameterized(&table.generic(IVECTOR, 1), std::slice::from_ref(t))
        };
        let wrap1 = wrap(&bad_ivector);
        let wrap2 = wrap(&wrap1);
        let bad_imap = table.parameterized(&table.generic(IMAP, 1), std::slice::from_ref(&u));
        let bad_iref = table.parameterized(&table.generic(IREFERENCE, 2), &[u.clone(), u.clone()]);
        let struct_with_bad = table.struct_type("Test.CollectionBadStruct", &[bad_imap.clone()]);
        let zero_iface = table.interface(GUID::zeroed());
        let struct_with_zero_iid = table.struct_type(
            "Test.CollectionZeroIidField",
            std::slice::from_ref(&zero_iface),
        );
        let zero_in_param = table.parameterized(
            &table.generic(IVECTOR, 1),
            std::slice::from_ref(&zero_iface),
        );

        let assert_unsupported = |res: Result<WinRTValue>, expected: TypeKind, label: &str| {
            let err = res.expect_err(label);
            assert!(
                matches!(err, Error::UnsupportedCollectionElement(kind) if kind == expected),
                "{label}: expected Error::UnsupportedCollectionElement({expected:?}), got {err:?}"
            );
        };

        for bad in [
            &bad_ivector,
            &wrap1,
            &wrap2,
            &bad_imap,
            &bad_iref,
            &struct_with_bad,
            &zero_iface,
            &struct_with_zero_iid,
            &zero_in_param,
        ] {
            let expected = bad.kind();
            assert!(
                matches!(
                    ElementPlan::new(bad),
                    Err(Error::UnsupportedCollectionElement(kind)) if kind == expected
                ),
                "ElementPlan::new must return UnsupportedCollectionElement for {expected:?}"
            );

            // Element-plan validation runs before IID comparison, so passing valid
            // control IIDs tests constructor rejection without invoking legacy
            // `table.map_iids(bad, ...)` / `table.vector_iids(bad)`.
            assert_unsupported(
                create_map_value_from_values(&[], bad, &u, control_map_iids.clone()),
                expected,
                "create_map_value_from_values(bad key)",
            );
            assert_unsupported(
                create_map_view_value_from_values(&[], bad, &u, control_map_iids.clone()),
                expected,
                "create_map_view_value_from_values(bad key)",
            );

            assert_unsupported(
                create_map_value_from_values(&[], &u, bad, control_map_iids.clone()),
                expected,
                "create_map_value_from_values(bad value)",
            );
            assert_unsupported(
                create_map_view_value_from_values(&[], &u, bad, control_map_iids.clone()),
                expected,
                "create_map_view_value_from_values(bad value)",
            );

            assert_unsupported(
                create_vector_value_from_values(&[], bad, control_vec_iids.clone()),
                expected,
                "create_vector_value_from_values(bad elem)",
            );
        }
    }
}
