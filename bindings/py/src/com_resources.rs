// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Safe Classic COM owned Win32 handle (`DynComOwnedHandle`) and managed native
//! allocation (`DynComAllocation`) wrappers for `dynwinrt.com`.
//!
//! All GDI32 / USER32 cleanup functions (`DeleteObject`, `DeleteDC`,
//! `DestroyIcon`, `DestroyMenu`) route through `dynwinrt::system_helpers` so
//! the production `.pyd` never emits static or delay PE imports to `gdi32.dll`
//! or `user32.dll`.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicIsize, Ordering},
};
use std::thread::{self, ThreadId};

use pyo3::exceptions::{PyOverflowError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use windows::Win32::Foundation::{E_FAIL, HLOCAL, LocalFree};
use windows::Win32::System::Com::{CoTaskMemAlloc, CoTaskMemFree, IMalloc};
use windows::Win32::System::Memory::{
    GMEM_FIXED, GMEM_ZEROINIT, GlobalAlloc, LMEM_FIXED, LMEM_ZEROINIT, LocalAlloc,
};
use windows::core::{HRESULT, IUnknown, Interface as _, PCWSTR};

use crate::com_input::{StrictUsizeArg, parse_handle, parse_usize, snapshot_bytes_like};
use crate::com_value::{
    ComOwner, DynComValue, ForeignComDropQueue, RawComPtr, current_thread_foreign_drops,
    decrement_tracked_handle, enqueue_foreign_imalloc_drop, increment_tracked_handle,
};
use crate::diagnostics::{self, LiveGuard};
use crate::errors::map_com_hresult as map_windows_error;
use crate::runtime::{
    SameThreadNative, detach_native, log_unsafe_native_owner_drop, total_managed_apartment_depth,
};

// ======================================================================
// Resource-specific Win32 owned handle cleanup (delegated to core)
// ======================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PyOwnedHandleCleanup(pub(crate) dynwinrt::com::OwnedHandleCleanup);

impl From<dynwinrt::com::OwnedHandleCleanup> for PyOwnedHandleCleanup {
    fn from(value: dynwinrt::com::OwnedHandleCleanup) -> Self {
        Self(value)
    }
}

#[allow(non_upper_case_globals)]
impl PyOwnedHandleCleanup {
    #[cfg(test)]
    pub(crate) const CloseHandle: Self = Self(dynwinrt::com::OwnedHandleCleanup::CloseHandle);
    #[cfg(test)]
    pub(crate) const DestroyMenu: Self = Self(dynwinrt::com::OwnedHandleCleanup::DestroyMenu);

    pub(crate) fn parse(name: &str) -> PyResult<Self> {
        dynwinrt::com::OwnedHandleCleanup::parse(name)
            .map(Self)
            .ok_or_else(|| {
                PyValueError::new_err(format!(
                    "Unknown Win32 owned handle cleanup contract `{name}`; expected one of \
                     'DeleteObject', 'CloseHandle', 'RegCloseKey', 'DestroyIcon', 'DestroyMenu', 'DeleteDC'"
                ))
            })
    }

    pub(crate) const fn as_str(self) -> &'static str {
        self.0.as_str()
    }

    pub(crate) const fn default_thread_affine(self) -> bool {
        self.0.default_thread_affine()
    }

    /// Resolve any lazily-loaded system helper BEFORE adopting ownership so
    /// missing DLL/export failures fail closed prior to transferring ownership.
    pub(crate) fn resolve_helper(self) -> PyResult<()> {
        self.0.resolve_helper().map_err(map_windows_error)
    }

    pub(crate) fn cleanup_address(self, address: usize) -> Result<(), windows::core::Error> {
        #[cfg(test)]
        if FORCE_NEXT_OWNED_HANDLE_CLEANUP_FAILURE.with(|flag| flag.replace(false)) {
            return Err(windows::core::Error::new(
                E_FAIL,
                format!("{} failed (injected test failure)", self.as_str()),
            ));
        }

        unsafe { self.0.cleanup_address(address) }
    }
}

#[cfg(test)]
thread_local! {
    static FORCE_NEXT_OWNED_HANDLE_CLEANUP_FAILURE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn force_next_owned_handle_cleanup_failure_for_test() {
    FORCE_NEXT_OWNED_HANDLE_CLEANUP_FAILURE.with(|flag| flag.set(true));
}

/// Phase-1 RAII guard used in `AdoptedInvokeOutput` so an owned Win32 handle
/// returned by a COM call is cleaned up best-effort if a sibling output slot
/// fails conversion before ownership transfers to `DynComValue`.
pub(crate) struct OwnedHandleGuard {
    address: Option<usize>,
    cleanup: PyOwnedHandleCleanup,
    owner_thread: Option<ThreadId>,
}

impl OwnedHandleGuard {
    pub(crate) fn new(address: usize, cleanup: PyOwnedHandleCleanup) -> Self {
        Self {
            address: (address != 0).then_some(address),
            cleanup,
            owner_thread: cleanup
                .default_thread_affine()
                .then(|| thread::current().id()),
        }
    }

    pub(crate) fn take(mut self) -> Option<(usize, PyOwnedHandleCleanup, Option<ThreadId>)> {
        self.address
            .take()
            .map(|addr| (addr, self.cleanup, self.owner_thread))
    }
}

impl Drop for OwnedHandleGuard {
    fn drop(&mut self) {
        if let Some(addr) = self.address.take() {
            if let Some(owner) = self.owner_thread
                && owner != thread::current().id()
            {
                dynwinrt::diagnostics::stderr_ln!(
                    "dynwinrt.com: thread-affine OwnedHandleGuard ({}) was dropped on a different OS thread; native cleanup was skipped",
                    self.cleanup.as_str()
                );
                return;
            }
            let _ = self.cleanup.cleanup_address(addr);
        }
    }
}

// ======================================================================
// DynComOwnedHandle
// ======================================================================

struct OwnedHandleState {
    address: Option<usize>,
    cleanup: PyOwnedHandleCleanup,
    releasing: bool,
}

pub(crate) struct OwnedHandleInner {
    owner_thread: Option<ThreadId>,
    state: Mutex<OwnedHandleState>,
    lease: AtomicIsize,
}

// Safety: thread-affine handles verify `owner_thread`, concurrent release is
// serialized via `releasing` under `state` Mutex, and failed release retains
// handle + provenance for caller retry.
unsafe impl Send for OwnedHandleInner {}
unsafe impl Sync for OwnedHandleInner {}

impl Drop for OwnedHandleInner {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(addr) = state.address.take() else {
            return;
        };
        if let Some(owner) = self.owner_thread
            && owner != thread::current().id()
        {
            dynwinrt::diagnostics::stderr_ln!(
                "dynwinrt.com: thread-affine DynComOwnedHandle ({}) was dropped on a different OS thread; native cleanup was skipped",
                state.cleanup.as_str()
            );
            return;
        }
        // Best-effort cleanup in Drop without panicking.
        let _ = state.cleanup.cleanup_address(addr);
    }
}

impl OwnedHandleInner {
    fn check_owner_thread(&self, op: &str) -> PyResult<()> {
        if let Some(owner) = self.owner_thread
            && owner != thread::current().id()
        {
            return Err(PyRuntimeError::new_err(format!(
                "{op} must run on the OS thread that owns this thread-affine DynComOwnedHandle"
            )));
        }
        Ok(())
    }

    pub(crate) fn pin_handle(self: &Arc<Self>) -> PyResult<(usize, OwnedHandleLease)> {
        self.check_owner_thread("DynComOwnedHandle use")?;
        let state = self
            .state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComOwnedHandle state is poisoned"))?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComOwnedHandle is currently being released",
            ));
        }
        let addr = state.address.ok_or_else(|| {
            PyRuntimeError::new_err(
                "This DynComOwnedHandle has been released and can no longer be used.",
            )
        })?;
        self.lease.fetch_add(1, Ordering::AcqRel);
        Ok((
            addr,
            OwnedHandleLease {
                inner: Arc::clone(self),
            },
        ))
    }

    pub(crate) fn release_detached(&self, py: Python<'_>) -> PyResult<()> {
        self.check_owner_thread("DynComOwnedHandle.release()")?;
        let (addr, cleanup) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| PyRuntimeError::new_err("DynComOwnedHandle state is poisoned"))?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComOwnedHandle.release() is already in progress on another thread",
                ));
            }
            let Some(addr) = state.address else {
                return Ok(());
            };
            if self.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot release DynComOwnedHandle while a native COM invocation is in flight",
                ));
            }
            state.releasing = true;
            (addr, state.cleanup)
        };

        let result = detach_native(py, (), move |_| cleanup.cleanup_address(addr));
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.releasing = false;
        match result {
            Ok(()) => {
                // Consume handle + provenance ONLY after native cleanup succeeds.
                state.address = None;
                Ok(())
            }
            Err(err) => {
                // Retain handle + provenance on failure so the caller can retry.
                Err(map_windows_error(err))
            }
        }
    }
}

#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComOwnedHandle {
    pub(crate) inner: Arc<OwnedHandleInner>,
}

impl DynComOwnedHandle {
    #[cfg(test)]
    pub(crate) fn from_parts(
        address: usize,
        cleanup: PyOwnedHandleCleanup,
        thread_affine: bool,
    ) -> PyResult<Self> {
        Self::from_parts_with_owner(
            address,
            cleanup,
            thread_affine.then(|| thread::current().id()),
        )
    }

    pub(crate) fn unarmed(cleanup: PyOwnedHandleCleanup, owner_thread: Option<ThreadId>) -> Self {
        Self {
            inner: Arc::new(OwnedHandleInner {
                owner_thread,
                state: Mutex::new(OwnedHandleState {
                    address: None,
                    cleanup,
                    releasing: false,
                }),
                lease: AtomicIsize::new(0),
            }),
        }
    }

    pub(crate) fn arm_infallible(&self, address: usize) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.address = Some(address);
    }

    pub(crate) fn from_parts_with_owner(
        address: usize,
        cleanup: PyOwnedHandleCleanup,
        owner_thread: Option<ThreadId>,
    ) -> PyResult<Self> {
        if address == 0 {
            return Err(PyValueError::new_err(
                "Owned Win32 handle address must be non-zero",
            ));
        }
        cleanup.resolve_helper()?;
        Ok(Self {
            inner: Arc::new(OwnedHandleInner {
                owner_thread,
                state: Mutex::new(OwnedHandleState {
                    address: Some(address),
                    cleanup,
                    releasing: false,
                }),
                lease: AtomicIsize::new(0),
            }),
        })
    }
}

pub(crate) struct OwnedHandleLease {
    inner: Arc<OwnedHandleInner>,
}

impl Drop for OwnedHandleLease {
    fn drop(&mut self) {
        self.inner.lease.fetch_sub(1, Ordering::AcqRel);
    }
}

#[pymethods]
impl DynComOwnedHandle {
    #[getter]
    fn value(&self) -> PyResult<usize> {
        self.inner.check_owner_thread("DynComOwnedHandle.value")?;
        let state = self
            .inner
            .state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComOwnedHandle state is poisoned"))?;
        state.address.ok_or_else(|| {
            PyRuntimeError::new_err(
                "This DynComOwnedHandle has been released and can no longer be used.",
            )
        })
    }

    #[getter]
    fn cleanup_kind(&self) -> &'static str {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.cleanup.as_str()
    }

    #[getter]
    fn is_released(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .address
            .is_none()
    }

    fn _diagnostic_value(&self) -> Option<usize> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .address
    }

    fn release(&self, py: Python<'_>) -> PyResult<()> {
        self.inner.release_detached(py)
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            borrowed
                .inner
                .check_owner_thread("DynComOwnedHandle.__enter__()")?;
            let state = borrowed
                .inner
                .state
                .lock()
                .map_err(|_| PyRuntimeError::new_err("DynComOwnedHandle state is poisoned"))?;
            if state.address.is_none() {
                return Err(PyRuntimeError::new_err(
                    "This DynComOwnedHandle has been released and can no longer be used.",
                ));
            }
        }
        Ok(slf)
    }

    fn __exit__(
        &self,
        py: Python<'_>,
        _exc_type: &Bound<'_, PyAny>,
        exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        match self.inner.release_detached(py) {
            Ok(()) => Ok(false),
            Err(cleanup_error) if !exc_value.is_none() => {
                py.import("dynwinrt.dynwinrt")?
                    .getattr("_dynwinrt_append_exception_cause")?
                    .call1((exc_value, cleanup_error.value(py)))?;
                Ok(false)
            }
            Err(cleanup_error) => Err(cleanup_error),
        }
    }

    fn __repr__(&self) -> String {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match state.address {
            Some(_) => format!(
                "DynComOwnedHandle(cleanup_kind={:?}, released=False)",
                state.cleanup.as_str()
            ),
            None => format!(
                "DynComOwnedHandle(cleanup_kind={:?}, released=True)",
                state.cleanup.as_str()
            ),
        }
    }
}

/// Explicitly adopt a raw Win32 handle under a known cleanup contract
/// (`dynwinrt.com.unsafe.adopt_owned_handle`).
///
/// Allocates the Python wrapper while unarmed and arms native ownership
/// infallibly only after `Py::new` succeeds, so any error guarantees the
/// caller's handle was neither adopted nor closed.
#[pyfunction]
#[pyo3(signature = (handle, cleanup, *, thread_affine=None))]
pub(crate) fn adopt_owned_handle(
    py: Python<'_>,
    handle: &Bound<'_, PyAny>,
    cleanup: &str,
    thread_affine: Option<bool>,
) -> PyResult<Py<DynComOwnedHandle>> {
    let bits = parse_handle(handle, "handle")?;
    if bits == 0 {
        return Err(PyValueError::new_err(
            "Owned Win32 handle address must be non-zero",
        ));
    }
    let cleanup_kind = PyOwnedHandleCleanup::parse(cleanup)?;
    cleanup_kind.resolve_helper()?;
    let affine = thread_affine.unwrap_or_else(|| cleanup_kind.default_thread_affine());
    let owner_thread = affine.then(|| thread::current().id());
    let py_handle = Py::new(py, DynComOwnedHandle::unarmed(cleanup_kind, owner_thread))?;
    py_handle.get().arm_infallible(bits);
    Ok(py_handle)
}

// ======================================================================
// DynComAllocation (CoTaskMem / IMalloc / LocalAlloc / GlobalAlloc)
// ======================================================================

pub(crate) enum AllocationBacking {
    CoTaskMem {
        ptr: *mut c_void,
        byte_size: Option<usize>,
        wide_string: bool,
    },
    IMalloc {
        allocator: IMalloc,
        allocator_identity: usize,
        ptr: *mut c_void,
        byte_size: Option<usize>,
    },
    LocalAlloc {
        ptr: *mut c_void,
        byte_size: usize,
    },
    GlobalAlloc {
        ptr: *mut c_void,
        byte_size: usize,
    },
}

// Safety: CoTaskMem/LocalAlloc/GlobalAlloc are process-wide Win32 heap
// allocations; IMalloc checks `ComOwner` before every operation and routes
// wrong-thread Drop back to the owning thread or quarantines safely.
unsafe impl Send for AllocationBacking {}

impl AllocationBacking {
    fn kind_str(&self) -> &'static str {
        match self {
            Self::CoTaskMem { .. } => "CoTaskMem",
            Self::IMalloc { .. } => "IMalloc",
            Self::LocalAlloc { .. } => "LocalAlloc",
            Self::GlobalAlloc { .. } => "GlobalAlloc",
        }
    }

    fn ptr(&self) -> *mut c_void {
        match self {
            Self::CoTaskMem { ptr, .. }
            | Self::IMalloc { ptr, .. }
            | Self::LocalAlloc { ptr, .. }
            | Self::GlobalAlloc { ptr, .. } => *ptr,
        }
    }

    fn byte_size(&self) -> Option<usize> {
        match self {
            Self::CoTaskMem { byte_size, .. } | Self::IMalloc { byte_size, .. } => *byte_size,
            Self::LocalAlloc { byte_size, .. } | Self::GlobalAlloc { byte_size, .. } => {
                Some(*byte_size)
            }
        }
    }

    fn is_wide_string(&self) -> bool {
        matches!(
            self,
            Self::CoTaskMem {
                wide_string: true,
                ..
            }
        )
    }
}

struct AllocationState {
    live: Option<LiveGuard>,
    backing: Option<AllocationBacking>,
    kind_name: &'static str,
    releasing: bool,
    tracked: bool,
}

pub(crate) struct AllocationInner {
    owner: Option<ComOwner>,
    foreign_drops: Option<Arc<ForeignComDropQueue>>,
    state: Mutex<AllocationState>,
    /// Atomic RW invocation lease: 0 = idle, > 0 = shared read, -1 = exclusive write.
    lease: AtomicIsize,
}

unsafe impl Send for AllocationInner {}
unsafe impl Sync for AllocationInner {}

thread_local! {
    static COM_APARTMENT_ALLOCATIONS: RefCell<Vec<Weak<AllocationInner>>> =
        const { RefCell::new(Vec::new()) };
}

fn track_allocation_if_in_apartment(inner: &Arc<AllocationInner>) -> bool {
    if total_managed_apartment_depth() == 0 {
        return false;
    }
    let pushed = COM_APARTMENT_ALLOCATIONS
        .try_with(|list| {
            if let Ok(mut list) = list.try_borrow_mut() {
                if list.len() >= 256 {
                    list.retain(|weak| weak.strong_count() > 0);
                }
                list.push(Arc::downgrade(inner));
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    if pushed {
        increment_tracked_handle(&inner.foreign_drops);
    }
    pushed
}

pub(crate) fn has_pending_apartment_allocations() -> bool {
    COM_APARTMENT_ALLOCATIONS
        .try_with(|list| list.try_borrow().is_ok_and(|entries| !entries.is_empty()))
        .unwrap_or(false)
}

pub(crate) fn drain_com_apartment_allocations(py: Python<'_>) -> PyResult<bool> {
    let batch = COM_APARTMENT_ALLOCATIONS
        .try_with(|list| {
            list.try_borrow_mut()
                .map(|mut entries| std::mem::take(&mut *entries))
                .map_err(|_| {
                    PyRuntimeError::new_err(
                        "COM apartment allocation registry is already borrowed on this thread",
                    )
                })
        })
        .map_err(|_| {
            PyRuntimeError::new_err(
                "COM apartment allocation registry is unavailable during thread teardown",
            )
        })??;
    if batch.is_empty() {
        return Ok(false);
    }
    // Preflight: fail closed before releasing if any allocation has an in-flight
    // call or release/reallocation in progress.
    for weak in &batch {
        if let Some(inner) = weak.upgrade() {
            let busy = inner.lease.load(Ordering::Acquire) != 0
                || inner
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .releasing;
            if busy {
                let _ = COM_APARTMENT_ALLOCATIONS.try_with(|list| {
                    if let Ok(mut entries) = list.try_borrow_mut() {
                        entries.extend(batch);
                    }
                });
                return Err(PyRuntimeError::new_err(
                    "Cannot close ComApartment while a DynComAllocation is leased or being released/reallocated",
                ));
            }
        }
    }
    let mut drained_any = false;
    let mut remaining_on_error: Vec<Weak<AllocationInner>> = Vec::new();
    let mut first_error: Option<PyErr> = None;
    for weak in batch.into_iter().rev() {
        let Some(inner) = weak.upgrade() else {
            continue;
        };
        drained_any = true;
        if let Err(err) = inner.release_detached(py) {
            remaining_on_error.push(Arc::downgrade(&inner));
            if first_error.is_none() {
                first_error = Some(err);
            }
        }
    }
    if let Some(err) = first_error {
        let _ = COM_APARTMENT_ALLOCATIONS.try_with(|list| {
            if let Ok(mut entries) = list.try_borrow_mut() {
                entries.extend(remaining_on_error);
            }
        });
        return Err(err);
    }
    Ok(drained_any)
}

struct DetachedAllocFree(AllocationBacking);

// Safety: pure native Win32/COM heap pointers; never touches Python objects.
unsafe impl SameThreadNative for DetachedAllocFree {}

/// Drops an `AllocationBacking` (e.g. releasing its `IMalloc` interface pointer
/// without calling `IMalloc::Free` after `Realloc` already consumed the pointer)
/// off the Python GIL and outside any internal mutex.
struct DetachedBackingDrop(Option<AllocationBacking>);

// Safety: pure native COM/Win32 allocation metadata; never touches Python objects.
unsafe impl SameThreadNative for DetachedBackingDrop {}

fn free_allocation_backing(
    backing: AllocationBacking,
) -> Result<(), (AllocationBacking, windows::core::Error)> {
    match backing {
        AllocationBacking::CoTaskMem { ptr, .. } => {
            if !ptr.is_null() {
                unsafe { CoTaskMemFree(Some(ptr)) };
            }
            Ok(())
        }
        AllocationBacking::IMalloc { allocator, ptr, .. } => {
            if !ptr.is_null() {
                unsafe { allocator.Free(Some(ptr)) };
            }
            drop(allocator);
            Ok(())
        }
        AllocationBacking::LocalAlloc { ptr, byte_size } => {
            if ptr.is_null() {
                return Ok(());
            }
            let res = unsafe { LocalFree(Some(HLOCAL(ptr))) };
            if res.0.is_null() {
                Ok(())
            } else {
                let err = windows::core::Error::from_thread();
                let err = if err.code().0 == 0 {
                    windows::core::Error::new(E_FAIL, "LocalFree failed for DynComAllocation")
                } else {
                    err
                };
                Err((AllocationBacking::LocalAlloc { ptr, byte_size }, err))
            }
        }
        AllocationBacking::GlobalAlloc { ptr, byte_size } => {
            if ptr.is_null() {
                return Ok(());
            }
            // Note: `windows` 0.62's generated `GlobalFree` wrapper inverts the
            // Win32 return contract (treating NULL success as `Err`). Call raw
            // `kernel32!GlobalFree` directly: NULL means success, non-null means
            // failure with `GetLastError()` set.
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GlobalFree(hmem: *mut c_void) -> *mut c_void;
            }
            let res = unsafe { GlobalFree(ptr) };
            if res.is_null() {
                Ok(())
            } else {
                let err = windows::core::Error::from_thread();
                let err = if err.code().0 == 0 {
                    windows::core::Error::new(E_FAIL, "GlobalFree failed for DynComAllocation")
                } else {
                    err
                };
                Err((AllocationBacking::GlobalAlloc { ptr, byte_size }, err))
            }
        }
    }
}

impl Drop for AllocationInner {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let was_tracked = std::mem::replace(&mut state.tracked, false);
        let Some(backing) = state.backing.take() else {
            if was_tracked {
                decrement_tracked_handle(&self.foreign_drops);
            }
            return;
        };
        if let Some(owner) = self.owner {
            if owner == ComOwner::current() {
                let _ = free_allocation_backing(backing);
                if was_tracked {
                    decrement_tracked_handle(&self.foreign_drops);
                }
                return;
            }
            if let AllocationBacking::IMalloc { allocator, ptr, .. } = backing {
                // Never invoke IMalloc::Free or IMalloc::Release on a foreign or
                // torn-down COM apartment.
                if thread::current().id() != owner.thread {
                    let unk: windows::core::IUnknown = allocator.into();
                    enqueue_foreign_imalloc_drop(
                        &self.foreign_drops,
                        owner,
                        unk.into_raw(),
                        ptr,
                        was_tracked,
                    );
                    return;
                }
                std::mem::forget(allocator);
                log_unsafe_native_owner_drop();
                if was_tracked {
                    decrement_tracked_handle(&self.foreign_drops);
                }
                return;
            }
        }
        let _ = free_allocation_backing(backing);
        if was_tracked {
            decrement_tracked_handle(&self.foreign_drops);
        }
    }
}

fn released_alloc_err() -> PyErr {
    PyRuntimeError::new_err("This DynComAllocation has been released and can no longer be used.")
}

impl AllocationInner {
    fn verify_owner(&self, action: &str) -> PyResult<()> {
        if let Some(owner) = self.owner {
            owner.verify_current(action)?;
        }
        Ok(())
    }

    pub(crate) fn release_detached(&self, py: Python<'_>) -> PyResult<()> {
        let (backing, was_tracked) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| PyRuntimeError::new_err("DynComAllocation state is poisoned"))?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComAllocation.release() is already in progress on another thread",
                ));
            }
            if state.backing.is_none() {
                return Ok(());
            }
            self.verify_owner("DynComAllocation.release()")?;
            if self.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot release DynComAllocation while a native COM invocation is in flight",
                ));
            }
            state.releasing = true;
            let backing = state.backing.take().expect("checked above");
            let was_tracked = std::mem::replace(&mut state.tracked, false);
            (backing, was_tracked)
        };

        let result = detach_native(py, DetachedAllocFree(backing), |payload| {
            free_allocation_backing(payload.0)
        });
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.releasing = false;
        match result {
            Ok(()) => {
                state.live = None;
                drop(state);
                if was_tracked {
                    decrement_tracked_handle(&self.foreign_drops);
                }
                Ok(())
            }
            Err((returned, err)) => {
                // Retain pointer & provenance on LocalFree/GlobalFree failure.
                state.backing = Some(returned);
                state.tracked = was_tracked;
                Err(map_windows_error(err))
            }
        }
    }

    pub(crate) fn acquire_exclusive_pointer(
        self: &Arc<Self>,
    ) -> PyResult<(*mut c_void, AllocationLease)> {
        let state = self
            .state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComAllocation state is poisoned"))?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComAllocation is currently being released",
            ));
        }
        let backing = state.backing.as_ref().ok_or_else(released_alloc_err)?;
        self.verify_owner("DynComAllocation borrow")?;
        if self
            .lease
            .compare_exchange(0, -1, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(PyRuntimeError::new_err(
                "Cannot borrow DynComAllocation concurrently or alias it twice in the same COM invocation",
            ));
        }
        let ptr = backing.ptr();
        Ok((
            ptr,
            AllocationLease {
                inner: Arc::clone(self),
                exclusive: true,
            },
        ))
    }
}

pub(crate) struct AllocationLease {
    inner: Arc<AllocationInner>,
    exclusive: bool,
}

impl Drop for AllocationLease {
    fn drop(&mut self) {
        if self.exclusive {
            self.inner.lease.store(0, Ordering::Release);
        } else {
            self.inner.lease.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComAllocation {
    pub(crate) inner: Arc<AllocationInner>,
}

impl DynComAllocation {
    pub(crate) fn from_cotaskmem(
        ptr: *mut c_void,
        byte_size: Option<usize>,
        wide_string: bool,
    ) -> PyResult<Self> {
        if ptr.is_null() {
            return Err(PyValueError::new_err(
                "CoTaskMem allocation pointer must be non-null",
            ));
        }
        Ok(Self {
            inner: Arc::new(AllocationInner {
                owner: None,
                foreign_drops: None,
                state: Mutex::new(AllocationState {
                    live: Some(LiveGuard::new(&diagnostics::COM_ALLOCATIONS)),
                    backing: Some(AllocationBacking::CoTaskMem {
                        ptr,
                        byte_size,
                        wide_string,
                    }),
                    kind_name: "CoTaskMem",
                    releasing: false,
                    tracked: false,
                }),
                lease: AtomicIsize::new(0),
            }),
        })
    }

    pub(crate) fn from_imalloc(
        owner: ComOwner,
        allocator: IMalloc,
        allocator_identity: usize,
        ptr: *mut c_void,
        byte_size: Option<usize>,
    ) -> Self {
        debug_assert!(!ptr.is_null());
        let inner = Arc::new(AllocationInner {
            owner: Some(owner),
            foreign_drops: current_thread_foreign_drops(),
            state: Mutex::new(AllocationState {
                live: Some(LiveGuard::new(&diagnostics::COM_ALLOCATIONS)),
                backing: Some(AllocationBacking::IMalloc {
                    allocator,
                    allocator_identity,
                    ptr,
                    byte_size,
                }),
                kind_name: "IMalloc",
                releasing: false,
                tracked: false,
            }),
            lease: AtomicIsize::new(0),
        });
        if track_allocation_if_in_apartment(&inner) {
            inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .tracked = true;
        }
        Self { inner }
    }
}

#[pymethods]
impl DynComAllocation {
    #[staticmethod]
    fn alloc_co_task_mem(byte_size: &Bound<'_, PyAny>) -> PyResult<Self> {
        let size = parse_usize(byte_size, "byte_size")?;
        if size == 0 || size > i32::MAX as usize {
            return Err(PyValueError::new_err(
                "alloc_co_task_mem() byte_size must be between 1 and 2^31 - 1",
            ));
        }
        let ptr = unsafe { CoTaskMemAlloc(size) };
        if ptr.is_null() {
            return Err(map_windows_error(windows::core::Error::from_hresult(
                HRESULT(0x8007000Eu32 as i32),
            )));
        }
        unsafe { std::ptr::write_bytes(ptr.cast::<u8>(), 0, size) };
        Self::from_cotaskmem(ptr, Some(size), false)
    }

    #[staticmethod]
    fn alloc_local(byte_size: &Bound<'_, PyAny>) -> PyResult<Self> {
        let size = parse_usize(byte_size, "byte_size")?;
        if size == 0 || size > i32::MAX as usize {
            return Err(PyValueError::new_err(
                "alloc_local() byte_size must be between 1 and 2^31 - 1",
            ));
        }
        let handle =
            unsafe { LocalAlloc(LMEM_FIXED | LMEM_ZEROINIT, size) }.map_err(map_windows_error)?;
        Ok(Self {
            inner: Arc::new(AllocationInner {
                owner: None,
                foreign_drops: None,
                state: Mutex::new(AllocationState {
                    live: Some(LiveGuard::new(&diagnostics::COM_ALLOCATIONS)),
                    backing: Some(AllocationBacking::LocalAlloc {
                        ptr: handle.0,
                        byte_size: size,
                    }),
                    kind_name: "LocalAlloc",
                    releasing: false,
                    tracked: false,
                }),
                lease: AtomicIsize::new(0),
            }),
        })
    }

    #[staticmethod]
    fn alloc_global(byte_size: &Bound<'_, PyAny>) -> PyResult<Self> {
        let size = parse_usize(byte_size, "byte_size")?;
        if size == 0 || size > i32::MAX as usize {
            return Err(PyValueError::new_err(
                "alloc_global() byte_size must be between 1 and 2^31 - 1",
            ));
        }
        let handle =
            unsafe { GlobalAlloc(GMEM_FIXED | GMEM_ZEROINIT, size) }.map_err(map_windows_error)?;
        Ok(Self {
            inner: Arc::new(AllocationInner {
                owner: None,
                foreign_drops: None,
                state: Mutex::new(AllocationState {
                    live: Some(LiveGuard::new(&diagnostics::COM_ALLOCATIONS)),
                    backing: Some(AllocationBacking::GlobalAlloc {
                        ptr: handle.0,
                        byte_size: size,
                    }),
                    kind_name: "GlobalAlloc",
                    releasing: false,
                    tracked: false,
                }),
                lease: AtomicIsize::new(0),
            }),
        })
    }

    #[getter]
    fn allocator_kind(&self) -> &'static str {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .backing
            .as_ref()
            .map_or(state.kind_name, AllocationBacking::kind_str)
    }

    #[getter]
    fn byte_size(&self) -> PyResult<Option<usize>> {
        let state = self
            .inner
            .state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComAllocation state is poisoned"))?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComAllocation is currently being released or reallocated",
            ));
        }
        let backing = state.backing.as_ref().ok_or_else(released_alloc_err)?;
        self.inner.verify_owner("DynComAllocation.byte_size")?;
        Ok(backing.byte_size())
    }

    #[getter]
    fn is_released(&self) -> bool {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.backing.is_none() && !state.releasing
    }

    #[pyo3(signature = (length=None, *, offset=StrictUsizeArg::ZERO))]
    fn read_bytes<'py>(
        &self,
        py: Python<'py>,
        length: Option<&Bound<'_, PyAny>>,
        offset: StrictUsizeArg,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let offset = offset.0;
        // Parse `length` before acquiring `self.inner.state` so any custom
        // Python `__index__` inspecting `self` cannot reenter the mutex.
        let requested_len = length.map(|v| parse_usize(v, "length")).transpose()?;
        let state = self
            .inner
            .state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComAllocation state is poisoned"))?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComAllocation is currently being released or reallocated",
            ));
        }
        let backing = state.backing.as_ref().ok_or_else(released_alloc_err)?;
        self.inner.verify_owner("DynComAllocation.read_bytes()")?;
        if self.inner.lease.load(Ordering::Acquire) < 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot read DynComAllocation while an exclusive native COM invocation is in flight",
            ));
        }
        let total = backing.byte_size().ok_or_else(|| {
            PyValueError::new_err(
                "DynComAllocation byte_size is unknown; unbounded raw memory reads are rejected",
            )
        })?;
        if offset > total {
            return Err(PyValueError::new_err(format!(
                "offset {offset} exceeds allocation byte_size {total}"
            )));
        }
        let len = requested_len.unwrap_or(total - offset);
        let end = offset
            .checked_add(len)
            .ok_or_else(|| PyOverflowError::new_err("offset + length overflow"))?;
        if end > total {
            return Err(PyValueError::new_err(format!(
                "read range {offset}..{end} exceeds allocation byte_size {total}"
            )));
        }
        let slice =
            unsafe { std::slice::from_raw_parts(backing.ptr().cast::<u8>().add(offset), len) };
        Ok(PyBytes::new(py, slice))
    }

    #[pyo3(signature = (data, *, offset=StrictUsizeArg::ZERO))]
    fn write_bytes(&self, data: &Bound<'_, PyAny>, offset: StrictUsizeArg) -> PyResult<()> {
        let offset = offset.0;
        let bytes = snapshot_bytes_like(data, "DynComAllocation.write_bytes()")?;
        let state = self
            .inner
            .state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComAllocation state is poisoned"))?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComAllocation is currently being released or reallocated",
            ));
        }
        let backing = state.backing.as_ref().ok_or_else(released_alloc_err)?;
        self.inner.verify_owner("DynComAllocation.write_bytes()")?;
        if self.inner.lease.load(Ordering::Acquire) != 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot write DynComAllocation while a native COM invocation is in flight",
            ));
        }
        let total = backing.byte_size().ok_or_else(|| {
            PyValueError::new_err(
                "DynComAllocation byte_size is unknown; unbounded raw memory writes are rejected",
            )
        })?;
        let end = offset
            .checked_add(bytes.len())
            .ok_or_else(|| PyOverflowError::new_err("offset + data length overflow"))?;
        if end > total {
            return Err(PyValueError::new_err(format!(
                "write range {offset}..{end} exceeds allocation byte_size {total}"
            )));
        }
        if !bytes.is_empty() {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    backing.ptr().cast::<u8>().add(offset),
                    bytes.len(),
                );
            }
        }
        Ok(())
    }

    fn read_utf16(&self) -> PyResult<String> {
        let state = self
            .inner
            .state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComAllocation state is poisoned"))?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComAllocation is currently being released or reallocated",
            ));
        }
        let backing = state.backing.as_ref().ok_or_else(released_alloc_err)?;
        self.inner.verify_owner("DynComAllocation.read_utf16()")?;
        if self.inner.lease.load(Ordering::Acquire) < 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot read DynComAllocation while an exclusive native COM invocation is in flight",
            ));
        }
        if backing.is_wide_string() {
            return unsafe { PCWSTR(backing.ptr().cast::<u16>()).to_string() }
                .map_err(|_| PyValueError::new_err("CoTaskMem wide string is not valid UTF-16"));
        }
        let total = backing.byte_size().ok_or_else(|| {
            PyTypeError::new_err(
                "read_utf16() requires a CoTaskMemWideString allocation or a known byte_size",
            )
        })?;
        let word_len = total / 2;
        let words = unsafe { std::slice::from_raw_parts(backing.ptr().cast::<u16>(), word_len) };
        let end = words.iter().position(|&c| c == 0).unwrap_or(words.len());
        String::from_utf16(&words[..end])
            .map_err(|_| PyValueError::new_err("Allocation does not contain valid UTF-16"))
    }

    fn release(&self, py: Python<'_>) -> PyResult<()> {
        self.inner.release_detached(py)
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            let state = borrowed
                .inner
                .state
                .lock()
                .map_err(|_| PyRuntimeError::new_err("DynComAllocation state is poisoned"))?;
            if state.backing.is_none() {
                return Err(released_alloc_err());
            }
            borrowed
                .inner
                .verify_owner("DynComAllocation.__enter__()")?;
        }
        Ok(slf)
    }

    fn __exit__(
        &self,
        py: Python<'_>,
        _exc_type: &Bound<'_, PyAny>,
        exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        match self.inner.release_detached(py) {
            Ok(()) => Ok(false),
            Err(cleanup_error) if !exc_value.is_none() => {
                py.import("dynwinrt.dynwinrt")?
                    .getattr("_dynwinrt_append_exception_cause")?
                    .call1((exc_value, cleanup_error.value(py)))?;
                Ok(false)
            }
            Err(cleanup_error) => Err(cleanup_error),
        }
    }

    fn __repr__(&self) -> String {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match state.backing.as_ref() {
            Some(backing) => format!(
                "DynComAllocation(allocator_kind={:?}, byte_size={:?})",
                backing.kind_str(),
                backing.byte_size()
            ),
            None => format!(
                "DynComAllocation(allocator_kind={:?}, <released>)",
                state.kind_name
            ),
        }
    }
}

// ======================================================================
// IMalloc safe allocation helpers (`dynwinrt.com.abi`)
// ======================================================================

struct SameThreadIMalloc(IMalloc);

// Safety: only passed synchronously on the same OS thread through detach_native.
unsafe impl SameThreadNative for SameThreadIMalloc {}

fn extract_imalloc(
    py: Python<'_>,
    value: &Bound<'_, DynComValue>,
    op: &str,
) -> PyResult<(IMalloc, usize, crate::com_value::ComInvocationPin)> {
    enum ExtractIMallocError {
        Context(dynwinrt::Error),
        NotIMalloc(windows::core::Error),
    }

    let (raw_unk, pin, slot) = value.get().pin_receiver_with_context(op)?;
    if slot.subsystem.is_some() {
        detach_native(py, (slot, pin), drop);
        return Err(PyValueError::new_err(format!(
            "{op}: cannot detach a subsystem-dependent COM allocator"
        )));
    }
    let (imalloc, identity, pin) = detach_native(
        py,
        (RawComPtr(raw_unk), pin, slot),
        move |(ptr, pin, slot)| {
            let res = (|| {
                let borrowed = unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                    ExtractIMallocError::NotIMalloc(windows::core::Error::from_hresult(
                        windows::Win32::Foundation::E_POINTER,
                    ))
                })?;
                slot.ensure_tracked_idle_off_gil(borrowed)
                    .map_err(ExtractIMallocError::Context)?;
                let allocator: IMalloc =
                    borrowed.cast().map_err(ExtractIMallocError::NotIMalloc)?;
                let canonical: IUnknown =
                    allocator.cast().map_err(ExtractIMallocError::NotIMalloc)?;
                let identity = canonical.as_raw() as usize;
                drop(canonical);
                Ok::<(SameThreadIMalloc, usize), ExtractIMallocError>((
                    SameThreadIMalloc(allocator),
                    identity,
                ))
            })();
            drop(slot);
            match res {
                Ok((allocator, identity)) => Ok((allocator, identity, pin)),
                Err(err) => {
                    drop(pin);
                    Err(err)
                }
            }
        },
    )
    .map_err(|err| match err {
        ExtractIMallocError::Context(err) => crate::com::map_com_error(err),
        ExtractIMallocError::NotIMalloc(err) => {
            PyTypeError::new_err(format!("{op} requires a live IMalloc DynComValue ({err})"))
        }
    })?;
    Ok((imalloc.0, identity, pin))
}

#[pyfunction]
pub(crate) fn malloc_alloc(
    py: Python<'_>,
    allocator: &Bound<'_, DynComValue>,
    byte_size: &Bound<'_, PyAny>,
) -> PyResult<Option<DynComAllocation>> {
    let size = parse_usize(byte_size, "byte_size")?;
    if size > i32::MAX as usize {
        return Err(PyOverflowError::new_err(
            "malloc_alloc() byte_size exceeds maximum supported allocation size",
        ));
    }
    let owner = ComOwner::require_initialized()?;
    let (imalloc, identity, pin) = extract_imalloc(py, allocator, "malloc_alloc()")?;
    let alloc_out = detach_native(py, (SameThreadIMalloc(imalloc), pin), move |(m, pin)| {
        let raw = unsafe { m.0.Alloc(size) };
        if raw.is_null() {
            drop(m);
            drop(pin);
            None
        } else {
            if size > 0 {
                unsafe { std::ptr::write_bytes(raw.cast::<u8>(), 0, size) };
            }
            Some((m, raw as usize, pin))
        }
    });
    let Some((imalloc, ptr, pin)) = alloc_out else {
        return Ok(None);
    };
    // Keep the allocator pinned until the new allocation is registered with the apartment.
    let alloc =
        DynComAllocation::from_imalloc(owner, imalloc.0, identity, ptr as *mut c_void, Some(size));
    detach_native(py, pin, drop);
    Ok(Some(alloc))
}

#[pyfunction]
pub(crate) fn malloc_get_size(
    py: Python<'_>,
    allocator: &Bound<'_, DynComValue>,
    allocation: &Bound<'_, DynComAllocation>,
) -> PyResult<Option<usize>> {
    let (imalloc, actual_identity, pin) = extract_imalloc(py, allocator, "malloc_get_size()")?;
    let alloc_inner = Arc::clone(&allocation.get().inner);
    let acquired = (|| -> PyResult<(usize, AllocationLease)> {
        let state = alloc_inner
            .state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComAllocation state is poisoned"))?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComAllocation is currently being released or reallocated",
            ));
        }
        let backing = state.backing.as_ref().ok_or_else(released_alloc_err)?;
        alloc_inner.verify_owner("malloc_get_size()")?;
        let AllocationBacking::IMalloc {
            allocator_identity,
            ptr,
            ..
        } = backing
        else {
            return Err(PyTypeError::new_err(
                "malloc_get_size() requires an IMalloc-backed DynComAllocation",
            ));
        };
        if *allocator_identity != actual_identity {
            return Err(PyValueError::new_err(
                "DynComAllocation belongs to a different IMalloc instance",
            ));
        }
        if alloc_inner
            .lease
            .compare_exchange(0, -1, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(PyRuntimeError::new_err(
                "Cannot inspect DynComAllocation while a native COM invocation is in flight",
            ));
        }
        let raw_ptr = *ptr as usize;
        Ok((
            raw_ptr,
            AllocationLease {
                inner: Arc::clone(&alloc_inner),
                exclusive: true,
            },
        ))
    })();
    let (raw_ptr, _lease) = match acquired {
        Ok(v) => v,
        Err(err) => {
            detach_native(py, (SameThreadIMalloc(imalloc), pin), |(m, pin)| {
                drop(m);
                drop(pin);
            });
            return Err(err);
        }
    };
    let size = detach_native(py, (SameThreadIMalloc(imalloc), pin), move |(m, pin)| {
        let size = unsafe { m.0.GetSize(Some(raw_ptr as *const c_void)) };
        drop(m);
        drop(pin);
        size
    });
    Ok((size != usize::MAX).then_some(size))
}

#[pyfunction]
pub(crate) fn malloc_realloc(
    py: Python<'_>,
    allocator: &Bound<'_, DynComValue>,
    allocation: Option<&Bound<'_, DynComAllocation>>,
    byte_size: &Bound<'_, PyAny>,
) -> PyResult<Option<DynComAllocation>> {
    let new_size = parse_usize(byte_size, "byte_size")?;
    if new_size > i32::MAX as usize {
        return Err(PyOverflowError::new_err(
            "malloc_realloc() byte_size exceeds maximum supported allocation size",
        ));
    }
    let Some(alloc) = allocation else {
        if new_size == 0 {
            return Ok(None);
        }
        return malloc_alloc(py, allocator, byte_size);
    };
    let owner = ComOwner::require_initialized()?;
    let (imalloc, actual_identity, pin) = extract_imalloc(py, allocator, "malloc_realloc()")?;
    let alloc_inner = Arc::clone(&alloc.get().inner);
    let prepared = (|| -> PyResult<(usize, Option<usize>)> {
        let mut state = alloc_inner
            .state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComAllocation state is poisoned"))?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComAllocation is currently being released or reallocated",
            ));
        }
        alloc_inner.verify_owner("malloc_realloc()")?;
        if alloc_inner.lease.load(Ordering::Acquire) != 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot reallocate DynComAllocation while a native COM invocation is in flight",
            ));
        }
        let Some(AllocationBacking::IMalloc {
            allocator_identity,
            ptr,
            byte_size,
            ..
        }) = state.backing.as_ref()
        else {
            return Err(PyTypeError::new_err(
                "malloc_realloc() requires an IMalloc-backed DynComAllocation",
            ));
        };
        if *allocator_identity != actual_identity {
            return Err(PyValueError::new_err(
                "DynComAllocation belongs to a different IMalloc instance",
            ));
        }
        let raw_ptr = *ptr as usize;
        let old_byte_size = *byte_size;
        state.releasing = true;
        Ok((raw_ptr, old_byte_size))
    })();
    let (old_ptr, old_byte_size) = match prepared {
        Ok(v) => v,
        Err(err) => {
            detach_native(py, (SameThreadIMalloc(imalloc), pin), |(m, pin)| {
                drop(m);
                drop(pin);
            });
            return Err(err);
        }
    };

    let (kept_imalloc, new_ptr, pin) =
        detach_native(py, (SameThreadIMalloc(imalloc), pin), move |(m, pin)| {
            let raw = unsafe { m.0.Realloc(Some(old_ptr as *const c_void), new_size) };
            if raw.is_null() {
                drop(m);
                (None, 0usize, pin)
            } else {
                if let Some(old_size) = old_byte_size
                    && new_size > old_size
                {
                    unsafe {
                        std::ptr::write_bytes(
                            raw.cast::<u8>().add(old_size),
                            0,
                            new_size - old_size,
                        );
                    }
                }
                (Some(m), raw as usize, pin)
            }
        });

    let mut state = alloc_inner
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    state.releasing = false;
    if new_ptr != 0 {
        // Reallocation succeeded: consume old allocation, register the new
        // allocation while the allocator is still pinned, then release the old
        // IMalloc reference and allocator pin off-GIL.
        let was_tracked = std::mem::replace(&mut state.tracked, false);
        state.live = None;
        let old_backing = state.backing.take();
        drop(state);
        if was_tracked {
            decrement_tracked_handle(&alloc_inner.foreign_drops);
        }
        let imalloc = kept_imalloc
            .expect("retained IMalloc for non-null realloc")
            .0;
        let new_byte_size = old_byte_size.map(|_| new_size);
        let new_alloc = DynComAllocation::from_imalloc(
            owner,
            imalloc,
            actual_identity,
            new_ptr as *mut c_void,
            new_byte_size,
        );
        detach_native(py, (DetachedBackingDrop(old_backing), pin), |(b, pin)| {
            drop(b.0);
            drop(pin);
        });
        Ok(Some(new_alloc))
    } else if new_size == 0 {
        // IMalloc::Realloc(pv, 0) frees the old block and returns NULL.
        let was_tracked = std::mem::replace(&mut state.tracked, false);
        state.live = None;
        let old_backing = state.backing.take();
        drop(state);
        detach_native(py, (DetachedBackingDrop(old_backing), pin), |(b, pin)| {
            drop(b.0);
            drop(pin);
        });
        if was_tracked {
            decrement_tracked_handle(&alloc_inner.foreign_drops);
        }
        Ok(None)
    } else {
        // Reallocation failed: original allocation remains valid and owned!
        drop(state);
        detach_native(py, pin, drop);
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use windows::Win32::System::Threading::CreateEventW;

    #[test]
    fn owned_handle_retryable_release_retains_handle_and_provenance_on_failure() {
        Python::initialize();
        Python::attach(|py| {
            let raw_event =
                unsafe { CreateEventW(None, false, false, None) }.expect("CreateEventW");
            let addr = raw_event.0 as usize;
            assert_ne!(addr, 0);

            let handle =
                DynComOwnedHandle::from_parts(addr, PyOwnedHandleCleanup::CloseHandle, false)
                    .expect("from_parts");
            assert!(!handle.is_released());
            assert_eq!(handle.value().unwrap(), addr);
            assert_eq!(handle.cleanup_kind(), "CloseHandle");

            // Inject native cleanup failure: handle and provenance MUST be retained.
            force_next_owned_handle_cleanup_failure_for_test();
            let err = handle
                .release(py)
                .err()
                .expect("first release must surface cleanup error");
            assert!(err.is_instance_of::<pyo3::exceptions::PyOSError>(py));
            assert!(!handle.is_released(), "failed release must retain handle");
            assert_eq!(handle.value().unwrap(), addr);
            assert_eq!(handle.cleanup_kind(), "CloseHandle");

            // Retry succeeds and releases the real kernel event handle.
            handle.release(py).expect("retry release must succeed");
            assert!(handle.is_released());
            assert!(handle.value().is_err());
            // Subsequent release is an idempotent no-op.
            handle.release(py).expect("second release is idempotent");
        });
    }

    #[test]
    fn owned_handle_output_adopts_retries_and_cleans_up_on_partial_slot_failure() {
        Python::initialize();
        Python::attach(|py| {
            // Dynamically resolve gdi32!CreateBitmap and gdi32!GetObjectW ONLY inside
            // this test so production binaries retain zero GDI32 PE imports.
            use windows::Win32::System::LibraryLoader::{
                GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
            };
            use windows::core::{s, w};

            let gdi =
                unsafe { LoadLibraryExW(w!("gdi32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                    .expect("load gdi32");
            type CreateBitmapFn =
                unsafe extern "system" fn(i32, i32, u32, u32, *const c_void) -> *mut c_void;
            type GetObjectWFn = unsafe extern "system" fn(*mut c_void, i32, *mut c_void) -> i32;
            let create_bitmap: CreateBitmapFn =
                unsafe { std::mem::transmute(GetProcAddress(gdi, s!("CreateBitmap")).unwrap()) };
            let get_object_w: GetObjectWFn =
                unsafe { std::mem::transmute(GetProcAddress(gdi, s!("GetObjectW")).unwrap()) };

            // Part 1: Adopt PointerOutputKind::OwnedHandle(DeleteObject) -> DynComValue,
            // verify retryable failure on DynComValue.release(), then transfer via
            // take_owned_handle() and release cleanly.
            let bmp = unsafe { create_bitmap(2, 2, 1, 1, std::ptr::null()) };
            assert!(!bmp.is_null());
            let mut bmp_info = [0u8; 64];
            assert!(unsafe { get_object_w(bmp, 32, bmp_info.as_mut_ptr().cast()) } > 0);

            let mut values = DynComValue::from_invoke_outputs(
                vec![(
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(bmp)),
                    dynwinrt::com::PointerOutputKind::OwnedHandle(
                        dynwinrt::com::OwnedHandleCleanup::DeleteObject,
                    ),
                )],
                &[],
            )
            .expect("adopt OwnedHandle output");
            let val = values.pop().unwrap();

            // Inject failure on DynComValue.release() -> handle MUST stay alive!
            force_next_owned_handle_cleanup_failure_for_test();
            assert!(val.release_for_test(py).is_err());
            assert!(
                unsafe { get_object_w(bmp, 32, bmp_info.as_mut_ptr().cast()) } > 0,
                "GDI bitmap must remain live after failed release"
            );

            // Transfer ownership to safe DynComOwnedHandle via Py<DynComValue>.
            let py_val = Py::new(py, val).expect("Py::new");
            let owned_obj = py_val
                .bind(py)
                .call_method0("take_owned_handle")
                .expect("take_owned_handle");
            let owned = owned_obj.cast::<DynComOwnedHandle>().unwrap();
            assert_eq!(owned.get().value().unwrap(), bmp as usize);
            assert_eq!(owned.get().cleanup_kind(), "DeleteObject");

            // Taking again on the consumed DynComValue must fail closed.
            assert!(py_val.bind(py).call_method0("take_owned_handle").is_err());

            owned.get().release(py).expect("release HBITMAP");
            assert_eq!(
                unsafe { get_object_w(bmp, 32, bmp_info.as_mut_ptr().cast()) },
                0,
                "GDI bitmap must be destroyed after release"
            );

            // Part 2: When slot 0 fails UTF-16 BSTR conversion, slot 1's OwnedHandleGuard
            // must automatically clean up its HBITMAP without leaking.
            let bad_utf16: [u16; 1] = [0xD800];
            let bad_bstr =
                unsafe { windows::Win32::Foundation::SysAllocStringLen(Some(&bad_utf16)) };
            let bmp2 = unsafe { create_bitmap(2, 2, 1, 1, std::ptr::null()) };
            assert!(!bmp2.is_null());
            let err = DynComValue::from_invoke_outputs(
                vec![
                    (
                        dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                            bad_bstr.into_raw().cast_mut().cast(),
                        )),
                        dynwinrt::com::PointerOutputKind::Bstr,
                    ),
                    (
                        dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(bmp2)),
                        dynwinrt::com::PointerOutputKind::OwnedHandle(
                            dynwinrt::com::OwnedHandleCleanup::DeleteObject,
                        ),
                    ),
                ],
                &[],
            )
            .err()
            .expect("bad BSTR must fail");
            assert!(err.is_instance_of::<PyValueError>(py));
            assert_eq!(
                unsafe { get_object_w(bmp2, 32, bmp_info.as_mut_ptr().cast()) },
                0,
                "OwnedHandleGuard must delete HBITMAP when an earlier slot fails conversion"
            );
        });
    }

    #[test]
    fn drain_allocations_checks_releasing_preserves_remaining_and_is_released_is_not_transient() {
        Python::initialize();
        Python::attach(|py| {
            let size = pyo3::types::PyInt::new(py, 32usize);
            let a1 = DynComAllocation::alloc_co_task_mem(size.as_any()).expect("a1");
            let a2 = DynComAllocation::alloc_co_task_mem(size.as_any()).expect("a2");

            // Simulate transient state during in-flight release_detached: backing
            // has been taken while `releasing == true`. `is_released` MUST stay false!
            let saved_backing = {
                let mut state = a1.inner.state.lock().unwrap();
                state.releasing = true;
                state.backing.take()
            };
            assert!(
                !a1.is_released(),
                "is_released must not transiently flicker true while releasing is in progress"
            );

            // Track both in COM_APARTMENT_ALLOCATIONS: preflight MUST fail closed
            // because `a1` has `releasing == true`, and BOTH must stay registered!
            COM_APARTMENT_ALLOCATIONS.with(|list| {
                let mut entries = list.borrow_mut();
                entries.push(Arc::downgrade(&a1.inner));
                entries.push(Arc::downgrade(&a2.inner));
            });
            let err = drain_com_apartment_allocations(py)
                .err()
                .expect("drain must reject allocation with releasing == true");
            assert!(err.is_instance_of::<PyRuntimeError>(py));
            assert!(
                has_pending_apartment_allocations(),
                "failed preflight must restore pending allocations"
            );
            assert!(!a2.is_released());

            // Restore a1 backing and clear releasing; retry drain releases both cleanly.
            {
                let mut state = a1.inner.state.lock().unwrap();
                state.backing = saved_backing;
                state.releasing = false;
            }
            assert!(drain_com_apartment_allocations(py).expect("retry drain"));
            assert!(!has_pending_apartment_allocations());
            assert!(a1.is_released());
            assert!(a2.is_released());
        });
    }

    #[test]
    fn adopt_owned_handle_is_transactional_and_never_arms_before_py_allocation() {
        Python::initialize();
        Python::attach(|py| {
            // 1. Invalid inputs fail before arming or closing any handle.
            let zero = pyo3::types::PyInt::new(py, 0usize);
            assert!(adopt_owned_handle(py, zero.as_any(), "CloseHandle", None).is_err());

            let event = unsafe { CreateEventW(None, true, false, None).expect("CreateEventW") };
            let raw_event = event.0 as usize;
            let event_py = pyo3::types::PyInt::new(py, raw_event);
            assert!(adopt_owned_handle(py, event_py.as_any(), "NotACleanup", None).is_err());

            // 2. Dropping an unarmed handle never attempts native cleanup.
            let unarmed = DynComOwnedHandle::unarmed(PyOwnedHandleCleanup::CloseHandle, None);
            assert!(unarmed.is_released());
            assert_eq!(unarmed._diagnostic_value(), None);
            drop(unarmed);

            // 3. Real handle remains live until adopted, then arms only after Py::new succeeds.
            let adopted = adopt_owned_handle(py, event_py.as_any(), "CloseHandle", None)
                .expect("adopt live event");
            let borrowed = adopted.get();
            assert!(!borrowed.is_released());
            assert_eq!(borrowed.value().expect("live value"), raw_event);
            assert_eq!(borrowed._diagnostic_value(), Some(raw_event));
            borrowed.release(py).expect("release adopted event");
            assert!(borrowed.is_released());
            assert_eq!(borrowed._diagnostic_value(), None);
        });
    }
}
