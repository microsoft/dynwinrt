// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Pure-Rust shared Classic COM raw runtime primitives.
//!
//! Exposed strictly under [`crate::com::raw`] and never re-exported on the
//! WinRT root surface. Both JavaScript and Python bindings delegate aligned
//! memory, invocation leases, canonical aggregate descriptor parsing/validation,
//! and standard Win32/COM/Automation cleanup to this module so both languages
//! enforce byte-identical ABI and memory-safety invariants.

use std::{
    alloc::{Layout, alloc_zeroed, dealloc},
    ffi::c_void,
    fmt,
    mem::{align_of, size_of},
    sync::{Arc, Mutex, MutexGuard, Weak},
    thread::ThreadId,
};

use windows::Win32::{
    Foundation::{E_FAIL, E_INVALIDARG, HLOCAL, LocalFree},
    System::{
        Com::{CoTaskMemFree, SAFEARRAY, STGMEDIUM, StructuredStorage::PROPVARIANT},
        Ole::{ReleaseStgMedium, SafeArrayDestroy},
        Variant::{VARIANT, VariantClear},
    },
};

use crate::com::{
    NativeStructField, NativeStructFieldType, NativeStructLayout, NativeStructScalar,
    NativeUnionField, NativeUnionFieldType, NativeUnionLayout, OwnedHandleCleanup,
};

/// Maximum serialized byte length accepted for a canonical aggregate descriptor JSON string.
pub const MAX_DESCRIPTOR_JSON_BYTES: usize = 1024 * 1024;
/// Maximum aggregate byte size accepted for raw/semantic native aggregate descriptors.
pub const MAX_AGGREGATE_BYTE_SIZE: usize = 1024 * 1024;
/// Maximum nesting depth accepted for raw native aggregate descriptors.
pub const MAX_AGGREGATE_NESTING_DEPTH: usize = 32;
/// Maximum nesting depth accepted for semantic native aggregate descriptors.
pub const MAX_SEMANTIC_AGGREGATE_DEPTH: usize = 64;
/// Maximum expanded fixed-array field count accepted for native aggregate descriptors.
pub const MAX_FIXED_FIELD_EXPANSION: usize = 65_536;
/// Maximum expanded libffi element count accepted for native aggregate descriptors.
pub const MAX_LIBFFI_ELEMENTS: usize = 65_536;

windows_link::link!(
    "kernel32.dll" "system" "GlobalFree"
    fn raw_global_free(memory: *mut c_void) -> *mut c_void
);

// ======================================================================
// Pure-Rust error types (never touch TLS IErrorInfo / RoOriginateError)
// ======================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawErrorKind {
    InvalidArgument,
    Overflow,
    OutOfBounds,
    Released,
    WrongThread,
    Poisoned,
    AllocationFailed,
    InvalidState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawError {
    kind: RawErrorKind,
    message: String,
}

impl RawError {
    pub fn new(kind: RawErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(RawErrorKind::InvalidArgument, message)
    }

    pub fn overflow(message: impl Into<String>) -> Self {
        Self::new(RawErrorKind::Overflow, message)
    }

    pub fn out_of_bounds(message: impl Into<String>) -> Self {
        Self::new(RawErrorKind::OutOfBounds, message)
    }

    pub fn released(message: impl Into<String>) -> Self {
        Self::new(RawErrorKind::Released, message)
    }

    pub fn wrong_thread(message: impl Into<String>) -> Self {
        Self::new(RawErrorKind::WrongThread, message)
    }

    pub fn poisoned(message: impl Into<String>) -> Self {
        Self::new(RawErrorKind::Poisoned, message)
    }

    pub fn allocation_failed(message: impl Into<String>) -> Self {
        Self::new(RawErrorKind::AllocationFailed, message)
    }

    pub fn invalid_state(message: impl Into<String>) -> Self {
        Self::new(RawErrorKind::InvalidState, message)
    }

    pub const fn kind(&self) -> RawErrorKind {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn into_message(self) -> String {
        self.message
    }
}

impl fmt::Display for RawError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RawError {}

#[derive(Debug)]
pub enum RawCleanupError {
    Raw(RawError),
    Windows(windows_core::Error),
}

impl fmt::Display for RawCleanupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Raw(error) => fmt::Display::fmt(error, f),
            Self::Windows(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for RawCleanupError {}

impl From<RawError> for RawCleanupError {
    fn from(error: RawError) -> Self {
        Self::Raw(error)
    }
}

impl From<windows_core::Error> for RawCleanupError {
    fn from(error: windows_core::Error) -> Self {
        Self::Windows(error)
    }
}

// ======================================================================
// Aligned raw memory, bounded external views, subview slices & leases
// ======================================================================

#[derive(Clone, Copy)]
enum RawStorageOwnership {
    Owned(Layout),
    External,
}

/// Physical backing storage for a [`RawAllocation`].
///
/// Retained by [`RawInvocationLease`] so reentrant logical `release()` during
/// a native call never deallocates memory while native code still holds a
/// pointer to it.
pub struct RawAllocationStorage {
    address: usize,
    ownership: RawStorageOwnership,
}

impl fmt::Debug for RawAllocationStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawAllocationStorage")
            .field("address", &format_args!("{:#x}", self.address))
            .field(
                "owned",
                &matches!(self.ownership, RawStorageOwnership::Owned(_)),
            )
            .finish()
    }
}

impl Drop for RawAllocationStorage {
    fn drop(&mut self) {
        if let RawStorageOwnership::Owned(layout) = self.ownership {
            let pointer = std::ptr::with_exposed_provenance_mut::<u8>(self.address);
            // Safety: `address` came from the unique successful `alloc_zeroed`
            // call for this exact `layout`, and this storage owner is created
            // once for that allocation. Its final Arc drop deallocates once.
            unsafe {
                dealloc(pointer, layout);
            }
        }
    }
}

enum RawAllocationBacking {
    Root(Arc<RawAllocationStorage>),
    Slice {
        parent: Arc<RawAllocation>,
        base_offset: usize,
    },
}

/// Physical memory lease keeping a [`RawAllocationStorage`] alive across a
/// native invocation even if the caller logically releases the allocation
/// reentrantly.
#[derive(Debug)]
pub struct RawInvocationLease {
    _storage: Arc<RawAllocationStorage>,
}

/// Weak probe observing whether a [`RawAllocationStorage`] is still kept alive
/// by an allocation or active [`RawInvocationLease`] even after every
/// `Arc<RawAllocation>` handle has been dropped.
#[derive(Clone, Debug)]
pub struct RawStorageProbe(Weak<RawAllocationStorage>);

impl RawStorageProbe {
    pub fn is_live(&self) -> bool {
        self.0.strong_count() > 0
    }
}

/// Thread-checked aligned native allocation, bounded external view, or bounded
/// subview slice.
pub struct RawAllocation {
    owner_thread: ThreadId,
    size: usize,
    alignment: usize,
    owned: bool,
    storage: Mutex<Option<RawAllocationBacking>>,
    storage_probe: Weak<RawAllocationStorage>,
}

impl fmt::Debug for RawAllocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawAllocation")
            .field("size", &self.size)
            .field("alignment", &self.alignment)
            .field("owned", &self.owned)
            .finish()
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<RawAllocationStorage>();
    assert_send_sync::<RawInvocationLease>();
    assert_send_sync::<RawStorageProbe>();
    assert_send_sync::<RawAllocation>();
};

impl RawAllocation {
    /// Allocate `size` zero-initialized bytes aligned to `alignment`.
    pub fn allocate(size: usize, alignment: usize) -> Result<Arc<Self>, RawError> {
        if size == 0 {
            return Err(RawError::invalid_argument(
                "DynComRawMemory.allocate(): size must be greater than zero",
            ));
        }
        if alignment == 0 || !alignment.is_power_of_two() {
            return Err(RawError::invalid_argument(
                "DynComRawMemory.allocate(): alignment must be a nonzero power of two",
            ));
        }
        let layout = Layout::from_size_align(size, alignment).map_err(|_| {
            RawError::invalid_argument(
                "DynComRawMemory.allocate(): size and alignment exceed platform layout limits",
            )
        })?;

        // Safety: `layout` is valid and nonzero. A null result is reported as
        // an error rather than passed to `handle_alloc_error`.
        let pointer = unsafe { alloc_zeroed(layout) };
        if pointer.is_null() {
            return Err(RawError::allocation_failed(format!(
                "DynComRawMemory.allocate(): failed to allocate {size} bytes with alignment {alignment}",
            )));
        }
        let address = pointer.expose_provenance();
        if address.checked_add(size).is_none() {
            // Safety: this unpublished allocation uses the exact layout passed
            // to `alloc_zeroed`.
            unsafe {
                dealloc(pointer, layout);
            }
            return Err(RawError::overflow(
                "DynComRawMemory.allocate(): allocation address plus size overflowed",
            ));
        }

        let storage = Arc::new(RawAllocationStorage {
            address,
            ownership: RawStorageOwnership::Owned(layout),
        });
        let storage_probe = Arc::downgrade(&storage);

        Ok(Arc::new(Self {
            owner_thread: std::thread::current().id(),
            size,
            alignment,
            owned: true,
            storage: Mutex::new(Some(RawAllocationBacking::Root(storage))),
            storage_probe,
        }))
    }

    /// Allocate a zero-initialized contiguous array of `count` elements of
    /// `element_size` bytes each.
    pub fn allocate_array(
        count: usize,
        element_size: usize,
        alignment: Option<usize>,
    ) -> Result<Arc<Self>, RawError> {
        if count == 0 || element_size == 0 {
            return Err(RawError::invalid_argument(
                "DynComRawMemory.allocateArray(): count and element size must be greater than zero",
            ));
        }
        let total_size = count.checked_mul(element_size).ok_or_else(|| {
            RawError::overflow("DynComRawMemory.allocateArray(): array byte size overflowed")
        })?;
        let alignment = alignment.unwrap_or(align_of::<usize>());
        Self::allocate(total_size, alignment)
    }

    /// Create a bounded non-owning view over an externally managed address.
    ///
    /// # Safety
    ///
    /// Safe methods on the returned [`RawAllocation`] (`read_bytes`,
    /// `write_bytes`, `read_native`, `write_native`, `with_range`,
    /// `acquire_aligned_lease`, etc.) dereference `[address, address + size)`
    /// directly, and [`Arc`]-backed [`RawInvocationLease`]s cannot extend an
    /// externally owned allocation's lifetime. The caller must guarantee:
    ///
    /// 1. For `size > 0`, `[address, address + size)` points to live,
    ///    readable/writable native memory aligned to `alignment` (and derived
    ///    from exposed provenance valid for the full range) for the entire
    ///    lifetime of the returned `Arc<RawAllocation>` **and** every derived
    ///    [`Self::slice`] view and [`RawInvocationLease`] until all of them
    ///    are released or dropped.
    /// 2. Any byte read through this view or its slices is initialized (no
    ///    uninitialized memory, trap representation, or volatile/MMIO UB), and
    ///    no concurrent writes or mutations violate Rust aliasing rules or
    ///    introduce data races while accesses or leases are active.
    pub unsafe fn external(
        address: usize,
        size: usize,
        alignment: usize,
        context: &str,
    ) -> Result<Arc<Self>, RawError> {
        if alignment == 0 || !alignment.is_power_of_two() {
            return Err(RawError::invalid_argument(format!(
                "{context}: alignment must be a nonzero power of two",
            )));
        }
        Layout::from_size_align(size, alignment).map_err(|_| {
            RawError::invalid_argument(format!(
                "{context}: size and alignment exceed platform layout limits",
            ))
        })?;
        if address == 0 && size != 0 {
            return Err(RawError::invalid_argument(format!(
                "{context}: a nonempty view requires a non-null address",
            )));
        }
        if address != 0 && address % alignment != 0 {
            return Err(RawError::invalid_argument(format!(
                "{context}: address must be aligned to {alignment} bytes",
            )));
        }
        address.checked_add(size).ok_or_else(|| {
            RawError::overflow(format!("{context}: address plus byte length overflowed"))
        })?;

        let storage = Arc::new(RawAllocationStorage {
            address,
            ownership: RawStorageOwnership::External,
        });
        let storage_probe = Arc::downgrade(&storage);
        Ok(Arc::new(Self {
            owner_thread: std::thread::current().id(),
            size,
            alignment,
            owned: false,
            storage: Mutex::new(Some(RawAllocationBacking::Root(storage))),
            storage_probe,
        }))
    }

    /// Create a bounded subview slice `[offset, offset + size)` over `self`.
    ///
    /// Releasing the returned slice invalidates only the slice; releasing
    /// `self` invalidates both `self` and all slices derived from it, while
    /// active [`RawInvocationLease`]s acquired through either keep physical
    /// backing memory alive until dropped.
    pub fn slice(
        self: &Arc<Self>,
        offset: usize,
        size: usize,
        alignment: Option<usize>,
    ) -> Result<Arc<Self>, RawError> {
        self.ensure_owner_thread()?;
        self.checked_offset(offset, size)?;
        let (root_storage, root_offset) = self.resolve_live_storage()?;
        let base_address = root_storage
            .address
            .checked_add(root_offset)
            .and_then(|addr| addr.checked_add(offset))
            .ok_or_else(|| {
                RawError::overflow("DynComRawMemory.slice(): slice address overflowed")
            })?;

        let resolved_alignment = match alignment {
            Some(align) => {
                if align == 0 || !align.is_power_of_two() {
                    return Err(RawError::invalid_argument(
                        "DynComRawMemory.slice(): alignment must be a nonzero power of two",
                    ));
                }
                if base_address != 0 && base_address % align != 0 {
                    return Err(RawError::invalid_argument(format!(
                        "DynComRawMemory.slice(): address must be aligned to {align} bytes",
                    )));
                }
                align
            }
            None => {
                if offset == 0 {
                    self.alignment
                } else {
                    self.alignment.min(1usize << offset.trailing_zeros())
                }
            }
        };

        Layout::from_size_align(size, resolved_alignment).map_err(|_| {
            RawError::invalid_argument(
                "DynComRawMemory.slice(): size and alignment exceed platform layout limits",
            )
        })?;
        base_address.checked_add(size).ok_or_else(|| {
            RawError::overflow("DynComRawMemory.slice(): address plus byte length overflowed")
        })?;

        Ok(Arc::new(Self {
            owner_thread: self.owner_thread,
            size,
            alignment: resolved_alignment,
            owned: false,
            storage: Mutex::new(Some(RawAllocationBacking::Slice {
                parent: Arc::clone(self),
                base_offset: offset,
            })),
            storage_probe: Weak::new(),
        }))
    }

    pub const fn size(&self) -> usize {
        self.size
    }

    pub const fn alignment(&self) -> usize {
        self.alignment
    }

    pub const fn owner_thread(&self) -> ThreadId {
        self.owner_thread
    }

    pub fn ensure_owner_thread(&self) -> Result<(), RawError> {
        if std::thread::current().id() == self.owner_thread {
            Ok(())
        } else {
            Err(RawError::wrong_thread(
                "Raw COM memory used from a different thread",
            ))
        }
    }

    fn lock_storage(&self) -> Result<MutexGuard<'_, Option<RawAllocationBacking>>, RawError> {
        self.storage
            .lock()
            .map_err(|_| RawError::poisoned("Raw COM memory lock is poisoned"))
    }

    fn resolve_live_storage(&self) -> Result<(Arc<RawAllocationStorage>, usize), RawError> {
        let mut current: Option<Arc<RawAllocation>>;
        let mut total_offset: usize = 0;
        let mut node: &RawAllocation = self;
        loop {
            node.ensure_owner_thread()?;
            let backing = node.lock_storage()?;
            match backing.as_ref() {
                None => return Err(RawError::released("Raw COM memory has been released")),
                Some(RawAllocationBacking::Root(storage)) => {
                    return Ok((Arc::clone(storage), total_offset));
                }
                Some(RawAllocationBacking::Slice {
                    parent,
                    base_offset,
                }) => {
                    total_offset = total_offset.checked_add(*base_offset).ok_or_else(|| {
                        RawError::overflow("Raw COM memory slice offset overflowed")
                    })?;
                    let next = Arc::clone(parent);
                    drop(backing);
                    current = Some(next);
                    node = current.as_ref().expect("assigned parent allocation");
                }
            }
        }
    }

    pub fn validate_live(&self) -> Result<(), RawError> {
        self.resolve_live_storage().map(|_| ())
    }

    pub fn acquire_invocation_lease(&self) -> Result<RawInvocationLease, RawError> {
        self.resolve_live_storage()
            .map(|(storage, _)| RawInvocationLease { _storage: storage })
    }

    pub fn checked_offset(&self, offset: usize, width: usize) -> Result<(), RawError> {
        let end = offset
            .checked_add(width)
            .ok_or_else(|| RawError::overflow("Raw COM memory offset plus width overflowed"))?;
        if end > self.size {
            return Err(RawError::out_of_bounds(format!(
                "Raw COM memory range [{offset}, {end}) exceeds allocation size {}",
                self.size
            )));
        }
        Ok(())
    }

    pub fn with_range<T>(
        &self,
        offset: usize,
        width: usize,
        operation: impl FnOnce(*mut u8) -> T,
    ) -> Result<T, RawError> {
        self.checked_offset(offset, width)?;
        let (storage, base_offset) = self.resolve_live_storage()?;
        let address = storage
            .address
            .checked_add(base_offset)
            .and_then(|addr| addr.checked_add(offset))
            .expect("validated raw memory address range");
        let pointer = std::ptr::with_exposed_provenance_mut::<u8>(address);

        // Safety: `storage` keeps the backing live without holding any mutex,
        // and checked construction plus `checked_offset` proves that `address`
        // is within or one byte past the bounded view. For external views the
        // caller guarantees that the range remains valid.
        Ok(operation(pointer))
    }

    /// Validate bounds and alignment for `T` at `offset` and return the typed
    /// pointer together with a [`RawInvocationLease`] keeping physical memory
    /// alive without holding any lock.
    pub fn acquire_aligned_lease<T>(
        &self,
        offset: usize,
    ) -> Result<(*mut T, RawInvocationLease), RawError> {
        self.checked_offset(offset, size_of::<T>())?;
        let (storage, base_offset) = self.resolve_live_storage()?;
        let address = storage
            .address
            .checked_add(base_offset)
            .and_then(|addr| addr.checked_add(offset))
            .expect("validated raw memory address range");
        if address % align_of::<T>() != 0 {
            return Err(RawError::invalid_argument(format!(
                "Raw cleanup storage must be aligned to {} bytes",
                align_of::<T>()
            )));
        }
        let pointer = std::ptr::with_exposed_provenance_mut::<T>(address);
        Ok((pointer, RawInvocationLease { _storage: storage }))
    }

    pub fn pointer_address(&self, offset: usize) -> Result<usize, RawError> {
        self.with_range(offset, 0, |pointer| pointer.expose_provenance())
    }

    /// Validate that `self` is live and suitable for an exact pointer-width
    /// COM interface output slot.
    pub fn validate_exact_output_slot(&self) -> Result<(), RawError> {
        self.validate_live()?;
        let width = size_of::<usize>();
        if self.size < width {
            return Err(RawError::invalid_argument(
                "Exact interface output slot is smaller than pointer width",
            ));
        }
        let address = self.pointer_address(0)?;
        if self.alignment < width || address % width != 0 {
            return Err(RawError::invalid_argument(
                "Exact interface output slot is not pointer-aligned",
            ));
        }
        Ok(())
    }

    pub fn read_bytes(&self, offset: usize, width: usize) -> Result<Vec<u8>, RawError> {
        self.with_range(offset, width, |pointer| {
            let mut result = Vec::new();
            result.try_reserve_exact(width).map_err(|_| {
                RawError::allocation_failed(format!(
                    "Raw COM memory read could not allocate a {width}-byte result",
                ))
            })?;
            result.resize(width, 0);
            if width != 0 {
                // Safety: both ranges are valid for `width` bytes and do not overlap.
                unsafe {
                    std::ptr::copy_nonoverlapping(pointer.cast_const(), result.as_mut_ptr(), width);
                }
            }
            Ok(result)
        })?
    }

    pub fn write_bytes(&self, offset: usize, bytes: &[u8]) -> Result<(), RawError> {
        // Safety: `bytes` is a valid Rust slice for `bytes.len()` bytes.
        unsafe { self.write_bytes_from_pointer(offset, bytes.as_ptr(), bytes.len()) }
    }

    /// # Safety
    ///
    /// `source` must be readable for `length` bytes. It may overlap the checked
    /// destination range.
    pub unsafe fn write_bytes_from_pointer(
        &self,
        offset: usize,
        source: *const u8,
        length: usize,
    ) -> Result<(), RawError> {
        self.with_range(offset, length, |pointer| {
            if length != 0 {
                // Safety: the caller validates `source`, `with_range` validates
                // `pointer`, and `copy` provides memmove semantics for overlap.
                unsafe {
                    std::ptr::copy(source, pointer, length);
                }
            }
        })
    }

    pub fn read_native<const N: usize>(&self, offset: usize) -> Result<[u8; N], RawError> {
        let bytes = self.read_bytes(offset, N)?;
        Ok(bytes
            .try_into()
            .expect("raw read length matches the requested primitive width"))
    }

    pub fn write_native<const N: usize>(
        &self,
        offset: usize,
        bytes: [u8; N],
    ) -> Result<(), RawError> {
        unsafe { self.write_bytes_from_pointer(offset, bytes.as_ptr(), bytes.len()) }
    }

    pub fn read_usize(&self, offset: usize) -> Result<usize, RawError> {
        #[cfg(target_pointer_width = "64")]
        {
            self.read_native(offset)
                .map(u64::from_ne_bytes)
                .map(|value| value as usize)
        }
        #[cfg(target_pointer_width = "32")]
        {
            self.read_native(offset)
                .map(u32::from_ne_bytes)
                .map(|value| value as usize)
        }
    }

    pub fn write_usize(&self, offset: usize, value: usize) -> Result<(), RawError> {
        self.write_native(offset, value.to_ne_bytes())
    }

    pub fn release(&self) -> Result<(), RawError> {
        self.ensure_owner_thread()?;
        let backing = self.lock_storage()?.take();
        drop(backing);
        Ok(())
    }

    /// Invalidate an externally backed allocation only if no active
    /// [`RawInvocationLease`] pins its backing storage (through this view,
    /// a derived slice, or a derived pointer).
    pub fn invalidate_external_if_unleased(
        &self,
        allow_cross_thread: bool,
    ) -> Result<(), RawError> {
        if self.owned {
            return Err(RawError::invalid_state(
                "Raw COM external memory invalidation requires an external view",
            ));
        }
        if !allow_cross_thread {
            self.ensure_owner_thread()?;
        }
        let mut backing = self.lock_storage()?;
        match backing.as_ref() {
            Some(RawAllocationBacking::Root(storage)) if Arc::strong_count(storage) > 1 => {
                return Err(RawError::invalid_state(
                    "Raw COM external memory cannot be invalidated while an active native call holds a lease on it or a derived pointer",
                ));
            }
            Some(RawAllocationBacking::Slice { .. }) => {
                return Err(RawError::invalid_state(
                    "Raw COM slice cannot be invalidated as a root external allocation",
                ));
            }
            None if self.storage_probe.strong_count() > 0 => {
                return Err(RawError::invalid_state(
                    "Raw COM external memory cannot be invalidated while an active native call holds a lease on it or a derived pointer",
                ));
            }
            _ => {}
        }
        let removed = backing.take();
        drop(backing);
        drop(removed);
        Ok(())
    }

    /// Returns a weak probe observing the underlying [`RawAllocationStorage`]
    /// for root allocations (`allocate`, `allocate_array`, `external`).
    ///
    /// Derived subview slices created via [`Self::slice`] carry an empty probe
    /// whose [`RawStorageProbe::is_live`] is always `false`; inspect the root
    /// allocation to track physical backing lifetime.
    pub fn storage_probe(&self) -> RawStorageProbe {
        RawStorageProbe(self.storage_probe.clone())
    }

    pub fn released(&self) -> Result<bool, RawError> {
        let mut current: Option<Arc<RawAllocation>>;
        let mut node: &RawAllocation = self;
        loop {
            node.ensure_owner_thread()?;
            let backing = node.lock_storage()?;
            match backing.as_ref() {
                None => return Ok(true),
                Some(RawAllocationBacking::Root(_)) => return Ok(false),
                Some(RawAllocationBacking::Slice { parent, .. }) => {
                    let next = Arc::clone(parent);
                    drop(backing);
                    current = Some(next);
                    node = current.as_ref().expect("assigned parent allocation");
                }
            }
        }
    }

    /// Returns `true` only for owned allocations whose physical backing has
    /// already been deallocated (all leases and owners dropped).
    #[doc(hidden)]
    pub fn is_physically_deallocated(&self) -> bool {
        self.owned && self.storage_probe.strong_count() == 0
    }
}

// ======================================================================
// Canonical aggregate descriptor parsing & strict raw by-value validation
// ======================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawDescriptorKind {
    Struct,
    Union,
}

#[derive(Clone, Copy)]
struct RawAggregateMetrics {
    size: usize,
    expanded_fields: usize,
    libffi_elements: usize,
}

#[derive(Clone, Copy)]
struct RawFieldMetrics {
    size: usize,
    expanded_fields: usize,
    libffi_elements: usize,
}

/// Return the canonical architecture key (`"x86"`, `"x64"`, or `"arm64"`) for
/// the current compilation target.
pub fn host_architecture() -> Result<&'static str, RawError> {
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
        Err(RawError::invalid_argument(
            "Classic COM native aggregates support only x86, x64, and ARM64",
        ))
    }
}

/// Enforce the 1 MiB byte-length DoS cap on raw JSON aggregate descriptors
/// before invoking `serde_json`.
pub fn validate_descriptor_size(descriptor: &str) -> Result<(), RawError> {
    if descriptor.len() > MAX_DESCRIPTOR_JSON_BYTES {
        return Err(RawError::invalid_argument(format!(
            "Native aggregate descriptor length {} exceeds the {MAX_DESCRIPTOR_JSON_BYTES}-byte limit",
            descriptor.len()
        )));
    }
    Ok(())
}

/// Validate that a raw aggregate name is a dot-separated qualified identifier
/// without empty or whitespace-padded segments.
pub fn validate_qualified_name(name: &str) -> Result<(), RawError> {
    let segments: Vec<_> = name.split('.').collect();
    if segments.len() < 2
        || segments
            .iter()
            .any(|segment| segment.is_empty() || segment.trim() != *segment)
    {
        return Err(RawError::invalid_argument(
            "Raw aggregate identity must be a qualified dot-separated name",
        ));
    }
    Ok(())
}

fn parse_struct_scalar(kind: &str) -> Option<NativeStructScalar> {
    Some(match kind {
        "i8" => NativeStructScalar::I8,
        "u8" => NativeStructScalar::U8,
        "i16" => NativeStructScalar::I16,
        "u16" => NativeStructScalar::U16,
        "i32" => NativeStructScalar::I32,
        "u32" => NativeStructScalar::U32,
        "i64" => NativeStructScalar::I64,
        "u64" => NativeStructScalar::U64,
        "f32" => NativeStructScalar::F32,
        "f64" => NativeStructScalar::F64,
        "isize" => NativeStructScalar::ISize,
        "usize" => NativeStructScalar::USize,
        _ => return None,
    })
}

fn semantic_json_usize(value: &serde_json::Value, name: &str) -> Result<usize, RawError> {
    value
        .get(name)
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| {
            RawError::invalid_argument(format!(
                "Native aggregate descriptor field `{name}` must be a non-negative integer"
            ))
        })
}

fn raw_descriptor_usize(value: &serde_json::Value, name: &str) -> Result<usize, RawError> {
    value
        .get(name)
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| {
            RawError::invalid_argument(format!("Raw aggregate descriptor has invalid `{name}`"))
        })
}

fn enter_semantic_aggregate(name: &str, stack: &mut Vec<String>) -> Result<(), RawError> {
    if stack.len() >= MAX_SEMANTIC_AGGREGATE_DEPTH {
        return Err(RawError::invalid_argument(format!(
            "Native aggregate `{name}` exceeds maximum nesting depth of {MAX_SEMANTIC_AGGREGATE_DEPTH}"
        )));
    }
    if stack.iter().any(|active| active == name) {
        return Err(RawError::invalid_argument(format!(
            "Native aggregate descriptor contains a recursive cycle through `{name}`"
        )));
    }
    stack.push(name.to_owned());
    Ok(())
}

fn parse_native_struct_variant_with_stack(
    name: &str,
    layout: &serde_json::Value,
    stack: &mut Vec<String>,
) -> Result<Arc<NativeStructLayout>, RawError> {
    enter_semantic_aggregate(name, stack)?;
    let result = parse_native_struct_variant_body(name, layout, stack);
    stack.pop();
    result
}

fn parse_native_struct_variant_body(
    name: &str,
    layout: &serde_json::Value,
    stack: &mut Vec<String>,
) -> Result<Arc<NativeStructLayout>, RawError> {
    let size = semantic_json_usize(layout, "size")?;
    if size > MAX_AGGREGATE_BYTE_SIZE {
        return Err(RawError::invalid_argument(format!(
            "Native struct `{name}` size {size} exceeds the {MAX_AGGREGATE_BYTE_SIZE}-byte limit"
        )));
    }
    let alignment = semantic_json_usize(layout, "alignment")?;
    let fields_json = layout
        .get("fields")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            RawError::invalid_argument("Native struct descriptor is missing `fields`")
        })?;
    if fields_json.len() > MAX_FIXED_FIELD_EXPANSION {
        return Err(RawError::invalid_argument(format!(
            "Native struct `{name}` field count exceeds the {MAX_FIXED_FIELD_EXPANSION}-field expansion limit"
        )));
    }
    let mut fields = Vec::with_capacity(fields_json.len());
    for field in fields_json {
        let field_name = field
            .get("name")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| RawError::invalid_argument("Native struct field is missing `name`"))?;
        let offset = semantic_json_usize(field, "offset")?;
        let count = u32::try_from(semantic_json_usize(field, "count")?)
            .map_err(|_| RawError::overflow("Native struct field count exceeds u32"))?;
        let typ = field
            .get("type")
            .ok_or_else(|| RawError::invalid_argument("Native struct field is missing `type`"))?;
        let kind = typ
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                RawError::invalid_argument("Native struct field type is missing `kind`")
            })?;
        let field_type = if let Some(scalar) = parse_struct_scalar(kind) {
            NativeStructFieldType::Scalar(scalar)
        } else {
            match kind {
                "guid" => NativeStructFieldType::Guid,
                "pointer" => NativeStructFieldType::Pointer,
                "struct" => {
                    let nested_name = typ
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| {
                            RawError::invalid_argument("Nested native struct is missing `name`")
                        })?;
                    let nested_layout = typ.get("layout").ok_or_else(|| {
                        RawError::invalid_argument("Nested native struct is missing `layout`")
                    })?;
                    NativeStructFieldType::Struct(parse_native_struct_variant_with_stack(
                        nested_name,
                        nested_layout,
                        stack,
                    )?)
                }
                "union" => {
                    let nested_name = typ
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| {
                            RawError::invalid_argument("Nested native union is missing `name`")
                        })?;
                    let nested_layout = typ.get("layout").ok_or_else(|| {
                        RawError::invalid_argument("Nested native union is missing `layout`")
                    })?;
                    NativeStructFieldType::Union(parse_native_union_variant_with_stack(
                        nested_name,
                        nested_layout,
                        stack,
                    )?)
                }
                _ => {
                    return Err(RawError::invalid_argument(format!(
                        "Unsupported native struct field kind `{kind}`"
                    )));
                }
            }
        };
        fields.push(
            NativeStructField::new(field_name, offset, count, field_type)
                .map_err(|err| RawError::invalid_argument(err.message()))?,
        );
    }
    NativeStructLayout::new(name, size, alignment, fields)
        .map(Arc::new)
        .map_err(|err| RawError::invalid_argument(err.message()))
}

fn parse_native_union_variant_with_stack(
    name: &str,
    layout: &serde_json::Value,
    stack: &mut Vec<String>,
) -> Result<Arc<NativeUnionLayout>, RawError> {
    enter_semantic_aggregate(name, stack)?;
    let result = parse_native_union_variant_body(name, layout, stack);
    stack.pop();
    result
}

fn parse_native_union_variant_body(
    name: &str,
    layout: &serde_json::Value,
    stack: &mut Vec<String>,
) -> Result<Arc<NativeUnionLayout>, RawError> {
    let size = semantic_json_usize(layout, "size")?;
    if size > MAX_AGGREGATE_BYTE_SIZE {
        return Err(RawError::invalid_argument(format!(
            "Native union `{name}` size {size} exceeds the {MAX_AGGREGATE_BYTE_SIZE}-byte limit"
        )));
    }
    let alignment = semantic_json_usize(layout, "alignment")?;
    let fields_json = layout
        .get("fields")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| RawError::invalid_argument("Native union descriptor is missing `fields`"))?;
    if fields_json.len() > MAX_FIXED_FIELD_EXPANSION {
        return Err(RawError::invalid_argument(format!(
            "Native union `{name}` field count exceeds the {MAX_FIXED_FIELD_EXPANSION}-field expansion limit"
        )));
    }
    let mut fields = Vec::with_capacity(fields_json.len());
    for field in fields_json {
        let field_name = field
            .get("name")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| RawError::invalid_argument("Native union field is missing `name`"))?;
        let count = u32::try_from(semantic_json_usize(field, "count")?)
            .map_err(|_| RawError::overflow("Native union field count exceeds u32"))?;
        let typ = field
            .get("type")
            .ok_or_else(|| RawError::invalid_argument("Native union field is missing `type`"))?;
        let kind = typ
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                RawError::invalid_argument("Native union field type is missing `kind`")
            })?;
        let field_type = if let Some(scalar) = parse_struct_scalar(kind) {
            NativeUnionFieldType::Scalar(scalar)
        } else {
            match kind {
                "guid" => NativeUnionFieldType::Guid,
                "pointer" => NativeUnionFieldType::Pointer,
                "struct" => {
                    let nested_name = typ
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| {
                            RawError::invalid_argument("Nested native struct is missing `name`")
                        })?;
                    let nested_layout = typ.get("layout").ok_or_else(|| {
                        RawError::invalid_argument("Nested native struct is missing `layout`")
                    })?;
                    NativeUnionFieldType::Struct(parse_native_struct_variant_with_stack(
                        nested_name,
                        nested_layout,
                        stack,
                    )?)
                }
                "union" => {
                    let nested_name = typ
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| {
                            RawError::invalid_argument("Nested native union is missing `name`")
                        })?;
                    let nested_layout = typ.get("layout").ok_or_else(|| {
                        RawError::invalid_argument("Nested native union is missing `layout`")
                    })?;
                    NativeUnionFieldType::Union(parse_native_union_variant_with_stack(
                        nested_name,
                        nested_layout,
                        stack,
                    )?)
                }
                _ => {
                    return Err(RawError::invalid_argument(format!(
                        "Unsupported native union field kind `{kind}`"
                    )));
                }
            }
        };
        fields.push(
            NativeUnionField::new(field_name, count, field_type)
                .map_err(|err| RawError::invalid_argument(err.message()))?,
        );
    }
    let complete = layout
        .get("complete")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let parsed = NativeUnionLayout::new(name, size, alignment, fields)
        .map_err(|err| RawError::invalid_argument(err.message()))?;
    let parsed = if complete {
        parsed
            .with_complete_raw_by_value()
            .map_err(|err| RawError::invalid_argument(err.message()))?
    } else {
        parsed
    };
    Ok(Arc::new(parsed))
}

/// Parse a canonical JSON native struct descriptor into a validated
/// [`NativeStructLayout`] for the current host architecture.
pub fn parse_native_struct_descriptor(
    descriptor: &str,
) -> Result<Arc<NativeStructLayout>, RawError> {
    validate_descriptor_size(descriptor)?;
    let root: serde_json::Value = serde_json::from_str(descriptor).map_err(|error| {
        RawError::invalid_argument(format!("Invalid native struct descriptor: {error}"))
    })?;
    parse_native_struct_value(&root)
}

/// Parse an already-decoded JSON value describing a native struct for the
/// current host architecture.
pub fn parse_native_struct_value(
    root: &serde_json::Value,
) -> Result<Arc<NativeStructLayout>, RawError> {
    let name = root
        .get("name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| RawError::invalid_argument("Native struct descriptor is missing `name`"))?;
    let architecture = host_architecture()?;
    let layout = root.get(architecture).ok_or_else(|| {
        RawError::invalid_argument(format!(
            "Native struct descriptor is missing `{architecture}`"
        ))
    })?;
    let parsed = parse_native_struct_variant_with_stack(name, layout, &mut Vec::new())?;
    let mut parsed = Arc::try_unwrap(parsed)
        .map_err(|_| RawError::allocation_failed("Native struct layout is unexpectedly shared"))?;
    if let Some(initializers) = root.get("initializers") {
        let initializers = initializers.as_array().ok_or_else(|| {
            RawError::invalid_argument("Native struct `initializers` must be an array")
        })?;
        for initializer in initializers {
            let kind = initializer
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    RawError::invalid_argument("Native struct initializer is missing `kind`")
                })?;
            let field = initializer
                .get("field")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    RawError::invalid_argument("Native struct initializer is missing `field`")
                })?;
            parsed = match kind {
                "sizeOfLayout" => parsed
                    .with_size_field_initializer(field)
                    .map_err(|err| RawError::invalid_argument(err.message()))?,
                _ => {
                    return Err(RawError::invalid_argument(format!(
                        "Unsupported native struct initializer `{kind}`"
                    )));
                }
            };
        }
    }
    Ok(Arc::new(parsed))
}

/// Parse a canonical JSON native union descriptor into a validated
/// [`NativeUnionLayout`] for the current host architecture.
pub fn parse_native_union_descriptor(descriptor: &str) -> Result<Arc<NativeUnionLayout>, RawError> {
    validate_descriptor_size(descriptor)?;
    let root: serde_json::Value = serde_json::from_str(descriptor).map_err(|error| {
        RawError::invalid_argument(format!("Invalid native union descriptor: {error}"))
    })?;
    parse_native_union_value(&root)
}

/// Parse an already-decoded JSON value describing a native union for the
/// current host architecture.
pub fn parse_native_union_value(
    root: &serde_json::Value,
) -> Result<Arc<NativeUnionLayout>, RawError> {
    let name = root
        .get("name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| RawError::invalid_argument("Native union descriptor is missing `name`"))?;
    let architecture = host_architecture()?;
    let layout = root.get(architecture).ok_or_else(|| {
        RawError::invalid_argument(format!(
            "Native union descriptor is missing `{architecture}`"
        ))
    })?;
    parse_native_union_variant_with_stack(name, layout, &mut Vec::new())
}

/// Parse and strictly validate a raw struct descriptor (1 MiB descriptor cap,
/// depth 32, field/libffi DoS caps, dot-qualified identity).
pub fn parse_raw_struct_descriptor(descriptor: &str) -> Result<Arc<NativeStructLayout>, RawError> {
    validate_descriptor_size(descriptor)?;
    let root: serde_json::Value = serde_json::from_str(descriptor).map_err(|error| {
        RawError::invalid_argument(format!("Invalid raw aggregate descriptor: {error}"))
    })?;
    parse_raw_struct_value(&root)
}

/// Parse and strictly validate an already-decoded raw struct descriptor value.
pub fn parse_raw_struct_value(
    root: &serde_json::Value,
) -> Result<Arc<NativeStructLayout>, RawError> {
    validate_aggregate_value_limits(root, RawDescriptorKind::Struct)?;
    let layout = parse_native_struct_value(root)?;
    validate_qualified_name(layout.name())?;
    Ok(layout)
}

/// Parse and strictly validate a raw union descriptor (1 MiB descriptor cap,
/// depth 32, field/libffi DoS caps, dot-qualified identity).
pub fn parse_raw_union_descriptor(descriptor: &str) -> Result<Arc<NativeUnionLayout>, RawError> {
    validate_descriptor_size(descriptor)?;
    let root: serde_json::Value = serde_json::from_str(descriptor).map_err(|error| {
        RawError::invalid_argument(format!("Invalid raw aggregate descriptor: {error}"))
    })?;
    parse_raw_union_value(&root)
}

/// Parse and strictly validate an already-decoded raw union descriptor value.
pub fn parse_raw_union_value(root: &serde_json::Value) -> Result<Arc<NativeUnionLayout>, RawError> {
    validate_aggregate_value_limits(root, RawDescriptorKind::Union)?;
    let layout = parse_native_union_value(root)?;
    validate_qualified_name(layout.name())?;
    Ok(layout)
}

/// Validate DoS bounds (1 MiB JSON/size, depth 32, 65,536 expanded fields,
/// 65,536 libffi elements, qualified names, non-overlapping struct fields) on
/// a raw JSON aggregate descriptor string.
pub fn validate_aggregate_descriptor_limits(
    descriptor: &str,
    kind: RawDescriptorKind,
) -> Result<(), RawError> {
    validate_descriptor_size(descriptor)?;
    let root: serde_json::Value = serde_json::from_str(descriptor).map_err(|error| {
        RawError::invalid_argument(format!("Invalid raw aggregate descriptor: {error}"))
    })?;
    validate_aggregate_value_limits(&root, kind)
}

/// Validate DoS bounds on an already-decoded raw JSON aggregate descriptor.
pub fn validate_aggregate_value_limits(
    root: &serde_json::Value,
    kind: RawDescriptorKind,
) -> Result<(), RawError> {
    let name = root
        .get("name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| RawError::invalid_argument("Raw aggregate descriptor is missing `name`"))?;
    let architecture = host_architecture()?;
    let layout = root.get(architecture).ok_or_else(|| {
        RawError::invalid_argument(format!(
            "Raw aggregate descriptor is missing `{architecture}`"
        ))
    })?;
    validate_raw_layout_limits(name, layout, kind, &mut Vec::new()).map(|_| ())
}

/// Validate a raw aggregate JSON descriptor for by-value ABI passage/return on
/// the current host architecture (strict key allowlist, exact architecture
/// schema, `complete: true` unions, Win64 3/5/6/7-byte gate, ARM64 union gate).
pub fn validate_by_value_descriptor(
    descriptor: &str,
    kind: RawDescriptorKind,
) -> Result<(), RawError> {
    validate_descriptor_size(descriptor)?;
    let root: serde_json::Value = serde_json::from_str(descriptor).map_err(|error| {
        RawError::invalid_argument(format!("Invalid raw aggregate descriptor: {error}"))
    })?;
    validate_by_value_value(&root, kind)
}

/// Validate an already-decoded raw aggregate descriptor for by-value ABI
/// passage/return on the current host architecture.
pub fn validate_by_value_value(
    root: &serde_json::Value,
    kind: RawDescriptorKind,
) -> Result<(), RawError> {
    let architecture = host_architecture()?;
    validate_by_value_value_for_arch(root, kind, architecture)
}

/// Validate an already-decoded raw aggregate descriptor for by-value ABI
/// passage/return against a specific canonical architecture key (`"x86"`,
/// `"x64"`, `"arm64"`).
pub fn validate_by_value_value_for_arch(
    root: &serde_json::Value,
    kind: RawDescriptorKind,
    architecture: &str,
) -> Result<(), RawError> {
    validate_by_value_schema(root, kind)?;
    let layout = root.get(architecture).ok_or_else(|| {
        RawError::invalid_argument(format!(
            "Raw aggregate descriptor is missing `{architecture}`"
        ))
    })?;
    let contains_union = validate_by_value_layout_for_arch(layout, kind, true, architecture)?;
    if architecture == "arm64" && contains_union {
        return Err(RawError::invalid_argument(
            "Raw ARM64 by-value unions are compile-validated but disabled until an executable ARM64 ABI oracle is available",
        ));
    }
    Ok(())
}

/// Validate the strict key allowlist and recursive schema of a raw by-value
/// aggregate descriptor across all present architecture layouts.
pub fn validate_by_value_schema(
    root: &serde_json::Value,
    kind: RawDescriptorKind,
) -> Result<(), RawError> {
    let root_keys: &[&str] = match kind {
        RawDescriptorKind::Struct => &["name", "x86", "x64", "arm64", "initializers"],
        RawDescriptorKind::Union => &["name", "x86", "x64", "arm64"],
    };
    validate_exact_raw_keys(root, root_keys, "root descriptor")?;
    let name = root
        .get("name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| RawError::invalid_argument("Raw aggregate descriptor is missing `name`"))?;
    validate_qualified_name(name)?;

    let mut architecture_count = 0usize;
    for architecture in ["x86", "x64", "arm64"] {
        if let Some(layout) = root.get(architecture) {
            architecture_count += 1;
            validate_raw_schema_layout(name, layout, kind, &mut Vec::new())?;
        }
    }
    if architecture_count == 0 {
        return Err(RawError::invalid_argument(
            "Raw aggregate descriptor must contain at least one architecture layout",
        ));
    }

    if let Some(initializers) = root.get("initializers") {
        let initializers = initializers.as_array().ok_or_else(|| {
            RawError::invalid_argument("Raw struct descriptor `initializers` must be an array")
        })?;
        for initializer in initializers {
            validate_exact_raw_keys(initializer, &["kind", "field"], "initializer")?;
            let initializer_kind = initializer
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    RawError::invalid_argument("Raw struct initializer is missing `kind`")
                })?;
            if initializer_kind != "sizeOfLayout" {
                return Err(RawError::invalid_argument(format!(
                    "Unsupported raw struct initializer `{initializer_kind}`"
                )));
            }
            initializer
                .get("field")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    RawError::invalid_argument("Raw struct initializer is missing `field`")
                })?;
        }
    }
    Ok(())
}

fn validate_raw_schema_layout(
    name: &str,
    layout: &serde_json::Value,
    kind: RawDescriptorKind,
    stack: &mut Vec<String>,
) -> Result<(), RawError> {
    validate_qualified_name(name)?;
    if stack.len() >= MAX_AGGREGATE_NESTING_DEPTH {
        return Err(RawError::invalid_argument(format!(
            "Raw aggregate `{name}` exceeds the nesting limit of {MAX_AGGREGATE_NESTING_DEPTH}",
        )));
    }
    if stack.iter().any(|active| active == name) {
        return Err(RawError::invalid_argument(format!(
            "Raw aggregate descriptor contains a recursive cycle through `{name}`",
        )));
    }
    stack.push(name.to_owned());
    let result = validate_raw_schema_layout_body(name, layout, kind, stack);
    stack.pop();
    result
}

fn validate_raw_schema_layout_body(
    name: &str,
    layout: &serde_json::Value,
    kind: RawDescriptorKind,
    stack: &mut Vec<String>,
) -> Result<(), RawError> {
    match kind {
        RawDescriptorKind::Struct => {
            validate_exact_raw_keys(layout, &["size", "alignment", "fields"], "struct layout")?
        }
        RawDescriptorKind::Union => {
            validate_exact_raw_keys(
                layout,
                &["size", "alignment", "fields", "complete"],
                "union layout",
            )?;
            if layout.get("complete").and_then(serde_json::Value::as_bool) != Some(true) {
                return Err(RawError::invalid_argument(format!(
                    "Raw by-value union `{name}` requires `complete: true`",
                )));
            }
        }
    }
    raw_descriptor_usize(layout, "size")?;
    raw_descriptor_usize(layout, "alignment")?;
    let fields = layout
        .get("fields")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            RawError::invalid_argument("Raw aggregate descriptor is missing `fields`")
        })?;
    for field in fields {
        let allowed_keys: &[&str] = match kind {
            RawDescriptorKind::Struct => &["name", "offset", "count", "type"],
            RawDescriptorKind::Union => &["name", "count", "type"],
        };
        validate_exact_raw_keys(field, allowed_keys, "aggregate field")?;
        field
            .get("name")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| RawError::invalid_argument("Raw aggregate field is missing `name`"))?;
        if matches!(kind, RawDescriptorKind::Struct) {
            raw_descriptor_usize(field, "offset")?;
        }
        let count = raw_descriptor_usize(field, "count")?;
        if count == 0 {
            return Err(RawError::invalid_argument(
                "Raw aggregate field `count` must be nonzero",
            ));
        }
        let typ = field
            .get("type")
            .ok_or_else(|| RawError::invalid_argument("Raw aggregate field is missing `type`"))?;
        validate_raw_schema_type(typ, stack)?;
    }
    Ok(())
}

fn validate_raw_schema_type(
    typ: &serde_json::Value,
    stack: &mut Vec<String>,
) -> Result<(), RawError> {
    let kind = typ
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| RawError::invalid_argument("Raw aggregate field type is missing `kind`"))?;
    match kind {
        "i8" | "u8" | "i16" | "u16" | "i32" | "u32" | "i64" | "u64" | "f32" | "f64" | "isize"
        | "usize" | "guid" | "pointer" => {
            validate_exact_raw_keys(typ, &["kind"], "scalar field type")
        }
        "struct" | "union" => {
            validate_exact_raw_keys(typ, &["kind", "name", "layout"], "nested aggregate type")?;
            let name = typ
                .get("name")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    RawError::invalid_argument("Nested raw aggregate is missing `name`")
                })?;
            let layout = typ.get("layout").ok_or_else(|| {
                RawError::invalid_argument("Nested raw aggregate is missing `layout`")
            })?;
            validate_raw_schema_layout(
                name,
                layout,
                if kind == "struct" {
                    RawDescriptorKind::Struct
                } else {
                    RawDescriptorKind::Union
                },
                stack,
            )
        }
        _ => Err(RawError::invalid_argument(format!(
            "Unsupported raw by-value aggregate field kind `{kind}`",
        ))),
    }
}

fn validate_exact_raw_keys(
    value: &serde_json::Value,
    allowed: &[&str],
    context: &str,
) -> Result<(), RawError> {
    let object = value.as_object().ok_or_else(|| {
        RawError::invalid_argument(format!("Raw by-value {context} must be an object"))
    })?;
    for key in object.keys() {
        if allowed.contains(&key.as_str()) {
            continue;
        }
        if is_explicitly_unsupported_raw_key(key) {
            return Err(RawError::invalid_argument(format!(
                "Raw by-value {context} uses unsupported ABI marker `{key}`",
            )));
        }
        return Err(RawError::invalid_argument(format!(
            "Raw by-value {context} contains unknown key `{key}`",
        )));
    }
    Ok(())
}

fn is_explicitly_unsupported_raw_key(key: &str) -> bool {
    let normalized = key
        .chars()
        .filter(|character| !matches!(character, '-' | '_'))
        .flat_map(char::to_lowercase)
        .collect::<String>();
    matches!(
        normalized.as_str(),
        "packed"
            | "pack"
            | "bitwidth"
            | "bitfield"
            | "vector"
            | "hva"
            | "flexible"
            | "flexiblearray"
            | "overaligned"
            | "customalignment"
            | "opaque"
            | "nontrivial"
            | "selectedmember"
            | "selectedmemberonly"
            | "incomplete"
    )
}

fn validate_by_value_layout_for_arch(
    layout: &serde_json::Value,
    kind: RawDescriptorKind,
    top_level: bool,
    architecture: &str,
) -> Result<bool, RawError> {
    let size = raw_descriptor_usize(layout, "size")?;
    if matches!(kind, RawDescriptorKind::Union)
        && layout.get("complete").and_then(serde_json::Value::as_bool) != Some(true)
    {
        return Err(RawError::invalid_argument(
            "Raw by-value union layouts require `complete: true` to assert that every alternative is described",
        ));
    }
    if architecture == "x64" && top_level && matches!(size, 3 | 5 | 6 | 7) {
        return Err(RawError::invalid_argument(format!(
            "Raw Win64 by-value aggregate size {size} is rejected because bundled libffi 3.5.2 has an irregular-size argument passing/copy defect for 3/5/6/7-byte structures",
        )));
    }
    let fields = layout
        .get("fields")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            RawError::invalid_argument("Raw aggregate descriptor is missing `fields`")
        })?;
    let mut contains_union = matches!(kind, RawDescriptorKind::Union);
    for field in fields {
        let typ = field
            .get("type")
            .ok_or_else(|| RawError::invalid_argument("Raw aggregate field is missing `type`"))?;
        match typ.get("kind").and_then(serde_json::Value::as_str) {
            Some("struct") | Some("union") => {
                let nested_kind =
                    if typ.get("kind").and_then(serde_json::Value::as_str) == Some("union") {
                        RawDescriptorKind::Union
                    } else {
                        RawDescriptorKind::Struct
                    };
                let nested = typ.get("layout").ok_or_else(|| {
                    RawError::invalid_argument("Nested raw aggregate is missing `layout`")
                })?;
                contains_union |=
                    validate_by_value_layout_for_arch(nested, nested_kind, false, architecture)?;
            }
            Some(_) => {}
            None => {
                return Err(RawError::invalid_argument(
                    "Raw aggregate field type is missing `kind`",
                ));
            }
        }
    }
    Ok(contains_union)
}

fn validate_raw_layout_limits(
    name: &str,
    layout: &serde_json::Value,
    kind: RawDescriptorKind,
    stack: &mut Vec<String>,
) -> Result<RawAggregateMetrics, RawError> {
    validate_qualified_name(name)?;
    if stack.len() >= MAX_AGGREGATE_NESTING_DEPTH {
        return Err(RawError::invalid_argument(format!(
            "Raw aggregate `{name}` exceeds the nesting limit of {MAX_AGGREGATE_NESTING_DEPTH}",
        )));
    }
    if stack.iter().any(|active| active == name) {
        return Err(RawError::invalid_argument(format!(
            "Raw aggregate descriptor contains a recursive cycle through `{name}`",
        )));
    }
    stack.push(name.to_owned());
    let result = validate_raw_layout_limits_body(name, layout, kind, stack);
    stack.pop();
    result
}

fn validate_raw_layout_limits_body(
    name: &str,
    layout: &serde_json::Value,
    kind: RawDescriptorKind,
    stack: &mut Vec<String>,
) -> Result<RawAggregateMetrics, RawError> {
    let size = raw_descriptor_usize(layout, "size")?;
    if size > MAX_AGGREGATE_BYTE_SIZE {
        return Err(RawError::invalid_argument(format!(
            "Raw aggregate `{name}` size {size} exceeds the {MAX_AGGREGATE_BYTE_SIZE}-byte limit",
        )));
    }
    let fields = layout
        .get("fields")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            RawError::invalid_argument("Raw aggregate descriptor is missing `fields`")
        })?;
    if fields.len() > MAX_FIXED_FIELD_EXPANSION {
        return Err(RawError::invalid_argument(format!(
            "Raw aggregate `{name}` field count exceeds the {MAX_FIXED_FIELD_EXPANSION}-field expansion limit",
        )));
    }

    let mut expanded_fields = 0usize;
    let mut libffi_elements = 0usize;
    let mut struct_fields = Vec::new();
    if matches!(kind, RawDescriptorKind::Struct) {
        struct_fields.try_reserve_exact(fields.len()).map_err(|_| {
            RawError::allocation_failed("Raw aggregate field validation allocation failed")
        })?;
    }
    for field in fields {
        let count = raw_descriptor_usize(field, "count")?;
        if count == 0 || count > MAX_FIXED_FIELD_EXPANSION {
            return Err(RawError::invalid_argument(format!(
                "Raw aggregate `{name}` field count must be between 1 and {MAX_FIXED_FIELD_EXPANSION}",
            )));
        }
        let typ = field
            .get("type")
            .ok_or_else(|| RawError::invalid_argument("Raw aggregate field is missing `type`"))?;
        let metrics = raw_field_metrics(typ, stack)?;
        let field_expansion = metrics
            .expanded_fields
            .checked_mul(count)
            .ok_or_else(|| RawError::overflow("Raw aggregate field expansion overflow"))?;
        expanded_fields = expanded_fields
            .checked_add(field_expansion)
            .ok_or_else(|| RawError::overflow("Raw aggregate field expansion overflow"))?;
        if expanded_fields > MAX_FIXED_FIELD_EXPANSION {
            return Err(RawError::invalid_argument(format!(
                "Raw aggregate `{name}` expands beyond {MAX_FIXED_FIELD_EXPANSION} fixed fields",
            )));
        }

        if matches!(kind, RawDescriptorKind::Struct) {
            let offset = raw_descriptor_usize(field, "offset")?;
            let field_size = metrics
                .size
                .checked_mul(count)
                .ok_or_else(|| RawError::overflow("Raw aggregate field byte size overflow"))?;
            let field_ffi_elements = metrics
                .libffi_elements
                .checked_mul(count)
                .ok_or_else(|| RawError::overflow("Raw aggregate libffi expansion overflow"))?;
            struct_fields.push((offset, field_size, field_ffi_elements));
        }
    }

    if matches!(kind, RawDescriptorKind::Struct) {
        struct_fields.sort_unstable_by_key(|field| field.0);
        let mut cursor = 0usize;
        for (offset, field_size, field_ffi_elements) in struct_fields {
            let padding = offset.checked_sub(cursor).ok_or_else(|| {
                RawError::invalid_argument(format!("Raw aggregate `{name}` fields overlap"))
            })?;
            libffi_elements = libffi_elements
                .checked_add(padding)
                .and_then(|value| value.checked_add(field_ffi_elements))
                .ok_or_else(|| RawError::overflow("Raw aggregate libffi expansion overflow"))?;
            if libffi_elements > MAX_LIBFFI_ELEMENTS {
                return Err(RawError::invalid_argument(format!(
                    "Raw aggregate `{name}` expands beyond {MAX_LIBFFI_ELEMENTS} libffi elements",
                )));
            }
            cursor = offset
                .checked_add(field_size)
                .ok_or_else(|| RawError::overflow("Raw aggregate field end overflow"))?;
        }
        let tail_padding = size.checked_sub(cursor).ok_or_else(|| {
            RawError::invalid_argument(format!("Raw aggregate `{name}` fields exceed its size"))
        })?;
        libffi_elements = libffi_elements
            .checked_add(tail_padding)
            .ok_or_else(|| RawError::overflow("Raw aggregate libffi expansion overflow"))?;
        if libffi_elements > MAX_LIBFFI_ELEMENTS {
            return Err(RawError::invalid_argument(format!(
                "Raw aggregate `{name}` expands beyond {MAX_LIBFFI_ELEMENTS} libffi elements",
            )));
        }
    }

    Ok(RawAggregateMetrics {
        size,
        expanded_fields,
        libffi_elements,
    })
}

fn raw_field_metrics(
    typ: &serde_json::Value,
    stack: &mut Vec<String>,
) -> Result<RawFieldMetrics, RawError> {
    let kind = typ
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| RawError::invalid_argument("Raw aggregate field type is missing `kind`"))?;
    let scalar = |size| {
        Ok(RawFieldMetrics {
            size,
            expanded_fields: 1,
            libffi_elements: 1,
        })
    };
    match kind {
        "i8" | "u8" => scalar(1),
        "i16" | "u16" => scalar(2),
        "i32" | "u32" | "f32" => scalar(4),
        "i64" | "u64" | "f64" => scalar(8),
        "isize" | "usize" | "pointer" => scalar(size_of::<usize>()),
        "guid" => Ok(RawFieldMetrics {
            size: 16,
            expanded_fields: 1,
            libffi_elements: 11,
        }),
        "struct" => {
            let name = typ
                .get("name")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| RawError::invalid_argument("Nested raw struct is missing `name`"))?;
            let layout = typ.get("layout").ok_or_else(|| {
                RawError::invalid_argument("Nested raw struct is missing `layout`")
            })?;
            let metrics =
                validate_raw_layout_limits(name, layout, RawDescriptorKind::Struct, stack)?;
            Ok(RawFieldMetrics {
                size: metrics.size,
                expanded_fields: metrics.expanded_fields,
                libffi_elements: metrics.libffi_elements,
            })
        }
        "union" => {
            let name = typ
                .get("name")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| RawError::invalid_argument("Nested raw union is missing `name`"))?;
            let layout = typ.get("layout").ok_or_else(|| {
                RawError::invalid_argument("Nested raw union is missing `layout`")
            })?;
            let metrics =
                validate_raw_layout_limits(name, layout, RawDescriptorKind::Union, stack)?;
            Ok(RawFieldMetrics {
                size: metrics.size,
                expanded_fields: metrics.expanded_fields,
                // A nonhomogeneous carrier can expand to one element per byte.
                // This conservative bound keeps raw libffi construction bounded.
                libffi_elements: metrics.size,
            })
        }
        _ => Err(RawError::invalid_argument(format!(
            "Unsupported raw aggregate field kind `{kind}`",
        ))),
    }
}

// ======================================================================
// Standard Win32 / COM / Automation raw cleanup primitives
// ======================================================================

/// Free a COM task-memory pointer (`CoTaskMemFree`). A null address is a no-op.
///
/// # Safety
/// Non-null `address` must be an owned `CoTaskMemAlloc`-compatible pointer.
pub unsafe fn co_task_mem_free(address: usize) -> windows_core::Result<()> {
    if address != 0 {
        unsafe {
            CoTaskMemFree(Some(std::ptr::with_exposed_provenance_mut::<c_void>(
                address,
            )));
        }
    }
    Ok(())
}

/// Free a Win32 local-heap allocation (`LocalFree`). A null address is a no-op.
///
/// # Safety
/// Non-null `address` must be an owned `LocalAlloc` handle.
pub unsafe fn local_free(address: usize) -> windows_core::Result<()> {
    if address == 0 {
        return Ok(());
    }
    let result = unsafe {
        LocalFree(Some(HLOCAL(
            std::ptr::with_exposed_provenance_mut::<c_void>(address),
        )))
    };
    if !result.0.is_null() {
        let error = windows_core::Error::from_thread();
        return Err(if error.code().0 == 0 {
            windows_core::Error::new(E_FAIL, "LocalFree failed")
        } else {
            error
        });
    }
    Ok(())
}

/// Free a Win32 global-heap allocation (`GlobalFree`). A null address is a no-op.
///
/// # Safety
/// Non-null `address` must be an owned `GlobalAlloc` handle.
pub unsafe fn global_free(address: usize) -> windows_core::Result<()> {
    if address == 0 {
        return Ok(());
    }
    let result =
        unsafe { raw_global_free(std::ptr::with_exposed_provenance_mut::<c_void>(address)) };
    if !result.is_null() {
        let error = windows_core::Error::from_thread();
        return Err(if error.code().0 == 0 {
            windows_core::Error::new(E_FAIL, "GlobalFree failed")
        } else {
            error
        });
    }
    Ok(())
}

/// Free an Automation `BSTR` (`SysFreeString`). A null address is a no-op.
///
/// # Safety
/// Non-null `address` must be an owned `BSTR` allocation.
pub unsafe fn sys_free_string(address: usize) -> windows_core::Result<()> {
    if address != 0 {
        drop(unsafe {
            windows_core::BSTR::from_raw(std::ptr::with_exposed_provenance_mut::<u16>(address))
        });
    }
    Ok(())
}

/// Destroy an Automation `SAFEARRAY` (`SafeArrayDestroy`). A null address is a no-op.
///
/// # Safety
/// Non-null `address` must be an owned `SAFEARRAY*`.
pub unsafe fn safe_array_destroy(address: usize) -> windows_core::Result<()> {
    if address == 0 {
        return Ok(());
    }
    unsafe { SafeArrayDestroy(std::ptr::with_exposed_provenance::<SAFEARRAY>(address)) }
}

/// Clear an Automation `VARIANT` at `ptr` (`VariantClear`).
///
/// # Safety
/// `ptr` must point to an initialized, properly aligned `VARIANT`.
pub unsafe fn variant_clear(ptr: *mut c_void) -> windows_core::Result<()> {
    if ptr.is_null() || !(ptr as usize).is_multiple_of(align_of::<VARIANT>()) {
        return Err(windows_core::Error::from_hresult(E_INVALIDARG));
    }
    unsafe { VariantClear(ptr.cast::<VARIANT>()) }
}

/// Clear an Automation `VARIANT` stored inside `memory` at `offset`, holding a
/// [`RawInvocationLease`] across `VariantClear`.
///
/// # Safety
/// The bytes at `[offset, offset + size_of::<VARIANT>())` must hold a valid
/// initialized `VARIANT`.
pub unsafe fn variant_clear_in(
    memory: &RawAllocation,
    offset: usize,
) -> Result<(), RawCleanupError> {
    let (ptr, _lease) = memory.acquire_aligned_lease::<VARIANT>(offset)?;
    unsafe { VariantClear(ptr) }.map_err(RawCleanupError::Windows)
}

/// Clear a structured-storage `PROPVARIANT` at `ptr` (`PropVariantClear`).
///
/// # Safety
/// `ptr` must point to an initialized, properly aligned `PROPVARIANT`.
pub unsafe fn prop_variant_clear(ptr: *mut c_void) -> windows_core::Result<()> {
    if ptr.is_null() || !(ptr as usize).is_multiple_of(align_of::<PROPVARIANT>()) {
        return Err(windows_core::Error::from_hresult(E_INVALIDARG));
    }
    unsafe {
        windows::Win32::System::Com::StructuredStorage::PropVariantClear(ptr.cast::<PROPVARIANT>())
    }
}

/// Clear a structured-storage `PROPVARIANT` stored inside `memory` at `offset`,
/// holding a [`RawInvocationLease`] across `PropVariantClear`.
///
/// # Safety
/// The bytes at `[offset, offset + size_of::<PROPVARIANT>())` must hold a valid
/// initialized `PROPVARIANT`.
pub unsafe fn prop_variant_clear_in(
    memory: &RawAllocation,
    offset: usize,
) -> Result<(), RawCleanupError> {
    let (ptr, _lease) = memory.acquire_aligned_lease::<PROPVARIANT>(offset)?;
    unsafe { windows::Win32::System::Com::StructuredStorage::PropVariantClear(ptr) }
        .map_err(RawCleanupError::Windows)
}

/// Release an OLE `STGMEDIUM` at `ptr` (`ReleaseStgMedium`) and zero its bytes.
///
/// # Safety
/// `ptr` must point to an initialized, properly aligned `STGMEDIUM`.
pub unsafe fn release_stg_medium(ptr: *mut c_void) -> windows_core::Result<()> {
    if ptr.is_null() || !(ptr as usize).is_multiple_of(align_of::<STGMEDIUM>()) {
        return Err(windows_core::Error::from_hresult(E_INVALIDARG));
    }
    unsafe {
        ReleaseStgMedium(ptr.cast::<STGMEDIUM>());
        std::ptr::write_bytes(ptr.cast::<u8>(), 0, size_of::<STGMEDIUM>());
    }
    Ok(())
}

/// Release an OLE `STGMEDIUM` stored inside `memory` at `offset`, zero its
/// bytes, and hold a [`RawInvocationLease`] across `ReleaseStgMedium`.
///
/// # Safety
/// The bytes at `[offset, offset + size_of::<STGMEDIUM>())` must hold a valid
/// initialized `STGMEDIUM`.
pub unsafe fn release_stg_medium_in(
    memory: &RawAllocation,
    offset: usize,
) -> Result<(), RawCleanupError> {
    let (ptr, _lease) = memory.acquire_aligned_lease::<STGMEDIUM>(offset)?;
    unsafe {
        ReleaseStgMedium(ptr);
        std::ptr::write_bytes(ptr.cast::<u8>(), 0, size_of::<STGMEDIUM>());
    }
    Ok(())
}

/// Run one of the 6 standard Win32 handle cleanups via [`OwnedHandleCleanup`].
///
/// # Safety
/// See [`OwnedHandleCleanup::cleanup_address`].
pub unsafe fn cleanup_owned_handle(
    cleanup: OwnedHandleCleanup,
    address: usize,
) -> windows_core::Result<()> {
    unsafe { cleanup.cleanup_address(address) }
}

/// Close a kernel `HANDLE` (`CloseHandle`).
///
/// # Safety
/// `address` must be an owned Win32 kernel handle (or invalid probe value).
pub unsafe fn close_handle(address: usize) -> windows_core::Result<()> {
    unsafe { OwnedHandleCleanup::CloseHandle.cleanup_address(address) }
}

/// Close a registry `HKEY` (`RegCloseKey`).
///
/// # Safety
/// `address` must be an owned Win32 `HKEY` (or invalid probe value).
pub unsafe fn reg_close_key(address: usize) -> windows_core::Result<()> {
    unsafe { OwnedHandleCleanup::RegCloseKey.cleanup_address(address) }
}

/// Delete a GDI `HGDIOBJ` via `system_helpers` (`gdi32.dll!DeleteObject`).
///
/// # Safety
/// `address` must be an owned GDI object handle (or invalid probe value).
pub unsafe fn delete_object(address: usize) -> windows_core::Result<()> {
    unsafe { OwnedHandleCleanup::DeleteObject.cleanup_address(address) }
}

/// Destroy an `HICON` via `system_helpers` (`user32.dll!DestroyIcon`).
///
/// # Safety
/// `address` must be an owned Win32 `HICON` (or invalid probe value).
pub unsafe fn destroy_icon(address: usize) -> windows_core::Result<()> {
    unsafe { OwnedHandleCleanup::DestroyIcon.cleanup_address(address) }
}

/// Destroy an `HMENU` via `system_helpers` (`user32.dll!DestroyMenu`).
///
/// # Safety
/// `address` must be an owned Win32 `HMENU` on its owning thread (or invalid probe value).
pub unsafe fn destroy_menu(address: usize) -> windows_core::Result<()> {
    unsafe { OwnedHandleCleanup::DestroyMenu.cleanup_address(address) }
}

/// Delete a GDI device context `HDC` via `system_helpers` (`gdi32.dll!DeleteDC`).
///
/// # Safety
/// `address` must be an owned GDI `HDC` (or invalid probe value).
pub unsafe fn delete_dc(address: usize) -> windows_core::Result<()> {
    unsafe { OwnedHandleCleanup::DeleteDC.cleanup_address(address) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{
        Graphics::Gdi::{BITMAP, CreateBitmap, CreateCompatibleDC, GetObjectW, HGDIOBJ},
        System::{
            Com::CoTaskMemAlloc,
            Memory::{GMEM_FIXED, GlobalAlloc, LMEM_FIXED, LocalAlloc},
            Ole::SafeArrayCreateVector,
            Registry::{HKEY_CURRENT_USER, KEY_READ, RegOpenKeyExW},
            Threading::CreateEventW,
            Variant::VT_UI1,
        },
        UI::WindowsAndMessaging::{CreateIcon, CreatePopupMenu, IsMenu},
    };

    fn arch_descriptor(name: &str, layout: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "name": name,
            "x86": layout,
            "x64": layout,
            "arm64": layout,
        })
    }

    #[test]
    fn raw_allocation_align_zero_slice_array_and_lease_deferral() {
        let mem = RawAllocation::allocate(64, 16).unwrap();
        assert_eq!(mem.size(), 64);
        assert_eq!(mem.alignment(), 16);
        assert_eq!(mem.pointer_address(0).unwrap() % 16, 0);
        assert_eq!(mem.read_bytes(0, 64).unwrap(), vec![0u8; 64]);
        assert!(!mem.released().unwrap());
        assert!(!mem.is_physically_deallocated());

        // Write through parent, read/mutate through slice, verify bounds & alignment.
        mem.write_native(16, 0x1122_3344u32.to_ne_bytes()).unwrap();
        let sub = mem.slice(16, 24, Some(16)).unwrap();
        assert_eq!(sub.size(), 24);
        assert_eq!(sub.alignment(), 16);
        assert_eq!(
            sub.pointer_address(0).unwrap(),
            mem.pointer_address(16).unwrap()
        );
        assert_eq!(
            u32::from_ne_bytes(sub.read_native(0).unwrap()),
            0x1122_3344u32
        );
        sub.write_native(4, 0x5566_7788u32.to_ne_bytes()).unwrap();
        assert_eq!(
            u32::from_ne_bytes(mem.read_native(20).unwrap()),
            0x5566_7788u32
        );
        assert_eq!(
            sub.read_bytes(20, 5).unwrap_err().kind(),
            RawErrorKind::OutOfBounds
        );

        // Natural alignment derivation for offset 8 under 16-byte parent -> 8.
        let natural_sub = mem.slice(8, 16, None).unwrap();
        assert_eq!(natural_sub.alignment(), 8);
        // Misaligned explicit slice alignment fails closed.
        assert_eq!(
            mem.slice(8, 16, Some(16)).unwrap_err().kind(),
            RawErrorKind::InvalidArgument
        );
        assert_eq!(
            mem.slice(48, 17, None).unwrap_err().kind(),
            RawErrorKind::OutOfBounds
        );
        assert_eq!(
            mem.slice(usize::MAX, 1, None).unwrap_err().kind(),
            RawErrorKind::Overflow
        );

        // Releasing a slice invalidates only the slice, never the parent.
        natural_sub.release().unwrap();
        assert!(natural_sub.released().unwrap());
        assert!(!mem.released().unwrap());
        assert!(!sub.released().unwrap());

        // Lease acquired through a slice keeps physical storage alive across
        // parent release() until the lease drops.
        let lease = sub.acquire_invocation_lease().unwrap();
        let addr_before = sub.pointer_address(0).unwrap();
        mem.release().unwrap();
        assert!(mem.released().unwrap());
        assert!(sub.released().unwrap());
        assert_eq!(
            sub.read_bytes(0, 4).unwrap_err().kind(),
            RawErrorKind::Released
        );
        assert!(!mem.is_physically_deallocated());
        // Physical bytes remain readable while the invocation lease is live.
        let live_word =
            unsafe { std::ptr::with_exposed_provenance::<u32>(addr_before).read_unaligned() };
        assert_eq!(live_word, 0x1122_3344u32);
        drop(lease);
        assert!(mem.is_physically_deallocated());

        // allocate_array checks zero and overflow.
        assert_eq!(
            RawAllocation::allocate_array(0, 8, None)
                .unwrap_err()
                .kind(),
            RawErrorKind::InvalidArgument
        );
        assert_eq!(
            RawAllocation::allocate_array(8, 0, None)
                .unwrap_err()
                .kind(),
            RawErrorKind::InvalidArgument
        );
        assert_eq!(
            RawAllocation::allocate_array(usize::MAX, 2, None)
                .unwrap_err()
                .kind(),
            RawErrorKind::Overflow
        );
        let arr = RawAllocation::allocate_array(4, 8, Some(8)).unwrap();
        assert_eq!(arr.size(), 32);
        assert_eq!(arr.alignment(), 8);
        arr.release().unwrap();
        assert!(arr.is_physically_deallocated());
    }

    #[test]
    fn raw_allocation_enforces_owner_thread_and_external_view_non_ownership() {
        let mem = RawAllocation::allocate(16, 8).unwrap();
        let foreign = Arc::clone(&mem);
        std::thread::spawn(move || {
            assert_eq!(
                foreign.validate_live().unwrap_err().kind(),
                RawErrorKind::WrongThread
            );
            assert_eq!(
                foreign.release().unwrap_err().kind(),
                RawErrorKind::WrongThread
            );
            assert_eq!(
                foreign.slice(0, 8, None).unwrap_err().kind(),
                RawErrorKind::WrongThread
            );
        })
        .join()
        .unwrap();
        mem.release().unwrap();
        assert!(mem.is_physically_deallocated());

        let mut stack_buf = [0u64; 4];
        // Safety: `stack_buf` is initialized, aligned to `align_of::<u64>()`,
        // exclusively owned by this test frame, and outlives `ext`.
        let ext = unsafe {
            RawAllocation::external(
                stack_buf.as_mut_ptr().expose_provenance(),
                size_of_val(&stack_buf),
                align_of::<u64>(),
                "test",
            )
        }
        .unwrap();
        ext.write_native(8, 0xCAFE_BABEu64.to_ne_bytes()).unwrap();
        assert_eq!(stack_buf[1], 0xCAFE_BABEu64);
        ext.release().unwrap();
        assert!(!ext.is_physically_deallocated());
    }

    #[test]
    fn invalidate_external_if_unleased_enforces_root_slice_manual_release_and_thread_checks() {
        let mut stack_buf = [0u64; 4];
        // Safety: `stack_buf` outlives every view, slice, and lease in this test.
        let ext = unsafe {
            RawAllocation::external(
                stack_buf.as_mut_ptr().expose_provenance(),
                size_of_val(&stack_buf),
                align_of::<u64>(),
                "test",
            )
        }
        .unwrap();
        let slice = ext.slice(8, 16, None).unwrap();

        // Slices cannot be invalidated as root external allocations.
        assert_eq!(
            slice
                .invalidate_external_if_unleased(false)
                .unwrap_err()
                .kind(),
            RawErrorKind::InvalidState
        );

        // Owned allocations are rejected.
        let owned = RawAllocation::allocate(16, 8).unwrap();
        assert_eq!(
            owned
                .invalidate_external_if_unleased(false)
                .unwrap_err()
                .kind(),
            RawErrorKind::InvalidState
        );
        owned.release().unwrap();

        // Active lease on root view blocks invalidation.
        let root_lease = ext.acquire_invocation_lease().unwrap();
        assert_eq!(
            ext.invalidate_external_if_unleased(false)
                .unwrap_err()
                .kind(),
            RawErrorKind::InvalidState
        );
        assert!(!ext.released().unwrap());
        drop(root_lease);

        // Active lease on derived slice blocks root invalidation (and even after manual release).
        let slice_lease = slice.acquire_invocation_lease().unwrap();
        assert_eq!(
            ext.invalidate_external_if_unleased(false)
                .unwrap_err()
                .kind(),
            RawErrorKind::InvalidState
        );
        ext.release().unwrap();
        assert!(ext.released().unwrap());
        assert_eq!(
            ext.invalidate_external_if_unleased(false)
                .unwrap_err()
                .kind(),
            RawErrorKind::InvalidState
        );
        drop(slice_lease);
        ext.invalidate_external_if_unleased(false).unwrap();

        // Storage probe remains live while a RawInvocationLease outlives every Arc<RawAllocation>.
        let ext_leased = unsafe {
            RawAllocation::external(
                stack_buf.as_mut_ptr().expose_provenance(),
                size_of_val(&stack_buf),
                align_of::<u64>(),
                "test",
            )
        }
        .unwrap();
        let probe = ext_leased.storage_probe();
        assert!(probe.is_live());
        let lease = ext_leased.acquire_invocation_lease().unwrap();
        drop(ext_leased);
        assert!(probe.is_live());
        drop(lease);
        assert!(!probe.is_live());

        // Cross-thread check respects `allow_cross_thread`.
        let ext2 = unsafe {
            RawAllocation::external(
                stack_buf.as_mut_ptr().expose_provenance(),
                size_of_val(&stack_buf),
                align_of::<u64>(),
                "test",
            )
        }
        .unwrap();
        let ext2_bg = Arc::clone(&ext2);
        std::thread::spawn(move || {
            assert_eq!(
                ext2_bg
                    .invalidate_external_if_unleased(false)
                    .unwrap_err()
                    .kind(),
                RawErrorKind::WrongThread
            );
            ext2_bg.invalidate_external_if_unleased(true).unwrap();
        })
        .join()
        .unwrap();
        assert!(ext2.released().unwrap());
    }

    #[test]
    fn invalidate_external_if_unleased_enforces_leases_and_cross_thread_policy() {
        let mut stack_buf = [0u64; 4];
        // Safety: `stack_buf` is initialized, aligned to `align_of::<u64>()`,
        // exclusively owned by this test frame, and outlives `ext`.
        let ext = unsafe {
            RawAllocation::external(
                stack_buf.as_mut_ptr().expose_provenance(),
                size_of_val(&stack_buf),
                align_of::<u64>(),
                "test",
            )
        }
        .unwrap();
        let sub = ext.slice(8, 16, Some(align_of::<u64>())).unwrap();

        // Slice cannot be invalidated directly as a root view.
        assert_eq!(
            sub.invalidate_external_if_unleased(false)
                .unwrap_err()
                .kind(),
            RawErrorKind::InvalidState
        );

        // Owned allocations are rejected.
        let owned = RawAllocation::allocate(16, 8).unwrap();
        assert_eq!(
            owned
                .invalidate_external_if_unleased(false)
                .unwrap_err()
                .kind(),
            RawErrorKind::InvalidState
        );
        owned.release().unwrap();

        // Active lease acquired through a slice pins the root and rejects invalidation
        // both on the owner thread and across threads.
        let lease = sub.acquire_invocation_lease().unwrap();
        assert_eq!(
            ext.invalidate_external_if_unleased(false)
                .unwrap_err()
                .kind(),
            RawErrorKind::InvalidState
        );
        assert_eq!(
            ext.invalidate_external_if_unleased(true)
                .unwrap_err()
                .kind(),
            RawErrorKind::InvalidState
        );
        assert!(!ext.released().unwrap());
        assert!(!sub.released().unwrap());

        // Cross-thread call with `allow_cross_thread = false` fails with WrongThread.
        let ext_wrong_thread = Arc::clone(&ext);
        std::thread::spawn(move || {
            assert_eq!(
                ext_wrong_thread
                    .invalidate_external_if_unleased(false)
                    .unwrap_err()
                    .kind(),
                RawErrorKind::WrongThread
            );
            // Even with `allow_cross_thread = true`, an active lease still blocks invalidation.
            assert_eq!(
                ext_wrong_thread
                    .invalidate_external_if_unleased(true)
                    .unwrap_err()
                    .kind(),
                RawErrorKind::InvalidState
            );
        })
        .join()
        .unwrap();

        // Dropping the lease allows cross-thread invalidation (`allow_cross_thread = true`),
        // which atomically invalidates both the root view and its child slice.
        drop(lease);
        let ext_gc_thread = Arc::clone(&ext);
        std::thread::spawn(move || {
            ext_gc_thread.invalidate_external_if_unleased(true).unwrap();
            // Idempotent once already invalidated.
            ext_gc_thread.invalidate_external_if_unleased(true).unwrap();
        })
        .join()
        .unwrap();

        assert!(ext.released().unwrap());
        assert!(sub.released().unwrap());
        assert_eq!(
            sub.pointer_address(0).unwrap_err().kind(),
            RawErrorKind::Released
        );
        // Owner-thread call on already-invalidated view is also idempotent.
        ext.invalidate_external_if_unleased(false).unwrap();

        // Even if `release()` cleared `backing` to `None` while an active lease
        // still pins `storage`, `storage_probe` catches the active lease and
        // rejects invalidation until the lease drops.
        let ext2 = unsafe {
            RawAllocation::external(
                stack_buf.as_mut_ptr().expose_provenance(),
                size_of_val(&stack_buf),
                align_of::<u64>(),
                "test-probe",
            )
        }
        .unwrap();
        let lease2 = ext2.acquire_invocation_lease().unwrap();
        ext2.release().unwrap();
        assert_eq!(
            ext2.invalidate_external_if_unleased(false)
                .unwrap_err()
                .kind(),
            RawErrorKind::InvalidState
        );
        assert_eq!(
            ext2.invalidate_external_if_unleased(true)
                .unwrap_err()
                .kind(),
            RawErrorKind::InvalidState
        );
        drop(lease2);
        ext2.invalidate_external_if_unleased(false).unwrap();
        ext2.invalidate_external_if_unleased(true).unwrap();
    }

    #[test]
    fn descriptor_dos_limits_reject_oversized_json_depth_fields_and_libffi() {
        // 1 MiB JSON string cap enforced before JSON parsing.
        let huge = " ".repeat(MAX_DESCRIPTOR_JSON_BYTES + 1);
        assert_eq!(
            parse_raw_struct_descriptor(&huge).unwrap_err().kind(),
            RawErrorKind::InvalidArgument
        );
        assert_eq!(
            parse_native_struct_descriptor(&huge).unwrap_err().kind(),
            RawErrorKind::InvalidArgument
        );
        assert_eq!(
            validate_by_value_descriptor(&huge, RawDescriptorKind::Struct)
                .unwrap_err()
                .kind(),
            RawErrorKind::InvalidArgument
        );

        // Depth 32 (33 structs total) rejected for raw descriptors:
        // - via `parse_raw_struct_value` (e.g. decoded Python Mapping) hits our depth-32 guard
        // - via JSON string hits serde_json's recursion limit as well.
        let mut nested = serde_json::json!({
            "size": 4,
            "alignment": 4,
            "fields": [{ "name": "v", "offset": 0, "count": 1, "type": { "kind": "u32" } }]
        });
        for depth in (0..MAX_AGGREGATE_NESTING_DEPTH).rev() {
            nested = serde_json::json!({
                "size": 4,
                "alignment": 4,
                "fields": [{
                    "name": "inner",
                    "offset": 0,
                    "count": 1,
                    "type": {
                        "kind": "struct",
                        "name": format!("Tests.Depth{depth}"),
                        "layout": nested
                    }
                }]
            });
        }
        let too_deep_value = arch_descriptor("Tests.TooDeepRoot", nested);
        let err = parse_raw_struct_value(&too_deep_value).unwrap_err();
        assert!(err.message().contains("nesting limit"), "{err}");
        assert!(parse_raw_struct_descriptor(&too_deep_value.to_string()).is_err());

        // Expanded field cap (65,536).
        let too_many_fields = arch_descriptor(
            "Tests.TooManyFields",
            serde_json::json!({
                "size": MAX_FIXED_FIELD_EXPANSION + 1,
                "alignment": 1,
                "fields": [{
                    "name": "bytes",
                    "offset": 0,
                    "count": MAX_FIXED_FIELD_EXPANSION + 1,
                    "type": { "kind": "u8" }
                }]
            }),
        )
        .to_string();
        assert!(
            parse_raw_struct_descriptor(&too_many_fields)
                .unwrap_err()
                .message()
                .contains("field count")
        );

        // libffi element cap (65,536) via interior padding.
        let too_many_ffi = arch_descriptor(
            "Tests.TooManyFfi",
            serde_json::json!({
                "size": MAX_LIBFFI_ELEMENTS + 4,
                "alignment": 4,
                "fields": [{
                    "name": "tail",
                    "offset": MAX_LIBFFI_ELEMENTS,
                    "count": 1,
                    "type": { "kind": "u32" }
                }]
            }),
        )
        .to_string();
        assert!(
            parse_raw_struct_descriptor(&too_many_ffi)
                .unwrap_err()
                .message()
                .contains("libffi elements")
        );

        // Size > 1 MiB rejected.
        let oversized = arch_descriptor(
            "Tests.Oversized",
            serde_json::json!({
                "size": MAX_AGGREGATE_BYTE_SIZE + 1,
                "alignment": 1,
                "fields": [{ "name": "v", "offset": 0, "count": 1, "type": { "kind": "u8" } }]
            }),
        )
        .to_string();
        assert!(parse_raw_struct_descriptor(&oversized).is_err());
    }

    #[test]
    fn by_value_validation_enforces_strict_keys_win64_irregular_sizes_and_arm64_unions() {
        // Win64 top-level 3/5/6/7-byte aggregates rejected on x64, allowed on x86/arm64.
        for bad_size in [3usize, 5, 6, 7] {
            let desc = arch_descriptor(
                "Tests.IrregularSize",
                serde_json::json!({
                    "size": bad_size,
                    "alignment": 1,
                    "fields": [{
                        "name": "bytes",
                        "offset": 0,
                        "count": bad_size,
                        "type": { "kind": "u8" }
                    }]
                }),
            );
            let x64_err = validate_by_value_value_for_arch(&desc, RawDescriptorKind::Struct, "x64")
                .unwrap_err();
            assert!(x64_err.message().contains("3/5/6/7-byte"), "{x64_err}");
            assert!(
                validate_by_value_value_for_arch(&desc, RawDescriptorKind::Struct, "x86").is_ok()
            );
            assert!(
                validate_by_value_value_for_arch(&desc, RawDescriptorKind::Struct, "arm64").is_ok()
            );
        }

        // Complete union: allowed on x86 & x64, rejected on arm64.
        let union_desc = arch_descriptor(
            "Tests.CompleteUnion",
            serde_json::json!({
                "size": 8,
                "alignment": 8,
                "complete": true,
                "fields": [
                    { "name": "u", "count": 1, "type": { "kind": "u64" } },
                    { "name": "f", "count": 1, "type": { "kind": "f64" } }
                ]
            }),
        );
        assert!(
            validate_by_value_value_for_arch(&union_desc, RawDescriptorKind::Union, "x64").is_ok()
        );
        assert!(
            validate_by_value_value_for_arch(&union_desc, RawDescriptorKind::Union, "x86").is_ok()
        );
        let arm64_err =
            validate_by_value_value_for_arch(&union_desc, RawDescriptorKind::Union, "arm64")
                .unwrap_err();
        assert!(arm64_err.message().contains("ARM64"), "{arm64_err}");

        // Struct containing a complete union is also rejected on arm64.
        let struct_with_union = arch_descriptor(
            "Tests.StructWithUnion",
            serde_json::json!({
                "size": 16,
                "alignment": 8,
                "fields": [
                    { "name": "tag", "offset": 0, "count": 1, "type": { "kind": "u32" } },
                    {
                        "name": "payload",
                        "offset": 8,
                        "count": 1,
                        "type": {
                            "kind": "union",
                            "name": "Tests.InnerUnion",
                            "layout": {
                                "size": 8,
                                "alignment": 8,
                                "complete": true,
                                "fields": [{ "name": "u", "count": 1, "type": { "kind": "u64" } }]
                            }
                        }
                    }
                ]
            }),
        );
        assert!(
            validate_by_value_value_for_arch(&struct_with_union, RawDescriptorKind::Struct, "x64")
                .is_ok()
        );
        assert!(
            validate_by_value_value_for_arch(
                &struct_with_union,
                RawDescriptorKind::Struct,
                "arm64"
            )
            .unwrap_err()
            .message()
            .contains("ARM64")
        );

        // Incomplete union rejected everywhere.
        let incomplete_union = arch_descriptor(
            "Tests.IncompleteUnion",
            serde_json::json!({
                "size": 8,
                "alignment": 8,
                "fields": [{ "name": "u", "count": 1, "type": { "kind": "u64" } }]
            }),
        );
        assert!(
            validate_by_value_value_for_arch(&incomplete_union, RawDescriptorKind::Union, "x64")
                .unwrap_err()
                .message()
                .contains("complete: true")
        );

        // Unsupported ABI markers & unknown keys rejected.
        let mut packed = struct_with_union.clone();
        packed["x64"]["packed"] = serde_json::Value::Bool(true);
        assert!(
            validate_by_value_value_for_arch(&packed, RawDescriptorKind::Struct, "x64")
                .unwrap_err()
                .message()
                .contains("unsupported ABI marker")
        );
        let mut unknown = struct_with_union;
        unknown["extraKey"] = serde_json::Value::Bool(true);
        assert!(
            validate_by_value_value_for_arch(&unknown, RawDescriptorKind::Struct, "x64")
                .unwrap_err()
                .message()
                .contains("unknown key")
        );
    }

    #[test]
    fn all_six_owned_handle_cleanups_succeed_on_real_handles_and_fail_on_invalid() {
        // Verify exact parsing & round-trip string names.
        for (name, expected, affine) in [
            ("DeleteObject", OwnedHandleCleanup::DeleteObject, false),
            ("CloseHandle", OwnedHandleCleanup::CloseHandle, false),
            ("RegCloseKey", OwnedHandleCleanup::RegCloseKey, false),
            ("DestroyIcon", OwnedHandleCleanup::DestroyIcon, false),
            ("DestroyMenu", OwnedHandleCleanup::DestroyMenu, true),
            ("DeleteDC", OwnedHandleCleanup::DeleteDC, false),
        ] {
            assert_eq!(OwnedHandleCleanup::parse(name), Some(expected));
            assert_eq!(expected.as_str(), name);
            assert_eq!(expected.default_thread_affine(), affine);
            expected.resolve_helper().unwrap();
            // Null handle must fail closed without panicking.
            assert!(unsafe { expected.cleanup_address(0) }.is_err());
        }
        assert_eq!(OwnedHandleCleanup::parse("UnknownCleanup"), None);
        assert_eq!(OwnedHandleCleanup::parse("CloseHandle "), None);

        // 1. DeleteObject (HBITMAP)
        let bmp = unsafe { CreateBitmap(2, 2, 1, 1, None) };
        assert!(!bmp.is_invalid());
        unsafe { delete_object(bmp.0 as usize) }.unwrap();
        let mut info = BITMAP::default();
        assert_eq!(
            unsafe {
                GetObjectW(
                    HGDIOBJ(bmp.0),
                    size_of::<BITMAP>() as i32,
                    Some((&mut info as *mut BITMAP).cast()),
                )
            },
            0
        );

        // 2. CloseHandle (Event HANDLE)
        let ev = unsafe { CreateEventW(None, true, false, None) }.unwrap();
        unsafe { close_handle(ev.0 as usize) }.unwrap();
        assert!(unsafe { close_handle(ev.0 as usize) }.is_err());

        // 3. RegCloseKey (HKEY)
        let mut key = windows::Win32::System::Registry::HKEY::default();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                windows_core::w!("Software"),
                Some(0),
                KEY_READ,
                &mut key,
            )
        };
        assert!(status.is_ok());
        unsafe { reg_close_key(key.0 as usize) }.unwrap();
        assert!(unsafe { reg_close_key(0x1234_567b) }.is_err());

        // 4. DestroyIcon (HICON)
        let and_mask = [0xffu8; 32];
        let xor_mask = [0u8; 32];
        let icon = unsafe { CreateIcon(None, 16, 16, 1, 1, and_mask.as_ptr(), xor_mask.as_ptr()) }
            .unwrap();
        unsafe { destroy_icon(icon.0 as usize) }.unwrap();
        assert!(unsafe { destroy_icon(icon.0 as usize) }.is_err());

        // 5. DestroyMenu (HMENU)
        let menu = unsafe { CreatePopupMenu() }.unwrap();
        assert!(unsafe { IsMenu(menu) }.as_bool());
        unsafe { destroy_menu(menu.0 as usize) }.unwrap();
        assert!(!unsafe { IsMenu(menu) }.as_bool());
        assert!(unsafe { destroy_menu(menu.0 as usize) }.is_err());

        // 6. DeleteDC (HDC)
        let dc = unsafe { CreateCompatibleDC(None) };
        assert!(!dc.is_invalid());
        unsafe { delete_dc(dc.0 as usize) }.unwrap();
        assert!(unsafe { delete_dc(dc.0 as usize) }.is_err());
    }

    #[test]
    fn standard_raw_memory_and_automation_cleanups_work() {
        let cotask = unsafe { CoTaskMemAlloc(16) };
        assert!(!cotask.is_null());
        unsafe { co_task_mem_free(cotask as usize) }.unwrap();
        unsafe { co_task_mem_free(0) }.unwrap();

        let local = unsafe { LocalAlloc(LMEM_FIXED, 16) }.unwrap();
        unsafe { local_free(local.0 as usize) }.unwrap();
        unsafe { local_free(0) }.unwrap();

        let global = unsafe { GlobalAlloc(GMEM_FIXED, 16) }.unwrap();
        unsafe { global_free(global.0 as usize) }.unwrap();
        unsafe { global_free(0) }.unwrap();

        let bstr = windows_core::BSTR::from("core raw cleanup");
        let bstr_addr = bstr.as_ptr() as usize;
        std::mem::forget(bstr);
        unsafe { sys_free_string(bstr_addr) }.unwrap();
        unsafe { sys_free_string(0) }.unwrap();

        let sa = unsafe { SafeArrayCreateVector(VT_UI1, 0, 4) };
        assert!(!sa.is_null());
        unsafe { safe_array_destroy(sa as usize) }.unwrap();
        unsafe { safe_array_destroy(0) }.unwrap();

        let var_mem = RawAllocation::allocate(size_of::<VARIANT>(), align_of::<VARIANT>()).unwrap();
        unsafe { variant_clear_in(&var_mem, 0) }.unwrap();
        var_mem.release().unwrap();

        let pv_mem =
            RawAllocation::allocate(size_of::<PROPVARIANT>(), align_of::<PROPVARIANT>()).unwrap();
        unsafe { prop_variant_clear_in(&pv_mem, 0) }.unwrap();
        pv_mem.release().unwrap();

        let stg_mem =
            RawAllocation::allocate(size_of::<STGMEDIUM>(), align_of::<STGMEDIUM>()).unwrap();
        unsafe { release_stg_medium_in(&stg_mem, 0) }.unwrap();
        stg_mem.release().unwrap();
    }

    #[test]
    fn failed_com_call_cleans_up_all_six_owned_handle_output_kinds() {
        use crate::MetadataTable;
        use crate::com::{InterfaceBase, MethodSignature, Type, register_interface};
        use windows::Win32::Foundation::E_ACCESSDENIED;
        use windows_core::{GUID, HRESULT};

        #[repr(C)]
        struct HandleOutputCall {
            vtable: *const *mut c_void,
            handle: *mut c_void,
        }

        unsafe extern "system" fn write_handle_and_fail(
            this: *mut c_void,
            output: *mut *mut c_void,
        ) -> HRESULT {
            let call = unsafe { &*this.cast::<HandleOutputCall>() };
            unsafe { *output = call.handle };
            E_ACCESSDENIED
        }

        let run_case = |cleanup: OwnedHandleCleanup, handle: *mut c_void| {
            let table = MetadataTable::new();
            let iface = register_interface(
                &table,
                "Tests.IOwnedHandleFailureCleanup",
                GUID::from_u128(0x9999_8888_7777_6666_5555_4444_3333_2222),
                InterfaceBase::IUnknown,
            )
            .add_method_at(
                3,
                "Produce",
                MethodSignature::new(&table).add_out(Type::owned_handle_output(cleanup)),
            )
            .unwrap();
            let mut vtable = [std::ptr::null_mut(); 4];
            vtable[3] = write_handle_and_fail as *mut c_void;
            let mut call = HandleOutputCall {
                vtable: vtable.as_ptr(),
                handle,
            };
            let err = unsafe {
                iface.method(3).unwrap().invoke_values_with_output_kinds(
                    (&mut call as *mut HandleOutputCall).cast(),
                    &[],
                )
            }
            .unwrap_err();
            assert!(
                matches!(err, crate::Error::WindowsError(ref e) if e.code() == E_ACCESSDENIED),
                "{cleanup:?}: unexpected error {err:?}"
            );
        };

        // 1. DeleteObject
        let bmp = unsafe { CreateBitmap(1, 1, 1, 1, None) };
        assert!(!bmp.is_invalid());
        run_case(OwnedHandleCleanup::DeleteObject, bmp.0);
        let mut info = BITMAP::default();
        assert_eq!(
            unsafe {
                GetObjectW(
                    HGDIOBJ(bmp.0),
                    size_of::<BITMAP>() as i32,
                    Some((&mut info as *mut BITMAP).cast()),
                )
            },
            0
        );

        // 2. CloseHandle
        let ev = unsafe { CreateEventW(None, true, false, None) }.unwrap();
        run_case(OwnedHandleCleanup::CloseHandle, ev.0);
        assert!(unsafe { close_handle(ev.0 as usize) }.is_err());

        // 3. RegCloseKey
        let mut key = windows::Win32::System::Registry::HKEY::default();
        assert!(
            unsafe {
                RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    windows_core::w!("Software"),
                    Some(0),
                    KEY_READ,
                    &mut key,
                )
            }
            .is_ok()
        );
        run_case(OwnedHandleCleanup::RegCloseKey, key.0);
        assert!(unsafe { reg_close_key(key.0 as usize) }.is_err());

        // 4. DestroyIcon
        let and_mask = [0xffu8; 32];
        let xor_mask = [0u8; 32];
        let icon = unsafe { CreateIcon(None, 16, 16, 1, 1, and_mask.as_ptr(), xor_mask.as_ptr()) }
            .unwrap();
        run_case(OwnedHandleCleanup::DestroyIcon, icon.0);
        assert!(unsafe { destroy_icon(icon.0 as usize) }.is_err());

        // 5. DestroyMenu
        let menu = unsafe { CreatePopupMenu() }.unwrap();
        run_case(OwnedHandleCleanup::DestroyMenu, menu.0);
        assert!(!unsafe { IsMenu(menu) }.as_bool());

        // 6. DeleteDC
        let dc = unsafe { CreateCompatibleDC(None) };
        assert!(!dc.is_invalid());
        run_case(OwnedHandleCleanup::DeleteDC, dc.0);
        assert!(unsafe { delete_dc(dc.0 as usize) }.is_err());
    }
}
