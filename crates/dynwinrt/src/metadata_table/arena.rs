// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::alloc::Layout;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::{Arc, OnceLock, RwLock};

use windows_core::GUID;

use super::MetadataTable;
use super::type_kind::TypeKind;
use crate::native_call::PreparedMethod;
use crate::signature::MethodSignature;

// ===========================================================================
// Fast GUID hasher & lock-free struct arena
// ===========================================================================

/// Fast non-cryptographic hasher for 128-bit COM/WinRT GUIDs in `interface_methods`.
#[derive(Default)]
pub(super) struct GuidHasher(u64);

impl Hasher for GuidHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut buf = [0u8; 8];
            buf[..chunk.len()].copy_from_slice(chunk);
            self.0 = (self.0 ^ u64::from_ne_bytes(buf)).wrapping_mul(0x517cc1b727220a95);
        }
    }

    #[inline]
    fn write_u128(&mut self, i: u128) {
        self.0 = ((i as u64) ^ ((i >> 64) as u64)).wrapping_mul(0x517cc1b727220a95);
    }
}

pub(super) type GuidBuildHasher = BuildHasherDefault<GuidHasher>;
pub(super) type InterfaceMethodMap = HashMap<u128, InterfaceMethodTable, GuidBuildHasher>;

const FAST_STRUCT_SLOTS: usize = 64;

struct StructOverflow {
    len: usize,
    extra: Vec<Arc<StructLayout>>,
}

/// Append-only struct layout arena with lock-free `OnceLock` fast slots for
/// the first 64 registered structs and an `RwLock` overflow vector beyond that.
pub(super) struct StructArena {
    fast: Box<[OnceLock<Arc<StructLayout>>; FAST_STRUCT_SLOTS]>,
    overflow: RwLock<StructOverflow>,
}

impl StructArena {
    pub(super) fn new() -> Self {
        let fast = std::array::from_fn(|_| OnceLock::new());
        Self {
            fast: Box::new(fast),
            overflow: RwLock::new(StructOverflow {
                len: 0,
                extra: Vec::new(),
            }),
        }
    }

    pub(super) fn push(&self, layout: Arc<StructLayout>) -> u32 {
        let mut overflow = self.overflow.write().unwrap();
        let id = overflow.len;
        if id < FAST_STRUCT_SLOTS {
            self.fast[id]
                .set(layout)
                .expect("fast struct slot must be unoccupied");
        } else {
            overflow.extra.push(layout);
        }
        overflow.len = id + 1;
        id as u32
    }

    #[inline]
    pub(super) fn get(&self, id: u32) -> Arc<StructLayout> {
        let idx = id as usize;
        if idx < FAST_STRUCT_SLOTS {
            return Arc::clone(self.fast[idx].get().expect("struct id out of range"));
        }
        Arc::clone(&self.overflow.read().unwrap().extra[idx - FAST_STRUCT_SLOTS])
    }

    #[inline]
    pub(super) fn with<R>(&self, id: u32, f: impl FnOnce(&StructLayout) -> R) -> R {
        let idx = id as usize;
        if idx < FAST_STRUCT_SLOTS {
            return f(self.fast[idx].get().expect("struct id out of range"));
        }
        let overflow = self.overflow.read().unwrap();
        f(&overflow.extra[idx - FAST_STRUCT_SLOTS])
    }
}

// ===========================================================================
// Arena data types
// ===========================================================================

pub(super) struct RuntimeClassData {
    pub(super) name: String,
    pub(super) default_interface: TypeKind,
    pub(super) default_iid: OnceLock<GUID>,
}

pub(super) struct ParameterizedData {
    pub(super) generic_def: TypeKind,
    pub(super) args: Vec<TypeKind>,
    pub(super) iid: OnceLock<GUID>,
}

#[derive(Default)]
pub(super) struct ParameterizedArena {
    pub(super) entries: Vec<ParameterizedData>,
    pub(super) index: HashMap<(TypeKind, Vec<TypeKind>), u32>,
}

#[derive(Default)]
pub(super) struct AsyncUnaryIidCache {
    pub(super) iid: OnceLock<GUID>,
    pub(super) completed_handler_iid: OnceLock<GUID>,
    pub(super) progress_handler_iid: OnceLock<GUID>,
}

pub(super) struct InnerTypeEntry {
    pub(super) kind: TypeKind,
    pub(super) async_iids: Option<Box<AsyncUnaryIidCache>>,
}

pub(super) struct InnerTypePairEntry {
    pub(super) first: TypeKind,
    pub(super) second: TypeKind,
    pub(super) iid: OnceLock<GUID>,
    pub(super) completed_handler_iid: OnceLock<GUID>,
    pub(super) progress_handler_iid: OnceLock<GUID>,
}

/// Immutable, table-free struct layout metadata shared by `MetadataTable` and `ValueTypeData`.
///
/// Holds zero `Arc<MetadataTable>` references so retaining `Arc<StructLayout>`
/// inside `ValueTypeData` or `MetadataTable` cannot create reference cycles.
#[derive(Debug)]
pub(crate) struct StructLayout {
    /// WinRT full name (e.g. "Windows.Web.Http.HttpProgress") for IID signature computation.
    pub(crate) name: String,
    pub(crate) layout: Layout,
    pub(crate) has_non_blittable: bool,
    pub(crate) contains_com_refs: bool,
    pub(crate) contains_bool: bool,
    pub(crate) is_event_registration_token: bool,
    pub(crate) field_offsets: Box<[usize]>,
    pub(crate) field_kinds: Box<[TypeKind]>,
    pub(crate) field_sizes: Box<[usize]>,
    pub(crate) nested_struct_layouts: Box<[Option<Arc<StructLayout>>]>,
}

pub(super) struct EnumData {
    pub(super) name: String,
    pub(super) underlying: TypeKind,
    pub(super) members: Vec<(String, i32)>,
}

pub(super) struct InterfaceMethodTable {
    pub(super) method_names: Vec<String>,
    pub(super) method_indices: Vec<u32>,
    pub(super) method_prepared: Vec<Arc<PreparedMethod>>,
}

// ===========================================================================
// Arena write operations
// ===========================================================================

impl MetadataTable {
    // -----------------------------------------------------------------------
    // Type arena writes (return TypeKind, not TypeHandle)
    // -----------------------------------------------------------------------

    pub(super) fn push_runtime_class(&self, name: String, default_interface: TypeKind) -> TypeKind {
        let default_iid = match default_interface {
            TypeKind::Interface(iid) => OnceLock::from(iid),
            _ => OnceLock::new(),
        };
        let mut rcs = self.runtime_classes.write().unwrap();
        let idx = rcs.len() as u32;
        rcs.push(RuntimeClassData {
            name,
            default_interface,
            default_iid,
        });
        TypeKind::RuntimeClass(idx)
    }

    pub(super) fn push_parameterized(
        &self,
        generic_def: TypeKind,
        args: Vec<TypeKind>,
    ) -> TypeKind {
        let mut arena = self.parameterized_types.write().unwrap();
        if let Some(&existing) = arena.index.get(&(generic_def, args.clone())) {
            return TypeKind::Parameterized(existing);
        }
        let idx = arena.entries.len() as u32;
        arena.index.insert((generic_def, args.clone()), idx);
        arena.entries.push(ParameterizedData {
            generic_def,
            args,
            iid: OnceLock::new(),
        });
        TypeKind::Parameterized(idx)
    }

    pub(super) fn push_inner_type(&self, kind: TypeKind) -> u32 {
        let mut inner = self.inner_types.write().unwrap();
        let idx = inner.len() as u32;
        inner.push(InnerTypeEntry {
            kind,
            async_iids: None,
        });
        idx
    }

    pub(super) fn push_async_inner_type(&self, kind: TypeKind) -> u32 {
        let mut inner = self.inner_types.write().unwrap();
        let idx = inner.len() as u32;
        inner.push(InnerTypeEntry {
            kind,
            async_iids: Some(Box::new(AsyncUnaryIidCache::default())),
        });
        idx
    }

    pub(super) fn push_inner_type_pair(&self, a: TypeKind, b: TypeKind) -> u32 {
        let mut pairs = self.inner_type_pairs.write().unwrap();
        let idx = pairs.len() as u32;
        pairs.push(InnerTypePairEntry {
            first: a,
            second: b,
            iid: OnceLock::new(),
            completed_handler_iid: OnceLock::new(),
            progress_handler_iid: OnceLock::new(),
        });
        idx
    }

    /// Push a named struct into arena. Returns the arena index.
    /// Does NOT check for duplicates — caller must handle dedup.
    pub(super) fn push_struct(&self, name: &str, field_kinds: Vec<TypeKind>) -> u32 {
        // Compute layout and resolve any nested struct layouts BEFORE taking
        // the structs write lock so Windows SRWLOCK cannot self-deadlock.
        let struct_layout = self.build_struct_layout(name, field_kinds);
        self.structs.push(struct_layout)
    }

    pub(super) fn push_enum(
        &self,
        name: &str,
        members: Vec<(String, i32)>,
        underlying: TypeKind,
    ) -> u32 {
        let mut enums = self.enum_entries.write().unwrap();
        let id = enums.len() as u32;
        enums.push(EnumData {
            name: name.to_string(),
            underlying,
            members,
        });
        id
    }

    // -----------------------------------------------------------------------
    // Interface method table writes
    // -----------------------------------------------------------------------

    /// Atomically get or create an interface method table, deduplicated by IID.
    pub(super) fn create_interface_method_table(&self, iid: GUID) {
        self.interface_methods
            .write()
            .unwrap()
            .entry(iid.to_u128())
            .or_insert_with(|| InterfaceMethodTable {
                method_names: Vec::new(),
                method_indices: Vec::new(),
                method_prepared: Vec::new(),
            });
    }

    /// Add a method to an interface's method table. Returns the vtable index.
    /// If a method with the same name already exists, skips and returns the existing vtable index.
    pub(super) fn push_method(&self, iid: &GUID, name: &str, sig: MethodSignature) -> u32 {
        sig.assert_parameter_owners(self, name);
        let mut iface_methods = self.interface_methods.write().unwrap();
        let table = iface_methods
            .get_mut(&iid.to_u128())
            .expect("Interface not found — call register_interface first");

        // Dedup: if method name already registered, return existing vtable index
        if let Some(pos) = table.method_names.iter().position(|n| n == name) {
            return (6 + pos) as u32;
        }

        let vtable_index = 6 + table.method_indices.len();
        let method = sig.build_registered(vtable_index);
        let prepared = Arc::clone(method.prepared());
        let arena_index = self.methods.push(method);
        table.method_names.push(name.to_string());
        table.method_indices.push(arena_index);
        table.method_prepared.push(prepared);
        vtable_index as u32
    }

    // -----------------------------------------------------------------------
    // Named type index (struct, enum, runtime_class; interfaces use IID identity)
    // -----------------------------------------------------------------------

    pub(super) fn get_named_type(&self, name: &str) -> Option<TypeKind> {
        self.type_names.read().unwrap().get(name).copied()
    }

    pub(super) fn insert_named_type(&self, name: &str, kind: TypeKind) {
        self.type_names
            .write()
            .unwrap()
            .insert(name.to_string(), kind);
    }

    // -----------------------------------------------------------------------
    // Arena read operations
    // -----------------------------------------------------------------------

    pub(crate) fn get_inner_type(&self, idx: u32) -> TypeKind {
        self.inner_types.read().unwrap()[idx as usize].kind
    }

    pub(crate) fn get_inner_type_pair(&self, idx: u32) -> (TypeKind, TypeKind) {
        let pairs = self.inner_type_pairs.read().unwrap();
        let entry = &pairs[idx as usize];
        (entry.first, entry.second)
    }

    pub(crate) fn get_runtime_class(&self, idx: u32) -> (String, TypeKind) {
        let rcs = self.runtime_classes.read().unwrap();
        let rc = &rcs[idx as usize];
        (rc.name.clone(), rc.default_interface)
    }

    pub(super) fn get_cached_runtime_class_iid(&self, idx: u32) -> Option<GUID> {
        self.runtime_classes.read().unwrap()[idx as usize]
            .default_iid
            .get()
            .copied()
    }

    pub(super) fn set_cached_runtime_class_iid(&self, idx: u32, iid: GUID) -> GUID {
        *self.runtime_classes.read().unwrap()[idx as usize]
            .default_iid
            .get_or_init(|| iid)
    }

    pub(crate) fn get_parameterized(&self, idx: u32) -> (TypeKind, Vec<TypeKind>) {
        let arena = self.parameterized_types.read().unwrap();
        let p = &arena.entries[idx as usize];
        (p.generic_def, p.args.clone())
    }

    pub(super) fn get_cached_parameterized_iid(&self, idx: u32) -> Option<GUID> {
        self.parameterized_types.read().unwrap().entries[idx as usize]
            .iid
            .get()
            .copied()
    }

    pub(super) fn set_cached_parameterized_iid(&self, idx: u32, iid: GUID) -> GUID {
        *self.parameterized_types.read().unwrap().entries[idx as usize]
            .iid
            .get_or_init(|| iid)
    }

    pub(super) fn get_cached_async_unary_iid(&self, idx: u32) -> Option<GUID> {
        self.inner_types.read().unwrap()[idx as usize]
            .async_iids
            .as_ref()
            .and_then(|cache| cache.iid.get().copied())
    }

    pub(super) fn set_cached_async_unary_iid(&self, idx: u32, iid: GUID) -> GUID {
        let inner = self.inner_types.read().unwrap();
        if let Some(cache) = inner[idx as usize].async_iids.as_ref() {
            *cache.iid.get_or_init(|| iid)
        } else {
            iid
        }
    }

    pub(super) fn get_cached_async_unary_completed_handler_iid(&self, idx: u32) -> Option<GUID> {
        self.inner_types.read().unwrap()[idx as usize]
            .async_iids
            .as_ref()
            .and_then(|cache| cache.completed_handler_iid.get().copied())
    }

    pub(super) fn set_cached_async_unary_completed_handler_iid(&self, idx: u32, iid: GUID) -> GUID {
        let inner = self.inner_types.read().unwrap();
        if let Some(cache) = inner[idx as usize].async_iids.as_ref() {
            *cache.completed_handler_iid.get_or_init(|| iid)
        } else {
            iid
        }
    }

    pub(super) fn get_cached_async_unary_progress_handler_iid(&self, idx: u32) -> Option<GUID> {
        self.inner_types.read().unwrap()[idx as usize]
            .async_iids
            .as_ref()
            .and_then(|cache| cache.progress_handler_iid.get().copied())
    }

    pub(super) fn set_cached_async_unary_progress_handler_iid(&self, idx: u32, iid: GUID) -> GUID {
        let inner = self.inner_types.read().unwrap();
        if let Some(cache) = inner[idx as usize].async_iids.as_ref() {
            *cache.progress_handler_iid.get_or_init(|| iid)
        } else {
            iid
        }
    }

    pub(super) fn get_cached_async_pair_iid(&self, idx: u32) -> Option<GUID> {
        self.inner_type_pairs.read().unwrap()[idx as usize]
            .iid
            .get()
            .copied()
    }

    pub(super) fn set_cached_async_pair_iid(&self, idx: u32, iid: GUID) -> GUID {
        *self.inner_type_pairs.read().unwrap()[idx as usize]
            .iid
            .get_or_init(|| iid)
    }

    pub(super) fn get_cached_async_pair_completed_handler_iid(&self, idx: u32) -> Option<GUID> {
        self.inner_type_pairs.read().unwrap()[idx as usize]
            .completed_handler_iid
            .get()
            .copied()
    }

    pub(super) fn set_cached_async_pair_completed_handler_iid(&self, idx: u32, iid: GUID) -> GUID {
        *self.inner_type_pairs.read().unwrap()[idx as usize]
            .completed_handler_iid
            .get_or_init(|| iid)
    }

    pub(super) fn get_cached_async_pair_progress_handler_iid(&self, idx: u32) -> Option<GUID> {
        self.inner_type_pairs.read().unwrap()[idx as usize]
            .progress_handler_iid
            .get()
            .copied()
    }

    pub(super) fn set_cached_async_pair_progress_handler_iid(&self, idx: u32, iid: GUID) -> GUID {
        *self.inner_type_pairs.read().unwrap()[idx as usize]
            .progress_handler_iid
            .get_or_init(|| iid)
    }

    pub(super) fn get_enum_name(&self, idx: u32) -> String {
        self.enum_entries.read().unwrap()[idx as usize].name.clone()
    }

    pub(crate) fn underlying_kind(&self, kind: TypeKind) -> TypeKind {
        match kind {
            TypeKind::Enum(idx) => self.enum_entries.read().unwrap()[idx as usize].underlying,
            _ => kind,
        }
    }

    pub(crate) fn get_enum_member_name(&self, idx: u32, value: i32) -> Option<String> {
        let enums = self.enum_entries.read().unwrap();
        let entry = &enums[idx as usize];
        entry
            .members
            .iter()
            .find(|(_, v)| *v == value)
            .map(|(n, _)| n.clone())
    }

    pub(super) fn get_enum_members(&self, enum_name: &str) -> Option<Vec<(String, i32)>> {
        let enums = self.enum_entries.read().unwrap();
        enums
            .iter()
            .find(|e| e.name == enum_name)
            .map(|e| e.members.clone())
    }

    /// Get a stable pointer to a registered descriptor by arena index. See the safety notes
    /// on `MetadataTable::methods` for why this is sound.
    #[allow(dead_code)]
    pub(crate) fn method_ptr(&self, index: u32) -> *const crate::signature::RegisteredMethod {
        self.methods.stable_ptr(index)
    }

    #[inline]
    pub(super) fn get_method_by_vtable(
        &self,
        iid: &GUID,
        vtable_index: usize,
    ) -> Option<(u32, Arc<PreparedMethod>)> {
        if vtable_index < 6 {
            return None;
        }
        let local_index = vtable_index - 6;
        let iface_methods = self.interface_methods.read().unwrap();
        let table = iface_methods.get(&iid.to_u128())?;
        let index = *table.method_indices.get(local_index)?;
        let prepared = Arc::clone(&table.method_prepared[local_index]);
        Some((index, prepared))
    }

    pub(super) fn get_method_by_name(
        &self,
        iid: &GUID,
        name: &str,
    ) -> Option<(u32, Arc<PreparedMethod>)> {
        let iface_methods = self.interface_methods.read().unwrap();
        let table = iface_methods.get(&iid.to_u128())?;
        let pos = table.method_names.iter().position(|n| n == name)?;
        Some((
            table.method_indices[pos],
            Arc::clone(&table.method_prepared[pos]),
        ))
    }

    // -----------------------------------------------------------------------
    // Layout engine
    // -----------------------------------------------------------------------

    #[inline]
    pub(crate) fn get_struct_layout(&self, id: u32) -> Arc<StructLayout> {
        self.structs.get(id)
    }

    #[inline]
    pub(crate) fn struct_contains_com_refs(&self, id: u32) -> bool {
        self.structs.with(id, |layout| layout.contains_com_refs)
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn struct_contains_bool(&self, id: u32) -> bool {
        self.structs.with(id, |layout| layout.contains_bool)
    }

    /// Fallible native ABI element byte size for valid WinRT array element types.
    /// Returns `None` (never panicking) for non-array-element kinds such as
    /// nested `Array`, open `Generic`, `OutValue`, `ArrayOfIUnknown`, or
    /// zero-sized empty structs.
    pub(crate) fn try_array_element_size_kind(&self, kind: TypeKind) -> Option<usize> {
        if let Some(s) = kind.primitive_size() {
            return Some(s);
        }
        match kind {
            TypeKind::Struct(id) => {
                let size = self.structs.with(id, |layout| layout.layout.size());
                (size > 0).then_some(size)
            }
            TypeKind::HString
            | TypeKind::Object
            | TypeKind::Interface(_)
            | TypeKind::Delegate(_)
            | TypeKind::RuntimeClass(_)
            | TypeKind::Parameterized(_)
            | TypeKind::IAsyncAction
            | TypeKind::IAsyncActionWithProgress(_)
            | TypeKind::IAsyncOperation(_)
            | TypeKind::IAsyncOperationWithProgress(_) => {
                Some(std::mem::size_of::<*mut std::ffi::c_void>())
            }
            TypeKind::Array(_)
            | TypeKind::Generic { .. }
            | TypeKind::OutValue(_)
            | TypeKind::ArrayOfIUnknown => None,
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
            | TypeKind::Guid
            | TypeKind::HResult
            | TypeKind::Enum(_) => unreachable!("primitive_size handles all scalar/enum kinds"),
        }
    }

    pub(crate) fn size_of_kind(&self, kind: TypeKind) -> usize {
        if let Some(s) = kind.primitive_size() {
            return s;
        }
        match kind {
            TypeKind::Struct(id) => self.structs.with(id, |layout| layout.layout.size()),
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
            | TypeKind::ArrayOfIUnknown => std::mem::size_of::<*mut std::ffi::c_void>(),
            _ => panic!("size_of_kind not supported for {:?}", kind),
        }
    }

    pub(crate) fn align_of_kind(&self, kind: TypeKind) -> usize {
        if let Some(a) = kind.primitive_align() {
            return a;
        }
        match kind {
            TypeKind::Struct(id) => self.structs.with(id, |layout| layout.layout.align()),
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
            | TypeKind::ArrayOfIUnknown => std::mem::align_of::<*mut std::ffi::c_void>(),
            _ => panic!("align_of_kind not supported for {:?}", kind),
        }
    }

    pub(crate) fn layout_of_kind(&self, kind: TypeKind) -> Layout {
        let size = self.size_of_kind(kind);
        let align = self.align_of_kind(kind);
        Layout::from_size_align(size, align).unwrap()
    }

    pub(crate) fn field_count_kind(&self, kind: TypeKind) -> usize {
        match kind {
            TypeKind::Struct(id) => self.structs.with(id, |layout| layout.field_kinds.len()),
            _ => panic!("field_count: type {:?} has no fields", kind),
        }
    }

    pub(crate) fn field_offset_kind(&self, kind: TypeKind, index: usize) -> usize {
        match kind {
            TypeKind::Struct(id) => self.structs.with(id, |layout| layout.field_offsets[index]),
            _ => panic!("field_offset: type {:?} has no fields", kind),
        }
    }

    pub(crate) fn get_struct_name_and_fields(&self, id: u32) -> (String, Vec<TypeKind>) {
        self.structs
            .with(id, |entry| (entry.name.clone(), entry.field_kinds.to_vec()))
    }

    pub(crate) fn field_kind(&self, kind: TypeKind, index: usize) -> TypeKind {
        match kind {
            TypeKind::Struct(id) => self.structs.with(id, |layout| layout.field_kinds[index]),
            _ => panic!("field_kind: type {:?} has no fields", kind),
        }
    }

    pub(crate) fn libffi_type_kind(&self, kind: TypeKind) -> libffi::middle::Type {
        if let Some(t) = self.underlying_kind(kind).primitive_libffi_type() {
            return t;
        }
        match kind {
            TypeKind::Struct(id) => {
                // Clone the Arc<StructLayout> and release the structs read lock before recursing
                // so nested structs never re-acquire Windows SRWLOCK recursively.
                let struct_layout = self.get_struct_layout(id);
                let field_types: Vec<libffi::middle::Type> = struct_layout
                    .field_kinds
                    .iter()
                    .map(|f| self.libffi_type_kind(*f))
                    .collect();
                libffi::middle::Type::structure(field_types)
            }
            // Pointer-sized types (COM objects, HString handle, etc.)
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
            | TypeKind::ArrayOfIUnknown => libffi::middle::Type::pointer(),
            _ => panic!("libffi_type_kind: unsupported for {:?}", kind),
        }
    }

    fn build_struct_layout(&self, name: &str, fields: Vec<TypeKind>) -> Arc<StructLayout> {
        let mut offsets = Vec::with_capacity(fields.len());
        let mut sizes = Vec::with_capacity(fields.len());
        let mut nested = Vec::with_capacity(fields.len());
        let mut layout = Layout::from_size_align(0, 1).unwrap();
        let mut has_non_blittable = false;
        let mut contains_com_refs = false;
        let mut contains_bool = false;

        for &field in &fields {
            let (field_layout, child_layout) = match field {
                TypeKind::Struct(child_id) => {
                    let child = self.get_struct_layout(child_id);
                    has_non_blittable |= child.has_non_blittable;
                    contains_com_refs |= child.contains_com_refs;
                    contains_bool |= child.contains_bool;
                    (child.layout, Some(child))
                }
                other => {
                    has_non_blittable |= other.needs_drop();
                    contains_com_refs |=
                        other.is_com_pointer() || matches!(other, TypeKind::ArrayOfIUnknown);
                    contains_bool |= matches!(other, TypeKind::Bool);
                    (self.layout_of_kind(other), None)
                }
            };
            let (new_layout, offset) = layout.extend(field_layout).unwrap();
            offsets.push(offset);
            sizes.push(field_layout.size());
            nested.push(child_layout);
            layout = new_layout;
        }

        Arc::new(StructLayout {
            name: name.to_string(),
            layout: layout.pad_to_align(),
            has_non_blittable,
            contains_com_refs,
            contains_bool,
            is_event_registration_token: name == "Windows.Foundation.EventRegistrationToken"
                && fields == [TypeKind::I64],
            field_offsets: offsets.into_boxed_slice(),
            field_kinds: fields.into_boxed_slice(),
            field_sizes: sizes.into_boxed_slice(),
            nested_struct_layouts: nested.into_boxed_slice(),
        })
    }
}
