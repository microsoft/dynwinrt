// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Dedicated Classic COM value carrier (`DynComValue`) and per-thread COM
//! apartment ownership / drain bookkeeping.
//!
//! Classic COM values are intentionally kept separate from `DynWinRTValue`
//! (zero COM sidecar on `DynWinRTValue`). Bridging with WinRT crosses only for
//! managed `IUnknown` COM interface pointers with full apartment/thread checks.

use std::cell::RefCell;
use std::ffi::{CStr, c_void};
use std::mem::size_of;
use std::sync::{
    Arc, Condvar, Mutex, MutexGuard, Weak,
    atomic::{AtomicBool, AtomicIsize, Ordering},
};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use pyo3::exceptions::{PyOverflowError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::pybacked::PyBackedBytes;
use pyo3::types::{PyBytes, PySequence, PyString};
use windows::Win32::Foundation::{CO_E_NOTINITIALIZED, E_NOINTERFACE};
use windows::Win32::System::Com::{CoTaskMemFree, IMalloc};
use windows::core::{BSTR, GUID, HRESULT, HSTRING, IUnknown, Interface as _, PCWSTR};

use crate::com::{DynComType, map_com_error};
#[cfg(test)]
use crate::com_automation::value_has_com_interfaces_off_gil;
use crate::com_automation::{
    AudioFormatHolderInner, AudioFormatLease, DispatchParamsHolderInner, DispatchParamsLease,
    DynComAudioFormat, DynComDispatchParams, DynComExcepInfo, DynComFormatEtc, DynComPropVariant,
    DynComSafeArray, DynComStatStg, DynComStgMedium, DynComVariant, FormatEtcHolderInner,
    FormatEtcLease, NativeSend, PropVariantHolderInner, PropVariantLease, SafeArrayHolderInner,
    SafeArrayLease, VariantHolderInner, VariantLease, capture_safearray_context_slots_off_gil,
    capture_variant_context_slots_off_gil, drop_detached_if_attached,
    resolve_extracted_context_slots, run_detached_if_attached, variant_has_com_interfaces_off_gil,
};
use crate::com_borrowed::{
    ExtractionContext, OwnedContextSlot, clone_slots_on_owner_thread, ensure_slots_idle_off_gil,
};
use crate::com_input::{
    encode_pstr, encode_pwstr, parse_bool_strict, parse_char16, parse_f32_strict, parse_f64_strict,
    parse_guid, parse_handle, parse_i8, parse_i16, parse_i32, parse_i64, parse_isize, parse_u8,
    parse_u16, parse_u32, parse_u64, parse_usize, snapshot_bytes_like,
    snapshot_contiguous_1d_buffer,
};
use crate::com_raw::{PyRawComReference, RawComInvocationLease, map_raw_error};
use crate::com_resources::{
    AllocationInner, AllocationLease, DynComAllocation, DynComOwnedHandle, OwnedHandleGuard,
    OwnedHandleInner, OwnedHandleLease, PyOwnedHandleCleanup,
};
use crate::com_structs::{
    DynComNativeStruct, DynComNativeStructArray, DynComNativeUnion, NativeStructArrayInner,
    NativeStructArrayLease, NativeStructInner, NativeStructLease, NativeUnionInner,
    NativeUnionLease, parse_native_struct_descriptor,
};
use crate::diagnostics::{self, LiveGuard};
use crate::errors::map_com_hresult as map_windows_error;
use crate::runtime::{
    ApartmentCategory, DetachedValue, DynWinRTValue, SameThreadNative, WinGUID,
    current_apartment_category, current_managed_sta_epoch, detach_native,
    log_unsafe_native_owner_drop, total_managed_apartment_depth,
};

// ======================================================================
// Per-thread COM apartment tracking, foreign-drop queue & owner drain
// ======================================================================

pub(crate) enum ForeignDropPayload {
    ComObject {
        raw_unk: usize,
        imalloc_ptr: Option<usize>,
        context_slots: Vec<OwnedContextSlot>,
    },
    ContextSlot(OwnedContextSlot),
    StgMedium {
        value: NativeSend<dynwinrt::com::StgMediumValue>,
        context_slots: Vec<OwnedContextSlot>,
    },
    Variant {
        value: NativeSend<dynwinrt::com::VariantValue>,
        context_slots: Vec<OwnedContextSlot>,
    },
    SafeArray {
        value: NativeSend<dynwinrt::com::SafeArrayValue>,
        context_slots: Vec<OwnedContextSlot>,
    },
    DispatchParams {
        value: NativeSend<dynwinrt::com::DispatchParamsValue>,
        context_slots: Vec<OwnedContextSlot>,
    },
    ComBuffer {
        value: NativeSend<dynwinrt::com::ComBufferValue>,
        context_slots: Vec<OwnedContextSlot>,
    },
}

pub(crate) struct ForeignComDropEntry {
    pub(crate) owner: ComOwner,
    pub(crate) payload: ForeignDropPayload,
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
    pending_non_empty: AtomicBool,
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
            pending_non_empty: AtomicBool::new(false),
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
        // Never call COM Release / VariantClear / SafeArrayDestroy after the
        // owner thread's apartment has already torn down during TLS exit.
        for entry in queue.pending.drain(..) {
            std::mem::forget(entry.payload);
        }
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

pub(crate) fn enqueue_foreign_payload(
    queue: &Option<Arc<ForeignComDropQueue>>,
    owner: ComOwner,
    payload: ForeignDropPayload,
    tracked: bool,
) {
    if let Some(queue) = queue {
        let mut guard = queue
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.owner_alive {
            guard.pending.push(ForeignComDropEntry {
                owner,
                payload,
                tracked,
            });
            queue.pending_non_empty.store(true, Ordering::Release);
            queue.ready.notify_all();
            return;
        }
    }
    std::mem::forget(payload);
    log_unsafe_native_owner_drop();
}

pub(crate) fn enqueue_foreign_com_drop_with_slots(
    queue: &Option<Arc<ForeignComDropQueue>>,
    owner: ComOwner,
    raw_unk: *mut c_void,
    context_slots: Vec<OwnedContextSlot>,
    tracked: bool,
) {
    enqueue_foreign_drop_impl(queue, owner, raw_unk, None, context_slots, tracked);
}

pub(crate) fn enqueue_foreign_imalloc_drop(
    queue: &Option<Arc<ForeignComDropQueue>>,
    owner: ComOwner,
    raw_unk: *mut c_void,
    alloc_ptr: *mut c_void,
    tracked: bool,
) {
    enqueue_foreign_drop_impl(
        queue,
        owner,
        raw_unk,
        (!alloc_ptr.is_null()).then_some(alloc_ptr as usize),
        Vec::new(),
        tracked,
    );
}

fn enqueue_foreign_drop_impl(
    queue: &Option<Arc<ForeignComDropQueue>>,
    owner: ComOwner,
    raw_unk: *mut c_void,
    imalloc_ptr: Option<usize>,
    context_slots: Vec<OwnedContextSlot>,
    tracked: bool,
) {
    if raw_unk.is_null() {
        if !context_slots.is_empty() {
            std::mem::forget(context_slots);
            log_unsafe_native_owner_drop();
        }
        if tracked {
            decrement_tracked_handle(queue);
        }
        return;
    }
    enqueue_foreign_payload(
        queue,
        owner,
        ForeignDropPayload::ComObject {
            raw_unk: raw_unk as usize,
            imalloc_ptr,
            context_slots,
        },
        tracked,
    );
}

/// Drain COM objects dropped on foreign threads back onto this owning OS thread.
pub(crate) fn drain_foreign_com_drops(py: Option<Python<'_>>) -> usize {
    let has_pending = THREAD_COM_DROPS
        .try_with(|queue| queue.0.pending_non_empty.load(Ordering::Acquire))
        .unwrap_or(false);
    if !has_pending {
        return 0;
    }
    let Some(queue) = current_thread_foreign_drops() else {
        return 0;
    };
    let entries = {
        let mut guard = queue
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let drained = std::mem::take(&mut guard.pending);
        queue.pending_non_empty.store(false, Ordering::Release);
        drained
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
        if entry.owner == current {
            match entry.payload {
                ForeignDropPayload::ComObject {
                    raw_unk,
                    imalloc_ptr,
                    context_slots,
                } => {
                    if raw_unk == 0 {
                        if !context_slots.is_empty() {
                            match py {
                                Some(py) => detach_native(py, NativeSend(context_slots), drop),
                                None => drop(context_slots),
                            }
                        }
                        continue;
                    }
                    let unk = unsafe { IUnknown::from_raw(raw_unk as *mut c_void) };
                    let release_entry =
                        move |(unk, slots): (IUnknown, NativeSend<Vec<OwnedContextSlot>>)| {
                            if let Some(alloc_ptr) = imalloc_ptr
                                && let Ok(allocator) = unk.cast::<IMalloc>()
                            {
                                unsafe { allocator.Free(Some(alloc_ptr as *mut c_void)) };
                                drop(allocator);
                            }
                            drop(unk);
                            drop(slots);
                        };
                    match py {
                        Some(py) => {
                            detach_native(py, (unk, NativeSend(context_slots)), release_entry)
                        }
                        None => release_entry((unk, NativeSend(context_slots))),
                    }
                }
                ForeignDropPayload::ContextSlot(slot) => match py {
                    Some(py) => detach_native(py, slot, drop),
                    None => drop(slot),
                },
                ForeignDropPayload::StgMedium {
                    value,
                    context_slots,
                } => match py {
                    Some(py) => detach_native(py, NativeSend((value, context_slots)), drop),
                    None => drop((value, context_slots)),
                },
                ForeignDropPayload::Variant {
                    value,
                    context_slots,
                } => match py {
                    Some(py) => detach_native(py, NativeSend((value, context_slots)), drop),
                    None => drop((value, context_slots)),
                },
                ForeignDropPayload::SafeArray {
                    value,
                    context_slots,
                } => match py {
                    Some(py) => detach_native(py, NativeSend((value, context_slots)), drop),
                    None => drop((value, context_slots)),
                },
                ForeignDropPayload::DispatchParams {
                    value,
                    context_slots,
                } => match py {
                    Some(py) => detach_native(py, NativeSend((value, context_slots)), drop),
                    None => drop((value, context_slots)),
                },
                ForeignDropPayload::ComBuffer {
                    value,
                    context_slots,
                } => match py {
                    Some(py) => detach_native(py, NativeSend((value, context_slots)), drop),
                    None => drop((value, context_slots)),
                },
            }
        } else {
            std::mem::forget(entry.payload);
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

        // Preflight: fail closed before releasing if any value has an in-flight call or release.
        for weak in &batch {
            if let Some(inner) = weak.upgrade() {
                let busy = inner.lease.load(Ordering::Acquire) != 0
                    || inner
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .releasing;
                if busy {
                    let _ = COM_APARTMENT_OWNED.try_with(|list| {
                        if let Ok(mut entries) = list.try_borrow_mut() {
                            entries.extend(batch);
                        }
                    });
                    return Err(PyRuntimeError::new_err(
                        "Cannot close ComApartment while a native COM invocation or release is in flight on this thread",
                    ));
                }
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

impl AlignedBlock {
    pub(crate) const fn zeroed() -> Self {
        Self { _bytes: [0u8; 16] }
    }
}

/// Lifetime token gating borrowed native pointers (`PCWSTR`, `PCSTR`,
/// `REFGUID`, raw data pointers) passed into a synchronous COM sink callback.
///
/// The pointer is valid ONLY on `owner_thread` while `active` is true; an RAII
/// guard in `invoke_sink_callback` clears `active` before returning to the
/// native caller, preventing post-callback UAF and cross-thread races even
/// under free-threaded Python.
pub(crate) struct CallbackPointerScope {
    active: AtomicBool,
    owner_thread: ThreadId,
}

impl CallbackPointerScope {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            active: AtomicBool::new(true),
            owner_thread: thread::current().id(),
        })
    }

    pub(crate) fn invalidate(&self) {
        self.active.store(false, Ordering::Release);
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub(crate) fn verify_active(&self, operation: &str) -> PyResult<()> {
        if thread::current().id() != self.owner_thread {
            return Err(PyRuntimeError::new_err(format!(
                "{operation} cannot access a COM callback borrowed pointer from another thread"
            )));
        }
        if !self.is_active() {
            return Err(PyRuntimeError::new_err(format!(
                "{operation}: COM callback borrowed pointer is no longer valid after the callback has returned"
            )));
        }
        Ok(())
    }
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
    ImmutableBytes(PyBackedBytes),
    CoTaskMem(*mut c_void),
    CoTaskMemWideString(*mut c_void),
    OwnedHandle {
        address: usize,
        cleanup: PyOwnedHandleCleanup,
        owner_thread: Option<ThreadId>,
    },
    NativeStructRef {
        inner: Arc<NativeStructInner>,
        as_pointer: bool,
    },
    NativeStructArrayRef {
        inner: Arc<NativeStructArrayInner>,
        as_pointer: bool,
    },
    NativeUnionRef(Arc<NativeUnionInner>),
    OwnedHandleRef(Arc<OwnedHandleInner>),
    AllocationRef(Arc<AllocationInner>),
    VariantRef(Arc<VariantHolderInner>),
    SafeArrayRef(Arc<SafeArrayHolderInner>),
    PropVariantRef(Arc<PropVariantHolderInner>),
    DispatchParamsRef(Arc<DispatchParamsHolderInner>),
    FormatEtcRef(Arc<FormatEtcHolderInner>),
    StgMediumRef(Arc<ComValueInner>),
    AudioFormatRef(Arc<AudioFormatHolderInner>),
    CallbackBorrowedPointer(Arc<CallbackPointerScope>),
    RawMemory(Arc<dynwinrt::com::raw::RawAllocation>),
    RawCom(Arc<PyRawComReference>),
    DetachedCom(Arc<PyRawComReference>),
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
            Self::OwnedHandle {
                address,
                cleanup,
                owner_thread,
            } => {
                let addr = std::mem::replace(address, 0);
                if addr != 0 {
                    if let Some(owner) = *owner_thread
                        && owner != thread::current().id()
                    {
                        dynwinrt::diagnostics::stderr_ln!(
                            "dynwinrt.com: thread-affine owned handle ({}) in DynComValue was dropped on a different OS thread; native cleanup was skipped",
                            cleanup.as_str()
                        );
                        return;
                    }
                    // Best-effort native handle cleanup in Drop without panicking.
                    let _ = cleanup.cleanup_address(addr);
                }
            }
            Self::ImmutableBytes(_)
            | Self::NativeStructRef { .. }
            | Self::NativeStructArrayRef { .. }
            | Self::NativeUnionRef(_)
            | Self::OwnedHandleRef(_)
            | Self::AllocationRef(_)
            | Self::VariantRef(_)
            | Self::SafeArrayRef(_)
            | Self::PropVariantRef(_)
            | Self::DispatchParamsRef(_)
            | Self::FormatEtcRef(_)
            | Self::StgMediumRef(_)
            | Self::AudioFormatRef(_)
            | Self::CallbackBorrowedPointer(_)
            | Self::RawMemory(_)
            | Self::RawCom(_)
            | Self::DetachedCom(_) => {}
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

/// Raw COM interface pointer passed synchronously on the same OS thread across
/// `detach_native` while an invocation pin keeps the underlying object alive.
pub(crate) struct RawComPtr(pub(crate) *mut c_void);

// Safety: only passed synchronously on the same OS thread through detach_native.
unsafe impl SameThreadNative for RawComPtr {}

struct RawPtrList(Vec<usize>);

// Safety: pure pointer addresses passed synchronously on the same OS thread.
unsafe impl SameThreadNative for RawPtrList {}

/// Wrapper around `dynwinrt::com::Value` stored behind an `Arc` inside
/// `ComValueState` so callers can clone an `Arc` handle under the mutex without
/// invoking COM `AddRef`/`Release`, then clone or invoke the underlying value
/// on the owning apartment thread outside the mutex and off the Python GIL.
pub(crate) struct ComValueHolder(pub(crate) dynwinrt::com::Value);

// Safety: every access to apartment-bound COM interfaces verifies `ComOwner`
// against the current OS thread and apartment; wrong-thread `Drop` enqueues
// back to `ForeignComDropQueue` or quarantines safely.
unsafe impl Send for ComValueHolder {}
unsafe impl Sync for ComValueHolder {}

impl std::ops::Deref for ComValueHolder {
    type Target = dynwinrt::com::Value;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Native COM argument pinned for detached invocation without cloning any COM
/// `IUnknown` pointers under an internal `Mutex` or the Python GIL.
pub(crate) enum PinnedComArg {
    Owned(dynwinrt::com::Value),
    Shared(Arc<ComValueHolder>),
}

/// Drops a list of `ComInvocationPin`s off the Python GIL so even if a pin holds
/// the last `Arc<ComValueInner>`, `IUnknown::Release()` never runs while attached.
pub(crate) struct DetachedPinList(pub(crate) Vec<ComInvocationPin>);

// Safety: holds only Arc<ComValueInner> and pure native lease handles; never touches Python objects.
unsafe impl SameThreadNative for DetachedPinList {}

impl DetachedPinList {
    pub(crate) fn release(self) {
        drop(self.0);
    }
}

struct DetachedReleasePayload {
    value: Option<Arc<ComValueHolder>>,
    storage: Option<OwnedComStorage>,
    context_slots: Vec<OwnedContextSlot>,
}

// Safety: DetachedReleasePayload holds only pure native COM/WinRT values and
// owned Rust heap memory, never any Python `'py` handle.
unsafe impl SameThreadNative for DetachedReleasePayload {}

enum Lifecycle {
    Live {
        _value: LiveGuard,
        _reference: Option<LiveGuard>,
    },
    Released,
}

impl Lifecycle {
    fn live(kind: ComValueKind) -> Self {
        Self::Live {
            _value: LiveGuard::new(&diagnostics::COM_VALUES),
            _reference: (kind == ComValueKind::ComObject)
                .then(|| LiveGuard::new(&diagnostics::COM_REFERENCES)),
        }
    }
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
    OwnedHandle,
    DataPointer,
    CallbackPointer,
    Bstr,
    HString,
    Pwstr,
    Pstr,
    ScratchBuffer,
    Buffer,
    CoTaskMemPointer,
    CoTaskMemWideString,
    AllocationPointer,
    NativeStruct,
    NativeStructPointer,
    NativeStructArray,
    NativeStructArrayPointer,
    NativeUnion,
    Variant,
    SafeArray,
    PropVariant,
    DispatchParams,
    ExcepInfo,
    StatStg,
    FormatEtc,
    StgMedium,
    AudioFormat,
    ComObject,
}

struct ComValueState {
    lifecycle: Lifecycle,
    value: Option<Arc<ComValueHolder>>,
    storage: Option<OwnedComStorage>,
    context_slots: Vec<OwnedContextSlot>,
    kind: ComValueKind,
    tracked: bool,
    releasing: bool,
}

impl ComValueState {
    fn value_ref(&self) -> Option<&dynwinrt::com::Value> {
        self.value.as_deref().map(|holder| &holder.0)
    }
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
        let mut context_slots = std::mem::take(&mut state.context_slots);
        if matches!(state.lifecycle, Lifecycle::Live { .. })
            && let Some(owner) = self.owner
        {
            // A medium input only holds an Arc. Its backing owner handles foreign drops.
            if matches!(state.storage, Some(OwnedComStorage::StgMediumRef(_))) {
                drop(state.storage.take());
                if was_tracked {
                    decrement_tracked_handle(&self.foreign_drops);
                }
                return;
            }
            if owner == ComOwner::current() {
                let value = state.value.take();
                let (native_storage, attached_storage) = match state.storage.take() {
                    Some(s @ OwnedComStorage::ImmutableBytes(_)) => (None, Some(s)),
                    other => (other, None),
                };
                if value.is_some() || native_storage.is_some() || !context_slots.is_empty() {
                    drop_detached_if_attached(DetachedReleasePayload {
                        value,
                        storage: native_storage,
                        context_slots,
                    });
                }
                drop(attached_storage);
                if was_tracked {
                    decrement_tracked_handle(&self.foreign_drops);
                }
                return;
            }
            if thread::current().id() != owner.thread
                && let Some(arc) = state.value.take()
            {
                match Arc::try_unwrap(arc) {
                    Ok(ComValueHolder(dynwinrt::com::Value::WinRt(
                        dynwinrt::WinRTValue::Object(unk),
                    ))) => {
                        enqueue_foreign_com_drop_with_slots(
                            &self.foreign_drops,
                            owner,
                            unk.into_unknown().into_raw(),
                            context_slots,
                            was_tracked,
                        );
                        return;
                    }
                    Ok(ComValueHolder(dynwinrt::com::Value::Buffer(buf)))
                        if buf.has_com_values()
                            && !context_slots.iter().any(|slot| slot.subsystem.is_some()) =>
                    {
                        if let Ok(com_values) = buf.into_com_values() {
                            let mut raw_ptrs = Vec::new();
                            for item in com_values {
                                if let dynwinrt::WinRTValue::Object(unk) = item {
                                    raw_ptrs.push(unk.into_unknown().into_raw());
                                }
                            }
                            if raw_ptrs.is_empty() {
                                if !context_slots.is_empty() {
                                    std::mem::forget(context_slots);
                                    log_unsafe_native_owner_drop();
                                }
                                if was_tracked {
                                    decrement_tracked_handle(&self.foreign_drops);
                                }
                            } else {
                                // Track every queued interface in the barrier so
                                // apartment teardown waits for all of them.
                                for _ in 1..raw_ptrs.len() {
                                    if was_tracked {
                                        increment_tracked_handle(&self.foreign_drops);
                                    }
                                }
                                for raw_ptr in raw_ptrs {
                                    let slots = std::mem::take(&mut context_slots);
                                    enqueue_foreign_com_drop_with_slots(
                                        &self.foreign_drops,
                                        owner,
                                        raw_ptr,
                                        slots,
                                        was_tracked,
                                    );
                                }
                            }
                            return;
                        }
                        std::mem::forget(context_slots);
                        log_unsafe_native_owner_drop();
                        if was_tracked {
                            decrement_tracked_handle(&self.foreign_drops);
                        }
                        return;
                    }
                    Ok(ComValueHolder(dynwinrt::com::Value::StgMedium(sm))) => {
                        enqueue_foreign_payload(
                            &self.foreign_drops,
                            owner,
                            ForeignDropPayload::StgMedium {
                                value: NativeSend(sm),
                                context_slots,
                            },
                            was_tracked,
                        );
                        return;
                    }
                    Ok(ComValueHolder(dynwinrt::com::Value::Variant(v))) => {
                        enqueue_foreign_payload(
                            &self.foreign_drops,
                            owner,
                            ForeignDropPayload::Variant {
                                value: NativeSend(v),
                                context_slots,
                            },
                            was_tracked,
                        );
                        return;
                    }
                    Ok(ComValueHolder(dynwinrt::com::Value::SafeArray(sa))) => {
                        enqueue_foreign_payload(
                            &self.foreign_drops,
                            owner,
                            ForeignDropPayload::SafeArray {
                                value: NativeSend(sa),
                                context_slots,
                            },
                            was_tracked,
                        );
                        return;
                    }
                    Ok(ComValueHolder(dynwinrt::com::Value::DispatchParams(dp))) => {
                        enqueue_foreign_payload(
                            &self.foreign_drops,
                            owner,
                            ForeignDropPayload::DispatchParams {
                                value: NativeSend(dp),
                                context_slots,
                            },
                            was_tracked,
                        );
                        return;
                    }
                    Ok(ComValueHolder(dynwinrt::com::Value::Buffer(buf))) => {
                        enqueue_foreign_payload(
                            &self.foreign_drops,
                            owner,
                            ForeignDropPayload::ComBuffer {
                                value: NativeSend(buf),
                                context_slots,
                            },
                            was_tracked,
                        );
                        return;
                    }
                    Ok(other) => {
                        std::mem::forget((other, context_slots));
                    }
                    Err(shared) => {
                        std::mem::forget((shared, context_slots));
                    }
                }
            } else {
                std::mem::forget(context_slots);
            }
            // Never call IUnknown::Release() on a torn-down or mismatched apartment.
            std::mem::forget(state.value.take());
            log_unsafe_native_owner_drop();
            if was_tracked {
                decrement_tracked_handle(&self.foreign_drops);
            }
        } else {
            // Non-apartment-bound live values (e.g. PropVariant, scalar Variant/SafeArray,
            // CoTaskMem, OwnedHandle) also run native cleanup detached from the Python GIL,
            // while keeping Python-backed ImmutableBytes attached to Python.
            let value = state.value.take();
            let (native_storage, attached_storage) = match state.storage.take() {
                Some(s @ OwnedComStorage::ImmutableBytes(_)) => (None, Some(s)),
                other => (other, None),
            };
            if value.is_some() || native_storage.is_some() || !context_slots.is_empty() {
                drop_detached_if_attached(DetachedReleasePayload {
                    value,
                    storage: native_storage,
                    context_slots,
                });
            }
            drop(attached_storage);
            if was_tracked {
                decrement_tracked_handle(&self.foreign_drops);
            }
        }
    }
}

// Safety: Every access to an apartment-bound COM value verifies ComOwner
// against the current thread and apartment; wrong-thread Drop enqueues COM
// interfaces back to their owning thread's drop queue or quarantines safely.
unsafe impl Send for ComValueInner {}
unsafe impl Sync for ComValueInner {}

#[allow(dead_code)] // Fields are held solely for their RAII Drop lease release.
pub(crate) enum ExternalLease {
    None,
    NativeStruct(NativeStructLease),
    NativeStructArray(NativeStructArrayLease),
    NativeUnion(NativeUnionLease),
    OwnedHandle(OwnedHandleLease),
    Allocation(AllocationLease),
    Variant(VariantLease),
    SafeArray(SafeArrayLease),
    PropVariant(PropVariantLease),
    DispatchParams(DispatchParamsLease),
    FormatEtc(FormatEtcLease),
    StgMedium(Box<ComInvocationPin>),
    AudioFormat(AudioFormatLease),
    RawMemory(dynwinrt::com::raw::RawInvocationLease),
    RawCom(RawComInvocationLease),
}

/// RAII pin held for the duration of a detached native COM call so concurrent
/// `.release()` calls or conflicting mutable buffer/struct borrows fail closed
/// while native code is executing.
pub(crate) struct ComInvocationPin {
    inner: Arc<ComValueInner>,
    exclusive: bool,
    _external: ExternalLease,
}

// Safety: holds only Arc<ComValueInner> and pure native lease handles; never touches Python objects.
unsafe impl SameThreadNative for ComInvocationPin {}

impl Drop for ComInvocationPin {
    fn drop(&mut self) {
        if self.exclusive {
            self.inner.lease.store(0, Ordering::Release);
        } else {
            self.inner.lease.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

fn check_owned_handle_thread(owner_thread: Option<ThreadId>, op: &str) -> PyResult<()> {
    if let Some(owner) = owner_thread
        && owner != thread::current().id()
    {
        return Err(PyRuntimeError::new_err(format!(
            "{op} must run on the OS thread that owns this thread-affine owned handle"
        )));
    }
    Ok(())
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
        if !matches!(state.lifecycle, Lifecycle::Live { .. }) {
            return Err(released_com_error());
        }
        self.verify_owner(operation)?;
        Ok(state)
    }

    fn acquire_shared_lease(
        self: &Arc<Self>,
        external: ExternalLease,
    ) -> PyResult<ComInvocationPin> {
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
                        _external: external,
                    });
                }
                Err(observed) => current = observed,
            }
        }
    }

    fn acquire_exclusive_lease(
        self: &Arc<Self>,
        external: ExternalLease,
    ) -> PyResult<ComInvocationPin> {
        match self
            .lease
            .compare_exchange(0, -1, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => Ok(ComInvocationPin {
                inner: Arc::clone(self),
                exclusive: true,
                _external: external,
            }),
            Err(_) => Err(PyRuntimeError::new_err(
                "Cannot borrow writable DynComValue buffer concurrently or alias it twice in the same COM invocation",
            )),
        }
    }

    pub(crate) fn pin_com_receiver_with_context(
        self: &Arc<Self>,
        operation: &str,
    ) -> PyResult<(*mut c_void, ComInvocationPin, OwnedContextSlot)> {
        let state = self.lock_live_state(operation)?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComValue is currently being released",
            ));
        }
        let raw_ptr = match state.value.as_deref().map(|holder| &holder.0) {
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Object(unk)))
                if !unk.as_raw().is_null() =>
            {
                unk.as_raw()
            }
            _ => {
                return Err(PyTypeError::new_err(format!(
                    "{operation} requires a live COM object DynComValue"
                )));
            }
        };
        let slot = state.context_slots.first().ok_or_else(|| {
            PyRuntimeError::new_err(format!(
                "{operation} requires an apartment-bound COM identity context"
            ))
        })?;
        let slot = if let Some(verified_owner) = self.owner {
            slot.clone_verified_on_owner_thread(verified_owner, operation)?
        } else {
            slot.clone_on_owner_thread(operation)?
        };
        let pin = self.acquire_shared_lease(ExternalLease::None)?;
        drop(state);
        Ok((raw_ptr, pin, slot))
    }

    pub(crate) fn pin_argument_with_mode(
        self: &Arc<Self>,
        operation: &str,
        exclusive_hint: bool,
    ) -> PyResult<(PinnedComArg, ComInvocationPin, Vec<OwnedContextSlot>)> {
        let state = self.lock_live_state(operation)?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComValue is currently being released",
            ));
        }
        match state.storage.as_ref() {
            Some(OwnedComStorage::NativeStructRef {
                inner,
                as_pointer: true,
            }) => {
                let (ptr, lease) = inner.acquire_exclusive_pointer()?;
                let pin = self.acquire_exclusive_lease(ExternalLease::NativeStruct(lease))?;
                return Ok((
                    PinnedComArg::Owned(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                        ptr,
                    ))),
                    pin,
                    Vec::new(),
                ));
            }
            Some(OwnedComStorage::NativeStructRef {
                inner,
                as_pointer: false,
            }) => {
                let (val, lease) = if exclusive_hint {
                    inner.acquire_exclusive_lease()?
                } else {
                    inner.acquire_shared_lease()?
                };
                let pin = if exclusive_hint {
                    self.acquire_exclusive_lease(ExternalLease::NativeStruct(lease))?
                } else {
                    self.acquire_shared_lease(ExternalLease::NativeStruct(lease))?
                };
                return Ok((
                    PinnedComArg::Owned(dynwinrt::com::Value::NativeStruct(val)),
                    pin,
                    Vec::new(),
                ));
            }
            Some(OwnedComStorage::NativeStructArrayRef {
                inner,
                as_pointer: true,
            }) => {
                let (ptr, lease) = inner.acquire_exclusive_pointer()?;
                let pin = self.acquire_exclusive_lease(ExternalLease::NativeStructArray(lease))?;
                return Ok((
                    PinnedComArg::Owned(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                        ptr,
                    ))),
                    pin,
                    Vec::new(),
                ));
            }
            Some(OwnedComStorage::NativeStructArrayRef {
                inner,
                as_pointer: false,
            }) => {
                let (buf, lease) = inner.acquire_shared_input()?;
                let pin = self.acquire_shared_lease(ExternalLease::NativeStructArray(lease))?;
                return Ok((
                    PinnedComArg::Owned(dynwinrt::com::Value::Buffer(buf)),
                    pin,
                    Vec::new(),
                ));
            }
            Some(OwnedComStorage::NativeUnionRef(inner)) => {
                let (val, lease) = inner.acquire_lease(exclusive_hint)?;
                let pin = if exclusive_hint {
                    self.acquire_exclusive_lease(ExternalLease::NativeUnion(lease))?
                } else {
                    self.acquire_shared_lease(ExternalLease::NativeUnion(lease))?
                };
                return Ok((
                    PinnedComArg::Owned(dynwinrt::com::Value::NativeUnion(val)),
                    pin,
                    Vec::new(),
                ));
            }
            Some(OwnedComStorage::OwnedHandleRef(inner)) => {
                let (addr, lease) = inner.pin_handle()?;
                let pin = self.acquire_shared_lease(ExternalLease::OwnedHandle(lease))?;
                return Ok((
                    PinnedComArg::Owned(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                        std::ptr::with_exposed_provenance_mut(addr),
                    ))),
                    pin,
                    Vec::new(),
                ));
            }
            Some(OwnedComStorage::AllocationRef(inner)) => {
                let (ptr, lease) = inner.acquire_exclusive_pointer()?;
                let pin = self.acquire_exclusive_lease(ExternalLease::Allocation(lease))?;
                return Ok((
                    PinnedComArg::Owned(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                        ptr,
                    ))),
                    pin,
                    Vec::new(),
                ));
            }
            Some(OwnedComStorage::VariantRef(inner)) => {
                let (val, lease, slots) = inner.acquire_dispatch(operation)?;
                let pin = self.acquire_shared_lease(ExternalLease::Variant(lease))?;
                return Ok((
                    PinnedComArg::Owned(dynwinrt::com::Value::Variant(val)),
                    pin,
                    slots,
                ));
            }
            Some(OwnedComStorage::SafeArrayRef(inner)) => {
                let (val, lease, slots) = inner.acquire_dispatch(operation)?;
                let pin = self.acquire_shared_lease(ExternalLease::SafeArray(lease))?;
                return Ok((
                    PinnedComArg::Owned(dynwinrt::com::Value::SafeArray(val)),
                    pin,
                    slots,
                ));
            }
            Some(OwnedComStorage::PropVariantRef(inner)) => {
                let (val, lease) = inner.acquire_shared()?;
                let pin = self.acquire_shared_lease(ExternalLease::PropVariant(lease))?;
                return Ok((
                    PinnedComArg::Owned(dynwinrt::com::Value::PropVariant(val)),
                    pin,
                    Vec::new(),
                ));
            }
            Some(OwnedComStorage::DispatchParamsRef(inner)) => {
                let (val, lease, slots) = inner.acquire_dispatch(operation)?;
                let pin = self.acquire_shared_lease(ExternalLease::DispatchParams(lease))?;
                return Ok((
                    PinnedComArg::Owned(dynwinrt::com::Value::DispatchParams(val)),
                    pin,
                    slots,
                ));
            }
            Some(OwnedComStorage::FormatEtcRef(inner)) => {
                let (val, lease) = inner.acquire_shared()?;
                let pin = self.acquire_shared_lease(ExternalLease::FormatEtc(lease))?;
                return Ok((
                    PinnedComArg::Owned(dynwinrt::com::Value::FormatEtc(val)),
                    pin,
                    Vec::new(),
                ));
            }
            Some(OwnedComStorage::StgMediumRef(inner)) => {
                let (arg, lease, slots) =
                    inner.pin_argument_with_mode(operation, exclusive_hint)?;
                let external = ExternalLease::StgMedium(Box::new(lease));
                let pin = if exclusive_hint {
                    self.acquire_exclusive_lease(external)?
                } else {
                    self.acquire_shared_lease(external)?
                };
                return Ok((arg, pin, slots));
            }
            Some(OwnedComStorage::AudioFormatRef(inner)) => {
                let (val, lease) = inner.acquire_shared()?;
                let pin = self.acquire_shared_lease(ExternalLease::AudioFormat(lease))?;
                return Ok((
                    PinnedComArg::Owned(dynwinrt::com::Value::AudioFormat(val)),
                    pin,
                    Vec::new(),
                ));
            }
            Some(OwnedComStorage::ImmutableBytes(_)) => {
                let value = Arc::clone(state.value.as_ref().ok_or_else(released_com_error)?);
                let pin = self.acquire_shared_lease(ExternalLease::None)?;
                return Ok((PinnedComArg::Shared(value), pin, Vec::new()));
            }
            Some(OwnedComStorage::ScratchBuffer { .. }) if state.kind == ComValueKind::Buffer => {
                // Immutable snapshotted input buffer (from_input_buffer): safe to share read-only.
                let value = Arc::clone(state.value.as_ref().ok_or_else(released_com_error)?);
                let pin = self.acquire_shared_lease(ExternalLease::None)?;
                return Ok((PinnedComArg::Shared(value), pin, Vec::new()));
            }
            Some(OwnedComStorage::OwnedHandle { owner_thread, .. }) => {
                check_owned_handle_thread(*owner_thread, operation)?;
                let value = Arc::clone(state.value.as_ref().ok_or_else(released_com_error)?);
                let pin = self.acquire_exclusive_lease(ExternalLease::None)?;
                return Ok((PinnedComArg::Shared(value), pin, Vec::new()));
            }
            Some(OwnedComStorage::CallbackBorrowedPointer(scope)) => {
                scope.verify_active(operation)?;
                let value = Arc::clone(state.value.as_ref().ok_or_else(released_com_error)?);
                let pin = self.acquire_shared_lease(ExternalLease::None)?;
                return Ok((PinnedComArg::Shared(value), pin, Vec::new()));
            }
            Some(OwnedComStorage::RawMemory(allocation)) => {
                let lease = allocation
                    .acquire_invocation_lease()
                    .map_err(map_raw_error)?;
                let value = Arc::clone(state.value.as_ref().ok_or_else(released_com_error)?);
                let pin = self.acquire_shared_lease(ExternalLease::RawMemory(lease))?;
                return Ok((PinnedComArg::Shared(value), pin, Vec::new()));
            }
            Some(OwnedComStorage::RawCom(reference) | OwnedComStorage::DetachedCom(reference)) => {
                let lease = reference.acquire_invocation_lease()?;
                let value = Arc::clone(state.value.as_ref().ok_or_else(released_com_error)?);
                let pin = self.acquire_shared_lease(ExternalLease::RawCom(lease))?;
                return Ok((PinnedComArg::Shared(value), pin, Vec::new()));
            }
            Some(_) => {
                // Every mutable OwnedComStorage exposes a raw pointer into Rust-owned
                // backing storage; require an exclusive lease to prevent aliasing and
                // concurrent reads while detached native code executes.
                let value = Arc::clone(state.value.as_ref().ok_or_else(released_com_error)?);
                let pin = self.acquire_exclusive_lease(ExternalLease::None)?;
                return Ok((PinnedComArg::Shared(value), pin, Vec::new()));
            }
            None => {}
        }
        let value = Arc::clone(state.value.as_ref().ok_or_else(released_com_error)?);
        let slots = clone_slots_on_owner_thread(&state.context_slots, operation)?;
        let pin = if exclusive_hint
            && matches!(
                value.0,
                dynwinrt::com::Value::Buffer(_) | dynwinrt::com::Value::StgMedium(_)
            ) {
            self.acquire_exclusive_lease(ExternalLease::None)?
        } else {
            self.acquire_shared_lease(ExternalLease::None)?
        };
        Ok((PinnedComArg::Shared(value), pin, slots))
    }

    pub(crate) fn pin_callback_output(
        self: &Arc<Self>,
        operation: &str,
    ) -> PyResult<(PinnedComArg, ComInvocationPin)> {
        let (arg, pin, slots) = {
            let state = self.lock_live_state(operation)?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue is currently being released",
                ));
            }
            match state.storage.as_ref() {
                None => {
                    let value = Arc::clone(state.value.as_ref().ok_or_else(released_com_error)?);
                    let slots = clone_slots_on_owner_thread(&state.context_slots, operation)?;
                    let pin = self.acquire_shared_lease(ExternalLease::None)?;
                    (PinnedComArg::Shared(value), pin, slots)
                }
                Some(OwnedComStorage::NativeStructRef {
                    inner,
                    as_pointer: false,
                }) => {
                    let (val, lease) = inner.acquire_shared_lease()?;
                    let pin = self.acquire_shared_lease(ExternalLease::NativeStruct(lease))?;
                    (
                        PinnedComArg::Owned(dynwinrt::com::Value::NativeStruct(val)),
                        pin,
                        Vec::new(),
                    )
                }
                Some(OwnedComStorage::VariantRef(inner)) => {
                    let (val, lease, slots) = inner.acquire_dispatch(operation)?;
                    let pin = self.acquire_shared_lease(ExternalLease::Variant(lease))?;
                    (
                        PinnedComArg::Owned(dynwinrt::com::Value::Variant(val)),
                        pin,
                        slots,
                    )
                }
                Some(OwnedComStorage::OwnedHandleRef(_) | OwnedComStorage::OwnedHandle { .. }) => {
                    return Err(PyTypeError::new_err(format!(
                        "{operation}: cannot return an owned Win32 handle (DynComOwnedHandle / OwnedHandle) \
                         as a generic COM sink pointer/handle output because COM sink outputs do not transfer \
                         Win32 handle ownership; return a borrowed numeric handle via DynComValue.from_handle() instead"
                    )));
                }
                Some(OwnedComStorage::CallbackBorrowedPointer(_)) => {
                    return Err(PyTypeError::new_err(format!(
                        "{operation}: cannot return a callback-borrowed pointer directly as a COM sink output \
                         because its native storage expires when the callback returns; copy its value or construct \
                         an explicit numeric handle via DynComValue.from_handle() instead"
                    )));
                }
                Some(OwnedComStorage::ImmutableBytes(_)) if state.kind == ComValueKind::Buffer => {
                    let value = Arc::clone(state.value.as_ref().ok_or_else(released_com_error)?);
                    let pin = self.acquire_shared_lease(ExternalLease::None)?;
                    (PinnedComArg::Shared(value), pin, Vec::new())
                }
                Some(OwnedComStorage::ScratchBuffer { .. })
                    if state.kind == ComValueKind::Buffer =>
                {
                    let value = Arc::clone(state.value.as_ref().ok_or_else(released_com_error)?);
                    let pin = self.acquire_shared_lease(ExternalLease::None)?;
                    (PinnedComArg::Shared(value), pin, Vec::new())
                }
                Some(_) => {
                    return Err(PyTypeError::new_err(format!(
                        "{operation}: cannot return {:?} DynComValue backed by temporary local storage as a COM sink output; \
                         return an owned BSTR, HSTRING, GUID, NativeStruct, Variant, Buffer, COM interface, or numeric pointer/handle",
                        state.kind
                    )));
                }
            }
        };
        if !slots.is_empty() {
            if slots.iter().any(|slot| slot.subsystem.is_some()) {
                drop_detached_if_attached(NativeSend((arg, slots, pin)));
                return Err(PyValueError::new_err(format!(
                    "{operation}: cannot transfer a subsystem-dependent COM reference to a callback output"
                )));
            }
            let idle_res = crate::com_borrowed::ensure_slots_idle_py(&slots);
            drop_detached_if_attached(NativeSend(slots));
            idle_res?;
        }
        Ok((arg, pin))
    }

    pub(crate) fn read_callback_wide_string(&self) -> PyResult<Option<String>> {
        const OP: &str = "copy_callback_wide_string()";
        let state = self.lock_live_state(OP)?;
        if self.lease.load(Ordering::Acquire) < 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot read wide string while a native COM invocation is in flight",
            ));
        }
        match (state.kind, state.storage.as_ref(), state.value_ref()) {
            (
                ComValueKind::CallbackPointer,
                Some(OwnedComStorage::CallbackBorrowedPointer(scope)),
                Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr))),
            ) => {
                scope.verify_active(OP)?;
                if ptr.is_null() {
                    Ok(None)
                } else {
                    unsafe { PCWSTR(ptr.cast()).to_string() }
                        .map(Some)
                        .map_err(|_| {
                            PyValueError::new_err("COM callback wide string is not valid UTF-16")
                        })
                }
            }
            (
                ComValueKind::Null,
                None,
                Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null)),
            ) => Ok(None),
            (ComValueKind::Pwstr, Some(OwnedComStorage::WideString { ptr, len }), _) => {
                if ptr.is_null() {
                    return Ok(None);
                }
                let words = unsafe { std::slice::from_raw_parts(*ptr, *len) };
                let end = words.iter().position(|&c| c == 0).unwrap_or(words.len());
                String::from_utf16(&words[..end]).map(Some).map_err(|_| {
                    PyValueError::new_err("COM callback wide string is not valid UTF-16")
                })
            }
            (
                ComValueKind::Pwstr,
                None,
                Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr))),
            ) if ptr.is_null() => Ok(None),
            _ => Err(PyTypeError::new_err(format!(
                "{OP} requires an active COM callback pointer, PWSTR, or null DynComValue, not {:?}",
                state.kind
            ))),
        }
    }

    pub(crate) fn read_callback_ansi_string(&self) -> PyResult<Option<String>> {
        const OP: &str = "copy_callback_ansi_string()";
        let state = self.lock_live_state(OP)?;
        if self.lease.load(Ordering::Acquire) < 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot read ANSI string while a native COM invocation is in flight",
            ));
        }
        match (state.kind, state.storage.as_ref(), state.value_ref()) {
            (
                ComValueKind::CallbackPointer,
                Some(OwnedComStorage::CallbackBorrowedPointer(scope)),
                Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr))),
            ) => {
                scope.verify_active(OP)?;
                if ptr.is_null() {
                    Ok(None)
                } else {
                    Ok(Some(
                        unsafe { CStr::from_ptr(ptr.cast()) }
                            .to_string_lossy()
                            .into_owned(),
                    ))
                }
            }
            (
                ComValueKind::Null,
                None,
                Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null)),
            ) => Ok(None),
            (ComValueKind::Pstr, Some(OwnedComStorage::AnsiString { ptr, len }), _) => {
                if ptr.is_null() {
                    return Ok(None);
                }
                let bytes = unsafe { std::slice::from_raw_parts(*ptr, *len) };
                let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                Ok(Some(String::from_utf8_lossy(&bytes[..end]).into_owned()))
            }
            (
                ComValueKind::Pstr,
                None,
                Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr))),
            ) if ptr.is_null() => Ok(None),
            _ => Err(PyTypeError::new_err(format!(
                "{OP} requires an active COM callback pointer, PSTR, or null DynComValue, not {:?}",
                state.kind
            ))),
        }
    }

    pub(crate) fn read_callback_guid(&self) -> PyResult<WinGUID> {
        const OP: &str = "copy_callback_guid()";
        let state = self.lock_live_state(OP)?;
        if self.lease.load(Ordering::Acquire) < 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot read GUID while a native COM invocation is in flight",
            ));
        }
        match (state.kind, state.storage.as_ref(), state.value_ref()) {
            (
                ComValueKind::CallbackPointer,
                Some(OwnedComStorage::CallbackBorrowedPointer(scope)),
                Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr))),
            ) => {
                scope.verify_active(OP)?;
                if ptr.is_null() {
                    Err(PyValueError::new_err("COM callback GUID pointer is null"))
                } else {
                    let guid = unsafe { ptr.cast::<GUID>().read_unaligned() };
                    Ok(WinGUID(guid))
                }
            }
            (
                ComValueKind::Null,
                None,
                Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null)),
            ) => Err(PyValueError::new_err("COM callback GUID pointer is null")),
            (ComValueKind::RefGuid, Some(OwnedComStorage::Guid(ptr)), _) => {
                if ptr.is_null() {
                    Err(PyValueError::new_err("COM callback GUID pointer is null"))
                } else {
                    Ok(WinGUID(unsafe { **ptr }))
                }
            }
            (
                ComValueKind::RefGuid,
                None,
                Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr))),
            ) if ptr.is_null() => Err(PyValueError::new_err("COM callback GUID pointer is null")),
            _ => Err(PyTypeError::new_err(format!(
                "{OP} requires an active COM callback pointer or REFGUID DynComValue, not {:?}",
                state.kind
            ))),
        }
    }

    #[cfg(test)]
    pub(crate) fn pin_argument(
        self: &Arc<Self>,
        operation: &str,
    ) -> PyResult<(PinnedComArg, ComInvocationPin)> {
        let (arg, pin, _slots) = self.pin_argument_with_mode(operation, false)?;
        Ok((arg, pin))
    }

    pub(crate) fn release_detached(&self, py: Python<'_>) -> PyResult<()> {
        // Owned Win32 handles use fallible, retryable cleanup: retain the handle
        // and provenance if native cleanup fails so the caller can retry.
        let owned_handle_task = {
            let mut state = self.lock_state()?;
            if matches!(state.lifecycle, Lifecycle::Released) {
                return Ok(());
            }
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue.release() is already in progress on another thread",
                ));
            }
            self.verify_owner("DynComValue.release()")?;
            if self.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot release DynComValue while a native COM invocation is in flight",
                ));
            }
            if let Some(OwnedComStorage::OwnedHandle {
                address,
                cleanup,
                owner_thread,
            }) = state.storage.as_ref()
            {
                check_owned_handle_thread(*owner_thread, "DynComValue.release()")?;
                let addr = *address;
                let cleanup = *cleanup;
                state.releasing = true;
                Some((addr, cleanup))
            } else {
                None
            }
        };

        if let Some((addr, cleanup)) = owned_handle_task {
            let res = if addr == 0 {
                Ok(())
            } else {
                detach_native(py, (), move |_| cleanup.cleanup_address(addr))
            };
            let mut state = self.lock_state()?;
            state.releasing = false;
            return match res {
                Ok(()) => {
                    if let Some(OwnedComStorage::OwnedHandle { address, .. }) =
                        state.storage.as_mut()
                    {
                        *address = 0;
                    }
                    state.lifecycle = Lifecycle::Released;
                    state.kind = ComValueKind::Null;
                    state.value = None;
                    state.storage = None;
                    Ok(())
                }
                Err(err) => Err(map_windows_error(err)),
            };
        }

        let (payload, attached_storage, was_tracked) = {
            let mut state = self.lock_state()?;
            if matches!(state.lifecycle, Lifecycle::Released) {
                return Ok(());
            }
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue.release() is already in progress on another thread",
                ));
            }
            self.verify_owner("DynComValue.release()")?;
            if self.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot release DynComValue while a native COM invocation is in flight",
                ));
            }
            state.releasing = true;
            state.lifecycle = Lifecycle::Released;
            state.kind = ComValueKind::Null;
            let was_tracked = std::mem::replace(&mut state.tracked, false);
            let value = state.value.take();
            let raw_storage = state.storage.take();
            let context_slots = std::mem::take(&mut state.context_slots);
            // Drop Python-backed immutable bytes while attached to Python so
            // PyBackedBytes never decrefs from inside a detached native call.
            let (native_storage, attached_storage) = match raw_storage {
                Some(s @ OwnedComStorage::ImmutableBytes(_)) => (None, Some(s)),
                other => (other, None),
            };
            (
                DetachedReleasePayload {
                    value,
                    storage: native_storage,
                    context_slots,
                },
                attached_storage,
                was_tracked,
            )
        };
        struct ResetReleasing<'a>(&'a Mutex<ComValueState>);
        impl Drop for ResetReleasing<'_> {
            fn drop(&mut self) {
                let mut state = self
                    .0
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.releasing = false;
            }
        }
        let _reset = ResetReleasing(&self.state);
        if payload.value.is_some() || payload.storage.is_some() || !payload.context_slots.is_empty()
        {
            detach_native(py, payload, drop);
        }
        drop(attached_storage);
        drop(_reset);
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
    Com(Option<IUnknown>, Option<OwnedContextSlot>),
    CoTaskMem(Option<OwnedComStorage>),
    CoTaskMemWideString(Option<OwnedComStorage>),
    OwnedHandle(Option<OwnedHandleGuard>),
    Plain(dynwinrt::com::Value, bool, Option<OwnedContextSlot>),
}

impl AdoptedInvokeOutput {
    fn adopt(
        quad: (
            dynwinrt::com::Value,
            dynwinrt::com::PointerOutputKind,
            bool,
            Option<OwnedContextSlot>,
        ),
        contract: PyOutputContract,
    ) -> Self {
        match quad {
            (
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)),
                dynwinrt::com::PointerOutputKind::Bstr,
                _,
                _,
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
                _,
                slot,
            ) => {
                if ptr.is_null() {
                    Self::Com(None, slot)
                } else {
                    Self::Com(Some(unsafe { IUnknown::from_raw(ptr) }), slot)
                }
            }
            (
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)),
                dynwinrt::com::PointerOutputKind::CoTaskMem,
                _,
                _,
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
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)),
                dynwinrt::com::PointerOutputKind::OwnedHandle(cleanup),
                _,
                _,
            ) => {
                if ptr.is_null() {
                    Self::OwnedHandle(None)
                } else {
                    Self::OwnedHandle(Some(OwnedHandleGuard::new(ptr as usize, cleanup.into())))
                }
            }
            (value, _, has_com, slot) => Self::Plain(value, has_com, slot),
        }
    }

    fn into_output_value(
        self,
        subsystem: Option<&Arc<dynwinrt::win32::subsystem::SubsystemRetention>>,
    ) -> PyResult<DynComValue> {
        match self {
            Self::Com(Some(object), slot) if subsystem.is_some() => {
                let object =
                    dynwinrt::ComObject::new(object).with_subsystem_retention(subsystem.cloned());
                match slot {
                    Some(slot) => DynComValue::from_com_object_with_slot(object, slot),
                    None => DynComValue::from_com_object(object),
                }
            }
            Self::Plain(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Object(object)),
                _,
                slot,
            ) if subsystem.is_some() => {
                let object = object.with_subsystem_retention(subsystem.cloned());
                match slot {
                    Some(slot) => DynComValue::from_com_object_with_slot(object, slot),
                    None => DynComValue::from_com_object(object),
                }
            }
            Self::Plain(value, true, None)
                if subsystem.is_some()
                    || matches!(
                        &value,
                        dynwinrt::com::Value::Variant(_)
                            | dynwinrt::com::Value::SafeArray(_)
                            | dynwinrt::com::Value::Buffer(_)
                    ) =>
            {
                // Native containers hold bare interface pointers. Capture their identities
                // while the call is still pinned, before publishing any alias to Python.
                let (value, captured) =
                    run_detached_if_attached(NativeSend(value), |NativeSend(value)| {
                        let owner = ComOwner::current();
                        let captured = match &value {
                            dynwinrt::com::Value::Variant(v) => {
                                capture_variant_context_slots_off_gil(v, owner)
                                    .map(|slots| (ComValueKind::Variant, slots))
                            }
                            dynwinrt::com::Value::SafeArray(sa) => {
                                capture_safearray_context_slots_off_gil(sa, owner)
                                    .map(|slots| (ComValueKind::SafeArray, slots))
                            }
                            dynwinrt::com::Value::Buffer(buf) if buf.has_com_values() => {
                                buf.clone().into_com_values().ok().map(|values| {
                                    let slots = values
                                        .iter()
                                        .filter_map(|v| match v {
                                            dynwinrt::WinRTValue::Object(obj) => Some(
                                                OwnedContextSlot::for_object_off_gil(obj, owner),
                                            ),
                                            _ => None,
                                        })
                                        .collect();
                                    (ComValueKind::Buffer, slots)
                                })
                            }
                            dynwinrt::com::Value::Buffer(buf) if buf.has_variants() => {
                                buf.clone().into_variants().ok().and_then(|values| {
                                    let mut slots = Vec::new();
                                    for v in values {
                                        slots.extend(capture_variant_context_slots_off_gil(
                                            &v, owner,
                                        )?);
                                    }
                                    Some((ComValueKind::Buffer, slots))
                                })
                            }
                            _ => None,
                        };
                        NativeSend((value, captured))
                    })
                    .0;
                let Some((kind, mut slots)) = captured else {
                    drop_detached_if_attached(NativeSend(value));
                    return Err(PyValueError::new_err(
                        "Cannot verify COM output container provenance",
                    ));
                };
                for slot in &mut slots {
                    slot.subsystem = subsystem.cloned();
                }
                DynComValue::new_apartment_bound_with_slots(value, kind, slots)
            }
            other => other.into_dyn_com_value(),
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
            Self::Com(None, slot) => {
                if let Some(slot) = slot {
                    drop_detached_if_attached(slot);
                }
                Ok(DynComValue::new_scalar(
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
                    ComValueKind::Null,
                ))
            }
            Self::Com(Some(object), Some(slot)) => {
                DynComValue::from_com_object_with_slot(object, slot)
            }
            Self::Com(Some(object), None) => DynComValue::from_com_object(object),
            Self::CoTaskMem(None) | Self::CoTaskMemWideString(None) | Self::OwnedHandle(None) => {
                Ok(DynComValue::new_scalar(
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
                    ComValueKind::Null,
                ))
            }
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
            Self::OwnedHandle(Some(guard)) => {
                let Some((address, cleanup, owner_thread)) = guard.take() else {
                    return Ok(DynComValue::new_scalar(
                        dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
                        ComValueKind::Null,
                    ));
                };
                Ok(DynComValue::new_with_storage(
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                        std::ptr::with_exposed_provenance_mut(address),
                    )),
                    OwnedComStorage::OwnedHandle {
                        address,
                        cleanup,
                        owner_thread,
                    },
                    ComValueKind::OwnedHandle,
                ))
            }
            Self::Plain(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Object(object)),
                _,
                Some(slot),
            ) => DynComValue::from_com_object_with_slot(object, slot),
            Self::Plain(value, has_com, slot) => {
                if let Some(slot) = slot {
                    drop_detached_if_attached(slot);
                }
                DynComValue::from_plain_value(value, has_com)
            }
        }
    }
}

// ======================================================================
// DynComValue PyO3 class
// ======================================================================

#[pyclass(frozen, module = "dynwinrt.com.abi")]
pub struct DynComValue {
    pub(crate) inner: Arc<ComValueInner>,
}

#[cfg(feature = "test-hooks")]
#[pyfunction]
pub(crate) fn _test_callee_array(kind: &str, status: i32, mode: &str) -> PyResult<DynComValue> {
    let (object, _) = dynwinrt::com::callee_fixture::create(kind, status, mode)
        .map_err(|error| PyValueError::new_err(error.to_string()))?;
    DynComValue::from_com_object(object)
}

#[cfg(feature = "test-hooks")]
#[pyfunction]
pub(crate) fn _test_wbem_enumerator(status: i32, fetched: u32) -> PyResult<DynComValue> {
    DynComValue::from_com_object(dynwinrt::com::wbem_fixture::create(status, fetched).0)
}

impl DynComValue {
    pub(crate) fn new_scalar(value: dynwinrt::com::Value, kind: ComValueKind) -> Self {
        Self {
            inner: Arc::new(ComValueInner {
                state: Mutex::new(ComValueState {
                    lifecycle: Lifecycle::live(kind),
                    value: Some(Arc::new(ComValueHolder(value))),
                    storage: None,
                    context_slots: Vec::new(),
                    kind,
                    tracked: false,
                    releasing: false,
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
                    lifecycle: Lifecycle::live(kind),
                    value: Some(Arc::new(ComValueHolder(value))),
                    storage: Some(storage),
                    context_slots: Vec::new(),
                    kind,
                    tracked: false,
                    releasing: false,
                }),
                owner: None,
                foreign_drops: None,
                lease: AtomicIsize::new(0),
            }),
        }
    }

    pub(crate) fn new_apartment_bound_with_slots(
        value: dynwinrt::com::Value,
        kind: ComValueKind,
        context_slots: Vec<OwnedContextSlot>,
    ) -> PyResult<Self> {
        Self::new_apartment_bound_with_storage(value, kind, context_slots, None)
    }

    fn new_apartment_bound_with_storage(
        value: dynwinrt::com::Value,
        kind: ComValueKind,
        context_slots: Vec<OwnedContextSlot>,
        storage: Option<OwnedComStorage>,
    ) -> PyResult<Self> {
        let owner = match ComOwner::require_initialized() {
            Ok(owner) => owner,
            Err(err) => {
                drop_detached_if_attached(NativeSend((value, context_slots)));
                return Err(err);
            }
        };
        let inner = Arc::new(ComValueInner {
            state: Mutex::new(ComValueState {
                lifecycle: Lifecycle::live(kind),
                value: Some(Arc::new(ComValueHolder(value))),
                storage,
                context_slots,
                kind,
                tracked: false,
                releasing: false,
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

    fn new_apartment_bound(value: dynwinrt::com::Value, kind: ComValueKind) -> PyResult<Self> {
        Self::new_apartment_bound_with_slots(value, kind, Vec::new())
    }

    pub(crate) fn from_com_object(object: impl Into<dynwinrt::ComObject>) -> PyResult<Self> {
        let object: dynwinrt::ComObject = object.into();
        let owner = match ComOwner::require_initialized() {
            Ok(owner) => owner,
            Err(err) => {
                drop_detached_if_attached(object);
                return Err(err);
            }
        };
        let (object, slot) = run_detached_if_attached(
            NativeSend((object, owner)),
            |NativeSend((object, owner))| {
                let slot = OwnedContextSlot::for_object_off_gil(&object, owner);
                NativeSend((object, slot))
            },
        )
        .0;
        Self::from_com_object_with_slot(object, slot)
    }

    pub(crate) fn from_com_object_with_slot(
        object: impl Into<dynwinrt::ComObject>,
        mut slot: OwnedContextSlot,
    ) -> PyResult<Self> {
        let object = object.into();
        if let Some(retention) = object.subsystem_retention() {
            slot.subsystem = Some(retention);
            slot.factory_origin = object.factory_origin();
        }
        let object = object.with_subsystem_lease(slot.subsystem.clone(), slot.factory_origin);
        Self::new_apartment_bound_with_slots(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Object(object)),
            ComValueKind::ComObject,
            vec![slot],
        )
    }

    pub(crate) fn from_com_winrt_value(value: dynwinrt::WinRTValue) -> PyResult<Self> {
        match value {
            dynwinrt::WinRTValue::Object(object) => Self::from_com_object(object),
            dynwinrt::WinRTValue::Null => Ok(Self::new_scalar(
                dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
                ComValueKind::Null,
            )),
            other => Self::from_plain_value(dynwinrt::com::Value::WinRt(other), false),
        }
    }

    /// Adopt every raw native output into RAII guards before performing any
    /// fallible conversion so an early conversion error never leaks later slots
    /// and drops any remaining native resources off-GIL.
    pub(crate) fn from_invoke_outputs_detached(
        py: Python<'_>,
        results: Vec<(
            dynwinrt::com::Value,
            dynwinrt::com::PointerOutputKind,
            bool,
            Option<OwnedContextSlot>,
        )>,
        contracts: &[PyOutputContract],
        subsystem: Option<&Arc<dynwinrt::win32::subsystem::SubsystemRetention>>,
    ) -> PyResult<Vec<Self>> {
        let adopted: Vec<AdoptedInvokeOutput> = results
            .into_iter()
            .enumerate()
            .map(|(index, quad)| {
                let contract = contracts.get(index).copied().unwrap_or_default();
                AdoptedInvokeOutput::adopt(quad, contract)
            })
            .collect();
        let mut out = Vec::with_capacity(adopted.len());
        let mut iter = adopted.into_iter();
        while let Some(item) = iter.next() {
            let result = item.into_output_value(subsystem);
            match result {
                Ok(val) => out.push(val),
                Err(err) => {
                    let rest: Vec<AdoptedInvokeOutput> = iter.collect();
                    if !rest.is_empty() {
                        detach_native(py, NativeSend(rest), drop);
                    }
                    for existing in out {
                        let _ = existing.inner.release_detached(py);
                    }
                    return Err(err);
                }
            }
        }
        Ok(out)
    }

    #[cfg(test)]
    pub(crate) fn from_invoke_outputs(
        results: Vec<(dynwinrt::com::Value, dynwinrt::com::PointerOutputKind)>,
        contracts: &[PyOutputContract],
    ) -> PyResult<Vec<Self>> {
        let with_flags: Vec<_> = results
            .into_iter()
            .map(|(v, k)| {
                let has_com = value_has_com_interfaces_off_gil(&v);
                (v, k, has_com, None)
            })
            .collect();
        let adopted: Vec<AdoptedInvokeOutput> = with_flags
            .into_iter()
            .enumerate()
            .map(|(index, quad)| {
                let contract = contracts.get(index).copied().unwrap_or_default();
                AdoptedInvokeOutput::adopt(quad, contract)
            })
            .collect();
        adopted
            .into_iter()
            .map(AdoptedInvokeOutput::into_dyn_com_value)
            .collect()
    }

    pub(crate) fn from_plain_value(value: dynwinrt::com::Value, has_com: bool) -> PyResult<Self> {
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
            dynwinrt::com::Value::NativeStruct(s) => Ok(Self::new_scalar(
                dynwinrt::com::Value::NativeStruct(s),
                ComValueKind::NativeStruct,
            )),
            dynwinrt::com::Value::NativeUnion(u) => Ok(Self::new_scalar(
                dynwinrt::com::Value::NativeUnion(u),
                ComValueKind::NativeUnion,
            )),
            dynwinrt::com::Value::Variant(v) => {
                let wrapped = dynwinrt::com::Value::Variant(v);
                if has_com {
                    Self::new_apartment_bound(wrapped, ComValueKind::Variant)
                } else {
                    Ok(Self::new_scalar(wrapped, ComValueKind::Variant))
                }
            }
            dynwinrt::com::Value::SafeArray(sa) => {
                let wrapped = dynwinrt::com::Value::SafeArray(sa);
                if has_com {
                    Self::new_apartment_bound(wrapped, ComValueKind::SafeArray)
                } else {
                    Ok(Self::new_scalar(wrapped, ComValueKind::SafeArray))
                }
            }
            dynwinrt::com::Value::PropVariant(pv) => Ok(Self::new_scalar(
                dynwinrt::com::Value::PropVariant(pv),
                ComValueKind::PropVariant,
            )),
            dynwinrt::com::Value::DispatchParams(dp) => {
                let wrapped = dynwinrt::com::Value::DispatchParams(dp);
                if has_com {
                    Self::new_apartment_bound(wrapped, ComValueKind::DispatchParams)
                } else {
                    Ok(Self::new_scalar(wrapped, ComValueKind::DispatchParams))
                }
            }
            dynwinrt::com::Value::ExcepInfo(ex) => Ok(Self::new_scalar(
                dynwinrt::com::Value::ExcepInfo(ex),
                ComValueKind::ExcepInfo,
            )),
            dynwinrt::com::Value::StatStg(st) => Ok(Self::new_scalar(
                dynwinrt::com::Value::StatStg(st),
                ComValueKind::StatStg,
            )),
            dynwinrt::com::Value::FormatEtc(fe) => Ok(Self::new_scalar(
                dynwinrt::com::Value::FormatEtc(fe),
                ComValueKind::FormatEtc,
            )),
            dynwinrt::com::Value::StgMedium(sm) => {
                let agile = sm.is_agile();
                let value = dynwinrt::com::Value::StgMedium(sm);
                if agile {
                    Ok(Self::new_scalar(value, ComValueKind::StgMedium))
                } else {
                    Self::new_apartment_bound(value, ComValueKind::StgMedium)
                }
            }
            dynwinrt::com::Value::AudioFormat(af) => Ok(Self::new_scalar(
                dynwinrt::com::Value::AudioFormat(af),
                ComValueKind::AudioFormat,
            )),
            dynwinrt::com::Value::Buffer(buf) => {
                let wrapped = dynwinrt::com::Value::Buffer(buf);
                if has_com {
                    Self::new_apartment_bound(wrapped, ComValueKind::Buffer)
                } else {
                    Ok(Self::new_scalar(wrapped, ComValueKind::Buffer))
                }
            }
            other => Ok(Self::new_scalar(other, ComValueKind::DataPointer)),
        }
    }

    pub(crate) fn from_callback_input(
        value: dynwinrt::com::Value,
        has_com: bool,
        callback_scope: &Arc<CallbackPointerScope>,
    ) -> PyResult<Self> {
        match value {
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)) => {
                Ok(Self::new_with_storage(
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(ptr)),
                    OwnedComStorage::CallbackBorrowedPointer(Arc::clone(callback_scope)),
                    ComValueKind::CallbackPointer,
                ))
            }
            other => Self::from_plain_value(other, has_com),
        }
    }

    pub(crate) fn null_value_internal() -> Self {
        Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
            ComValueKind::Null,
        )
    }

    pub(crate) fn from_raw_memory_pointer(
        address: usize,
        allocation: Arc<dynwinrt::com::raw::RawAllocation>,
    ) -> Self {
        Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                std::ptr::with_exposed_provenance_mut::<c_void>(address),
            )),
            OwnedComStorage::RawMemory(allocation),
            ComValueKind::DataPointer,
        )
    }

    pub(crate) fn from_raw_com_pointer(
        address: usize,
        reference: Arc<PyRawComReference>,
        detached: bool,
    ) -> Self {
        let storage = if detached {
            OwnedComStorage::DetachedCom(reference)
        } else {
            OwnedComStorage::RawCom(reference)
        };
        Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                std::ptr::with_exposed_provenance_mut::<c_void>(address),
            )),
            storage,
            ComValueKind::DataPointer,
        )
    }

    pub(crate) fn from_external_raw_pointer(address: usize) -> Self {
        Self::new_scalar(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                std::ptr::with_exposed_provenance_mut::<c_void>(address),
            )),
            ComValueKind::DataPointer,
        )
    }

    pub(crate) fn from_raw_native_struct(value: dynwinrt::com::NativeStructValue) -> Self {
        Self::new_scalar(
            dynwinrt::com::Value::NativeStruct(value),
            ComValueKind::NativeStruct,
        )
    }

    pub(crate) fn from_raw_native_union(value: dynwinrt::com::NativeUnionValue) -> Self {
        Self::new_scalar(
            dynwinrt::com::Value::NativeUnion(value),
            ComValueKind::NativeUnion,
        )
    }

    pub(crate) fn read_raw_struct_bytes(
        &self,
        expected_layout: &Arc<dynwinrt::com::NativeStructLayout>,
    ) -> PyResult<Vec<u8>> {
        let state = self
            .inner
            .lock_live_state("DynComRawStructLayout.read_value_bytes()")?;
        if self.inner.lease.load(Ordering::Acquire) < 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot read raw struct bytes while an exclusive native COM invocation is in flight",
            ));
        }
        match state.value_ref() {
            Some(dynwinrt::com::Value::NativeStruct(value)) => {
                if value.layout() != expected_layout {
                    return Err(PyValueError::new_err(format!(
                        "Raw struct value identity mismatch: expected `{}`",
                        expected_layout.name()
                    )));
                }
                Ok(value.bytes().to_vec())
            }
            _ => Err(PyTypeError::new_err(
                "Raw struct value does not contain native struct storage",
            )),
        }
    }

    pub(crate) fn read_raw_union_bytes(
        &self,
        expected_layout: &Arc<dynwinrt::com::NativeUnionLayout>,
    ) -> PyResult<Vec<u8>> {
        let state = self
            .inner
            .lock_live_state("DynComRawUnionLayout.read_value_bytes()")?;
        if self.inner.lease.load(Ordering::Acquire) < 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot read raw union bytes while an exclusive native COM invocation is in flight",
            ));
        }
        match state.value_ref() {
            Some(dynwinrt::com::Value::NativeUnion(value)) => {
                if value.layout() != expected_layout {
                    return Err(PyValueError::new_err(format!(
                        "Raw union value identity mismatch: expected `{}`",
                        expected_layout.name()
                    )));
                }
                Ok(value.bytes().to_vec())
            }
            _ => Err(PyTypeError::new_err(
                "Raw union value does not contain native union storage",
            )),
        }
    }

    #[cfg(test)]
    pub(crate) fn release_for_test(&self, py: Python<'_>) -> PyResult<()> {
        self.inner.release_detached(py)
    }

    pub(crate) fn pin_receiver_with_context(
        &self,
        operation: &str,
    ) -> PyResult<(*mut c_void, ComInvocationPin, OwnedContextSlot)> {
        self.inner.pin_com_receiver_with_context(operation)
    }

    pub(crate) fn pin_callback_output(
        &self,
        operation: &str,
    ) -> PyResult<(PinnedComArg, ComInvocationPin)> {
        self.inner.pin_callback_output(operation)
    }

    pub(crate) fn read_callback_wide_string(&self) -> PyResult<Option<String>> {
        self.inner.read_callback_wide_string()
    }

    pub(crate) fn read_callback_ansi_string(&self) -> PyResult<Option<String>> {
        self.inner.read_callback_ansi_string()
    }

    pub(crate) fn read_callback_guid(&self) -> PyResult<WinGUID> {
        self.inner.read_callback_guid()
    }

    pub(crate) fn callback_bstr(&self) -> PyResult<Option<String>> {
        let state = self.inner.lock_live_state("copy_callback_bstr()")?;
        match state.value_ref() {
            Some(dynwinrt::com::Value::Bstr(bstr)) => Ok(bstr.as_deref().map(str::to_owned)),
            Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null)) => Ok(None),
            _ => Err(PyTypeError::new_err(format!(
                "copy_callback_bstr() requires a BSTR DynComValue, not {:?}",
                state.kind
            ))),
        }
    }

    pub(crate) fn pin_argument_with_mode(
        &self,
        operation: &str,
        exclusive_hint: bool,
    ) -> PyResult<(PinnedComArg, ComInvocationPin, Vec<OwnedContextSlot>)> {
        self.inner.pin_argument_with_mode(operation, exclusive_hint)
    }

    #[cfg(test)]
    pub(crate) fn pin_argument(
        &self,
        operation: &str,
    ) -> PyResult<(PinnedComArg, ComInvocationPin)> {
        self.inner.pin_argument(operation)
    }

    pub(crate) fn to_winrt_value_impl(&self, py: Python<'_>) -> PyResult<Py<DynWinRTValue>> {
        let (raw_obj, pin, slot) =
            self.pin_receiver_with_context("DynComValue.to_winrt_value()")?;
        let (detached, slot) =
            detach_native(py, (RawComPtr(raw_obj), pin, slot), |(ptr, pin, slot)| {
                let res = (|| {
                    let borrowed =
                        unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                            dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                windows::Win32::Foundation::E_POINTER,
                            ))
                        })?;
                    slot.ensure_tracked_idle_off_gil(borrowed)?;
                    let object = dynwinrt::ComObject::new(borrowed.clone())
                        .with_subsystem_lease(slot.subsystem.clone(), slot.factory_origin);
                    let detached = DetachedValue::resolve(dynwinrt::WinRTValue::Object(object))?;
                    Ok::<NativeSend<(DetachedValue, OwnedContextSlot)>, dynwinrt::Error>(
                        NativeSend((detached, slot)),
                    )
                })();
                drop(pin);
                res
            })
            .map_err(map_com_error)?
            .0;
        crate::runtime::tracked_detached_value_with_com_context(
            py,
            detached,
            crate::com_borrowed::RetainedComContextSlot::new(slot),
        )
    }

    fn cast_impl(&self, py: Python<'_>, iid: &Bound<'_, PyAny>, operation: &str) -> PyResult<Self> {
        drain_foreign_com_drops(Some(py));
        let target_iid = parse_guid(iid, "iid")?;
        let (raw_obj, pin, slot) = self.pin_receiver_with_context(operation)?;
        let (queried, slot) = detach_native(
            py,
            (RawComPtr(raw_obj), pin, slot),
            move |(ptr, pin, slot)| {
                let res = (|| {
                    let object =
                        unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                            dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                windows::Win32::Foundation::E_POINTER,
                            ))
                        })?;
                    slot.ensure_tracked_idle_off_gil(object)?;
                    let queried = dynwinrt::com::query_interface(object, &target_iid)?;
                    Ok::<NativeSend<(dynwinrt::ComObject, OwnedContextSlot)>, dynwinrt::Error>(
                        NativeSend((queried, slot)),
                    )
                })();
                drop(pin);
                res
            },
        )
        .map_err(map_com_error)?
        .0;
        Self::from_com_object_with_slot(queried, slot)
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
    fn from_winrt_value(py: Python<'_>, value: &Bound<'_, DynWinRTValue>) -> PyResult<Self> {
        let (unk, slot) = value
            .get()
            .extract_com_iunknown_with_context(py, "DynComValue.from_winrt_value()")?;
        match slot {
            Some(slot) => Self::from_com_object_with_slot(unk, slot),
            None => Self::from_com_object(unk),
        }
    }

    // -- Native structs, unions, owned handles, allocations & counted buffers --

    #[staticmethod]
    fn from_native_struct(value: &DynComNativeStruct) -> Self {
        Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
            OwnedComStorage::NativeStructRef {
                inner: Arc::clone(&value.inner),
                as_pointer: false,
            },
            ComValueKind::NativeStruct,
        )
    }

    #[staticmethod]
    fn from_native_struct_pointer(value: &DynComNativeStruct) -> Self {
        Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
            OwnedComStorage::NativeStructRef {
                inner: Arc::clone(&value.inner),
                as_pointer: true,
            },
            ComValueKind::NativeStructPointer,
        )
    }

    #[staticmethod]
    fn from_native_struct_array(value: &DynComNativeStructArray) -> Self {
        Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
            OwnedComStorage::NativeStructArrayRef {
                inner: Arc::clone(&value.inner),
                as_pointer: false,
            },
            ComValueKind::NativeStructArray,
        )
    }

    #[staticmethod]
    fn from_native_struct_array_pointer(value: &DynComNativeStructArray) -> Self {
        Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
            OwnedComStorage::NativeStructArrayRef {
                inner: Arc::clone(&value.inner),
                as_pointer: true,
            },
            ComValueKind::NativeStructArrayPointer,
        )
    }

    #[staticmethod]
    fn from_native_union(value: &DynComNativeUnion) -> Self {
        Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
            OwnedComStorage::NativeUnionRef(Arc::clone(&value.inner)),
            ComValueKind::NativeUnion,
        )
    }

    #[staticmethod]
    fn from_owned_handle(value: &DynComOwnedHandle) -> Self {
        Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
            OwnedComStorage::OwnedHandleRef(Arc::clone(&value.inner)),
            ComValueKind::Handle,
        )
    }

    #[staticmethod]
    fn from_allocation(value: &DynComAllocation) -> Self {
        Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
            OwnedComStorage::AllocationRef(Arc::clone(&value.inner)),
            ComValueKind::AllocationPointer,
        )
    }

    #[staticmethod]
    fn null_buffer() -> Self {
        Self::new_scalar(
            dynwinrt::com::Value::Buffer(dynwinrt::com::ComBufferValue::null()),
            ComValueKind::Buffer,
        )
    }

    /// Build a counted input buffer from Python `bytes` (zero-copy immutable
    /// backing when `element_size == 1`) or any contiguous 1D buffer (`bytearray`,
    /// `memoryview`, `array.array`, etc. — snapshotted inside a free-threaded
    /// critical section into 16-byte-aligned Rust storage BEFORE `py.detach()`).
    #[staticmethod]
    #[pyo3(signature = (data, *, element_size=None))]
    fn from_input_buffer(
        data: &Bound<'_, PyAny>,
        element_size: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let explicit_elem_size = element_size
            .map(|v| parse_usize(v, "element_size"))
            .transpose()?;
        if let Some(0) = explicit_elem_size {
            return Err(PyValueError::new_err(
                "from_input_buffer() element_size must be non-zero",
            ));
        }

        // Fast zero-copy path for exact immutable `bytes` when raw bytes (element_size == 1).
        if explicit_elem_size.unwrap_or(1) == 1
            && let Ok(bytes) = data.cast_exact::<PyBytes>()
        {
            let byte_len = bytes.as_bytes().len();
            if byte_len > i32::MAX as usize {
                return Err(PyOverflowError::new_err(
                    "from_input_buffer() length exceeds maximum supported buffer size",
                ));
            }
            let backed = PyBackedBytes::from(bytes.to_owned());
            let ptr = backed.as_ref().as_ptr().cast_mut();
            let buf =
                unsafe { dynwinrt::com::ComBufferValue::borrowed(ptr, byte_len, 1, true, false) }
                    .map_err(map_com_error)?;
            return Ok(Self::new_with_storage(
                dynwinrt::com::Value::Buffer(buf),
                OwnedComStorage::ImmutableBytes(backed),
                ComValueKind::Buffer,
            ));
        }

        let (bytes, inferred_itemsize) =
            snapshot_contiguous_1d_buffer(data, "from_input_buffer()")?;
        let elem_size = explicit_elem_size.unwrap_or(inferred_itemsize);
        let raw_bytes = explicit_elem_size.is_none() && elem_size == 1;
        let byte_len = bytes.len();
        if byte_len > i32::MAX as usize {
            return Err(PyOverflowError::new_err(
                "from_input_buffer() length exceeds maximum supported buffer size",
            ));
        }
        if !byte_len.is_multiple_of(elem_size) {
            return Err(PyValueError::new_err(format!(
                "from_input_buffer() byte length {byte_len} is not a multiple of element_size {elem_size}"
            )));
        }
        let block_len = byte_len.div_ceil(size_of::<AlignedBlock>()).max(1);
        let blocks = vec![AlignedBlock::zeroed(); block_len].into_boxed_slice();
        let ptr = Box::into_raw(blocks).cast::<AlignedBlock>();
        if byte_len > 0 {
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), byte_len);
            }
        }
        let buf = match unsafe {
            dynwinrt::com::ComBufferValue::borrowed(
                ptr.cast::<u8>(),
                byte_len,
                elem_size,
                raw_bytes,
                false,
            )
        } {
            Ok(buf) => buf,
            Err(err) => {
                let slice = std::ptr::slice_from_raw_parts_mut(ptr, block_len);
                drop(unsafe { Box::from_raw(slice) });
                return Err(map_com_error(err));
            }
        };
        Ok(Self::new_with_storage(
            dynwinrt::com::Value::Buffer(buf),
            OwnedComStorage::ScratchBuffer {
                ptr,
                block_len,
                byte_len,
            },
            ComValueKind::Buffer,
        ))
    }

    #[staticmethod]
    fn from_caller_output_buffer(
        element_type: &DynComType,
        count: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let native_type = element_type.require_param_type("from_caller_output_buffer()")?;
        let count = parse_usize(count, "count")?;
        let buf = dynwinrt::com::ComBufferValue::caller_output(&native_type, count)
            .map_err(map_com_error)?;
        Ok(Self::new_scalar(
            dynwinrt::com::Value::Buffer(buf),
            ComValueKind::Buffer,
        ))
    }

    #[staticmethod]
    fn from_enumerator_output_buffer(
        element_type: &DynComType,
        count: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let native_type = element_type.require_param_type("from_enumerator_output_buffer()")?;
        let count = parse_usize(count, "count")?;
        let buf = dynwinrt::com::ComBufferValue::enumerator_output(&native_type, count)
            .map_err(map_com_error)?;
        Ok(Self::new_scalar(
            dynwinrt::com::Value::Buffer(buf),
            ComValueKind::Buffer,
        ))
    }

    #[staticmethod]
    fn from_wide_string_array(values: Option<Vec<String>>) -> PyResult<Self> {
        let buf = match values {
            None => dynwinrt::com::ComBufferValue::null_string_array(
                dynwinrt::com::StringEncoding::Utf16,
            ),
            Some(items) => dynwinrt::com::ComBufferValue::string_array(
                items,
                dynwinrt::com::StringEncoding::Utf16,
            )
            .map_err(map_com_error)?,
        };
        Ok(Self::new_scalar(
            dynwinrt::com::Value::Buffer(buf),
            ComValueKind::Buffer,
        ))
    }

    #[staticmethod]
    fn from_ansi_string_array(values: Option<Vec<String>>) -> PyResult<Self> {
        let buf = match values {
            None => dynwinrt::com::ComBufferValue::null_string_array(
                dynwinrt::com::StringEncoding::Ansi,
            ),
            Some(items) => dynwinrt::com::ComBufferValue::string_array(
                items,
                dynwinrt::com::StringEncoding::Ansi,
            )
            .map_err(map_com_error)?,
        };
        Ok(Self::new_scalar(
            dynwinrt::com::Value::Buffer(buf),
            ComValueKind::Buffer,
        ))
    }

    #[staticmethod]
    fn from_interface_array(
        py: Python<'_>,
        iid: &Bound<'_, PyAny>,
        values: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let guid = parse_guid(iid, "iid")?;
        let seq = values.cast::<PySequence>().map_err(|_| {
            PyTypeError::new_err("from_interface_array() values must be a sequence of DynComValue")
        })?;
        let len = seq.len()?;
        let mut raw_ptrs = Vec::with_capacity(len);
        let mut pins = Vec::with_capacity(len);
        let mut slots = Vec::with_capacity(len);
        let gather_res: PyResult<()> = (|| {
            for index in 0..len {
                let item = seq.get_item(index)?;
                let com_val = item.cast::<DynComValue>().map_err(|_| {
                    PyTypeError::new_err(format!(
                        "from_interface_array() element {index} must be a DynComValue"
                    ))
                })?;
                let (raw_unk, pin, slot) = com_val
                    .get()
                    .pin_receiver_with_context("from_interface_array()")?;
                raw_ptrs.push(raw_unk as usize);
                pins.push(pin);
                slots.push(slot);
            }
            Ok(())
        })();
        if let Err(err) = gather_res {
            if !pins.is_empty() || !slots.is_empty() {
                detach_native(
                    py,
                    (DetachedPinList(pins), NativeSend(slots)),
                    |(pins, slots)| {
                        drop(slots);
                        pins.release();
                    },
                );
            }
            return Err(err);
        }
        // Perform COM AddRef / QueryInterface, idle checks, and pin drops off-GIL.
        let (value, slots) = detach_native(
            py,
            (
                RawPtrList(raw_ptrs),
                DetachedPinList(pins),
                NativeSend(slots),
            ),
            move |(ptrs, pins, NativeSend(slots))| {
                let res = (|| {
                    ensure_slots_idle_off_gil(&slots)?;
                    let mut unks = Vec::with_capacity(ptrs.0.len());
                    for addr in ptrs.0 {
                        let raw = addr as *mut c_void;
                        let borrowed =
                            unsafe { IUnknown::from_raw_borrowed(&raw) }.ok_or_else(|| {
                                dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                    windows::Win32::Foundation::E_POINTER,
                                ))
                            })?;
                        unks.push(borrowed.clone());
                    }
                    let buf = dynwinrt::com::ComBufferValue::interface_array(guid, unks)
                        .map(dynwinrt::com::Value::Buffer)?;
                    Ok(NativeSend((buf, slots)))
                })();
                pins.release();
                res
            },
        )
        .map_err(map_com_error)?
        .0;
        Self::new_apartment_bound_with_slots(value, ComValueKind::Buffer, slots)
    }

    #[staticmethod]
    fn from_bstr_array(values: Vec<String>) -> Self {
        let buf = dynwinrt::com::ComBufferValue::bstr_array(values);
        Self::new_scalar(dynwinrt::com::Value::Buffer(buf), ComValueKind::Buffer)
    }

    // -- Automation & OLE value wrappers --

    #[staticmethod]
    fn from_variant(value: &DynComVariant) -> PyResult<Self> {
        value
            .inner
            .ensure_context_idle("DynComValue.from_variant()")?;
        Ok(Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
            OwnedComStorage::VariantRef(Arc::clone(&value.inner)),
            ComValueKind::Variant,
        ))
    }

    #[staticmethod]
    fn from_safe_array(value: &DynComSafeArray) -> PyResult<Self> {
        value
            .inner
            .ensure_context_idle("DynComValue.from_safe_array()")?;
        Ok(Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
            OwnedComStorage::SafeArrayRef(Arc::clone(&value.inner)),
            ComValueKind::SafeArray,
        ))
    }

    #[staticmethod]
    fn from_prop_variant(value: &DynComPropVariant) -> Self {
        Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
            OwnedComStorage::PropVariantRef(Arc::clone(&value.inner)),
            ComValueKind::PropVariant,
        )
    }

    #[staticmethod]
    fn from_dispatch_params(value: &DynComDispatchParams) -> PyResult<Self> {
        value
            .inner
            .ensure_context_idle("DynComValue.from_dispatch_params()")?;
        Ok(Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
            OwnedComStorage::DispatchParamsRef(Arc::clone(&value.inner)),
            ComValueKind::DispatchParams,
        ))
    }

    #[staticmethod]
    fn from_format_etc(value: &DynComFormatEtc) -> Self {
        Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
            OwnedComStorage::FormatEtcRef(Arc::clone(&value.inner)),
            ComValueKind::FormatEtc,
        )
    }

    #[staticmethod]
    fn from_stg_medium(value: &DynComStgMedium) -> PyResult<Self> {
        let inner = &value.value.inner;
        let (_, _pin, slots) =
            inner.pin_argument_with_mode("DynComValue.from_stg_medium()", false)?;
        crate::com_borrowed::ensure_slots_idle_py(&slots)?;
        let placeholder = dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null);
        let storage = OwnedComStorage::StgMediumRef(Arc::clone(inner));
        if inner.owner.is_some() {
            Self::new_apartment_bound_with_storage(
                placeholder,
                ComValueKind::StgMedium,
                Vec::new(),
                Some(storage),
            )
        } else {
            Ok(Self::new_with_storage(
                placeholder,
                storage,
                ComValueKind::StgMedium,
            ))
        }
    }

    #[staticmethod]
    fn from_audio_format(value: &DynComAudioFormat) -> Self {
        Self::new_with_storage(
            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
            OwnedComStorage::AudioFormatRef(Arc::clone(&value.inner)),
            ComValueKind::AudioFormat,
        )
    }

    #[staticmethod]
    fn from_variant_array(py: Python<'_>, values: &Bound<'_, PyAny>) -> PyResult<Self> {
        if values.is_instance_of::<PyString>() || values.is_instance_of::<PyBytes>() {
            return Err(PyTypeError::new_err(
                "from_variant_array() values must be a sequence of DynComVariant",
            ));
        }
        let seq = values.cast::<PySequence>().map_err(|_| {
            PyTypeError::new_err("from_variant_array() values must be a sequence of DynComVariant")
        })?;
        let len = seq.len()?;
        let mut variants = Vec::with_capacity(len);
        let mut leases = Vec::with_capacity(len);
        let mut context_slots = Vec::new();
        let mut has_com = false;
        let gather_res: PyResult<()> = (|| {
            for index in 0..len {
                let item = seq.get_item(index)?;
                let var = item.cast::<DynComVariant>().map_err(|_| {
                    PyTypeError::new_err(format!(
                        "from_variant_array() element {index} must be a DynComVariant"
                    ))
                })?;
                if var.get().inner.has_com_owner() {
                    has_com = true;
                }
                let item_slots = var
                    .get()
                    .inner
                    .clone_context_slots("from_variant_array()")?;
                let (v, lease) = var.get().inner.acquire_shared("from_variant_array()")?;
                variants.push(v);
                leases.push(lease);
                context_slots.extend(item_slots);
            }
            Ok(())
        })();
        if let Err(err) = gather_res {
            detach_native(
                py,
                (
                    NativeSend(variants),
                    NativeSend(leases),
                    NativeSend(context_slots),
                ),
                drop,
            );
            return Err(err);
        }
        let buf = match detach_native(
            py,
            (NativeSend(variants), NativeSend(leases)),
            |(variants, leases)| {
                let res = dynwinrt::com::ComBufferValue::variant_array(variants.0).map(NativeSend);
                drop(leases);
                res
            },
        ) {
            Ok(buf) => buf,
            Err(err) => {
                if !context_slots.is_empty() {
                    detach_native(py, NativeSend(context_slots), drop);
                }
                return Err(map_com_error(err));
            }
        };
        let wrapped = dynwinrt::com::Value::Buffer(buf.0);
        if has_com {
            Self::new_apartment_bound_with_slots(wrapped, ComValueKind::Buffer, context_slots)
        } else {
            Ok(Self::new_scalar(wrapped, ComValueKind::Buffer))
        }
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
        drain_foreign_com_drops(Some(py));
        let target_iid = parse_guid(iid, "iid")?;
        let (raw_obj, pin, slot) = self.pin_receiver_with_context("DynComValue.try_cast()")?;
        let queried = detach_native(
            py,
            (RawComPtr(raw_obj), pin, slot),
            move |(ptr, pin, slot)| {
                let res = (|| {
                    let object =
                        unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                            dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                windows::Win32::Foundation::E_POINTER,
                            ))
                        })?;
                    slot.ensure_tracked_idle_off_gil(object)?;
                    let mut raw = std::ptr::null_mut();
                    let hr = unsafe { object.query(&target_iid, &mut raw) };
                    if hr == E_NOINTERFACE {
                        drop(slot);
                        return Ok(NativeSend(None));
                    }
                    if hr.is_err() {
                        drop(slot);
                        return Err(dynwinrt::Error::WindowsError(
                            dynwinrt::com::com_error_from_hresult(hr),
                        ));
                    }
                    if raw.is_null() {
                        drop(slot);
                        return Ok(NativeSend(None));
                    }
                    Ok::<NativeSend<Option<(IUnknown, OwnedContextSlot)>>, dynwinrt::Error>(
                        NativeSend(Some((unsafe { IUnknown::from_raw(raw) }, slot))),
                    )
                })();
                drop(pin);
                res
            },
        )
        .map_err(map_com_error)?
        .0;
        queried
            .map(|(obj, slot)| Self::from_com_object_with_slot(obj, slot))
            .transpose()
    }

    // -- Lifetime & context manager --

    fn release(&self, py: Python<'_>) -> PyResult<()> {
        drain_foreign_com_drops(Some(py));
        self.inner.release_detached(py)
    }

    pub(crate) fn is_released(&self) -> bool {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        matches!(state.lifecycle, Lifecycle::Released) && !state.releasing
    }

    fn is_null(&self) -> bool {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !matches!(state.lifecycle, Lifecycle::Live { .. }) {
            return true;
        }
        if matches!(
            state.storage.as_ref(),
            Some(
                OwnedComStorage::NativeStructRef { .. }
                    | OwnedComStorage::NativeStructArrayRef { .. }
                    | OwnedComStorage::NativeUnionRef(_)
                    | OwnedComStorage::OwnedHandleRef(_)
                    | OwnedComStorage::AllocationRef(_)
                    | OwnedComStorage::VariantRef(_)
                    | OwnedComStorage::SafeArrayRef(_)
                    | OwnedComStorage::PropVariantRef(_)
                    | OwnedComStorage::DispatchParamsRef(_)
                    | OwnedComStorage::FormatEtcRef(_)
                    | OwnedComStorage::StgMediumRef(_)
                    | OwnedComStorage::AudioFormatRef(_)
            )
        ) {
            return false;
        }
        if let Some(OwnedComStorage::CallbackBorrowedPointer(scope)) = state.storage.as_ref()
            && !scope.is_active()
        {
            return true;
        }
        match state.value_ref() {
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
        match state.value_ref() {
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
        match state.value_ref() {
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
        match state.value_ref() {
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
        match state.value_ref() {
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
        match state.value_ref() {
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
        match state.value_ref() {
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
                // Generic CoTaskMem pointers, GUIDs, handles, structs, unions,
                // allocations, and raw scratch buffers must not perform unbounded
                // PCWSTR scans via to_str().
                OwnedComStorage::CoTaskMem(_)
                | OwnedComStorage::Guid(_)
                | OwnedComStorage::ScratchBuffer { .. }
                | OwnedComStorage::ImmutableBytes(_)
                | OwnedComStorage::OwnedHandle { .. }
                | OwnedComStorage::NativeStructRef { .. }
                | OwnedComStorage::NativeStructArrayRef { .. }
                | OwnedComStorage::NativeUnionRef(_)
                | OwnedComStorage::OwnedHandleRef(_)
                | OwnedComStorage::AllocationRef(_)
                | OwnedComStorage::VariantRef(_)
                | OwnedComStorage::SafeArrayRef(_)
                | OwnedComStorage::PropVariantRef(_)
                | OwnedComStorage::DispatchParamsRef(_)
                | OwnedComStorage::FormatEtcRef(_)
                | OwnedComStorage::StgMediumRef(_)
                | OwnedComStorage::AudioFormatRef(_)
                | OwnedComStorage::CallbackBorrowedPointer(_)
                | OwnedComStorage::RawMemory(_)
                | OwnedComStorage::RawCom(_)
                | OwnedComStorage::DetachedCom(_)
                | OwnedComStorage::WideString { .. }
                | OwnedComStorage::AnsiString { .. } => {}
            }
        }
        match state.value_ref() {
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
        match state.value_ref() {
            Some(dynwinrt::com::Value::Bstr(bstr)) => Ok(bstr.as_deref().map(str::to_owned)),
            _ => Err(PyTypeError::new_err(format!(
                "DynComValue is {:?}, not a BSTR",
                state.kind
            ))),
        }
    }

    fn to_handle(&self) -> PyResult<usize> {
        let state = self.inner.lock_live_state("DynComValue.to_handle()")?;
        match state.storage.as_ref() {
            Some(OwnedComStorage::OwnedHandle { owner_thread, .. }) => {
                check_owned_handle_thread(*owner_thread, "DynComValue.to_handle()")?;
            }
            Some(OwnedComStorage::CallbackBorrowedPointer(scope)) => {
                scope.verify_active("DynComValue.to_handle()")?;
            }
            Some(OwnedComStorage::RawMemory(allocation)) => {
                allocation.validate_live().map_err(map_raw_error)?;
            }
            Some(OwnedComStorage::RawCom(reference) | OwnedComStorage::DetachedCom(reference)) => {
                reference.validate_live()?;
            }
            _ => {}
        }
        match state.value_ref() {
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
        match state.storage.as_ref() {
            Some(OwnedComStorage::OwnedHandle { owner_thread, .. }) => {
                check_owned_handle_thread(*owner_thread, "DynComValue.to_pointer()")?;
            }
            Some(OwnedComStorage::CallbackBorrowedPointer(scope)) => {
                scope.verify_active("DynComValue.to_pointer()")?;
            }
            Some(OwnedComStorage::RawMemory(allocation)) => {
                allocation.validate_live().map_err(map_raw_error)?;
            }
            Some(OwnedComStorage::RawCom(reference) | OwnedComStorage::DetachedCom(reference)) => {
                reference.validate_live()?;
            }
            _ => {}
        }
        match state.value_ref() {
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
        if self.inner.lease.load(Ordering::Acquire) < 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot read buffer bytes while a native COM invocation is in flight",
            ));
        }
        match state.storage.as_ref() {
            Some(OwnedComStorage::ScratchBuffer { ptr, byte_len, .. }) if !ptr.is_null() => {
                if self.inner.lease.load(Ordering::Acquire) != 0
                    && state.kind != ComValueKind::Buffer
                {
                    return Err(PyRuntimeError::new_err(
                        "Cannot read scratch buffer bytes while a native COM invocation is in flight",
                    ));
                }
                let slice = unsafe { std::slice::from_raw_parts((*ptr).cast::<u8>(), *byte_len) };
                return Ok(PyBytes::new(py, slice));
            }
            Some(OwnedComStorage::ImmutableBytes(backed)) => {
                return Ok(PyBytes::new(py, backed.as_ref()));
            }
            _ => {}
        }
        if let Some(dynwinrt::com::Value::Buffer(buf)) = state.value_ref() {
            let copied = buf.copy_bytes().map_err(map_com_error)?;
            return Ok(PyBytes::new(py, &copied));
        }
        Err(PyTypeError::new_err(format!(
            "DynComValue of kind {:?} does not own a byte buffer",
            state.kind
        )))
    }

    fn buffer_count(&self) -> PyResult<usize> {
        let state = self.inner.lock_live_state("DynComValue.buffer_count()")?;
        match state.value_ref() {
            Some(dynwinrt::com::Value::Buffer(buf)) => Ok(buf.count()),
            _ => Err(PyTypeError::new_err(format!(
                "DynComValue of kind {:?} is not a COM buffer",
                state.kind
            ))),
        }
    }

    fn to_native_struct(&self) -> PyResult<DynComNativeStruct> {
        let state = self
            .inner
            .lock_live_state("DynComValue.to_native_struct()")?;
        match state.value_ref() {
            Some(dynwinrt::com::Value::NativeStruct(s)) => {
                DynComNativeStruct::from_core_value(s.clone())
            }
            _ => Err(PyTypeError::new_err(format!(
                "DynComValue of kind {:?} is not a native COM struct",
                state.kind
            ))),
        }
    }

    fn to_native_struct_array(
        &self,
        descriptor: &Bound<'_, PyAny>,
    ) -> PyResult<DynComNativeStructArray> {
        let (canonical, layout) = parse_native_struct_descriptor(descriptor)?;
        let state = self
            .inner
            .lock_live_state("DynComValue.to_native_struct_array()")?;
        if self.inner.lease.load(Ordering::Acquire) < 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot read buffer while an exclusive native COM invocation is in flight",
            ));
        }
        match state.value_ref() {
            Some(dynwinrt::com::Value::Buffer(buf)) => {
                buf.validate_native_array_layout(&layout)
                    .map_err(map_com_error)?;
                let bytes = buf.copy_bytes().map_err(map_com_error)?;
                DynComNativeStructArray::from_layout_and_bytes(layout, canonical, &bytes)
            }
            _ => Err(PyTypeError::new_err(format!(
                "DynComValue of kind {:?} is not a COM buffer",
                state.kind
            ))),
        }
    }

    fn to_native_union(&self) -> PyResult<DynComNativeUnion> {
        let state = self
            .inner
            .lock_live_state("DynComValue.to_native_union()")?;
        match state.value_ref() {
            Some(dynwinrt::com::Value::NativeUnion(u)) => {
                DynComNativeUnion::from_core_value(u.clone())
            }
            _ => Err(PyTypeError::new_err(format!(
                "DynComValue of kind {:?} is not a native COM union",
                state.kind
            ))),
        }
    }

    fn to_string_list(&self) -> PyResult<Vec<String>> {
        let state = self.inner.lock_live_state("DynComValue.to_string_list()")?;
        match state.value_ref() {
            Some(dynwinrt::com::Value::Buffer(buf)) => {
                buf.clone().into_strings().map_err(map_com_error)
            }
            _ => Err(PyTypeError::new_err(format!(
                "DynComValue of kind {:?} is not an owned string buffer",
                state.kind
            ))),
        }
    }

    /// Consume an owned COM interface buffer (such as an `IEnumUnknown::Next`
    /// result) into independent apartment-tracked `DynComValue` instances.
    fn take_com_list(&self, py: Python<'_>) -> PyResult<Vec<DynComValue>> {
        let (taken_value, context_slots, was_tracked) = {
            let mut state = self.inner.lock_live_state("DynComValue.take_com_list()")?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue is currently being released",
                ));
            }
            if self.inner.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot consume DynComValue while a native COM invocation is in flight",
                ));
            }
            if !matches!(
                state.value_ref(),
                Some(dynwinrt::com::Value::Buffer(buf)) if buf.has_com_values()
            ) {
                return Err(PyTypeError::new_err(format!(
                    "DynComValue of kind {:?} is not a COM interface buffer",
                    state.kind
                )));
            }
            let taken = state.value.take().expect("checked above");
            let context_slots = std::mem::take(&mut state.context_slots);
            state.lifecycle = Lifecycle::Released;
            state.kind = ComValueKind::Null;
            let was_tracked = std::mem::replace(&mut state.tracked, false);
            (taken, context_slots, was_tracked)
        };
        if was_tracked {
            decrement_tracked_handle(&self.inner.foreign_drops);
        }
        let com_values = match Arc::try_unwrap(taken_value) {
            Ok(ComValueHolder(dynwinrt::com::Value::Buffer(buf))) => {
                match buf.into_com_values().map_err(map_com_error) {
                    Ok(values) => values,
                    Err(err) => {
                        if !context_slots.is_empty() {
                            detach_native(py, NativeSend(context_slots), drop);
                        }
                        return Err(err);
                    }
                }
            }
            Ok(ComValueHolder(other)) => {
                detach_native(py, (other, NativeSend(context_slots)), drop);
                return Err(PyTypeError::new_err(
                    "DynComValue is not a COM interface buffer",
                ));
            }
            Err(shared) => {
                // Defensive fallback: should be unreachable when lease == 0.
                let res = detach_native(
                    py,
                    DetachedReleasePayload {
                        value: Some(shared),
                        storage: None,
                        context_slots: Vec::new(),
                    },
                    |p| match p.value.as_deref().map(|h| &h.0) {
                        Some(dynwinrt::com::Value::Buffer(buf)) => buf.clone().into_com_values(),
                        _ => Err(dynwinrt::Error::WindowsError(
                            windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL),
                        )),
                    },
                );
                match res.map_err(map_com_error) {
                    Ok(values) => values,
                    Err(err) => {
                        if !context_slots.is_empty() {
                            detach_native(py, NativeSend(context_slots), drop);
                        }
                        return Err(err);
                    }
                }
            }
        };
        let mut out = Vec::with_capacity(com_values.len());
        let mut iter = com_values.into_iter();
        let mut slots = context_slots.iter();
        while let Some(item) = iter.next() {
            let slot = matches!(&item, dynwinrt::WinRTValue::Object(_))
                .then(|| slots.next())
                .flatten();
            let item = match (item, slot) {
                (dynwinrt::WinRTValue::Object(object), Some(slot)) if slot.subsystem.is_some() => {
                    dynwinrt::WinRTValue::Object(
                        object.with_subsystem_retention(slot.subsystem.clone()),
                    )
                }
                (item, _) => item,
            };
            match DynComValue::from_com_winrt_value(item) {
                Ok(v) => out.push(v),
                Err(err) => {
                    let rest: Vec<dynwinrt::WinRTValue> = iter.collect();
                    if !rest.is_empty() || !context_slots.is_empty() {
                        detach_native(py, (rest, NativeSend(context_slots)), drop);
                    }
                    for existing in out {
                        let _ = existing.inner.release_detached(py);
                    }
                    return Err(err);
                }
            }
        }
        if !context_slots.is_empty() {
            detach_native(py, NativeSend(context_slots), drop);
        }
        Ok(out)
    }

    /// Consume an owned Win32 handle output `DynComValue` into a safe
    /// `DynComOwnedHandle`, transferring ownership atomically while preserving
    /// the adopting thread's affinity.
    fn take_owned_handle(&self) -> PyResult<DynComOwnedHandle> {
        let mut state = self
            .inner
            .lock_live_state("DynComValue.take_owned_handle()")?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComValue is currently being released",
            ));
        }
        if self.inner.lease.load(Ordering::Acquire) != 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot consume DynComValue while a native COM invocation is in flight",
            ));
        }
        let Some(OwnedComStorage::OwnedHandle {
            address,
            cleanup,
            owner_thread,
        }) = state.storage.as_ref()
        else {
            return Err(PyTypeError::new_err(format!(
                "DynComValue of kind {:?} is not an owned Win32 handle output",
                state.kind
            )));
        };
        check_owned_handle_thread(*owner_thread, "DynComValue.take_owned_handle()")?;
        let promoted = DynComOwnedHandle::from_parts_with_owner(*address, *cleanup, *owner_thread)?;
        if let Some(OwnedComStorage::OwnedHandle { address, .. }) = state.storage.as_mut() {
            *address = 0;
        }
        state.lifecycle = Lifecycle::Released;
        state.kind = ComValueKind::Null;
        state.value = None;
        state.storage = None;
        Ok(promoted)
    }

    /// Consume a `CoTaskMemPointer` or `CoTaskMemWideString` output `DynComValue`
    /// into a safe `DynComAllocation`, transferring ownership atomically.
    fn take_allocation(&self) -> PyResult<DynComAllocation> {
        let (ptr, wide_string) = {
            let mut state = self
                .inner
                .lock_live_state("DynComValue.take_allocation()")?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue is currently being released",
                ));
            }
            if self.inner.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot consume DynComValue while a native COM invocation is in flight",
                ));
            }
            let (raw_ptr, is_wide) = match state.storage.as_mut() {
                Some(OwnedComStorage::CoTaskMem(ptr)) => {
                    (std::mem::replace(ptr, std::ptr::null_mut()), false)
                }
                Some(OwnedComStorage::CoTaskMemWideString(ptr)) => {
                    (std::mem::replace(ptr, std::ptr::null_mut()), true)
                }
                _ => {
                    return Err(PyTypeError::new_err(format!(
                        "DynComValue of kind {:?} is not a CoTaskMem allocation output",
                        state.kind
                    )));
                }
            };
            state.lifecycle = Lifecycle::Released;
            state.kind = ComValueKind::Null;
            state.value = None;
            state.storage = None;
            (raw_ptr, is_wide)
        };
        DynComAllocation::from_cotaskmem(ptr, None, wide_string)
    }

    // -- Automation & OLE output consumers --

    fn take_variant(&self, py: Python<'_>) -> PyResult<DynComVariant> {
        let (taken_value, context_slots, was_tracked, owner) = {
            let mut state = self.inner.lock_live_state("DynComValue.take_variant()")?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue is currently being released",
                ));
            }
            if self.inner.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot consume DynComValue while a native COM invocation is in flight",
                ));
            }
            if !matches!(state.value_ref(), Some(dynwinrt::com::Value::Variant(_))) {
                return Err(PyTypeError::new_err(format!(
                    "DynComValue of kind {:?} is not a COM VARIANT output",
                    state.kind
                )));
            }
            let taken = state.value.take().expect("checked above");
            let context_slots = std::mem::take(&mut state.context_slots);
            state.lifecycle = Lifecycle::Released;
            state.kind = ComValueKind::Null;
            let was_tracked = std::mem::replace(&mut state.tracked, false);
            (taken, context_slots, was_tracked, self.inner.owner)
        };
        let had_owner = owner.is_some();
        let variant = match Arc::try_unwrap(taken_value) {
            Ok(ComValueHolder(dynwinrt::com::Value::Variant(v))) => v,
            Ok(ComValueHolder(other)) => {
                detach_native(py, NativeSend((other, context_slots)), drop);
                if was_tracked {
                    decrement_tracked_handle(&self.inner.foreign_drops);
                }
                return Err(PyTypeError::new_err("DynComValue is not a COM VARIANT"));
            }
            Err(shared) => {
                let v = match &shared.0 {
                    dynwinrt::com::Value::Variant(v) => v.clone(),
                    _ => unreachable!("checked above"),
                };
                detach_native(py, NativeSend(shared), drop);
                v
            }
        };
        let (variant, context_slots) = if context_slots.is_empty()
            && let Some(owner) = owner
        {
            let (variant, captured) =
                detach_native(py, NativeSend(variant), move |NativeSend(v)| {
                    let slots = capture_variant_context_slots_off_gil(&v, owner);
                    NativeSend((v, slots))
                })
                .0;
            let resolved = match resolve_extracted_context_slots(
                py,
                had_owner,
                captured,
                &ExtractionContext::new(&[]),
                "DynComValue.take_variant()",
            ) {
                Ok(slots) => slots,
                Err(err) => {
                    detach_native(py, NativeSend(variant), drop);
                    if was_tracked {
                        decrement_tracked_handle(&self.inner.foreign_drops);
                    }
                    return Err(err);
                }
            };
            (variant, resolved)
        } else {
            (variant, context_slots)
        };
        // Register the new DynComVariant BEFORE decrementing old tracked count.
        let promoted = match DynComVariant::from_core_with_slots(variant, had_owner, context_slots)
        {
            Ok(v) => v,
            Err(err) => {
                if was_tracked {
                    decrement_tracked_handle(&self.inner.foreign_drops);
                }
                return Err(err);
            }
        };
        if was_tracked {
            decrement_tracked_handle(&self.inner.foreign_drops);
        }
        Ok(promoted)
    }

    fn take_safe_array(&self, py: Python<'_>) -> PyResult<DynComSafeArray> {
        let (taken_value, context_slots, was_tracked, owner) = {
            let mut state = self
                .inner
                .lock_live_state("DynComValue.take_safe_array()")?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue is currently being released",
                ));
            }
            if self.inner.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot consume DynComValue while a native COM invocation is in flight",
                ));
            }
            if !matches!(state.value_ref(), Some(dynwinrt::com::Value::SafeArray(_))) {
                return Err(PyTypeError::new_err(format!(
                    "DynComValue of kind {:?} is not a COM SAFEARRAY output",
                    state.kind
                )));
            }
            let taken = state.value.take().expect("checked above");
            let context_slots = std::mem::take(&mut state.context_slots);
            state.lifecycle = Lifecycle::Released;
            state.kind = ComValueKind::Null;
            let was_tracked = std::mem::replace(&mut state.tracked, false);
            (taken, context_slots, was_tracked, self.inner.owner)
        };
        let had_owner = owner.is_some();
        let safe_array = match Arc::try_unwrap(taken_value) {
            Ok(ComValueHolder(dynwinrt::com::Value::SafeArray(sa))) => sa,
            Ok(ComValueHolder(other)) => {
                detach_native(py, NativeSend((other, context_slots)), drop);
                if was_tracked {
                    decrement_tracked_handle(&self.inner.foreign_drops);
                }
                return Err(PyTypeError::new_err("DynComValue is not a COM SAFEARRAY"));
            }
            Err(shared) => {
                let sa = match &shared.0 {
                    dynwinrt::com::Value::SafeArray(sa) => sa.clone(),
                    _ => unreachable!("checked above"),
                };
                detach_native(py, NativeSend(shared), drop);
                sa
            }
        };
        let (safe_array, context_slots) = if context_slots.is_empty()
            && let Some(owner) = owner
        {
            let (safe_array, captured) =
                detach_native(py, NativeSend(safe_array), move |NativeSend(sa)| {
                    let slots = capture_safearray_context_slots_off_gil(&sa, owner);
                    NativeSend((sa, slots))
                })
                .0;
            let resolved = match resolve_extracted_context_slots(
                py,
                had_owner,
                captured,
                &ExtractionContext::new(&[]),
                "DynComValue.take_safe_array()",
            ) {
                Ok(slots) => slots,
                Err(err) => {
                    detach_native(py, NativeSend(safe_array), drop);
                    if was_tracked {
                        decrement_tracked_handle(&self.inner.foreign_drops);
                    }
                    return Err(err);
                }
            };
            (safe_array, resolved)
        } else {
            (safe_array, context_slots)
        };
        let promoted =
            match DynComSafeArray::from_core_with_slots(safe_array, had_owner, context_slots) {
                Ok(sa) => sa,
                Err(err) => {
                    if was_tracked {
                        decrement_tracked_handle(&self.inner.foreign_drops);
                    }
                    return Err(err);
                }
            };
        if was_tracked {
            decrement_tracked_handle(&self.inner.foreign_drops);
        }
        Ok(promoted)
    }

    fn take_nullable_safe_array(&self, py: Python<'_>) -> PyResult<Option<DynComSafeArray>> {
        let is_null_slot = {
            let mut state = self
                .inner
                .lock_live_state("DynComValue.take_nullable_safe_array()")?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue is currently being released",
                ));
            }
            if self.inner.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot consume DynComValue while a native COM invocation is in flight",
                ));
            }
            if matches!(
                state.value_ref(),
                Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null))
            ) && state.storage.is_none()
            {
                state.lifecycle = Lifecycle::Released;
                state.kind = ComValueKind::Null;
                state.value = None;
                true
            } else {
                false
            }
        };
        if is_null_slot {
            return Ok(None);
        }
        self.take_safe_array(py).map(Some)
    }

    fn take_prop_variant(&self, py: Python<'_>) -> PyResult<DynComPropVariant> {
        let taken_value = {
            let mut state = self
                .inner
                .lock_live_state("DynComValue.take_prop_variant()")?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue is currently being released",
                ));
            }
            if self.inner.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot consume DynComValue while a native COM invocation is in flight",
                ));
            }
            if !matches!(
                state.value_ref(),
                Some(dynwinrt::com::Value::PropVariant(_))
            ) {
                return Err(PyTypeError::new_err(format!(
                    "DynComValue of kind {:?} is not a COM PROPVARIANT output",
                    state.kind
                )));
            }
            let taken = state.value.take().expect("checked above");
            state.lifecycle = Lifecycle::Released;
            state.kind = ComValueKind::Null;
            taken
        };
        let pv = match Arc::try_unwrap(taken_value) {
            Ok(ComValueHolder(dynwinrt::com::Value::PropVariant(pv))) => pv,
            Ok(ComValueHolder(other)) => {
                detach_native(py, NativeSend(other), drop);
                return Err(PyTypeError::new_err("DynComValue is not a COM PROPVARIANT"));
            }
            Err(shared) => {
                let pv = match &shared.0 {
                    dynwinrt::com::Value::PropVariant(pv) => pv.clone(),
                    _ => unreachable!("checked above"),
                };
                detach_native(py, NativeSend(shared), drop);
                pv
            }
        };
        Ok(DynComPropVariant::from_core(pv))
    }

    fn take_excep_info(&self) -> PyResult<DynComExcepInfo> {
        let taken_value = {
            let mut state = self
                .inner
                .lock_live_state("DynComValue.take_excep_info()")?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue is currently being released",
                ));
            }
            if self.inner.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot consume DynComValue while a native COM invocation is in flight",
                ));
            }
            if !matches!(state.value_ref(), Some(dynwinrt::com::Value::ExcepInfo(_))) {
                return Err(PyTypeError::new_err(format!(
                    "DynComValue of kind {:?} is not a COM EXCEPINFO output",
                    state.kind
                )));
            }
            let taken = state.value.take().expect("checked above");
            state.lifecycle = Lifecycle::Released;
            state.kind = ComValueKind::Null;
            taken
        };
        let ex = match Arc::try_unwrap(taken_value) {
            Ok(ComValueHolder(dynwinrt::com::Value::ExcepInfo(ex))) => ex,
            Err(shared) => match &shared.0 {
                dynwinrt::com::Value::ExcepInfo(ex) => ex.clone(),
                _ => unreachable!("checked above"),
            },
            _ => unreachable!("checked above"),
        };
        Ok(DynComExcepInfo::from_core(ex))
    }

    fn take_stat_stg(&self) -> PyResult<DynComStatStg> {
        let taken_value = {
            let mut state = self.inner.lock_live_state("DynComValue.take_stat_stg()")?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue is currently being released",
                ));
            }
            if self.inner.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot consume DynComValue while a native COM invocation is in flight",
                ));
            }
            if !matches!(state.value_ref(), Some(dynwinrt::com::Value::StatStg(_))) {
                return Err(PyTypeError::new_err(format!(
                    "DynComValue of kind {:?} is not a COM STATSTG output",
                    state.kind
                )));
            }
            let taken = state.value.take().expect("checked above");
            state.lifecycle = Lifecycle::Released;
            state.kind = ComValueKind::Null;
            taken
        };
        let stat = match Arc::try_unwrap(taken_value) {
            Ok(ComValueHolder(dynwinrt::com::Value::StatStg(st))) => st,
            Err(shared) => match &shared.0 {
                dynwinrt::com::Value::StatStg(st) => st.clone(),
                _ => unreachable!("checked above"),
            },
            _ => unreachable!("checked above"),
        };
        Ok(DynComStatStg::from_core(stat))
    }

    fn take_format_etc(&self) -> PyResult<DynComFormatEtc> {
        let taken_value = {
            let mut state = self
                .inner
                .lock_live_state("DynComValue.take_format_etc()")?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue is currently being released",
                ));
            }
            if self.inner.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot consume DynComValue while a native COM invocation is in flight",
                ));
            }
            if !matches!(state.value_ref(), Some(dynwinrt::com::Value::FormatEtc(_))) {
                return Err(PyTypeError::new_err(format!(
                    "DynComValue of kind {:?} is not a COM FORMATETC output",
                    state.kind
                )));
            }
            let taken = state.value.take().expect("checked above");
            state.lifecycle = Lifecycle::Released;
            state.kind = ComValueKind::Null;
            taken
        };
        let fe = match Arc::try_unwrap(taken_value) {
            Ok(ComValueHolder(dynwinrt::com::Value::FormatEtc(fe))) => fe,
            Err(shared) => match &shared.0 {
                dynwinrt::com::Value::FormatEtc(fe) => fe.clone(),
                _ => unreachable!("checked above"),
            },
            _ => unreachable!("checked above"),
        };
        Ok(DynComFormatEtc::from_core(fe))
    }

    fn take_stg_medium(&self) -> PyResult<DynComStgMedium> {
        let (taken_value, was_tracked) = {
            let mut state = self
                .inner
                .lock_live_state("DynComValue.take_stg_medium()")?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue is currently being released",
                ));
            }
            if self.inner.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot consume DynComValue while a native COM invocation is in flight",
                ));
            }
            if !matches!(state.value_ref(), Some(dynwinrt::com::Value::StgMedium(_))) {
                return Err(PyTypeError::new_err(format!(
                    "DynComValue of kind {:?} is not a COM STGMEDIUM output",
                    state.kind
                )));
            }
            let taken = state.value.take().expect("checked above");
            state.lifecycle = Lifecycle::Released;
            state.kind = ComValueKind::Null;
            (taken, std::mem::take(&mut state.tracked))
        };
        if was_tracked {
            decrement_tracked_handle(&self.inner.foreign_drops);
        }
        let sm = match Arc::try_unwrap(taken_value) {
            Ok(ComValueHolder(dynwinrt::com::Value::StgMedium(sm))) => sm,
            Err(shared) => match &shared.0 {
                dynwinrt::com::Value::StgMedium(sm) => sm.clone(),
                _ => unreachable!("checked above"),
            },
            _ => unreachable!("checked above"),
        };
        DynComStgMedium::from_core(sm)
    }

    fn take_audio_format(&self) -> PyResult<DynComAudioFormat> {
        let taken_value = {
            let mut state = self
                .inner
                .lock_live_state("DynComValue.take_audio_format()")?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue is currently being released",
                ));
            }
            if self.inner.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot consume DynComValue while a native COM invocation is in flight",
                ));
            }
            if !matches!(
                state.value_ref(),
                Some(dynwinrt::com::Value::AudioFormat(_))
            ) {
                return Err(PyTypeError::new_err(format!(
                    "DynComValue of kind {:?} is not a COM WAVEFORMATEX output",
                    state.kind
                )));
            }
            let taken = state.value.take().expect("checked above");
            state.lifecycle = Lifecycle::Released;
            state.kind = ComValueKind::Null;
            taken
        };
        let af = match Arc::try_unwrap(taken_value) {
            Ok(ComValueHolder(dynwinrt::com::Value::AudioFormat(af))) => af,
            Err(shared) => match &shared.0 {
                dynwinrt::com::Value::AudioFormat(af) => af.clone(),
                _ => unreachable!("checked above"),
            },
            _ => unreachable!("checked above"),
        };
        Ok(DynComAudioFormat::from_core(af))
    }

    fn take_nullable_audio_format(&self) -> PyResult<Option<DynComAudioFormat>> {
        let is_null_slot = {
            let mut state = self
                .inner
                .lock_live_state("DynComValue.take_nullable_audio_format()")?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue is currently being released",
                ));
            }
            if self.inner.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot consume DynComValue while a native COM invocation is in flight",
                ));
            }
            if matches!(
                state.value_ref(),
                Some(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null))
            ) && state.storage.is_none()
            {
                state.lifecycle = Lifecycle::Released;
                state.kind = ComValueKind::Null;
                state.value = None;
                true
            } else {
                false
            }
        };
        if is_null_slot {
            return Ok(None);
        }
        self.take_audio_format().map(Some)
    }

    /// Consume an owned VARIANT buffer (such as an `IEnumVARIANT::Next` result)
    /// into independent apartment-tracked `DynComVariant` instances.
    fn take_variant_list(&self, py: Python<'_>) -> PyResult<Vec<DynComVariant>> {
        let owner = self.inner.owner;
        let parent_has_com = owner.is_some();
        let (taken_value, old_slots, was_tracked) = {
            let mut state = self
                .inner
                .lock_live_state("DynComValue.take_variant_list()")?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComValue is currently being released",
                ));
            }
            if self.inner.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot consume DynComValue while a native COM invocation is in flight",
                ));
            }
            if !matches!(
                state.value_ref(),
                Some(dynwinrt::com::Value::Buffer(buf)) if buf.has_variants()
            ) {
                return Err(PyTypeError::new_err(format!(
                    "DynComValue of kind {:?} is not an owned VARIANT buffer",
                    state.kind
                )));
            }
            let taken = state.value.take().expect("checked above");
            let old_slots = std::mem::take(&mut state.context_slots);
            state.lifecycle = Lifecycle::Released;
            state.kind = ComValueKind::Null;
            let was_tracked = std::mem::replace(&mut state.tracked, false);
            (taken, old_slots, was_tracked)
        };
        let extracted =
            match detach_native(py, NativeSend(taken_value), move |NativeSend(taken)| {
                let res = match Arc::try_unwrap(taken) {
                    Ok(ComValueHolder(dynwinrt::com::Value::Buffer(buf))) => buf.into_variants(),
                    Ok(ComValueHolder(other)) => {
                        drop(other);
                        Err(dynwinrt::Error::WindowsError(
                            windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL),
                        ))
                    }
                    Err(shared) => match &shared.0 {
                        dynwinrt::com::Value::Buffer(buf) => buf.clone().into_variants(),
                        _ => Err(dynwinrt::Error::WindowsError(
                            windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL),
                        )),
                    },
                };
                res.map(|list| {
                    NativeSend(
                        list.into_iter()
                            .map(|v| {
                                let has_com =
                                    parent_has_com && variant_has_com_interfaces_off_gil(&v);
                                let captured = if has_com {
                                    owner.and_then(|o| capture_variant_context_slots_off_gil(&v, o))
                                } else {
                                    Some(Vec::new())
                                };
                                (v, has_com, captured)
                            })
                            .collect::<Vec<_>>(),
                    )
                })
            }) {
                Ok(list) => list.0,
                Err(err) => {
                    if !old_slots.is_empty() {
                        detach_native(py, NativeSend(old_slots), drop);
                    }
                    if was_tracked {
                        decrement_tracked_handle(&self.inner.foreign_drops);
                    }
                    return Err(map_com_error(err));
                }
            };

        let mut out: Vec<DynComVariant> = Vec::with_capacity(extracted.len());
        let context = ExtractionContext::new(&old_slots);
        let mut iter = extracted.into_iter();
        while let Some((var, has_com, captured)) = iter.next() {
            let slots = match resolve_extracted_context_slots(
                py,
                has_com,
                captured,
                &context,
                "DynComValue.take_variant_list()",
            ) {
                Ok(slots) => slots,
                Err(err) => {
                    let rest: Vec<_> = iter.collect();
                    detach_native(py, NativeSend((var, rest, old_slots)), drop);
                    for existing in out {
                        let _ = existing.inner.release_detached(py);
                    }
                    if was_tracked {
                        decrement_tracked_handle(&self.inner.foreign_drops);
                    }
                    return Err(err);
                }
            };
            match DynComVariant::from_core_with_slots(var, has_com, slots) {
                Ok(v) => out.push(v),
                Err(err) => {
                    let rest: Vec<_> = iter.collect();
                    if !rest.is_empty() || !old_slots.is_empty() {
                        detach_native(py, NativeSend((rest, old_slots)), drop);
                    }
                    for existing in out {
                        let _ = existing.inner.release_detached(py);
                    }
                    if was_tracked {
                        decrement_tracked_handle(&self.inner.foreign_drops);
                    }
                    return Err(err);
                }
            }
        }
        if !old_slots.is_empty() {
            detach_native(py, NativeSend(old_slots), drop);
        }
        if was_tracked {
            decrement_tracked_handle(&self.inner.foreign_drops);
        }
        Ok(out)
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
        if !matches!(state.lifecycle, Lifecycle::Live { .. }) {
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

    #[test]
    fn thread_affine_destroy_menu_output_enforces_adopting_thread_before_and_after_promotion() {
        Python::initialize();
        Python::attach(|py| {
            use windows::Win32::System::LibraryLoader::{
                GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
            };
            use windows::core::{s, w};

            let user32 =
                unsafe { LoadLibraryExW(w!("user32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                    .expect("load user32");
            type CreatePopupMenuFn = unsafe extern "system" fn() -> *mut c_void;
            type IsMenuFn = unsafe extern "system" fn(*mut c_void) -> i32;
            let create_popup_menu: CreatePopupMenuFn = unsafe {
                std::mem::transmute(GetProcAddress(user32, s!("CreatePopupMenu")).unwrap())
            };
            let is_menu: IsMenuFn =
                unsafe { std::mem::transmute(GetProcAddress(user32, s!("IsMenu")).unwrap()) };

            let hmenu = unsafe { create_popup_menu() };
            assert!(!hmenu.is_null());
            assert_ne!(unsafe { is_menu(hmenu) }, 0);

            // Adopt as a thread-affine DestroyMenu OwnedHandle output on this thread.
            let adopted = AdoptedInvokeOutput::OwnedHandle(Some(OwnedHandleGuard::new(
                hmenu as usize,
                PyOwnedHandleCleanup::DestroyMenu,
            )))
            .into_dyn_com_value()
            .expect("adopt DestroyMenu output");
            let py_val = Py::new(py, adopted).expect("Py::new");

            // Move the unpromoted DynComValue to a foreign OS thread: both release()
            // and take_owned_handle() (plus raw handle/pointer reads) MUST fail closed
            // without destroying or re-stamping ownership!
            let foreign_val = py_val.clone_ref(py);
            py.detach(move || {
                thread::spawn(move || {
                    Python::attach(|py| {
                        let bound = foreign_val.bind(py);
                        let rel_err = bound
                            .call_method0("release")
                            .expect_err("foreign release must fail closed");
                        assert!(rel_err.is_instance_of::<PyRuntimeError>(py), "{rel_err}");

                        let take_err = bound
                            .call_method0("take_owned_handle")
                            .expect_err("foreign take_owned_handle must fail closed");
                        assert!(take_err.is_instance_of::<PyRuntimeError>(py), "{take_err}");

                        let handle_err = bound
                            .call_method0("to_handle")
                            .expect_err("foreign to_handle must fail closed");
                        assert!(handle_err.is_instance_of::<PyRuntimeError>(py));

                        let ptr_err = bound
                            .call_method0("to_pointer")
                            .expect_err("foreign to_pointer must fail closed");
                        assert!(ptr_err.is_instance_of::<PyRuntimeError>(py));
                    });
                })
                .join()
                .expect("foreign thread");
            });

            // Menu handle must still be alive and the DynComValue unconsumed!
            assert_ne!(unsafe { is_menu(hmenu) }, 0);
            assert!(!py_val.borrow(py).is_released());

            // Back on the adopting thread, promotion succeeds and preserves owner_thread.
            let promoted_any = py_val
                .bind(py)
                .call_method0("take_owned_handle")
                .expect("owner-thread take_owned_handle");
            assert!(py_val.borrow(py).is_released());
            let promoted: Py<DynComOwnedHandle> = promoted_any
                .cast::<DynComOwnedHandle>()
                .unwrap()
                .clone()
                .unbind();

            // Foreign thread STILL cannot release the promoted DynComOwnedHandle.
            let foreign_promoted = promoted.clone_ref(py);
            py.detach(move || {
                thread::spawn(move || {
                    Python::attach(|py| {
                        let err = foreign_promoted
                            .bind(py)
                            .call_method0("release")
                            .expect_err("foreign release on promoted handle must fail closed");
                        assert!(err.is_instance_of::<PyRuntimeError>(py), "{err}");
                    });
                })
                .join()
                .expect("foreign thread for promoted handle");
            });
            assert_ne!(unsafe { is_menu(hmenu) }, 0);

            // Owner thread releases cleanly.
            promoted
                .bind(py)
                .call_method0("release")
                .expect("owner-thread release");
            assert_eq!(unsafe { is_menu(hmenu) }, 0);
        });
    }
}
