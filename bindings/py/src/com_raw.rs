// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python Classic COM Phase 4 raw runtime (`dynwinrt.com.unsafe`).
//!
//! Built directly on top of [`dynwinrt::com::raw`] and exposed strictly via
//! `dynwinrt.dynwinrt._com` -> `dynwinrt.com.unsafe` (never leaked into
//! `dynwinrt`, `dynwinrt.com`, or `dynwinrt.com.abi`).
//!
//! All `#[pyclass]` types are `frozen` and safe under free-threaded CPython
//! (`gil_used = false`). COM `AddRef`, `QueryInterface`, `Release`, and all
//! fallible / COM-touching cleanups run strictly off-lock and off-GIL inside
//! `detach_native`, with `ForeignComDropQueue` and `ComApartment` drain
//! integration matching `com_value.rs`.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::{ManuallyDrop, align_of, size_of};
use std::sync::{
    Arc, LazyLock, Mutex, MutexGuard, Weak,
    atomic::{AtomicBool, AtomicU8, Ordering},
};
use std::thread;

use pyo3::exceptions::{PyOverflowError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{
    PyBool, PyBytes, PyDict, PyFloat, PyInt, PyMapping, PySequence, PyString, PyTuple,
};
use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER};
use windows::Win32::System::Com::{STGMEDIUM, StructuredStorage::PROPVARIANT};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, IUnknown, Interface as _};

use crate::com::{DetachedComError, DynComMethodHandle, DynComType, map_com_error};
use crate::com_automation::{NativeSend, drop_detached_if_attached};
use crate::com_borrowed::OwnedContextSlot;
use crate::com_input::{
    StrictUsizeArg, parse_f32_strict, parse_f64_strict, parse_guid, parse_i8, parse_i16, parse_i32,
    parse_i64, parse_isize, parse_u8, parse_u16, parse_u32, parse_u64, parse_usize,
    snapshot_bytes_like,
};
use crate::com_value::{
    ComOwner, DynComValue, ForeignComDropQueue, RawComPtr, current_thread_foreign_drops,
    decrement_tracked_handle, drain_foreign_com_drops, enqueue_foreign_com_drop_with_slots,
    increment_tracked_handle,
};
use crate::diagnostics::{self, LiveGuard};
use crate::runtime::{
    ApartmentCategory, SameThreadNative, detach_native, log_unsafe_native_owner_drop,
    total_managed_apartment_depth,
};

// ======================================================================
// Error mapping helpers
// ======================================================================

pub(crate) fn map_raw_error(error: dynwinrt::com::raw::RawError) -> PyErr {
    use dynwinrt::com::raw::RawErrorKind;
    match error.kind() {
        RawErrorKind::Overflow => PyOverflowError::new_err(error.into_message()),
        RawErrorKind::InvalidArgument | RawErrorKind::OutOfBounds => {
            PyValueError::new_err(error.into_message())
        }
        RawErrorKind::Released
        | RawErrorKind::WrongThread
        | RawErrorKind::Poisoned
        | RawErrorKind::AllocationFailed
        | RawErrorKind::InvalidState => PyRuntimeError::new_err(error.into_message()),
    }
}

enum DetachedRawCleanupError {
    Raw(dynwinrt::com::raw::RawError),
    Com(DetachedComError),
}

// Safety: holds only owned Rust primitives, `RawError`, and `DetachedComError`;
// never holds Python objects or live COM interface pointers.
unsafe impl SameThreadNative for DetachedRawCleanupError {}

impl DetachedRawCleanupError {
    fn from_cleanup_error_off_gil(error: dynwinrt::com::raw::RawCleanupError) -> Self {
        match error {
            dynwinrt::com::raw::RawCleanupError::Raw(raw) => Self::Raw(raw),
            dynwinrt::com::raw::RawCleanupError::Windows(win) => {
                Self::Com(DetachedComError::capture_windows_off_gil(win))
            }
        }
    }

    fn into_py_err(self) -> PyErr {
        match self {
            Self::Raw(raw) => map_raw_error(raw),
            Self::Com(com) => com.into_py_err(),
        }
    }
}

fn append_exit_cause(
    py: Python<'_>,
    exc_value: &Bound<'_, PyAny>,
    cleanup_error: PyErr,
) -> PyResult<bool> {
    if !exc_value.is_none() {
        py.import("dynwinrt.dynwinrt")?
            .getattr("_dynwinrt_append_exception_cause")?
            .call1((exc_value, cleanup_error.value(py)))?;
        Ok(false)
    } else {
        Err(cleanup_error)
    }
}

// ======================================================================
// PyRawComSlot / PyRawComReference / Apartment Drain & Foreign Drop Queue
// ======================================================================

/// Physical `+1` COM interface slot kept alive by `Arc<PyRawComSlot>` across
/// synchronous native invocations so reentrant `release()` / `into_managed()` /
/// `transfer_to()` / GC finalization never causes UAF or double-free.
///
/// Mirrors JS PR #310's zero-`AddRef` invocation lease and off-lock
/// `AddRef`/`Release` design, extended for Python's free-threaded runtime,
/// `ForeignComDropQueue`, and `ComApartment` drain barrier.
pub(crate) struct PyRawComSlot {
    live: Option<LiveGuard>,
    owner: ComOwner,
    foreign_drops: Option<Arc<ForeignComDropQueue>>,
    value: ManuallyDrop<IUnknown>,
    tracked: AtomicBool,
}

// Safety: all active operations verify `owner == ComOwner::current()`;
// cross-thread `Drop` enqueues the raw pointer to `foreign_drops` rather than
// invoking `IUnknown::Release()` cross-apartment.
unsafe impl Send for PyRawComSlot {}
unsafe impl Sync for PyRawComSlot {}

impl PyRawComSlot {
    fn new(
        owner: ComOwner,
        value: IUnknown,
        foreign_drops: Option<Arc<ForeignComDropQueue>>,
        tracked: bool,
    ) -> Arc<Self> {
        if tracked {
            increment_tracked_handle(&foreign_drops);
        }
        Arc::new(Self {
            live: Some(LiveGuard::new(&diagnostics::COM_REFERENCES)),
            owner,
            foreign_drops,
            value: ManuallyDrop::new(value),
            tracked: AtomicBool::new(tracked),
        })
    }

    fn into_inner(self) -> IUnknown {
        let mut this = ManuallyDrop::new(self);
        let was_tracked = this.tracked.swap(false, Ordering::AcqRel);
        // Safety: `this` is wrapped in `ManuallyDrop` so `PyRawComSlot::drop`
        // does not run and `this.value` is moved out exactly once.
        let value = unsafe { ManuallyDrop::take(&mut this.value) };
        this.live = None;
        let foreign_drops = this.foreign_drops.take();
        if was_tracked {
            decrement_tracked_handle(&foreign_drops);
        }
        drop(foreign_drops);
        value
    }
}

impl Drop for PyRawComSlot {
    fn drop(&mut self) {
        // Safety: `Drop::drop` runs at most once and only when `into_inner` did
        // not consume `self`.
        let value = unsafe { ManuallyDrop::take(&mut self.value) };
        let was_tracked = self.tracked.swap(false, Ordering::AcqRel);
        if self.owner == ComOwner::current() {
            drop_detached_if_attached(value);
            if was_tracked {
                decrement_tracked_handle(&self.foreign_drops);
            }
        } else if thread::current().id() != self.owner.thread {
            enqueue_foreign_com_drop_with_slots(
                &self.foreign_drops,
                self.owner,
                value.into_raw(),
                Vec::new(),
                was_tracked,
            );
        } else {
            // Same OS thread, but the apartment has already torn down or changed.
            std::mem::forget(value);
            log_unsafe_native_owner_drop();
            if was_tracked {
                decrement_tracked_handle(&self.foreign_drops);
            }
        }
    }
}

/// Zero-`AddRef` invocation lease keeping a [`PyRawComSlot`] alive for the
/// duration of a detached native COM call.
pub(crate) struct RawComInvocationLease {
    _slot: Arc<PyRawComSlot>,
}

// Safety: holds only `Arc<PyRawComSlot>` which is `Send + Sync` and never
// holds any Python objects.
unsafe impl SameThreadNative for RawComInvocationLease {}

thread_local! {
    static COM_APARTMENT_RAW_COM_PTRS: RefCell<Vec<Weak<PyRawComReference>>> =
        const { RefCell::new(Vec::new()) };
}

fn track_raw_com_ref_if_in_apartment(reference: &Arc<PyRawComReference>) -> bool {
    if total_managed_apartment_depth() == 0 {
        return false;
    }
    COM_APARTMENT_RAW_COM_PTRS
        .try_with(|list| {
            if let Ok(mut list) = list.try_borrow_mut() {
                if list.len() >= 256 {
                    list.retain(|weak| weak.strong_count() > 0);
                }
                list.push(Arc::downgrade(reference));
                true
            } else {
                false
            }
        })
        .unwrap_or(false)
}

pub(crate) fn has_pending_apartment_raw_com_ptrs() -> bool {
    COM_APARTMENT_RAW_COM_PTRS
        .try_with(|list| list.try_borrow().is_ok_and(|entries| !entries.is_empty()))
        .unwrap_or(false)
}

/// Drain every live apartment-owned `PyRawComReference` (`DynComRawOwnedComPointer`
/// and `DetachedCom`/`ComBorrowed` raw pointers) on the current thread BEFORE
/// `CoUninitialize()` runs.
pub(crate) fn drain_com_apartment_raw_com_ptrs(py: Python<'_>) -> PyResult<bool> {
    let mut drained_any = drain_foreign_com_drops(Some(py)) > 0;
    for _ in 0..1024 {
        let batch = COM_APARTMENT_RAW_COM_PTRS
            .try_with(|list| {
                list.try_borrow_mut()
                    .map(|mut entries| std::mem::take(&mut *entries))
                    .map_err(|_| {
                        PyRuntimeError::new_err(
                            "COM apartment raw-pointer registry is already borrowed on this thread",
                        )
                    })
            })
            .map_err(|_| {
                PyRuntimeError::new_err(
                    "COM apartment raw-pointer registry is unavailable during thread teardown",
                )
            })??;
        if batch.is_empty() {
            if drain_foreign_com_drops(Some(py)) > 0 {
                drained_any = true;
            }
            return Ok(drained_any);
        }

        // Preflight: fail closed before releasing if any raw COM pointer has an
        // in-flight invocation lease or concurrent release.
        for weak in &batch {
            if let Some(reference) = weak.upgrade() {
                let busy = reference.releasing.load(Ordering::Acquire)
                    || reference
                        .value
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .slot
                        .as_ref()
                        .is_some_and(|slot| Arc::strong_count(slot) > 1);
                if busy {
                    let _ = COM_APARTMENT_RAW_COM_PTRS.try_with(|list| {
                        if let Ok(mut entries) = list.try_borrow_mut() {
                            entries.extend(batch);
                        }
                    });
                    return Err(PyRuntimeError::new_err(
                        "Cannot close ComApartment while a raw COM pointer invocation or release is in flight on this thread",
                    ));
                }
            }
        }

        let mut remaining_on_error: Vec<Weak<PyRawComReference>> = Vec::new();
        let mut first_error: Option<PyErr> = None;
        for weak in batch.into_iter().rev() {
            let Some(reference) = weak.upgrade() else {
                continue;
            };
            drained_any = true;
            if let Err(err) = reference.release_detached(py) {
                remaining_on_error.push(Arc::downgrade(&reference));
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
        }
        if let Some(err) = first_error {
            let _ = COM_APARTMENT_RAW_COM_PTRS.try_with(|list| {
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
        "COM apartment raw-pointer cleanup did not settle; retry on the owner thread.",
    ))
}

struct TransferReceipt {
    dispatch_state: Weak<AtomicU8>,
    slot_address: usize,
    com_address: usize,
}

struct PyRawComState {
    slot: Option<Arc<PyRawComSlot>>,
    last_transfer: Option<TransferReceipt>,
}

/// Shared apartment-bound raw COM ownership cell backing
/// [`DynComRawOwnedComPointer`], `RawPointerKind::ComBorrowed`,
/// `RawPointerKind::DetachedCom`, and `OwnedComStorage::RawCom`/`DetachedCom`.
pub(crate) struct PyRawComReference {
    owner: ComOwner,
    foreign_drops: Option<Arc<ForeignComDropQueue>>,
    value: Mutex<PyRawComState>,
    releasing: AtomicBool,
}

// Safety: active operations verify `owner.verify_current(...)`; `PyRawComSlot`
// handles cross-thread drops via `ForeignComDropQueue` without calling COM
// `Release` cross-apartment.
unsafe impl Send for PyRawComReference {}
unsafe impl Sync for PyRawComReference {}

struct ReleasingFlagReset<'a>(&'a AtomicBool);

impl Drop for ReleasingFlagReset<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl PyRawComReference {
    fn new(value: IUnknown) -> PyResult<Arc<Self>> {
        let owner = match ComOwner::require_initialized() {
            Ok(owner) => owner,
            Err(err) => {
                drop_detached_if_attached(value);
                return Err(err);
            }
        };
        Ok(Self::new_with_owner(value, owner))
    }

    fn new_with_owner(value: IUnknown, owner: ComOwner) -> Arc<Self> {
        let foreign_drops = current_thread_foreign_drops();
        let reference = Arc::new(Self {
            owner,
            foreign_drops: foreign_drops.clone(),
            value: Mutex::new(PyRawComState {
                slot: None,
                last_transfer: None,
            }),
            releasing: AtomicBool::new(false),
        });
        let tracked = track_raw_com_ref_if_in_apartment(&reference);
        let slot = PyRawComSlot::new(owner, value, foreign_drops, tracked);
        reference
            .value
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .slot = Some(slot);
        reference
    }

    fn lock_value(&self) -> PyResult<MutexGuard<'_, PyRawComState>> {
        self.value
            .lock()
            .map_err(|_| PyRuntimeError::new_err("Raw COM reference lock is poisoned"))
    }

    fn live_slot(&self, action: &str) -> PyResult<Arc<PyRawComSlot>> {
        self.owner.verify_current(action)?;
        self.lock_value()?.slot.as_ref().cloned().ok_or_else(|| {
            PyRuntimeError::new_err("Raw COM reference has been consumed or released")
        })
    }

    pub(crate) fn validate_live(&self) -> PyResult<()> {
        self.owner.verify_current("Raw COM reference use")?;
        if self.lock_value()?.slot.is_some() {
            Ok(())
        } else {
            Err(PyRuntimeError::new_err(
                "Raw COM reference has been consumed or released",
            ))
        }
    }

    pub(crate) fn address(&self) -> PyResult<usize> {
        self.owner.verify_current("Raw COM reference address")?;
        self.lock_value()?
            .slot
            .as_ref()
            .map(|slot| slot.value.as_raw() as usize)
            .ok_or_else(|| {
                PyRuntimeError::new_err("Raw COM reference has been consumed or released")
            })
    }

    pub(crate) fn acquire_invocation_lease(&self) -> PyResult<RawComInvocationLease> {
        self.live_slot("Raw COM invocation lease")
            .map(|slot| RawComInvocationLease { _slot: slot })
    }

    fn clone_value(&self, py: Python<'_>, action: &str) -> PyResult<IUnknown> {
        // Drop mutex BEFORE COM AddRef and execute AddRef strictly off-GIL.
        let slot = self.live_slot(action)?;
        Ok(detach_native(py, NativeSend(slot), |NativeSend(slot)| {
            let cloned = (*slot.value).clone();
            drop(slot);
            cloned
        }))
    }

    fn take_value(&self, py: Python<'_>, action: &str) -> PyResult<IUnknown> {
        self.owner.verify_current(action)?;
        let slot = {
            let mut state = self.lock_value()?;
            let slot = state.slot.take().ok_or_else(|| {
                PyRuntimeError::new_err("Raw COM reference has been consumed or released")
            })?;
            state.last_transfer = None;
            slot
        };
        match Arc::try_unwrap(slot) {
            Ok(slot) => Ok(slot.into_inner()),
            Err(slot) => {
                // Active invocation lease exists: acquire an independent `+1`
                // off-lock and off-GIL, then drop our `Arc` clone off-GIL.
                Ok(detach_native(py, NativeSend(slot), |NativeSend(slot)| {
                    let cloned = (*slot.value).clone();
                    drop(slot);
                    cloned
                }))
            }
        }
    }

    fn release_detached(&self, py: Python<'_>) -> PyResult<()> {
        self.owner
            .verify_current("DynComRawOwnedComPointer.release()")?;
        if self.releasing.swap(true, Ordering::AcqRel) {
            return Err(PyRuntimeError::new_err(
                "DynComRawOwnedComPointer.release() is already in progress",
            ));
        }
        let _reset = ReleasingFlagReset(&self.releasing);
        let slot = {
            let mut state = self.lock_value()?;
            state.last_transfer = None;
            state.slot.take()
        };
        if let Some(slot) = slot {
            detach_native(py, NativeSend(slot), drop);
        }
        Ok(())
    }

    fn released(&self) -> PyResult<bool> {
        self.owner
            .verify_current("DynComRawOwnedComPointer.is_released")?;
        Ok(self.lock_value()?.slot.is_none())
    }

    fn transfer_to_memory(
        &self,
        py: Python<'_>,
        memory: &dynwinrt::com::raw::RawAllocation,
        offset: usize,
        dispatch_state: Option<&DynComRawDispatchState>,
    ) -> PyResult<()> {
        if let Some(ds) = dispatch_state {
            ds.ensure_ready()?;
        }
        self.owner
            .verify_current("DynComRawOwnedComPointer.transfer_to()")?;
        let leased_slot = {
            let mut state = self.lock_value()?;
            let Some(slot) = state.slot.as_ref() else {
                return Err(PyRuntimeError::new_err(
                    "Raw COM reference has been consumed or released",
                ));
            };
            if Arc::strong_count(slot) == 1 {
                if let Some(ds) = dispatch_state {
                    ds.ensure_ready()?;
                }
                let slot_address = memory.pointer_address(offset).map_err(map_raw_error)?;
                let com_address = slot.value.as_raw() as usize;
                memory
                    .write_usize(offset, com_address)
                    .map_err(map_raw_error)?;
                let slot = state
                    .slot
                    .take()
                    .expect("validated live COM reference remains present");
                state.last_transfer = dispatch_state.map(|ds| TransferReceipt {
                    dispatch_state: Arc::downgrade(&ds.state),
                    slot_address,
                    com_address,
                });
                drop(state);
                match Arc::try_unwrap(slot) {
                    Ok(slot) => std::mem::forget(slot.into_inner()),
                    Err(_) => {
                        unreachable!(
                            "unique PyRawComSlot on owner thread cannot gain a lease under lock"
                        )
                    }
                }
                return Ok(());
            }
            Arc::clone(slot)
        };

        // An invocation lease is active: acquire the destination's `+1` COM
        // reference off-lock and off-GIL BEFORE publishing to memory or
        // disarming `self`.
        let transferred = detach_native(
            py,
            NativeSend(Arc::clone(&leased_slot)),
            |NativeSend(slot)| (*slot.value).clone(),
        );
        let result = {
            let mut state = self.lock_value()?;
            match state.slot.as_ref() {
                Some(current) if Arc::ptr_eq(current, &leased_slot) => {
                    let ready = match dispatch_state {
                        Some(ds) => ds.ensure_ready(),
                        None => Ok(()),
                    };
                    ready.and_then(|()| {
                        let slot_address = memory.pointer_address(offset).map_err(map_raw_error)?;
                        let com_address = transferred.as_raw() as usize;
                        memory
                            .write_usize(offset, com_address)
                            .map_err(map_raw_error)?;
                        state.last_transfer = dispatch_state.map(|ds| TransferReceipt {
                            dispatch_state: Arc::downgrade(&ds.state),
                            slot_address,
                            com_address,
                        });
                        Ok(state.slot.take())
                    })
                }
                _ => Err(PyRuntimeError::new_err(
                    "Raw COM reference has been consumed or released",
                )),
            }
        };
        match result {
            Ok(disarmed) => {
                std::mem::forget(transferred);
                detach_native(py, NativeSend((disarmed, leased_slot)), drop);
                Ok(())
            }
            Err(error) => {
                detach_native(py, NativeSend((transferred, leased_slot)), drop);
                Err(error)
            }
        }
    }

    fn rollback_transfer_from_memory(
        self: &Arc<Self>,
        dispatch_state: &DynComRawDispatchState,
        memory: &dynwinrt::com::raw::RawAllocation,
        offset: usize,
    ) -> PyResult<()> {
        self.owner
            .verify_current("DynComRaw._rollback_transfer()")?;
        let mut state = self.lock_value()?;
        if state.slot.is_some() {
            return Err(PyRuntimeError::new_err(
                "DynComRaw._rollback_transfer(): target DynComRawOwnedComPointer is already live",
            ));
        }
        let Some(receipt) = state.last_transfer.as_ref() else {
            return Err(PyRuntimeError::new_err(
                "DynComRaw._rollback_transfer(): target DynComRawOwnedComPointer has no dispatch-bound transfer to roll back",
            ));
        };
        // Verify exact dispatch-state identity BEFORE transitioning `READY -> ROLLED_BACK`
        // so an unrelated fresh `READY` state can neither authorize rollback nor
        // be mutated as a side effect.
        let matches_state = receipt
            .dispatch_state
            .upgrade()
            .is_some_and(|bound| Arc::ptr_eq(&bound, &dispatch_state.state));
        if !matches_state {
            return Err(PyRuntimeError::new_err(
                "DynComRaw._rollback_transfer(): dispatch state does not match the transfer's DynComRawDispatchState",
            ));
        }
        let slot_address = memory.pointer_address(offset).map_err(map_raw_error)?;
        if slot_address != receipt.slot_address {
            return Err(PyValueError::new_err(
                "DynComRaw._rollback_transfer(): memory slot does not match the destination of _transfer_for_dispatch()",
            ));
        }
        let address = memory.read_usize(offset).map_err(map_raw_error)?;
        if address == 0 {
            return Err(PyValueError::new_err(
                "DynComRaw._rollback_transfer(): cannot roll back from a null pointer slot",
            ));
        }
        if address != receipt.com_address {
            return Err(PyRuntimeError::new_err(
                "DynComRaw._rollback_transfer(): slot pointer no longer matches the transferred COM pointer",
            ));
        }
        // Atomically transition `READY -> ROLLED_BACK` (serializing against
        // `_invoke_all_tracked`'s `READY -> IN_FLIGHT`) or accept an already
        // `FAILED_PRE_DISPATCH` / `ROLLED_BACK` state; reject `IN_FLIGHT`/`ENTERED`.
        dispatch_state.claim_for_rollback()?;
        memory.write_usize(offset, 0).map_err(map_raw_error)?;
        state.last_transfer = None;
        // Safety: `_transfer_for_dispatch` moved one `+1` COM reference into
        // `memory` at `offset` bound to this exact `dispatch_state`, the slot
        // was verified against `receipt`, `dispatch_state` is now permanently
        // non-dispatchable (`ROLLED_BACK` or `FAILED_PRE_DISPATCH`), and the
        // slot was zeroed atomically under lock.
        let restored =
            unsafe { IUnknown::from_raw(std::ptr::with_exposed_provenance_mut::<c_void>(address)) };
        let tracked = track_raw_com_ref_if_in_apartment(self);
        let slot = PyRawComSlot::new(self.owner, restored, self.foreign_drops.clone(), tracked);
        state.slot = Some(slot);
        Ok(())
    }

    fn finalize_owner(&self) {
        let slot = match self.value.lock() {
            Ok(mut state) => {
                state.last_transfer = None;
                state.slot.take()
            }
            Err(poisoned) => {
                let mut state = poisoned.into_inner();
                state.last_transfer = None;
                state.slot.take()
            }
        };
        drop(slot);
    }
}

impl Drop for PyRawComReference {
    fn drop(&mut self) {
        let slot = match self.value.get_mut() {
            Ok(state) => {
                state.last_transfer = None;
                state.slot.take()
            }
            Err(poisoned) => {
                let state = poisoned.into_inner();
                state.last_transfer = None;
                state.slot.take()
            }
        };
        drop(slot);
    }
}

// ======================================================================
// Shared off-GIL COM QueryInterface & managed conversion helpers
// ======================================================================

/// Verify that the owning COM apartment did not change or tear down during a
/// synchronous `QueryInterface` call; if it did, quarantine `queried` rather
/// than invoking `Release()` or identity lookup on an invalid apartment.
fn verify_post_qi_apartment_off_gil(
    queried: IUnknown,
    expected: ComOwner,
) -> Result<IUnknown, DetachedComError> {
    if ComOwner::current() != expected {
        std::mem::forget(queried);
        log_unsafe_native_owner_drop();
        return Err(DetachedComError::Runtime(
            "COM apartment changed or was uninitialized during QueryInterface".to_owned(),
        ));
    }
    Ok(queried)
}

/// Query `value` for `target_iid` strictly off-GIL, consuming `value` on both
/// success and failure and capturing any COM error via [`DetachedComError`].
fn query_owned_com_value_off_gil(
    value: IUnknown,
    target_iid: &GUID,
    expected_owner: ComOwner,
) -> Result<IUnknown, DetachedComError> {
    let mut queried = std::ptr::null_mut();
    let hr = unsafe { value.query(target_iid, &mut queried) };
    if hr.is_err() {
        let err =
            DetachedComError::capture_windows_off_gil(dynwinrt::com::com_error_from_hresult(hr));
        if ComOwner::current() == expected_owner {
            if !queried.is_null() {
                drop(unsafe { IUnknown::from_raw(queried) });
            }
            drop(value);
        } else {
            std::mem::forget(value);
            log_unsafe_native_owner_drop();
        }
        return Err(err);
    }
    if ComOwner::current() != expected_owner {
        std::mem::forget(value);
        log_unsafe_native_owner_drop();
        return Err(DetachedComError::Runtime(
            "COM apartment changed or was uninitialized during QueryInterface".to_owned(),
        ));
    }
    drop(value);
    if queried.is_null() {
        return Err(DetachedComError::Runtime(
            "QueryInterface succeeded with a null interface pointer".to_owned(),
        ));
    }
    Ok(unsafe { IUnknown::from_raw(queried) })
}

fn clone_managed_com_value_detached(
    py: Python<'_>,
    value: &Bound<'_, DynComValue>,
    operation: &str,
) -> PyResult<IUnknown> {
    drain_foreign_com_drops(Some(py));
    let (raw_obj, pin, slot) = value.get().pin_receiver_with_context(operation)?;
    if slot.subsystem.is_some() {
        detach_native(py, (slot, pin), drop);
        return Err(PyValueError::new_err(format!(
            "{operation}: cannot detach a subsystem-dependent COM reference"
        )));
    }
    let res = detach_native(py, (RawComPtr(raw_obj), pin, slot), |(ptr, pin, slot)| {
        let out = (|| {
            let borrowed = unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(E_POINTER))
            })?;
            slot.ensure_tracked_idle_off_gil(borrowed)?;
            Ok::<IUnknown, dynwinrt::Error>(borrowed.clone())
        })()
        .map_err(DetachedComError::capture_off_gil);
        slot.release_while_pinned();
        drop(pin);
        out
    });
    res.map_err(DetachedComError::into_py_err)
}

fn query_managed_com_value_detached(
    py: Python<'_>,
    value: &Bound<'_, DynComValue>,
    target_iid: GUID,
    operation: &str,
) -> PyResult<IUnknown> {
    drain_foreign_com_drops(Some(py));
    let expected_owner = ComOwner::require_initialized()?;
    let (raw_obj, pin, slot) = value.get().pin_receiver_with_context(operation)?;
    if slot.subsystem.is_some() {
        detach_native(py, (slot, pin), drop);
        return Err(PyValueError::new_err(format!(
            "{operation}: cannot detach a subsystem-dependent COM reference"
        )));
    }
    let res = detach_native(
        py,
        (RawComPtr(raw_obj), pin, slot),
        move |(ptr, pin, slot)| {
            let out = (|| {
                let borrowed = unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                    DetachedComError::capture_windows_off_gil(windows::core::Error::from_hresult(
                        E_POINTER,
                    ))
                })?;
                slot.ensure_tracked_idle_off_gil(borrowed)
                    .map_err(DetachedComError::capture_off_gil)?;
                let mut queried = std::ptr::null_mut();
                let hr = unsafe { borrowed.query(&target_iid, &mut queried) };
                if hr.is_err() {
                    let err = DetachedComError::capture_windows_off_gil(
                        dynwinrt::com::com_error_from_hresult(hr),
                    );
                    if !queried.is_null() && ComOwner::current() == expected_owner {
                        drop(unsafe { IUnknown::from_raw(queried) });
                    }
                    return Err(err);
                }
                if queried.is_null() {
                    return Err(DetachedComError::Runtime(
                        "QueryInterface succeeded with a null interface pointer".to_owned(),
                    ));
                }
                verify_post_qi_apartment_off_gil(
                    unsafe { IUnknown::from_raw(queried) },
                    expected_owner,
                )
            })();
            slot.release_while_pinned();
            drop(pin);
            out
        },
    );
    res.map_err(DetachedComError::into_py_err)
}

// ======================================================================
// DynComRaw & DynComRawDispatchState
// ======================================================================

pub(crate) const DISPATCH_STATE_READY: u8 = 0;
pub(crate) const DISPATCH_STATE_IN_FLIGHT: u8 = 1;
pub(crate) const DISPATCH_STATE_ENTERED: u8 = 2;
pub(crate) const DISPATCH_STATE_FAILED_PRE_DISPATCH: u8 = 3;
pub(crate) const DISPATCH_STATE_ROLLED_BACK: u8 = 4;

/// Single-use internal dispatch-entry tracker used by generated `*Unsafe`
/// companions. Registered on `_com` only and excluded from
/// `dynwinrt.com.unsafe.__all__`.
#[pyclass(frozen, module = "dynwinrt.com.unsafe")]
pub struct DynComRawDispatchState {
    owner_thread: thread::ThreadId,
    state: Arc<AtomicU8>,
}

impl DynComRawDispatchState {
    fn ensure_owner_thread(&self, operation: &str) -> PyResult<()> {
        if thread::current().id() == self.owner_thread {
            Ok(())
        } else {
            Err(PyRuntimeError::new_err(format!(
                "{operation}: DynComRawDispatchState must be used on its creating OS thread"
            )))
        }
    }

    fn ensure_ready(&self) -> PyResult<()> {
        self.ensure_owner_thread("DynComRaw._transfer_for_dispatch()")?;
        if self.state.load(Ordering::Acquire) == DISPATCH_STATE_READY {
            Ok(())
        } else {
            Err(PyRuntimeError::new_err(
                "DynComRaw._transfer_for_dispatch(): DynComRawDispatchState is no longer ready",
            ))
        }
    }

    fn claim_for_rollback(&self) -> PyResult<()> {
        let mut current = self.state.load(Ordering::Acquire);
        loop {
            match current {
                DISPATCH_STATE_READY => match self.state.compare_exchange_weak(
                    DISPATCH_STATE_READY,
                    DISPATCH_STATE_ROLLED_BACK,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return Ok(()),
                    Err(observed) => current = observed,
                },
                DISPATCH_STATE_FAILED_PRE_DISPATCH | DISPATCH_STATE_ROLLED_BACK => return Ok(()),
                DISPATCH_STATE_IN_FLIGHT => {
                    return Err(PyRuntimeError::new_err(
                        "cannot roll back a COM pointer transfer while native dispatch is in flight",
                    ));
                }
                DISPATCH_STATE_ENTERED => {
                    return Err(PyRuntimeError::new_err(
                        "cannot roll back a COM pointer transfer after native dispatch entered",
                    ));
                }
                _ => {
                    return Err(PyRuntimeError::new_err("invalid DynComRawDispatchState"));
                }
            }
        }
    }
}

struct DispatchStateGuard(Arc<AtomicU8>);

impl Drop for DispatchStateGuard {
    fn drop(&mut self) {
        let _ = self.0.compare_exchange(
            DISPATCH_STATE_IN_FLIGHT,
            DISPATCH_STATE_FAILED_PRE_DISPATCH,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
}

#[link(name = "ole32")]
unsafe extern "system" {
    #[link_name = "CoGetContextToken"]
    fn raw_co_get_context_token(p_context_token: *mut usize) -> windows::core::HRESULT;
}

fn current_com_context_token() -> Option<usize> {
    let mut token: usize = 0;
    let hr = unsafe { raw_co_get_context_token(&mut token) };
    (hr == windows::Win32::Foundation::S_OK).then_some(token)
}

#[pyclass(frozen, module = "dynwinrt.com.unsafe")]
pub struct DynComRawApartmentGuard {
    owner: ComOwner,
    context_token: Option<usize>,
}

impl DynComRawApartmentGuard {
    pub(crate) fn capture_current() -> Self {
        Self {
            owner: ComOwner::current(),
            context_token: current_com_context_token(),
        }
    }
}

#[pymethods]
impl DynComRawApartmentGuard {
    fn matches_current(&self) -> bool {
        if self.owner.apartment == ApartmentCategory::Uninitialized {
            return false;
        }
        if self.owner != ComOwner::current() {
            return false;
        }
        matches!(
            (self.context_token, current_com_context_token()),
            (Some(expected), Some(current)) if expected == current
        )
    }
}

#[pyclass(frozen, module = "dynwinrt.com.unsafe")]
pub struct DynComRaw;

#[pymethods]
impl DynComRaw {
    #[staticmethod]
    fn pointer_size() -> usize {
        size_of::<usize>()
    }

    #[staticmethod]
    fn _capture_apartment_owner() -> DynComRawApartmentGuard {
        DynComRawApartmentGuard::capture_current()
    }

    #[staticmethod]
    fn _create_dispatch_state() -> DynComRawDispatchState {
        DynComRawDispatchState {
            owner_thread: thread::current().id(),
            state: Arc::new(AtomicU8::new(DISPATCH_STATE_READY)),
        }
    }

    #[staticmethod]
    fn _dispatch_entered(state: &DynComRawDispatchState) -> bool {
        state.state.load(Ordering::Acquire) == DISPATCH_STATE_ENTERED
    }

    #[staticmethod]
    fn _validate_exact_output_slot(memory: &DynComRawMemory) -> PyResult<()> {
        memory
            .allocation
            .validate_exact_output_slot()
            .map_err(map_raw_error)
    }

    #[staticmethod]
    #[pyo3(signature = (method, receiver, args, state))]
    fn _invoke_all_tracked(
        py: Python<'_>,
        method: &DynComMethodHandle,
        receiver: &Bound<'_, DynComValue>,
        args: Option<&Bound<'_, PyAny>>,
        state: &DynComRawDispatchState,
    ) -> PyResult<Vec<DynComValue>> {
        state.ensure_owner_thread("DynComRaw._invoke_all_tracked()")?;
        if state
            .state
            .compare_exchange(
                DISPATCH_STATE_READY,
                DISPATCH_STATE_IN_FLIGHT,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return Err(PyRuntimeError::new_err(
                "DynComRawDispatchState can only be used once",
            ));
        }
        let _guard = DispatchStateGuard(Arc::clone(&state.state));
        method.invoke_all_tracked_impl(py, receiver, args, Arc::clone(&state.state))
    }

    #[staticmethod]
    #[pyo3(signature = (state, owner, slot, offset = StrictUsizeArg::ZERO))]
    fn _transfer_for_dispatch(
        py: Python<'_>,
        state: &DynComRawDispatchState,
        owner: &DynComRawOwnedComPointer,
        slot: &DynComRawMemory,
        offset: StrictUsizeArg,
    ) -> PyResult<()> {
        state.ensure_owner_thread("DynComRaw._transfer_for_dispatch()")?;
        drain_foreign_com_drops(Some(py));
        owner
            .state
            .transfer_to_memory(py, &slot.allocation, offset.0, Some(state))
    }

    #[staticmethod]
    #[pyo3(signature = (state, owner, slot, offset = StrictUsizeArg::ZERO))]
    fn _rollback_transfer(
        state: &DynComRawDispatchState,
        owner: &DynComRawOwnedComPointer,
        slot: &DynComRawMemory,
        offset: StrictUsizeArg,
    ) -> PyResult<()> {
        state.ensure_owner_thread("DynComRaw._rollback_transfer()")?;
        owner
            .state
            .rollback_transfer_from_memory(state, &slot.allocation, offset.0)
    }
}

// ======================================================================
// DynComRawCleanup
// ======================================================================

/// Tracks active physical `[start, end)` byte intervals currently executing
/// off-GIL in-place cleanup (`VariantClear`, `PropVariantClear`,
/// `ReleaseStgMedium`) so neither concurrent free-threaded callers nor
/// same-thread reentrant COM `Release()` callbacks (even via slices, parent
/// views, or newly created `DynComRawPointer`s) can double-clear overlapping
/// native storage.
static ACTIVE_IN_PLACE_CLEANUP_SPANS: LazyLock<Mutex<Vec<(usize, usize)>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

struct InPlaceCleanupSpanGuard {
    span: (usize, usize),
}

impl InPlaceCleanupSpanGuard {
    fn acquire(start: usize, size: usize, operation: &str) -> PyResult<Self> {
        let end = start.checked_add(size).ok_or_else(|| {
            PyOverflowError::new_err(format!("{operation}(): cleanup byte range overflowed"))
        })?;
        let mut active = ACTIVE_IN_PLACE_CLEANUP_SPANS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if active.iter().any(|&(a, b)| start < b && a < end) {
            return Err(PyRuntimeError::new_err(format!(
                "{operation}(): overlapping in-place cleanup is already in progress for this memory range"
            )));
        }
        active.push((start, end));
        Ok(Self { span: (start, end) })
    }
}

impl Drop for InPlaceCleanupSpanGuard {
    fn drop(&mut self) {
        let mut active = ACTIVE_IN_PLACE_CLEANUP_SPANS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(pos) = active.iter().rposition(|&s| s == self.span) {
            active.swap_remove(pos);
        }
    }
}

#[pyclass(frozen, module = "dynwinrt.com.unsafe")]
pub struct DynComRawCleanup;

/// Run a pointer-consuming cleanup strictly off-GIL with atomic in-flight
/// reservation (`External(addr) -> Cleaning(addr) -> Consumed` on success, or
/// restored to `External(addr)` on failure so the caller can retry without any
/// free-threaded double-free window).
fn cleanup_external_pointer_detached(
    py: Python<'_>,
    pointer: &DynComRawPointer,
    operation: &str,
    cleanup: impl FnOnce(usize) -> windows::core::Result<()> + Send,
) -> PyResult<()> {
    let address = pointer.begin_external_cleanup(operation)?;
    struct RollbackGuard<'a> {
        pointer: &'a DynComRawPointer,
        committed: bool,
    }
    impl Drop for RollbackGuard<'_> {
        fn drop(&mut self) {
            if !self.committed {
                self.pointer.abort_external_cleanup();
            }
        }
    }
    let mut guard = RollbackGuard {
        pointer,
        committed: false,
    };
    let result = detach_native(py, (), move |_| {
        cleanup(address).map_err(DetachedComError::capture_windows_off_gil)
    });
    match result {
        Ok(()) => {
            pointer.commit_external_cleanup();
            guard.committed = true;
            Ok(())
        }
        Err(error) => {
            // `guard` restores `External(address)` on drop, preserving retryability.
            drop(guard);
            Err(error.into_py_err())
        }
    }
}

fn cleanup_in_place_memory_detached<T>(
    py: Python<'_>,
    allocation: Arc<dynwinrt::com::raw::RawAllocation>,
    offset: usize,
    operation: &str,
    cleanup: impl FnOnce(
        &dynwinrt::com::raw::RawAllocation,
        usize,
    ) -> Result<(), dynwinrt::com::raw::RawCleanupError>
    + Send,
) -> PyResult<()> {
    // Validate owner thread, live backing, bounds, and alignment and obtain a
    // physical lease BEFORE registering the span so backing memory cannot
    // deallocate or be reused at the same address while cleanup is active.
    // Keep `_lease` alive until AFTER `_span_guard` drops (reverse declaration
    // order) so the address range cannot be reallocated while still registered.
    let (typed_ptr, _lease) = allocation
        .acquire_aligned_lease::<T>(offset)
        .map_err(map_raw_error)?;
    let _span_guard =
        InPlaceCleanupSpanGuard::acquire(typed_ptr as usize, size_of::<T>(), operation)?;
    let result = detach_native(py, NativeSend(allocation), move |NativeSend(allocation)| {
        cleanup(&allocation, offset).map_err(DetachedRawCleanupError::from_cleanup_error_off_gil)
    });
    drop(_span_guard);
    drop(_lease);
    result.map_err(DetachedRawCleanupError::into_py_err)
}

fn cleanup_in_place_target_detached<T>(
    py: Python<'_>,
    target: &Bound<'_, PyAny>,
    offset: Option<&Bound<'_, PyAny>>,
    operation: &str,
    cleanup_in_memory: impl FnOnce(
        &dynwinrt::com::raw::RawAllocation,
        usize,
    ) -> Result<(), dynwinrt::com::raw::RawCleanupError>
    + Send,
    cleanup_raw_ptr: impl FnOnce(*mut c_void) -> windows::core::Result<()> + Send,
) -> PyResult<()> {
    if let Ok(memory) = target.cast::<DynComRawMemory>() {
        let offset = match offset {
            Some(v) => parse_usize(v, "offset")?,
            None => 0,
        };
        return cleanup_in_place_memory_detached::<T>(
            py,
            Arc::clone(&memory.get().allocation),
            offset,
            operation,
            cleanup_in_memory,
        );
    }
    if let Ok(pointer) = target.cast::<DynComRawPointer>() {
        if offset.is_some() {
            return Err(PyTypeError::new_err(format!(
                "{operation}() does not accept an offset when given a DynComRawPointer"
            )));
        }
        enum ResolvedTarget {
            Owned {
                allocation: Arc<dynwinrt::com::raw::RawAllocation>,
                offset: usize,
            },
            External(usize),
        }
        let pointer_ref = pointer.get();
        let resolved = {
            let mut kind = pointer_ref.lock_kind()?;
            match &*kind {
                RawPointerKind::Owned { allocation, offset } => ResolvedTarget::Owned {
                    allocation: Arc::clone(allocation),
                    offset: *offset,
                },
                RawPointerKind::External(addr) => {
                    let addr = *addr;
                    if addr == 0 || !addr.is_multiple_of(align_of::<T>()) {
                        return Err(PyValueError::new_err(format!(
                            "{operation}(): pointer must be non-null and aligned to {} bytes",
                            align_of::<T>()
                        )));
                    }
                    // Reserve the external pointer atomically BEFORE releasing
                    // the mutex so concurrent threads or reentrant COM callbacks
                    // observe `Cleaning` and fail closed instead of double-clearing.
                    *kind = RawPointerKind::Cleaning(addr);
                    ResolvedTarget::External(addr)
                }
                RawPointerKind::Cleaning(_) => {
                    return Err(PyRuntimeError::new_err(format!(
                        "{operation}(): raw pointer is currently being cleaned up or consumed"
                    )));
                }
                RawPointerKind::Consumed => {
                    return Err(PyRuntimeError::new_err(format!(
                        "{operation}(): raw pointer has already been consumed"
                    )));
                }
                RawPointerKind::ComBorrowed(_) | RawPointerKind::DetachedCom(_) => {
                    return Err(PyValueError::new_err(format!(
                        "{operation}(): expected raw memory or an external pointer, not a COM interface pointer"
                    )));
                }
            }
        };
        return match resolved {
            ResolvedTarget::Owned { allocation, offset } => cleanup_in_place_memory_detached::<T>(
                py,
                allocation,
                offset,
                operation,
                cleanup_in_memory,
            ),
            ResolvedTarget::External(address) => {
                // In-place cleanup empties the payload without freeing the
                // container pointer itself; unconditionally restore `External`
                // on exit (success, error, or unwind) once off-GIL work finishes.
                struct ExternalInPlaceGuard<'a>(&'a DynComRawPointer);
                impl Drop for ExternalInPlaceGuard<'_> {
                    fn drop(&mut self) {
                        self.0.abort_external_cleanup();
                    }
                }
                let _ext_guard = ExternalInPlaceGuard(pointer_ref);
                let _span_guard =
                    InPlaceCleanupSpanGuard::acquire(address, size_of::<T>(), operation)?;
                let ptr = std::ptr::with_exposed_provenance_mut::<c_void>(address);
                let result = detach_native(py, RawComPtr(ptr), move |raw| {
                    cleanup_raw_ptr(raw.0).map_err(DetachedComError::capture_windows_off_gil)
                });
                drop(_span_guard);
                drop(_ext_guard);
                result.map_err(DetachedComError::into_py_err)
            }
        };
    }
    Err(PyTypeError::new_err(format!(
        "{operation}() requires a DynComRawMemory or DynComRawPointer, not {}",
        target.get_type().name()?
    )))
}

#[pymethods]
impl DynComRawCleanup {
    #[staticmethod]
    fn co_task_mem_free(py: Python<'_>, pointer: &DynComRawPointer) -> PyResult<()> {
        cleanup_external_pointer_detached(py, pointer, "co_task_mem_free", |address| unsafe {
            dynwinrt::com::raw::co_task_mem_free(address)
        })
    }

    #[staticmethod]
    fn local_free(py: Python<'_>, pointer: &DynComRawPointer) -> PyResult<()> {
        cleanup_external_pointer_detached(py, pointer, "local_free", |address| unsafe {
            dynwinrt::com::raw::local_free(address)
        })
    }

    #[staticmethod]
    fn global_free(py: Python<'_>, pointer: &DynComRawPointer) -> PyResult<()> {
        cleanup_external_pointer_detached(py, pointer, "global_free", |address| unsafe {
            dynwinrt::com::raw::global_free(address)
        })
    }

    #[staticmethod]
    fn sys_free_string(py: Python<'_>, pointer: &DynComRawPointer) -> PyResult<()> {
        cleanup_external_pointer_detached(py, pointer, "sys_free_string", |address| unsafe {
            dynwinrt::com::raw::sys_free_string(address)
        })
    }

    #[staticmethod]
    fn safe_array_destroy(py: Python<'_>, pointer: &DynComRawPointer) -> PyResult<()> {
        cleanup_external_pointer_detached(py, pointer, "safe_array_destroy", |address| unsafe {
            dynwinrt::com::raw::safe_array_destroy(address)
        })
    }

    #[staticmethod]
    #[pyo3(signature = (target, offset=None))]
    fn variant_clear(
        py: Python<'_>,
        target: &Bound<'_, PyAny>,
        offset: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        cleanup_in_place_target_detached::<VARIANT>(
            py,
            target,
            offset,
            "variant_clear",
            |memory, offset| unsafe { dynwinrt::com::raw::variant_clear_in(memory, offset) },
            |ptr| unsafe { dynwinrt::com::raw::variant_clear(ptr) },
        )
    }

    #[staticmethod]
    #[pyo3(signature = (memory, offset = StrictUsizeArg::ZERO))]
    fn variant_clear_in(
        py: Python<'_>,
        memory: &DynComRawMemory,
        offset: StrictUsizeArg,
    ) -> PyResult<()> {
        cleanup_in_place_memory_detached::<VARIANT>(
            py,
            Arc::clone(&memory.allocation),
            offset.0,
            "variant_clear_in",
            |allocation, offset| unsafe {
                dynwinrt::com::raw::variant_clear_in(allocation, offset)
            },
        )
    }

    #[staticmethod]
    #[pyo3(signature = (target, offset=None))]
    fn prop_variant_clear(
        py: Python<'_>,
        target: &Bound<'_, PyAny>,
        offset: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        cleanup_in_place_target_detached::<PROPVARIANT>(
            py,
            target,
            offset,
            "prop_variant_clear",
            |memory, offset| unsafe { dynwinrt::com::raw::prop_variant_clear_in(memory, offset) },
            |ptr| unsafe { dynwinrt::com::raw::prop_variant_clear(ptr) },
        )
    }

    #[staticmethod]
    #[pyo3(signature = (memory, offset = StrictUsizeArg::ZERO))]
    fn prop_variant_clear_in(
        py: Python<'_>,
        memory: &DynComRawMemory,
        offset: StrictUsizeArg,
    ) -> PyResult<()> {
        cleanup_in_place_memory_detached::<PROPVARIANT>(
            py,
            Arc::clone(&memory.allocation),
            offset.0,
            "prop_variant_clear_in",
            |allocation, offset| unsafe {
                dynwinrt::com::raw::prop_variant_clear_in(allocation, offset)
            },
        )
    }

    #[staticmethod]
    #[pyo3(signature = (target, offset=None))]
    fn release_stg_medium(
        py: Python<'_>,
        target: &Bound<'_, PyAny>,
        offset: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        cleanup_in_place_target_detached::<STGMEDIUM>(
            py,
            target,
            offset,
            "release_stg_medium",
            |memory, offset| unsafe { dynwinrt::com::raw::release_stg_medium_in(memory, offset) },
            |ptr| unsafe { dynwinrt::com::raw::release_stg_medium(ptr) },
        )
    }

    #[staticmethod]
    #[pyo3(signature = (memory, offset = StrictUsizeArg::ZERO))]
    fn release_stg_medium_in(
        py: Python<'_>,
        memory: &DynComRawMemory,
        offset: StrictUsizeArg,
    ) -> PyResult<()> {
        cleanup_in_place_memory_detached::<STGMEDIUM>(
            py,
            Arc::clone(&memory.allocation),
            offset.0,
            "release_stg_medium_in",
            |allocation, offset| unsafe {
                dynwinrt::com::raw::release_stg_medium_in(allocation, offset)
            },
        )
    }

    #[staticmethod]
    fn close_handle(py: Python<'_>, pointer: &DynComRawPointer) -> PyResult<()> {
        cleanup_external_pointer_detached(py, pointer, "close_handle", |address| unsafe {
            dynwinrt::com::raw::close_handle(address)
        })
    }

    #[staticmethod]
    fn reg_close_key(py: Python<'_>, pointer: &DynComRawPointer) -> PyResult<()> {
        cleanup_external_pointer_detached(py, pointer, "reg_close_key", |address| unsafe {
            dynwinrt::com::raw::reg_close_key(address)
        })
    }

    #[staticmethod]
    fn delete_object(py: Python<'_>, pointer: &DynComRawPointer) -> PyResult<()> {
        cleanup_external_pointer_detached(py, pointer, "delete_object", |address| unsafe {
            dynwinrt::com::raw::delete_object(address)
        })
    }

    #[staticmethod]
    fn destroy_icon(py: Python<'_>, pointer: &DynComRawPointer) -> PyResult<()> {
        cleanup_external_pointer_detached(py, pointer, "destroy_icon", |address| unsafe {
            dynwinrt::com::raw::destroy_icon(address)
        })
    }

    #[staticmethod]
    fn destroy_menu(py: Python<'_>, pointer: &DynComRawPointer) -> PyResult<()> {
        cleanup_external_pointer_detached(py, pointer, "destroy_menu", |address| unsafe {
            dynwinrt::com::raw::destroy_menu(address)
        })
    }

    #[staticmethod]
    fn delete_dc(py: Python<'_>, pointer: &DynComRawPointer) -> PyResult<()> {
        cleanup_external_pointer_detached(py, pointer, "delete_dc", |address| unsafe {
            dynwinrt::com::raw::delete_dc(address)
        })
    }
}

// ======================================================================
// DynComRawMemory
// ======================================================================

#[pyclass(frozen, module = "dynwinrt.com.unsafe")]
pub struct DynComRawMemory {
    pub(crate) allocation: Arc<dynwinrt::com::raw::RawAllocation>,
}

#[pymethods]
impl DynComRawMemory {
    #[staticmethod]
    #[pyo3(signature = (size, alignment=None))]
    fn allocate(size: &Bound<'_, PyAny>, alignment: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let size = parse_usize(size, "size")?;
        let alignment = alignment
            .map(|value| parse_usize(value, "alignment"))
            .transpose()?
            .unwrap_or(align_of::<usize>());
        dynwinrt::com::raw::RawAllocation::allocate(size, alignment)
            .map(|allocation| Self { allocation })
            .map_err(map_raw_error)
    }

    #[staticmethod]
    #[pyo3(signature = (count, element_size, alignment=None))]
    fn allocate_array(
        count: &Bound<'_, PyAny>,
        element_size: &Bound<'_, PyAny>,
        alignment: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let count = parse_usize(count, "count")?;
        let element_size = parse_usize(element_size, "element_size")?;
        let alignment = alignment
            .map(|value| parse_usize(value, "alignment"))
            .transpose()?;
        dynwinrt::com::raw::RawAllocation::allocate_array(count, element_size, alignment)
            .map(|allocation| Self { allocation })
            .map_err(map_raw_error)
    }

    #[staticmethod]
    fn from_unsafe_address(
        address: &Bound<'_, PyAny>,
        size: &Bound<'_, PyAny>,
        alignment: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let address = parse_usize(address, "address")?;
        let size = parse_usize(size, "size")?;
        let alignment = parse_usize(alignment, "alignment")?;
        // Safety: explicit Python `dynwinrt.com.unsafe` host boundary — callers
        // of `from_unsafe_address()` guarantee `[address, address + size)` stays
        // live, aligned, initialized for reads, and data-race-free across this
        // view and all derived slices/leases.
        unsafe {
            dynwinrt::com::raw::RawAllocation::external(
                address,
                size,
                alignment,
                "DynComRawMemory.from_unsafe_address()",
            )
        }
        .map(|allocation| Self { allocation })
        .map_err(map_raw_error)
    }

    #[staticmethod]
    fn from_unsafe_pointer(
        pointer: &DynComRawPointer,
        size: &Bound<'_, PyAny>,
        alignment: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let size = parse_usize(size, "size")?;
        let alignment = parse_usize(alignment, "alignment")?;
        let address = pointer.resolve_address_for_external_view(size)?;
        // Safety: explicit Python `dynwinrt.com.unsafe` host boundary — callers
        // of `from_unsafe_pointer()` guarantee `[address, address + size)` stays
        // live, aligned, initialized for reads, and data-race-free across this
        // view and all derived slices/leases.
        unsafe {
            dynwinrt::com::raw::RawAllocation::external(
                address,
                size,
                alignment,
                "DynComRawMemory.from_unsafe_pointer()",
            )
        }
        .map(|allocation| Self { allocation })
        .map_err(map_raw_error)
    }

    #[pyo3(signature = (offset, size, alignment=None))]
    fn slice(
        &self,
        offset: &Bound<'_, PyAny>,
        size: &Bound<'_, PyAny>,
        alignment: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let offset = parse_usize(offset, "offset")?;
        let size = parse_usize(size, "size")?;
        let alignment = alignment
            .map(|value| parse_usize(value, "alignment"))
            .transpose()?;
        self.allocation
            .slice(offset, size, alignment)
            .map(|allocation| Self { allocation })
            .map_err(map_raw_error)
    }

    #[pyo3(signature = (offset = StrictUsizeArg::ZERO))]
    fn pointer(&self, offset: StrictUsizeArg) -> PyResult<DynComRawPointer> {
        self.allocation
            .pointer_address(offset.0)
            .map_err(map_raw_error)?;
        Ok(DynComRawPointer {
            kind: Mutex::new(RawPointerKind::Owned {
                allocation: Arc::clone(&self.allocation),
                offset: offset.0,
            }),
        })
    }

    #[getter]
    fn size(&self) -> usize {
        self.allocation.size()
    }

    #[getter]
    fn alignment(&self) -> usize {
        self.allocation.alignment()
    }

    #[getter]
    fn is_released(&self) -> PyResult<bool> {
        self.allocation.released().map_err(map_raw_error)
    }

    fn read_bytes<'py>(
        &self,
        py: Python<'py>,
        offset: &Bound<'_, PyAny>,
        length: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let offset = parse_usize(offset, "offset")?;
        let length = parse_usize(length, "length")?;
        let bytes = self
            .allocation
            .read_bytes(offset, length)
            .map_err(map_raw_error)?;
        Ok(PyBytes::new(py, &bytes))
    }

    fn write_bytes(&self, offset: &Bound<'_, PyAny>, data: &Bound<'_, PyAny>) -> PyResult<()> {
        let offset = parse_usize(offset, "offset")?;
        // Snapshot inside a free-threaded critical section (`with_critical_section`
        // / `with_critical_section2`) so concurrent mutation of `bytearray` or
        // `memoryview` cannot race with the native write.
        let bytes = snapshot_bytes_like(data, "DynComRawMemory.write_bytes()")?;
        self.allocation
            .write_bytes(offset, &bytes)
            .map_err(map_raw_error)
    }

    fn read_i8(&self, offset: &Bound<'_, PyAny>) -> PyResult<i8> {
        let offset = parse_usize(offset, "offset")?;
        self.allocation
            .read_native(offset)
            .map(i8::from_ne_bytes)
            .map_err(map_raw_error)
    }

    fn write_i8(&self, offset: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let offset = parse_usize(offset, "offset")?;
        let value = parse_i8(value, "value")?;
        self.allocation
            .write_native(offset, value.to_ne_bytes())
            .map_err(map_raw_error)
    }

    fn read_u8(&self, offset: &Bound<'_, PyAny>) -> PyResult<u8> {
        let offset = parse_usize(offset, "offset")?;
        self.allocation
            .read_native(offset)
            .map(u8::from_ne_bytes)
            .map_err(map_raw_error)
    }

    fn write_u8(&self, offset: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let offset = parse_usize(offset, "offset")?;
        let value = parse_u8(value, "value")?;
        self.allocation
            .write_native(offset, value.to_ne_bytes())
            .map_err(map_raw_error)
    }

    fn read_i16(&self, offset: &Bound<'_, PyAny>) -> PyResult<i16> {
        let offset = parse_usize(offset, "offset")?;
        self.allocation
            .read_native(offset)
            .map(i16::from_ne_bytes)
            .map_err(map_raw_error)
    }

    fn write_i16(&self, offset: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let offset = parse_usize(offset, "offset")?;
        let value = parse_i16(value, "value")?;
        self.allocation
            .write_native(offset, value.to_ne_bytes())
            .map_err(map_raw_error)
    }

    fn read_u16(&self, offset: &Bound<'_, PyAny>) -> PyResult<u16> {
        let offset = parse_usize(offset, "offset")?;
        self.allocation
            .read_native(offset)
            .map(u16::from_ne_bytes)
            .map_err(map_raw_error)
    }

    fn write_u16(&self, offset: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let offset = parse_usize(offset, "offset")?;
        let value = parse_u16(value, "value")?;
        self.allocation
            .write_native(offset, value.to_ne_bytes())
            .map_err(map_raw_error)
    }

    fn read_i32(&self, offset: &Bound<'_, PyAny>) -> PyResult<i32> {
        let offset = parse_usize(offset, "offset")?;
        self.allocation
            .read_native(offset)
            .map(i32::from_ne_bytes)
            .map_err(map_raw_error)
    }

    fn write_i32(&self, offset: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let offset = parse_usize(offset, "offset")?;
        let value = parse_i32(value, "value")?;
        self.allocation
            .write_native(offset, value.to_ne_bytes())
            .map_err(map_raw_error)
    }

    fn read_u32(&self, offset: &Bound<'_, PyAny>) -> PyResult<u32> {
        let offset = parse_usize(offset, "offset")?;
        self.allocation
            .read_native(offset)
            .map(u32::from_ne_bytes)
            .map_err(map_raw_error)
    }

    fn write_u32(&self, offset: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let offset = parse_usize(offset, "offset")?;
        let value = parse_u32(value, "value")?;
        self.allocation
            .write_native(offset, value.to_ne_bytes())
            .map_err(map_raw_error)
    }

    fn read_i64(&self, offset: &Bound<'_, PyAny>) -> PyResult<i64> {
        let offset = parse_usize(offset, "offset")?;
        self.allocation
            .read_native(offset)
            .map(i64::from_ne_bytes)
            .map_err(map_raw_error)
    }

    fn write_i64(&self, offset: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let offset = parse_usize(offset, "offset")?;
        let value = parse_i64(value, "value")?;
        self.allocation
            .write_native(offset, value.to_ne_bytes())
            .map_err(map_raw_error)
    }

    fn read_u64(&self, offset: &Bound<'_, PyAny>) -> PyResult<u64> {
        let offset = parse_usize(offset, "offset")?;
        self.allocation
            .read_native(offset)
            .map(u64::from_ne_bytes)
            .map_err(map_raw_error)
    }

    fn write_u64(&self, offset: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let offset = parse_usize(offset, "offset")?;
        let value = parse_u64(value, "value")?;
        self.allocation
            .write_native(offset, value.to_ne_bytes())
            .map_err(map_raw_error)
    }

    fn read_isize(&self, offset: &Bound<'_, PyAny>) -> PyResult<isize> {
        let offset = parse_usize(offset, "offset")?;
        #[cfg(target_pointer_width = "64")]
        let value = self
            .allocation
            .read_native(offset)
            .map(i64::from_ne_bytes)
            .map(|v| v as isize);
        #[cfg(target_pointer_width = "32")]
        let value = self
            .allocation
            .read_native(offset)
            .map(i32::from_ne_bytes)
            .map(|v| v as isize);
        value.map_err(map_raw_error)
    }

    fn write_isize(&self, offset: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let offset = parse_usize(offset, "offset")?;
        let value = parse_isize(value, "value")?;
        self.allocation
            .write_native(offset, value.to_ne_bytes())
            .map_err(map_raw_error)
    }

    fn read_usize(&self, offset: &Bound<'_, PyAny>) -> PyResult<usize> {
        let offset = parse_usize(offset, "offset")?;
        self.allocation.read_usize(offset).map_err(map_raw_error)
    }

    fn write_usize(&self, offset: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let offset = parse_usize(offset, "offset")?;
        let value = parse_usize(value, "value")?;
        self.allocation
            .write_usize(offset, value)
            .map_err(map_raw_error)
    }

    fn read_f32(&self, offset: &Bound<'_, PyAny>) -> PyResult<f64> {
        let offset = parse_usize(offset, "offset")?;
        self.allocation
            .read_native(offset)
            .map(f32::from_ne_bytes)
            .map(f64::from)
            .map_err(map_raw_error)
    }

    fn write_f32(&self, offset: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let offset = parse_usize(offset, "offset")?;
        let value = parse_f32_strict(value, "value")?;
        self.allocation
            .write_native(offset, value.to_ne_bytes())
            .map_err(map_raw_error)
    }

    fn read_f64(&self, offset: &Bound<'_, PyAny>) -> PyResult<f64> {
        let offset = parse_usize(offset, "offset")?;
        self.allocation
            .read_native(offset)
            .map(f64::from_ne_bytes)
            .map_err(map_raw_error)
    }

    fn write_f64(&self, offset: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let offset = parse_usize(offset, "offset")?;
        let value = parse_f64_strict(value, "value")?;
        self.allocation
            .write_native(offset, value.to_ne_bytes())
            .map_err(map_raw_error)
    }

    fn read_pointer(&self, offset: &Bound<'_, PyAny>) -> PyResult<DynComRawPointer> {
        let offset = parse_usize(offset, "offset")?;
        let bits = self.allocation.read_usize(offset).map_err(map_raw_error)?;
        Ok(DynComRawPointer {
            kind: Mutex::new(RawPointerKind::External(bits)),
        })
    }

    fn write_pointer(&self, offset: &Bound<'_, PyAny>, pointer: &DynComRawPointer) -> PyResult<()> {
        let offset = parse_usize(offset, "offset")?;
        let bits = pointer.address_bits()?;
        self.allocation
            .write_usize(offset, bits)
            .map_err(map_raw_error)
    }

    fn release(&self) -> PyResult<()> {
        self.allocation.release().map_err(map_raw_error)
    }

    #[pyo3(signature = (allow_cross_thread = false))]
    fn _invalidate_for_owner_cleanup(&self, allow_cross_thread: bool) -> PyResult<()> {
        self.allocation
            .invalidate_external_if_unleased(allow_cross_thread)
            .map_err(map_raw_error)
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        slf.borrow(py)
            .allocation
            .validate_live()
            .map_err(map_raw_error)?;
        Ok(slf)
    }

    fn __exit__(
        &self,
        py: Python<'_>,
        _exc_type: &Bound<'_, PyAny>,
        exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        match self.allocation.release().map_err(map_raw_error) {
            Ok(()) => Ok(false),
            Err(cleanup_error) => append_exit_cause(py, exc_value, cleanup_error),
        }
    }

    fn __repr__(&self) -> String {
        let released = self.allocation.released().ok();
        match released {
            Some(flag) => format!(
                "DynComRawMemory(size={}, alignment={}, is_released={})",
                self.allocation.size(),
                self.allocation.alignment(),
                if flag { "True" } else { "False" }
            ),
            None => format!(
                "DynComRawMemory(size={}, alignment={}, is_released=<foreign-thread>)",
                self.allocation.size(),
                self.allocation.alignment(),
            ),
        }
    }
}

// ======================================================================
// DynComRawPointer
// ======================================================================

enum RawPointerKind {
    Owned {
        allocation: Arc<dynwinrt::com::raw::RawAllocation>,
        offset: usize,
    },
    ComBorrowed(Arc<PyRawComReference>),
    DetachedCom(Arc<PyRawComReference>),
    External(usize),
    /// Exclusively reserved while an off-GIL cleanup runs on this pointer.
    Cleaning(usize),
    Consumed,
}

#[pyclass(frozen, module = "dynwinrt.com.unsafe")]
pub struct DynComRawPointer {
    kind: Mutex<RawPointerKind>,
}

impl DynComRawPointer {
    fn lock_kind(&self) -> PyResult<MutexGuard<'_, RawPointerKind>> {
        self.kind
            .lock()
            .map_err(|_| PyRuntimeError::new_err("Raw pointer lock is poisoned"))
    }

    fn address_bits(&self) -> PyResult<usize> {
        // Clone inner Arc under `self.kind` lock and release `self.kind` before
        // locking `RawAllocation::storage` or `PyRawComReference::value`.
        enum Snapshot {
            Owned {
                allocation: Arc<dynwinrt::com::raw::RawAllocation>,
                offset: usize,
            },
            Com(Arc<PyRawComReference>),
            External(usize),
        }
        let snapshot = {
            let kind = self.lock_kind()?;
            match &*kind {
                RawPointerKind::Owned { allocation, offset } => Snapshot::Owned {
                    allocation: Arc::clone(allocation),
                    offset: *offset,
                },
                RawPointerKind::ComBorrowed(state) | RawPointerKind::DetachedCom(state) => {
                    Snapshot::Com(Arc::clone(state))
                }
                RawPointerKind::External(address) => Snapshot::External(*address),
                RawPointerKind::Cleaning(_) => {
                    return Err(PyRuntimeError::new_err(
                        "Raw pointer is currently being cleaned up or consumed",
                    ));
                }
                RawPointerKind::Consumed => {
                    return Err(PyRuntimeError::new_err("Raw pointer has been consumed"));
                }
            }
        };
        match snapshot {
            Snapshot::Owned { allocation, offset } => {
                allocation.pointer_address(offset).map_err(map_raw_error)
            }
            Snapshot::Com(state) => state.address(),
            Snapshot::External(address) => Ok(address),
        }
    }

    fn resolve_address_for_external_view(&self, size: usize) -> PyResult<usize> {
        enum Snapshot {
            Owned {
                allocation: Arc<dynwinrt::com::raw::RawAllocation>,
                offset: usize,
            },
            Com(Arc<PyRawComReference>),
            External(usize),
        }
        let snapshot = {
            let kind = self.lock_kind()?;
            match &*kind {
                RawPointerKind::Owned { allocation, offset } => Snapshot::Owned {
                    allocation: Arc::clone(allocation),
                    offset: *offset,
                },
                RawPointerKind::ComBorrowed(state) | RawPointerKind::DetachedCom(state) => {
                    Snapshot::Com(Arc::clone(state))
                }
                RawPointerKind::External(address) => Snapshot::External(*address),
                RawPointerKind::Cleaning(_) => {
                    return Err(PyRuntimeError::new_err(
                        "Raw pointer is currently being cleaned up or consumed",
                    ));
                }
                RawPointerKind::Consumed => {
                    return Err(PyRuntimeError::new_err("Raw pointer has been consumed"));
                }
            }
        };
        match snapshot {
            Snapshot::Owned { allocation, offset } => {
                allocation
                    .checked_offset(offset, size)
                    .map_err(map_raw_error)?;
                allocation.pointer_address(offset).map_err(map_raw_error)
            }
            Snapshot::Com(state) => state.address(),
            Snapshot::External(address) => Ok(address),
        }
    }

    fn begin_external_cleanup(&self, operation: &str) -> PyResult<usize> {
        let mut kind = self.lock_kind()?;
        match *kind {
            RawPointerKind::External(address) => {
                *kind = RawPointerKind::Cleaning(address);
                Ok(address)
            }
            RawPointerKind::Cleaning(_) => Err(PyRuntimeError::new_err(format!(
                "{operation}(): raw pointer is already being cleaned up on another thread"
            ))),
            RawPointerKind::Consumed => Err(PyRuntimeError::new_err(format!(
                "{operation}(): raw pointer has already been consumed"
            ))),
            _ => Err(PyValueError::new_err(format!(
                "{operation}(): expected an unowned external resource pointer"
            ))),
        }
    }

    fn commit_external_cleanup(&self) {
        let mut kind = self
            .kind
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(*kind, RawPointerKind::Cleaning(_)) {
            *kind = RawPointerKind::Consumed;
        }
    }

    fn abort_external_cleanup(&self) {
        let mut kind = self
            .kind
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let RawPointerKind::Cleaning(address) = *kind {
            *kind = RawPointerKind::External(address);
        }
    }

    fn take_detached_com_value(&self, py: Python<'_>) -> PyResult<IUnknown> {
        let state = {
            let kind = self.lock_kind()?;
            match &*kind {
                RawPointerKind::DetachedCom(state) => Arc::clone(state),
                RawPointerKind::Owned { .. }
                | RawPointerKind::ComBorrowed(_)
                | RawPointerKind::External(_) => {
                    return Err(PyValueError::new_err(
                        "adopt_transferred() requires an RAII detached COM pointer",
                    ));
                }
                RawPointerKind::Cleaning(_) => {
                    return Err(PyRuntimeError::new_err(
                        "Raw pointer is currently being cleaned up or consumed",
                    ));
                }
                RawPointerKind::Consumed => {
                    return Err(PyRuntimeError::new_err(
                        "Raw pointer has already been consumed",
                    ));
                }
            }
        };
        // `PyRawComReference::take_value` atomically validates the owner thread
        // and consumes the underlying slot once under `state.value`'s mutex.
        let value = state.take_value(py, "DynComRawOwnedComPointer.adopt_transferred()")?;
        let mut kind = self.lock_kind()?;
        if matches!(&*kind, RawPointerKind::DetachedCom(current) if Arc::ptr_eq(current, &state)) {
            *kind = RawPointerKind::Consumed;
        }
        Ok(value)
    }

    fn take_assumed_transferred_address(&self) -> PyResult<usize> {
        let mut kind = self.lock_kind()?;
        match *kind {
            RawPointerKind::External(0) => Err(PyValueError::new_err(
                "assume_transferred() requires a non-null caller-owned +1 COM pointer",
            )),
            RawPointerKind::External(address) => {
                *kind = RawPointerKind::Consumed;
                Ok(address)
            }
            RawPointerKind::Owned { .. }
            | RawPointerKind::ComBorrowed(_)
            | RawPointerKind::DetachedCom(_) => Err(PyValueError::new_err(
                "assume_transferred() requires an unowned external pointer from caller-controlled storage",
            )),
            RawPointerKind::Cleaning(_) => Err(PyRuntimeError::new_err(
                "Raw pointer is currently being cleaned up or consumed",
            )),
            RawPointerKind::Consumed => Err(PyRuntimeError::new_err(
                "Raw pointer has already been consumed",
            )),
        }
    }
}

#[pymethods]
impl DynComRawPointer {
    #[staticmethod]
    fn from_address(address: &Bound<'_, PyAny>) -> PyResult<Self> {
        let addr = parse_usize(address, "address")?;
        Ok(Self {
            kind: Mutex::new(RawPointerKind::External(addr)),
        })
    }

    #[staticmethod]
    fn from_managed_borrowed(py: Python<'_>, value: &Bound<'_, DynComValue>) -> PyResult<Self> {
        let cloned = clone_managed_com_value_detached(
            py,
            value,
            "DynComRawPointer.from_managed_borrowed()",
        )?;
        let reference = PyRawComReference::new(cloned)?;
        Ok(Self {
            kind: Mutex::new(RawPointerKind::ComBorrowed(reference)),
        })
    }

    #[staticmethod]
    fn null() -> Self {
        Self {
            kind: Mutex::new(RawPointerKind::External(0)),
        }
    }

    #[getter]
    fn address(&self) -> PyResult<usize> {
        self.address_bits()
    }

    #[getter]
    fn is_null(&self) -> PyResult<bool> {
        self.address_bits().map(|bits| bits == 0)
    }

    fn offset(&self, delta: &Bound<'_, PyAny>) -> PyResult<Self> {
        let delta = parse_usize(delta, "delta")?;
        let (allocation, base_offset) = {
            let kind = self.lock_kind()?;
            match &*kind {
                RawPointerKind::Owned { allocation, offset } => (Arc::clone(allocation), *offset),
                RawPointerKind::Cleaning(_) => {
                    return Err(PyRuntimeError::new_err(
                        "Raw pointer is currently being cleaned up or consumed",
                    ));
                }
                RawPointerKind::Consumed => {
                    return Err(PyRuntimeError::new_err("Raw pointer has been consumed"));
                }
                _ => {
                    return Err(PyValueError::new_err(
                        "DynComRawPointer.offset() requires an owned raw-memory pointer",
                    ));
                }
            }
        };
        let next_offset = base_offset.checked_add(delta).ok_or_else(|| {
            PyOverflowError::new_err("DynComRawPointer.offset() byte offset overflowed")
        })?;
        allocation
            .pointer_address(next_offset)
            .map_err(map_raw_error)?;
        Ok(Self {
            kind: Mutex::new(RawPointerKind::Owned {
                allocation,
                offset: next_offset,
            }),
        })
    }

    fn to_value(&self) -> PyResult<DynComValue> {
        enum Snapshot {
            Owned {
                allocation: Arc<dynwinrt::com::raw::RawAllocation>,
                offset: usize,
            },
            ComBorrowed(Arc<PyRawComReference>),
            DetachedCom(Arc<PyRawComReference>),
            External(usize),
        }
        let snapshot = {
            let kind = self.lock_kind()?;
            match &*kind {
                RawPointerKind::Owned { allocation, offset } => Snapshot::Owned {
                    allocation: Arc::clone(allocation),
                    offset: *offset,
                },
                RawPointerKind::ComBorrowed(state) => Snapshot::ComBorrowed(Arc::clone(state)),
                RawPointerKind::DetachedCom(state) => Snapshot::DetachedCom(Arc::clone(state)),
                RawPointerKind::External(address) => Snapshot::External(*address),
                RawPointerKind::Cleaning(_) => {
                    return Err(PyRuntimeError::new_err(
                        "Raw pointer is currently being cleaned up or consumed",
                    ));
                }
                RawPointerKind::Consumed => {
                    return Err(PyRuntimeError::new_err("Raw pointer has been consumed"));
                }
            }
        };
        match snapshot {
            Snapshot::Owned { allocation, offset } => {
                let address = allocation.pointer_address(offset).map_err(map_raw_error)?;
                Ok(DynComValue::from_raw_memory_pointer(address, allocation))
            }
            Snapshot::ComBorrowed(state) => {
                let address = state.address()?;
                Ok(DynComValue::from_raw_com_pointer(address, state, false))
            }
            Snapshot::DetachedCom(state) => {
                let address = state.address()?;
                Ok(DynComValue::from_raw_com_pointer(address, state, true))
            }
            Snapshot::External(address) => Ok(DynComValue::from_external_raw_pointer(address)),
        }
    }

    fn __repr__(&self) -> String {
        match self.address_bits() {
            Ok(addr) => format!("DynComRawPointer({addr:#x})"),
            Err(_) => "DynComRawPointer(<unavailable>)".to_owned(),
        }
    }
}

// ======================================================================
// DynComRawOwnedComPointer
// ======================================================================

#[pyclass(frozen, module = "dynwinrt.com.unsafe")]
pub struct DynComRawOwnedComPointer {
    state: Arc<PyRawComReference>,
}

impl Drop for DynComRawOwnedComPointer {
    fn drop(&mut self) {
        self.state.finalize_owner();
    }
}

#[pymethods]
impl DynComRawOwnedComPointer {
    #[staticmethod]
    fn add_ref(py: Python<'_>, value: &Bound<'_, DynComValue>) -> PyResult<Self> {
        let cloned =
            clone_managed_com_value_detached(py, value, "DynComRawOwnedComPointer.add_ref()")?;
        let state = PyRawComReference::new(cloned)?;
        Ok(Self { state })
    }

    #[staticmethod]
    fn query_interface(
        py: Python<'_>,
        value: &Bound<'_, DynComValue>,
        iid: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let target_iid = parse_guid(iid, "iid")?;
        let queried = query_managed_com_value_detached(
            py,
            value,
            target_iid,
            "DynComRawOwnedComPointer.query_interface()",
        )?;
        let state = PyRawComReference::new(queried)?;
        Ok(Self { state })
    }

    #[staticmethod]
    #[pyo3(signature = (pointer, iid=None))]
    fn adopt_transferred(
        py: Python<'_>,
        pointer: &DynComRawPointer,
        iid: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        drain_foreign_com_drops(Some(py));
        // Validate GUID & initialized apartment BEFORE consuming `pointer`.
        let target_iid = iid.map(|v| parse_guid(v, "iid")).transpose()?;
        let owner = ComOwner::require_initialized()?;
        let value = pointer.take_detached_com_value(py)?;
        let value = match target_iid {
            Some(target_iid) => detach_native(py, value, move |value| {
                query_owned_com_value_off_gil(value, &target_iid, owner)
            })
            .map_err(DetachedComError::into_py_err)?,
            None => value,
        };
        let state = PyRawComReference::new_with_owner(value, owner);
        Ok(Self { state })
    }

    #[staticmethod]
    #[pyo3(signature = (pointer, iid=None))]
    fn assume_transferred(
        py: Python<'_>,
        pointer: &DynComRawPointer,
        iid: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        drain_foreign_com_drops(Some(py));
        // Validate GUID & initialized apartment BEFORE consuming `pointer`.
        let target_iid = iid.map(|v| parse_guid(v, "iid")).transpose()?;
        let owner = ComOwner::require_initialized()?;
        let address = pointer.take_assumed_transferred_address()?;
        let value = detach_native(py, (), move |_| {
            let adopted = unsafe {
                IUnknown::from_raw(std::ptr::with_exposed_provenance_mut::<c_void>(address))
            };
            match target_iid {
                Some(target_iid) => query_owned_com_value_off_gil(adopted, &target_iid, owner),
                None => Ok(adopted),
            }
        })
        .map_err(DetachedComError::into_py_err)?;
        let state = PyRawComReference::new_with_owner(value, owner);
        Ok(Self { state })
    }

    #[getter]
    fn address(&self) -> PyResult<usize> {
        self.state.address()
    }

    #[getter]
    fn is_released(&self) -> PyResult<bool> {
        self.state.released()
    }

    fn pointer(&self) -> PyResult<DynComRawPointer> {
        self.state.validate_live()?;
        Ok(DynComRawPointer {
            kind: Mutex::new(RawPointerKind::ComBorrowed(Arc::clone(&self.state))),
        })
    }

    fn retain(&self, py: Python<'_>) -> PyResult<Self> {
        drain_foreign_com_drops(Some(py));
        let cloned = self
            .state
            .clone_value(py, "DynComRawOwnedComPointer.retain()")?;
        let state = PyRawComReference::new(cloned)?;
        Ok(Self { state })
    }

    fn query(&self, py: Python<'_>, iid: &Bound<'_, PyAny>) -> PyResult<Self> {
        drain_foreign_com_drops(Some(py));
        let target_iid = parse_guid(iid, "iid")?;
        let expected_owner = self.state.owner;
        let slot = self.state.live_slot("DynComRawOwnedComPointer.query()")?;
        let queried = detach_native(py, NativeSend(slot), move |NativeSend(slot)| {
            let mut out = std::ptr::null_mut();
            let hr = unsafe { slot.value.query(&target_iid, &mut out) };
            let res = if hr.is_err() {
                let err = DetachedComError::capture_windows_off_gil(
                    dynwinrt::com::com_error_from_hresult(hr),
                );
                if !out.is_null() && ComOwner::current() == expected_owner {
                    drop(unsafe { IUnknown::from_raw(out) });
                }
                Err(err)
            } else if out.is_null() {
                Err(DetachedComError::Runtime(
                    "QueryInterface succeeded with a null interface pointer".to_owned(),
                ))
            } else {
                verify_post_qi_apartment_off_gil(unsafe { IUnknown::from_raw(out) }, expected_owner)
            };
            drop(slot);
            res
        })
        .map_err(DetachedComError::into_py_err)?;
        let state = PyRawComReference::new_with_owner(queried, expected_owner);
        Ok(Self { state })
    }

    fn release(&self, py: Python<'_>) -> PyResult<()> {
        drain_foreign_com_drops(Some(py));
        self.state.release_detached(py)
    }

    fn detach(&self, py: Python<'_>) -> PyResult<DynComRawPointer> {
        drain_foreign_com_drops(Some(py));
        let value = self
            .state
            .take_value(py, "DynComRawOwnedComPointer.detach()")?;
        let detached_state = PyRawComReference::new(value)?;
        Ok(DynComRawPointer {
            kind: Mutex::new(RawPointerKind::DetachedCom(detached_state)),
        })
    }

    #[pyo3(signature = (memory, offset = StrictUsizeArg::ZERO))]
    fn transfer_to(
        &self,
        py: Python<'_>,
        memory: &DynComRawMemory,
        offset: StrictUsizeArg,
    ) -> PyResult<()> {
        drain_foreign_com_drops(Some(py));
        self.state
            .transfer_to_memory(py, &memory.allocation, offset.0, None)
    }

    #[pyo3(signature = (iid=None))]
    fn into_managed(
        &self,
        py: Python<'_>,
        iid: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<DynComValue> {
        drain_foreign_com_drops(Some(py));
        let target_iid = iid.map(|v| parse_guid(v, "iid")).transpose()?;
        let owner = ComOwner::require_initialized()?;
        let value = self
            .state
            .take_value(py, "DynComRawOwnedComPointer.into_managed()")?;
        let (final_unk, slot) = detach_native(py, value, move |value| {
            let final_unk = match target_iid {
                Some(target_iid) => query_owned_com_value_off_gil(value, &target_iid, owner)?,
                None => value,
            };
            let slot = OwnedContextSlot::for_object_off_gil(&final_unk, owner);
            Ok::<NativeSend<(IUnknown, OwnedContextSlot)>, DetachedComError>(NativeSend((
                final_unk, slot,
            )))
        })
        .map_err(DetachedComError::into_py_err)?
        .0;
        DynComValue::from_com_object_with_slot(final_unk, slot)
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        slf.borrow(py).state.validate_live()?;
        Ok(slf)
    }

    fn __exit__(
        &self,
        py: Python<'_>,
        _exc_type: &Bound<'_, PyAny>,
        exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        match self.state.release_detached(py) {
            Ok(()) => Ok(false),
            Err(cleanup_error) => append_exit_cause(py, exc_value, cleanup_error),
        }
    }

    fn __repr__(&self) -> String {
        match self.state.address() {
            Ok(addr) => format!("DynComRawOwnedComPointer({addr:#x})"),
            Err(_) => "DynComRawOwnedComPointer(<released-or-foreign>)".to_owned(),
        }
    }
}

// ======================================================================
// DynComRawStructLayout & DynComRawUnionLayout
// ======================================================================

const MAX_PYTHON_JSON_DEPTH: usize = dynwinrt::com::raw::MAX_AGGREGATE_NESTING_DEPTH * 8;

fn py_any_to_raw_json(value: &Bound<'_, PyAny>, depth: usize) -> PyResult<serde_json::Value> {
    if depth > MAX_PYTHON_JSON_DEPTH {
        return Err(PyValueError::new_err(
            "Raw aggregate descriptor exceeds maximum nesting depth",
        ));
    }
    if value.is_none() {
        return Ok(serde_json::Value::Null);
    }
    if let Ok(b) = value.cast::<PyBool>() {
        return Ok(serde_json::Value::Bool(b.is_true()));
    }
    if let Ok(i) = value.cast::<PyInt>() {
        if let Ok(u) = i.extract::<u64>() {
            return Ok(serde_json::Value::Number(u.into()));
        }
        if let Ok(s) = i.extract::<i64>() {
            return Ok(serde_json::Value::Number(s.into()));
        }
        return Err(PyOverflowError::new_err(
            "Integer in raw aggregate descriptor overflows 64 bits",
        ));
    }
    if let Ok(f) = value.cast::<PyFloat>() {
        let num = f.value();
        let Some(n) = serde_json::Number::from_f64(num) else {
            return Err(PyValueError::new_err(
                "Non-finite float in raw aggregate descriptor",
            ));
        };
        return Ok(serde_json::Value::Number(n));
    }
    if let Ok(s) = value.cast::<PyString>() {
        return Ok(serde_json::Value::String(s.to_str()?.to_owned()));
    }
    if let Ok(dict) = value.cast::<PyDict>() {
        let mut map = serde_json::Map::with_capacity(dict.len());
        for (k, v) in dict.iter() {
            let key = k
                .cast::<PyString>()
                .map_err(|_| {
                    PyTypeError::new_err("Raw aggregate descriptor mapping keys must be str")
                })?
                .to_str()?
                .to_owned();
            map.insert(key, py_any_to_raw_json(&v, depth + 1)?);
        }
        return Ok(serde_json::Value::Object(map));
    }
    if let Ok(mapping) = value.cast::<PyMapping>() {
        let items = mapping.items()?;
        let mut map = serde_json::Map::with_capacity(items.len());
        for pair in items.iter() {
            let tuple = pair.cast::<PyTuple>()?;
            let k = tuple.get_item(0)?;
            let v = tuple.get_item(1)?;
            let key = k
                .cast::<PyString>()
                .map_err(|_| {
                    PyTypeError::new_err("Raw aggregate descriptor mapping keys must be str")
                })?
                .to_str()?
                .to_owned();
            map.insert(key, py_any_to_raw_json(&v, depth + 1)?);
        }
        return Ok(serde_json::Value::Object(map));
    }
    if let Ok(seq) = value.cast::<PySequence>() {
        let len = seq.len()?;
        let mut items = Vec::with_capacity(len);
        for index in 0..len {
            items.push(py_any_to_raw_json(&seq.get_item(index)?, depth + 1)?);
        }
        return Ok(serde_json::Value::Array(items));
    }
    Err(PyTypeError::new_err(format!(
        "Unsupported value type {} inside raw aggregate descriptor",
        value.get_type().name()?
    )))
}

fn raw_descriptor_to_json(descriptor: &Bound<'_, PyAny>) -> PyResult<(String, serde_json::Value)> {
    if let Ok(text) = descriptor.cast::<PyString>() {
        let raw = text.to_str()?;
        dynwinrt::com::raw::validate_descriptor_size(raw).map_err(map_raw_error)?;
        let root: serde_json::Value = serde_json::from_str(raw).map_err(|err| {
            PyValueError::new_err(format!("Invalid raw aggregate descriptor: {err}"))
        })?;
        return Ok((raw.to_owned(), root));
    }
    if descriptor.cast::<PyMapping>().is_ok() {
        let root = py_any_to_raw_json(descriptor, 0)?;
        let serialized = serde_json::to_string(&root).map_err(|err| {
            PyValueError::new_err(format!(
                "Failed to serialize raw aggregate descriptor: {err}"
            ))
        })?;
        dynwinrt::com::raw::validate_descriptor_size(&serialized).map_err(map_raw_error)?;
        return Ok((serialized, root));
    }
    Err(PyTypeError::new_err(format!(
        "Raw aggregate descriptor must be a JSON str or Mapping, not {}",
        descriptor.get_type().name()?
    )))
}

#[pyclass(frozen, module = "dynwinrt.com.unsafe")]
pub struct DynComRawStructLayout {
    descriptor: String,
    root: serde_json::Value,
    layout: Arc<dynwinrt::com::NativeStructLayout>,
}

#[pymethods]
impl DynComRawStructLayout {
    #[staticmethod]
    fn from_descriptor(descriptor: &Bound<'_, PyAny>) -> PyResult<Self> {
        let (canonical, root) = raw_descriptor_to_json(descriptor)?;
        let layout = dynwinrt::com::raw::parse_raw_struct_value(&root).map_err(map_raw_error)?;
        Ok(Self {
            descriptor: canonical,
            root,
            layout,
        })
    }

    #[getter]
    fn name(&self) -> String {
        self.layout.name().to_owned()
    }

    #[getter]
    fn qualified_name(&self) -> String {
        self.layout.name().to_owned()
    }

    #[getter]
    fn descriptor(&self) -> String {
        self.descriptor.clone()
    }

    #[getter]
    fn size(&self) -> usize {
        self.layout.size()
    }

    #[getter]
    fn alignment(&self) -> usize {
        self.layout.alignment()
    }

    fn by_value_type(&self) -> PyResult<DynComType> {
        dynwinrt::com::raw::validate_by_value_value(
            &self.root,
            dynwinrt::com::raw::RawDescriptorKind::Struct,
        )
        .map_err(map_raw_error)?;
        DynComType::from_raw_native_struct(Arc::clone(&self.layout))
    }

    #[pyo3(signature = (*, nullable=false))]
    fn pointer_type(&self, nullable: bool) -> DynComType {
        DynComType::from_raw_native_struct_pointer(Arc::clone(&self.layout), nullable)
    }

    fn to_com_type(&self) -> PyResult<DynComType> {
        self.by_value_type()
    }

    #[pyo3(signature = (data=None))]
    fn create_value(&self, data: Option<&Bound<'_, PyAny>>) -> PyResult<DynComValue> {
        let value = match data {
            Some(buf) => {
                let bytes = snapshot_bytes_like(buf, "DynComRawStructLayout.create_value()")?;
                if bytes.len() != self.layout.size() {
                    return Err(PyValueError::new_err(format!(
                        "Raw struct `{}` requires {} bytes, received {}",
                        self.layout.name(),
                        self.layout.size(),
                        bytes.len()
                    )));
                }
                dynwinrt::com::NativeStructValue::new(Arc::clone(&self.layout), bytes)
            }
            None => dynwinrt::com::NativeStructValue::try_zeroed(Arc::clone(&self.layout)),
        }
        .map_err(map_com_error)?;
        Ok(DynComValue::from_raw_native_struct(value))
    }

    fn read_value_bytes<'py>(
        &self,
        py: Python<'py>,
        value: &DynComValue,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let bytes = value.read_raw_struct_bytes(&self.layout)?;
        Ok(PyBytes::new(py, &bytes))
    }

    fn __repr__(&self) -> String {
        format!(
            "DynComRawStructLayout(name={:?}, size={}, alignment={})",
            self.layout.name(),
            self.layout.size(),
            self.layout.alignment()
        )
    }
}

#[pyclass(frozen, module = "dynwinrt.com.unsafe")]
pub struct DynComRawUnionLayout {
    descriptor: String,
    root: serde_json::Value,
    layout: Arc<dynwinrt::com::NativeUnionLayout>,
}

#[pymethods]
impl DynComRawUnionLayout {
    #[staticmethod]
    fn from_descriptor(descriptor: &Bound<'_, PyAny>) -> PyResult<Self> {
        let (canonical, root) = raw_descriptor_to_json(descriptor)?;
        let layout = dynwinrt::com::raw::parse_raw_union_value(&root).map_err(map_raw_error)?;
        Ok(Self {
            descriptor: canonical,
            root,
            layout,
        })
    }

    #[getter]
    fn name(&self) -> String {
        self.layout.name().to_owned()
    }

    #[getter]
    fn qualified_name(&self) -> String {
        self.layout.name().to_owned()
    }

    #[getter]
    fn descriptor(&self) -> String {
        self.descriptor.clone()
    }

    #[getter]
    fn size(&self) -> usize {
        self.layout.size()
    }

    #[getter]
    fn alignment(&self) -> usize {
        self.layout.alignment()
    }

    fn by_value_type(&self) -> PyResult<DynComType> {
        dynwinrt::com::raw::validate_by_value_value(
            &self.root,
            dynwinrt::com::raw::RawDescriptorKind::Union,
        )
        .map_err(map_raw_error)?;
        DynComType::from_raw_native_union(Arc::clone(&self.layout))
    }

    #[pyo3(signature = (*, nullable=false))]
    fn pointer_type(&self, nullable: bool) -> DynComType {
        DynComType::from_raw_native_union_pointer(Arc::clone(&self.layout), nullable)
    }

    fn to_com_type(&self) -> PyResult<DynComType> {
        self.by_value_type()
    }

    #[pyo3(signature = (active_field, data=None))]
    fn create_value(
        &self,
        active_field: String,
        data: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<DynComValue> {
        if !self.layout.has_field(&active_field) {
            return Err(PyValueError::new_err(format!(
                "Raw union `{}` has no field `{active_field}`",
                self.layout.name()
            )));
        }
        let value = match data {
            Some(buf) => {
                let bytes = snapshot_bytes_like(buf, "DynComRawUnionLayout.create_value()")?;
                if bytes.len() != self.layout.size() {
                    return Err(PyValueError::new_err(format!(
                        "Raw union `{}` requires {} bytes, received {}",
                        self.layout.name(),
                        self.layout.size(),
                        bytes.len()
                    )));
                }
                dynwinrt::com::NativeUnionValue::new(Arc::clone(&self.layout), active_field, bytes)
            }
            None => dynwinrt::com::NativeUnionValue::zeroed(Arc::clone(&self.layout), active_field),
        }
        .map_err(map_com_error)?;
        Ok(DynComValue::from_raw_native_union(value))
    }

    fn read_value_bytes<'py>(
        &self,
        py: Python<'py>,
        value: &DynComValue,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let bytes = value.read_raw_union_bytes(&self.layout)?;
        Ok(PyBytes::new(py, &bytes))
    }

    fn assert_active_field<'py>(
        &self,
        py: Python<'py>,
        value: &DynComValue,
        active_field: &str,
    ) -> PyResult<Bound<'py, PyBytes>> {
        if !self.layout.has_field(active_field) {
            return Err(PyValueError::new_err(format!(
                "Raw union `{}` has no field `{active_field}`",
                self.layout.name()
            )));
        }
        self.read_value_bytes(py, value)
    }

    fn __repr__(&self) -> String {
        format!(
            "DynComRawUnionLayout(name={:?}, size={}, alignment={})",
            self.layout.name(),
            self.layout.size(),
            self.layout.alignment()
        )
    }
}

// ======================================================================
// Top-level unsafe COM pointer adoption & borrowing functions
// ======================================================================

/// Adopt one caller-supplied `+1` COM interface pointer at `address`,
/// `QueryInterface` for `iid` off-GIL (consuming the input `+1` on both success
/// and failure), and return an apartment-bound [`DynComValue`].
///
/// A `None` or `0` address returns a null [`DynComValue`].
#[pyfunction]
pub(crate) fn adopt_owned_com_pointer(
    py: Python<'_>,
    address: Option<&Bound<'_, PyAny>>,
    iid: &Bound<'_, PyAny>,
) -> PyResult<DynComValue> {
    drain_foreign_com_drops(Some(py));
    let target_iid = parse_guid(iid, "iid")?;
    let addr = match address {
        None => 0usize,
        Some(v) => parse_usize(v, "address")?,
    };
    if addr == 0 {
        return Ok(DynComValue::null_value_internal());
    }
    let owner = ComOwner::require_initialized()?;
    let (queried, slot) = detach_native(py, (), move |_| {
        let adopted =
            unsafe { IUnknown::from_raw(std::ptr::with_exposed_provenance_mut::<c_void>(addr)) };
        let queried = query_owned_com_value_off_gil(adopted, &target_iid, owner)?;
        let slot = OwnedContextSlot::for_object_off_gil(&queried, owner);
        Ok::<NativeSend<(IUnknown, OwnedContextSlot)>, DetachedComError>(NativeSend((
            queried, slot,
        )))
    })
    .map_err(DetachedComError::into_py_err)?
    .0;
    DynComValue::from_com_object_with_slot(queried, slot)
}

/// Borrow a caller-owned COM interface pointer at `address`, `QueryInterface`
/// for `iid` off-GIL without consuming the caller's reference, and return a new
/// apartment-bound `+1` [`DynComValue`].
///
/// A `None` or `0` address returns a null [`DynComValue`].
#[pyfunction]
pub(crate) fn borrow_com_pointer(
    py: Python<'_>,
    address: Option<&Bound<'_, PyAny>>,
    iid: &Bound<'_, PyAny>,
) -> PyResult<DynComValue> {
    drain_foreign_com_drops(Some(py));
    let target_iid = parse_guid(iid, "iid")?;
    let addr = match address {
        None => 0usize,
        Some(v) => parse_usize(v, "address")?,
    };
    if addr == 0 {
        return Ok(DynComValue::null_value_internal());
    }
    let owner = ComOwner::require_initialized()?;
    let (queried, slot) = detach_native(py, (), move |_| {
        let raw_ptr = std::ptr::with_exposed_provenance_mut::<c_void>(addr);
        let borrowed = unsafe { IUnknown::from_raw_borrowed(&raw_ptr) }.ok_or_else(|| {
            DetachedComError::capture_windows_off_gil(windows::core::Error::from_hresult(E_POINTER))
        })?;
        if dynwinrt::com::borrowed::has_live_contexts()
            .map_err(DetachedComError::capture_off_gil)?
            && let Some(id) = dynwinrt::com::borrowed::Identity::lookup(borrowed)
                .map_err(DetachedComError::capture_off_gil)?
        {
            id.ensure_idle()
                .map_err(DetachedComError::capture_off_gil)?;
        }
        let mut out = std::ptr::null_mut();
        let hr = unsafe { borrowed.query(&target_iid, &mut out) };
        if hr.is_err() {
            let err = DetachedComError::capture_windows_off_gil(
                dynwinrt::com::com_error_from_hresult(hr),
            );
            if !out.is_null() && ComOwner::current() == owner {
                drop(unsafe { IUnknown::from_raw(out) });
            }
            return Err(err);
        }
        if out.is_null() {
            return Err(DetachedComError::capture_windows_off_gil(
                dynwinrt::com::com_error_from_hresult(E_NOINTERFACE),
            ));
        }
        let queried = verify_post_qi_apartment_off_gil(unsafe { IUnknown::from_raw(out) }, owner)?;
        let slot = OwnedContextSlot::for_object_off_gil(&queried, owner);
        Ok::<NativeSend<(IUnknown, OwnedContextSlot)>, DetachedComError>(NativeSend((
            queried, slot,
        )))
    })
    .map_err(DetachedComError::into_py_err)?
    .0;
    DynComValue::from_com_object_with_slot(queried, slot)
}

// ======================================================================
// Rust unit tests (off-GIL cleanups, leased transfer_to reentrancy,
// foreign drop queue & apartment drain, tracked dispatch + rollback)
// ======================================================================

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI32, AtomicU32};

    use pyo3::ffi;
    use pyo3::types::PyList;
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED as WIN_STA, CoInitializeEx, CoUninitialize, STGMEDIUM,
        STGMEDIUM_0, TYMED_NULL,
    };
    use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
    use windows::Win32::System::Variant::{
        VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_UNKNOWN,
    };
    use windows::core::{GUID, HRESULT, IUnknown_Vtbl};

    use super::*;
    use crate::com::{DynComInterface, DynComMethodSig, drain_all_com_apartment_state};
    use crate::com_value::current_tracked_live_handles;

    const IID_TEST_RAW_TRACKED: GUID = GUID::from_u128(0x7c1d88a0_4b6e_4e2f_9c1a_330011223344);

    #[repr(C)]
    struct GilCheckingComObject {
        vtable: *const IUnknown_Vtbl,
        addrefs: AtomicU32,
        releases: AtomicU32,
        on_gil_addrefs: AtomicI32,
        on_gil_releases: AtomicI32,
        on_gil_qis: AtomicI32,
        release_thread_matches: AtomicBool,
        expected_thread: thread::ThreadId,
    }

    unsafe extern "system" fn gil_check_qi(
        this: *mut c_void,
        iid: *const GUID,
        result: *mut *mut c_void,
    ) -> HRESULT {
        let obj = unsafe { &*this.cast::<GilCheckingComObject>() };
        if unsafe { ffi::PyGILState_Check() } != 0 {
            obj.on_gil_qis.fetch_add(1, Ordering::Relaxed);
        }
        let iid = unsafe { *iid };
        if iid == IUnknown::IID || iid == IID_TEST_RAW_TRACKED {
            unsafe {
                *result = this;
                gil_check_addref(this);
            }
            HRESULT(0)
        } else {
            unsafe { *result = std::ptr::null_mut() };
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn gil_check_addref(this: *mut c_void) -> u32 {
        let obj = unsafe { &*this.cast::<GilCheckingComObject>() };
        if unsafe { ffi::PyGILState_Check() } != 0 {
            obj.on_gil_addrefs.fetch_add(1, Ordering::Relaxed);
        }
        obj.addrefs.fetch_add(1, Ordering::AcqRel) + 2
    }

    unsafe extern "system" fn gil_check_release(this: *mut c_void) -> u32 {
        let obj = unsafe { &*this.cast::<GilCheckingComObject>() };
        if unsafe { ffi::PyGILState_Check() } != 0 {
            obj.on_gil_releases.fetch_add(1, Ordering::Relaxed);
        }
        if thread::current().id() != obj.expected_thread {
            obj.release_thread_matches.store(false, Ordering::Release);
        }
        obj.releases.fetch_add(1, Ordering::AcqRel);
        1
    }

    static GIL_CHECK_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
        QueryInterface: gil_check_qi,
        AddRef: gil_check_addref,
        Release: gil_check_release,
    };

    impl GilCheckingComObject {
        fn new() -> Box<Self> {
            Box::new(Self {
                vtable: &GIL_CHECK_VTBL,
                addrefs: AtomicU32::new(0),
                releases: AtomicU32::new(0),
                on_gil_addrefs: AtomicI32::new(0),
                on_gil_releases: AtomicI32::new(0),
                on_gil_qis: AtomicI32::new(0),
                release_thread_matches: AtomicBool::new(true),
                expected_thread: thread::current().id(),
            })
        }

        fn as_raw(&mut self) -> *mut c_void {
            (self as *mut Self).cast()
        }
    }

    #[test]
    fn raw_cleanups_run_off_gil_for_variant_safearray_and_stg_medium() {
        Python::initialize();
        let handle = thread::spawn(|| {
            Python::attach(|py| {
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("STA init") };
                let mut obj = GilCheckingComObject::new();
                let raw = obj.as_raw();

                // 1. variant_clear_in with VT_UNKNOWN must call IUnknown::Release OFF-GIL.
                let var_mem = DynComRawMemory {
                    allocation: dynwinrt::com::raw::RawAllocation::allocate(
                        size_of::<VARIANT>(),
                        align_of::<VARIANT>(),
                    )
                    .unwrap(),
                };
                let variant = VARIANT {
                    Anonymous: VARIANT_0 {
                        Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                            vt: VT_UNKNOWN,
                            wReserved1: 0,
                            wReserved2: 0,
                            wReserved3: 0,
                            Anonymous: VARIANT_0_0_0 {
                                punkVal: ManuallyDrop::new(Some(unsafe {
                                    IUnknown::from_raw(raw)
                                })),
                            },
                        }),
                    },
                };
                let var_bytes = unsafe {
                    std::slice::from_raw_parts(
                        (&variant as *const VARIANT).cast::<u8>(),
                        size_of::<VARIANT>(),
                    )
                };
                var_mem.allocation.write_bytes(0, var_bytes).unwrap();
                std::mem::forget(variant);

                DynComRawCleanup::variant_clear_in(py, &var_mem, StrictUsizeArg::ZERO).unwrap();
                assert_eq!(obj.releases.load(Ordering::Acquire), 1);
                assert_eq!(obj.on_gil_releases.load(Ordering::Acquire), 0);
                var_mem.release().unwrap();

                // 2. safe_array_destroy with VT_UNKNOWN element must call Release OFF-GIL.
                let sa = unsafe { SafeArrayCreateVector(VT_UNKNOWN, 0, 1) };
                assert!(!sa.is_null());
                let idx = 0i32;
                unsafe { SafeArrayPutElement(sa, &idx, raw) }.unwrap();
                // SafeArrayPutElement AddRef'd once; destroy must Release once OFF-GIL.
                let releases_before_sa = obj.releases.load(Ordering::Acquire);
                let sa_ptr = DynComRawPointer {
                    kind: Mutex::new(RawPointerKind::External(sa as usize)),
                };
                DynComRawCleanup::safe_array_destroy(py, &sa_ptr).unwrap();
                assert_eq!(obj.releases.load(Ordering::Acquire), releases_before_sa + 1);
                assert_eq!(obj.on_gil_releases.load(Ordering::Acquire), 0);
                // Pointer must now be consumed.
                assert!(sa_ptr.address().is_err());

                // 3. release_stg_medium_in with pUnkForRelease must call Release OFF-GIL.
                let stg_mem = DynComRawMemory {
                    allocation: dynwinrt::com::raw::RawAllocation::allocate(
                        size_of::<STGMEDIUM>(),
                        align_of::<STGMEDIUM>(),
                    )
                    .unwrap(),
                };
                let stg = STGMEDIUM {
                    tymed: TYMED_NULL.0 as u32,
                    u: STGMEDIUM_0 {
                        hGlobal: Default::default(),
                    },
                    pUnkForRelease: ManuallyDrop::new(Some(unsafe { IUnknown::from_raw(raw) })),
                };
                let stg_bytes = unsafe {
                    std::slice::from_raw_parts(
                        (&stg as *const STGMEDIUM).cast::<u8>(),
                        size_of::<STGMEDIUM>(),
                    )
                };
                stg_mem.allocation.write_bytes(0, stg_bytes).unwrap();
                std::mem::forget(stg);

                let releases_before_stg = obj.releases.load(Ordering::Acquire);
                DynComRawCleanup::release_stg_medium_in(py, &stg_mem, StrictUsizeArg::ZERO)
                    .unwrap();
                assert_eq!(
                    obj.releases.load(Ordering::Acquire),
                    releases_before_stg + 1
                );
                assert_eq!(obj.on_gil_releases.load(Ordering::Acquire), 0);
                assert_eq!(
                    stg_mem
                        .allocation
                        .read_bytes(0, size_of::<STGMEDIUM>())
                        .unwrap(),
                    vec![0u8; size_of::<STGMEDIUM>()]
                );
                stg_mem.release().unwrap();

                unsafe { CoUninitialize() };
            });
        });
        handle.join().unwrap();
    }

    #[test]
    fn leased_transfer_to_reentrancy_keeps_pointer_live_and_runs_addref_off_lock_off_gil() {
        Python::initialize();
        let handle = thread::spawn(|| {
            Python::attach(|py| {
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("STA init") };
                let mut obj = GilCheckingComObject::new();
                let raw = obj.as_raw();

                let owner = DynComRawOwnedComPointer {
                    state: PyRawComReference::new(unsafe { IUnknown::from_raw(raw) }).unwrap(),
                };
                // Simulate an active invocation lease (strong_count > 1) just like
                // during a synchronous COM callback reentering `transfer_to`.
                let lease = owner.state.acquire_invocation_lease().unwrap();
                let slot = DynComRawMemory {
                    allocation: dynwinrt::com::raw::RawAllocation::allocate(
                        size_of::<usize>(),
                        align_of::<usize>(),
                    )
                    .unwrap(),
                };

                owner.transfer_to(py, &slot, StrictUsizeArg::ZERO).unwrap();
                // Destination acquired its own +1 off-lock & off-GIL, owner is disarmed,
                // and original +1 has NOT yet been released while `lease` is active!
                assert!(owner.is_released().unwrap());
                assert_eq!(slot.allocation.read_usize(0).unwrap(), raw as usize);
                assert_eq!(obj.addrefs.load(Ordering::Acquire), 1);
                assert_eq!(obj.on_gil_addrefs.load(Ordering::Acquire), 0);
                assert_eq!(obj.releases.load(Ordering::Acquire), 0);

                // Dropping the invocation lease releases the original +1 off-GIL.
                drop(lease);
                assert_eq!(obj.releases.load(Ordering::Acquire), 1);
                assert_eq!(obj.on_gil_releases.load(Ordering::Acquire), 0);

                // Clean up destination +1 via assume_transferred + release.
                let dest_ptr = DynComRawPointer {
                    kind: Mutex::new(RawPointerKind::External(
                        slot.allocation.read_usize(0).unwrap(),
                    )),
                };
                let adopted =
                    DynComRawOwnedComPointer::assume_transferred(py, &dest_ptr, None).unwrap();
                adopted.release(py).unwrap();
                assert_eq!(obj.releases.load(Ordering::Acquire), 2);
                assert_eq!(obj.on_gil_releases.load(Ordering::Acquire), 0);
                slot.release().unwrap();

                unsafe { CoUninitialize() };
            });
        });
        handle.join().unwrap();
    }

    #[test]
    fn reentrant_memory_and_com_release_during_invoke_deferred_until_return() {
        Python::initialize();
        let handle = thread::spawn(|| {
            Python::attach(|py| {
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("STA init") };
                let mut target_obj = GilCheckingComObject::new();
                let target_raw = target_obj.as_raw();

                let mem = DynComRawMemory {
                    allocation: dynwinrt::com::raw::RawAllocation::allocate(64, 8).unwrap(),
                };
                mem.allocation.write_usize(0, 0x1234_5678).unwrap();
                let owner = DynComRawOwnedComPointer {
                    state: PyRawComReference::new(unsafe { IUnknown::from_raw(target_raw) })
                        .unwrap(),
                };

                #[repr(C)]
                struct ReentrantReceiver {
                    vtable: *const *mut c_void,
                    mem: Arc<dynwinrt::com::raw::RawAllocation>,
                    owner_state: Arc<PyRawComReference>,
                    mem_was_logically_released: bool,
                    com_was_logically_released: bool,
                    read_word_after_release: usize,
                }

                unsafe extern "system" fn reentrant_qi(
                    this: *mut c_void,
                    iid: *const GUID,
                    result: *mut *mut c_void,
                ) -> HRESULT {
                    if unsafe { *iid } == IUnknown::IID {
                        unsafe { *result = this };
                        HRESULT(0)
                    } else {
                        unsafe { *result = std::ptr::null_mut() };
                        E_NOINTERFACE
                    }
                }
                unsafe extern "system" fn reentrant_addref(_this: *mut c_void) -> u32 {
                    2
                }
                unsafe extern "system" fn reentrant_release(_this: *mut c_void) -> u32 {
                    1
                }
                unsafe extern "system" fn reentrant_method(
                    this: *mut c_void,
                    mem_ptr: *mut c_void,
                    com_ptr: *mut c_void,
                ) -> HRESULT {
                    let recv = unsafe { &mut *this.cast::<ReentrantReceiver>() };
                    // Reentrantly release BOTH memory and raw COM pointer mid-call!
                    recv.mem.release().unwrap();
                    recv.owner_state.finalize_owner();
                    recv.mem_was_logically_released = recv.mem.released().unwrap();
                    recv.com_was_logically_released = recv.owner_state.validate_live().is_err();
                    // Physical backing MUST still be valid while leases are held!
                    recv.read_word_after_release = unsafe { mem_ptr.cast::<usize>().read() };
                    unsafe {
                        gil_check_addref(com_ptr);
                        gil_check_release(com_ptr);
                    }
                    HRESULT(0)
                }

                let vtable: [*mut c_void; 4] = [
                    reentrant_qi as *mut c_void,
                    reentrant_addref as *mut c_void,
                    reentrant_release as *mut c_void,
                    reentrant_method as *mut c_void,
                ];
                let mut recv = Box::new(ReentrantReceiver {
                    vtable: vtable.as_ptr(),
                    mem: Arc::clone(&mem.allocation),
                    owner_state: Arc::clone(&owner.state),
                    mem_was_logically_released: false,
                    com_was_logically_released: false,
                    read_word_after_release: 0,
                });

                let iface = DynComInterface::register_iunknown_for_test(
                    "Tests.IReentrantRawLease",
                    GUID::from_u128(0x98765432_10fe_dcba_9876_543210fedcba),
                );
                let sig = DynComMethodSig::new_for_test()
                    .add_in_for_test(&DynComType::data_pointer_for_test())
                    .add_in_for_test(&DynComType::data_pointer_for_test());
                let iface = iface.add_method_at_for_test(3, "Call", &sig);
                let method = iface.method_for_test(3);

                let recv_val = Py::new(
                    py,
                    DynComValue::from_com_object(unsafe {
                        IUnknown::from_raw((&mut *recv as *mut ReentrantReceiver).cast())
                    })
                    .unwrap(),
                )
                .unwrap();
                let mem_arg = Py::new(
                    py,
                    mem.pointer(StrictUsizeArg::ZERO)
                        .unwrap()
                        .to_value()
                        .unwrap(),
                )
                .unwrap();
                let com_arg = Py::new(py, owner.pointer().unwrap().to_value().unwrap()).unwrap();
                let args = PyList::new(py, [mem_arg.bind(py), com_arg.bind(py)]).unwrap();

                let state = DynComRaw::_create_dispatch_state();
                DynComRaw::_invoke_all_tracked(
                    py,
                    &method,
                    recv_val.bind(py),
                    Some(args.as_any()),
                    &state,
                )
                .unwrap();

                assert!(DynComRaw::_dispatch_entered(&state));
                assert!(recv.mem_was_logically_released);
                assert!(recv.com_was_logically_released);
                assert_eq!(recv.read_word_after_release, 0x1234_5678);
                // After invoke returned and dropped leases, physical backing is
                // deallocated and the COM pointer was released once off-GIL.
                assert!(mem.allocation.is_physically_deallocated());
                assert_eq!(target_obj.releases.load(Ordering::Acquire), 2); // 1 inside method + 1 lease drop
                assert_eq!(target_obj.on_gil_releases.load(Ordering::Acquire), 0);

                recv_val.bind(py).get().release_for_test(py).unwrap();
                unsafe { CoUninitialize() };
            });
        });
        handle.join().unwrap();
    }

    #[test]
    fn foreign_thread_drop_queues_release_and_apartment_drain_cleans_up_on_owner_thread() {
        Python::initialize();
        let handle = thread::spawn(|| {
            Python::attach(|py| {
                // Enter a managed apartment depth so tracking is enabled.
                let mut apt = dynwinrt::com::enter_com_apartment(
                    dynwinrt::com::ApartmentType::SingleThreaded,
                )
                .unwrap()
                .into_explicit();
                crate::runtime::record_shared_apartment_enter(true, false);

                let mut obj_foreign = GilCheckingComObject::new();
                let mut obj_local = GilCheckingComObject::new();
                let raw_foreign = obj_foreign.as_raw();
                let raw_local = obj_local.as_raw();

                let foreign_owner = DynComRawOwnedComPointer {
                    state: PyRawComReference::new(unsafe { IUnknown::from_raw(raw_foreign) })
                        .unwrap(),
                };
                let local_owner = DynComRawOwnedComPointer {
                    state: PyRawComReference::new(unsafe { IUnknown::from_raw(raw_local) })
                        .unwrap(),
                };
                assert!(current_tracked_live_handles() >= 2);

                // Drop `foreign_owner` on a different OS thread: MUST enqueue to
                // `ForeignComDropQueue`, NEVER call Release cross-thread!
                let dropper = thread::spawn(move || {
                    drop(foreign_owner);
                });
                dropper.join().unwrap();
                assert_eq!(obj_foreign.releases.load(Ordering::Acquire), 0);

                // Drain all apartment state on the owner thread BEFORE CoUninitialize.
                let drained = drain_all_com_apartment_state(py).unwrap();
                assert!(drained);
                assert_eq!(obj_foreign.releases.load(Ordering::Acquire), 1);
                assert!(obj_foreign.release_thread_matches.load(Ordering::Acquire));
                assert_eq!(obj_foreign.on_gil_releases.load(Ordering::Acquire), 0);

                assert_eq!(obj_local.releases.load(Ordering::Acquire), 1);
                assert!(obj_local.release_thread_matches.load(Ordering::Acquire));
                assert_eq!(obj_local.on_gil_releases.load(Ordering::Acquire), 0);
                assert!(local_owner.is_released().unwrap());
                assert_eq!(current_tracked_live_handles(), 0);

                drop(local_owner);
                apt.dispose().unwrap();
                crate::runtime::record_shared_apartment_leave();
            });
        });
        handle.join().unwrap();
    }

    #[test]
    fn apartment_guard_tracks_non_recycled_thread_and_apartment_transitions() {
        let guard_from_exited_thread = thread::spawn(|| {
            // An uninitialized COM apartment guard never matches (including when both
            // context tokens are None).
            let uninitialized_guard = DynComRawApartmentGuard {
                owner: ComOwner {
                    thread: thread::current().id(),
                    apartment: ApartmentCategory::Uninitialized,
                    sta_epoch: 0,
                },
                context_token: None,
            };
            assert!(!uninitialized_guard.matches_current());
            if ComOwner::current().apartment == ApartmentCategory::Uninitialized {
                assert!(!DynComRawApartmentGuard::capture_current().matches_current());
            }

            let mut apt =
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::SingleThreaded)
                    .unwrap()
                    .into_explicit();
            crate::runtime::record_shared_apartment_enter(true, false);
            let guard = DynComRawApartmentGuard::capture_current();
            assert!(guard.matches_current());

            // Missing context token (`None`) never matches even in the same STA.
            let missing_token_guard = DynComRawApartmentGuard {
                owner: guard.owner,
                context_token: None,
            };
            assert!(!missing_token_guard.matches_current());

            // Exiting STA and entering a fresh STA increments sta_epoch and invalidates the guard.
            apt.dispose().unwrap();
            crate::runtime::record_shared_apartment_leave();
            assert!(!guard.matches_current());

            let mut apt2 =
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::SingleThreaded)
                    .unwrap()
                    .into_explicit();
            crate::runtime::record_shared_apartment_enter(true, false);
            assert!(!guard.matches_current());
            apt2.dispose().unwrap();
            crate::runtime::record_shared_apartment_leave();

            // Entering MTA on the same thread also mismatches an STA guard.
            let mut apt_mta =
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::MultiThreaded)
                    .unwrap()
                    .into_explicit();
            crate::runtime::record_shared_apartment_enter(false, false);
            assert!(!guard.matches_current());
            apt_mta.dispose().unwrap();
            crate::runtime::record_shared_apartment_leave();
            guard
        })
        .join()
        .unwrap();

        // After the creating thread exits, a different thread never matches even in a new STA.
        let mismatched = thread::spawn(move || {
            let mut apt =
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::SingleThreaded)
                    .unwrap()
                    .into_explicit();
            crate::runtime::record_shared_apartment_enter(true, false);
            let matches = guard_from_exited_thread.matches_current();
            apt.dispose().unwrap();
            crate::runtime::record_shared_apartment_leave();
            matches
        })
        .join()
        .unwrap();
        assert!(!mismatched);
    }

    #[test]
    fn rollback_transfer_and_single_use_dispatch_state_invariants() {
        Python::initialize();
        let handle = thread::spawn(|| {
            Python::attach(|py| {
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("STA init") };
                let mut obj = GilCheckingComObject::new();
                let mut obj2 = GilCheckingComObject::new();
                let raw = obj.as_raw();
                let raw2 = obj2.as_raw();

                let owner = DynComRawOwnedComPointer {
                    state: PyRawComReference::new(unsafe { IUnknown::from_raw(raw) }).unwrap(),
                };
                let owner2 = DynComRawOwnedComPointer {
                    state: PyRawComReference::new(unsafe { IUnknown::from_raw(raw2) }).unwrap(),
                };
                let slot = DynComRawMemory {
                    allocation: dynwinrt::com::raw::RawAllocation::allocate(
                        size_of::<usize>() * 2,
                        align_of::<usize>(),
                    )
                    .unwrap(),
                };
                let other_slot = DynComRawMemory {
                    allocation: dynwinrt::com::raw::RawAllocation::allocate(
                        size_of::<usize>(),
                        align_of::<usize>(),
                    )
                    .unwrap(),
                };

                let iface = DynComInterface::register_iunknown_for_test(
                    "Tests.IPreDispatchFail",
                    GUID::from_u128(0x11112222_3333_4444_5555_666677778888),
                );
                let sig = DynComMethodSig::new_for_test();
                let iface = iface.add_method_at_for_test(3, "Noop", &sig);
                let method = iface.method_for_test(3);
                let bad_receiver = Py::new(py, DynComValue::null_value_internal()).unwrap();

                #[repr(C)]
                struct CountingRecv {
                    vtable: *const *mut c_void,
                    vtable_calls: AtomicU32,
                }
                unsafe extern "system" fn noop_qi(
                    this: *mut c_void,
                    iid: *const GUID,
                    result: *mut *mut c_void,
                ) -> HRESULT {
                    if unsafe { *iid } == IUnknown::IID {
                        unsafe { *result = this };
                        HRESULT(0)
                    } else {
                        unsafe { *result = std::ptr::null_mut() };
                        E_NOINTERFACE
                    }
                }
                unsafe extern "system" fn noop_addref(_this: *mut c_void) -> u32 {
                    2
                }
                unsafe extern "system" fn noop_release(_this: *mut c_void) -> u32 {
                    1
                }
                unsafe extern "system" fn noop_method(this: *mut c_void) -> HRESULT {
                    let recv = unsafe { &*this.cast::<CountingRecv>() };
                    recv.vtable_calls.fetch_add(1, Ordering::AcqRel);
                    HRESULT(0)
                }
                let vtable: [*mut c_void; 4] = [
                    noop_qi as *mut c_void,
                    noop_addref as *mut c_void,
                    noop_release as *mut c_void,
                    noop_method as *mut c_void,
                ];
                let mut recv = Box::new(CountingRecv {
                    vtable: vtable.as_ptr(),
                    vtable_calls: AtomicU32::new(0),
                });
                let recv_val = Py::new(
                    py,
                    DynComValue::from_com_object(unsafe {
                        IUnknown::from_raw((&mut *recv as *mut CountingRecv).cast())
                    })
                    .unwrap(),
                )
                .unwrap();

                // 1. Ordinary `owner.transfer_to()` is NOT bound to any dispatch state
                //    and MUST NOT be rollbackable via `_rollback_transfer`!
                let fresh_state = DynComRaw::_create_dispatch_state();
                owner.transfer_to(py, &slot, StrictUsizeArg::ZERO).unwrap();
                let ordinary_err = DynComRaw::_rollback_transfer(
                    &fresh_state,
                    &owner,
                    &slot,
                    StrictUsizeArg::ZERO,
                )
                .unwrap_err();
                assert!(ordinary_err.is_instance_of::<PyRuntimeError>(py));
                // Unrelated `fresh_state` must NOT have been mutated to ROLLED_BACK.
                assert_eq!(
                    fresh_state.state.load(Ordering::Acquire),
                    DISPATCH_STATE_READY
                );
                // Re-adopt via assume_transferred so we have a clean live `owner` again.
                let slot0_ptr = DynComRawPointer {
                    kind: Mutex::new(RawPointerKind::External(
                        slot.allocation.read_usize(0).unwrap(),
                    )),
                };
                slot.allocation.write_usize(0, 0).unwrap();
                let owner =
                    DynComRawOwnedComPointer::assume_transferred(py, &slot0_ptr, None).unwrap();

                // 2. Multiple transfers bound to the SAME `READY` state roll back in
                //    reverse order and transition `READY -> ROLLED_BACK`, blocking any
                //    subsequent `_invoke_all_tracked` (`vtable_calls == 0`)!
                let ready_state = DynComRaw::_create_dispatch_state();
                let offset1 = StrictUsizeArg(size_of::<usize>());
                DynComRaw::_transfer_for_dispatch(
                    py,
                    &ready_state,
                    &owner,
                    &slot,
                    StrictUsizeArg::ZERO,
                )
                .unwrap();
                DynComRaw::_transfer_for_dispatch(py, &ready_state, &owner2, &slot, offset1)
                    .unwrap();
                // Unrelated `fresh_state` (still READY) MUST fail closed without touching
                // slot, owner, or `fresh_state`!
                let wrong_ready_err =
                    DynComRaw::_rollback_transfer(&fresh_state, &owner2, &slot, offset1)
                        .unwrap_err();
                assert!(wrong_ready_err.is_instance_of::<PyRuntimeError>(py));
                assert!(owner2.is_released().unwrap());
                assert_eq!(
                    slot.allocation.read_usize(offset1.0).unwrap(),
                    raw2 as usize
                );
                assert_eq!(
                    fresh_state.state.load(Ordering::Acquire),
                    DISPATCH_STATE_READY
                );

                // Roll back BOTH transfers on `ready_state` in reverse order.
                DynComRaw::_rollback_transfer(&ready_state, &owner2, &slot, offset1).unwrap();
                assert_eq!(
                    ready_state.state.load(Ordering::Acquire),
                    DISPATCH_STATE_ROLLED_BACK
                );
                DynComRaw::_rollback_transfer(&ready_state, &owner, &slot, StrictUsizeArg::ZERO)
                    .unwrap();
                assert!(!owner.is_released().unwrap());
                assert!(!owner2.is_released().unwrap());
                assert_eq!(slot.allocation.read_usize(0).unwrap(), 0);
                assert_eq!(slot.allocation.read_usize(offset1.0).unwrap(), 0);

                // Subsequent `_invoke_all_tracked` on rolled-back `ready_state` MUST fail
                // closed with RuntimeError and `vtable_calls == 0`!
                let post_rb_invoke_err = DynComRaw::_invoke_all_tracked(
                    py,
                    &method,
                    recv_val.bind(py),
                    None,
                    &ready_state,
                )
                .err()
                .expect("expected RuntimeError invoking rolled-back state");
                assert!(post_rb_invoke_err.is_instance_of::<PyRuntimeError>(py));
                assert_eq!(recv.vtable_calls.load(Ordering::Acquire), 0);
                // `_transfer_for_dispatch` on a non-READY state must also fail closed.
                assert!(
                    DynComRaw::_transfer_for_dispatch(
                        py,
                        &ready_state,
                        &owner,
                        &slot,
                        StrictUsizeArg::ZERO,
                    )
                    .is_err()
                );

                // 3. Multiple transfers bound to a `FAILED_PRE_DISPATCH` state roll back
                //    in reverse order; mismatched slot and unrelated FAILED_PRE_DISPATCH
                //    states are rejected!
                let failed_state = DynComRaw::_create_dispatch_state();
                DynComRaw::_transfer_for_dispatch(
                    py,
                    &failed_state,
                    &owner,
                    &slot,
                    StrictUsizeArg::ZERO,
                )
                .unwrap();
                DynComRaw::_transfer_for_dispatch(py, &failed_state, &owner2, &slot, offset1)
                    .unwrap();
                assert!(
                    DynComRaw::_invoke_all_tracked(
                        py,
                        &method,
                        bad_receiver.bind(py),
                        None,
                        &failed_state,
                    )
                    .is_err()
                );
                assert!(!DynComRaw::_dispatch_entered(&failed_state));

                // Reusing `failed_state` must fail closed with RuntimeError.
                let reuse_err = DynComRaw::_invoke_all_tracked(
                    py,
                    &method,
                    bad_receiver.bind(py),
                    None,
                    &failed_state,
                )
                .err()
                .expect("expected RuntimeError on reused failed_state");
                assert!(reuse_err.is_instance_of::<PyRuntimeError>(py));

                // Mismatched memory slot must be rejected by `_rollback_transfer`.
                other_slot.allocation.write_usize(0, raw as usize).unwrap();
                assert!(
                    DynComRaw::_rollback_transfer(
                        &failed_state,
                        &owner,
                        &other_slot,
                        StrictUsizeArg::ZERO,
                    )
                    .is_err()
                );
                other_slot.release().unwrap();

                // Roll back BOTH transfers in reverse order on `failed_state`.
                DynComRaw::_rollback_transfer(&failed_state, &owner2, &slot, offset1).unwrap();
                DynComRaw::_rollback_transfer(&failed_state, &owner, &slot, StrictUsizeArg::ZERO)
                    .unwrap();
                assert!(!owner.is_released().unwrap());
                assert!(!owner2.is_released().unwrap());
                assert_eq!(owner.address().unwrap(), raw as usize);
                assert_eq!(owner2.address().unwrap(), raw2 as usize);
                assert_eq!(slot.allocation.read_usize(0).unwrap(), 0);
                assert_eq!(slot.allocation.read_usize(offset1.0).unwrap(), 0);
                // Rolling back again into a live owner must fail closed.
                assert!(
                    DynComRaw::_rollback_transfer(
                        &failed_state,
                        &owner,
                        &slot,
                        StrictUsizeArg::ZERO,
                    )
                    .is_err()
                );

                // 4. Post-dispatch (`ENTERED`): neither the entered state NOR a fresh
                //    `READY` state NOR an unrelated `FAILED_PRE_DISPATCH` state can
                //    authorize rollback!
                let entered_state = DynComRaw::_create_dispatch_state();
                DynComRaw::_transfer_for_dispatch(
                    py,
                    &entered_state,
                    &owner,
                    &slot,
                    StrictUsizeArg::ZERO,
                )
                .unwrap();
                DynComRaw::_invoke_all_tracked(
                    py,
                    &method,
                    recv_val.bind(py),
                    None,
                    &entered_state,
                )
                .unwrap();
                assert!(DynComRaw::_dispatch_entered(&entered_state));
                assert_eq!(recv.vtable_calls.load(Ordering::Acquire), 1);

                // Second call on the same state must fail with RuntimeError AND
                // preserve `_dispatch_entered(&entered_state) == true`!
                let second_err = DynComRaw::_invoke_all_tracked(
                    py,
                    &method,
                    bad_receiver.bind(py),
                    None,
                    &entered_state,
                )
                .err()
                .expect("expected RuntimeError on reused entered_state");
                assert!(second_err.is_instance_of::<PyRuntimeError>(py));
                assert!(DynComRaw::_dispatch_entered(&entered_state));

                // Rolling back with entered state, fresh READY state, or unrelated
                // FAILED_PRE_DISPATCH state MUST all fail closed with RuntimeError!
                for bad_state in [&entered_state, &fresh_state, &failed_state] {
                    let rb_err = DynComRaw::_rollback_transfer(
                        bad_state,
                        &owner,
                        &slot,
                        StrictUsizeArg::ZERO,
                    )
                    .unwrap_err();
                    assert!(rb_err.is_instance_of::<PyRuntimeError>(py));
                    assert!(owner.is_released().unwrap());
                    assert_eq!(slot.allocation.read_usize(0).unwrap(), raw as usize);
                }

                // Clean up slot via assume_transferred + release, and release owner2.
                let slot_ptr = DynComRawPointer {
                    kind: Mutex::new(RawPointerKind::External(raw as usize)),
                };
                let reclaimed =
                    DynComRawOwnedComPointer::assume_transferred(py, &slot_ptr, None).unwrap();
                reclaimed.release(py).unwrap();
                owner2.release(py).unwrap();
                assert_eq!(obj.releases.load(Ordering::Acquire), 1);
                assert_eq!(obj.on_gil_releases.load(Ordering::Acquire), 0);
                assert_eq!(obj2.releases.load(Ordering::Acquire), 1);
                assert_eq!(obj2.on_gil_releases.load(Ordering::Acquire), 0);

                recv_val.bind(py).get().release_for_test(py).unwrap();
                slot.release().unwrap();
                unsafe { CoUninitialize() };
            });
        });
        handle.join().unwrap();
    }

    #[test]
    fn dispatch_state_rejects_cross_thread_mutations_while_allowing_entered_reads() {
        Python::initialize();
        let owner_state = DynComRaw::_create_dispatch_state();
        assert!(!DynComRaw::_dispatch_entered(&owner_state));

        let foreign = thread::spawn(move || {
            Python::attach(|py| {
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("STA init") };
                let mut obj = GilCheckingComObject::new();
                let raw = obj.as_raw();
                let foreign_owner = DynComRawOwnedComPointer {
                    state: PyRawComReference::new(unsafe { IUnknown::from_raw(raw) }).unwrap(),
                };
                let foreign_slot = DynComRawMemory {
                    allocation: dynwinrt::com::raw::RawAllocation::allocate(
                        size_of::<usize>(),
                        align_of::<usize>(),
                    )
                    .unwrap(),
                };
                let iface = DynComInterface::register_iunknown_for_test(
                    "Tests.ICrossThreadState",
                    GUID::from_u128(0x22223333_4444_5555_6666_777788889999),
                );
                let iface =
                    iface.add_method_at_for_test(3, "Noop", &DynComMethodSig::new_for_test());
                let method = iface.method_for_test(3);
                let bad_recv = Py::new(py, DynComValue::null_value_internal()).unwrap();

                // Safe atomic read succeeds on foreign thread.
                assert!(!DynComRaw::_dispatch_entered(&owner_state));

                // All mutating operations on `owner_state` MUST fail closed with RuntimeError.
                let transfer_err = DynComRaw::_transfer_for_dispatch(
                    py,
                    &owner_state,
                    &foreign_owner,
                    &foreign_slot,
                    StrictUsizeArg::ZERO,
                )
                .unwrap_err();
                assert!(transfer_err.is_instance_of::<PyRuntimeError>(py));
                assert!(!foreign_owner.is_released().unwrap());

                let invoke_err = DynComRaw::_invoke_all_tracked(
                    py,
                    &method,
                    bad_recv.bind(py),
                    None,
                    &owner_state,
                )
                .err()
                .expect("expected RuntimeError on cross-thread _invoke_all_tracked");
                assert!(invoke_err.is_instance_of::<PyRuntimeError>(py));

                let rollback_err = DynComRaw::_rollback_transfer(
                    &owner_state,
                    &foreign_owner,
                    &foreign_slot,
                    StrictUsizeArg::ZERO,
                )
                .unwrap_err();
                assert!(rollback_err.is_instance_of::<PyRuntimeError>(py));

                // `owner_state` must remain untouched in READY state.
                assert_eq!(
                    owner_state.state.load(Ordering::Acquire),
                    DISPATCH_STATE_READY
                );

                foreign_owner.release(py).unwrap();
                foreign_slot.release().unwrap();
                unsafe { CoUninitialize() };
                owner_state
            })
        })
        .join()
        .unwrap();

        // Owner thread still sees READY and can safely read `_dispatch_entered`.
        assert_eq!(foreign.state.load(Ordering::Acquire), DISPATCH_STATE_READY);
        assert!(!DynComRaw::_dispatch_entered(&foreign));
    }

    #[test]
    fn reentrant_in_place_variant_clear_rejects_external_pointer_and_owned_memory_double_clear() {
        Python::initialize();
        let handle = thread::spawn(|| {
            Python::attach(|py| {
                unsafe { CoInitializeEx(None, WIN_STA).ok().expect("STA init") };

                #[repr(C)]
                struct ReentrantClearObj {
                    vtable: *const IUnknown_Vtbl,
                    releases: AtomicU32,
                    reentrant_same_ext_rejected: AtomicBool,
                    reentrant_fresh_ext_rejected: AtomicBool,
                    reentrant_mem_rejected: AtomicBool,
                    reentrant_slice_rejected: AtomicBool,
                    reentrant_owned_ptr_rejected: AtomicBool,
                    ext_ptr: Option<Py<DynComRawPointer>>,
                    mem: Option<Py<DynComRawMemory>>,
                    addr: usize,
                }

                unsafe extern "system" fn rc_qi(
                    this: *mut c_void,
                    iid: *const GUID,
                    result: *mut *mut c_void,
                ) -> HRESULT {
                    if unsafe { *iid } == IUnknown::IID {
                        unsafe { *result = this };
                        HRESULT(0)
                    } else {
                        unsafe { *result = std::ptr::null_mut() };
                        E_NOINTERFACE
                    }
                }
                unsafe extern "system" fn rc_addref(_this: *mut c_void) -> u32 {
                    2
                }
                unsafe extern "system" fn rc_release(this: *mut c_void) -> u32 {
                    let obj = unsafe { &*this.cast::<ReentrantClearObj>() };
                    let count = obj.releases.fetch_add(1, Ordering::AcqRel);
                    // Only attempt reentrant double-clear on the first Release;
                    // if a bug allowed double-clear, `releases` would become > 1.
                    if count == 0 {
                        Python::attach(|py| {
                            if let Some(ref ext_ptr) = obj.ext_ptr {
                                let err = DynComRawCleanup::variant_clear(
                                    py,
                                    ext_ptr.bind(py).as_any(),
                                    None,
                                )
                                .unwrap_err();
                                obj.reentrant_same_ext_rejected.store(
                                    err.is_instance_of::<PyRuntimeError>(py),
                                    Ordering::Release,
                                );
                            }
                            let fresh_ext = Py::new(
                                py,
                                DynComRawPointer {
                                    kind: Mutex::new(RawPointerKind::External(obj.addr)),
                                },
                            )
                            .unwrap();
                            let err = DynComRawCleanup::variant_clear(
                                py,
                                fresh_ext.bind(py).as_any(),
                                None,
                            )
                            .unwrap_err();
                            obj.reentrant_fresh_ext_rejected
                                .store(err.is_instance_of::<PyRuntimeError>(py), Ordering::Release);

                            if let Some(ref mem) = obj.mem {
                                let err_in = DynComRawCleanup::variant_clear_in(
                                    py,
                                    mem.bind(py).get(),
                                    StrictUsizeArg::ZERO,
                                )
                                .unwrap_err();
                                obj.reentrant_mem_rejected.store(
                                    err_in.is_instance_of::<PyRuntimeError>(py),
                                    Ordering::Release,
                                );

                                let sub = DynComRawMemory {
                                    allocation: mem
                                        .bind(py)
                                        .get()
                                        .allocation
                                        .slice(0, size_of::<VARIANT>(), None)
                                        .unwrap(),
                                };
                                let err_slice = DynComRawCleanup::variant_clear_in(
                                    py,
                                    &sub,
                                    StrictUsizeArg::ZERO,
                                )
                                .unwrap_err();
                                obj.reentrant_slice_rejected.store(
                                    err_slice.is_instance_of::<PyRuntimeError>(py),
                                    Ordering::Release,
                                );

                                let owned_ptr = Py::new(
                                    py,
                                    mem.bind(py).get().pointer(StrictUsizeArg::ZERO).unwrap(),
                                )
                                .unwrap();
                                let err_owned_ptr = DynComRawCleanup::variant_clear(
                                    py,
                                    owned_ptr.bind(py).as_any(),
                                    None,
                                )
                                .unwrap_err();
                                obj.reentrant_owned_ptr_rejected.store(
                                    err_owned_ptr.is_instance_of::<PyRuntimeError>(py),
                                    Ordering::Release,
                                );
                            }
                        });
                    }
                    0
                }
                static RC_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
                    QueryInterface: rc_qi,
                    AddRef: rc_addref,
                    Release: rc_release,
                };

                let write_vt_unknown = |mem: &DynComRawMemory, raw_unk: *mut c_void| {
                    let variant = VARIANT {
                        Anonymous: VARIANT_0 {
                            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                                vt: VT_UNKNOWN,
                                wReserved1: 0,
                                wReserved2: 0,
                                wReserved3: 0,
                                Anonymous: VARIANT_0_0_0 {
                                    punkVal: ManuallyDrop::new(Some(unsafe {
                                        IUnknown::from_raw(raw_unk)
                                    })),
                                },
                            }),
                        },
                    };
                    let bytes = unsafe {
                        std::slice::from_raw_parts(
                            (&variant as *const VARIANT).cast::<u8>(),
                            size_of::<VARIANT>(),
                        )
                    };
                    mem.allocation.write_bytes(0, bytes).unwrap();
                    std::mem::forget(variant);
                };

                // Case 1: External DynComRawPointer -> variant_clear(ext_ptr).
                let mem1 = Py::new(
                    py,
                    DynComRawMemory {
                        allocation: dynwinrt::com::raw::RawAllocation::allocate(
                            size_of::<VARIANT>(),
                            align_of::<VARIANT>(),
                        )
                        .unwrap(),
                    },
                )
                .unwrap();
                let addr1 = mem1.bind(py).get().allocation.pointer_address(0).unwrap();
                let ext_ptr1 = Py::new(
                    py,
                    DynComRawPointer {
                        kind: Mutex::new(RawPointerKind::External(addr1)),
                    },
                )
                .unwrap();
                let mut obj1 = Box::new(ReentrantClearObj {
                    vtable: &RC_VTBL,
                    releases: AtomicU32::new(0),
                    reentrant_same_ext_rejected: AtomicBool::new(false),
                    reentrant_fresh_ext_rejected: AtomicBool::new(false),
                    reentrant_mem_rejected: AtomicBool::new(false),
                    reentrant_slice_rejected: AtomicBool::new(false),
                    reentrant_owned_ptr_rejected: AtomicBool::new(false),
                    ext_ptr: Some(ext_ptr1.clone_ref(py)),
                    mem: Some(mem1.clone_ref(py)),
                    addr: addr1,
                });
                write_vt_unknown(
                    mem1.bind(py).get(),
                    (&mut *obj1 as *mut ReentrantClearObj).cast(),
                );
                DynComRawCleanup::variant_clear(py, ext_ptr1.bind(py).as_any(), None).unwrap();
                assert_eq!(obj1.releases.load(Ordering::Acquire), 1);
                assert!(obj1.reentrant_same_ext_rejected.load(Ordering::Acquire));
                assert!(obj1.reentrant_fresh_ext_rejected.load(Ordering::Acquire));
                assert!(obj1.reentrant_mem_rejected.load(Ordering::Acquire));
                assert!(obj1.reentrant_slice_rejected.load(Ordering::Acquire));
                assert!(obj1.reentrant_owned_ptr_rejected.load(Ordering::Acquire));
                // After outer clear completes, external pointer is restored (not consumed)
                // and subsequent clear on VT_EMPTY succeeds cleanly!
                assert_eq!(ext_ptr1.bind(py).get().address().unwrap(), addr1);
                DynComRawCleanup::variant_clear(py, ext_ptr1.bind(py).as_any(), None).unwrap();
                obj1.ext_ptr = None;
                obj1.mem = None;
                mem1.bind(py).get().release().unwrap();

                // Case 2: Owned DynComRawMemory -> variant_clear_in(mem2, 0).
                let mem2 = Py::new(
                    py,
                    DynComRawMemory {
                        allocation: dynwinrt::com::raw::RawAllocation::allocate(
                            size_of::<VARIANT>(),
                            align_of::<VARIANT>(),
                        )
                        .unwrap(),
                    },
                )
                .unwrap();
                let addr2 = mem2.bind(py).get().allocation.pointer_address(0).unwrap();
                let mut obj2 = Box::new(ReentrantClearObj {
                    vtable: &RC_VTBL,
                    releases: AtomicU32::new(0),
                    reentrant_same_ext_rejected: AtomicBool::new(false),
                    reentrant_fresh_ext_rejected: AtomicBool::new(false),
                    reentrant_mem_rejected: AtomicBool::new(false),
                    reentrant_slice_rejected: AtomicBool::new(false),
                    reentrant_owned_ptr_rejected: AtomicBool::new(false),
                    ext_ptr: None,
                    mem: Some(mem2.clone_ref(py)),
                    addr: addr2,
                });
                write_vt_unknown(
                    mem2.bind(py).get(),
                    (&mut *obj2 as *mut ReentrantClearObj).cast(),
                );
                DynComRawCleanup::variant_clear_in(py, mem2.bind(py).get(), StrictUsizeArg::ZERO)
                    .unwrap();
                assert_eq!(obj2.releases.load(Ordering::Acquire), 1);
                assert!(obj2.reentrant_fresh_ext_rejected.load(Ordering::Acquire));
                assert!(obj2.reentrant_mem_rejected.load(Ordering::Acquire));
                assert!(obj2.reentrant_slice_rejected.load(Ordering::Acquire));
                assert!(obj2.reentrant_owned_ptr_rejected.load(Ordering::Acquire));
                // Span was released cleanly on exit -> clearing VT_EMPTY succeeds.
                DynComRawCleanup::variant_clear_in(py, mem2.bind(py).get(), StrictUsizeArg::ZERO)
                    .unwrap();
                obj2.mem = None;
                mem2.bind(py).get().release().unwrap();

                unsafe { CoUninitialize() };
            });
        });
        handle.join().unwrap();
    }
}
