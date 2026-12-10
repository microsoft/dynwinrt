// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Dedicated Classic COM value carrier (`DynComValue`) and per-thread COM
//! apartment ownership / drain bookkeeping.
//!
//! Classic COM values are intentionally kept separate from `DynWinRTValue`
//! (zero COM sidecar on `DynWinRTValue`). Bridging with WinRT crosses only for
//! managed `IUnknown` COM interface pointers with full apartment/thread checks.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{
    Arc, Condvar, Mutex, MutexGuard, Weak,
    atomic::{AtomicIsize, Ordering},
};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use pyo3::exceptions::{PyOverflowError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyString};
use windows::Win32::Foundation::{CO_E_NOTINITIALIZED, E_NOINTERFACE};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{BSTR, GUID, HRESULT, HSTRING, IUnknown, Interface as _, PCWSTR};

use crate::com_input::{
    encode_pstr, encode_pwstr, parse_bool_strict, parse_char16, parse_f32_strict, parse_f64_strict,
    parse_guid, parse_handle, parse_i8, parse_i16, parse_i32, parse_i64, parse_isize, parse_u8,
    parse_u16, parse_u32, parse_u64, parse_usize, snapshot_bytes_like,
};
use crate::errors::{map_dynwinrt_error, map_windows_error};
use crate::runtime::{
    ApartmentCategory, DetachedValue, DynWinRTValue, SameThreadNative, WinGUID,
    current_apartment_category, current_managed_sta_epoch, detach_native,
    log_unsafe_native_owner_drop, total_managed_apartment_depth, tracked_detached_value,
};

// ======================================================================
// Per-thread COM apartment tracking, foreign-drop queue & owner drain
// ======================================================================

pub(crate) struct ForeignComDropEntry {
    pub(crate) owner: ComOwner,
    pub(crate) raw_unk: usize,
    pub(crate) tracked: bool,
}

struct ForeignComDropInner {
    owner_alive: bool,
    tracked_live_handles: usize,
    pending: Vec<ForeignComDropEntry>,
}

pub(crate) struct ForeignComDropQueue {
    inner: Mutex<ForeignComDropInner>,
    ready: Condvar,
}

impl ForeignComDropQueue {
    fn new() -> Self {
        Self {
            inner: Mutex::new(ForeignComDropInner {
                owner_alive: true,
                tracked_live_handles: 0,
                pending: Vec::new(),
            }),
            ready: Condvar::new(),
        }
    }
}

struct ThreadComDropQueue(Arc<ForeignComDropQueue>);

impl ThreadComDropQueue {
    fn new() -> Self {
        Self(Arc::new(ForeignComDropQueue::new()))
    }
}

impl Drop for ThreadComDropQueue {
    fn drop(&mut self) {
        let mut queue = self
            .0
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        queue.owner_alive = false;
        let leaked = queue.pending.len();
        queue.pending.clear();
        self.0.ready.notify_all();
        if leaked > 0 {
            log_unsafe_native_owner_drop();
            dynwinrt::diagnostics::stderr_ln!(
                "dynwinrt.com: {leaked} foreign-dropped COM interface(s) could not be released after their owner OS thread exited"
            );
        }
    }
}

thread_local! {
    static COM_APARTMENT_OWNED: RefCell<Vec<Weak<ComValueInner>>> = const { RefCell::new(Vec::new()) };
    static THREAD_COM_DROPS: ThreadComDropQueue = ThreadComDropQueue::new();
}

pub(crate) fn current_thread_foreign_drops() -> Option<Arc<ForeignComDropQueue>> {
    THREAD_COM_DROPS.try_with(|queue| Arc::clone(&queue.0)).ok()
}

pub(crate) fn increment_tracked_handle(queue: &Option<Arc<ForeignComDropQueue>>) {
    if let Some(queue) = queue {
        let mut guard = queue
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.tracked_live_handles = guard.tracked_live_handles.saturating_add(1);
    }
}

pub(crate) fn decrement_tracked_handle(queue: &Option<Arc<ForeignComDropQueue>>) {
    if let Some(queue) = queue {
        let mut guard = queue
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.tracked_live_handles = guard.tracked_live_handles.saturating_sub(1);
        queue.ready.notify_all();
    }
}

pub(crate) fn enqueue_foreign_com_drop(
    queue: &Option<Arc<ForeignComDropQueue>>,
    owner: ComOwner,
    raw_unk: *mut c_void,
    tracked: bool,
) {
    if raw_unk.is_null() {
        if tracked {
            decrement_tracked_handle(queue);
        }
        return;
    }
    if let Some(queue) = queue {
        let mut guard = queue
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.owner_alive {
            guard.pending.push(ForeignComDropEntry {
                owner,
                raw_unk: raw_unk as usize,
                tracked,
            });
            queue.ready.notify_all();
            return;
        }
    }
    log_unsafe_native_owner_drop();
}

/// Drain COM objects dropped on foreign threads back onto this owning OS thread.
pub(crate) fn drain_foreign_com_drops(py: Option<Python<'_>>) -> usize {
    let Some(queue) = current_thread_foreign_drops() else {
        return 0;
    };
    let entries = {
        let mut guard = queue
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut guard.pending)
    };
    let count = entries.len();
    if count == 0 {
        return 0;
    }
    let current = ComOwner::current();
    let mut tracked_drained = 0usize;
    for entry in entries {
        if entry.tracked {
            tracked_drained += 1;
        }
        if entry.raw_unk == 0 {
            continue;
        }
        if entry.owner == current {
            let unk = unsafe { IUnknown::from_raw(entry.raw_unk as *mut c_void) };
            match py {
                Some(py) => detach_native(py, unk, drop),
                None => drop(unk),
            }
        } else {
            log_unsafe_native_owner_drop();
        }
    }
    if tracked_drained > 0 {
        let mut guard = queue
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.tracked_live_handles = guard.tracked_live_handles.saturating_sub(tracked_drained);
        queue.ready.notify_all();
    }
    count
}

pub(crate) fn current_tracked_live_handles() -> usize {
    current_thread_foreign_drops().map_or(0, |queue| {
        queue
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .tracked_live_handles
    })
}

/// Wait (with GIL released) until either a foreign-thread drop arrives in
/// `THREAD_COM_DROPS`, `tracked_live_handles` reaches 0, or `deadline` elapses.
pub(crate) fn wait_for_foreign_com_drops(py: Python<'_>, deadline: Instant) -> bool {
    let Some(queue) = current_thread_foreign_drops() else {
        return true;
    };
    py.detach(move || {
        let mut guard = queue
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while guard.tracked_live_handles > 0 && guard.pending.is_empty() {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let remaining = deadline.saturating_duration_since(now);
            let (next, timeout) = queue
                .ready
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard = next;
            if timeout.timed_out() && guard.tracked_live_handles > 0 && guard.pending.is_empty() {
                return false;
            }
        }
        true
    })
}

pub(crate) const FOREIGN_DROP_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ComOwner {
    pub(crate) thread: ThreadId,
    pub(crate) apartment: ApartmentCategory,
    pub(crate) sta_epoch: u64,
}

impl ComOwner {
    pub(crate) fn current() -> Self {
        Self {
            thread: thread::current().id(),
            apartment: current_apartment_category(),
            sta_epoch: current_managed_sta_epoch(),
        }
    }

    pub(crate) fn require_initialized() -> PyResult<Self> {
        let owner = Self::current();
        if owner.apartment == ApartmentCategory::Uninitialized {
            return Err(map_windows_error(windows::core::Error::from_hresult(
                CO_E_NOTINITIALIZED,
            )));
        }
        Ok(owner)
    }

    pub(crate) fn verify_current(self, action: &str) -> PyResult<()> {
        let current = Self::current();
        if self.thread != current.thread {
            return Err(PyRuntimeError::new_err(format!(
                "{action} requires its owning COM apartment thread"
            )));
        }
        if self.apartment != current.apartment {
            return Err(PyRuntimeError::new_err(format!(
                "{action} requires its owning COM apartment (thread apartment changed from {} to {})",
                self.apartment, current.apartment
            )));
        }
        if self.sta_epoch != current.sta_epoch {
            return Err(PyRuntimeError::new_err(format!(
                "{action} requires its owning COM apartment (thread entered a different STA)"
            )));
        }
        Ok(())
    }
}

fn track_com_value_if_in_apartment(inner: &Arc<ComValueInner>) -> bool {
    if total_managed_apartment_depth() == 0 {
        return false;
    }
    let pushed = COM_APARTMENT_OWNED
        .try_with(|list| {
            if let Ok(mut list) = list.try_borrow_mut() {
                // Compact expired weak refs opportunistically so repeated loops do not grow unboundedly.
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

pub(crate) fn has_pending_apartment_values() -> bool {
    COM_APARTMENT_OWNED
        .try_with(|list| list.try_borrow().is_ok_and(|entries| !entries.is_empty()))
        .unwrap_or(false)
}

/// Drain every live apartment-owned `DynComValue` on the current thread before
/// `CoUninitialize()` / `RoUninitialize()` runs. Returns `true` if any value or
/// queued foreign drop was drained during this pass.
pub(crate) fn drain_com_apartment_values(py: Python<'_>) -> PyResult<bool> {
    let mut drained_any = drain_foreign_com_drops(Some(py)) > 0;
    for _ in 0..1024 {
        let batch = COM_APARTMENT_OWNED
            .try_with(|list| {
                list.try_borrow_mut()
                    .map(|mut entries| std::mem::take(&mut *entries))
                    .map_err(|_| {
                        PyRuntimeError::new_err(
                            "COM apartment value registry is already borrowed on this thread",
                        )
                    })
            })
            .map_err(|_| {
                PyRuntimeError::new_err(
                    "COM apartment value registry is unavailable during thread teardown",
                )
            })??;
        if batch.is_empty() {
            if drain_foreign_com_drops(Some(py)) > 0 {
                drained_any = true;
            }
            return Ok(drained_any);
        }

        // Preflight: fail closed before releasing if any value has an in-flight call.
        for weak in &batch {
            if let Some(inner) = weak.upgrade()
                && inner.lease.load(Ordering::Acquire) != 0
            {
                let _ = COM_APARTMENT_OWNED.try_with(|list| {
                    if let Ok(mut entries) = list.try_borrow_mut() {
                        entries.extend(batch);
                    }
                });
                return Err(PyRuntimeError::new_err(
                    "Cannot close ComApartment while a native COM invocation is in flight on this thread",
                ));
            }
        }

        let mut remaining_on_error: Vec<Weak<ComValueInner>> = Vec::new();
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
            let _ = COM_APARTMENT_OWNED.try_with(|list| {
                if let Ok(mut entries) = list.try_borrow_mut() {
                    entries.extend(remaining_on_error);
                }
            });
            return Err(err);
        }
        if drain_foreign_com_drops(Some(py)) > 0 {
            drained_any = true;
        }
    }
    Err(PyRuntimeError::new_err(
        "COM apartment cleanup did not settle; retry on the owner thread.",
    ))
}

// ======================================================================
// Backing storage & payload types
// ======================================================================

#[repr(align(16))]
#[derive(Clone, Copy)]
pub(crate) struct AlignedBlock {
    _bytes: [u8; 16],
}

pub(crate) enum OwnedComStorage {
    WideString {
        ptr: *mut u16,
        len: usize,
    },
    AnsiString {
        ptr: *mut u8,
        len: usize,
    },
    Guid(*mut GUID),
    ScratchBuffer {
        ptr: *mut AlignedBlock,
        block_len: usize,
        byte_len: usize,
    },
    CoTaskMem(*mut c_void),
    CoTaskMemWideString(*mut c_void),
}

impl Drop for OwnedComStorage {
    fn drop(&mut self) {
        match self {
            Self::WideString { ptr, len } => {
                if !ptr.is_null() {
                    let slice = std::ptr::slice_from_raw_parts_mut(*ptr, *len);
                    drop(unsafe { Box::from_raw(slice) });
                    *ptr = std::ptr::null_mut();
                }
            }
            Self::AnsiString { ptr, len } => {
                if !ptr.is_null() {
                    let slice = std::ptr::slice_from_raw_parts_mut(*ptr, *len);
                    drop(unsafe { Box::from_raw(slice) });
                    *ptr = std::ptr::null_mut();
                }
            }
            Self::Guid(ptr) => {
                if !ptr.is_null() {
                    drop(unsafe { Box::from_raw(*ptr) });
                    *ptr = std::ptr::null_mut();
                }
            }
            Self::ScratchBuffer { ptr, block_len, .. } => {
                if !ptr.is_null() {
                    let slice = std::ptr::slice_from_raw_parts_mut(*ptr, *block_len);
                    drop(unsafe { Box::from_raw(slice) });
                    *ptr = std::ptr::null_mut();
                }
            }
            Self::CoTaskMem(ptr) | Self::CoTaskMemWideString(ptr) => {
                if !ptr.is_null() {
                    unsafe { CoTaskMemFree(Some(*ptr)) };
                    *ptr = std::ptr::null_mut();
                }
            }
        }
    }
}

/// Output contract recorded per result slot in `DynComInterface` so Python
/// preserves semantic distinctions that share the same `PointerOutputKind`
/// (e.g. `CoTaskMemWideString` vs generic `CoTaskMemPointer`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PyOutputContract {
    #[default]
    Default,
    CoTaskMemWideString,
}

// Safety: WideString, AnsiString, Guid, ScratchBuffer are exclusive owned heap
// allocations; CoTaskMemFree is thread-safe in Windows COM.
unsafe impl Send for OwnedComStorage {}

struct DetachedReleasePayload {
    value: Option<dynwinrt::com::Value>,
    storage: Option<OwnedComStorage>,
}

// Safety: DetachedReleasePayload holds only pure native COM/WinRT values and
// owned Rust heap memory, never any Python `'py` handle.
unsafe impl SameThreadNative for DetachedReleasePayload {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lifecycle {
    Live,
    Released,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ComValueKind {
    Null,
    Bool,
    Win32Bool,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    ISize,
    USize,
    F32,
    F64,
    Char16,
    HResult,
    Guid,
    RefGuid,
    Handle,
    DataPointer,
    Bstr,
    HString,
    Pwstr,
    Pstr,
    ScratchBuffer,
    CoTaskMemPointer,
    CoTaskMemWideString,
    ComObject,
}

struct ComValueState {
    lifecycle: Lifecycle,
    value: Option<dynwinrt::com::Value>,
    storage: Option<OwnedComStorage>,
    kind: ComValueKind,
    tracked: bool,
}

pub(crate) struct ComValueInner {
    state: Mutex<ComValueState>,
    owner: Option<ComOwner>,
    foreign_drops: Option<Arc<ForeignComDropQueue>>,
    /// RW-style atomic invocation lease counter:
    /// `0` = idle, `> 0` = shared read leases, `-1` = exclusive mutable write lease.
    lease: AtomicIsize,
}

impl Drop for ComValueInner {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let was_tracked = std::mem::replace(&mut state.tracked, false);
        if matches!(state.lifecycle, Lifecycle::Live)
            && let Some(owner) = self.owner
        {
            if owner == ComOwner::current() {
                drop(state.value.take());
                if was_tracked {
                    decrement_tracked_handle(&self.foreign_drops);
                }
                return;
            }
            if thread::current().id() != owner.thread {
                if let Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Object(unk))) =
                    state.value.take()
                {
                    enqueue_foreign_com_drop(
                        &self.foreign_drops,
                        owner,
                        unk.into_raw(),
                        was_tracked,
                    );
                    return;
                }
            }
            // Never call IUnknown::Release() on a torn-down or mismatched apartment.
            std::mem::forget(state.value.take());
            log_unsafe_native_owner_drop();
            if was_tracked {
                decrement_tracked_handle(&self.foreign_drops);
            }
        } else if was_tracked {
            decrement_tracked_handle(&self.foreign_drops);
        }
    }
}

// Safety: Every access to an apartment-bound COM value verifies ComOwner
// against the current thread and apartment; wrong-thread Drop enqueues COM
// interfaces back to their owning thread's drop queue or quarantines safely.
unsafe impl Send for ComValueInner {}
unsafe impl Sync for ComValueInner {}

/// RAII pin held for the duration of a detached native COM call so concurrent
/// `.release()` calls or conflicting mutable scratch-buffer borrows fail closed
/// while native code is executing.
pub(crate) struct ComInvocationPin {
    inner: Arc<ComValueInner>,
    exclusive: bool,
}

impl Drop for ComInvocationPin {
    fn drop(&mut self) {
        if self.exclusive {
            self.inner.lease.store(0, Ordering::Release);
        } else {
            self.inner.lease.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

fn released_com_error() -> PyErr {
    PyRuntimeError::new_err(
        "This DynComValue has been released (via release(), context manager exit, \
         or ComApartment exit) and can no longer be used.",
    )
}

impl ComValueInner {
    fn lock_state(&self) -> PyResult<MutexGuard<'_, ComValueState>> {
        self.state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComValue state is poisoned"))
    }

    fn verify_owner(&self, action: &str) -> PyResult<()> {
        if let Some(owner) = self.owner {
            owner.verify_current(action)?;
        }
        Ok(())
    }

    fn lock_live_state(&self, operation: &str) -> PyResult<MutexGuard<'_, ComValueState>> {
        let state = self.lock_state()?;
        if !matches!(state.lifecycle, Lifecycle::Live) {
            return Err(released_com_error());
        }
        self.verify_owner(operation)?;
        Ok(state)
    }

    fn acquire_shared_lease(self: &Arc<Self>) -> PyResult<ComInvocationPin> {
        let mut current = self.lease.load(Ordering::Acquire);
        loop {
            if current < 0 {
                return Err(PyRuntimeError::new_err(
                    "DynComValue is exclusively leased by an in-flight native COM invocation",
                ));
            }
            let next = current.checked_add(1).ok_or_else(|| {
                PyRuntimeError::new_err("DynComValue invocation lease counter overflow")
            })?;
            match self.lease.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(ComInvocationPin {
                        inner: Arc::clone(self),
                        exclusive: false,
                    });
                }
                Err(observed) => current = observed,
            }
        }
    }

    fn acquire_exclusive_lease(self: &Arc<Self>) -> PyResult<ComInvocationPin> {
        match self
            .lease
            .compare_exchange(0, -1, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => Ok(ComInvocationPin {
                inner: Arc::clone(self),
                exclusive: true,
            }),
            Err(_) => Err(PyRuntimeError::new_err(
                "Cannot borrow writable DynComValue buffer concurrently or alias it twice in the same COM invocation",
            )),
        }
    }

    pub(crate) fn pin_com_receiver(
        self: &Arc<Self>,
        operation: &str,
    ) -> PyResult<(IUnknown, ComInvocationPin)> {
        let state = self.lock_live_state(operation)?;
        let object = match state.value.as_ref() {
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Object(unk)))
                if !unk.as_raw().is_null() =>
            {
                unk.clone()
            }
            _ => {
                return Err(PyTypeError::new_err(format!(
                    "{operation} requires a live COM object DynComValue"
                )));
            }
        };
        let pin = self.acquire_shared_lease()?;
        Ok((object, pin))
    }

    pub(crate) fn pin_argument(
        self: &Arc<Self>,
        operation: &str,
    ) -> PyResult<(dynwinrt::com::Value, ComInvocationPin)> {
        let state = self.lock_live_state(operation)?;
        let value = state
            .value
            .as_ref()
            .cloned()
            .ok_or_else(released_com_error)?;
        // Every OwnedComStorage exposes a raw mutable pointer into Rust-owned
        // backing storage; require an exclusive lease to prevent aliasing and
        // concurrent reads while detached native code executes.
        let pin = if state.storage.is_some() {
            self.acquire_exclusive_lease()?
        } else {
            self.acquire_shared_lease()?
        };
        Ok((value, pin))
    }

    pub(crate) fn release_detached(&self, py: Python<'_>) -> PyResult<()> {
        let (payload, was_tracked) = {
            let mut state = self.lock_state()?;
            if matches!(state.lifecycle, Lifecycle::Released) {
                return Ok(());
            }
            self.verify_owner("DynComValue.release()")?;
            if self.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot release DynComValue while a native COM invocation is in flight",
                ));
            }
            state.lifecycle = Lifecycle::Released;
            state.kind = ComValueKind::Null;
            let was_tracked = std::mem::replace(&mut state.tracked, false);
            (
                DetachedReleasePayload {
                    value: state.value.take(),
                    storage: state.storage.take(),
                },
                was_tracked,
            )
        };
        if payload.value.is_some() || payload.storage.is_some() {
            detach_native(py, payload, drop);
        }
        if was_tracked {
            decrement_tracked_handle(&self.foreign_drops);
        }
        Ok(())
    }
}

/// Infallible Phase-1 RAII guard adopting every raw output pointer returned by
/// `invoke_values_with_output_kinds` BEFORE any fallible UTF-16 or Python
/// conversion runs, guaranteeing zero leaks on partial conversion failure.
enum AdoptedInvokeOutput {
    Bstr(Option<BSTR>),
    Com(Option<IUnknown>),
    CoTaskMem(Option<OwnedComStorage>),
    CoTaskMemWideString(Option<OwnedComStorage>),
    OwnedHandleUnsupported,
    Plain(dynwinrt::com::Value),
}

impl AdoptedInvokeOutput {
    fn adopt(
        pair: (dynwinrt::com::Value, dynwinrt::com::PointerOutputKind),
        contract: PyOutputContract,
    ) -> Self {
        match pair {
            (
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)),
                dynwinrt::com::PointerOutputKind::Bstr,
            ) => {
                if ptr.is_null() {
                    Self::Bstr(None)
                } else {
                    Self::Bstr(Some(unsafe { BSTR::from_raw(ptr.cast()) }))
                }
            }
            (
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)),
                dynwinrt::com::PointerOutputKind::Com,
            ) => {
                if ptr.is_null() {
                    Self::Com(None)
                } else {
                    Self::Com(Some(unsafe { IUnknown::from_raw(ptr) }))
                }
            }
            (
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)),
                dynwinrt::com::PointerOutputKind::CoTaskMem,
            ) => {
                if ptr.is_null() {
                    if contract == PyOutputContract::CoTaskMemWideString {
                        Self::CoTaskMemWideString(None)
                    } else {
                        Self::CoTaskMem(None)
                    }
                } else if contract == PyOutputContract::CoTaskMemWideString {
                    Self::CoTaskMemWideString(Some(OwnedComStorage::CoTaskMemWideString(ptr)))
                } else {
                    Self::CoTaskMem(Some(OwnedComStorage::CoTaskMem(ptr)))
                }
            }
            (
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(_)),
                dynwinrt::com::PointerOutputKind::OwnedHandle(_),
            ) => Self::OwnedHandleUnsupported,
            (value, _) => Self::Plain(value),
        }
    }

    fn into_dyn_com_value(self) -> PyResult<DynComValue> {
        match self {
            Self::Bstr(None) => Ok(DynComValue::new_scalar(
                dynwinrt::com::Value::Bstr(dynwinrt::com::BstrValue::null()),
                ComValueKind::Bstr,
            )),
            Self::Bstr(Some(owned)) => {
                let text = String::try_from(&owned).map_err(|_| {
                    PyValueError::new_err("COM method returned BSTR with invalid UTF-16")
                })?;
                Ok(DynComValue::new_scalar(
                    dynwinrt::com::Value::Bstr(dynwinrt::com::BstrValue::new(text)),
                    ComValueKind::Bstr,
                ))
            }
            Self::Com(None) => Ok(DynComValue::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
                ComValueKind::Null,
            )),
            Self::Com(Some(object)) => DynComValue::from_com_object(object),
            Self::CoTaskMem(None) | Self::CoTaskMemWideString(None) => Ok(DynComValue::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
                ComValueKind::Null,
            )),
            Self::CoTaskMem(Some(storage)) => {
                let ptr = match &storage {
                    OwnedComStorage::CoTaskMem(ptr) => *ptr,
                    _ => std::ptr::null_mut(),
                };
                Ok(DynComValue::new_with_storage(
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)),
                    storage,
                    ComValueKind::CoTaskMemPointer,
                ))
            }
            Self::CoTaskMemWideString(Some(storage)) => {
                let ptr = match &storage {
                    OwnedComStorage::CoTaskMemWideString(ptr) => *ptr,
                    _ => std::ptr::null_mut(),
                };
                Ok(DynComValue::new_with_storage(
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)),
                    storage,
                    ComValueKind::CoTaskMemWideString,
                ))
            }
            Self::OwnedHandleUnsupported => Err(PyRuntimeError::new_err(
                "Owned Win32 handle outputs are not yet supported in dynwinrt.com Phase 1.1",
            )),
            Self::Plain(value) => DynComValue::from_plain_value(value),
        }
    }
}

// ======================================================================
// DynComValue PyO3 class
// ======================================================================

#[pyclass(frozen, module = "dynwinrt.com.unsafe")]
pub struct DynComValue {
    pub(crate) inner: Arc<ComValueInner>,
}

impl DynComValue {
    pub(crate) fn new_scalar(value: dynwinrt::com::Value, kind: ComValueKind) -> Self {
        Self {
            inner: Arc::new(ComValueInner {
                state: Mutex::new(ComValueState {
                    lifecycle: Lifecycle::Live,
                    value: Some(value),
                    storage: None,
                    kind,
                    tracked: false,
                }),
                owner: None,
                foreign_drops: None,
                lease: AtomicIsize::new(0),
            }),
        }
    }

    pub(crate) fn new_with_storage(
        value: dynwinrt::com::Value,
        storage: OwnedComStorage,
        kind: ComValueKind,
    ) -> Self {
        Self {
            inner: Arc::new(ComValueInner {
                state: Mutex::new(ComValueState {
                    lifecycle: Lifecycle::Live,
                    value: Some(value),
                    storage: Some(storage),
                    kind,
                    tracked: false,
                }),
                owner: None,
                foreign_drops: None,
                lease: AtomicIsize::new(0),
            }),
        }
    }

    pub(crate) fn from_com_object(object: IUnknown) -> PyResult<Self> {
        let owner = ComOwner::require_initialized()?;
        let inner = Arc::new(ComValueInner {
            state: Mutex::new(ComValueState {
                lifecycle: Lifecycle::Live,
                value: Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Object(
                    object,
                ))),
                storage: None,
                kind: ComValueKind::ComObject,
                tracked: false,
            }),
            owner: Some(owner),
            foreign_drops: current_thread_foreign_drops(),
            lease: AtomicIsize::new(0),
        });
        if track_com_value_if_in_apartment(&inner) {
            inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .tracked = true;
        }
        Ok(Self { inner })
    }

    pub(crate) fn from_com_winrt_value(value: dynwinrt::WinRTValue) -> PyResult<Self> {
        match value {
            dynwinrt::WinRTValue::Object(object) => Self::from_com_object(object),
            dynwinrt::WinRTValue::Null => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
                ComValueKind::Null,
            )),
            other => Self::from_plain_value(dynwinrt::com::Value::WinRt(other)),
        }
    }

    /// Adopt every raw native output into RAII guards before performing any
    /// fallible conversion so an early conversion error never leaks later slots.
    pub(crate) fn from_invoke_outputs(
        results: Vec<(dynwinrt::com::Value, dynwinrt::com::PointerOutputKind)>,
        contracts: &[PyOutputContract],
    ) -> PyResult<Vec<Self>> {
        let adopted: Vec<AdoptedInvokeOutput> = results
            .into_iter()
            .enumerate()
            .map(|(index, pair)| {
                let contract = contracts.get(index).copied().unwrap_or_default();
                AdoptedInvokeOutput::adopt(pair, contract)
            })
            .collect();
        adopted
            .into_iter()
            .map(AdoptedInvokeOutput::into_dyn_com_value)
            .collect()
    }

    fn from_plain_value(value: dynwinrt::com::Value) -> PyResult<Self> {
        match value {
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Object(object)) => {
                Self::from_com_object(object)
            }
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
                ComValueKind::Null,
            )),
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(v)) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(v)),
                ComValueKind::Bool,
            )),
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I8(v)) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I8(v)),
                ComValueKind::I8,
            )),
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U8(v)) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U8(v)),
                ComValueKind::U8,
            )),
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I16(v)) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I16(v)),
                ComValueKind::I16,
            )),
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U16(v)) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U16(v)),
                ComValueKind::U16,
            )),
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(v)) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(v)),
                ComValueKind::I32,
            )),
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(v)) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(v)),
                ComValueKind::U32,
            )),
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I64(v)) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I64(v)),
                ComValueKind::I64,
            )),
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U64(v)) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U64(v)),
                ComValueKind::U64,
            )),
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::F32(v)) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::F32(v)),
                ComValueKind::F32,
            )),
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::F64(v)) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::F64(v)),
                ComValueKind::F64,
            )),
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::HResult(hr)) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::HResult(hr)),
                ComValueKind::HResult,
            )),
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Guid(guid)) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Guid(guid)),
                ComValueKind::Guid,
            )),
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::HString(hs)) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::HString(hs)),
                ComValueKind::HString,
            )),
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)) => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)),
                ComValueKind::DataPointer,
            )),
            dynwinrt::com::Value::Bstr(bstr) => Ok(Self::new_scalar(
                dynwinrt::com::Value::Bstr(bstr),
                ComValueKind::Bstr,
            )),
            other => Ok(Self::new_scalar(other, ComValueKind::DataPointer)),
        }
    }

    #[cfg(test)]
    pub(crate) fn release_for_test(&self, py: Python<'_>) -> PyResult<()> {
        self.inner.release_detached(py)
    }

    pub(crate) fn pin_receiver(&self, operation: &str) -> PyResult<(IUnknown, ComInvocationPin)> {
        self.inner.pin_com_receiver(operation)
    }

    pub(crate) fn pin_argument(
        &self,
        operation: &str,
    ) -> PyResult<(dynwinrt::com::Value, ComInvocationPin)> {
        self.inner.pin_argument(operation)
    }

    pub(crate) fn to_winrt_value_impl(&self, py: Python<'_>) -> PyResult<Py<DynWinRTValue>> {
        let (object, _pin) = self.pin_receiver("DynComValue.to_winrt_value()")?;
        let detached = detach_native(py, object, |object| {
            DetachedValue::resolve(dynwinrt::WinRTValue::Object(object))
        })
        .map_err(map_dynwinrt_error)?;
        tracked_detached_value(py, detached)
    }

    fn cast_impl(&self, py: Python<'_>, iid: &Bound<'_, PyAny>, operation: &str) -> PyResult<Self> {
        drain_foreign_com_drops(Some(py));
        let target_iid = parse_guid(iid, "iid")?;
        let (object, _pin) = self.pin_receiver(operation)?;
        let queried = detach_native(py, &object, move |object| {
            let mut raw = std::ptr::null_mut();
            unsafe { object.query(&target_iid, &mut raw) }.ok()?;
            if raw.is_null() {
                return Err(windows::core::Error::from_hresult(E_NOINTERFACE));
            }
            Ok(unsafe { IUnknown::from_raw(raw) })
        })
        .map_err(map_windows_error)?;
        Self::from_com_object(queried)
    }
}

#[pymethods]
impl DynComValue {
    // -- Scalar & primitive constructors --

    #[staticmethod]
    fn null_value() -> Self {
        Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
            ComValueKind::Null,
        )
    }

    #[staticmethod]
    fn from_bool(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let b = parse_bool_strict(value, "value")?;
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(b)),
            ComValueKind::Bool,
        ))
    }

    #[staticmethod]
    fn from_win32_bool(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let b = parse_bool_strict(value, "value")?;
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(i32::from(b))),
            ComValueKind::Win32Bool,
        ))
    }

    #[staticmethod]
    fn from_i8(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I8(parse_i8(value, "value")?)),
            ComValueKind::I8,
        ))
    }

    #[staticmethod]
    fn from_u8(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U8(parse_u8(value, "value")?)),
            ComValueKind::U8,
        ))
    }

    #[staticmethod]
    fn from_i16(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I16(parse_i16(value, "value")?)),
            ComValueKind::I16,
        ))
    }

    #[staticmethod]
    fn from_u16(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U16(parse_u16(value, "value")?)),
            ComValueKind::U16,
        ))
    }

    #[staticmethod]
    fn from_i32(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(parse_i32(value, "value")?)),
            ComValueKind::I32,
        ))
    }

    #[staticmethod]
    fn from_u32(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(parse_u32(value, "value")?)),
            ComValueKind::U32,
        ))
    }

    #[staticmethod]
    fn from_i64(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I64(parse_i64(value, "value")?)),
            ComValueKind::I64,
        ))
    }

    #[staticmethod]
    fn from_u64(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U64(parse_u64(value, "value")?)),
            ComValueKind::U64,
        ))
    }

    #[staticmethod]
    fn from_isize(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let v = parse_isize(value, "value")?;
        #[cfg(target_pointer_width = "64")]
        let native = dynwinrt::WinRTValue::I64(v as i64);
        #[cfg(target_pointer_width = "32")]
        let native = dynwinrt::WinRTValue::I32(v as i32);
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(native),
            ComValueKind::ISize,
        ))
    }

    #[staticmethod]
    fn from_usize(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let v = parse_usize(value, "value")?;
        #[cfg(target_pointer_width = "64")]
        let native = dynwinrt::WinRTValue::U64(v as u64);
        #[cfg(target_pointer_width = "32")]
        let native = dynwinrt::WinRTValue::U32(v as u32);
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(native),
            ComValueKind::USize,
        ))
    }

    #[staticmethod]
    fn from_f32(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::F32(parse_f32_strict(
                value, "value",
            )?)),
            ComValueKind::F32,
        ))
    }

    #[staticmethod]
    fn from_f64(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::F64(parse_f64_strict(
                value, "value",
            )?)),
            ComValueKind::F64,
        ))
    }

    #[staticmethod]
    fn from_char16(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U16(parse_char16(value, "value")?)),
            ComValueKind::Char16,
        ))
    }

    #[staticmethod]
    fn from_hresult(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let code = parse_i32(value, "hresult")?;
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::HResult(HRESULT(code))),
            ComValueKind::HResult,
        ))
    }

    // -- GUID, handle, string, pointer & buffer constructors --

    #[staticmethod]
    fn from_guid(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let guid = parse_guid(value, "guid")?;
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Guid(guid)),
            ComValueKind::Guid,
        ))
    }

    #[staticmethod]
    fn from_refguid(value: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let Some(value) = value else {
            return Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(std::ptr::null_mut())),
                ComValueKind::RefGuid,
            ));
        };
        let ptr = Box::into_raw(Box::new(parse_guid(value, "guid")?));
        Ok(Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr.cast::<c_void>())),
            OwnedComStorage::Guid(ptr),
            ComValueKind::RefGuid,
        ))
    }

    #[staticmethod]
    fn from_refiid(value: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        Self::from_refguid(value)
    }

    #[staticmethod]
    fn from_handle(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let bits = parse_handle(value, "handle")?;
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(bits as *mut c_void)),
            ComValueKind::Handle,
        ))
    }

    #[staticmethod]
    fn from_data_pointer(value: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let ptr = match value {
            None => std::ptr::null_mut(),
            Some(v) => parse_handle(v, "address")? as *mut c_void,
        };
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)),
            ComValueKind::DataPointer,
        ))
    }

    #[staticmethod]
    fn from_bstr(value: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let bstr = match value {
            None => dynwinrt::com::BstrValue::null(),
            Some(v) => {
                let Ok(text) = v.cast::<PyString>() else {
                    return Err(PyTypeError::new_err(format!(
                        "from_bstr() requires str or None, not {}",
                        v.get_type().name()?
                    )));
                };
                dynwinrt::com::BstrValue::new(text.to_str()?)
            }
        };
        Ok(Self::new_scalar(
            dynwinrt::com::Value::Bstr(bstr),
            ComValueKind::Bstr,
        ))
    }

    #[staticmethod]
    fn from_hstring(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let Ok(text) = value.cast::<PyString>() else {
            return Err(PyTypeError::new_err(format!(
                "from_hstring() requires str, not {}",
                value.get_type().name()?
            )));
        };
        Ok(Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::HString(HSTRING::from(
                text.to_str()?,
            ))),
            ComValueKind::HString,
        ))
    }

    #[staticmethod]
    fn from_pwstr(value: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let Some(value) = value else {
            return Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(std::ptr::null_mut())),
                ComValueKind::Pwstr,
            ));
        };
        let Ok(text) = value.cast::<PyString>() else {
            return Err(PyTypeError::new_err(format!(
                "from_pwstr() requires str or None, not {}",
                value.get_type().name()?
            )));
        };
        let storage = encode_pwstr(text.to_str()?)?;
        let len = storage.len();
        let ptr = Box::into_raw(storage).cast::<u16>();
        Ok(Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr.cast::<c_void>())),
            OwnedComStorage::WideString { ptr, len },
            ComValueKind::Pwstr,
        ))
    }

    #[staticmethod]
    fn from_pstr(value: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let Some(value) = value else {
            return Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(std::ptr::null_mut())),
                ComValueKind::Pstr,
            ));
        };
        let Ok(text) = value.cast::<PyString>() else {
            return Err(PyTypeError::new_err(format!(
                "from_pstr() requires str or None, not {}",
                value.get_type().name()?
            )));
        };
        let storage = encode_pstr(text.to_str()?)?;
        let len = storage.len();
        let ptr = Box::into_raw(storage).cast::<u8>();
        Ok(Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr.cast::<c_void>())),
            OwnedComStorage::AnsiString { ptr, len },
            ComValueKind::Pstr,
        ))
    }

    /// Allocate a zero-initialized, 16-byte-aligned Rust-owned scratch buffer
    /// (safe for caller-allocated output buffers like `IShellLinkW::GetDescription`
    /// without ever exposing mutable Python memory across `py.detach()`).
    #[staticmethod]
    fn alloc_buffer(byte_len: &Bound<'_, PyAny>) -> PyResult<Self> {
        let byte_len = parse_usize(byte_len, "byte_len")?;
        if byte_len > i32::MAX as usize {
            return Err(PyOverflowError::new_err(
                "alloc_buffer() byte_len exceeds maximum supported buffer size",
            ));
        }
        let block_len = byte_len.div_ceil(size_of::<AlignedBlock>()).max(1);
        let blocks = vec![AlignedBlock { _bytes: [0u8; 16] }; block_len].into_boxed_slice();
        let ptr = Box::into_raw(blocks).cast::<AlignedBlock>();
        Ok(Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr.cast::<c_void>())),
            OwnedComStorage::ScratchBuffer {
                ptr,
                block_len,
                byte_len,
            },
            ComValueKind::ScratchBuffer,
        ))
    }

    /// Snapshot bytes/bytearray/memoryview into a 16-byte-aligned Rust-owned
    /// buffer while attached to Python.
    #[staticmethod]
    fn from_bytes(data: &Bound<'_, PyAny>) -> PyResult<Self> {
        let bytes = snapshot_bytes_like(data, "from_bytes()")?;
        let byte_len = bytes.len();
        if byte_len > i32::MAX as usize {
            return Err(PyOverflowError::new_err(
                "from_bytes() length exceeds maximum supported buffer size",
            ));
        }
        let block_len = byte_len.div_ceil(size_of::<AlignedBlock>()).max(1);
        let blocks = vec![AlignedBlock { _bytes: [0u8; 16] }; block_len].into_boxed_slice();
        let ptr = Box::into_raw(blocks).cast::<AlignedBlock>();
        if byte_len > 0 {
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), byte_len) };
        }
        Ok(Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr.cast::<c_void>())),
            OwnedComStorage::ScratchBuffer {
                ptr,
                block_len,
                byte_len,
            },
            ComValueKind::ScratchBuffer,
        ))
    }

    /// Bridge a live COM object `DynWinRTValue` into an independent,
    /// apartment-bound `+1` `DynComValue`.
    #[staticmethod]
    fn from_winrt_value(value: &Bound<'_, DynWinRTValue>) -> PyResult<Self> {
        let unk = value
            .get()
            .extract_com_iunknown("DynComValue.from_winrt_value()")?;
        Self::from_com_object(unk)
    }

    // -- WinRT bridge & QueryInterface --

    /// Bridge this live COM object into an independent `+1` `DynWinRTValue`.
    fn to_winrt_value(&self, py: Python<'_>) -> PyResult<Py<DynWinRTValue>> {
        self.to_winrt_value_impl(py)
    }

    /// QueryInterface for `iid`, returning an independent `+1` `DynComValue`.
    fn cast(&self, py: Python<'_>, iid: &Bound<'_, PyAny>) -> PyResult<Self> {
        self.cast_impl(py, iid, "DynComValue.cast()")
    }

    /// Alias for `cast(iid)` performing COM `QueryInterface`.
    fn query_interface(&self, py: Python<'_>, iid: &Bound<'_, PyAny>) -> PyResult<Self> {
        self.cast_impl(py, iid, "DynComValue.query_interface()")
    }

    /// QueryInterface for `iid`, returning `None` on `E_NOINTERFACE`.
    fn try_cast(&self, py: Python<'_>, iid: &Bound<'_, PyAny>) -> PyResult<Option<Self>> {
        let target_iid = parse_guid(iid, "iid")?;
        let (object, _pin) = self.pin_receiver("DynComValue.try_cast()")?;
        let queried = detach_native(py, &object, move |object| {
            let mut raw = std::ptr::null_mut();
            let hr = unsafe { object.query(&target_iid, &mut raw) };
            if hr == E_NOINTERFACE {
                return Ok(None);
            }
            hr.ok()?;
            if raw.is_null() {
                return Ok(None);
            }
            Ok(Some(unsafe { IUnknown::from_raw(raw) }))
        })
        .map_err(map_windows_error)?;
        queried.map(Self::from_com_object).transpose()
    }

    // -- Lifetime & context manager --

    fn release(&self, py: Python<'_>) -> PyResult<()> {
        drain_foreign_com_drops(Some(py));
        self.inner.release_detached(py)
    }

    fn is_released(&self) -> bool {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        matches!(state.lifecycle, Lifecycle::Released)
    }

    fn is_null(&self) -> bool {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !matches!(state.lifecycle, Lifecycle::Live) {
            return true;
        }
        match state.value.as_ref() {
            None => true,
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null)) => true,
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr))) => ptr.is_null(),
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Object(unk))) => {
                unk.as_raw().is_null()
            }
            Some(dynwinrt::com::Value::Bstr(bstr)) => bstr.as_deref().is_none(),
            _ => false,
        }
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            let _state = borrowed.inner.lock_live_state("DynComValue.__enter__()")?;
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

    // -- Getters / readers --

    fn to_bool(&self) -> PyResult<bool> {
        let state = self.inner.lock_live_state("DynComValue.to_bool()")?;
        match state.value.as_ref() {
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(b))) => Ok(*b),
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(v))) => Ok(*v != 0),
            _ => Err(PyTypeError::new_err(format!(
                "Cannot convert {:?} DynComValue to bool",
                state.kind
            ))),
        }
    }

    fn to_int(&self) -> PyResult<i128> {
        let state = self.inner.lock_live_state("DynComValue.to_int()")?;
        match state.value.as_ref() {
            Some(dynwinrt::com::Value::WinRt(v)) => match v {
                dynwinrt::WinRTValue::I8(n) => Ok(i128::from(*n)),
                dynwinrt::WinRTValue::U8(n) => Ok(i128::from(*n)),
                dynwinrt::WinRTValue::I16(n) => Ok(i128::from(*n)),
                dynwinrt::WinRTValue::U16(n) => Ok(i128::from(*n)),
                dynwinrt::WinRTValue::I32(n) => Ok(i128::from(*n)),
                dynwinrt::WinRTValue::U32(n) => Ok(i128::from(*n)),
                dynwinrt::WinRTValue::I64(n) => Ok(i128::from(*n)),
                dynwinrt::WinRTValue::U64(n) => Ok(i128::from(*n)),
                dynwinrt::WinRTValue::HResult(hr) => Ok(i128::from(hr.0)),
                dynwinrt::WinRTValue::Bool(b) => Ok(i128::from(*b)),
                other => {
                    if let Some(n) = other.as_enum_number() {
                        Ok(i128::from(n))
                    } else {
                        Err(PyTypeError::new_err(format!(
                            "Cannot convert {:?} DynComValue to int",
                            state.kind
                        )))
                    }
                }
            },
            _ => Err(PyTypeError::new_err(format!(
                "Cannot convert {:?} DynComValue to int",
                state.kind
            ))),
        }
    }

    fn to_float(&self) -> PyResult<f64> {
        let state = self.inner.lock_live_state("DynComValue.to_float()")?;
        match state.value.as_ref() {
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::F32(f))) => Ok(f64::from(*f)),
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::F64(f))) => Ok(*f),
            _ => Err(PyTypeError::new_err(format!(
                "Cannot convert {:?} DynComValue to float",
                state.kind
            ))),
        }
    }

    fn to_char16(&self) -> PyResult<String> {
        let state = self.inner.lock_live_state("DynComValue.to_char16()")?;
        match state.value.as_ref() {
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U16(unit))) => {
                String::from_utf16(&[*unit])
                    .map_err(|_| PyValueError::new_err("char16 code unit is an unpaired surrogate"))
            }
            _ => Err(PyTypeError::new_err(format!(
                "Cannot convert {:?} DynComValue to char16",
                state.kind
            ))),
        }
    }

    fn to_hresult(&self) -> PyResult<i32> {
        let state = self.inner.lock_live_state("DynComValue.to_hresult()")?;
        match state.value.as_ref() {
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::HResult(hr))) => Ok(hr.0),
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(code))) => Ok(*code),
            _ => Err(PyTypeError::new_err(format!(
                "Cannot convert {:?} DynComValue to HRESULT",
                state.kind
            ))),
        }
    }

    fn to_guid(&self) -> PyResult<WinGUID> {
        let state = self.inner.lock_live_state("DynComValue.to_guid()")?;
        if let Some(OwnedComStorage::Guid(ptr)) = state.storage.as_ref()
            && !ptr.is_null()
        {
            if self.inner.lease.load(Ordering::Acquire) < 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot read REFGUID storage while a native COM invocation is in flight",
                ));
            }
            return Ok(WinGUID(unsafe { **ptr }));
        }
        match state.value.as_ref() {
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Guid(g))) => Ok(WinGUID(*g)),
            _ => Err(PyTypeError::new_err(format!(
                "Cannot convert {:?} DynComValue to WinGUID",
                state.kind
            ))),
        }
    }

    fn to_str(&self) -> PyResult<String> {
        let state = self.inner.lock_live_state("DynComValue.to_str()")?;
        if let Some(storage) = state.storage.as_ref() {
            if self.inner.lease.load(Ordering::Acquire) < 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot read string storage while a native COM invocation is in flight",
                ));
            }
            match storage {
                OwnedComStorage::WideString { ptr, len } if !ptr.is_null() => {
                    let words = unsafe { std::slice::from_raw_parts(*ptr, *len) };
                    let end = words.iter().position(|&c| c == 0).unwrap_or(words.len());
                    return String::from_utf16(&words[..end]).map_err(|_| {
                        PyValueError::new_err("PWSTR buffer does not contain valid UTF-16")
                    });
                }
                OwnedComStorage::AnsiString { ptr, len } if !ptr.is_null() => {
                    let bytes = unsafe { std::slice::from_raw_parts(*ptr, *len) };
                    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                    return std::str::from_utf8(&bytes[..end])
                        .map(str::to_owned)
                        .map_err(|_| {
                            PyValueError::new_err("PSTR buffer does not contain valid UTF-8/ASCII")
                        });
                }
                OwnedComStorage::CoTaskMemWideString(ptr) => {
                    if ptr.is_null() {
                        return Ok(String::new());
                    }
                    return unsafe { PCWSTR(ptr.cast()).to_string() }.map_err(|_| {
                        PyValueError::new_err("CoTaskMem wide string is not valid UTF-16")
                    });
                }
                // Generic CoTaskMem pointers, GUIDs, and raw scratch buffers must
                // not perform unbounded PCWSTR scans via to_str().
                OwnedComStorage::CoTaskMem(_)
                | OwnedComStorage::Guid(_)
                | OwnedComStorage::ScratchBuffer { .. }
                | OwnedComStorage::WideString { .. }
                | OwnedComStorage::AnsiString { .. } => {}
            }
        }
        match state.value.as_ref() {
            Some(dynwinrt::com::Value::Bstr(bstr)) => Ok(bstr.as_deref().unwrap_or("").to_owned()),
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::HString(hs))) => {
                Ok(hs.to_string())
            }
            _ => Err(PyTypeError::new_err(format!(
                "Cannot convert {:?} DynComValue to str",
                state.kind
            ))),
        }
    }

    fn to_bstr(&self) -> PyResult<Option<String>> {
        let state = self.inner.lock_live_state("DynComValue.to_bstr()")?;
        match state.value.as_ref() {
            Some(dynwinrt::com::Value::Bstr(bstr)) => Ok(bstr.as_deref().map(str::to_owned)),
            _ => Err(PyTypeError::new_err(format!(
                "DynComValue is {:?}, not a BSTR",
                state.kind
            ))),
        }
    }

    fn to_handle(&self) -> PyResult<usize> {
        let state = self.inner.lock_live_state("DynComValue.to_handle()")?;
        match state.value.as_ref() {
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr))) => {
                Ok(*ptr as usize)
            }
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null)) => Ok(0),
            #[cfg(target_pointer_width = "64")]
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U64(bits))) => {
                Ok(*bits as usize)
            }
            #[cfg(target_pointer_width = "32")]
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(bits))) => {
                Ok(*bits as usize)
            }
            _ => Err(PyTypeError::new_err(format!(
                "Cannot convert {:?} DynComValue to handle",
                state.kind
            ))),
        }
    }

    fn to_pointer(&self) -> PyResult<usize> {
        let state = self.inner.lock_live_state("DynComValue.to_pointer()")?;
        match state.value.as_ref() {
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Object(_))) => {
                Err(PyTypeError::new_err(
                    "Managed COM objects cannot be exported as raw integer pointer addresses; \
                     use dynwinrt.com.to_capsule() for native interop",
                ))
            }
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr))) => {
                Ok(*ptr as usize)
            }
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null)) => Ok(0),
            _ => Err(PyTypeError::new_err(format!(
                "Cannot convert {:?} DynComValue to raw pointer",
                state.kind
            ))),
        }
    }

    fn to_bytes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let state = self.inner.lock_live_state("DynComValue.to_bytes()")?;
        if self.inner.lease.load(Ordering::Acquire) != 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot read scratch buffer bytes while a native COM invocation is in flight",
            ));
        }
        match state.storage.as_ref() {
            Some(OwnedComStorage::ScratchBuffer { ptr, byte_len, .. }) if !ptr.is_null() => {
                let slice = unsafe { std::slice::from_raw_parts((*ptr).cast::<u8>(), *byte_len) };
                Ok(PyBytes::new(py, slice))
            }
            _ => Err(PyTypeError::new_err(format!(
                "DynComValue of kind {:?} does not own a byte buffer",
                state.kind
            ))),
        }
    }

    /// Decode a NUL-terminated UTF-16LE string from a scratch buffer, PWSTR, or
    /// CoTaskMemWideString storage.
    fn read_utf16(&self) -> PyResult<String> {
        let state = self.inner.lock_live_state("DynComValue.read_utf16()")?;
        if self.inner.lease.load(Ordering::Acquire) < 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot read buffer while a native COM invocation is in flight",
            ));
        }
        match state.storage.as_ref() {
            Some(OwnedComStorage::WideString { ptr, len }) if !ptr.is_null() => {
                let words = unsafe { std::slice::from_raw_parts(*ptr, *len) };
                let end = words.iter().position(|&c| c == 0).unwrap_or(words.len());
                String::from_utf16(&words[..end])
                    .map_err(|_| PyValueError::new_err("Buffer does not contain valid UTF-16"))
            }
            Some(OwnedComStorage::ScratchBuffer { ptr, byte_len, .. }) if !ptr.is_null() => {
                let word_len = byte_len / 2;
                let words = unsafe { std::slice::from_raw_parts((*ptr).cast::<u16>(), word_len) };
                let end = words.iter().position(|&c| c == 0).unwrap_or(words.len());
                String::from_utf16(&words[..end])
                    .map_err(|_| PyValueError::new_err("Buffer does not contain valid UTF-16"))
            }
            Some(OwnedComStorage::CoTaskMemWideString(ptr)) if !ptr.is_null() => {
                unsafe { PCWSTR(ptr.cast()).to_string() }
                    .map_err(|_| PyValueError::new_err("CoTaskMem wide string is not valid UTF-16"))
            }
            _ => Err(PyTypeError::new_err(format!(
                "read_utf16() requires a scratch buffer, PWSTR, or CoTaskMemWideString DynComValue, got {:?}",
                state.kind
            ))),
        }
    }

    /// Decode a NUL-terminated UTF-8/ASCII string from a scratch buffer or PSTR storage.
    fn read_ansi(&self) -> PyResult<String> {
        let state = self.inner.lock_live_state("DynComValue.read_ansi()")?;
        if self.inner.lease.load(Ordering::Acquire) < 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot read buffer while a native COM invocation is in flight",
            ));
        }
        match state.storage.as_ref() {
            Some(OwnedComStorage::AnsiString { ptr, len }) if !ptr.is_null() => {
                let bytes = unsafe { std::slice::from_raw_parts(*ptr, *len) };
                let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                std::str::from_utf8(&bytes[..end])
                    .map(str::to_owned)
                    .map_err(|_| PyValueError::new_err("Buffer does not contain valid UTF-8/ASCII"))
            }
            Some(OwnedComStorage::ScratchBuffer { ptr, byte_len, .. }) if !ptr.is_null() => {
                let bytes = unsafe { std::slice::from_raw_parts((*ptr).cast::<u8>(), *byte_len) };
                let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                std::str::from_utf8(&bytes[..end])
                    .map(str::to_owned)
                    .map_err(|_| PyValueError::new_err("Buffer does not contain valid UTF-8/ASCII"))
            }
            _ => Err(PyTypeError::new_err(format!(
                "read_ansi() requires a scratch buffer or PSTR DynComValue, got {:?}",
                state.kind
            ))),
        }
    }

    fn __repr__(&self) -> String {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !matches!(state.lifecycle, Lifecycle::Live) {
            return "DynComValue(<released>)".to_string();
        }
        format!("DynComValue({:?})", state.kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};
    use windows::Win32::Foundation::SysAllocStringLen;
    use windows::Win32::System::Com::CoTaskMemAlloc;
    use windows::core::IUnknown_Vtbl;

    #[repr(C)]
    struct ReleaseCounterCom {
        vtable: *const IUnknown_Vtbl,
        ref_count: AtomicU32,
        releases: Arc<AtomicU32>,
    }

    unsafe extern "system" fn counter_qi(
        _this: *mut c_void,
        _iid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT {
        if !out.is_null() {
            unsafe { *out = std::ptr::null_mut() };
        }
        E_NOINTERFACE
    }

    unsafe extern "system" fn counter_addref(this: *mut c_void) -> u32 {
        unsafe { &*this.cast::<ReleaseCounterCom>() }
            .ref_count
            .fetch_add(1, AtomicOrdering::SeqCst)
            + 1
    }

    unsafe extern "system" fn counter_release(this: *mut c_void) -> u32 {
        let obj = unsafe { &*this.cast::<ReleaseCounterCom>() };
        let prev = obj.ref_count.fetch_sub(1, AtomicOrdering::SeqCst);
        let remaining = prev - 1;
        if remaining == 0 {
            obj.releases.fetch_add(1, AtomicOrdering::SeqCst);
            drop(unsafe { Box::from_raw(this.cast::<ReleaseCounterCom>()) });
        }
        remaining
    }

    static COUNTER_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
        QueryInterface: counter_qi,
        AddRef: counter_addref,
        Release: counter_release,
    };

    #[test]
    fn from_invoke_outputs_adopts_all_raw_outputs_before_fallible_conversion() {
        Python::initialize();
        Python::attach(|py| {
            // Slot 0: invalid UTF-16 BSTR (unpaired high surrogate 0xD800) -> fails conversion.
            let bad_utf16: [u16; 1] = [0xD800];
            let bad_bstr = unsafe { SysAllocStringLen(Some(&bad_utf16)) };
            assert!(!bad_bstr.is_empty());

            // Slot 1: valid BSTR that must still be freed via SysFreeString.
            let ok_utf16: [u16; 2] = [b'O' as u16, b'K' as u16];
            let ok_bstr = unsafe { SysAllocStringLen(Some(&ok_utf16)) };
            assert!(!ok_bstr.is_empty());

            // Slot 2: CoTaskMem allocation that must still be freed via CoTaskMemFree.
            let ctm_ptr = unsafe { CoTaskMemAlloc(64) };
            assert!(!ctm_ptr.is_null());

            // Slot 3: owned COM object whose Release() must run even though Slot 0 fails.
            let releases = Arc::new(AtomicU32::new(0));
            let com_ptr = Box::into_raw(Box::new(ReleaseCounterCom {
                vtable: &COUNTER_VTBL,
                ref_count: AtomicU32::new(1),
                releases: Arc::clone(&releases),
            }))
            .cast::<c_void>();

            let raw_outputs = vec![
                (
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                        bad_bstr.into_raw().cast_mut().cast(),
                    )),
                    dynwinrt::com::PointerOutputKind::Bstr,
                ),
                (
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                        ok_bstr.into_raw().cast_mut().cast(),
                    )),
                    dynwinrt::com::PointerOutputKind::Bstr,
                ),
                (
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ctm_ptr)),
                    dynwinrt::com::PointerOutputKind::CoTaskMem,
                ),
                (
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(com_ptr)),
                    dynwinrt::com::PointerOutputKind::Com,
                ),
            ];

            let err = DynComValue::from_invoke_outputs(raw_outputs, &[])
                .err()
                .expect("invalid UTF-16 BSTR must fail conversion");
            assert!(err.is_instance_of::<PyValueError>(py));
            assert_eq!(
                releases.load(AtomicOrdering::SeqCst),
                1,
                "COM object in later output slot must be released when an earlier slot fails"
            );
        });
    }

    #[test]
    fn scratch_buffer_and_owned_storage_acquire_exclusive_lease() {
        Python::initialize();
        Python::attach(|py| {
            let size = pyo3::types::PyInt::new(py, 64usize);
            let buf = DynComValue::alloc_buffer(size.as_any()).expect("alloc_buffer");
            let (_val1, pin1) = buf.pin_argument("test").expect("first exclusive pin");
            let err = buf
                .pin_argument("test")
                .err()
                .expect("second concurrent exclusive pin must be rejected");
            assert!(err.is_instance_of::<PyRuntimeError>(py));
            assert!(buf.to_bytes(py).is_err());
            assert!(buf.read_utf16().is_err());
            drop(pin1);
            let (_val2, pin2) = buf.pin_argument("test").expect("re-pin after drop");
            drop(pin2);
            assert_eq!(buf.to_bytes(py).unwrap().as_bytes().len(), 64);

            // PWSTR, PSTR, and REFGUID storage also acquire exclusive leases and
            // reject concurrent aliasing and reads during in-flight invocation.
            let pw = DynComValue::from_pwstr(Some(PyString::new(py, "hello").as_any())).unwrap();
            let (_v, pin_pw) = pw.pin_argument("test").unwrap();
            assert!(pw.pin_argument("test").is_err());
            assert!(pw.to_str().is_err());
            assert!(pw.read_utf16().is_err());
            drop(pin_pw);
            assert_eq!(pw.to_str().unwrap(), "hello");

            let ps = DynComValue::from_pstr(Some(PyString::new(py, "ascii").as_any())).unwrap();
            let (_v, pin_ps) = ps.pin_argument("test").unwrap();
            assert!(ps.pin_argument("test").is_err());
            assert!(ps.to_str().is_err());
            assert!(ps.read_ansi().is_err());
            drop(pin_ps);
            assert_eq!(ps.to_str().unwrap(), "ascii");

            let rg = DynComValue::from_refguid(Some(
                PyString::new(py, "00000000-0000-0000-C000-000000000046").as_any(),
            ))
            .unwrap();
            let (_v, pin_rg) = rg.pin_argument("test").unwrap();
            assert!(rg.pin_argument("test").is_err());
            assert!(rg.to_guid().is_err());
            drop(pin_rg);
            assert_eq!(
                rg.to_guid().unwrap().0,
                GUID::from_u128(0x00000000_0000_0000_c000_000000000046)
            );
        });
    }

    #[test]
    fn cotaskmem_wide_string_contract_is_distinct_from_generic_cotaskmem_pointer() {
        Python::initialize();
        Python::attach(|py| {
            // Allocate two CoTaskMem buffers containing UTF-16 "Hi\0".
            let words: [u16; 3] = [b'H' as u16, b'i' as u16, 0];
            let byte_len = words.len() * 2;
            let raw_ptr_generic = unsafe { CoTaskMemAlloc(byte_len) };
            let raw_ptr_wide = unsafe { CoTaskMemAlloc(byte_len) };
            assert!(!raw_ptr_generic.is_null() && !raw_ptr_wide.is_null());
            unsafe {
                std::ptr::copy_nonoverlapping(words.as_ptr(), raw_ptr_generic.cast::<u16>(), 3);
                std::ptr::copy_nonoverlapping(words.as_ptr(), raw_ptr_wide.cast::<u16>(), 3);
            }

            let values = DynComValue::from_invoke_outputs(
                vec![
                    (
                        dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(raw_ptr_generic)),
                        dynwinrt::com::PointerOutputKind::CoTaskMem,
                    ),
                    (
                        dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(raw_ptr_wide)),
                        dynwinrt::com::PointerOutputKind::CoTaskMem,
                    ),
                ],
                &[
                    PyOutputContract::Default,
                    PyOutputContract::CoTaskMemWideString,
                ],
            )
            .expect("from_invoke_outputs");

            // Slot 0 (generic CoTaskMemPointer): to_pointer works, to_str & read_utf16 reject with TypeError!
            assert_eq!(values[0].to_pointer().unwrap(), raw_ptr_generic as usize);
            assert!(
                values[0]
                    .to_str()
                    .unwrap_err()
                    .is_instance_of::<PyTypeError>(py)
            );
            assert!(
                values[0]
                    .read_utf16()
                    .unwrap_err()
                    .is_instance_of::<PyTypeError>(py)
            );

            // Slot 1 (CoTaskMemWideString): to_str & read_utf16 decode properly!
            assert_eq!(values[1].to_str().unwrap(), "Hi");
            assert_eq!(values[1].read_utf16().unwrap(), "Hi");

            // Clean up both allocations via release()
            values[0].release(py).unwrap();
            values[1].release(py).unwrap();
        });
    }
}
