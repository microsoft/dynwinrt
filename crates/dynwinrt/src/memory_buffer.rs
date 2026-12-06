// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, LazyLock, Mutex};

use windows::Foundation::{IClosable, IMemoryBuffer, IMemoryBufferReference};
use windows_core::{GUID, HRESULT, IUnknown, Interface};

use crate::{Error, Result, WinRTValue};

/// `Windows.Foundation.IMemoryBuffer` interface IID.
pub const IID_IMEMORY_BUFFER: GUID = GUID::from_u128(0xfbc4dd2a_245b_11e4_af98_689423260cf8);
/// `Windows.Foundation.IMemoryBufferReference` interface IID.
pub const IID_IMEMORY_BUFFER_REFERENCE: GUID =
    GUID::from_u128(0xfbc4dd29_245b_11e4_af98_689423260cf8);
/// COM `IMemoryBufferByteAccess` interface IID (`MemoryBuffer.h`).
pub const IID_IMEMORY_BUFFER_BYTE_ACCESS: GUID =
    GUID::from_u128(0x5b0d3235_4dba_4d44_865e_8f1d0e4fd04d);
/// `Windows.Foundation.IClosable` interface IID.
pub const IID_ICLOSABLE: GUID = GUID::from_u128(0x30d5a829_7fa4_4026_83bb_d75bae4ea99e);

const E_NOINTERFACE: HRESULT = HRESULT(0x80004002u32 as i32);

windows_core::imp::define_interface!(
    IMemoryBufferByteAccess,
    IMemoryBufferByteAccessVtbl,
    0x5b0d3235_4dba_4d44_865e_8f1d0e4fd04d
);
windows_core::imp::interface_hierarchy!(IMemoryBufferByteAccess, IUnknown);

#[repr(C)]
pub struct IMemoryBufferByteAccessVtbl {
    base__: windows_core::IUnknown_Vtbl,
    get_buffer: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32) -> HRESULT,
}

#[derive(Default)]
struct IdentityState {
    leases: usize,
    closing: usize,
}

static ACTIVE_LEASE_COUNT: AtomicUsize = AtomicUsize::new(0);
static IN_FLIGHT_FAST_CLOSES: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_LEASE_IDENTITIES: LazyLock<Mutex<HashMap<usize, IdentityState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static FAST_CLOSE_WAIT_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
static FAST_CLOSE_CV: LazyLock<Condvar> = LazyLock::new(Condvar::new);

thread_local! {
    static THREAD_FAST_CLOSING_PTRS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

fn release_fast_close() {
    IN_FLIGHT_FAST_CLOSES.fetch_sub(1, Ordering::SeqCst);
    if ACTIVE_LEASE_COUNT.load(Ordering::SeqCst) != 0 {
        let _wait_guard = FAST_CLOSE_WAIT_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        FAST_CLOSE_CV.notify_all();
    }
}

struct ActiveLeaseCountGuard(bool);

impl ActiveLeaseCountGuard {
    fn disarm(mut self) {
        self.0 = false;
    }
}

impl Drop for ActiveLeaseCountGuard {
    fn drop(&mut self) {
        if self.0 {
            ACTIVE_LEASE_COUNT.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

struct LeaseTracking {
    identity_key: usize,
}

impl LeaseTracking {
    fn register(identity_key: usize) -> Result<Self> {
        ACTIVE_LEASE_COUNT.fetch_add(1, Ordering::SeqCst);
        let active_guard = ActiveLeaseCountGuard(true);

        // Reject re-entrant lease acquisition from a synchronous Closed
        // callback running inside a fast-path IClosable::Close() for this same
        // COM identity on the current thread.
        let same_thread_closing_self = THREAD_FAST_CLOSING_PTRS
            .try_with(|ptrs| {
                let borrowed = ptrs.borrow();
                for &raw_ptr in borrowed.iter() {
                    let raw = raw_ptr as *mut c_void;
                    if let Some(obj) = unsafe { IUnknown::from_raw_borrowed(&raw) }
                        && let Ok(key) = canonical_identity_key(obj)
                        && key == identity_key
                    {
                        return true;
                    }
                }
                false
            })
            .unwrap_or(false);
        if same_thread_closing_self {
            return Err(Error::MemoryBufferInUse { count: 1 });
        }

        // Wait for any cross-thread fast-path IClosable::Close() that began
        // before our ACTIVE_LEASE_COUNT increment to finish before calling
        // CreateReference() / GetBuffer().
        let own_fast_closes = THREAD_FAST_CLOSING_PTRS
            .try_with(|ptrs| ptrs.borrow().len())
            .unwrap_or(0);
        if IN_FLIGHT_FAST_CLOSES.load(Ordering::SeqCst) > own_fast_closes {
            let mut wait_guard = FAST_CLOSE_WAIT_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while IN_FLIGHT_FAST_CLOSES.load(Ordering::SeqCst) > own_fast_closes {
                wait_guard = FAST_CLOSE_CV
                    .wait(wait_guard)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        }

        let mut map = ACTIVE_LEASE_IDENTITIES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = map.entry(identity_key).or_default();
        if entry.closing > 0 {
            let count = entry.closing;
            return Err(Error::MemoryBufferInUse { count });
        }
        entry.leases += 1;
        drop(map);
        active_guard.disarm();
        Ok(Self { identity_key })
    }
}

impl Drop for LeaseTracking {
    fn drop(&mut self) {
        let mut map = ACTIVE_LEASE_IDENTITIES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = map.get_mut(&self.identity_key) {
            entry.leases = entry.leases.saturating_sub(1);
            if entry.leases == 0 && entry.closing == 0 {
                map.remove(&self.identity_key);
            }
        }
        drop(map);
        ACTIVE_LEASE_COUNT.fetch_sub(1, Ordering::SeqCst);
    }
}

enum CloseGuardKind {
    Fast,
    Tracked { identity_key: usize },
}

/// RAII guard held across an `IClosable::Close()` native call to prevent
/// concurrent `MemoryBufferLease` acquisition / use-after-free while keeping a
/// lock-free, QI-free fast path when no memory buffer leases are active.
pub struct MemoryBufferCloseGuard {
    kind: CloseGuardKind,
}

impl Drop for MemoryBufferCloseGuard {
    fn drop(&mut self) {
        match self.kind {
            CloseGuardKind::Fast => {
                let _ = THREAD_FAST_CLOSING_PTRS.try_with(|ptrs| {
                    ptrs.borrow_mut().pop();
                });
                release_fast_close();
            }
            CloseGuardKind::Tracked { identity_key } => {
                let mut map = ACTIVE_LEASE_IDENTITIES
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(entry) = map.get_mut(&identity_key) {
                    entry.closing = entry.closing.saturating_sub(1);
                    if entry.leases == 0 && entry.closing == 0 {
                        map.remove(&identity_key);
                    }
                }
            }
        }
    }
}

/// Enter a close guard before invoking `IClosable::Close()` on `object`.
///
/// When no `MemoryBufferLease` is active (`ACTIVE_LEASE_COUNT == 0`), takes a
/// lock-free, QI-free fast path synchronized via `SeqCst` atomics against any
/// concurrent lease acquisition. Otherwise verifies under the per-identity
/// registry that `object` has zero active leases and holds a `closing` slot
/// until the returned guard drops after `Close()` returns.
pub fn enter_memory_buffer_close_guard(object: &IUnknown) -> Result<MemoryBufferCloseGuard> {
    IN_FLIGHT_FAST_CLOSES.fetch_add(1, Ordering::SeqCst);
    if ACTIVE_LEASE_COUNT.load(Ordering::SeqCst) == 0 {
        let _ = THREAD_FAST_CLOSING_PTRS
            .try_with(|ptrs| ptrs.borrow_mut().push(object.as_raw() as usize));
        return Ok(MemoryBufferCloseGuard {
            kind: CloseGuardKind::Fast,
        });
    }
    release_fast_close();

    let identity_key = canonical_identity_key(object)?;
    let mut map = ACTIVE_LEASE_IDENTITIES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = map.entry(identity_key).or_default();
    if entry.leases > 0 {
        let count = entry.leases;
        return Err(Error::MemoryBufferInUse { count });
    }
    entry.closing += 1;
    drop(map);
    Ok(MemoryBufferCloseGuard {
        kind: CloseGuardKind::Tracked { identity_key },
    })
}

/// Closes a newly created private `IMemoryBufferReference` if an error occurs
/// before ownership is transferred into [`MemoryBufferLease`].
struct CloseReferenceOnDrop(Option<IMemoryBufferReference>);

impl CloseReferenceOnDrop {
    fn take(mut self) -> IMemoryBufferReference {
        self.0.take().expect("private IMemoryBufferReference")
    }
}

impl Drop for CloseReferenceOnDrop {
    fn drop(&mut self) {
        if let Some(reference) = self.0.take() {
            if let Ok(closable) = reference.cast::<IClosable>() {
                let _ = closable.Close();
            }
        }
    }
}

/// Fast-path check for whether any `MemoryBufferLease` is currently active in
/// this process. Intended to guard `IClosable::Close()` with a single atomic
/// load when no memory buffer views are exported.
#[inline]
pub fn has_active_memory_buffer_leases() -> bool {
    ACTIVE_LEASE_COUNT.load(Ordering::Acquire) != 0
}

fn canonical_identity_key(object: &IUnknown) -> Result<usize> {
    let identity: IUnknown = object.cast().map_err(Error::WindowsError)?;
    Ok(identity.as_raw() as usize)
}

/// Return the number of active [`MemoryBufferLease`] exports currently pinning
/// `object`'s canonical COM `IUnknown` identity.
pub fn active_memory_buffer_lease_count(object: &IUnknown) -> Result<usize> {
    if !has_active_memory_buffer_leases() {
        return Ok(0);
    }
    let key = canonical_identity_key(object)?;
    let map = ACTIVE_LEASE_IDENTITIES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Ok(map.get(&key).map_or(0, |state| state.leases))
}

/// Reject `IClosable::Close()` while `object`'s canonical COM identity has an
/// active [`MemoryBufferLease`] export.
pub fn check_memory_buffer_close_allowed(object: &IUnknown) -> Result<()> {
    let count = active_memory_buffer_lease_count(object)?;
    if count > 0 {
        return Err(Error::MemoryBufferInUse { count });
    }
    Ok(())
}

fn validate_capacity(capacity: u32) -> Result<usize> {
    let len = isize::try_from(capacity).map_err(|_| {
        Error::WindowsError(windows_core::Error::new(
            windows_core::HRESULT(0x80070057u32 as i32),
            format!(
                "IMemoryBuffer capacity {capacity} exceeds maximum supported slice length {}",
                isize::MAX
            ),
        ))
    })?;
    Ok(len as usize)
}

fn query_byte_access(reference: &IUnknown) -> Result<IMemoryBufferByteAccess> {
    reference.cast().map_err(Error::WindowsError)
}

fn query_byte_span(
    reference: &IMemoryBufferReference,
) -> Result<(IMemoryBufferByteAccess, *mut u8, usize)> {
    let owner: IUnknown = reference.cast().map_err(Error::WindowsError)?;
    let access = query_byte_access(&owner)?;
    let mut bytes = std::ptr::null_mut();
    let mut capacity = 0u32;
    unsafe {
        (Interface::vtable(&access).get_buffer)(
            Interface::as_raw(&access),
            &mut bytes,
            &mut capacity,
        )
    }
    .ok()
    .map_err(Error::WindowsError)?;
    let len = validate_capacity(capacity)?;
    if len > 0 && bytes.is_null() {
        return Err(Error::NullMemoryBufferPointer { capacity: len });
    }
    Ok((access, bytes, len))
}

/// Owns live COM references to a WinRT `Windows.Foundation.IMemoryBufferReference`
/// and its `IMemoryBufferByteAccess` interface, exposing the validated byte span
/// captured at acquisition time.
///
/// Two ownership modes are supported:
/// - Acquired from an `IMemoryBuffer` via `CreateReference()`: owns the private
///   `IMemoryBufferReference` (plus an owning ref to the `IMemoryBuffer`) and
///   calls `IClosable::Close()` on that private reference when dropped.
/// - Acquired directly from an existing `IMemoryBufferReference`: borrows the
///   caller's reference without closing it on drop.
///
/// In both modes the caller-visible object's canonical `IUnknown` identity is
/// tracked while the lease is alive so `IClosable::Close()` fails closed with
/// [`Error::MemoryBufferInUse`] until all leases are released.
pub struct MemoryBufferLease {
    access: Option<IMemoryBufferByteAccess>,
    reference: Option<IMemoryBufferReference>,
    owner: Option<IMemoryBuffer>,
    close_reference_on_drop: bool,
    tracking: Option<LeaseTracking>,
    ptr: *mut u8,
    len: usize,
}

impl std::fmt::Debug for MemoryBufferLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryBufferLease")
            .field("len", &self.len)
            .field("owns_reference", &self.close_reference_on_drop)
            .finish()
    }
}

impl MemoryBufferLease {
    /// Byte length (`capacity`) reported by `IMemoryBufferByteAccess::GetBuffer`.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Backing allocation capacity in bytes (identical to [`Self::len`]).
    pub fn capacity(&self) -> usize {
        self.len
    }

    /// True when this lease acquired a private `IMemoryBufferReference` via
    /// `IMemoryBuffer::CreateReference()` and will close it on drop.
    pub fn owns_reference(&self) -> bool {
        self.close_reference_on_drop
    }

    /// Non-null pointer to the start of the buffer (returns a valid dangling
    /// pointer when `len == 0` and the underlying COM object returned null).
    pub fn as_ptr(&self) -> *const u8 {
        if self.len == 0 && self.ptr.is_null() {
            std::ptr::NonNull::<u8>::dangling().as_ptr()
        } else {
            self.ptr
        }
    }

    /// Non-null mutable pointer to the start of the buffer (returns a valid
    /// dangling pointer when `len == 0` and the underlying COM object returned null).
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        if self.len == 0 && self.ptr.is_null() {
            std::ptr::NonNull::<u8>::dangling().as_ptr()
        } else {
            self.ptr
        }
    }

    /// Borrow the buffer bytes (`0..len`) while this lease is alive.
    pub fn as_slice(&self) -> &[u8] {
        if self.len == 0 {
            &[]
        } else {
            // Safety: acquisition verified `ptr` is non-null when `len > 0`
            // and `len <= isize::MAX`, and `reference` + `access` keep the
            // backing allocation alive for `&self`.
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
    }

    /// Leak the underlying COM interfaces without invoking `Close()` or
    /// `Release()`, while still unregistering active-lease tracking.
    ///
    /// Used when tearing down from a foreign COM apartment or during host
    /// runtime finalization where COM calls are unsafe.
    pub fn quarantine(mut self) {
        std::mem::forget(self.access.take());
        std::mem::forget(self.reference.take());
        std::mem::forget(self.owner.take());
        self.close_reference_on_drop = false;
        drop(self.tracking.take());
    }
}

impl Drop for MemoryBufferLease {
    fn drop(&mut self) {
        drop(self.access.take());
        if self.close_reference_on_drop {
            if let Some(reference) = self.reference.as_ref()
                && let Ok(closable) = reference.cast::<IClosable>()
            {
                let _ = closable.Close();
            }
            drop(self.reference.take());
        }
        // Unregister the canonical IUnknown identity BEFORE dropping the
        // tracked COM owner (`owner` for IMemoryBuffer leases, `reference` for
        // IMemoryBufferReference leases) so its address cannot be recycled
        // while still present in ACTIVE_LEASE_IDENTITIES.
        drop(self.tracking.take());
        drop(self.reference.take());
        drop(self.owner.take());
    }
}

/// Acquire an owned [`MemoryBufferLease`] from a `Windows.Foundation.IMemoryBuffer`
/// by creating a private `IMemoryBufferReference` and querying
/// `IMemoryBufferByteAccess::GetBuffer`.
pub fn acquire_memory_buffer_lease_from_buffer(value: &WinRTValue) -> Result<MemoryBufferLease> {
    let object = value
        .as_object()
        .ok_or_else(|| Error::ExpectedMemoryBuffer(value.get_type_kind()))?;
    let buffer: IMemoryBuffer = object.cast().map_err(Error::WindowsError)?;
    acquire_from_imemory_buffer(buffer)
}

fn acquire_from_imemory_buffer(buffer: IMemoryBuffer) -> Result<MemoryBufferLease> {
    let owner_unknown: IUnknown = buffer.cast().map_err(Error::WindowsError)?;
    let identity_key = canonical_identity_key(&owner_unknown)?;
    let tracking = LeaseTracking::register(identity_key)?;

    let reference = buffer.CreateReference().map_err(Error::WindowsError)?;
    let rollback = CloseReferenceOnDrop(Some(reference));
    let (access, ptr, len) = query_byte_span(rollback.0.as_ref().expect("reference"))?;
    let reference = rollback.take();

    Ok(MemoryBufferLease {
        access: Some(access),
        reference: Some(reference),
        owner: Some(buffer),
        close_reference_on_drop: true,
        tracking: Some(tracking),
        ptr,
        len,
    })
}

/// Acquire a [`MemoryBufferLease`] directly from an existing
/// `Windows.Foundation.IMemoryBufferReference` via `IMemoryBufferByteAccess::GetBuffer`.
///
/// The caller retains closing ownership of the reference; dropping the lease
/// releases the COM references without calling `IClosable::Close()`.
pub fn acquire_memory_buffer_lease_from_reference(value: &WinRTValue) -> Result<MemoryBufferLease> {
    let object = value
        .as_object()
        .ok_or_else(|| Error::ExpectedMemoryBuffer(value.get_type_kind()))?;
    let reference: IMemoryBufferReference = object.cast().map_err(Error::WindowsError)?;
    acquire_from_imemory_buffer_reference(reference)
}

fn acquire_from_imemory_buffer_reference(
    reference: IMemoryBufferReference,
) -> Result<MemoryBufferLease> {
    let ref_unknown: IUnknown = reference.cast().map_err(Error::WindowsError)?;
    let identity_key = canonical_identity_key(&ref_unknown)?;
    let tracking = LeaseTracking::register(identity_key)?;

    let (access, ptr, len) = query_byte_span(&reference)?;

    Ok(MemoryBufferLease {
        access: Some(access),
        reference: Some(reference),
        owner: None,
        close_reference_on_drop: false,
        tracking: Some(tracking),
        ptr,
        len,
    })
}

/// Acquire a [`MemoryBufferLease`] from either a `Windows.Foundation.IMemoryBuffer`
/// or a `Windows.Foundation.IMemoryBufferReference`.
///
/// Tries `IMemoryBuffer` first and falls back to `IMemoryBufferReference` only on
/// `E_NOINTERFACE`; any other error propagates immediately.
pub fn acquire_memory_buffer_lease(value: &WinRTValue) -> Result<MemoryBufferLease> {
    let object = value
        .as_object()
        .ok_or_else(|| Error::ExpectedMemoryBuffer(value.get_type_kind()))?;
    match object.cast::<IMemoryBuffer>() {
        Ok(buffer) => acquire_from_imemory_buffer(buffer),
        Err(err) if err.code() == E_NOINTERFACE => {
            let reference: IMemoryBufferReference = object.cast().map_err(Error::WindowsError)?;
            acquire_from_imemory_buffer_reference(reference)
        }
        Err(err) => Err(Error::WindowsError(err)),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use windows::Foundation::{
        IClosable, IMemoryBuffer, IMemoryBufferReference, MemoryBuffer, Uri,
    };
    use windows_core::{GUID, HRESULT, IInspectable, IUnknown, Interface};

    use super::*;
    use crate::com_helpers::{E_NOINTERFACE, E_POINTER, S_OK};
    use crate::metadata_table::MetadataTable;
    use crate::signature::MethodSignature;

    #[repr(C)]
    struct NullByteAccessQuery {
        vtable: *const windows_core::IUnknown_Vtbl,
        ref_count: windows_core::imp::RefCount,
    }

    impl NullByteAccessQuery {
        const VTABLE: windows_core::IUnknown_Vtbl = windows_core::IUnknown_Vtbl {
            QueryInterface: Self::query_interface,
            AddRef: Self::add_ref,
            Release: Self::release,
        };

        fn new() -> IUnknown {
            let object = Box::new(Self {
                vtable: &Self::VTABLE,
                ref_count: windows_core::imp::RefCount::new(1),
            });
            unsafe { IUnknown::from_raw(Box::into_raw(object).cast()) }
        }

        unsafe fn from_ptr(this: *mut c_void) -> &'static Self {
            unsafe { &*(this as *const Self) }
        }

        unsafe extern "system" fn query_interface(
            this: *mut c_void,
            iid: *const GUID,
            result: *mut *mut c_void,
        ) -> HRESULT {
            if iid.is_null() || result.is_null() {
                return E_POINTER;
            }
            unsafe {
                *result = std::ptr::null_mut();
                if *iid == IUnknown::IID {
                    *result = this;
                    Self::from_ptr(this).ref_count.add_ref();
                    S_OK
                } else if *iid == IMemoryBufferByteAccess::IID {
                    S_OK
                } else {
                    E_NOINTERFACE
                }
            }
        }

        unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
            unsafe { Self::from_ptr(this).ref_count.add_ref() }
        }

        unsafe extern "system" fn release(this: *mut c_void) -> u32 {
            unsafe {
                let object = Self::from_ptr(this);
                let remaining = object.ref_count.release();
                if remaining == 0 {
                    drop(Box::from_raw(this as *mut Self));
                }
                remaining
            }
        }
    }

    #[repr(C)]
    struct MockMemoryRefVtbl {
        inspectable: windows_core::IInspectable_Vtbl,
        get_capacity: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
        add_closed: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
        remove_closed: unsafe extern "system" fn(*mut c_void, i64) -> HRESULT,
    }

    #[repr(C)]
    struct MockClosableVtbl {
        inspectable: windows_core::IInspectable_Vtbl,
        close: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    }

    #[repr(C)]
    struct MockMemoryBufferVtbl {
        inspectable: windows_core::IInspectable_Vtbl,
        create_reference: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    }

    #[repr(C)]
    struct MockRefObject {
        ref_vtbl: *const MockMemoryRefVtbl,
        access_vtbl: *const IMemoryBufferByteAccessVtbl,
        closable_vtbl: *const MockClosableVtbl,
        ref_count: windows_core::imp::RefCount,
        ptr: *mut u8,
        capacity: u32,
        closed: Arc<AtomicBool>,
    }

    impl MockRefObject {
        const REF_VTBL: MockMemoryRefVtbl = MockMemoryRefVtbl {
            inspectable: windows_core::IInspectable_Vtbl {
                base: windows_core::IUnknown_Vtbl {
                    QueryInterface: Self::qi_primary,
                    AddRef: Self::add_ref_primary,
                    Release: Self::release_primary,
                },
                GetIids: Self::get_iids,
                GetRuntimeClassName: Self::get_name,
                GetTrustLevel: Self::get_trust,
            },
            get_capacity: Self::get_capacity,
            add_closed: Self::add_closed,
            remove_closed: Self::remove_closed,
        };

        const ACCESS_VTBL: IMemoryBufferByteAccessVtbl = IMemoryBufferByteAccessVtbl {
            base__: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi_access,
                AddRef: Self::add_ref_access,
                Release: Self::release_access,
            },
            get_buffer: Self::get_buffer,
        };

        const CLOSABLE_VTBL: MockClosableVtbl = MockClosableVtbl {
            inspectable: windows_core::IInspectable_Vtbl {
                base: windows_core::IUnknown_Vtbl {
                    QueryInterface: Self::qi_closable,
                    AddRef: Self::add_ref_closable,
                    Release: Self::release_closable,
                },
                GetIids: Self::get_iids,
                GetRuntimeClassName: Self::get_name,
                GetTrustLevel: Self::get_trust,
            },
            close: Self::close,
        };

        fn new_raw(ptr: *mut u8, capacity: u32, closed: Arc<AtomicBool>) -> *mut c_void {
            let obj = Box::new(Self {
                ref_vtbl: &Self::REF_VTBL,
                access_vtbl: &Self::ACCESS_VTBL,
                closable_vtbl: &Self::CLOSABLE_VTBL,
                ref_count: windows_core::imp::RefCount::new(1),
                ptr,
                capacity,
                closed,
            });
            Box::into_raw(obj).cast()
        }

        unsafe fn from_primary(this: *mut c_void) -> &'static Self {
            unsafe { &*(this as *const Self) }
        }

        unsafe fn from_access(this: *mut c_void) -> *mut Self {
            let offset = std::mem::offset_of!(Self, access_vtbl);
            unsafe { (this as *mut u8).sub(offset) as *mut Self }
        }

        unsafe fn from_closable(this: *mut c_void) -> *mut Self {
            let offset = std::mem::offset_of!(Self, closable_vtbl);
            unsafe { (this as *mut u8).sub(offset) as *mut Self }
        }

        unsafe extern "system" fn qi_primary(
            this: *mut c_void,
            iid: *const GUID,
            result: *mut *mut c_void,
        ) -> HRESULT {
            if iid.is_null() || result.is_null() {
                return E_POINTER;
            }
            unsafe {
                *result = std::ptr::null_mut();
                let obj = Self::from_primary(this);
                if *iid == IUnknown::IID
                    || *iid == IInspectable::IID
                    || *iid == IMemoryBufferReference::IID
                {
                    *result = this;
                    obj.ref_count.add_ref();
                    S_OK
                } else if *iid == IMemoryBufferByteAccess::IID {
                    *result = (&obj.access_vtbl as *const *const IMemoryBufferByteAccessVtbl)
                        .cast_mut()
                        .cast();
                    obj.ref_count.add_ref();
                    S_OK
                } else if *iid == IClosable::IID {
                    *result = (&obj.closable_vtbl as *const *const MockClosableVtbl)
                        .cast_mut()
                        .cast();
                    obj.ref_count.add_ref();
                    S_OK
                } else {
                    E_NOINTERFACE
                }
            }
        }

        unsafe extern "system" fn add_ref_primary(this: *mut c_void) -> u32 {
            unsafe { Self::from_primary(this).ref_count.add_ref() }
        }

        unsafe extern "system" fn release_primary(this: *mut c_void) -> u32 {
            unsafe {
                let remaining = Self::from_primary(this).ref_count.release();
                if remaining == 0 {
                    drop(Box::from_raw(this as *mut Self));
                }
                remaining
            }
        }

        unsafe extern "system" fn qi_access(
            this: *mut c_void,
            iid: *const GUID,
            result: *mut *mut c_void,
        ) -> HRESULT {
            unsafe { Self::qi_primary(Self::from_access(this).cast(), iid, result) }
        }

        unsafe extern "system" fn add_ref_access(this: *mut c_void) -> u32 {
            unsafe { Self::add_ref_primary(Self::from_access(this).cast()) }
        }

        unsafe extern "system" fn release_access(this: *mut c_void) -> u32 {
            unsafe { Self::release_primary(Self::from_access(this).cast()) }
        }

        unsafe extern "system" fn qi_closable(
            this: *mut c_void,
            iid: *const GUID,
            result: *mut *mut c_void,
        ) -> HRESULT {
            unsafe { Self::qi_primary(Self::from_closable(this).cast(), iid, result) }
        }

        unsafe extern "system" fn add_ref_closable(this: *mut c_void) -> u32 {
            unsafe { Self::add_ref_primary(Self::from_closable(this).cast()) }
        }

        unsafe extern "system" fn release_closable(this: *mut c_void) -> u32 {
            unsafe { Self::release_primary(Self::from_closable(this).cast()) }
        }

        unsafe extern "system" fn get_iids(
            _: *mut c_void,
            _: *mut u32,
            _: *mut *mut GUID,
        ) -> HRESULT {
            E_NOINTERFACE
        }

        unsafe extern "system" fn get_name(_: *mut c_void, _: *mut *mut c_void) -> HRESULT {
            E_NOINTERFACE
        }

        unsafe extern "system" fn get_trust(_: *mut c_void, _: *mut i32) -> HRESULT {
            E_NOINTERFACE
        }

        unsafe extern "system" fn get_capacity(this: *mut c_void, out: *mut u32) -> HRESULT {
            unsafe {
                *out = Self::from_primary(this).capacity;
            }
            S_OK
        }

        unsafe extern "system" fn add_closed(
            _: *mut c_void,
            _: *mut c_void,
            _: *mut i64,
        ) -> HRESULT {
            E_NOINTERFACE
        }

        unsafe extern "system" fn remove_closed(_: *mut c_void, _: i64) -> HRESULT {
            E_NOINTERFACE
        }

        unsafe extern "system" fn get_buffer(
            this: *mut c_void,
            value: *mut *mut u8,
            capacity: *mut u32,
        ) -> HRESULT {
            unsafe {
                let obj = &*Self::from_access(this);
                *value = obj.ptr;
                *capacity = obj.capacity;
            }
            S_OK
        }

        unsafe extern "system" fn close(this: *mut c_void) -> HRESULT {
            unsafe {
                let obj = &*Self::from_closable(this);
                obj.closed.store(true, Ordering::SeqCst);
            }
            S_OK
        }
    }

    #[repr(C)]
    struct MockMemoryBufferObject {
        vtbl: *const MockMemoryBufferVtbl,
        ref_count: windows_core::imp::RefCount,
        ptr: *mut u8,
        capacity: u32,
        ref_closed: Arc<AtomicBool>,
        refs_created: Arc<AtomicUsize>,
    }

    impl MockMemoryBufferObject {
        const VTBL: MockMemoryBufferVtbl = MockMemoryBufferVtbl {
            inspectable: windows_core::IInspectable_Vtbl {
                base: windows_core::IUnknown_Vtbl {
                    QueryInterface: Self::qi,
                    AddRef: Self::add_ref,
                    Release: Self::release,
                },
                GetIids: MockRefObject::get_iids,
                GetRuntimeClassName: MockRefObject::get_name,
                GetTrustLevel: MockRefObject::get_trust,
            },
            create_reference: Self::create_reference,
        };

        fn new_value(
            ptr: *mut u8,
            capacity: u32,
            ref_closed: Arc<AtomicBool>,
            refs_created: Arc<AtomicUsize>,
        ) -> WinRTValue {
            let obj = Box::new(Self {
                vtbl: &Self::VTBL,
                ref_count: windows_core::imp::RefCount::new(1),
                ptr,
                capacity,
                ref_closed,
                refs_created,
            });
            let unknown = unsafe { IUnknown::from_raw(Box::into_raw(obj).cast()) };
            WinRTValue::Object(unknown)
        }

        unsafe fn from_ptr(this: *mut c_void) -> &'static Self {
            unsafe { &*(this as *const Self) }
        }

        unsafe extern "system" fn qi(
            this: *mut c_void,
            iid: *const GUID,
            result: *mut *mut c_void,
        ) -> HRESULT {
            if iid.is_null() || result.is_null() {
                return E_POINTER;
            }
            unsafe {
                *result = std::ptr::null_mut();
                if *iid == IUnknown::IID || *iid == IInspectable::IID || *iid == IMemoryBuffer::IID
                {
                    *result = this;
                    Self::from_ptr(this).ref_count.add_ref();
                    S_OK
                } else {
                    E_NOINTERFACE
                }
            }
        }

        unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
            unsafe { Self::from_ptr(this).ref_count.add_ref() }
        }

        unsafe extern "system" fn release(this: *mut c_void) -> u32 {
            unsafe {
                let remaining = Self::from_ptr(this).ref_count.release();
                if remaining == 0 {
                    drop(Box::from_raw(this as *mut Self));
                }
                remaining
            }
        }

        unsafe extern "system" fn create_reference(
            this: *mut c_void,
            out: *mut *mut c_void,
        ) -> HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            unsafe {
                let obj = Self::from_ptr(this);
                obj.refs_created.fetch_add(1, Ordering::SeqCst);
                *out = MockRefObject::new_raw(obj.ptr, obj.capacity, Arc::clone(&obj.ref_closed));
            }
            S_OK
        }
    }

    #[test]
    fn validates_capacity_bounds() {
        assert_eq!(validate_capacity(0).unwrap(), 0);
        assert_eq!(validate_capacity(1024).unwrap(), 1024);
        let max_valid = u32::try_from(isize::MAX).unwrap_or(u32::MAX);
        assert_eq!(validate_capacity(max_valid).unwrap(), max_valid as usize);
        #[cfg(target_pointer_width = "32")]
        {
            let overflow = (isize::MAX as u32) + 1;
            let error = validate_capacity(overflow).unwrap_err();
            assert!(matches!(error, Error::WindowsError(_)));
            assert!(error.message().contains("0x80070057"));
        }
    }

    #[test]
    fn rejects_successful_query_interface_with_null_output() {
        let owner = NullByteAccessQuery::new();
        let error = query_byte_access(&owner).unwrap_err();
        assert!(matches!(error, Error::WindowsError(_)));
        assert!(error.message().contains("0x80004003"));
    }

    #[test]
    fn null_pointer_with_nonzero_capacity_closes_private_reference_and_clears_tracking() {
        let ref_closed = Arc::new(AtomicBool::new(false));
        let refs_created = Arc::new(AtomicUsize::new(0));
        let mock = MockMemoryBufferObject::new_value(
            std::ptr::null_mut(),
            16,
            Arc::clone(&ref_closed),
            Arc::clone(&refs_created),
        );
        let err = acquire_memory_buffer_lease(&mock).unwrap_err();
        assert!(matches!(
            err,
            Error::NullMemoryBufferPointer { capacity: 16 }
        ));
        assert_eq!(refs_created.load(Ordering::SeqCst), 1);
        assert!(
            ref_closed.load(Ordering::SeqCst),
            "private IMemoryBufferReference must be closed on acquisition rollback"
        );
        let obj = mock.as_object().unwrap();
        assert_eq!(active_memory_buffer_lease_count(&obj).unwrap(), 0);
    }

    #[test]
    fn null_pointer_with_zero_capacity_returns_safe_empty_lease_and_closes_on_drop() -> Result<()> {
        let ref_closed = Arc::new(AtomicBool::new(false));
        let refs_created = Arc::new(AtomicUsize::new(0));
        let mock = MockMemoryBufferObject::new_value(
            std::ptr::null_mut(),
            0,
            Arc::clone(&ref_closed),
            Arc::clone(&refs_created),
        );
        let mut lease = acquire_memory_buffer_lease(&mock)?;
        assert!(lease.is_empty());
        assert_eq!(lease.capacity(), 0);
        assert!(lease.owns_reference());
        assert!(!lease.as_ptr().is_null());
        assert!(!lease.as_mut_ptr().is_null());
        assert_eq!(lease.as_slice(), &[] as &[u8]);
        assert!(!ref_closed.load(Ordering::SeqCst));
        drop(lease);
        assert!(
            ref_closed.load(Ordering::SeqCst),
            "private IMemoryBufferReference must be closed when lease drops"
        );
        Ok(())
    }

    #[test]
    fn rejects_non_object_and_non_memory_buffer_values() {
        assert!(matches!(
            acquire_memory_buffer_lease(&WinRTValue::U8(1)),
            Err(Error::ExpectedMemoryBuffer(_))
        ));
        let uri = Uri::CreateUri(&"https://example.com".into()).unwrap();
        let value = WinRTValue::Object(uri.cast().unwrap());
        let err = acquire_memory_buffer_lease(&value).unwrap_err();
        assert!(matches!(err, Error::WindowsError(_)));
        assert!(err.message().contains("0x80004002"));
    }

    #[test]
    fn real_memory_buffer_and_reference_leases_share_storage_and_guard_close() -> Result<()> {
        let buffer = MemoryBuffer::Create(16)?;
        let buf_value = WinRTValue::Object(buffer.cast()?);
        let reference = buffer.CreateReference()?;
        let ref_value = WinRTValue::Object(reference.cast()?);

        // Lease via IMemoryBuffer (CreateReference) and IMemoryBufferReference (direct borrow).
        let mut buf_lease = acquire_memory_buffer_lease(&buf_value)?;
        assert_eq!(buf_lease.len(), 16);
        assert_eq!(buf_lease.capacity(), 16);
        assert!(buf_lease.owns_reference());

        let ref_lease = acquire_memory_buffer_lease(&ref_value)?;
        assert_eq!(ref_lease.len(), 16);
        assert!(!ref_lease.owns_reference());

        // In-place writes through buf_lease are immediately visible through ref_lease.
        unsafe {
            *buf_lease.as_mut_ptr().add(0) = 0xDE;
            *buf_lease.as_mut_ptr().add(15) = 0xAD;
        }
        assert_eq!(ref_lease.as_slice()[0], 0xDE);
        assert_eq!(ref_lease.as_slice()[15], 0xAD);

        // Register IClosable::Close and verify MethodHandle::invoke fails closed while leased.
        let table = MetadataTable::new();
        let iclosable = table
            .register_interface("IClosable", IID_ICLOSABLE)
            .add_method("Close", MethodSignature::new(&table));
        let close_method = iclosable.method(6).unwrap();

        let ref_closable: IClosable = reference.cast()?;
        let buf_closable: IClosable = buffer.cast()?;
        let ref_unk: IUnknown = ref_closable.cast()?;
        let buf_unk: IUnknown = buf_closable.cast()?;

        let err = close_method.invoke(ref_closable.as_raw(), &[]).unwrap_err();
        assert!(matches!(err, Error::MemoryBufferInUse { count: 1 }));
        let err = close_method.invoke(buf_closable.as_raw(), &[]).unwrap_err();
        assert!(matches!(err, Error::MemoryBufferInUse { count: 1 }));

        // Dropping ref_lease allows closing the reference, while buf_lease still blocks closing buffer.
        drop(ref_lease);
        assert_eq!(active_memory_buffer_lease_count(&ref_unk)?, 0);
        close_method.invoke(ref_closable.as_raw(), &[])?;
        assert!(matches!(
            close_method.invoke(buf_closable.as_raw(), &[]),
            Err(Error::MemoryBufferInUse { count: 1 })
        ));

        // Dropping buf_lease closes its private reference and allows closing the buffer.
        drop(buf_lease);
        assert_eq!(active_memory_buffer_lease_count(&buf_unk)?, 0);
        close_method.invoke(buf_closable.as_raw(), &[])?;

        // Zero-length real MemoryBuffer.
        let zero = MemoryBuffer::Create(0)?;
        let zero_val = WinRTValue::Object(zero.cast()?);
        let mut zero_lease = acquire_memory_buffer_lease(&zero_val)?;
        assert!(zero_lease.is_empty());
        assert!(!zero_lease.as_ptr().is_null());
        assert!(!zero_lease.as_mut_ptr().is_null());
        assert_eq!(zero_lease.as_slice(), &[] as &[u8]);
        drop(zero_lease);
        Ok(())
    }

    #[test]
    fn quarantine_unregisters_tracking_without_closing_reference() -> Result<()> {
        let ref_closed = Arc::new(AtomicBool::new(false));
        let refs_created = Arc::new(AtomicUsize::new(0));
        let mock = MockMemoryBufferObject::new_value(
            std::ptr::null_mut(),
            0,
            Arc::clone(&ref_closed),
            Arc::clone(&refs_created),
        );
        let obj = mock.as_object().unwrap();
        let lease = acquire_memory_buffer_lease(&mock)?;
        assert_eq!(active_memory_buffer_lease_count(&obj)?, 1);
        lease.quarantine();
        assert_eq!(active_memory_buffer_lease_count(&obj)?, 0);
        assert!(!ref_closed.load(Ordering::SeqCst));
        Ok(())
    }

    #[test]
    fn close_guard_blocks_concurrent_lease_acquisition_and_releases_cleanly() -> Result<()> {
        let buffer = MemoryBuffer::Create(16)?;
        let buf_value = WinRTValue::Object(buffer.cast()?);
        let buf_unk: IUnknown = buffer.cast()?;
        let other = MemoryBuffer::Create(8)?;
        let other_value = WinRTValue::Object(other.cast()?);

        // Hold an active lease on `other` so `enter_memory_buffer_close_guard`
        // enters the tracked per-identity path for `buffer`.
        let _other_lease = acquire_memory_buffer_lease(&other_value)?;
        let close_guard = enter_memory_buffer_close_guard(&buf_unk)?;

        // While `close_guard` is active for `buffer`, acquiring a lease on `buffer`
        // must fail closed with MemoryBufferInUse rather than racing Close().
        let err = acquire_memory_buffer_lease(&buf_value).unwrap_err();
        assert!(matches!(err, Error::MemoryBufferInUse { count: 1 }));

        // Once the close guard finishes, leasing succeeds again (and fast-path
        // re-entrant close on the same thread also fails closed).
        drop(close_guard);
        drop(_other_lease);

        let fast_guard = enter_memory_buffer_close_guard(&buf_unk)?;
        let err = acquire_memory_buffer_lease(&buf_value).unwrap_err();
        assert!(matches!(err, Error::MemoryBufferInUse { count: 1 }));
        // An unrelated buffer can still be leased on the same thread without deadlock.
        let other_lease2 = acquire_memory_buffer_lease(&other_value)?;
        drop(other_lease2);
        drop(fast_guard);

        let lease = acquire_memory_buffer_lease(&buf_value)?;
        assert_eq!(lease.len(), 16);
        drop(lease);
        Ok(())
    }
}
