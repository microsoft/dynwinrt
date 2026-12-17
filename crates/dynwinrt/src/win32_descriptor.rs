// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Language-neutral flat Win32 aggregate and function specification parsing,
//! strict layout/ABI validation, precompiled field-offset tables, libffi type
//! construction, and bounded descriptor caching.

use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    sync::{Arc, LazyLock, Mutex, Weak},
};

use libffi::middle::Type as FfiType;

use super::{
    AggregateResultField, CallContract, CallPlan, CallPlanSpec, CallingConvention, Cleanup,
    Delivery, Direction, MAX_NATIVE_AGGREGATE_SIZE, NativeAggregateBuffer, NativeAggregateLayout,
    NativeAggregatePointerLayout, OwnedResource, Parameter, ResultOwnership, ResultPolicy,
    ResultTarget, SuccessRule, Type, Value, invalid_argument, out_of_memory,
};
use crate::result::Result;

pub const MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH: usize = 1024 * 1024;
pub const MAX_NATIVE_AGGREGATE_NESTING_DEPTH: usize = 24;
pub const MAX_NATIVE_AGGREGATE_FIELDS: usize = 4096;
pub const MAX_WIN32_NAME_LENGTH: usize = 1024;
pub const MAX_WIN32_PARAMETERS: usize = 1024;

const MAX_CACHED_DESCRIPTORS: usize = 512;
const MAX_CACHEABLE_DESCRIPTOR_BYTES: usize = 64 * 1024;

pub const FUNCTION_SPEC_KEYS: &[&str] = &[
    "dll",
    "entryPoint",
    "parameters",
    "returnType",
    "returnCleanup",
    "successRule",
    "captureLastError",
    "callingConvention",
    "returnAggregateDescriptor",
    "callContractDescriptor",
];

pub const PARAMETER_SPEC_KEYS: &[&str] = &[
    "type",
    "direction",
    "nullable",
    "cleanup",
    "consumesResource",
    "resourceCleanup",
    "aggregateDescriptor",
    "pointeeDescriptor",
];

const ROOT_DESCRIPTOR_KEYS: &[&str] = &["name", "kind", "outputFields", "x86", "x64", "arm64"];
const LAYOUT_KEYS: &[&str] = &["size", "alignment", "fields"];
const FIELD_KEYS: &[&str] = &["name", "offset", "count", "type"];

/// Returns the canonical architecture key (`"x86"`, `"x64"`, or `"arm64"`) for
/// the current compilation target.
pub fn host_architecture() -> Result<&'static str> {
    #[cfg(target_arch = "x86")]
    {
        Ok("x86")
    }
    #[cfg(target_arch = "x86_64")]
    {
        Ok("x64")
    }
    #[cfg(target_arch = "aarch64")]
    {
        Ok("arm64")
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
    {
        Err(invalid_argument(
            "flat Win32 native aggregates support only x86, x64, and ARM64",
        ))
    }
}

fn arch_pointer_size(architecture: &str) -> Result<usize> {
    match architecture {
        "x86" => Ok(4),
        "x64" | "arm64" => Ok(8),
        _ => Err(invalid_argument(&format!(
            "Unsupported flat Win32 architecture `{architecture}`"
        ))),
    }
}

pub fn parse_type(value: &str) -> Result<Type> {
    match value.to_ascii_lowercase().as_str() {
        "bool32" | "bool" => Ok(Type::Bool32),
        "i8" => Ok(Type::I8),
        "u8" => Ok(Type::U8),
        "i16" => Ok(Type::I16),
        "u16" | "char16" => Ok(Type::U16),
        "i32" => Ok(Type::I32),
        "u32" => Ok(Type::U32),
        "i64" => Ok(Type::I64),
        "u64" => Ok(Type::U64),
        "f32" => Ok(Type::F32),
        "f64" => Ok(Type::F64),
        "pointer" | "ptr" => Ok(Type::Pointer),
        "functionpointer" | "function_pointer" => Ok(Type::FunctionPointer),
        "handle" => Ok(Type::Handle),
        "ownedwidestring" | "owned_wide_string" => Ok(Type::OwnedWideString),
        "ownedansistring" | "owned_ansi_string" => Ok(Type::OwnedAnsiString),
        _ => Err(invalid_argument(&format!(
            "Unsupported flat Win32 ABI type `{value}`"
        ))),
    }
}

pub fn parse_direction(value: &str) -> Result<Direction> {
    match value.to_ascii_lowercase().as_str() {
        "in" => Ok(Direction::In),
        "out" => Ok(Direction::Out),
        "inout" | "in_out" | "in,out" => Ok(Direction::InOut),
        _ => Err(invalid_argument(&format!(
            "Unsupported flat Win32 parameter direction `{value}`"
        ))),
    }
}

pub fn parse_cleanup(value: &str) -> Result<Cleanup> {
    match value.to_ascii_lowercase().as_str() {
        "none" => Ok(Cleanup::None),
        "closehandle" => Ok(Cleanup::CloseHandle),
        "regclosekey" => Ok(Cleanup::RegCloseKey),
        "localfree" => Ok(Cleanup::LocalFree),
        "globalfree" => Ok(Cleanup::GlobalFree),
        "freelibrary" => Ok(Cleanup::FreeLibrary),
        "closeservicehandle" => Ok(Cleanup::CloseServiceHandle),
        "cotaskmemfree" => Ok(Cleanup::CoTaskMemFree),
        "credfree" => Ok(Cleanup::CredFree),
        "closesocket" => Ok(Cleanup::CloseSocket),
        "findclose" => Ok(Cleanup::FindClose),
        "destroywindow" => Ok(Cleanup::DestroyWindow),
        "destroyicon" => Ok(Cleanup::DestroyIcon),
        "destroymenu" => Ok(Cleanup::DestroyMenu),
        "deleteobject" => Ok(Cleanup::DeleteObject),
        "deletedc" => Ok(Cleanup::DeleteDC),
        "certclosestore" => Ok(Cleanup::CertCloseStore),
        "unmapviewoffile" => Ok(Cleanup::UnmapViewOfFile),
        "netapibufferfree" => Ok(Cleanup::NetApiBufferFree),
        "gdipdeletegraphics" => Ok(Cleanup::GdipDeleteGraphics),
        "gdipdisposeimage" => Ok(Cleanup::GdipDisposeImage),
        "gdipdeletepen" => Ok(Cleanup::GdipDeletePen),
        "gdipdeletebrush" => Ok(Cleanup::GdipDeleteBrush),
        "gdipdeletepath" => Ok(Cleanup::GdipDeletePath),
        "gdipdeletepathiter" => Ok(Cleanup::GdipDeletePathIter),
        "gdipdeletematrix" => Ok(Cleanup::GdipDeleteMatrix),
        "gdipdeleteregion" => Ok(Cleanup::GdipDeleteRegion),
        "gdipdeletefont" => Ok(Cleanup::GdipDeleteFont),
        "gdipdeletefontfamily" => Ok(Cleanup::GdipDeleteFontFamily),
        "gdipdeletestringformat" => Ok(Cleanup::GdipDeleteStringFormat),
        "gdipdisposeimageattributes" => Ok(Cleanup::GdipDisposeImageAttributes),
        "gdipdeletecustomlinecap" => Ok(Cleanup::GdipDeleteCustomLineCap),
        "gdipdeletecachedbitmap" => Ok(Cleanup::GdipDeleteCachedBitmap),
        "gdipdeleteeffect" => Ok(Cleanup::GdipDeleteEffect),
        _ => Err(invalid_argument(&format!(
            "Unsupported flat Win32 cleanup `{value}`"
        ))),
    }
}

pub fn parse_success_rule(value: &str) -> Result<SuccessRule> {
    match value.to_ascii_lowercase().as_str() {
        "always" => Ok(SuccessRule::Always),
        "zero" | "returnzero" => Ok(SuccessRule::ReturnZero),
        "nonzero" | "returnnonzero" => Ok(SuccessRule::ReturnNonZero),
        "nonnull" | "returnnonnull" => Ok(SuccessRule::ReturnNonNull),
        "hresult" | "hresultsucceeded" => Ok(SuccessRule::HResultSucceeded),
        "signednonnegative" | "nonnegative" => Ok(SuccessRule::SignedNonNegative),
        "validhandle" | "returnvalidhandle" => Ok(SuccessRule::ReturnValidHandle),
        "validsocket" | "returnvalidsocket" => Ok(SuccessRule::ReturnValidSocket),
        _ => Err(invalid_argument(&format!(
            "Unsupported flat Win32 success rule `{value}`"
        ))),
    }
}

pub fn parse_calling_convention(value: &str) -> Result<CallingConvention> {
    match value.to_ascii_lowercase().as_str() {
        "system" | "winapi" => Ok(CallingConvention::System),
        "cdecl" | "c" => Ok(CallingConvention::Cdecl),
        _ => Err(invalid_argument(&format!(
            "Unsupported flat Win32 calling convention `{value}`"
        ))),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AggregateKind {
    Struct,
    Union,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldKind {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    Isize,
    Usize,
    F32,
    F64,
    Guid,
    Pointer {
        cleanup: Cleanup,
    },
    Handle {
        cleanup: Cleanup,
    },
    Struct {
        name: Option<String>,
        layout: Arc<NestedAggregateLayout>,
    },
    Union {
        name: Option<String>,
        layout: Arc<NestedAggregateLayout>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NestedAggregateLayout {
    pub kind: AggregateKind,
    pub size: usize,
    pub alignment: usize,
    pub fields: Vec<FieldDescriptor>,
    pub contains_pointers: bool,
    pub contains_union: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldDescriptor {
    pub name: String,
    pub offset: usize,
    pub count: usize,
    pub element_size: usize,
    pub kind: FieldKind,
    /// Precomputed index into [`NativeAggregatePointerLayout::fields`] when
    /// this field is a declared result/output field.
    pub result_field_index: Option<usize>,
}

/// Typed scalar or GUID value used by checked field read/write helpers on
/// [`AggregateDescriptor`] + [`NativeAggregateBuffer`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FieldValue {
    I8(i8),
    U8(u8),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    Isize(isize),
    Usize(usize),
    F32(f32),
    F64(f64),
    Guid([u8; 16]),
}

/// Precompiled, immutable Win32 aggregate descriptor for the host architecture
/// with O(1) field lookup, prebuilt pointer layout, and weakly cached by-value
/// libffi call layout (released immediately once callers drop their `Arc`s).
#[derive(Debug)]
pub struct AggregateDescriptor {
    descriptor: String,
    name: String,
    kind: AggregateKind,
    size: usize,
    alignment: usize,
    contains_pointers: bool,
    contains_union: bool,
    fields: Vec<FieldDescriptor>,
    field_indices: HashMap<String, usize>,
    pointer_layout: Arc<NativeAggregatePointerLayout>,
    call_layout: Mutex<Weak<NativeAggregateLayout>>,
}

struct DescriptorCache {
    max_entries: usize,
    max_entry_bytes: usize,
    entries: HashMap<String, Arc<AggregateDescriptor>>,
    order: VecDeque<String>,
}

impl DescriptorCache {
    fn new(max_entries: usize, max_entry_bytes: usize) -> Self {
        Self {
            max_entries,
            max_entry_bytes,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get_or_parse(
        cache: &Mutex<Self>,
        descriptor: &str,
        parse: impl FnOnce(&str) -> Result<Arc<AggregateDescriptor>>,
    ) -> Result<Arc<AggregateDescriptor>> {
        let cacheable = {
            let guard = cache.lock().unwrap_or_else(|error| error.into_inner());
            if descriptor.len() > guard.max_entry_bytes {
                false
            } else if let Some(hit) = guard.entries.get(descriptor) {
                return Ok(Arc::clone(hit));
            } else {
                true
            }
        };

        // Parse and validate outside the cache lock; failed parses are never cached.
        let parsed = parse(descriptor)?;
        if !cacheable {
            return Ok(parsed);
        }

        let mut guard = cache.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(existing) = guard.entries.get(descriptor) {
            return Ok(Arc::clone(existing));
        }
        if guard.max_entries == 0 {
            return Ok(parsed);
        }
        while guard.entries.len() >= guard.max_entries {
            if let Some(evicted) = guard.order.pop_front() {
                guard.entries.remove(&evicted);
            } else {
                break;
            }
        }
        let key = descriptor.to_owned();
        guard.order.push_back(key.clone());
        guard.entries.insert(key, Arc::clone(&parsed));
        Ok(parsed)
    }
}

static DESCRIPTOR_CACHE: LazyLock<Mutex<DescriptorCache>> = LazyLock::new(|| {
    Mutex::new(DescriptorCache::new(
        MAX_CACHED_DESCRIPTORS,
        MAX_CACHEABLE_DESCRIPTOR_BYTES,
    ))
});

impl AggregateDescriptor {
    /// Parses and validates `descriptor` for the host architecture, reusing a
    /// bounded process-wide cache for repeated lookups.
    pub fn cached(descriptor: &str) -> Result<Arc<Self>> {
        DescriptorCache::get_or_parse(&DESCRIPTOR_CACHE, descriptor, Self::parse)
    }

    /// Parses and validates `descriptor` for the host architecture without
    /// consulting the cache.
    pub fn parse(descriptor: &str) -> Result<Arc<Self>> {
        let host = host_architecture()?;
        let parsed = parse_descriptor_for_arch_internal(descriptor, host)?;
        let pointer_layout = NativeAggregatePointerLayout::new(
            descriptor.to_owned(),
            parsed.size,
            parsed.alignment,
            parsed.result_fields,
        )?;

        Ok(Arc::new(Self {
            descriptor: descriptor.to_owned(),
            name: parsed.name,
            kind: parsed.kind,
            size: parsed.size,
            alignment: parsed.alignment,
            contains_pointers: parsed.contains_pointers,
            contains_union: parsed.contains_union,
            fields: parsed.fields,
            field_indices: parsed.field_indices,
            pointer_layout,
            call_layout: Mutex::new(Weak::new()),
        }))
    }

    pub fn raw_descriptor(&self) -> &str {
        &self.descriptor
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn kind(&self) -> AggregateKind {
        self.kind
    }

    pub const fn size(&self) -> usize {
        self.size
    }

    pub const fn alignment(&self) -> usize {
        self.alignment
    }

    pub const fn contains_pointers(&self) -> bool {
        self.contains_pointers
    }

    pub const fn contains_union(&self) -> bool {
        self.contains_union
    }

    pub fn fields(&self) -> &[FieldDescriptor] {
        &self.fields
    }

    pub fn pointer_layout(&self) -> &Arc<NativeAggregatePointerLayout> {
        &self.pointer_layout
    }

    /// O(1) field index lookup by name.
    pub fn field_index(&self, name: &str) -> Option<usize> {
        self.field_indices.get(name).copied()
    }

    /// O(1) checked field metadata lookup by precomputed index.
    pub fn field_at(&self, index: usize) -> Result<&FieldDescriptor> {
        self.fields
            .get(index)
            .ok_or_else(|| invalid_argument(&format!("native field index {index} is out of range")))
    }

    /// O(1) checked field metadata lookup by name.
    pub fn field(&self, name: &str) -> Result<&FieldDescriptor> {
        let index = self
            .field_index(name)
            .ok_or_else(|| invalid_argument(&format!("unknown native field `{name}`")))?;
        Ok(&self.fields[index])
    }

    /// Validates that this descriptor is admissible for by-value passage/return
    /// on the host architecture (enforcing struct-only, no pointers, ARM64
    /// union gate, Win64 top-level 3/5/6/7-byte gate, and non-empty field ABI
    /// types).
    pub fn validate_by_value(&self) -> Result<()> {
        let host = host_architecture()?;
        validate_by_value_rules(
            host,
            self.kind,
            self.size,
            self.contains_pointers,
            self.contains_union,
            !self.fields.is_empty(),
        )
    }

    /// Returns the lazily built, weakly cached by-value [`NativeAggregateLayout`]
    /// for the host architecture. Active callers share one compiled libffi graph;
    /// dropping the last caller `Arc` immediately releases its libffi memory.
    pub fn by_value_layout(&self) -> Result<Arc<NativeAggregateLayout>> {
        if let Some(existing) = self
            .call_layout
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .upgrade()
        {
            return Ok(existing);
        }
        // Build outside the mutex so libffi CIF probing and error construction
        // never hold the cache lock.
        let built = self.build_by_value_layout()?;
        let published = {
            let mut slot = self
                .call_layout
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(existing) = slot.upgrade() {
                existing
            } else {
                *slot = Arc::downgrade(&built);
                Arc::clone(&built)
            }
        };
        drop(built);
        Ok(published)
    }

    fn build_by_value_layout(&self) -> Result<Arc<NativeAggregateLayout>> {
        self.validate_by_value()?;
        let ffi_type = build_struct_ffi_type(self.size, &self.fields)?;
        NativeAggregateLayout::new(&self.descriptor, self.size, self.alignment, ffi_type)
    }

    /// Allocates a [`NativeAggregateBuffer`] backed by this descriptor's
    /// prebuilt [`NativeAggregatePointerLayout`].
    pub fn create_buffer(&self, bytes: Option<&[u8]>) -> Result<Arc<NativeAggregateBuffer>> {
        if self.contains_pointers && bytes.is_some() {
            return Err(invalid_argument(
                "pointer-bearing native aggregates cannot be initialized from raw bytes",
            ));
        }
        NativeAggregateBuffer::new(Arc::clone(&self.pointer_layout), bytes)
    }

    /// Verifies that `buffer` matches this descriptor's exact identity.
    pub fn verify_buffer(&self, buffer: &NativeAggregateBuffer) -> Result<()> {
        if Arc::ptr_eq(buffer.layout(), &self.pointer_layout)
            || buffer.layout().identity() == self.descriptor
        {
            Ok(())
        } else {
            Err(invalid_argument("native aggregate type mismatch"))
        }
    }

    /// Reads raw bytes from a non-pointer-bearing [`NativeAggregateBuffer`].
    pub fn read_bytes(&self, buffer: &NativeAggregateBuffer) -> Result<Vec<u8>> {
        self.verify_buffer(buffer)?;
        if self.contains_pointers {
            return Err(invalid_argument(
                "raw bytes are unavailable for pointer-bearing native aggregates",
            ));
        }
        buffer.bytes()
    }

    /// Writes a `u32` field by precomputed field index.
    pub fn write_u32_at(
        &self,
        buffer: &NativeAggregateBuffer,
        index: usize,
        value: u32,
    ) -> Result<()> {
        self.verify_buffer(buffer)?;
        let field = self.field_at(index)?;
        if field.kind != FieldKind::U32 || field.count != 1 {
            return Err(invalid_argument(&format!(
                "native field `{}` is not u32",
                field.name
            )));
        }
        buffer.write(field.offset, &value.to_le_bytes())
    }

    /// Writes a `u32` field by cached field name (O(1) lookup, zero JSON parsing).
    pub fn write_u32(&self, buffer: &NativeAggregateBuffer, name: &str, value: u32) -> Result<()> {
        let index = self
            .field_index(name)
            .ok_or_else(|| invalid_argument(&format!("unknown native field `{name}`")))?;
        self.write_u32_at(buffer, index, value)
    }

    /// Writes a Win32 `BOOL` (`i32`) field by precomputed field index.
    pub fn write_bool32_at(
        &self,
        buffer: &NativeAggregateBuffer,
        index: usize,
        value: bool,
    ) -> Result<()> {
        self.verify_buffer(buffer)?;
        let field = self.field_at(index)?;
        if field.kind != FieldKind::I32 || field.count != 1 {
            return Err(invalid_argument(&format!(
                "native field `{}` is not BOOL",
                field.name
            )));
        }
        buffer.write(field.offset, &i32::from(value).to_le_bytes())
    }

    /// Writes a Win32 `BOOL` (`i32`) field by cached field name (O(1) lookup).
    pub fn write_bool32(
        &self,
        buffer: &NativeAggregateBuffer,
        name: &str,
        value: bool,
    ) -> Result<()> {
        let index = self
            .field_index(name)
            .ok_or_else(|| invalid_argument(&format!("unknown native field `{name}`")))?;
        self.write_bool32_at(buffer, index, value)
    }

    /// Writes a `u16` field by cached field name (O(1) lookup).
    pub fn write_u16(&self, buffer: &NativeAggregateBuffer, name: &str, value: u16) -> Result<()> {
        let index = self
            .field_index(name)
            .ok_or_else(|| invalid_argument(&format!("unknown native field `{name}`")))?;
        self.verify_buffer(buffer)?;
        let field = self.field_at(index)?;
        if field.kind != FieldKind::U16 || field.count != 1 {
            return Err(invalid_argument(&format!(
                "native field `{}` is not u16",
                field.name
            )));
        }
        buffer.write(field.offset, &value.to_le_bytes())
    }

    /// Writes an `i32` field by cached field name (O(1) lookup).
    pub fn write_i32(&self, buffer: &NativeAggregateBuffer, name: &str, value: i32) -> Result<()> {
        let index = self
            .field_index(name)
            .ok_or_else(|| invalid_argument(&format!("unknown native field `{name}`")))?;
        self.verify_buffer(buffer)?;
        let field = self.field_at(index)?;
        if field.kind != FieldKind::I32 || field.count != 1 {
            return Err(invalid_argument(&format!(
                "native field `{}` is not i32",
                field.name
            )));
        }
        buffer.write(field.offset, &value.to_le_bytes())
    }

    /// Validates a non-owning borrowed handle field by cached name.
    pub fn borrowed_handle_field(&self, name: &str) -> Result<(usize, &FieldDescriptor)> {
        let index = self
            .field_index(name)
            .ok_or_else(|| invalid_argument(&format!("unknown native field `{name}`")))?;
        let field = self.field_at(index)?;
        if field.kind
            != (FieldKind::Handle {
                cleanup: Cleanup::None,
            })
            || field.count != 1
        {
            return Err(invalid_argument(&format!(
                "native field `{}` is not a borrowed handle",
                field.name
            )));
        }
        Ok((index, field))
    }

    /// Writes a borrowed native handle field and atomically retains (or clears)
    /// its managed [`OwnedResource`] owner on `buffer`, returning any displaced
    /// previous owner so callers holding outer locks can drop it after unlock.
    pub fn write_borrowed_handle(
        &self,
        buffer: &NativeAggregateBuffer,
        name: &str,
        bits: usize,
        owner: Option<Arc<OwnedResource>>,
    ) -> Result<Option<Arc<OwnedResource>>> {
        self.verify_buffer(buffer)?;
        let (_, field) = self.borrowed_handle_field(name)?;
        buffer.write_borrowed_handle(field.offset, bits, owner)
    }

    /// Validates a data pointer field by index and returns its byte offset.
    pub fn pointer_field_at(&self, index: usize) -> Result<&FieldDescriptor> {
        let field = self.field_at(index)?;
        if !matches!(field.kind, FieldKind::Pointer { .. }) || field.count != 1 {
            return Err(invalid_argument(&format!(
                "native field `{}` is not a data pointer",
                field.name
            )));
        }
        Ok(field)
    }

    /// Validates a data pointer field by cached name and returns its index and metadata.
    pub fn pointer_field(&self, name: &str) -> Result<(usize, &FieldDescriptor)> {
        let index = self
            .field_index(name)
            .ok_or_else(|| invalid_argument(&format!("unknown native field `{name}`")))?;
        Ok((index, self.pointer_field_at(index)?))
    }

    /// Writes a length-coupled `(pointer, u32 length)` pair on `buffer`.
    /// Callers remain responsible for retaining the pointee backing storage.
    pub fn write_counted_buffer_bits(
        &self,
        buffer: &NativeAggregateBuffer,
        pointer_field: &str,
        length_field: &str,
        bits: usize,
        length: u32,
    ) -> Result<(usize, usize)> {
        self.verify_buffer(buffer)?;
        let (ptr_index, ptr_meta) = self.pointer_field(pointer_field)?;
        let len_index = self
            .field_index(length_field)
            .ok_or_else(|| invalid_argument(&format!("unknown native field `{length_field}`")))?;
        let len_meta = self.field_at(len_index)?;
        if len_meta.kind != FieldKind::U32 || len_meta.count != 1 {
            return Err(invalid_argument(&format!(
                "native field `{}` is not u32",
                len_meta.name
            )));
        }
        if ptr_index == len_index {
            return Err(invalid_argument(
                "counted buffer pointer and length fields must be distinct",
            ));
        }
        buffer.write_counted_pair(
            ptr_meta.offset,
            &bits.to_le_bytes(),
            len_meta.offset,
            &length.to_le_bytes(),
        )?;
        Ok((ptr_index, ptr_meta.offset))
    }

    /// Writes raw pointer bits to a validated data pointer field by index.
    /// Callers remain responsible for retaining the pointee backing storage.
    pub fn write_pointer_bits_at(
        &self,
        buffer: &NativeAggregateBuffer,
        index: usize,
        bits: usize,
    ) -> Result<()> {
        self.verify_buffer(buffer)?;
        let field = self.pointer_field_at(index)?;
        buffer.write(field.offset, &bits.to_le_bytes())
    }

    /// Writes raw pointer bits to a validated data pointer field by cached name.
    pub fn write_pointer_bits(
        &self,
        buffer: &NativeAggregateBuffer,
        name: &str,
        bits: usize,
    ) -> Result<()> {
        let (index, _) = self.pointer_field(name)?;
        self.write_pointer_bits_at(buffer, index, bits)
    }

    /// Writes any scalar or GUID [`FieldValue`] by precomputed field index.
    pub fn write_scalar_at(
        &self,
        buffer: &NativeAggregateBuffer,
        index: usize,
        value: FieldValue,
    ) -> Result<()> {
        self.verify_buffer(buffer)?;
        let field = self.field_at(index)?;
        if field.count != 1 {
            return Err(invalid_argument(&format!(
                "native field `{}` is an array, not a single scalar",
                field.name
            )));
        }
        match (&field.kind, value) {
            (FieldKind::I8, FieldValue::I8(v)) => buffer.write(field.offset, &v.to_le_bytes()),
            (FieldKind::U8, FieldValue::U8(v)) => buffer.write(field.offset, &v.to_le_bytes()),
            (FieldKind::I16, FieldValue::I16(v)) => buffer.write(field.offset, &v.to_le_bytes()),
            (FieldKind::U16, FieldValue::U16(v)) => buffer.write(field.offset, &v.to_le_bytes()),
            (FieldKind::I32, FieldValue::I32(v)) => buffer.write(field.offset, &v.to_le_bytes()),
            (FieldKind::U32, FieldValue::U32(v)) => buffer.write(field.offset, &v.to_le_bytes()),
            (FieldKind::I64, FieldValue::I64(v)) => buffer.write(field.offset, &v.to_le_bytes()),
            (FieldKind::U64, FieldValue::U64(v)) => buffer.write(field.offset, &v.to_le_bytes()),
            (FieldKind::Isize, FieldValue::Isize(v)) => {
                buffer.write(field.offset, &v.to_le_bytes())
            }
            (FieldKind::Usize, FieldValue::Usize(v)) => {
                buffer.write(field.offset, &v.to_le_bytes())
            }
            (FieldKind::F32, FieldValue::F32(v)) => buffer.write(field.offset, &v.to_le_bytes()),
            (FieldKind::F64, FieldValue::F64(v)) => buffer.write(field.offset, &v.to_le_bytes()),
            (FieldKind::Guid, FieldValue::Guid(v)) => buffer.write(field.offset, &v),
            _ => Err(invalid_argument(&format!(
                "native field `{}` type mismatch",
                field.name
            ))),
        }
    }

    /// Writes any scalar or GUID [`FieldValue`] by cached field name.
    pub fn write_scalar(
        &self,
        buffer: &NativeAggregateBuffer,
        name: &str,
        value: FieldValue,
    ) -> Result<()> {
        let index = self
            .field_index(name)
            .ok_or_else(|| invalid_argument(&format!("unknown native field `{name}`")))?;
        self.write_scalar_at(buffer, index, value)
    }

    /// Reads any scalar or GUID [`FieldValue`] directly from caller-owned
    /// storage by precomputed field index.
    pub fn read_scalar_at(
        &self,
        buffer: &NativeAggregateBuffer,
        index: usize,
    ) -> Result<FieldValue> {
        self.verify_buffer(buffer)?;
        let field = self.field_at(index)?;
        if field.count != 1 {
            return Err(invalid_argument(&format!(
                "native field `{}` is an array, not a single scalar",
                field.name
            )));
        }
        Ok(match field.kind {
            FieldKind::I8 => FieldValue::I8(i8::from_le_bytes(buffer.read(field.offset)?)),
            FieldKind::U8 => FieldValue::U8(u8::from_le_bytes(buffer.read(field.offset)?)),
            FieldKind::I16 => FieldValue::I16(i16::from_le_bytes(buffer.read(field.offset)?)),
            FieldKind::U16 => FieldValue::U16(u16::from_le_bytes(buffer.read(field.offset)?)),
            FieldKind::I32 => FieldValue::I32(i32::from_le_bytes(buffer.read(field.offset)?)),
            FieldKind::U32 => FieldValue::U32(u32::from_le_bytes(buffer.read(field.offset)?)),
            FieldKind::I64 => FieldValue::I64(i64::from_le_bytes(buffer.read(field.offset)?)),
            FieldKind::U64 => FieldValue::U64(u64::from_le_bytes(buffer.read(field.offset)?)),
            FieldKind::Isize => FieldValue::Isize(isize::from_le_bytes(buffer.read(field.offset)?)),
            FieldKind::Usize => FieldValue::Usize(usize::from_le_bytes(buffer.read(field.offset)?)),
            FieldKind::F32 => FieldValue::F32(f32::from_le_bytes(buffer.read(field.offset)?)),
            FieldKind::F64 => FieldValue::F64(f64::from_le_bytes(buffer.read(field.offset)?)),
            FieldKind::Guid => FieldValue::Guid(buffer.read(field.offset)?),
            _ => {
                return Err(invalid_argument(&format!(
                    "native field `{}` is not a readable scalar",
                    field.name
                )));
            }
        })
    }

    /// Reads any scalar or GUID [`FieldValue`] directly from caller-owned
    /// storage by cached field name.
    pub fn read_scalar(&self, buffer: &NativeAggregateBuffer, name: &str) -> Result<FieldValue> {
        let index = self
            .field_index(name)
            .ok_or_else(|| invalid_argument(&format!("unknown native field `{name}`")))?;
        self.read_scalar_at(buffer, index)
    }

    /// Reads a call-result-gated `u32` output field by precomputed field index.
    pub fn read_result_u32_at(&self, buffer: &NativeAggregateBuffer, index: usize) -> Result<u32> {
        self.verify_buffer(buffer)?;
        let field = self.field_at(index)?;
        if field.kind != FieldKind::U32 || field.count != 1 {
            return Err(invalid_argument(&format!(
                "native field `{}` is not u32",
                field.name
            )));
        }
        if let Some(result_index) = field.result_field_index {
            match buffer.field_value(result_index)? {
                Value::U32(value) => Ok(value),
                _ => Err(invalid_argument("Native aggregate result field is not u32")),
            }
        } else {
            buffer.require_success()?;
            Ok(u32::from_le_bytes(buffer.read(field.offset)?))
        }
    }

    /// Reads a call-result-gated `u32` output field by cached field name.
    pub fn read_result_u32(&self, buffer: &NativeAggregateBuffer, name: &str) -> Result<u32> {
        let index = self
            .field_index(name)
            .ok_or_else(|| invalid_argument(&format!("unknown native field `{name}`")))?;
        self.read_result_u32_at(buffer, index)
    }

    /// Moves an owned handle result out of `buffer` by precomputed field index,
    /// verifying exact cleanup identity and clearing the backing field bytes.
    pub fn take_result_resource_at(
        &self,
        buffer: &NativeAggregateBuffer,
        index: usize,
        cleanup: Cleanup,
        cleanup_label: &str,
    ) -> Result<Option<Arc<OwnedResource>>> {
        self.verify_buffer(buffer)?;
        let field = self.field_at(index)?;
        if !matches!(field.kind, FieldKind::Handle { cleanup: actual } if actual == cleanup) {
            return Err(invalid_argument(&format!(
                "native field `{}` does not have cleanup `{cleanup_label}`",
                field.name
            )));
        }
        if cleanup == Cleanup::None {
            return Err(invalid_argument(
                "Native resource fields require exact ownership cleanup",
            ));
        }
        let result_index = field.result_field_index.ok_or_else(|| {
            invalid_argument("Native handle field has no result ownership contract")
        })?;
        match buffer.take_field(result_index)? {
            Value::Resource(resource) if resource.cleanup() == cleanup => Ok(Some(resource)),
            Value::Handle(0) => Ok(None),
            _ => Err(invalid_argument(
                "Native aggregate result is not an owned handle",
            )),
        }
    }

    /// Moves an owned handle result out of `buffer` by cached field name and
    /// cleanup identifier string.
    pub fn take_result_resource(
        &self,
        buffer: &NativeAggregateBuffer,
        name: &str,
        cleanup_name: &str,
    ) -> Result<Option<Arc<OwnedResource>>> {
        let index = self
            .field_index(name)
            .ok_or_else(|| invalid_argument(&format!("unknown native field `{name}`")))?;
        let Ok(cleanup) = parse_cleanup(cleanup_name) else {
            return Err(invalid_argument(&format!(
                "native field `{name}` does not have cleanup `{cleanup_name}`"
            )));
        };
        self.take_result_resource_at(buffer, index, cleanup, cleanup_name)
    }

    /// Copies a length-coupled owned native byte buffer out of `buffer` and
    /// immediately frees the native allocation via `cleanup_name`.
    pub fn take_result_owned_bytes(
        &self,
        buffer: &NativeAggregateBuffer,
        pointer_field: &str,
        length_field: &str,
        cleanup_name: &str,
    ) -> Result<Option<Vec<u8>>> {
        self.verify_buffer(buffer)?;
        let ptr_field = self.field(pointer_field)?;
        let len_field = self.field(length_field)?;
        let Ok(cleanup) = parse_cleanup(cleanup_name) else {
            return Err(invalid_argument(&format!(
                "native field `{pointer_field}` does not have cleanup `{cleanup_name}`"
            )));
        };
        if cleanup == Cleanup::None
            || !matches!(ptr_field.kind, FieldKind::Pointer { cleanup: actual } if actual == cleanup)
        {
            return Err(invalid_argument(&format!(
                "native field `{pointer_field}` does not have cleanup `{cleanup_name}`"
            )));
        }
        if len_field.kind != FieldKind::U32 || len_field.count != 1 {
            return Err(invalid_argument(&format!(
                "native field `{length_field}` is not u32"
            )));
        }
        let ptr_result_index = ptr_field.result_field_index.ok_or_else(|| {
            invalid_argument("Native pointer field has no result ownership contract")
        })?;
        let len_result_index = len_field
            .result_field_index
            .ok_or_else(|| invalid_argument("Native length field has no result contract"))?;
        buffer.take_owned_bytes_field(ptr_result_index, len_result_index, cleanup)
    }
}

// ---------------------------------------------------------------------------
// Function specification parser & CallPlan lowering
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParameterSpec {
    pub typ: String,
    pub direction: String,
    pub nullable: Option<bool>,
    pub cleanup: Option<String>,
    pub consumes_resource: Option<bool>,
    pub resource_cleanup: Option<String>,
    pub aggregate_descriptor: Option<String>,
    pub pointee_descriptor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionSpec {
    pub dll: String,
    pub entry_point: String,
    pub parameters: Vec<ParameterSpec>,
    pub return_type: Option<String>,
    pub return_cleanup: Option<String>,
    pub success_rule: Option<String>,
    pub capture_last_error: Option<bool>,
    pub calling_convention: Option<String>,
    pub return_aggregate_descriptor: Option<String>,
    pub call_contract_descriptor: Option<String>,
}

#[derive(Debug)]
pub struct ParsedFunctionSpec {
    pub plan_spec: CallPlanSpec,
    pub parameter_pointees: Vec<Option<Arc<NativeAggregatePointerLayout>>>,
    pub call_contract_descriptor: Option<String>,
    pub return_delivery_guaranteed: bool,
}

impl ParsedFunctionSpec {
    /// Resolves exports and builds the immutable [`CallPlan`].
    ///
    /// # Safety
    ///
    /// The specification and descriptors must match the target export's native
    /// ABI and ownership contract exactly.
    pub unsafe fn bind(self) -> Result<Arc<CallPlan>> {
        unsafe {
            CallPlan::new_with_described_pointees(
                self.plan_spec,
                self.call_contract_descriptor.as_deref(),
                self.parameter_pointees,
            )
        }
    }
}

/// Validates and lowers a language-neutral [`FunctionSpec`] into a
/// [`ParsedFunctionSpec`] using the bounded aggregate descriptor cache.
pub fn parse_function_spec(spec: FunctionSpec) -> Result<ParsedFunctionSpec> {
    if spec.dll.len() > MAX_WIN32_NAME_LENGTH {
        return Err(invalid_argument(&format!(
            "Win32 DLL name exceeds the {MAX_WIN32_NAME_LENGTH} byte safety limit"
        )));
    }
    if spec.entry_point.len() > MAX_WIN32_NAME_LENGTH {
        return Err(invalid_argument(&format!(
            "Win32 export name exceeds the {MAX_WIN32_NAME_LENGTH} byte safety limit"
        )));
    }
    if spec.parameters.len() > MAX_WIN32_PARAMETERS {
        return Err(invalid_argument(&format!(
            "Win32 parameter count exceeds the {MAX_WIN32_PARAMETERS} limit"
        )));
    }
    if let Some(contract) = &spec.call_contract_descriptor
        && contract.len() > MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH
    {
        return Err(invalid_argument(&format!(
            "Win32 call contract descriptor exceeds the {MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH} byte safety limit"
        )));
    }

    let mut parameter_aggregates = Vec::with_capacity(spec.parameters.len());
    let mut parameter_pointees = Vec::with_capacity(spec.parameters.len());
    let mut parameters = Vec::with_capacity(spec.parameters.len());
    for parameter in spec.parameters {
        let aggregate = parameter
            .aggregate_descriptor
            .as_deref()
            .map(|desc| AggregateDescriptor::cached(desc)?.by_value_layout())
            .transpose()?;
        let pointee = parameter
            .pointee_descriptor
            .as_deref()
            .map(|desc| -> Result<_> {
                Ok(Arc::clone(
                    AggregateDescriptor::cached(desc)?.pointer_layout(),
                ))
            })
            .transpose()?;
        let typ = if aggregate.is_some() {
            Type::Pointer
        } else {
            parse_type(&parameter.typ)?
        };
        parameter_aggregates.push(aggregate);
        parameter_pointees.push(pointee);
        parameters.push(Parameter {
            typ,
            direction: parse_direction(&parameter.direction)?,
            nullable: parameter.nullable.unwrap_or(false),
            cleanup: parse_cleanup(parameter.cleanup.as_deref().unwrap_or("none"))?,
            consumes_resource: parameter.consumes_resource.unwrap_or(false),
            resource_cleanup: parse_cleanup(
                parameter.resource_cleanup.as_deref().unwrap_or("none"),
            )?,
        });
    }

    let return_aggregate = spec
        .return_aggregate_descriptor
        .as_deref()
        .map(|desc| AggregateDescriptor::cached(desc)?.by_value_layout())
        .transpose()?;
    let return_type = spec
        .return_type
        .as_deref()
        .filter(|value| !value.eq_ignore_ascii_case("void"))
        .map(parse_type)
        .transpose()?
        .filter(|_| return_aggregate.is_none());
    let has_return_aggregate = return_aggregate.is_some();
    let return_cleanup = parse_cleanup(spec.return_cleanup.as_deref().unwrap_or("none"))?;
    let capture_last_error = spec.capture_last_error.unwrap_or(false);
    let success_rule = parse_success_rule(spec.success_rule.as_deref().unwrap_or("always"))?;
    let calling_convention =
        parse_calling_convention(spec.calling_convention.as_deref().unwrap_or("system"))?;

    let return_delivery_guaranteed = direct_scalar_return_delivery_guaranteed(
        return_type,
        has_return_aggregate,
        return_cleanup,
        spec.call_contract_descriptor.as_deref(),
    )?;

    Ok(ParsedFunctionSpec {
        plan_spec: CallPlanSpec {
            dll: spec.dll,
            entry_point: spec.entry_point,
            parameters,
            return_type,
            return_cleanup,
            success_rule,
            capture_last_error,
            calling_convention,
            parameter_aggregates,
            return_aggregate,
        },
        parameter_pointees,
        call_contract_descriptor: spec.call_contract_descriptor,
        return_delivery_guaranteed,
    })
}

/// Returns `true` when a function's direct scalar return (`u32`, `i32`,
/// `bool32`, or `void`) is guaranteed to be delivered unconditionally by its
/// call contract, admitting zero-allocation scalar fast-path invocation.
pub fn direct_scalar_return_delivery_guaranteed(
    return_type: Option<Type>,
    has_return_aggregate: bool,
    return_cleanup: Cleanup,
    call_contract_descriptor: Option<&str>,
) -> Result<bool> {
    if has_return_aggregate || return_cleanup != Cleanup::None {
        return Ok(false);
    }
    let Some(typ) = return_type else {
        return Ok(true);
    };
    if !matches!(typ, Type::U32 | Type::I32 | Type::Bool32) {
        return Ok(false);
    }
    let Some(descriptor) = call_contract_descriptor else {
        return Ok(true);
    };
    let contract =
        CallContract::decode(descriptor).map_err(|error| invalid_argument(&error.to_string()))?;
    if contract.version == 1 {
        // Legacy v1 contracts only carry parameter output rules; scalar returns
        // upgrade to Delivered(Value) on both success and failure.
        return Ok(true);
    }
    Ok(contract
        .result(ResultTarget::Return {})
        .is_some_and(|result| {
            result.policies().all(|policy| {
                matches!(
                    policy,
                    ResultPolicy::Defined {
                        ownership: ResultOwnership::Value {},
                        delivery: Delivery::Deliver,
                    }
                )
            })
        }))
}

// ---------------------------------------------------------------------------
// Internal JSON parsing, strict schema validation, and libffi builder
// ---------------------------------------------------------------------------

struct ParsedDescriptor {
    name: String,
    kind: AggregateKind,
    size: usize,
    alignment: usize,
    contains_pointers: bool,
    contains_union: bool,
    fields: Vec<FieldDescriptor>,
    field_indices: HashMap<String, usize>,
    result_fields: Vec<AggregateResultField>,
}

fn parse_descriptor_for_arch_internal(
    descriptor: &str,
    architecture: &str,
) -> Result<ParsedDescriptor> {
    let canonical_arch = match architecture {
        "x86" => "x86",
        "x64" => "x64",
        "arm64" => "arm64",
        _ => {
            return Err(invalid_argument(&format!(
                "Unsupported flat Win32 architecture `{architecture}`"
            )));
        }
    };
    let root = parse_descriptor_json(descriptor)?;
    validate_exact_keys(&root, ROOT_DESCRIPTOR_KEYS, "root descriptor")?;

    let name = root
        .get("name")
        .and_then(serde_json::Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| invalid_argument("native aggregate descriptor is missing `name`"))?;
    let kind = match root.get("kind").and_then(serde_json::Value::as_str) {
        Some("struct") => AggregateKind::Struct,
        Some("union") => AggregateKind::Union,
        _ => {
            return Err(invalid_argument(
                "Native aggregate requires struct or union kind",
            ));
        }
    };

    // Strictly validate every architecture layout present in the descriptor
    // using that architecture's exact pointer width, keeping only the selected
    // architecture's precompiled fields.
    let mut selected: Option<ParsedLayout> = None;
    for arch_key in ["x86", "x64", "arm64"] {
        if let Some(layout) = root.get(arch_key) {
            let ptr_size = arch_pointer_size(arch_key)?;
            let parsed = parse_layout(layout, kind, ptr_size, 0)?;
            if arch_key == canonical_arch {
                selected = Some(parsed);
            }
        }
    }
    let mut selected = selected.ok_or_else(|| {
        invalid_argument(&format!(
            "native aggregate descriptor is missing `{canonical_arch}`"
        ))
    })?;

    let mut field_indices = HashMap::new();
    field_indices
        .try_reserve(selected.fields.len())
        .map_err(|_| out_of_memory("native aggregate field index table"))?;
    for (index, field) in selected.fields.iter().enumerate() {
        field_indices.insert(field.name.clone(), index);
    }

    let result_fields = parse_output_fields(
        &root,
        kind,
        canonical_arch,
        &mut selected.fields,
        &field_indices,
    )?;

    Ok(ParsedDescriptor {
        name: name.to_owned(),
        kind,
        size: selected.size,
        alignment: selected.alignment,
        contains_pointers: selected.contains_pointers,
        contains_union: selected.contains_union,
        fields: selected.fields,
        field_indices,
        result_fields,
    })
}

fn validate_by_value_rules(
    architecture: &str,
    kind: AggregateKind,
    size: usize,
    contains_pointers: bool,
    contains_union: bool,
    has_fields: bool,
) -> Result<()> {
    let _ = arch_pointer_size(architecture)?;
    if architecture == "arm64" && (kind == AggregateKind::Union || contains_union) {
        return Err(invalid_argument(
            "ARM64 by-value native unions (including structs containing nested unions) are unsupported",
        ));
    }
    if kind != AggregateKind::Struct {
        return Err(invalid_argument(
            "Only plain native structs can be passed by value",
        ));
    }
    if contains_union {
        return Err(invalid_argument(
            "nested unions cannot be passed by value safely",
        ));
    }
    if contains_pointers {
        return Err(invalid_argument(
            "Pointer-bearing native aggregates cannot be passed by value",
        ));
    }
    if architecture == "x64" && matches!(size, 3 | 5 | 6 | 7) {
        return Err(invalid_argument(&format!(
            "Win64 top-level by-value native aggregate size {size} (3, 5, 6, or 7 bytes) is unsupported"
        )));
    }
    if !has_fields {
        return Err(invalid_argument(
            "By-value native aggregates require exact field ABI types",
        ));
    }
    Ok(())
}

#[cfg(test)]
fn validate_by_value_descriptor_for_arch(descriptor: &str, architecture: &str) -> Result<()> {
    let parsed = parse_descriptor_for_arch_internal(descriptor, architecture)?;
    validate_by_value_rules(
        architecture,
        parsed.kind,
        parsed.size,
        parsed.contains_pointers,
        parsed.contains_union,
        !parsed.fields.is_empty(),
    )
}

struct ParsedLayout {
    size: usize,
    alignment: usize,
    fields: Vec<FieldDescriptor>,
    contains_pointers: bool,
    contains_union: bool,
}

fn parse_descriptor_json(descriptor: &str) -> Result<serde_json::Value> {
    if descriptor.len() > MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH {
        return Err(invalid_argument(&format!(
            "flat Win32 native aggregate descriptor exceeds the {MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH} byte safety limit"
        )));
    }
    serde_json::from_str(descriptor).map_err(|error| {
        invalid_argument(&format!(
            "Invalid flat Win32 native aggregate descriptor: {error}"
        ))
    })
}

fn validate_exact_keys(value: &serde_json::Value, allowed: &[&str], context: &str) -> Result<()> {
    let object = value.as_object().ok_or_else(|| {
        invalid_argument(&format!(
            "flat Win32 native aggregate {context} must be a JSON object"
        ))
    })?;
    for key in object.keys() {
        if allowed.contains(&key.as_str()) {
            continue;
        }
        let normalized = key
            .chars()
            .filter(|ch| !matches!(ch, '-' | '_'))
            .flat_map(char::to_lowercase)
            .collect::<String>();
        if matches!(
            normalized.as_str(),
            "packed" | "pack" | "bitwidth" | "bitfield" | "vector" | "simd"
        ) {
            return Err(invalid_argument(&format!(
                "flat Win32 native aggregate {context} uses unsupported ABI marker `{key}`"
            )));
        }
        return Err(invalid_argument(&format!(
            "flat Win32 native aggregate {context} contains unknown field `{key}`"
        )));
    }
    Ok(())
}

fn parse_layout_extent(layout: &serde_json::Value) -> Result<(usize, usize)> {
    let size = layout
        .get("size")
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| *value > 0 && *value <= MAX_NATIVE_AGGREGATE_SIZE)
        .ok_or_else(|| invalid_argument("Native aggregate size exceeds its safety limit"))?;
    let alignment = layout
        .get("alignment")
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| value.is_power_of_two() && *value <= 8 && size % *value == 0)
        .ok_or_else(|| invalid_argument("Native aggregate alignment is invalid"))?;
    Ok((size, alignment))
}

fn parse_layout(
    layout: &serde_json::Value,
    kind: AggregateKind,
    pointer_size: usize,
    depth: usize,
) -> Result<ParsedLayout> {
    if depth >= MAX_NATIVE_AGGREGATE_NESTING_DEPTH {
        return Err(invalid_argument(&format!(
            "Native aggregate exceeds the nesting depth limit of {MAX_NATIVE_AGGREGATE_NESTING_DEPTH}"
        )));
    }
    validate_exact_keys(layout, LAYOUT_KEYS, "layout")?;
    let (size, alignment) = parse_layout_extent(layout)?;
    let raw_fields = layout
        .get("fields")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| invalid_argument("Native aggregate is missing fields"))?;
    if raw_fields.len() > MAX_NATIVE_AGGREGATE_FIELDS {
        return Err(invalid_argument(&format!(
            "Native aggregate field count exceeds the {MAX_NATIVE_AGGREGATE_FIELDS} limit"
        )));
    }

    let is_union = kind == AggregateKind::Union;
    let mut ranges = Vec::new();
    ranges
        .try_reserve_exact(raw_fields.len())
        .map_err(|_| out_of_memory("native layout validation"))?;
    let mut names = HashSet::new();
    names
        .try_reserve(raw_fields.len())
        .map_err(|_| out_of_memory("native field identities"))?;
    let mut fields = Vec::new();
    fields
        .try_reserve_exact(raw_fields.len())
        .map_err(|_| out_of_memory("native field descriptors"))?;

    let mut contains_pointers = false;
    let mut contains_union = is_union;

    for raw_field in raw_fields {
        validate_exact_keys(raw_field, FIELD_KEYS, "field")?;
        let name = raw_field
            .get("name")
            .and_then(serde_json::Value::as_str)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| invalid_argument("Native field requires an exact name"))?;
        if !names.insert(name) {
            return Err(invalid_argument("Duplicate native field name"));
        }
        let offset = raw_field
            .get("offset")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| invalid_argument("Native field offset is invalid"))?;
        let count = raw_field
            .get("count")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| *value > 0)
            .ok_or_else(|| invalid_argument("Native field count is invalid"))?;
        let typ = raw_field
            .get("type")
            .ok_or_else(|| invalid_argument("Native field type is missing"))?;
        let kind_str = typ
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| invalid_argument("Native field kind is missing"))?;

        let (field_kind, element_size) = match kind_str {
            "i8" => {
                validate_exact_keys(typ, &["kind"], "field type")?;
                (FieldKind::I8, 1)
            }
            "u8" => {
                validate_exact_keys(typ, &["kind"], "field type")?;
                (FieldKind::U8, 1)
            }
            "i16" => {
                validate_exact_keys(typ, &["kind"], "field type")?;
                (FieldKind::I16, 2)
            }
            "u16" => {
                validate_exact_keys(typ, &["kind"], "field type")?;
                (FieldKind::U16, 2)
            }
            "i32" => {
                validate_exact_keys(typ, &["kind"], "field type")?;
                (FieldKind::I32, 4)
            }
            "u32" => {
                validate_exact_keys(typ, &["kind"], "field type")?;
                (FieldKind::U32, 4)
            }
            "i64" => {
                validate_exact_keys(typ, &["kind"], "field type")?;
                (FieldKind::I64, 8)
            }
            "u64" => {
                validate_exact_keys(typ, &["kind"], "field type")?;
                (FieldKind::U64, 8)
            }
            "f32" => {
                validate_exact_keys(typ, &["kind"], "field type")?;
                (FieldKind::F32, 4)
            }
            "f64" => {
                validate_exact_keys(typ, &["kind"], "field type")?;
                (FieldKind::F64, 8)
            }
            "isize" => {
                validate_exact_keys(typ, &["kind"], "field type")?;
                (FieldKind::Isize, pointer_size)
            }
            "usize" => {
                validate_exact_keys(typ, &["kind"], "field type")?;
                (FieldKind::Usize, pointer_size)
            }
            "guid" => {
                validate_exact_keys(typ, &["kind"], "field type")?;
                (FieldKind::Guid, 16)
            }
            "pointer" => {
                validate_exact_keys(typ, &["kind", "cleanup"], "pointer field type")?;
                if count != 1 || is_union {
                    return Err(invalid_argument(
                        "Native pointer/resource arrays and unions require ownership contracts",
                    ));
                }
                let cleanup = match typ.get("cleanup") {
                    None => Cleanup::None,
                    Some(value) => {
                        let cleanup_str = value.as_str().ok_or_else(|| {
                            invalid_argument("Native pointer field cleanup must be a string")
                        })?;
                        parse_cleanup(cleanup_str)?
                    }
                };
                contains_pointers = true;
                (FieldKind::Pointer { cleanup }, pointer_size)
            }
            "handle" => {
                validate_exact_keys(typ, &["kind", "cleanup"], "handle field type")?;
                if count != 1 || is_union {
                    return Err(invalid_argument(
                        "Native pointer/resource arrays and unions require ownership contracts",
                    ));
                }
                let cleanup_str = typ
                    .get("cleanup")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| {
                        invalid_argument("Native handle field has no cleanup contract")
                    })?;
                let cleanup = parse_cleanup(cleanup_str)?;
                contains_pointers = true;
                (FieldKind::Handle { cleanup }, pointer_size)
            }
            "struct" | "union" => {
                validate_exact_keys(typ, &["kind", "name", "layout"], "nested aggregate type")?;
                let nested_name = match typ.get("name") {
                    None => None,
                    Some(value) => Some(
                        value
                            .as_str()
                            .filter(|s| !s.trim().is_empty())
                            .ok_or_else(|| {
                                invalid_argument("Nested native aggregate `name` is invalid")
                            })?
                            .to_owned(),
                    ),
                };
                let nested_raw = typ
                    .get("layout")
                    .ok_or_else(|| invalid_argument("Nested native field layout is missing"))?;
                let nested_kind = if kind_str == "union" {
                    AggregateKind::Union
                } else {
                    AggregateKind::Struct
                };
                let nested = parse_layout(nested_raw, nested_kind, pointer_size, depth + 1)?;
                if nested.contains_pointers {
                    return Err(invalid_argument("Nested pointer ownership is not modeled"));
                }
                contains_union |= nested.contains_union;
                let nested_size = nested.size;
                let nested_arc = Arc::new(NestedAggregateLayout {
                    kind: nested_kind,
                    size: nested.size,
                    alignment: nested.alignment,
                    fields: nested.fields,
                    contains_pointers: nested.contains_pointers,
                    contains_union: nested.contains_union,
                });
                let wrapped = if nested_kind == AggregateKind::Union {
                    FieldKind::Union {
                        name: nested_name,
                        layout: nested_arc,
                    }
                } else {
                    FieldKind::Struct {
                        name: nested_name,
                        layout: nested_arc,
                    }
                };
                (wrapped, nested_size)
            }
            _ => {
                return Err(invalid_argument(&format!(
                    "Unsupported native field kind `{kind_str}`"
                )));
            }
        };

        let end = element_size
            .checked_mul(count)
            .and_then(|length| offset.checked_add(length))
            .filter(|end| *end <= size)
            .ok_or_else(|| invalid_argument("Native field exceeds aggregate size"))?;
        if is_union && offset != 0 {
            return Err(invalid_argument(
                "Native union fields must overlap at offset zero",
            ));
        }
        ranges.push((offset, end));
        fields.push(FieldDescriptor {
            name: name.to_owned(),
            offset,
            count,
            element_size,
            kind: field_kind,
            result_field_index: None,
        });
    }

    if !is_union {
        ranges.sort_unstable();
        if ranges.windows(2).any(|pair| pair[0].1 > pair[1].0) {
            return Err(invalid_argument("Native struct fields overlap"));
        }
    }

    Ok(ParsedLayout {
        size,
        alignment,
        fields,
        contains_pointers,
        contains_union,
    })
}

fn parse_output_fields(
    root: &serde_json::Value,
    kind: AggregateKind,
    architecture: &str,
    fields: &mut [FieldDescriptor],
    field_indices: &HashMap<String, usize>,
) -> Result<Vec<AggregateResultField>> {
    let owned_names = fields
        .iter()
        .filter_map(|field| match field.kind {
            FieldKind::Handle { cleanup } | FieldKind::Pointer { cleanup }
                if cleanup != Cleanup::None =>
            {
                Some(field.name.as_str())
            }
            _ => None,
        })
        .collect::<Vec<_>>();

    let names: Vec<String> = match root.get("outputFields") {
        None => owned_names.iter().map(|name| (*name).to_owned()).collect(),
        Some(value) => value
            .as_array()
            .ok_or_else(|| invalid_argument("outputFields must be an array"))?
            .iter()
            .map(|entry| {
                entry
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| invalid_argument("outputFields must contain field names"))
            })
            .collect::<Result<Vec<_>>>()?,
    };

    if names.len() > MAX_WIN32_PARAMETERS
        || owned_names
            .iter()
            .any(|owned| !names.iter().any(|name| name == owned))
    {
        return Err(invalid_argument(
            "Native result fields omit owned handles or exceed the field limit",
        ));
    }
    if !names.is_empty() && kind != AggregateKind::Struct {
        return Err(invalid_argument(
            "Union result ownership requires an explicit active-arm contract",
        ));
    }

    let pointer_is_64 = arch_pointer_size(architecture)? == 8;
    let mut seen = BTreeSet::new();
    let mut result_fields = Vec::with_capacity(names.len());
    for (result_index, name) in names.into_iter().enumerate() {
        if !seen.insert(name.clone()) {
            return Err(invalid_argument("Duplicate native aggregate output field"));
        }
        let Some(&field_idx) = field_indices.get(&name) else {
            return Err(invalid_argument("Unknown native aggregate output field"));
        };
        let field = &mut fields[field_idx];
        if field.count != 1 {
            return Err(invalid_argument(
                "Aggregate result arrays require an element ownership contract",
            ));
        }
        let (abi_type, cleanup) = match field.kind {
            FieldKind::I8 => (Type::I8, Cleanup::None),
            FieldKind::U8 => (Type::U8, Cleanup::None),
            FieldKind::I16 => (Type::I16, Cleanup::None),
            FieldKind::U16 => (Type::U16, Cleanup::None),
            FieldKind::I32 => (Type::I32, Cleanup::None),
            FieldKind::U32 => (Type::U32, Cleanup::None),
            FieldKind::I64 => (Type::I64, Cleanup::None),
            FieldKind::U64 => (Type::U64, Cleanup::None),
            FieldKind::F32 => (Type::F32, Cleanup::None),
            FieldKind::F64 => (Type::F64, Cleanup::None),
            FieldKind::Isize => (
                if pointer_is_64 { Type::I64 } else { Type::I32 },
                Cleanup::None,
            ),
            FieldKind::Usize => (
                if pointer_is_64 { Type::U64 } else { Type::U32 },
                Cleanup::None,
            ),
            FieldKind::Pointer { cleanup } => (Type::Pointer, cleanup),
            FieldKind::Handle { cleanup } => (Type::Handle, cleanup),
            FieldKind::Guid | FieldKind::Struct { .. } | FieldKind::Union { .. } => {
                return Err(invalid_argument(&format!(
                    "Unsupported flat Win32 ABI type for output field `{}`",
                    field.name
                )));
            }
        };
        field.result_field_index = Some(result_index);
        result_fields.push(AggregateResultField {
            name,
            offset: field.offset,
            typ: abi_type,
            cleanup,
        });
    }
    Ok(result_fields)
}

fn reserve_ffi_elements(elements: &mut Vec<FfiType>, count: usize) -> Result<()> {
    const MAX_ELEMENTS: usize = MAX_NATIVE_AGGREGATE_SIZE / std::mem::size_of::<FfiType>();
    if elements
        .len()
        .checked_add(count)
        .is_none_or(|length| length > MAX_ELEMENTS)
    {
        return Err(invalid_argument(
            "Native aggregate libffi type graph exceeds its safety limit",
        ));
    }
    elements
        .try_reserve_exact(count)
        .map_err(|_| out_of_memory("native aggregate libffi fields"))
}

fn build_struct_ffi_type(size: usize, fields: &[FieldDescriptor]) -> Result<FfiType> {
    let mut sorted = fields.iter().collect::<Vec<_>>();
    sorted.sort_by_key(|field| field.offset);

    let mut elements = Vec::new();
    let mut cursor = 0usize;
    for field in sorted {
        if field.offset < cursor {
            return Err(invalid_argument(
                "overlapping native fields cannot be passed by value",
            ));
        }
        if field.offset > size {
            return Err(invalid_argument(
                "Native field offset exceeds aggregate size",
            ));
        }
        let gap = field.offset - cursor;
        reserve_ffi_elements(&mut elements, gap)?;
        elements.extend(std::iter::repeat_with(FfiType::u8).take(gap));

        let (field_type, field_size) = build_field_ffi_type(&field.kind)?;
        let end = field
            .offset
            .checked_add(
                field_size
                    .checked_mul(field.count)
                    .ok_or_else(|| invalid_argument("native aggregate field size overflow"))?,
            )
            .ok_or_else(|| invalid_argument("native aggregate field end overflow"))?;
        if end > size {
            return Err(invalid_argument("Native field exceeds aggregate size"));
        }
        reserve_ffi_elements(&mut elements, field.count)?;
        for _ in 0..field.count {
            elements.push(field_type.clone());
        }
        cursor = end;
    }

    if cursor > size {
        return Err(invalid_argument(
            "native aggregate fields exceed declared size",
        ));
    }
    if elements.is_empty() {
        return Err(invalid_argument(
            "By-value native aggregates require exact field ABI types",
        ));
    }
    let tail = size - cursor;
    reserve_ffi_elements(&mut elements, tail)?;
    elements.extend(std::iter::repeat_with(FfiType::u8).take(tail));
    Ok(FfiType::structure(elements))
}

fn build_field_ffi_type(kind: &FieldKind) -> Result<(FfiType, usize)> {
    Ok(match kind {
        FieldKind::I8 => (FfiType::i8(), 1),
        FieldKind::U8 => (FfiType::u8(), 1),
        FieldKind::I16 => (FfiType::i16(), 2),
        FieldKind::U16 => (FfiType::u16(), 2),
        FieldKind::I32 => (FfiType::i32(), 4),
        FieldKind::U32 => (FfiType::u32(), 4),
        FieldKind::I64 => (FfiType::i64(), 8),
        FieldKind::U64 => (FfiType::u64(), 8),
        FieldKind::Isize if std::mem::size_of::<usize>() == 4 => (FfiType::i32(), 4),
        FieldKind::Usize if std::mem::size_of::<usize>() == 4 => (FfiType::u32(), 4),
        FieldKind::Isize => (FfiType::i64(), 8),
        FieldKind::Usize => (FfiType::u64(), 8),
        FieldKind::F32 => (FfiType::f32(), 4),
        FieldKind::F64 => (FfiType::f64(), 8),
        FieldKind::Pointer { .. } | FieldKind::Handle { .. } => {
            (FfiType::pointer(), std::mem::size_of::<usize>())
        }
        FieldKind::Guid => (crate::abi::guid_libffi_type(), 16),
        FieldKind::Struct { layout, .. } => (
            build_struct_ffi_type(layout.size, &layout.fields)?,
            layout.size,
        ),
        FieldKind::Union { .. } => {
            return Err(invalid_argument(
                "nested unions cannot be passed by value safely",
            ));
        }
    })
}

#[cfg(test)]
#[path = "win32_descriptor_tests.rs"]
mod tests;
