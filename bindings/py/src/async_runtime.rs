// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, Weak};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use crate::errors::{
    map_dynwinrt_error, map_dynwinrt_error_with_context, map_windows_error_with_context,
};
use crate::runtime::{
    DetachedValue, DynWinRTValue, NativeOwner, callback_native_argument,
    current_native_owner_thread, detach_native, ensure_native_access_thread,
    ensure_native_owner_thread, ensure_python_callbacks_open, log_unsafe_native_owner_drop,
    must_quarantine_owner, native_value_is_agile_core, run_or_defer_terminal_notification,
    track_native_owner, tracked_detached_value, with_python_callback,
    with_python_terminal_callback, wrap_python_callback_context,
};
use dynwinrt::AsyncStatus;
use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyList;
use windows::Win32::Foundation::CO_E_NOTINITIALIZED;
use windows::Win32::System::Com::{
    APTTYPE_CURRENT, APTTYPE_MAINSTA, APTTYPE_STA, APTTYPEQUALIFIER, APTTYPEQUALIFIER_NONE,
    CoGetApartmentType,
};

/// Default bounded drain duration for already-cancelled agile operations at
/// `RoApartment` / `ProjectedLifetimeScope` close and `atexit`.
pub(crate) const DEFAULT_CANCEL_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(feature = "test-hooks")]
thread_local! {
    static TOKIO_RO_INITIALIZED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "test-hooks")]
pub(crate) static MTA_THREAD_EVENTS: Mutex<Vec<(bool, u32)>> = Mutex::new(Vec::new());

#[cfg(feature = "test-hooks")]
pub(crate) fn runtime_builder() -> tokio::runtime::Builder {
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.enable_all();
    builder.on_thread_start(|| {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
            .expect("failed to initialize a dynwinrt asyncio worker as MTA");
        TOKIO_RO_INITIALIZED.set(true);
        MTA_THREAD_EVENTS.lock().unwrap().push((true, unsafe {
            windows::Win32::System::Threading::GetCurrentThreadId()
        }));
    });
    builder.on_thread_stop(|| {
        if TOKIO_RO_INITIALIZED.replace(false) {
            unsafe { RoUninitialize() };
            MTA_THREAD_EVENTS.lock().unwrap().push((false, unsafe {
                windows::Win32::System::Threading::GetCurrentThreadId()
            }));
        }
    });
    builder
}

// ======================================================================
// Pure-Rust in-flight counter, callback gates, and cancelled-op tracking
// ======================================================================

thread_local! {
    static ACTIVE_IN_FLIGHT_COUNTERS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct InFlightCounter {
    count: AtomicUsize,
    mutex: Mutex<()>,
    condvar: Condvar,
}

impl InFlightCounter {
    pub(crate) fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
            mutex: Mutex::new(()),
            condvar: Condvar::new(),
        }
    }

    fn key(&self) -> usize {
        (self as *const Self) as usize
    }

    fn enter(self: &Arc<Self>) -> InFlightGuard {
        self.count.fetch_add(1, Ordering::AcqRel);
        let key = self.key();
        let tracked_local = ACTIVE_IN_FLIGHT_COUNTERS
            .try_with(|active| {
                active.borrow_mut().push(key);
                true
            })
            .unwrap_or(false);
        InFlightGuard {
            counter: self.clone(),
            tracked_local,
        }
    }

    pub(crate) fn is_held_by_current_thread(&self) -> bool {
        let key = self.key();
        ACTIVE_IN_FLIGHT_COUNTERS
            .try_with(|active| active.borrow().contains(&key))
            .unwrap_or(false)
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.count.load(Ordering::Acquire) == 0
    }

    pub(crate) fn wait_idle_until(&self, deadline: Option<Instant>) -> bool {
        if self.count.load(Ordering::Acquire) == 0 {
            return true;
        }
        let mut guard = self
            .mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if self.count.load(Ordering::Acquire) == 0 {
                return true;
            }
            match deadline {
                None => {
                    guard = self
                        .condvar
                        .wait(guard)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                Some(limit) => {
                    let now = Instant::now();
                    let Some(remaining) = limit.checked_duration_since(now) else {
                        return self.count.load(Ordering::Acquire) == 0;
                    };
                    if remaining.is_zero() {
                        return self.count.load(Ordering::Acquire) == 0;
                    }
                    let (next, res) = self
                        .condvar
                        .wait_timeout(guard, remaining)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard = next;
                    if self.count.load(Ordering::Acquire) == 0 {
                        return true;
                    }
                    if res.timed_out() {
                        return false;
                    }
                }
            }
        }
    }
}

struct InFlightGuard {
    counter: Arc<InFlightCounter>,
    tracked_local: bool,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.tracked_local {
            let key = self.counter.key();
            let _ = ACTIVE_IN_FLIGHT_COUNTERS.try_with(|active| {
                let mut active = active.borrow_mut();
                if let Some(pos) = active.iter().rposition(|&item| item == key) {
                    active.remove(pos);
                }
            });
        }
        if self.counter.count.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _guard = self
                .counter
                .mutex
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            self.counter.condvar.notify_all();
        }
    }
}

static ACTIVE_ASYNC_GATES: LazyLock<Mutex<Vec<Weak<AtomicBool>>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

fn register_async_gate(gate: &Arc<AtomicBool>) {
    let mut gates = ACTIVE_ASYNC_GATES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    gates.retain(|entry| entry.strong_count() > 0);
    gates.push(Arc::downgrade(gate));
}

pub(crate) fn deactivate_all_async_gates() {
    let gates = {
        let mut guard = ACTIVE_ASYNC_GATES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *guard)
    };
    for gate in gates {
        if let Some(gate) = gate.upgrade() {
            gate.store(false, Ordering::Release);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ReleaseTarget {
    Apartment,
    Scope,
}

impl ReleaseTarget {
    fn subject(self) -> &'static str {
        match self {
            Self::Apartment => "the COM apartment",
            Self::Scope => "the projection lifetime scope",
        }
    }
}

/// Pure-Rust entry tracking a cancelled WinRT async operation until it reaches
/// terminal completion and all native progress callbacks exit.
/// Holds NO COM pointers and NO Python objects.
#[derive(Clone)]
struct PendingCancelledEntry {
    completion: dynwinrt::AsyncCompletion,
    progress_in_flight: Arc<InFlightCounter>,
    scope_ids: Arc<Mutex<Vec<u64>>>,
    is_agile: bool,
    owner_thread: NativeOwner,
}

impl PendingCancelledEntry {
    fn is_settled(&self) -> bool {
        self.completion.is_completed() && self.progress_in_flight.is_idle()
    }

    fn belongs_to_scope(&self, scope_id: u64) -> bool {
        self.scope_ids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&scope_id)
    }

    fn wait_settled_until(&self, deadline: Option<Instant>) -> bool {
        if !self.completion.is_completed() {
            match deadline {
                None => {
                    let _ = self.completion.wait_terminal();
                }
                Some(limit) => {
                    let now = Instant::now();
                    let Some(remaining) = limit.checked_duration_since(now) else {
                        return false;
                    };
                    if remaining.is_zero()
                        || self.completion.wait_terminal_timeout(remaining).is_none()
                    {
                        return false;
                    }
                }
            }
        }
        self.progress_in_flight.wait_idle_until(deadline)
    }
}

static PENDING_CANCELLED_OPS: LazyLock<Mutex<Vec<PendingCancelledEntry>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

fn register_pending_cancelled(entry: PendingCancelledEntry) {
    if entry.is_settled() {
        return;
    }
    let mut pending = PENDING_CANCELLED_OPS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    pending.retain(|item| !item.is_settled());
    if !pending
        .iter()
        .any(|existing| Arc::ptr_eq(existing.completion.state(), entry.completion.state()))
    {
        pending.push(entry);
    }
}

pub(crate) fn prune_settled_cancelled() {
    let mut pending = PENDING_CANCELLED_OPS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    pending.retain(|item| !item.is_settled());
}

pub(crate) fn has_unsettled_cancelled_ops() -> bool {
    let mut pending = PENDING_CANCELLED_OPS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    pending.retain(|item| !item.is_settled());
    !pending.is_empty()
}

fn wait_entries_until_deadline(
    entries: &[PendingCancelledEntry],
    deadline: Option<Instant>,
) -> bool {
    for entry in entries {
        if !entry.wait_settled_until(deadline) {
            return false;
        }
    }
    true
}

fn wait_entries_until(entries: &[PendingCancelledEntry], timeout: Duration) -> bool {
    wait_entries_until_deadline(entries, Instant::now().checked_add(timeout))
}

fn drain_cancelled_entries(
    py: Python<'_>,
    entries: Vec<PendingCancelledEntry>,
    target: ReleaseTarget,
    timeout: Duration,
) -> PyResult<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let subject = target.subject();
    if entries
        .iter()
        .any(|entry| entry.progress_in_flight.is_held_by_current_thread())
    {
        return Err(PyRuntimeError::new_err(format!(
            "cannot close {subject} from inside an active WinRT progress callback; return from the callback and retry"
        )));
    }
    if entries.iter().any(|entry| !entry.is_agile) {
        return Err(PyRuntimeError::new_err(format!(
            "cannot close {subject} while a cancelled non-agile WinRT async operation has not reached terminal state; await or settle it, then retry on the owner thread"
        )));
    }
    if has_running_event_loop(py)? {
        return Err(PyRuntimeError::new_err(format!(
            "cannot close {subject} while a cancelled WinRT async operation is still winding down on a running asyncio event loop; await cancellation completion and retry"
        )));
    }
    let settled = py.detach(|| wait_entries_until(&entries, timeout));
    prune_settled_cancelled();
    if !settled {
        return Err(PyRuntimeError::new_err(format!(
            "timed out waiting for a cancelled WinRT async operation to reach terminal state before closing {subject}; settle it and retry on the owner thread"
        )));
    }
    Ok(())
}

/// Drain all cancelled native async operations owned by `owner` before
/// closing its final managed `RoApartment` / `ro_uninitialize`.
/// Returns `Ok(true)` if any pending cancelled entries were found and drained.
pub(crate) fn drain_pending_cancelled_for_owner(
    py: Python<'_>,
    owner: NativeOwner,
    timeout: Duration,
) -> PyResult<bool> {
    let entries: Vec<PendingCancelledEntry> = {
        let mut pending = PENDING_CANCELLED_OPS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending.retain(|item| !item.is_settled());
        pending
            .iter()
            .filter(|item| item.owner_thread == owner)
            .cloned()
            .collect()
    };
    let had_entries = !entries.is_empty();
    drain_cancelled_entries(py, entries, ReleaseTarget::Apartment, timeout)?;
    Ok(had_entries)
}

/// Drain cancelled native async operations tracked by one `ProjectedLifetimeScope`.
pub(crate) fn drain_pending_cancelled_for_scope(
    py: Python<'_>,
    scope_id: u64,
    timeout: Duration,
) -> PyResult<()> {
    let entries: Vec<PendingCancelledEntry> = {
        let mut pending = PENDING_CANCELLED_OPS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending.retain(|item| !item.is_settled());
        pending
            .iter()
            .filter(|item| item.belongs_to_scope(scope_id))
            .cloned()
            .collect()
    };
    drain_cancelled_entries(py, entries, ReleaseTarget::Scope, timeout)
}

/// Drain or fail-closed on unsettled cancelled operations before
/// `shutdown_python_callbacks()` closes the callback gate.
pub(crate) fn drain_pending_cancelled_for_shutdown_gate(
    py: Python<'_>,
    timeout: Duration,
) -> PyResult<()> {
    let entries: Vec<PendingCancelledEntry> = {
        let mut pending = PENDING_CANCELLED_OPS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending.retain(|item| !item.is_settled());
        pending.clone()
    };
    if entries.is_empty() {
        return Ok(());
    }
    if entries
        .iter()
        .any(|entry| entry.progress_in_flight.is_held_by_current_thread())
    {
        return Err(PyRuntimeError::new_err(
            "cannot shut down Python WinRT callbacks from inside an active WinRT progress callback; return from the callback and retry",
        ));
    }
    if entries.iter().any(|entry| !entry.is_agile) {
        return Err(PyRuntimeError::new_err(
            "cannot shut down Python WinRT callbacks while a cancelled non-agile WinRT async operation has not reached terminal state; settle it and retry",
        ));
    }
    if has_running_event_loop(py)? {
        return Err(PyRuntimeError::new_err(
            "cannot shut down Python WinRT callbacks while a cancelled WinRT async operation is still winding down on a running asyncio event loop; await cancellation completion and retry",
        ));
    }
    let settled = py.detach(|| wait_entries_until(&entries, timeout));
    prune_settled_cancelled();
    if !settled {
        return Err(PyRuntimeError::new_err(
            "timed out waiting for a cancelled WinRT async operation to reach terminal state before shutting down Python WinRT callbacks; settle it and retry",
        ));
    }
    Ok(())
}

/// Best-effort bounded drain of all agile cancelled async operations before
/// `Py_FinalizeEx` (`atexit`) using a caller-supplied shared deadline.
/// Returns the count of operations still unsettled.
pub(crate) fn drain_all_cancelled_until(py: Python<'_>, deadline: Option<Instant>) -> usize {
    let (agile_entries, skipped_count): (Vec<PendingCancelledEntry>, usize) = {
        let mut pending = PENDING_CANCELLED_OPS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending.retain(|item| !item.is_settled());
        let mut agile = Vec::new();
        let mut skipped = 0usize;
        for item in pending.iter() {
            if item.is_agile && !item.progress_in_flight.is_held_by_current_thread() {
                agile.push(item.clone());
            } else {
                skipped += 1;
            }
        }
        (agile, skipped)
    };
    if !agile_entries.is_empty() {
        py.detach(|| {
            let _ = wait_entries_until_deadline(&agile_entries, deadline);
        });
    }
    let remaining = {
        let mut pending = PENDING_CANCELLED_OPS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending.retain(|item| !item.is_settled());
        pending.len()
    };
    remaining.max(skipped_count)
}

#[pyfunction]
pub(crate) fn _dynwinrt_drain_scope_cancelled(py: Python<'_>, scope_id: u64) -> PyResult<()> {
    drain_pending_cancelled_for_scope(py, scope_id, DEFAULT_CANCEL_DRAIN_TIMEOUT)
}

// ======================================================================
// SharedAsyncState — coordinates one WinRT IAsyncInfo across raw + wrapped
// ======================================================================

struct RawProgressDispatcher {
    callback: Py<PyAny>,
    callback_for_error: Py<PyAny>,
    active: Arc<AtomicBool>,
}

enum CompletionSlot {
    Empty,
    Attaching(ThreadId),
    Ready(dynwinrt::AsyncCompletion),
}

struct CompletionAttachGuard<'a> {
    state: &'a SharedAsyncState,
    committed: bool,
}

impl Drop for CompletionAttachGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let mut slot = self
                .state
                .completion
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if matches!(*slot, CompletionSlot::Attaching(_)) {
                *slot = CompletionSlot::Empty;
            }
            self.state.completion_cv.notify_all();
        }
    }
}

/// Shared lifecycle state for one WinRT async operation, shared between a
/// `DynWinRTValue` and any `_DynWinRTAsync` / `_DynWinRTAsyncWithProgress`
/// constructed from it so `SetCompleted` is called at most once.
pub(crate) struct SharedAsyncState {
    _live: crate::diagnostics::LiveGuard,
    completion: Mutex<CompletionSlot>,
    completion_cv: Condvar,
    cancel_requested: AtomicBool,
    progress_registered: AtomicBool,
    progress_active: Arc<AtomicBool>,
    progress_in_flight: Arc<InFlightCounter>,
    scope_ids: Arc<Mutex<Vec<u64>>>,
    raw_progress: Mutex<Option<Arc<RawProgressDispatcher>>>,
    is_agile: bool,
    owner_thread: NativeOwner,
}

impl SharedAsyncState {
    pub(crate) fn with_agility(is_agile: bool) -> Self {
        // Strictly monotonic one-way gate: starts open and is only ever
        // cleared on cancellation, terminal completion, or shutdown.
        let progress_active = Arc::new(AtomicBool::new(true));
        register_async_gate(&progress_active);
        Self {
            _live: crate::diagnostics::LiveGuard::new(&crate::diagnostics::ASYNC_OPERATIONS),
            completion: Mutex::new(CompletionSlot::Empty),
            completion_cv: Condvar::new(),
            cancel_requested: AtomicBool::new(false),
            progress_registered: AtomicBool::new(false),
            progress_active,
            progress_in_flight: Arc::new(InFlightCounter::new()),
            scope_ids: Arc::new(Mutex::new(Vec::new())),
            raw_progress: Mutex::new(None),
            is_agile,
            owner_thread: NativeOwner::current(),
        }
    }

    pub(crate) fn new(info: &dynwinrt::AsyncInfo) -> Self {
        Self::with_agility(info.is_agile())
    }

    pub(crate) fn register_scope_id(&self, scope_id: u64) {
        let mut ids = self
            .scope_ids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !ids.contains(&scope_id) {
            ids.push(scope_id);
        }
    }

    pub(crate) fn is_agile(&self) -> bool {
        self.is_agile
    }

    pub(crate) fn can_drop_on_foreign_thread(&self) -> bool {
        self.raw_progress.try_lock().is_ok_and(|raw| raw.is_none())
    }

    pub(crate) fn cancel_requested(&self) -> bool {
        self.cancel_requested.load(Ordering::Acquire)
    }

    pub(crate) fn progress_registered(&self) -> bool {
        self.progress_registered.load(Ordering::Acquire)
    }

    pub(crate) fn has_attached_completion(&self) -> bool {
        !matches!(
            *self
                .completion
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            CompletionSlot::Empty
        )
    }

    pub(crate) fn attached_completion_status(&self) -> PyResult<Option<AsyncStatus>> {
        let slot = self
            .completion
            .lock()
            .map_err(|_| PyRuntimeError::new_err("async completion state lock was poisoned"))?;
        match &*slot {
            CompletionSlot::Ready(existing) => Ok(existing.status()),
            CompletionSlot::Empty | CompletionSlot::Attaching(_) => Ok(None),
        }
    }

    pub(crate) fn ensure_completion(
        &self,
        py: Python<'_>,
        info: &dynwinrt::AsyncInfo,
    ) -> PyResult<dynwinrt::AsyncCompletion> {
        enum AttachError {
            Poisoned,
            Reentrant,
            Native(dynwinrt::Error),
        }

        let current = thread::current().id();
        {
            let slot = self
                .completion
                .lock()
                .map_err(|_| PyRuntimeError::new_err("async completion state lock was poisoned"))?;
            match &*slot {
                CompletionSlot::Ready(existing) => return Ok(existing.clone()),
                CompletionSlot::Attaching(tid) if *tid == current => {
                    return Err(PyRuntimeError::new_err(
                        "reentrant WinRT async completion registration on the same thread is not supported",
                    ));
                }
                CompletionSlot::Empty | CompletionSlot::Attaching(_) => {}
            }
        }

        // Detach the Python GIL around BOTH the single-flight Condvar wait and
        // COM Status() / SetCompleted() so a concurrent waiter never blocks on
        // the Condvar while holding the GIL and a cross-thread native callback
        // inside attach() cannot deadlock.
        detach_native(py, info, move |info| {
            {
                let mut slot = self.completion.lock().map_err(|_| AttachError::Poisoned)?;
                loop {
                    match &*slot {
                        CompletionSlot::Ready(existing) => return Ok(existing.clone()),
                        CompletionSlot::Attaching(tid) if *tid == current => {
                            return Err(AttachError::Reentrant);
                        }
                        CompletionSlot::Attaching(_) => {
                            slot = self
                                .completion_cv
                                .wait(slot)
                                .map_err(|_| AttachError::Poisoned)?;
                        }
                        CompletionSlot::Empty => {
                            *slot = CompletionSlot::Attaching(current);
                            break;
                        }
                    }
                }
            }

            // COM Status() / SetCompleted() runs with `self.completion` unlocked
            // and the GIL released on the caller's native OS thread.
            let mut guard = CompletionAttachGuard {
                state: self,
                committed: false,
            };
            let completion =
                dynwinrt::AsyncCompletion::attach(info).map_err(AttachError::Native)?;
            {
                let mut slot = self.completion.lock().map_err(|_| AttachError::Poisoned)?;
                *slot = CompletionSlot::Ready(completion.clone());
                guard.committed = true;
                self.completion_cv.notify_all();
            }
            Ok(completion)
        })
        .map_err(|error| match error {
            AttachError::Poisoned => {
                PyRuntimeError::new_err("async completion state lock was poisoned")
            }
            AttachError::Reentrant => PyRuntimeError::new_err(
                "reentrant WinRT async completion registration on the same thread is not supported",
            ),
            AttachError::Native(error) => map_dynwinrt_error(error),
        })
    }

    /// Clear only the raw `DynWinRTValue.on_progress` dispatcher without
    /// disabling a live projected `_DynWinRTAsyncWithProgress.progress()` callback.
    pub(crate) fn clear_raw_progress(&self) {
        if let Ok(mut slot) = self.raw_progress.lock() {
            if let Some(previous) = slot.take() {
                previous.active.store(false, Ordering::Release);
            }
        }
    }

    pub(crate) fn deactivate_progress(&self) {
        self.progress_active.store(false, Ordering::Release);
        self.clear_raw_progress();
    }

    /// Synchronously deactivate progress, attach completion & register in
    /// `PENDING_CANCELLED_OPS` if still `Started`, and call `IAsyncInfo::Cancel()`.
    pub(crate) fn request_cancel(
        &self,
        py: Python<'_>,
        info: &dynwinrt::AsyncInfo,
    ) -> PyResult<()> {
        self.cancel_requested.store(true, Ordering::Release);
        self.deactivate_progress();

        // Attach single-shot completion before Cancel() so terminal notification
        // cannot be missed by a fast-canceling worker.
        if let Ok(completion) = self.ensure_completion(py, info) {
            if !completion.is_completed() || !self.progress_in_flight.is_idle() {
                register_pending_cancelled(PendingCancelledEntry {
                    completion,
                    progress_in_flight: self.progress_in_flight.clone(),
                    scope_ids: self.scope_ids.clone(),
                    is_agile: self.is_agile,
                    owner_thread: self.owner_thread,
                });
            }
        }

        detach_native(py, info, |info| info.cancel())
            .map_err(|error| map_dynwinrt_error_with_context(error, "Cancel failed"))
    }

    pub(crate) fn is_settled(&self, py: Python<'_>, info: &dynwinrt::AsyncInfo) -> PyResult<bool> {
        if !self.progress_in_flight.is_idle() {
            return Ok(false);
        }
        let completion = {
            let slot = self
                .completion
                .lock()
                .map_err(|_| PyRuntimeError::new_err("async completion state lock was poisoned"))?;
            match &*slot {
                CompletionSlot::Ready(existing) => Some(existing.clone()),
                CompletionSlot::Empty | CompletionSlot::Attaching(_) => None,
            }
        };
        if let Some(completion) = completion {
            Ok(completion.is_completed())
        } else {
            detach_native(py, info, |info| info.is_terminal()).map_err(map_dynwinrt_error)
        }
    }

    /// Register a raw `DynWinRTValue.on_progress` callback using the same weak
    /// dispatcher + atomic gate + in-flight counter as projected progress.
    pub(crate) fn register_raw_progress(
        &self,
        py: Python<'_>,
        info: &dynwinrt::AsyncInfo,
        callback: Py<PyAny>,
    ) -> PyResult<()> {
        ensure_python_callbacks_open()?;
        let progress_type = info
            .progress_type()
            .ok_or_else(|| PyRuntimeError::new_err("on_progress: not a WithProgress async type"))?;
        ensure_progress_type_supported(&progress_type)?;
        if !self.progress_active.load(Ordering::Acquire) || self.cancel_requested() {
            return Ok(());
        }
        let started =
            detach_native(py, info, |info| info.is_started()).map_err(map_dynwinrt_error)?;
        ensure_python_callbacks_open()?;
        if !started || !self.progress_active.load(Ordering::Acquire) || self.cancel_requested() {
            return Ok(());
        }
        let handler_iid = info.progress_handler_iid().ok_or_else(|| {
            PyRuntimeError::new_err("on_progress: cannot compute progress handler IID")
        })?;
        let callback_for_error = callback.clone_ref(py);
        let wrapped = wrap_python_callback_context(py, callback)?;
        let active = Arc::new(AtomicBool::new(true));
        register_async_gate(&active);
        let dispatcher = Arc::new(RawProgressDispatcher {
            callback: wrapped,
            callback_for_error,
            active: active.clone(),
        });
        let weak_dispatcher = Arc::downgrade(&dispatcher);
        let op_active = self.progress_active.clone();
        let in_flight = self.progress_in_flight.clone();

        let progress_cb: dynwinrt::ProgressCallback = Box::new(move |val: dynwinrt::WinRTValue| {
            if !active.load(Ordering::Acquire) || !op_active.load(Ordering::Acquire) {
                return;
            }
            let _guard = in_flight.enter();
            if !active.load(Ordering::Acquire)
                || !op_active.load(Ordering::Acquire)
                || weak_dispatcher.strong_count() == 0
            {
                return;
            }
            let _ = with_python_callback(|py| {
                let Some(dispatcher) = weak_dispatcher.upgrade() else {
                    return;
                };
                if !active.load(Ordering::Acquire) || !op_active.load(Ordering::Acquire) {
                    drop(dispatcher);
                    return;
                }
                let result = (|| -> PyResult<()> {
                    let py_val = callback_native_argument(py, val)?;
                    dispatcher.callback.call1(py, (py_val,))?;
                    Ok(())
                })();
                if let Err(error) = result {
                    error.write_unraisable(py, Some(dispatcher.callback_for_error.bind(py)));
                }
                drop(dispatcher);
            });
        });
        let handler =
            dynwinrt::try_create_progress_handler(handler_iid, progress_type, progress_cb)
                .map_err(|error| {
                    map_dynwinrt_error_with_context(
                        error,
                        "on_progress: failed to create progress handler",
                    )
                })?;
        let set_result = detach_native(py, (info, &handler), |(info, handler)| {
            info.set_progress_handler(handler)
        });
        match set_result {
            Ok(()) => {
                if let Err(error) = ensure_python_callbacks_open() {
                    dispatcher.active.store(false, Ordering::Release);
                    return Err(error);
                }
                self.progress_registered.store(true, Ordering::Release);
                if !self.progress_active.load(Ordering::Acquire) || self.cancel_requested() {
                    dispatcher.active.store(false, Ordering::Release);
                    return Ok(());
                }
                let mut slot = self.raw_progress.lock().map_err(|_| {
                    PyRuntimeError::new_err("raw progress dispatcher lock was poisoned")
                })?;
                if !self.progress_active.load(Ordering::Acquire) || self.cancel_requested() {
                    dispatcher.active.store(false, Ordering::Release);
                    return Ok(());
                }
                if let Some(previous) = slot.replace(dispatcher) {
                    previous.active.store(false, Ordering::Release);
                }
                Ok(())
            }
            Err(error) => {
                dispatcher.active.store(false, Ordering::Release);
                drop(dispatcher);
                let result = finish_progress_registration(Err(error), || {
                    detach_native(py, info, |info| info.is_started()).map_err(map_dynwinrt_error)
                });
                match result {
                    Ok(()) => ensure_python_callbacks_open(),
                    Err(err) => Err(err),
                }
            }
        }
    }

    pub(crate) fn check_release_safe(
        &self,
        py: Python<'_>,
        info: &dynwinrt::AsyncInfo,
        has_active_projected_progress: bool,
        target: ReleaseTarget,
    ) -> PyResult<()> {
        if self.is_settled(py, info)? {
            return Ok(());
        }
        self.check_release_safe_unsettled(py, info, has_active_projected_progress, target)
    }

    fn check_release_safe_unsettled(
        &self,
        py: Python<'_>,
        info: &dynwinrt::AsyncInfo,
        has_active_projected_progress: bool,
        target: ReleaseTarget,
    ) -> PyResult<()> {
        let subject = target.subject();
        if self.progress_in_flight.is_held_by_current_thread() {
            return Err(PyRuntimeError::new_err(format!(
                "cannot close {subject} from inside an active WinRT progress callback; return from the callback and retry"
            )));
        }

        if self.cancel_requested() {
            if !self.is_agile {
                return Err(PyRuntimeError::new_err(format!(
                    "cannot close {subject} while a cancelled non-agile WinRT async operation has not reached terminal state; await or settle it, then retry on the owner thread"
                )));
            }
            if has_running_event_loop(py)? {
                return Err(PyRuntimeError::new_err(format!(
                    "cannot close {subject} while a cancelled WinRT async operation is still winding down on a running asyncio event loop; await cancellation completion and retry"
                )));
            }
            let completion = self.ensure_completion(py, info)?;
            let deadline = Instant::now().checked_add(DEFAULT_CANCEL_DRAIN_TIMEOUT);
            let settled = py.detach(|| {
                if !completion.is_completed() {
                    match deadline {
                        None => {
                            let _ = completion.wait_terminal();
                        }
                        Some(limit) => {
                            let now = Instant::now();
                            let Some(remaining) = limit.checked_duration_since(now) else {
                                return false;
                            };
                            if remaining.is_zero()
                                || completion.wait_terminal_timeout(remaining).is_none()
                            {
                                return false;
                            }
                        }
                    }
                }
                self.progress_in_flight.wait_idle_until(deadline)
            });
            prune_settled_cancelled();
            if !settled {
                return Err(PyRuntimeError::new_err(format!(
                    "timed out waiting for a cancelled WinRT async operation to reach terminal state before closing {subject}; settle it and retry on the owner thread"
                )));
            }
            return Ok(());
        }

        // Uncancelled operation still Started or with in-flight progress:
        if !self.is_agile {
            return Err(PyRuntimeError::new_err(format!(
                "cannot close {subject} while a non-agile WinRT async reference may outlive it; release it on this thread or retry after completion"
            )));
        }
        if has_active_projected_progress
            || self.progress_registered()
            || self.has_attached_completion()
            || !self.progress_in_flight.is_idle()
        {
            return Err(PyRuntimeError::new_err(format!(
                "cannot close {subject} while a WinRT async operation with active callbacks is still running; await or explicitly cancel it, then retry on the owner thread"
            )));
        }
        Ok(())
    }

    pub(crate) fn wait_terminal(
        &self,
        py: Python<'_>,
        info: &dynwinrt::AsyncInfo,
        timeout: Option<f64>,
    ) -> PyResult<bool> {
        let duration = parse_optional_timeout(timeout)?;
        if self.progress_in_flight.is_held_by_current_thread() {
            return Err(PyRuntimeError::new_err(
                "wait_terminal() cannot be called reentrantly from inside the same WinRT operation's progress callback",
            ));
        }
        if self.is_settled(py, info)? {
            self.deactivate_progress();
            prune_settled_cancelled();
            return Ok(true);
        }
        if has_running_event_loop(py)? {
            return Err(PyRuntimeError::new_err(
                "wait_terminal() cannot block a started WinRT operation while an asyncio event loop is running; use 'await' instead",
            ));
        }
        if current_thread_is_sta()? {
            return Err(PyRuntimeError::new_err(
                "wait_terminal() cannot block a started WinRT operation on an STA thread; use 'await' instead",
            ));
        }
        let completion = self.ensure_completion(py, info)?;
        let deadline = duration.and_then(|d| Instant::now().checked_add(d));
        let settled = py.detach(|| {
            if !completion.is_completed() {
                match deadline {
                    None => {
                        let _ = completion.wait_terminal();
                    }
                    Some(limit) => {
                        let now = Instant::now();
                        let Some(remaining) = limit.checked_duration_since(now) else {
                            return false;
                        };
                        if remaining.is_zero()
                            || completion.wait_terminal_timeout(remaining).is_none()
                        {
                            return false;
                        }
                    }
                }
            }
            self.progress_in_flight.wait_idle_until(deadline)
        });
        if settled {
            self.deactivate_progress();
            prune_settled_cancelled();
        }
        Ok(settled)
    }
}

fn parse_optional_timeout(timeout: Option<f64>) -> PyResult<Option<Duration>> {
    match timeout {
        None => Ok(None),
        Some(secs) => {
            if secs.is_nan() || secs.is_infinite() || secs < 0.0 {
                return Err(PyValueError::new_err(
                    "timeout must be a non-negative finite number of seconds",
                ));
            }
            Duration::try_from_secs_f64(secs).map(Some).map_err(|_| {
                PyValueError::new_err("timeout is too large to represent as a duration")
            })
        }
    }
}

fn ensure_async(value: &dynwinrt::WinRTValue) -> PyResult<&dynwinrt::AsyncInfo> {
    match value {
        dynwinrt::WinRTValue::Async(info) => Ok(info),
        _ => Err(PyRuntimeError::new_err(
            "value is not a WinRT async operation",
        )),
    }
}

pub(crate) fn ensure_progress_type_supported(progress_type: &dynwinrt::TypeHandle) -> PyResult<()> {
    match progress_type.kind() {
        dynwinrt::TypeKind::ArrayOfIUnknown
        | dynwinrt::TypeKind::Generic { .. }
        | dynwinrt::TypeKind::OutValue(_)
        | dynwinrt::TypeKind::Array(_) => Err(PyRuntimeError::new_err(format!(
            "progress callbacks do not support {:?} values",
            progress_type.kind()
        ))),
        dynwinrt::TypeKind::Bool
        | dynwinrt::TypeKind::I8
        | dynwinrt::TypeKind::U8
        | dynwinrt::TypeKind::I16
        | dynwinrt::TypeKind::U16
        | dynwinrt::TypeKind::Char16
        | dynwinrt::TypeKind::I32
        | dynwinrt::TypeKind::U32
        | dynwinrt::TypeKind::I64
        | dynwinrt::TypeKind::U64
        | dynwinrt::TypeKind::F32
        | dynwinrt::TypeKind::F64
        | dynwinrt::TypeKind::Guid
        | dynwinrt::TypeKind::HString
        | dynwinrt::TypeKind::Object
        | dynwinrt::TypeKind::HResult
        | dynwinrt::TypeKind::Interface(_)
        | dynwinrt::TypeKind::Delegate(_)
        | dynwinrt::TypeKind::IAsyncAction
        | dynwinrt::TypeKind::IAsyncActionWithProgress(_)
        | dynwinrt::TypeKind::IAsyncOperation(_)
        | dynwinrt::TypeKind::IAsyncOperationWithProgress(_)
        | dynwinrt::TypeKind::RuntimeClass(_)
        | dynwinrt::TypeKind::Parameterized(_)
        | dynwinrt::TypeKind::Enum(_)
        | dynwinrt::TypeKind::Struct(_) => Ok(()),
    }
}

fn current_thread_is_sta() -> PyResult<bool> {
    let mut apartment_type = APTTYPE_CURRENT;
    let mut qualifier: APTTYPEQUALIFIER = APTTYPEQUALIFIER_NONE;
    match unsafe { CoGetApartmentType(&mut apartment_type, &mut qualifier) } {
        Ok(()) => Ok(apartment_type == APTTYPE_STA || apartment_type == APTTYPE_MAINSTA),
        Err(error) if error.code() == CO_E_NOTINITIALIZED => Ok(false),
        Err(error) => Err(map_windows_error_with_context(
            error,
            "failed to inspect the current COM apartment",
        )),
    }
}

fn loaded_asyncio<'py>(py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
    let modules = py.import("sys")?.getattr("modules")?;
    if modules.call_method1("get", ("asyncio",))?.is_none() {
        return Ok(None);
    }
    // Synchronize through Python's per-module import lock when another thread
    // has inserted `sys.modules["asyncio"]` and is still executing its body.
    Ok(Some(py.import("asyncio")?.into_any()))
}

fn has_running_event_loop(py: Python<'_>) -> PyResult<bool> {
    let Some(asyncio) = loaded_asyncio(py)? else {
        return Ok(false);
    };
    match asyncio.call_method0("get_running_loop") {
        Ok(_) => Ok(true),
        Err(error) if error.is_instance_of::<PyRuntimeError>(py) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(crate) fn is_asyncio_cancelled_error(py: Python<'_>, typ: &Bound<'_, PyAny>) -> PyResult<bool> {
    let Some(asyncio) = loaded_asyncio(py)? else {
        return Ok(false);
    };
    let cancelled_cls = asyncio.getattr("CancelledError")?;
    if typ.is_instance(&cancelled_cls)? {
        return Ok(true);
    }
    if let Ok(typ_cls) = typ.cast::<pyo3::types::PyType>() {
        return typ_cls.is_subclass(&cancelled_cls);
    }
    Ok(false)
}

pub(crate) fn wait_for_async(
    value: &dynwinrt::WinRTValue,
    shared: Option<&Arc<SharedAsyncState>>,
    py: Python<'_>,
) -> PyResult<DetachedValue> {
    let info = ensure_async(value)?;
    if shared.is_some_and(|s| s.progress_in_flight.is_held_by_current_thread()) {
        return Err(PyRuntimeError::new_err(
            "wait() cannot be called reentrantly from inside the same WinRT operation's progress callback",
        ));
    }
    let status = detach_native(py, info, |info| info.status()).map_err(map_dynwinrt_error)?;
    if status == AsyncStatus::Started {
        if has_running_event_loop(py)? {
            return Err(PyRuntimeError::new_err(
                "wait() cannot block a started WinRT operation while an asyncio event loop is running; use 'await' instead",
            ));
        }
        if current_thread_is_sta()? {
            return Err(PyRuntimeError::new_err(
                "wait() cannot block a started WinRT operation on an STA thread; use 'await' instead",
            ));
        }
        let completion = match shared {
            Some(shared) => shared.ensure_completion(py, info)?,
            None => detach_native(py, info, dynwinrt::AsyncCompletion::attach)
                .map_err(map_dynwinrt_error)?,
        };
        let final_status = py.detach(|| {
            let s = completion.wait_terminal();
            if let Some(shared) = shared {
                let _ = shared.progress_in_flight.wait_idle_until(None);
            }
            s
        });
        if let Some(shared) = shared {
            shared.deactivate_progress();
        }
        prune_settled_cancelled();
        if final_status == AsyncStatus::Canceled {
            return Err(map_dynwinrt_error(dynwinrt::Error::Canceled));
        }
    } else {
        if let Some(shared) = shared {
            let _ = py.detach(|| shared.progress_in_flight.wait_idle_until(None));
            shared.deactivate_progress();
        }
        prune_settled_cancelled();
        if status == AsyncStatus::Canceled {
            return Err(map_dynwinrt_error(dynwinrt::Error::Canceled));
        }
    }

    detach_native(py, value, |value| {
        let result = dynwinrt::get_async_results(value)?;
        DetachedValue::resolve(result)
    })
    .map_err(map_dynwinrt_error)
}

enum ExecutionState {
    Idle,
    Starting,
    Blocking,
    Awaiting {
        terminal_future: Py<PyAny>,
        result_box: Py<PyAny>,
    },
}

struct StartAwaitingGuard<'a> {
    operation: &'a AsyncOperation,
    committed: bool,
}

impl Drop for StartAwaitingGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.operation.clear_completion_dispatcher();
            let mut state = self
                .operation
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if matches!(*state, ExecutionState::Starting) {
                *state = ExecutionState::Idle;
            }
        }
    }
}

enum CoroutineExecutionState {
    New,
    Executing(Py<PyAny>),
    Suspended {
        owner: Py<PyAny>,
        coroutine: Py<PyAny>,
    },
    Finished,
    Closed,
}

struct CoroutineProtocol {
    state: Mutex<CoroutineExecutionState>,
}

impl CoroutineProtocol {
    fn new() -> Self {
        Self {
            state: Mutex::new(CoroutineExecutionState::New),
        }
    }

    fn can_drop_on_foreign_thread(&self) -> bool {
        self.state.try_lock().is_ok_and(|state| {
            matches!(
                &*state,
                CoroutineExecutionState::New
                    | CoroutineExecutionState::Finished
                    | CoroutineExecutionState::Closed
            )
        })
    }

    fn lock_state(&self) -> PyResult<MutexGuard<'_, CoroutineExecutionState>> {
        self.state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("coroutine state lock was poisoned"))
    }

    fn ensure_awaitable(&self) -> PyResult<()> {
        if matches!(*self.lock_state()?, CoroutineExecutionState::Closed) {
            return Err(PyRuntimeError::new_err(
                "cannot reuse closed WinRT async coroutine",
            ));
        }
        Ok(())
    }

    fn current_owner(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(py.import("asyncio")?.call_method0("current_task")?.unbind())
    }

    fn begin_call(
        &self,
        operation: Option<&Arc<AsyncOperation>>,
        py: Python<'_>,
        require_started: bool,
    ) -> PyResult<(Py<PyAny>, Py<PyAny>)> {
        let owner = self.current_owner(py)?;
        let existing = {
            let mut state = self.lock_state()?;
            match &*state {
                CoroutineExecutionState::New => None,
                CoroutineExecutionState::Suspended {
                    owner: current_owner,
                    ..
                } if !current_owner.bind(py).is(owner.bind(py)) => {
                    return Err(PyRuntimeError::new_err(
                        "WinRT async coroutine is already being awaited by another task",
                    ));
                }
                CoroutineExecutionState::Suspended { .. } => {
                    match std::mem::replace(
                        &mut *state,
                        CoroutineExecutionState::Executing(owner.clone_ref(py)),
                    ) {
                        CoroutineExecutionState::Suspended { coroutine, .. } => Some(coroutine),
                        _ => unreachable!(),
                    }
                }
                CoroutineExecutionState::Executing(_) => {
                    return Err(PyRuntimeError::new_err(
                        "WinRT async coroutine is already executing",
                    ));
                }
                CoroutineExecutionState::Finished | CoroutineExecutionState::Closed => {
                    return Err(PyRuntimeError::new_err(
                        "cannot reuse already awaited WinRT async coroutine",
                    ));
                }
            }
        };

        if let Some(coroutine) = existing {
            return Ok((owner, coroutine));
        }
        if require_started {
            return Err(PyTypeError::new_err(
                "can't send non-None value to a just-started coroutine",
            ));
        }

        let operation = operation.ok_or_else(|| {
            PyRuntimeError::new_err("the WinRT async operation has been released")
        })?;
        let coroutine = operation.await_coroutine(py)?.unbind();
        self.enter_new_coroutine(py, &owner, &coroutine)?;
        Ok((owner, coroutine))
    }

    fn enter_new_coroutine(
        &self,
        py: Python<'_>,
        owner: &Py<PyAny>,
        coroutine: &Py<PyAny>,
    ) -> PyResult<()> {
        let mut state = self.lock_state()?;
        match &*state {
            CoroutineExecutionState::New => {
                *state = CoroutineExecutionState::Executing(owner.clone_ref(py));
                Ok(())
            }
            CoroutineExecutionState::Suspended { .. } => {
                drop(state);
                let _ = coroutine.call_method0(py, "close");
                Err(PyRuntimeError::new_err(
                    "WinRT async coroutine is already being awaited by another task",
                ))
            }
            CoroutineExecutionState::Executing(_) => {
                drop(state);
                let _ = coroutine.call_method0(py, "close");
                Err(PyRuntimeError::new_err(
                    "WinRT async coroutine is already executing",
                ))
            }
            CoroutineExecutionState::Finished | CoroutineExecutionState::Closed => {
                drop(state);
                let _ = coroutine.call_method0(py, "close");
                Err(PyRuntimeError::new_err(
                    "cannot reuse already awaited WinRT async coroutine",
                ))
            }
        }
    }

    fn finish_call(
        &self,
        py: Python<'_>,
        owner: Py<PyAny>,
        coroutine: Py<PyAny>,
        result: &PyResult<Py<PyAny>>,
    ) -> PyResult<()> {
        let mut state = self.lock_state()?;
        match &*state {
            CoroutineExecutionState::Executing(current_owner)
                if current_owner.bind(py).is(owner.bind(py)) => {}
            _ => {
                return Err(PyRuntimeError::new_err(
                    "WinRT async coroutine execution state changed unexpectedly",
                ));
            }
        }
        *state = if result.is_ok() {
            CoroutineExecutionState::Suspended { owner, coroutine }
        } else {
            CoroutineExecutionState::Finished
        };
        Ok(())
    }

    fn send(
        &self,
        operation: Option<&Arc<AsyncOperation>>,
        py: Python<'_>,
        value: Py<PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let require_started = !value.bind(py).is_none();
        let (owner, coroutine) = self.begin_call(operation, py, require_started)?;
        let result = coroutine.call_method1(py, "send", (value,));
        self.finish_call(py, owner, coroutine, &result)?;
        let cleanup_result = match operation {
            Some(operation) if result.is_err() => operation.clear_progress_dispatcher(py),
            _ => Ok(()),
        };
        finish_with_cleanup(py, result, cleanup_result)
    }

    fn throw(
        &self,
        operation: Option<&Arc<AsyncOperation>>,
        py: Python<'_>,
        typ: Py<PyAny>,
        value: Option<Py<PyAny>>,
        traceback: Option<Py<PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let validation_value = value
            .as_ref()
            .map(|value| value.clone_ref(py))
            .unwrap_or_else(|| py.None());
        let validation_traceback = traceback
            .as_ref()
            .map(|traceback| traceback.clone_ref(py))
            .unwrap_or_else(|| py.None());
        py.import("dynwinrt.dynwinrt")?
            .getattr("_dynwinrt_validate_throw")?
            .call1((typ.clone_ref(py), validation_value, validation_traceback))?;

        let is_new = matches!(*self.lock_state()?, CoroutineExecutionState::New);
        if is_new {
            let should_drain_cancel = operation.is_some()
                && is_asyncio_cancelled_error(py, typ.bind(py))?
                && has_running_event_loop(py)?;
            if should_drain_cancel {
                let operation = operation.expect("checked is_some above");
                let exc = py
                    .import("dynwinrt.dynwinrt")?
                    .getattr("_dynwinrt_materialize_throw")?
                    .call1((
                        typ.clone_ref(py),
                        value
                            .as_ref()
                            .map(|value| value.clone_ref(py))
                            .unwrap_or_else(|| py.None()),
                        traceback
                            .as_ref()
                            .map(|traceback| traceback.clone_ref(py))
                            .unwrap_or_else(|| py.None()),
                    ))?;
                let owner = self.current_owner(py)?;
                let coroutine = operation.cancel_unstarted_coroutine(py, exc)?.unbind();
                self.enter_new_coroutine(py, &owner, &coroutine)?;
                let result = coroutine.call_method1(py, "send", (py.None(),));
                self.finish_call(py, owner, coroutine, &result)?;
                let cleanup_result = if result.is_err() {
                    operation.clear_progress_dispatcher(py)
                } else {
                    Ok(())
                };
                return finish_with_cleanup(py, result, cleanup_result);
            }

            let transitioned_to_closed = {
                let mut state = self.lock_state()?;
                if matches!(*state, CoroutineExecutionState::New) {
                    *state = CoroutineExecutionState::Closed;
                    true
                } else {
                    false
                }
            };
            if transitioned_to_closed {
                let result = py
                    .import("dynwinrt.dynwinrt")?
                    .getattr("_dynwinrt_empty_coroutine")?
                    .call0()
                    .and_then(|coroutine| {
                        throw_into_coroutine(py, &coroutine, typ, value, traceback)
                    });
                let cleanup_result = match operation {
                    Some(operation) => operation.stop(py),
                    None => Ok(()),
                };
                return finish_with_cleanup(py, result, cleanup_result);
            }
        }

        let (owner, coroutine) = self.begin_call(operation, py, false)?;
        let result = throw_into_coroutine(py, coroutine.bind(py), typ, value, traceback);
        self.finish_call(py, owner, coroutine, &result)?;
        if let Err(primary_error) = &result {
            if let Some(operation) = operation {
                let progress_result = operation.clear_progress_dispatcher(py);
                let stop_result = match operation.future_is_done(py) {
                    Ok(true) => Ok(()),
                    Ok(false) => operation.stop(py),
                    Err(error) => Err(error),
                };
                let cleanup_result = finish_with_cleanup(py, stop_result, progress_result);
                if let Err(cleanup_error) = cleanup_result {
                    append_cleanup_error(py, primary_error, &cleanup_error)?;
                }
            }
        }
        result
    }

    fn close(&self, operation: &Arc<AsyncOperation>, py: Python<'_>) -> PyResult<()> {
        let coroutine = {
            let mut state = self.lock_state()?;
            match &*state {
                CoroutineExecutionState::Closed => None,
                CoroutineExecutionState::Finished => return Ok(()),
                CoroutineExecutionState::Executing(_) => {
                    return Err(PyRuntimeError::new_err(
                        "cannot close a WinRT async coroutine while it is executing",
                    ));
                }
                CoroutineExecutionState::New => {
                    *state = CoroutineExecutionState::Closed;
                    None
                }
                CoroutineExecutionState::Suspended { .. } => {
                    match std::mem::replace(&mut *state, CoroutineExecutionState::Closed) {
                        CoroutineExecutionState::Suspended { coroutine, .. } => Some(coroutine),
                        _ => unreachable!(),
                    }
                }
            }
        };

        let close_result = match coroutine {
            Some(coroutine) => coroutine.call_method0(py, "close").map(|_| ()),
            None => Ok(()),
        };
        let cleanup_result = operation.stop(py);
        match (close_result, cleanup_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Ok(()), Err(cleanup_error)) => Err(cleanup_error),
            (Err(primary_error), Ok(())) => Err(primary_error),
            (Err(primary_error), Err(cleanup_error)) => {
                append_cleanup_error(py, &primary_error, &cleanup_error)?;
                Err(primary_error)
            }
        }
    }
}

fn throw_into_coroutine(
    py: Python<'_>,
    coroutine: &Bound<'_, PyAny>,
    typ: Py<PyAny>,
    value: Option<Py<PyAny>>,
    traceback: Option<Py<PyAny>>,
) -> PyResult<Py<PyAny>> {
    match (value, traceback) {
        (None, None) => coroutine.call_method1("throw", (typ,)).map(Bound::unbind),
        (Some(value), None) => coroutine
            .call_method1("throw", (typ, value))
            .map(Bound::unbind),
        (value, Some(traceback)) => coroutine
            .call_method1(
                "throw",
                (typ, value.unwrap_or_else(|| py.None()), traceback),
            )
            .map(Bound::unbind),
    }
}

fn finish_with_cleanup<T>(
    py: Python<'_>,
    result: PyResult<T>,
    cleanup_result: PyResult<()>,
) -> PyResult<T> {
    match (result, cleanup_result) {
        (Ok(value), Ok(())) => Ok(value),
        (Ok(_), Err(cleanup_error)) => Err(cleanup_error),
        (Err(primary_error), Ok(())) => Err(primary_error),
        (Err(primary_error), Err(cleanup_error)) => {
            append_cleanup_error(py, &primary_error, &cleanup_error)?;
            Err(primary_error)
        }
    }
}

fn append_cleanup_error(py: Python<'_>, primary: &PyErr, cleanup: &PyErr) -> PyResult<()> {
    py.import("dynwinrt.dynwinrt")?
        .getattr("_dynwinrt_append_exception_cause")?
        .call1((primary.value(py), cleanup.value(py)))?;
    Ok(())
}

struct CompletionDispatcher {
    event_loop: Py<PyAny>,
    terminal_future: Py<PyAny>,
    settle_terminal: Py<PyAny>,
    active: Arc<AtomicBool>,
}

impl CompletionDispatcher {
    fn deactivate(&self) {
        self.active.store(false, Ordering::Release);
    }

    fn try_settle(&self, py: Python<'_>, status: i32) -> PyResult<()> {
        if !self.active.swap(false, Ordering::AcqRel) {
            return Ok(());
        }
        self.settle(py, status)
    }

    fn settle(&self, py: Python<'_>, status: i32) -> PyResult<()> {
        if self.event_loop.call_method0(py, "is_closed")?.extract(py)? {
            return Ok(());
        }
        match self.event_loop.call_method1(
            py,
            "call_soon_threadsafe",
            (
                self.settle_terminal.clone_ref(py),
                self.terminal_future.clone_ref(py),
                status,
            ),
        ) {
            Ok(_) => Ok(()),
            Err(error) if error.is_instance_of::<PyRuntimeError>(py) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

struct AsyncOperation {
    value: dynwinrt::WinRTValue,
    shared: Arc<SharedAsyncState>,
    converter: Py<PyAny>,
    state: Mutex<ExecutionState>,
    completion_dispatcher: Arc<Mutex<Option<Arc<CompletionDispatcher>>>>,
    progress_dispatcher: Mutex<Option<Arc<ProgressDispatcher>>>,
    task_cancel_draining: AtomicBool,
    active_result_drivers: AtomicUsize,
}

struct ProgressDispatcher {
    event_loop: Py<PyAny>,
    owner_thread: NativeOwner,
    // Loop handles retain this list, which is cleared to release captures and disable queued work.
    dispatch_state: Py<PyAny>,
    dispatch_progress: Py<PyAny>,
    callback_context: Py<PyAny>,
    active: Arc<AtomicBool>,
}

impl ProgressDispatcher {
    fn deactivate(&self, py: Python<'_>) -> PyResult<()> {
        self.active.store(false, Ordering::Release);
        self.dispatch_state.call_method0(py, "clear").map(|_| ())
    }

    fn dispatch(&self, py: Python<'_>, value: dynwinrt::WinRTValue) -> PyResult<()> {
        if !self.active.load(Ordering::Acquire) {
            return Ok(());
        }
        if self.event_loop.call_method0(py, "is_closed")?.extract(py)? {
            return Ok(());
        }

        let raw = if NativeOwner::current() == self.owner_thread {
            callback_native_argument(py, value)?
        } else if value.contains_com_references() {
            let is_agile = detach_native(py, &value, native_value_is_agile_core)
                .map_err(map_dynwinrt_error)?;
            if !is_agile {
                return Err(PyRuntimeError::new_err(
                    "non-agile WinRT progress arguments cannot cross an apartment thread",
                ));
            }
            Py::new(py, DynWinRTValue::new_managed(value, true))?
        } else {
            Py::new(py, DynWinRTValue::new(value))?
        };
        let context = self.callback_context.call_method0(py, "copy")?;
        let context_run = context.getattr(py, "run")?;
        match self.event_loop.call_method1(
            py,
            "call_soon_threadsafe",
            (
                context_run,
                self.dispatch_progress.clone_ref(py),
                self.dispatch_state.clone_ref(py),
                raw,
            ),
        ) {
            Ok(_) => Ok(()),
            Err(error) if error.is_instance_of::<PyRuntimeError>(py) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

impl AsyncOperation {
    fn new(
        py: Python<'_>,
        value: dynwinrt::WinRTValue,
        shared: Option<Arc<SharedAsyncState>>,
        converter: Py<PyAny>,
    ) -> PyResult<Self> {
        let info = ensure_async(&value)?;
        let shared = match shared {
            Some(shared) => shared,
            None => {
                let is_agile = detach_native(py, info, |info| info.is_agile());
                Arc::new(SharedAsyncState::with_agility(is_agile))
            }
        };
        Ok(Self {
            value,
            shared,
            converter,
            state: Mutex::new(ExecutionState::Idle),
            completion_dispatcher: Arc::new(Mutex::new(None)),
            progress_dispatcher: Mutex::new(None),
            task_cancel_draining: AtomicBool::new(false),
            active_result_drivers: AtomicUsize::new(0),
        })
    }

    fn async_info(&self) -> PyResult<&dynwinrt::AsyncInfo> {
        ensure_async(&self.value)
    }

    fn ensure_access_thread(&self, name: &str) -> PyResult<()> {
        ensure_native_access_thread(Some(self.shared.owner_thread), self.shared.is_agile(), name)
    }

    fn lock_state(&self) -> PyResult<MutexGuard<'_, ExecutionState>> {
        self.state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("async operation state lock was poisoned"))
    }

    fn can_drop_on_foreign_thread(&self) -> bool {
        self.state
            .try_lock()
            .is_ok_and(|state| matches!(&*state, ExecutionState::Idle))
            && self
                .completion_dispatcher
                .try_lock()
                .is_ok_and(|dispatcher| dispatcher.is_none())
            && self
                .progress_dispatcher
                .try_lock()
                .is_ok_and(|dispatcher| dispatcher.is_none())
            && self.shared.can_drop_on_foreign_thread()
    }

    fn clear_completion_dispatcher(&self) -> PyResult<()> {
        let dispatcher = self
            .completion_dispatcher
            .lock()
            .map_err(|_| PyRuntimeError::new_err("completion dispatcher lock was poisoned"))?
            .take();
        if let Some(dispatcher) = dispatcher {
            dispatcher.deactivate();
        }
        Ok(())
    }

    fn settle_completion_dispatcher_if_present(&self, py: Python<'_>) -> PyResult<()> {
        let has_dispatcher = self
            .completion_dispatcher
            .lock()
            .map_err(|_| PyRuntimeError::new_err("completion dispatcher lock was poisoned"))?
            .is_some();
        if !has_dispatcher {
            return Ok(());
        }
        let status = match self.shared.attached_completion_status()? {
            Some(status) => status,
            None => detach_native(py, self.async_info()?, |info| info.status())
                .map_err(map_dynwinrt_error)?,
        };
        if status == AsyncStatus::Started {
            return Ok(());
        }
        let dispatcher = self
            .completion_dispatcher
            .lock()
            .map_err(|_| PyRuntimeError::new_err("completion dispatcher lock was poisoned"))?
            .take();
        if let Some(dispatcher) = dispatcher {
            dispatcher.try_settle(py, status.0)?;
        }
        Ok(())
    }

    fn settle_or_clear_completion_dispatcher(&self, py: Python<'_>) -> PyResult<()> {
        let settle_result = self.settle_completion_dispatcher_if_present(py);
        let clear_result = self.clear_completion_dispatcher();
        finish_with_cleanup(py, settle_result, clear_result)
    }

    fn begin_cancel(&self, py: Python<'_>) -> PyResult<()> {
        self.ensure_access_thread("_DynWinRTAsync")?;
        let progress_result = self.clear_progress_dispatcher(py);
        let cancel_result = self.shared.request_cancel(py, self.async_info()?);
        finish_with_cleanup(py, cancel_result, progress_result)
    }

    fn finish_native_terminal_cleanup(&self, py: Python<'_>) -> PyResult<()> {
        self.finish_native_terminal_cleanup_with_timeout(py, DEFAULT_CANCEL_DRAIN_TIMEOUT)
    }

    fn finish_native_terminal_cleanup_with_timeout(
        &self,
        py: Python<'_>,
        timeout: Duration,
    ) -> PyResult<()> {
        let progress_result = self.clear_progress_dispatcher(py);
        if !self.shared.progress_in_flight.is_idle()
            && !self.shared.progress_in_flight.is_held_by_current_thread()
        {
            let deadline = Instant::now().checked_add(timeout);
            let settled = py.detach(|| self.shared.progress_in_flight.wait_idle_until(deadline));
            if !settled {
                crate::runtime::log_progress_drain_timeout();
            }
        }
        prune_settled_cancelled();
        progress_result
    }

    fn finish_terminal_cleanup(&self, py: Python<'_>) -> PyResult<()> {
        self.finish_terminal_cleanup_with_timeout(py, DEFAULT_CANCEL_DRAIN_TIMEOUT)
    }

    fn finish_terminal_cleanup_with_timeout(
        &self,
        py: Python<'_>,
        timeout: Duration,
    ) -> PyResult<()> {
        let native_result = self.finish_native_terminal_cleanup_with_timeout(py, timeout);
        let completion_result = self.settle_or_clear_completion_dispatcher(py);
        finish_with_cleanup(py, native_result, completion_result)
    }

    fn stop(&self, py: Python<'_>) -> PyResult<()> {
        self.begin_cancel(py)
    }

    fn lock_progress_dispatcher(
        &self,
    ) -> PyResult<MutexGuard<'_, Option<Arc<ProgressDispatcher>>>> {
        self.progress_dispatcher
            .lock()
            .map_err(|_| PyRuntimeError::new_err("progress dispatcher lock was poisoned"))
    }

    fn set_progress_dispatcher(
        &self,
        py: Python<'_>,
        dispatcher: Arc<ProgressDispatcher>,
    ) -> PyResult<()> {
        let previous = self.lock_progress_dispatcher()?.replace(dispatcher);
        match previous {
            Some(previous) => previous.deactivate(py),
            None => Ok(()),
        }
    }

    fn clear_progress_dispatcher(&self, py: Python<'_>) -> PyResult<()> {
        self.shared.deactivate_progress();
        let dispatcher = self.lock_progress_dispatcher()?.take();
        match dispatcher {
            Some(dispatcher) => dispatcher.deactivate(py),
            None => Ok(()),
        }
    }

    fn future_is_done(&self, py: Python<'_>) -> PyResult<bool> {
        let terminal_future = {
            let state = self.lock_state()?;
            match &*state {
                ExecutionState::Awaiting {
                    terminal_future, ..
                } => Some(terminal_future.clone_ref(py)),
                ExecutionState::Idle | ExecutionState::Starting | ExecutionState::Blocking => None,
            }
        };
        match terminal_future {
            Some(future) => future.call_method0(py, "done")?.extract(py),
            None => Ok(false),
        }
    }

    fn check_execution_state(&self, py: Python<'_>, target: ReleaseTarget) -> PyResult<()> {
        let subject = target.subject();
        let awaiting = {
            let state = self.lock_state()?;
            match &*state {
                ExecutionState::Blocking => {
                    return Err(PyRuntimeError::new_err(format!(
                        "cannot close {subject} while wait() is running; retry on the owner thread"
                    )));
                }
                ExecutionState::Starting => {
                    return Err(PyRuntimeError::new_err(format!(
                        "cannot close {subject} while a WinRT async future is starting; retry on the owner thread"
                    )));
                }
                ExecutionState::Awaiting {
                    terminal_future,
                    result_box,
                } => Some((terminal_future.clone_ref(py), result_box.clone_ref(py))),
                ExecutionState::Idle => None,
            }
        };
        if let Some((future, result_box)) = awaiting {
            let loop_is_closed: bool = future
                .call_method0(py, "get_loop")?
                .call_method0(py, "is_closed")?
                .extract(py)?;
            if !loop_is_closed {
                let future_done: bool = future.call_method0(py, "done")?.extract(py)?;
                let pending_future =
                    !self.task_cancel_draining.load(Ordering::Acquire) && !future_done;
                let pending_result = self.active_result_drivers.load(Ordering::Acquire) > 0
                    && result_box.bind(py).len()? == 0;
                if pending_future || pending_result {
                    return Err(PyRuntimeError::new_err(format!(
                        "cannot close {subject} while a WinRT async future is pending; await or explicitly cancel it, then retry on the owner thread"
                    )));
                }
            }
        }
        Ok(())
    }

    fn ensure_release_safe(&self, py: Python<'_>, target: ReleaseTarget) -> PyResult<()> {
        self.check_execution_state(py, target)?;
        let info = self.async_info()?;
        if self.shared.is_settled(py, info)? {
            // Re-check execution state after detaching the GIL in case a
            // concurrent wait() or await started while is_terminal() ran.
            self.check_execution_state(py, target)?;
            return Ok(());
        }
        let has_projected_progress = self.lock_progress_dispatcher()?.is_some();
        self.shared
            .check_release_safe_unsettled(py, info, has_projected_progress, target)?;
        self.check_execution_state(py, target)
    }

    fn ensure_awaiting_state<'py>(
        self: &Arc<Self>,
        py: Python<'py>,
    ) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyAny>)> {
        self.ensure_access_thread("_DynWinRTAsync")?;
        ensure_python_callbacks_open()?;
        {
            let mut state = self.lock_state()?;
            match &*state {
                ExecutionState::Awaiting {
                    terminal_future,
                    result_box,
                } => {
                    let terminal_future = terminal_future.clone_ref(py).into_bound(py);
                    let result_box = result_box.clone_ref(py).into_bound(py);
                    drop(state);
                    if result_box.len()? == 0 {
                        let running_loop =
                            py.import("asyncio")?.call_method0("get_running_loop")?;
                        let future_loop = terminal_future.call_method0("get_loop")?;
                        if !running_loop.is(&future_loop) {
                            return Err(PyRuntimeError::new_err(
                                "Task got Future attached to a different loop",
                            ));
                        }
                    }
                    return Ok((terminal_future, result_box));
                }
                ExecutionState::Blocking => {
                    return Err(PyRuntimeError::new_err(
                        "cannot await a WinRT operation while wait() is running",
                    ));
                }
                ExecutionState::Starting => {
                    return Err(PyRuntimeError::new_err(
                        "WinRT async operation is already starting",
                    ));
                }
                ExecutionState::Idle => {
                    *state = ExecutionState::Starting;
                }
            }
        }

        // All Python and COM calls execute with `self.state` unlocked.
        let mut start_guard = StartAwaitingGuard {
            operation: self,
            committed: false,
        };

        let loop_ = py.import("asyncio")?.call_method0("get_running_loop")?;
        let terminal_future = loop_.call_method0("create_future")?;
        let result_box = PyList::empty(py).into_any();
        let info = self.async_info()?;
        let completion = self.shared.ensure_completion(py, info)?;
        ensure_python_callbacks_open()?;

        let settle_terminal = py
            .import("dynwinrt.dynwinrt")?
            .getattr("_dynwinrt_settle_terminal_future")?
            .unbind();

        if let Some(status) = completion.status() {
            loop_.call_method1(
                "call_soon",
                (settle_terminal.bind(py), terminal_future.clone(), status.0),
            )?;
        } else {
            let active = Arc::new(AtomicBool::new(true));
            register_async_gate(&active);
            let dispatcher = Arc::new(CompletionDispatcher {
                event_loop: loop_.clone().unbind(),
                terminal_future: terminal_future.clone().unbind(),
                settle_terminal,
                active: active.clone(),
            });
            {
                let mut slot = self.completion_dispatcher.lock().map_err(|_| {
                    PyRuntimeError::new_err("completion dispatcher lock was poisoned")
                })?;
                if let Some(previous) = slot.replace(dispatcher.clone()) {
                    previous.deactivate();
                }
            }
            let weak_dispatcher = Arc::downgrade(&dispatcher);
            let weak_slot = Arc::downgrade(&self.completion_dispatcher);
            completion.on_complete(move |status| {
                if !active.load(Ordering::Acquire) || weak_dispatcher.strong_count() == 0 {
                    return;
                }
                let active = active.clone();
                let weak_dispatcher = weak_dispatcher.clone();
                let weak_slot = weak_slot.clone();
                run_or_defer_terminal_notification(move || {
                    if !active.load(Ordering::Acquire) || weak_dispatcher.strong_count() == 0 {
                        return;
                    }
                    let _ = with_python_terminal_callback(|py| {
                        let Some(dispatcher) = weak_dispatcher.upgrade() else {
                            return;
                        };
                        if let Err(error) = dispatcher.try_settle(py, status.0) {
                            error.write_unraisable(py, Some(dispatcher.terminal_future.bind(py)));
                        }
                        let removed = weak_slot.upgrade().and_then(|slot| {
                            let mut guard =
                                slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                            if guard
                                .as_ref()
                                .is_some_and(|current| Arc::ptr_eq(current, &dispatcher))
                            {
                                guard.take()
                            } else {
                                None
                            }
                        });
                        drop(removed);
                        drop(dispatcher);
                    });
                });
            });
        }

        {
            let mut state = self.lock_state()?;
            *state = ExecutionState::Awaiting {
                terminal_future: terminal_future.clone().unbind(),
                result_box: result_box.clone().unbind(),
            };
            start_guard.committed = true;
        }
        Ok((terminal_future, result_box))
    }

    fn prepare_driver<'py>(
        self: &Arc<Self>,
        py: Python<'py>,
        tracks_result_driver: bool,
    ) -> PyResult<(
        Py<DynWinRTAsyncDriver>,
        Bound<'py, PyAny>,
        Bound<'py, PyAny>,
    )> {
        let (terminal_future, result_box) = self.ensure_awaiting_state(py)?;
        let owner_thread = if self.shared.is_agile() {
            current_native_owner_thread(true)
        } else {
            Some(self.shared.owner_thread)
        };
        if tracks_result_driver {
            self.active_result_drivers.fetch_add(1, Ordering::AcqRel);
        }
        let driver = Py::new(
            py,
            DynWinRTAsyncDriver {
                operation: Mutex::new(Some(self.clone())),
                owner_thread,
                release_any_thread: self.shared.is_agile(),
                tracks_result_driver: AtomicBool::new(tracks_result_driver),
            },
        )?;
        if let Err(error) = track_native_owner(py, driver.clone_ref(py).into_any()) {
            let _ = driver.get().take_operation();
            return Err(error);
        }
        Ok((driver, terminal_future, result_box))
    }

    fn await_coroutine<'py>(self: &Arc<Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let await_helper = py
            .import("dynwinrt.dynwinrt")?
            .getattr("_dynwinrt_await_operation")?;
        let (driver, terminal_future, result_box) = self.prepare_driver(py, true)?;
        let converter = self.converter.clone_ref(py);
        match await_helper.call1((driver.clone_ref(py), terminal_future, result_box, converter)) {
            Ok(coroutine) => Ok(coroutine),
            Err(error) => {
                let _ = driver.get().take_operation();
                Err(error)
            }
        }
    }

    fn cancel_unstarted_coroutine<'py>(
        self: &Arc<Self>,
        py: Python<'py>,
        exc: Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let cancel_helper = py
            .import("dynwinrt.dynwinrt")?
            .getattr("_dynwinrt_cancel_unstarted_operation")?;
        let (driver, terminal_future, result_box) = self.prepare_driver(py, false)?;
        match cancel_helper.call1((driver.clone_ref(py), terminal_future, result_box, exc)) {
            Ok(coroutine) => {
                self.task_cancel_draining.store(true, Ordering::Release);
                Ok(coroutine)
            }
            Err(error) => {
                let _ = driver.get().take_operation();
                Err(error)
            }
        }
    }

    fn await_iter<'py>(self: &Arc<Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.await_coroutine(py)?.call_method0("__await__")
    }

    fn wait(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.ensure_access_thread("_DynWinRTAsync")?;
        {
            let mut state = self.lock_state()?;
            match &*state {
                ExecutionState::Idle => *state = ExecutionState::Blocking,
                ExecutionState::Blocking => {
                    return Err(PyRuntimeError::new_err("wait() is already running"));
                }
                ExecutionState::Starting | ExecutionState::Awaiting { .. } => {
                    return Err(PyRuntimeError::new_err(
                        "cannot call wait() after awaiting has started",
                    ));
                }
            }
        }

        let result = wait_for_async(&self.value, Some(&self.shared), py);
        {
            let mut state = self.lock_state()?;
            *state = ExecutionState::Idle;
        }
        let cleanup_result = self.clear_progress_dispatcher(py);
        let value = finish_with_cleanup(py, result, cleanup_result)?;
        let raw = tracked_detached_value(py, value)?;
        self.converter.call1(py, (raw,))
    }

    fn wait_terminal(&self, py: Python<'_>, timeout: Option<f64>) -> PyResult<bool> {
        self.ensure_access_thread("_DynWinRTAsync")?;
        let info = self.async_info()?;
        let settled = self.shared.wait_terminal(py, info, timeout)?;
        if settled {
            let native_cleanup = self.finish_native_terminal_cleanup(py);
            let settle_result = self.settle_completion_dispatcher_if_present(py);
            finish_with_cleanup(py, settle_result, native_cleanup)?;
        }
        Ok(settled)
    }

    fn id(&self, py: Python<'_>) -> PyResult<u32> {
        self.ensure_access_thread("_DynWinRTAsync")?;
        let info = self.async_info()?;
        detach_native(py, info, |info| info.id()).map_err(map_dynwinrt_error)
    }

    fn status(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.ensure_access_thread("_DynWinRTAsync")?;
        let info = self.async_info()?;
        let raw = detach_native(py, info, |info| info.status()).map_err(map_dynwinrt_error)?;
        let enum_cls = py.import("dynwinrt.dynwinrt")?.getattr("AsyncStatus")?;
        Ok(enum_cls.call1((raw.0,))?.unbind())
    }

    fn error_code(&self, py: Python<'_>) -> PyResult<i32> {
        self.ensure_access_thread("_DynWinRTAsync")?;
        let info = self.async_info()?;
        detach_native(py, info, |info| info.error_code().map(|hr| hr.0)).map_err(map_dynwinrt_error)
    }

    fn get_results(&self, py: Python<'_>, status: i32) -> PyResult<Py<DynWinRTValue>> {
        self.ensure_access_thread("_DynWinRTAsync")?;
        if status == AsyncStatus::Canceled.0 {
            return Err(map_dynwinrt_error(dynwinrt::Error::Canceled));
        }
        let value = detach_native(py, &self.value, |value| {
            let result = dynwinrt::get_async_results(value)?;
            DetachedValue::resolve(result)
        })
        .map_err(map_dynwinrt_error)?;
        tracked_detached_value(py, value)
    }
}

#[pyclass(frozen, name = "_DynWinRTAsyncDriver", weakref)]
pub(crate) struct DynWinRTAsyncDriver {
    operation: Mutex<Option<Arc<AsyncOperation>>>,
    owner_thread: Option<NativeOwner>,
    release_any_thread: bool,
    tracks_result_driver: AtomicBool,
}

impl Drop for DynWinRTAsyncDriver {
    fn drop(&mut self) {
        let op = self.operation.get_mut().ok().and_then(|slot| slot.take());
        if let Some(operation) = op {
            self.release_result_driver(&operation);
            let safe_foreign = self.release_any_thread && operation.can_drop_on_foreign_thread();
            if must_quarantine_owner(self.owner_thread, safe_foreign) {
                std::mem::forget(operation);
                log_unsafe_native_owner_drop();
            }
        }
    }
}

impl DynWinRTAsyncDriver {
    fn ensure_access_thread(&self) -> PyResult<()> {
        ensure_native_access_thread(
            self.owner_thread,
            self.release_any_thread,
            "_DynWinRTAsyncDriver",
        )
    }

    fn release_result_driver(&self, operation: &AsyncOperation) {
        if self.tracks_result_driver.swap(false, Ordering::AcqRel) {
            operation
                .active_result_drivers
                .fetch_sub(1, Ordering::AcqRel);
        }
    }

    fn operation_snapshot(&self) -> PyResult<Option<Arc<AsyncOperation>>> {
        self.operation
            .lock()
            .map(|slot| slot.clone())
            .map_err(|_| PyRuntimeError::new_err("async driver state lock was poisoned"))
    }

    fn take_operation(&self) -> PyResult<Option<Arc<AsyncOperation>>> {
        let operation = self
            .operation
            .lock()
            .map(|mut slot| slot.take())
            .map_err(|_| PyRuntimeError::new_err("async driver state lock was poisoned"))?;
        if let Some(op) = &operation {
            self.release_result_driver(op);
        }
        Ok(operation)
    }

    fn check_release(&self, py: Python<'_>, target: ReleaseTarget) -> PyResult<()> {
        if let Some(operation) = self.operation_snapshot()? {
            ensure_native_owner_thread(self.owner_thread, false, "_DynWinRTAsyncDriver")?;
            operation.ensure_release_safe(py, target)?;
        }
        Ok(())
    }

    fn release_owner(&self, py: Python<'_>, target: ReleaseTarget) -> PyResult<()> {
        if let Some(operation) = self.operation_snapshot()? {
            ensure_native_owner_thread(self.owner_thread, false, "_DynWinRTAsyncDriver")?;
            operation.ensure_release_safe(py, target)?;
            let _ = operation.settle_or_clear_completion_dispatcher(py);
            let _ = operation.clear_progress_dispatcher(py);
        }
        drop(self.take_operation()?);
        Ok(())
    }
}

#[pymethods]
impl DynWinRTAsyncDriver {
    fn _begin_cancel(&self, py: Python<'_>) -> PyResult<()> {
        self.ensure_access_thread()?;
        if let Some(operation) = self.operation_snapshot()? {
            self.release_result_driver(&operation);
            operation
                .task_cancel_draining
                .store(true, Ordering::Release);
            operation.begin_cancel(py)?;
        }
        Ok(())
    }

    fn _finish_terminal_cleanup(&self, py: Python<'_>) -> PyResult<()> {
        self.ensure_access_thread()?;
        if let Some(operation) = self.operation_snapshot()? {
            operation.finish_terminal_cleanup(py)?;
        }
        Ok(())
    }

    fn _get_results(&self, py: Python<'_>, status: i32) -> PyResult<Py<DynWinRTValue>> {
        self.ensure_access_thread()?;
        let operation = self.operation_snapshot()?.ok_or_else(|| {
            PyRuntimeError::new_err("the WinRT async operation has been released")
        })?;
        operation.get_results(py, status)
    }

    fn _detach(&self) -> PyResult<()> {
        if let Some(operation) = self.take_operation()? {
            let safe_foreign = self.release_any_thread && operation.can_drop_on_foreign_thread();
            if must_quarantine_owner(self.owner_thread, safe_foreign) {
                std::mem::forget(operation);
                log_unsafe_native_owner_drop();
            }
        }
        Ok(())
    }

    fn _register_lifetime_scope(&self, scope_id: u64) -> PyResult<()> {
        if let Some(operation) = self.operation_snapshot()? {
            operation.shared.register_scope_id(scope_id);
        }
        Ok(())
    }

    fn release(&self, py: Python<'_>) -> PyResult<()> {
        ensure_native_owner_thread(self.owner_thread, false, "_DynWinRTAsyncDriver")?;
        if let Some(operation) = self.take_operation()? {
            operation.stop(py)?;
        }
        Ok(())
    }

    fn _check_apartment_release(&self, py: Python<'_>) -> PyResult<()> {
        self.check_release(py, ReleaseTarget::Apartment)
    }

    fn _check_scope_release(&self, py: Python<'_>) -> PyResult<()> {
        self.check_release(py, ReleaseTarget::Scope)
    }

    fn _release_apartment_owner(&self, py: Python<'_>) -> PyResult<()> {
        self.release_owner(py, ReleaseTarget::Apartment)
    }

    fn _release_scope_owner(&self, py: Python<'_>) -> PyResult<()> {
        self.release_owner(py, ReleaseTarget::Scope)
    }
}

pub(crate) fn finish_progress_registration(
    set_result: dynwinrt::Result<()>,
    is_started_after: impl FnOnce() -> PyResult<bool>,
) -> PyResult<()> {
    match set_result {
        Ok(()) => Ok(()),
        Err(error) => {
            if is_started_after()? {
                Err(map_dynwinrt_error_with_context(error, "SetProgress failed"))
            } else {
                Ok(())
            }
        }
    }
}

#[pyclass(frozen, name = "_DynWinRTAsync", weakref)]
pub struct DynWinRTAsync {
    operation: Mutex<Option<Arc<AsyncOperation>>>,
    coroutine: CoroutineProtocol,
    owner_thread: Option<NativeOwner>,
    release_any_thread: bool,
}

impl Drop for DynWinRTAsync {
    fn drop(&mut self) {
        let op = self.operation.get_mut().ok().and_then(|slot| slot.take());
        let safe_foreign = self.release_any_thread
            && self.coroutine.can_drop_on_foreign_thread()
            && op
                .as_ref()
                .is_none_or(|operation| operation.can_drop_on_foreign_thread());
        if must_quarantine_owner(self.owner_thread, safe_foreign) {
            std::mem::forget(op);
            std::mem::forget(std::mem::replace(
                &mut self.coroutine,
                CoroutineProtocol::new(),
            ));
            log_unsafe_native_owner_drop();
        }
    }
}

impl DynWinRTAsync {
    fn ensure_access_thread(&self) -> PyResult<()> {
        ensure_native_access_thread(self.owner_thread, self.release_any_thread, "_DynWinRTAsync")
    }

    fn operation_opt(&self) -> PyResult<Option<Arc<AsyncOperation>>> {
        self.operation
            .lock()
            .map(|slot| slot.clone())
            .map_err(|_| PyRuntimeError::new_err("async operation slot lock was poisoned"))
    }

    fn take_operation(&self) -> PyResult<Option<Arc<AsyncOperation>>> {
        self.operation
            .lock()
            .map(|mut slot| slot.take())
            .map_err(|_| PyRuntimeError::new_err("async operation slot lock was poisoned"))
    }

    fn operation(&self) -> PyResult<Arc<AsyncOperation>> {
        self.operation_opt()?
            .ok_or_else(|| PyRuntimeError::new_err("the WinRT async operation has been released"))
    }

    fn release_owner(&self, py: Python<'_>, target: ReleaseTarget) -> PyResult<()> {
        if let Some(operation) = self.operation_opt()? {
            ensure_native_owner_thread(self.owner_thread, false, "_DynWinRTAsync")?;
            operation.ensure_release_safe(py, target)?;
            let _ = operation.settle_or_clear_completion_dispatcher(py);
            let _ = operation.clear_progress_dispatcher(py);
        }
        drop(self.take_operation()?);
        Ok(())
    }
}

#[pymethods]
impl DynWinRTAsync {
    #[new]
    fn new(
        py: Python<'_>,
        value: &Bound<'_, DynWinRTValue>,
        result_converter: Py<PyAny>,
    ) -> PyResult<Py<Self>> {
        let (native, shared) = value.get().snapshot_async_checked(false)?;
        let operation = Arc::new(AsyncOperation::new(py, native, shared, result_converter)?);
        let release_any_thread = operation.shared.is_agile();
        let output = Py::new(
            py,
            Self {
                operation: Mutex::new(Some(operation)),
                coroutine: CoroutineProtocol::new(),
                owner_thread: current_native_owner_thread(true),
                release_any_thread,
            },
        )?;
        track_native_owner(py, output.clone_ref(py).into_any())?;
        Ok(output)
    }

    fn __await__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.ensure_access_thread()?;
        let operation = self.operation()?;
        self.coroutine.ensure_awaitable()?;
        operation.await_iter(py)
    }

    fn send(&self, py: Python<'_>, value: Py<PyAny>) -> PyResult<Py<PyAny>> {
        self.ensure_access_thread()?;
        let operation = self.operation_opt()?;
        self.coroutine.send(operation.as_ref(), py, value)
    }

    #[pyo3(signature = (typ, value=None, traceback=None))]
    fn throw(
        &self,
        py: Python<'_>,
        typ: Py<PyAny>,
        value: Option<Py<PyAny>>,
        traceback: Option<Py<PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        self.ensure_access_thread()?;
        let operation = self.operation_opt()?;
        self.coroutine
            .throw(operation.as_ref(), py, typ, value, traceback)
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        self.ensure_access_thread()?;
        let operation = self.operation()?;
        self.coroutine.close(&operation, py)
    }

    #[getter]
    fn id(&self, py: Python<'_>) -> PyResult<u32> {
        self.ensure_access_thread()?;
        self.operation()?.id(py)
    }

    #[getter]
    fn status(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.ensure_access_thread()?;
        self.operation()?.status(py)
    }

    #[getter]
    fn error_code(&self, py: Python<'_>) -> PyResult<i32> {
        self.ensure_access_thread()?;
        self.operation()?.error_code(py)
    }

    fn wait(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.ensure_access_thread()?;
        self.operation()?.wait(py)
    }

    #[pyo3(signature = (timeout=None))]
    fn wait_terminal(&self, py: Python<'_>, timeout: Option<f64>) -> PyResult<bool> {
        self.ensure_access_thread()?;
        self.operation()?.wait_terminal(py, timeout)
    }

    fn cancel(&self, py: Python<'_>) -> PyResult<()> {
        self.ensure_access_thread()?;
        self.operation()?.begin_cancel(py)
    }

    fn release(&self, py: Python<'_>) -> PyResult<()> {
        ensure_native_owner_thread(self.owner_thread, false, "_DynWinRTAsync")?;
        if let Some(operation) = self.operation_opt()? {
            operation.stop(py)?;
        }
        drop(self.take_operation()?);
        Ok(())
    }

    fn _register_lifetime_scope(&self, scope_id: u64) -> PyResult<()> {
        if let Some(operation) = self.operation_opt()? {
            operation.shared.register_scope_id(scope_id);
        }
        Ok(())
    }

    fn _check_apartment_release(&self, py: Python<'_>) -> PyResult<()> {
        if let Some(operation) = self.operation_opt()? {
            ensure_native_owner_thread(self.owner_thread, false, "_DynWinRTAsync")?;
            operation.ensure_release_safe(py, ReleaseTarget::Apartment)?;
        }
        Ok(())
    }

    fn _check_scope_release(&self, py: Python<'_>) -> PyResult<()> {
        if let Some(operation) = self.operation_opt()? {
            ensure_native_owner_thread(self.owner_thread, false, "_DynWinRTAsync")?;
            operation.ensure_release_safe(py, ReleaseTarget::Scope)?;
        }
        Ok(())
    }

    fn _release_apartment_owner(&self, py: Python<'_>) -> PyResult<()> {
        self.release_owner(py, ReleaseTarget::Apartment)
    }

    fn _release_scope_owner(&self, py: Python<'_>) -> PyResult<()> {
        self.release_owner(py, ReleaseTarget::Scope)
    }

    fn __repr__(&self) -> &'static str {
        "_DynWinRTAsync(...)"
    }
}

#[pyclass(frozen, name = "_DynWinRTAsyncWithProgress", weakref)]
pub struct DynWinRTAsyncWithProgress {
    operation: Mutex<Option<Arc<AsyncOperation>>>,
    coroutine: CoroutineProtocol,
    progress_converter: Option<Py<PyAny>>,
    owner_thread: Option<NativeOwner>,
    release_any_thread: bool,
}

impl Drop for DynWinRTAsyncWithProgress {
    fn drop(&mut self) {
        let op = self.operation.get_mut().ok().and_then(|slot| slot.take());
        let safe_foreign = self.release_any_thread
            && self.coroutine.can_drop_on_foreign_thread()
            && op
                .as_ref()
                .is_none_or(|operation| operation.can_drop_on_foreign_thread());
        if must_quarantine_owner(self.owner_thread, safe_foreign) {
            std::mem::forget(op);
            std::mem::forget(self.progress_converter.take());
            std::mem::forget(std::mem::replace(
                &mut self.coroutine,
                CoroutineProtocol::new(),
            ));
            log_unsafe_native_owner_drop();
        }
    }
}

impl DynWinRTAsyncWithProgress {
    fn ensure_access_thread(&self) -> PyResult<()> {
        ensure_native_access_thread(
            self.owner_thread,
            self.release_any_thread,
            "_DynWinRTAsyncWithProgress",
        )
    }

    fn operation_opt(&self) -> PyResult<Option<Arc<AsyncOperation>>> {
        self.operation
            .lock()
            .map(|slot| slot.clone())
            .map_err(|_| PyRuntimeError::new_err("async operation slot lock was poisoned"))
    }

    fn take_operation(&self) -> PyResult<Option<Arc<AsyncOperation>>> {
        self.operation
            .lock()
            .map(|mut slot| slot.take())
            .map_err(|_| PyRuntimeError::new_err("async operation slot lock was poisoned"))
    }

    fn operation(&self) -> PyResult<Arc<AsyncOperation>> {
        self.operation_opt()?
            .ok_or_else(|| PyRuntimeError::new_err("the WinRT async operation has been released"))
    }

    fn release_owner(&self, py: Python<'_>, target: ReleaseTarget) -> PyResult<()> {
        if let Some(operation) = self.operation_opt()? {
            ensure_native_owner_thread(self.owner_thread, false, "_DynWinRTAsyncWithProgress")?;
            operation.ensure_release_safe(py, target)?;
            let _ = operation.settle_or_clear_completion_dispatcher(py);
            let _ = operation.clear_progress_dispatcher(py);
        }
        drop(self.take_operation()?);
        Ok(())
    }
}

#[pymethods]
impl DynWinRTAsyncWithProgress {
    #[new]
    fn new(
        py: Python<'_>,
        value: &Bound<'_, DynWinRTValue>,
        result_converter: Py<PyAny>,
        progress_converter: Py<PyAny>,
    ) -> PyResult<Py<Self>> {
        let (native, shared) = value.get().snapshot_async_checked(true)?;
        let operation = Arc::new(AsyncOperation::new(py, native, shared, result_converter)?);
        let release_any_thread = operation.shared.is_agile();
        let output = Py::new(
            py,
            Self {
                operation: Mutex::new(Some(operation)),
                coroutine: CoroutineProtocol::new(),
                progress_converter: Some(progress_converter),
                owner_thread: current_native_owner_thread(true),
                release_any_thread,
            },
        )?;
        track_native_owner(py, output.clone_ref(py).into_any())?;
        Ok(output)
    }

    fn __await__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.ensure_access_thread()?;
        let operation = self.operation()?;
        self.coroutine.ensure_awaitable()?;
        operation.await_iter(py)
    }

    fn send(&self, py: Python<'_>, value: Py<PyAny>) -> PyResult<Py<PyAny>> {
        self.ensure_access_thread()?;
        let operation = self.operation_opt()?;
        self.coroutine.send(operation.as_ref(), py, value)
    }

    #[pyo3(signature = (typ, value=None, traceback=None))]
    fn throw(
        &self,
        py: Python<'_>,
        typ: Py<PyAny>,
        value: Option<Py<PyAny>>,
        traceback: Option<Py<PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        self.ensure_access_thread()?;
        let operation = self.operation_opt()?;
        self.coroutine
            .throw(operation.as_ref(), py, typ, value, traceback)
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        self.ensure_access_thread()?;
        let operation = self.operation()?;
        self.coroutine.close(&operation, py)
    }

    #[getter]
    fn id(&self, py: Python<'_>) -> PyResult<u32> {
        self.ensure_access_thread()?;
        self.operation()?.id(py)
    }

    #[getter]
    fn status(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.ensure_access_thread()?;
        self.operation()?.status(py)
    }

    #[getter]
    fn error_code(&self, py: Python<'_>) -> PyResult<i32> {
        self.ensure_access_thread()?;
        self.operation()?.error_code(py)
    }

    fn wait(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.ensure_access_thread()?;
        self.operation()?.wait(py)
    }

    #[pyo3(signature = (timeout=None))]
    fn wait_terminal(&self, py: Python<'_>, timeout: Option<f64>) -> PyResult<bool> {
        self.ensure_access_thread()?;
        self.operation()?.wait_terminal(py, timeout)
    }

    fn cancel(&self, py: Python<'_>) -> PyResult<()> {
        self.ensure_access_thread()?;
        self.operation()?.begin_cancel(py)
    }

    fn release(&self, py: Python<'_>) -> PyResult<()> {
        ensure_native_owner_thread(self.owner_thread, false, "_DynWinRTAsyncWithProgress")?;
        if let Some(operation) = self.operation_opt()? {
            operation.stop(py)?;
        }
        drop(self.take_operation()?);
        Ok(())
    }

    fn _register_lifetime_scope(&self, scope_id: u64) -> PyResult<()> {
        if let Some(operation) = self.operation_opt()? {
            operation.shared.register_scope_id(scope_id);
        }
        Ok(())
    }

    fn _check_apartment_release(&self, py: Python<'_>) -> PyResult<()> {
        if let Some(operation) = self.operation_opt()? {
            ensure_native_owner_thread(self.owner_thread, false, "_DynWinRTAsyncWithProgress")?;
            operation.ensure_release_safe(py, ReleaseTarget::Apartment)?;
        }
        Ok(())
    }

    fn _check_scope_release(&self, py: Python<'_>) -> PyResult<()> {
        if let Some(operation) = self.operation_opt()? {
            ensure_native_owner_thread(self.owner_thread, false, "_DynWinRTAsyncWithProgress")?;
            operation.ensure_release_safe(py, ReleaseTarget::Scope)?;
        }
        Ok(())
    }

    fn _release_apartment_owner(&self, py: Python<'_>) -> PyResult<()> {
        self.release_owner(py, ReleaseTarget::Apartment)
    }

    fn _release_scope_owner(&self, py: Python<'_>) -> PyResult<()> {
        self.release_owner(py, ReleaseTarget::Scope)
    }

    fn progress(&self, py: Python<'_>, callback: Py<PyAny>) -> PyResult<()> {
        self.ensure_access_thread()?;
        ensure_python_callbacks_open()?;
        let loop_ = py
            .import("asyncio")?
            .call_method0("get_running_loop")
            .map_err(|_| {
                PyRuntimeError::new_err("progress() requires a running asyncio event loop")
            })?
            .unbind();

        let operation = self.operation()?;
        let info = operation.async_info()?;
        if !operation.shared.progress_active.load(Ordering::Acquire)
            || operation.shared.cancel_requested()
        {
            // Fast or already-cancelled operations cannot deliver future progress.
            return Ok(());
        }
        let started =
            detach_native(py, info, |info| info.is_started()).map_err(map_dynwinrt_error)?;
        ensure_python_callbacks_open()?;
        if !started
            || !operation.shared.progress_active.load(Ordering::Acquire)
            || operation.shared.cancel_requested()
        {
            // Fast or already-cancelled operations cannot deliver future progress.
            return Ok(());
        }
        let progress_type = info.progress_type().ok_or_else(|| {
            PyRuntimeError::new_err("value is not a WinRT async operation with progress")
        })?;
        ensure_progress_type_supported(&progress_type)?;
        let handler_iid = info.progress_handler_iid().ok_or_else(|| {
            PyRuntimeError::new_err("cannot compute the WinRT progress handler IID")
        })?;
        let active = Arc::new(AtomicBool::new(true));
        register_async_gate(&active);
        let dispatcher = Arc::new(ProgressDispatcher {
            event_loop: loop_,
            owner_thread: NativeOwner::current(),
            dispatch_state: PyList::new(
                py,
                [
                    callback,
                    self.progress_converter
                        .as_ref()
                        .ok_or_else(|| {
                            PyRuntimeError::new_err("the WinRT async operation has been released")
                        })?
                        .clone_ref(py),
                ],
            )?
            .into_any()
            .unbind(),
            dispatch_progress: py
                .import("dynwinrt.dynwinrt")?
                .getattr("_dynwinrt_dispatch_progress")?
                .unbind(),
            callback_context: py
                .import("contextvars")?
                .getattr("copy_context")?
                .call0()?
                .unbind(),
            active: active.clone(),
        });
        // The native handler must not extend the Python callback or event-loop lifetime.
        let weak_dispatcher = Arc::downgrade(&dispatcher);
        let op_active = operation.shared.progress_active.clone();
        let in_flight = operation.shared.progress_in_flight.clone();

        let progress_callback: dynwinrt::ProgressCallback = Box::new(move |value| {
            if !active.load(Ordering::Acquire) || !op_active.load(Ordering::Acquire) {
                return;
            }
            let _guard = in_flight.enter();
            if !active.load(Ordering::Acquire)
                || !op_active.load(Ordering::Acquire)
                || weak_dispatcher.strong_count() == 0
            {
                return;
            }
            let _ = with_python_callback(|py| {
                let Some(dispatcher) = weak_dispatcher.upgrade() else {
                    return;
                };
                if !active.load(Ordering::Acquire) || !op_active.load(Ordering::Acquire) {
                    drop(dispatcher);
                    return;
                }
                if let Err(error) = dispatcher.dispatch(py, value) {
                    error.write_unraisable(py, Some(dispatcher.dispatch_state.bind(py)));
                }
                drop(dispatcher);
            });
        });
        let handler =
            dynwinrt::try_create_progress_handler(handler_iid, progress_type, progress_callback)
                .map_err(|error| {
                    map_dynwinrt_error_with_context(
                        error,
                        "failed to create WinRT progress handler",
                    )
                })?;
        let set_result = detach_native(py, (info, &handler), |(info, handler)| {
            info.set_progress_handler(handler)
        });
        match set_result {
            Ok(()) => {
                if let Err(error) = ensure_python_callbacks_open() {
                    return finish_with_cleanup(py, Err(error), dispatcher.deactivate(py));
                }
                operation
                    .shared
                    .progress_registered
                    .store(true, Ordering::Release);
                if !operation.shared.progress_active.load(Ordering::Acquire)
                    || operation.shared.cancel_requested()
                {
                    return dispatcher.deactivate(py);
                }
                operation.set_progress_dispatcher(py, dispatcher)
            }
            Err(error) => {
                let registration_result = finish_progress_registration(Err(error), || {
                    detach_native(py, info, |info| info.is_started()).map_err(map_dynwinrt_error)
                });
                let registration_result = match registration_result {
                    Ok(()) => ensure_python_callbacks_open(),
                    Err(err) => Err(err),
                };
                finish_with_cleanup(py, registration_result, dispatcher.deactivate(py))
            }
        }
    }

    fn __repr__(&self) -> &'static str {
        "_DynWinRTAsyncWithProgress(...)"
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicBool, Ordering},
    };

    use super::*;

    fn set_progress_error() -> dynwinrt::Error {
        dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(windows::core::HRESULT(
            0x80004005u32 as i32,
        )))
    }

    #[test]
    fn progress_registration_ignores_failure_after_concurrent_completion() {
        let started = Arc::new(AtomicBool::new(true));
        let begin_transition = Arc::new(Barrier::new(2));
        let transition_done = Arc::new(Barrier::new(2));
        let worker_started = started.clone();
        let worker_begin = begin_transition.clone();
        let worker_done = transition_done.clone();
        let worker = std::thread::spawn(move || {
            worker_begin.wait();
            worker_started.store(false, Ordering::SeqCst);
            worker_done.wait();
        });

        let result = finish_progress_registration(Err(set_progress_error()), || {
            begin_transition.wait();
            transition_done.wait();
            Ok(started.load(Ordering::SeqCst))
        });

        worker.join().expect("completion worker failed");
        assert!(result.is_ok());
    }

    #[test]
    fn progress_registration_surfaces_failure_while_operation_is_started() {
        let result = finish_progress_registration(Err(set_progress_error()), || Ok(true));
        assert!(result.is_err());
    }

    #[test]
    fn progress_type_validation_allows_structs_and_rejects_unsupported_shapes() {
        let table = dynwinrt::MetadataTable::new();
        let progress = table.struct_type("Test.PythonStructProgress", &[table.u64_type()]);
        assert!(ensure_progress_type_supported(&progress).is_ok());
        assert!(ensure_progress_type_supported(&table.guid_type()).is_ok());

        let value_type = table.u32_type();
        for unsupported in [
            table.array_of_iunknown(),
            table.generic(
                windows::core::GUID::from_u128(0xaaaaaaaa_bbbb_cccc_dddd_eeeeeeeeeeee),
                1,
            ),
            table.out_value(&value_type),
            table.array(&value_type),
        ] {
            assert!(ensure_progress_type_supported(&unsupported).is_err());
        }
    }

    #[test]
    fn shared_async_state_progress_gate_is_monotonic_and_raw_clear_preserves_it() {
        use windows::System::Threading::{ThreadPool, WorkItemHandler};
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
        use windows::core::Interface;

        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        let handler = WorkItemHandler::new(|_| Ok(()));
        let native_operation = ThreadPool::RunAsync(&handler).unwrap();
        let info = dynwinrt::AsyncInfo {
            info: native_operation.cast().unwrap(),
            async_type: dynwinrt::MetadataTable::new().async_action(),
        };
        let state = SharedAsyncState::new(&info);
        assert!(state.progress_active.load(Ordering::Acquire));
        state.clear_raw_progress();
        assert!(
            state.progress_active.load(Ordering::Acquire),
            "clear_raw_progress must not disable projected progress callbacks"
        );
        state.deactivate_progress();
        assert!(!state.progress_active.load(Ordering::Acquire));
    }

    #[test]
    fn finish_terminal_cleanup_bounds_wait_for_blocked_in_flight_progress() {
        use windows::System::Threading::{ThreadPool, WorkItemHandler};
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
        use windows::core::Interface;

        Python::initialize();
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        let handler = WorkItemHandler::new(|_| Ok(()));
        let native_operation = ThreadPool::RunAsync(&handler).unwrap();
        let value = DynWinRTValue::new(dynwinrt::WinRTValue::Async(dynwinrt::AsyncInfo {
            info: native_operation.cast().unwrap(),
            async_type: dynwinrt::MetadataTable::new().async_action(),
        }));
        let op = Python::attach(|py| {
            let converter = py
                .eval(c"lambda value: value", None, None)
                .unwrap()
                .unbind();
            let (native, shared) = value.snapshot_async_checked(false).unwrap();
            AsyncOperation::new(py, native, shared, converter).unwrap()
        });
        let held_guard = op.shared.progress_in_flight.enter();
        let started = Instant::now();
        Python::attach(|py| {
            op.finish_terminal_cleanup_with_timeout(py, Duration::from_millis(25))
                .unwrap();
        });
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "bounded cleanup hung for {elapsed:?}"
        );
        assert!(!op.shared.progress_in_flight.is_idle());
        drop(held_guard);
        assert!(op.shared.progress_in_flight.is_idle());
    }

    #[test]
    fn ensure_completion_detaches_gil_around_attach_and_condvar_wait() {
        use std::ffi::c_void;
        use std::sync::atomic::AtomicU32;
        use windows::core::{GUID, HRESULT, IInspectable, IUnknown, Interface};

        const IID_IASYNC_INFO: GUID = GUID::from_u128(0x00000036_0000_0000_c000_000000000046);

        #[repr(C)]
        struct ProbeAsyncActionVtbl {
            // IUnknown (0..3) + IInspectable (3..6)
            qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
            add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
            release: unsafe extern "system" fn(*mut c_void) -> u32,
            get_iids: unsafe extern "system" fn(*mut c_void, *mut u32, *mut *mut GUID) -> HRESULT,
            get_runtime_class_name:
                unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
            get_trust_level: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
            // IAsyncInfo (6..11) — used when QI'd as IAsyncInfo
            get_id: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
            get_status: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
            get_error_code: unsafe extern "system" fn(*mut c_void, *mut HRESULT) -> HRESULT,
            cancel: unsafe extern "system" fn(*mut c_void) -> HRESULT,
            close: unsafe extern "system" fn(*mut c_void) -> HRESULT,
        }

        #[repr(C)]
        struct ProbeAsyncInfo {
            vtable: *const ProbeAsyncActionVtbl,
            refs: AtomicU32,
            status_entered: Arc<std::sync::Barrier>,
            allow_finish: Arc<std::sync::Barrier>,
            observed_gil: Arc<Mutex<Vec<(i32, ThreadId)>>>,
        }

        impl ProbeAsyncInfo {
            const VTBL: ProbeAsyncActionVtbl = ProbeAsyncActionVtbl {
                qi: Self::qi,
                add_ref: Self::add_ref,
                release: Self::release,
                get_iids: Self::stub_iids,
                get_runtime_class_name: Self::stub_name,
                get_trust_level: Self::stub_trust,
                get_id: Self::get_id,
                get_status: Self::get_status,
                get_error_code: Self::get_error_code,
                cancel: Self::cancel,
                close: Self::close,
            };

            fn new(
                status_entered: Arc<std::sync::Barrier>,
                allow_finish: Arc<std::sync::Barrier>,
                observed_gil: Arc<Mutex<Vec<(i32, ThreadId)>>>,
            ) -> IUnknown {
                let obj = Box::new(Self {
                    vtable: &Self::VTBL,
                    refs: AtomicU32::new(1),
                    status_entered,
                    allow_finish,
                    observed_gil,
                });
                unsafe { IUnknown::from_raw(Box::into_raw(obj).cast()) }
            }

            unsafe extern "system" fn qi(
                this: *mut c_void,
                iid: *const GUID,
                out: *mut *mut c_void,
            ) -> HRESULT {
                unsafe { *out = std::ptr::null_mut() };
                let requested = unsafe { *iid };
                if requested == IUnknown::IID
                    || requested == IInspectable::IID
                    || requested == IID_IASYNC_INFO
                    || requested == windows::core::imp::IAgileObject::IID
                {
                    unsafe { *out = this };
                    unsafe { Self::add_ref(this) };
                    HRESULT(0)
                } else {
                    windows::Win32::Foundation::E_NOINTERFACE
                }
            }

            unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
                let me = unsafe { &*this.cast::<Self>() };
                me.refs.fetch_add(1, Ordering::SeqCst) + 1
            }

            unsafe extern "system" fn release(this: *mut c_void) -> u32 {
                let me = unsafe { &*this.cast::<Self>() };
                let remaining = me.refs.fetch_sub(1, Ordering::SeqCst) - 1;
                if remaining == 0 {
                    unsafe { drop(Box::from_raw(this.cast::<Self>())) };
                }
                remaining
            }

            unsafe extern "system" fn stub_iids(
                _: *mut c_void,
                _: *mut u32,
                _: *mut *mut GUID,
            ) -> HRESULT {
                HRESULT(0x80004001u32 as i32)
            }

            unsafe extern "system" fn stub_name(_: *mut c_void, _: *mut *mut c_void) -> HRESULT {
                HRESULT(0x80004001u32 as i32)
            }

            unsafe extern "system" fn stub_trust(_: *mut c_void, _: *mut i32) -> HRESULT {
                HRESULT(0x80004001u32 as i32)
            }

            unsafe extern "system" fn get_id(_: *mut c_void, id: *mut u32) -> HRESULT {
                unsafe { *id = 1 };
                HRESULT(0)
            }

            unsafe extern "system" fn get_status(this: *mut c_void, status: *mut i32) -> HRESULT {
                let me = unsafe { &*this.cast::<Self>() };
                let gil = i32::from(crate::runtime::python_gil_held());
                me.observed_gil
                    .lock()
                    .unwrap()
                    .push((gil, thread::current().id()));
                me.status_entered.wait();
                // Wait until Thread B is waiting on completion_cv AND Thread C
                // has successfully acquired the Python GIL!
                me.allow_finish.wait();
                unsafe { *status = AsyncStatus::Completed.0 };
                HRESULT(0)
            }

            unsafe extern "system" fn get_error_code(
                _: *mut c_void,
                code: *mut HRESULT,
            ) -> HRESULT {
                unsafe { *code = HRESULT(0) };
                HRESULT(0)
            }

            unsafe extern "system" fn cancel(this: *mut c_void) -> HRESULT {
                let me = unsafe { &*this.cast::<Self>() };
                let gil = i32::from(crate::runtime::python_gil_held());
                me.observed_gil
                    .lock()
                    .unwrap()
                    .push((gil, thread::current().id()));
                HRESULT(0)
            }

            unsafe extern "system" fn close(_: *mut c_void) -> HRESULT {
                HRESULT(0)
            }
        }

        Python::initialize();
        let status_entered = Arc::new(Barrier::new(2));
        let allow_finish = Arc::new(Barrier::new(2));
        let observed_gil = Arc::new(Mutex::new(Vec::new()));
        let probe = ProbeAsyncInfo::new(
            status_entered.clone(),
            allow_finish.clone(),
            observed_gil.clone(),
        );
        let async_type = dynwinrt::MetadataTable::new().async_action();
        let val_a = dynwinrt::WinRTValue::Async(dynwinrt::AsyncInfo {
            info: probe.cast().unwrap(),
            async_type: async_type.clone(),
        });
        let val_b = dynwinrt::WinRTValue::Async(dynwinrt::AsyncInfo {
            info: probe.cast().unwrap(),
            async_type: async_type.clone(),
        });
        let info_cancel = dynwinrt::AsyncInfo {
            info: probe.cast().unwrap(),
            async_type,
        };
        let shared = Arc::new(SharedAsyncState::with_agility(true));

        let shared_a = shared.clone();
        let thread_a = thread::spawn(move || {
            let dynwinrt::WinRTValue::Async(info_a) = val_a else {
                unreachable!()
            };
            let tid = thread::current().id();
            Python::attach(|py| {
                let completion = shared_a.ensure_completion(py, &info_a).unwrap();
                assert!(completion.is_completed());
            });
            tid
        });

        // Wait until Thread A is inside ProbeAsyncInfo::get_status (slot == Attaching).
        status_entered.wait();

        // Thread B concurrently calls ensure_completion while slot == Attaching,
        // so it must wait on completion_cv WITHOUT holding the GIL.
        let shared_b = shared.clone();
        let b_started = Arc::new(AtomicBool::new(false));
        let b_started_clone = b_started.clone();
        let thread_b = thread::spawn(move || {
            let dynwinrt::WinRTValue::Async(info_b) = val_b else {
                unreachable!()
            };
            Python::attach(|py| {
                b_started_clone.store(true, Ordering::Release);
                let completion = shared_b.ensure_completion(py, &info_b).unwrap();
                assert!(completion.is_completed());
            });
        });

        while !b_started.load(Ordering::Acquire) {
            thread::yield_now();
        }
        // Give Thread B time to enter completion_cv.wait().
        thread::sleep(Duration::from_millis(30));

        // Thread C must be able to acquire the GIL immediately while Thread A
        // is inside attach() and Thread B is blocked on completion_cv.wait().
        let (gil_tx, gil_rx) = std::sync::mpsc::channel();
        let thread_c = thread::spawn(move || {
            Python::attach(|_py| {
                let _ = gil_tx.send(());
            });
        });
        gil_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("GIL+Condvar deadlock: Thread C could not acquire GIL while Thread B waited on completion_cv");
        thread_c.join().unwrap();

        allow_finish.wait();
        let tid_a = thread_a.join().unwrap();
        thread_b.join().unwrap();

        // Also verify request_cancel() detaches the GIL on the caller's thread.
        let cancel_tid = thread::current().id();
        Python::attach(|py| {
            shared.request_cancel(py, &info_cancel).unwrap();
        });

        let recorded = observed_gil.lock().unwrap();
        assert_eq!(recorded.as_slice(), &[(0, tid_a), (0, cancel_tid)]);
    }

    #[test]
    fn shutdown_during_detached_registration_fails_closed() {
        use std::ffi::c_void;
        use std::sync::atomic::AtomicU32;
        use windows::core::{GUID, HRESULT, IInspectable, IUnknown, Interface};

        const ENV_MODE: &str = "DYNWINRT_ASYNC_SHUTDOWN_TOCTOU_MODE";
        const IID_IASYNC_INFO: GUID = GUID::from_u128(0x00000036_0000_0000_c000_000000000046);

        let Ok(mode) = std::env::var(ENV_MODE) else {
            for mode in ["awaiting", "raw_progress", "projected_progress"] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "async_runtime::tests::shutdown_during_detached_registration_fails_closed",
                        "--nocapture",
                    ])
                    .env(ENV_MODE, mode)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "mode={mode}\nstdout:\n{}\nstderr:\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(
                    String::from_utf8_lossy(&output.stdout)
                        .contains(&format!("shutdown-toctou-ok:{mode}"))
                );
            }
            return;
        };

        #[repr(C)]
        struct InfoVtbl {
            qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
            add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
            release: unsafe extern "system" fn(*mut c_void) -> u32,
            get_iids: unsafe extern "system" fn(*mut c_void, *mut u32, *mut *mut GUID) -> HRESULT,
            get_runtime_class_name:
                unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
            get_trust_level: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
            get_id: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
            get_status: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
            get_error_code: unsafe extern "system" fn(*mut c_void, *mut HRESULT) -> HRESULT,
            cancel: unsafe extern "system" fn(*mut c_void) -> HRESULT,
            close: unsafe extern "system" fn(*mut c_void) -> HRESULT,
        }

        #[repr(C)]
        struct ConcreteVtbl {
            qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
            add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
            release: unsafe extern "system" fn(*mut c_void) -> u32,
            get_iids: unsafe extern "system" fn(*mut c_void, *mut u32, *mut *mut GUID) -> HRESULT,
            get_runtime_class_name:
                unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
            get_trust_level: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
            put_progress: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
            get_progress: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
            put_completed: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
            get_completed: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
            get_results: unsafe extern "system" fn(*mut c_void) -> HRESULT,
        }

        #[repr(C)]
        struct ShutdownProbe {
            info_vtable: *const InfoVtbl,
            concrete_vtable: *const ConcreteVtbl,
            refs: AtomicU32,
            concrete_iid: GUID,
            pause_on_status: AtomicBool,
            pause_on_put_progress: AtomicBool,
            entered: Arc<Barrier>,
            resume: Arc<Barrier>,
        }

        impl ShutdownProbe {
            const INFO_VTBL: InfoVtbl = InfoVtbl {
                qi: Self::info_qi,
                add_ref: Self::info_add_ref,
                release: Self::info_release,
                get_iids: Self::stub_iids,
                get_runtime_class_name: Self::stub_name,
                get_trust_level: Self::stub_trust,
                get_id: Self::get_id,
                get_status: Self::get_status,
                get_error_code: Self::get_error_code,
                cancel: Self::cancel,
                close: Self::close,
            };

            const CONCRETE_VTBL: ConcreteVtbl = ConcreteVtbl {
                qi: Self::concrete_qi,
                add_ref: Self::concrete_add_ref,
                release: Self::concrete_release,
                get_iids: Self::stub_iids,
                get_runtime_class_name: Self::stub_name,
                get_trust_level: Self::stub_trust,
                put_progress: Self::put_progress,
                get_progress: Self::stub_get_handler,
                put_completed: Self::put_completed,
                get_completed: Self::stub_get_handler,
                get_results: Self::get_results,
            };

            fn new(
                concrete_iid: GUID,
                pause_on_status: bool,
                pause_on_put_progress: bool,
                entered: Arc<Barrier>,
                resume: Arc<Barrier>,
            ) -> IUnknown {
                let obj = Box::new(Self {
                    info_vtable: &Self::INFO_VTBL,
                    concrete_vtable: &Self::CONCRETE_VTBL,
                    refs: AtomicU32::new(1),
                    concrete_iid,
                    pause_on_status: AtomicBool::new(pause_on_status),
                    pause_on_put_progress: AtomicBool::new(pause_on_put_progress),
                    entered,
                    resume,
                });
                unsafe { IUnknown::from_raw(Box::into_raw(obj).cast()) }
            }

            unsafe fn from_concrete(this: *mut c_void) -> *mut Self {
                unsafe {
                    this.cast::<u8>()
                        .sub(std::mem::offset_of!(Self, concrete_vtable))
                        .cast::<Self>()
                }
            }

            unsafe extern "system" fn info_qi(
                this: *mut c_void,
                iid: *const GUID,
                out: *mut *mut c_void,
            ) -> HRESULT {
                let me = unsafe { &*this.cast::<Self>() };
                unsafe { *out = std::ptr::null_mut() };
                let requested = unsafe { *iid };
                if requested == IUnknown::IID
                    || requested == IInspectable::IID
                    || requested == IID_IASYNC_INFO
                    || requested == windows::core::imp::IAgileObject::IID
                {
                    unsafe { *out = this };
                    unsafe { Self::info_add_ref(this) };
                    HRESULT(0)
                } else if requested == me.concrete_iid {
                    unsafe {
                        *out = std::ptr::addr_of!(me.concrete_vtable) as *mut c_void;
                        Self::info_add_ref(this);
                    }
                    HRESULT(0)
                } else {
                    windows::Win32::Foundation::E_NOINTERFACE
                }
            }

            unsafe extern "system" fn concrete_qi(
                this: *mut c_void,
                iid: *const GUID,
                out: *mut *mut c_void,
            ) -> HRESULT {
                unsafe { Self::info_qi(Self::from_concrete(this).cast(), iid, out) }
            }

            unsafe extern "system" fn info_add_ref(this: *mut c_void) -> u32 {
                let me = unsafe { &*this.cast::<Self>() };
                me.refs.fetch_add(1, Ordering::SeqCst) + 1
            }

            unsafe extern "system" fn concrete_add_ref(this: *mut c_void) -> u32 {
                unsafe { Self::info_add_ref(Self::from_concrete(this).cast()) }
            }

            unsafe extern "system" fn info_release(this: *mut c_void) -> u32 {
                let me = unsafe { &*this.cast::<Self>() };
                let remaining = me.refs.fetch_sub(1, Ordering::SeqCst) - 1;
                if remaining == 0 {
                    unsafe { drop(Box::from_raw(this.cast::<Self>())) };
                }
                remaining
            }

            unsafe extern "system" fn concrete_release(this: *mut c_void) -> u32 {
                unsafe { Self::info_release(Self::from_concrete(this).cast()) }
            }

            unsafe extern "system" fn stub_iids(
                _: *mut c_void,
                _: *mut u32,
                _: *mut *mut GUID,
            ) -> HRESULT {
                HRESULT(0x80004001u32 as i32)
            }

            unsafe extern "system" fn stub_name(_: *mut c_void, _: *mut *mut c_void) -> HRESULT {
                HRESULT(0x80004001u32 as i32)
            }

            unsafe extern "system" fn stub_trust(_: *mut c_void, _: *mut i32) -> HRESULT {
                HRESULT(0x80004001u32 as i32)
            }

            unsafe extern "system" fn stub_get_handler(
                _: *mut c_void,
                out: *mut *mut c_void,
            ) -> HRESULT {
                unsafe { *out = std::ptr::null_mut() };
                HRESULT(0)
            }

            unsafe extern "system" fn get_id(_: *mut c_void, id: *mut u32) -> HRESULT {
                unsafe { *id = 1 };
                HRESULT(0)
            }

            unsafe extern "system" fn get_status(this: *mut c_void, status: *mut i32) -> HRESULT {
                let me = unsafe { &*this.cast::<Self>() };
                if me.pause_on_status.swap(false, Ordering::SeqCst) {
                    me.entered.wait();
                    me.resume.wait();
                }
                unsafe { *status = AsyncStatus::Started.0 };
                HRESULT(0)
            }

            unsafe extern "system" fn get_error_code(
                _: *mut c_void,
                code: *mut HRESULT,
            ) -> HRESULT {
                unsafe { *code = HRESULT(0) };
                HRESULT(0)
            }

            unsafe extern "system" fn cancel(_: *mut c_void) -> HRESULT {
                HRESULT(0)
            }

            unsafe extern "system" fn close(_: *mut c_void) -> HRESULT {
                HRESULT(0)
            }

            unsafe extern "system" fn put_progress(
                this: *mut c_void,
                _handler: *mut c_void,
            ) -> HRESULT {
                let me = unsafe { &*Self::from_concrete(this) };
                if me.pause_on_put_progress.swap(false, Ordering::SeqCst) {
                    me.entered.wait();
                    me.resume.wait();
                }
                HRESULT(0)
            }

            unsafe extern "system" fn put_completed(_: *mut c_void, _: *mut c_void) -> HRESULT {
                HRESULT(0)
            }

            unsafe extern "system" fn get_results(_: *mut c_void) -> HRESULT {
                HRESULT(0)
            }
        }

        Python::initialize();
        Python::attach(|py| {
            crate::runtime::tests::initialize_embedded_binding(py);
            let table = dynwinrt::MetadataTable::new();
            let async_type = table.async_action_with_progress(&table.u32_type());
            let concrete_iid = async_type.iid().unwrap();
            let entered = Arc::new(Barrier::new(2));
            let resume = Arc::new(Barrier::new(2));
            let probe = ShutdownProbe::new(
                concrete_iid,
                mode == "awaiting",
                mode != "awaiting",
                entered.clone(),
                resume.clone(),
            );
            let info = dynwinrt::AsyncInfo {
                info: probe.cast().unwrap(),
                async_type,
            };

            let shutdown_entered = entered.clone();
            let shutdown_resume = resume.clone();
            let shutdown_thread = thread::spawn(move || {
                shutdown_entered.wait();
                Python::attach(|py| {
                    crate::runtime::shutdown_python_callbacks(py).unwrap();
                });
                shutdown_resume.wait();
            });

            let asyncio = py.import("asyncio").unwrap();
            let loop_ = asyncio.call_method0("new_event_loop").unwrap();
            let events = py.import("asyncio.events").unwrap();
            events.call_method1("_set_running_loop", (&loop_,)).unwrap();

            let err = match mode.as_str() {
                "awaiting" => {
                    let converter = py
                        .eval(c"lambda value: value", None, None)
                        .unwrap()
                        .unbind();
                    let shared = Arc::new(SharedAsyncState::with_agility(true));
                    let op = Arc::new(
                        AsyncOperation::new(
                            py,
                            dynwinrt::WinRTValue::Async(info),
                            Some(shared),
                            converter,
                        )
                        .unwrap(),
                    );
                    let err = op.ensure_awaiting_state(py).unwrap_err();
                    assert!(
                        matches!(*op.state.lock().unwrap(), ExecutionState::Idle),
                        "StartAwaitingGuard must roll ExecutionState back to Idle"
                    );
                    assert!(op.completion_dispatcher.lock().unwrap().is_none());
                    err
                }
                "raw_progress" => {
                    let callback = py.eval(c"lambda value: None", None, None).unwrap().unbind();
                    let shared = SharedAsyncState::with_agility(true);
                    let err = shared
                        .register_raw_progress(py, &info, callback)
                        .unwrap_err();
                    assert!(shared.raw_progress.lock().unwrap().is_none());
                    assert!(!shared.progress_registered());
                    err
                }
                "projected_progress" => {
                    let converter = py
                        .eval(c"lambda value: value", None, None)
                        .unwrap()
                        .unbind();
                    let callback = py.eval(c"lambda value: None", None, None).unwrap().unbind();
                    let shared = Arc::new(SharedAsyncState::with_agility(true));
                    let op = Arc::new(
                        AsyncOperation::new(
                            py,
                            dynwinrt::WinRTValue::Async(info),
                            Some(shared),
                            converter.clone_ref(py),
                        )
                        .unwrap(),
                    );
                    let wrapper = DynWinRTAsyncWithProgress {
                        operation: Mutex::new(Some(op.clone())),
                        coroutine: CoroutineProtocol::new(),
                        progress_converter: Some(converter),
                        owner_thread: current_native_owner_thread(true),
                        release_any_thread: true,
                    };
                    let err = wrapper.progress(py, callback).unwrap_err();
                    assert!(op.progress_dispatcher.lock().unwrap().is_none());
                    assert!(!op.shared.progress_registered());
                    err
                }
                other => panic!("unexpected mode: {other}"),
            };

            events
                .call_method1("_set_running_loop", (py.None(),))
                .unwrap();
            loop_.call_method0("close").unwrap();
            shutdown_thread.join().unwrap();

            assert!(err.is_instance_of::<PyRuntimeError>(py), "{err}");
            assert!(
                err.to_string().contains("shut down"),
                "expected shutdown RuntimeError, got: {err}"
            );
            println!("shutdown-toctou-ok:{mode}");
        });
    }

    #[test]
    fn real_python_finalization_quarantines_an_async_arc_without_cancelling() {
        if std::env::var("DYNWINRT_ASYNC_FINALIZE_CHILD").as_deref() != Ok("1") {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "async_runtime::tests::real_python_finalization_quarantines_an_async_arc_without_cancelling",
                    "--nocapture",
                ])
                .env("DYNWINRT_ASYNC_FINALIZE_CHILD", "1")
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
            assert!(String::from_utf8_lossy(&child.stdout).contains("async-Py_FinalizeEx-safe"));
            return;
        }

        use windows::System::Threading::{ThreadPool, WorkItemHandler};
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
        use windows::core::Interface;

        Python::initialize();
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.unwrap();
        let handler = WorkItemHandler::new(|_| Ok(()));
        let native_operation = ThreadPool::RunAsync(&handler).unwrap();
        let value = DynWinRTValue::new(dynwinrt::WinRTValue::Async(dynwinrt::AsyncInfo {
            info: native_operation.cast().unwrap(),
            async_type: dynwinrt::MetadataTable::new().async_action(),
        }));
        let shared = Python::attach(|py| {
            let converter = py
                .eval(c"lambda value: value", None, None)
                .unwrap()
                .unbind();
            let (native, shared) = value.snapshot_async_checked(false).unwrap();
            Arc::new(AsyncOperation::new(py, native, shared, converter).unwrap())
        });
        let observed = Arc::downgrade(&shared);
        let owner = DynWinRTAsync {
            operation: Mutex::new(Some(shared)),
            coroutine: CoroutineProtocol::new(),
            owner_thread: Some(NativeOwner::current()),
            release_any_thread: true,
        };
        drop((value, handler));
        std::mem::forget(native_operation);

        unsafe { pyo3::ffi::PyGILState_Ensure() };
        assert_eq!(unsafe { pyo3::ffi::Py_FinalizeEx() }, 0);
        assert_eq!(unsafe { pyo3::ffi::Py_IsInitialized() }, 0);
        drop(owner);
        assert_eq!(observed.strong_count(), 1);
        println!("async-Py_FinalizeEx-safe");
    }

    #[test]
    fn drain_pending_cancelled_for_owner_scopes_to_exact_apartment_owner() {
        use std::sync::mpsc;
        use windows::System::Threading::{ThreadPool, WorkItemHandler};
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
        };
        use windows::Win32::System::WinRT::RO_INIT_SINGLETHREADED;
        use windows::core::{HSTRING, Interface};

        fn start_blocked_completion() -> (dynwinrt::AsyncCompletion, Arc<(Mutex<bool>, Condvar)>) {
            let gate = Arc::new((Mutex::new(false), Condvar::new()));
            let (started_tx, started_rx) = mpsc::channel();
            let worker_gate = gate.clone();
            let handler = WorkItemHandler::new(move |_| {
                let _ = started_tx.send(());
                let (lock, cv) = &*worker_gate;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = cv.wait(released).unwrap();
                }
                Ok(())
            });
            let action = ThreadPool::RunAsync(&handler).unwrap();
            started_rx.recv().unwrap();
            let info = dynwinrt::AsyncInfo {
                info: action.cast().unwrap(),
                async_type: dynwinrt::MetadataTable::new().async_action(),
            };
            let completion = dynwinrt::AsyncCompletion::attach(&info).unwrap();
            assert!(!completion.is_completed());
            (completion, gate)
        }

        fn release_completion(
            completion: &dynwinrt::AsyncCompletion,
            gate: &(Mutex<bool>, Condvar),
        ) {
            let (lock, cv) = gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
            let _ = completion.wait_terminal();
        }

        Python::initialize();
        std::thread::spawn(|| {
            Python::attach(|py| {
                // Ensure implicit MTA on this thread (managed depth == 0).
                let _factory =
                    dynwinrt::ro_get_activation_factory_2(&HSTRING::from("Windows.Foundation.Uri"))
                        .unwrap();
                let implicit_mta_owner = NativeOwner::current();

                // Register both non-agile and agile unsettled ops owned by implicit MTA.
                let (mta_na_comp, mta_na_gate) = start_blocked_completion();
                let (mta_ag_comp, mta_ag_gate) = start_blocked_completion();
                register_pending_cancelled(PendingCancelledEntry {
                    completion: mta_na_comp.clone(),
                    progress_in_flight: Arc::new(InFlightCounter::new()),
                    scope_ids: Arc::new(Mutex::new(Vec::new())),
                    is_agile: false,
                    owner_thread: implicit_mta_owner,
                });
                register_pending_cancelled(PendingCancelledEntry {
                    completion: mta_ag_comp.clone(),
                    progress_in_flight: Arc::new(InFlightCounter::new()),
                    scope_ids: Arc::new(Mutex::new(Vec::new())),
                    is_agile: true,
                    owner_thread: implicit_mta_owner,
                });

                // Also register an unsettled op owned by an external STA (T, Sta, 0),
                // then return to implicit MTA before entering a managed RoApartment(STA).
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
                    .ok()
                    .unwrap();
                let external_sta_owner = NativeOwner::current();
                assert_ne!(external_sta_owner, implicit_mta_owner);
                let (ext_sta_comp, ext_sta_gate) = start_blocked_completion();
                register_pending_cancelled(PendingCancelledEntry {
                    completion: ext_sta_comp.clone(),
                    progress_in_flight: Arc::new(InFlightCounter::new()),
                    scope_ids: Arc::new(Mutex::new(Vec::new())),
                    is_agile: false,
                    owner_thread: external_sta_owner,
                });
                unsafe { CoUninitialize() };

                // Enter managed RoApartment(STA) -> (T, Sta, k) with k >= 1.
                crate::runtime::ro_initialize(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
                let managed_sta_owner = NativeOwner::current();
                assert_ne!(managed_sta_owner, implicit_mta_owner);
                assert_ne!(managed_sta_owner, external_sta_owner);

                // Implicit-MTA and external-STA cancelled ops on the same thread must NOT
                // block draining the managed STA owner.
                drain_pending_cancelled_for_owner(py, managed_sta_owner, Duration::from_millis(50))
                    .unwrap();

                // Conversely, cancelled ops owned by this managed STA itself MUST block/drain:
                // 1) non-agile fails closed immediately.
                let (sta_na_comp, sta_na_gate) = start_blocked_completion();
                register_pending_cancelled(PendingCancelledEntry {
                    completion: sta_na_comp.clone(),
                    progress_in_flight: Arc::new(InFlightCounter::new()),
                    scope_ids: Arc::new(Mutex::new(Vec::new())),
                    is_agile: false,
                    owner_thread: managed_sta_owner,
                });
                let err = drain_pending_cancelled_for_owner(
                    py,
                    managed_sta_owner,
                    Duration::from_millis(20),
                )
                .unwrap_err();
                assert!(err.to_string().contains("non-agile"), "{err}");

                release_completion(&sta_na_comp, &sta_na_gate);
                prune_settled_cancelled();

                // 2) agile blocks until timeout when unsettled, then succeeds once settled.
                let (sta_ag_comp, sta_ag_gate) = start_blocked_completion();
                register_pending_cancelled(PendingCancelledEntry {
                    completion: sta_ag_comp.clone(),
                    progress_in_flight: Arc::new(InFlightCounter::new()),
                    scope_ids: Arc::new(Mutex::new(Vec::new())),
                    is_agile: true,
                    owner_thread: managed_sta_owner,
                });
                let err = drain_pending_cancelled_for_owner(
                    py,
                    managed_sta_owner,
                    Duration::from_millis(25),
                )
                .unwrap_err();
                assert!(err.to_string().contains("timed out"), "{err}");

                release_completion(&sta_ag_comp, &sta_ag_gate);
                drain_pending_cancelled_for_owner(py, managed_sta_owner, Duration::from_secs(2))
                    .unwrap();

                // Closing the managed STA itself must still ignore the unsettled implicit-MTA
                // and external-STA entries.
                crate::runtime::test_ro_uninitialize_with_cancelled_drain(py).unwrap();

                // Clean up all background ThreadPool work items and prune global state.
                release_completion(&mta_na_comp, &mta_na_gate);
                release_completion(&mta_ag_comp, &mta_ag_gate);
                release_completion(&ext_sta_comp, &ext_sta_gate);
                prune_settled_cancelled();
            });
        })
        .join()
        .unwrap();
    }

    #[test]
    fn wait_terminal_settles_pending_completion_dispatcher_single_shot() {
        const ENV_CHILD: &str = "DYNWINRT_ASYNC_WAIT_TERMINAL_CHILD";
        if std::env::var(ENV_CHILD).as_deref() != Ok("1") {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "async_runtime::tests::wait_terminal_settles_pending_completion_dispatcher_single_shot",
                    "--nocapture",
                ])
                .env(ENV_CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "stdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("wait-terminal-single-shot-ok")
            );
            return;
        }

        use std::sync::mpsc;
        use windows::System::Threading::{ThreadPool, WorkItemHandler};
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
        use windows::core::Interface;

        Python::initialize();
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };

        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (started_tx, started_rx) = mpsc::channel();
        let worker_gate = gate.clone();
        let handler = WorkItemHandler::new(move |_| {
            let _ = started_tx.send(());
            let (lock, cv) = &*worker_gate;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = cv.wait(released).unwrap();
            }
            Ok(())
        });
        let action = ThreadPool::RunAsync(&handler).unwrap();
        started_rx.recv().unwrap();

        let (op, loop_, terminal_future, settle_calls) = Python::attach(|py| {
            crate::runtime::tests::initialize_embedded_binding(py);
            let asyncio = py.import("asyncio").unwrap();
            let loop_ = asyncio.call_method0("new_event_loop").unwrap();
            let events = py.import("asyncio.events").unwrap();
            events.call_method1("_set_running_loop", (&loop_,)).unwrap();

            let value = DynWinRTValue::new(dynwinrt::WinRTValue::Async(dynwinrt::AsyncInfo {
                info: action.cast().unwrap(),
                async_type: dynwinrt::MetadataTable::new().async_action(),
            }));
            let converter = py
                .eval(c"lambda value: value", None, None)
                .unwrap()
                .unbind();
            let (native, shared) = value.snapshot_async_checked(false).unwrap();
            let op = Arc::new(AsyncOperation::new(py, native, shared, converter).unwrap());
            let (terminal_future, _result_box) = op.ensure_awaiting_state(py).unwrap();
            assert!(op.completion_dispatcher.lock().unwrap().is_some());

            // Wrap loop.call_soon_threadsafe to count how many times settlement is enqueued.
            let settle_calls = PyList::empty(py);
            let orig_call_soon = loop_.getattr("call_soon_threadsafe").unwrap();
            let locals = pyo3::types::PyDict::new(py);
            locals.set_item("orig", orig_call_soon).unwrap();
            locals.set_item("calls", &settle_calls).unwrap();
            let wrapper = py
                .eval(
                    c"lambda *args, calls=calls, orig=orig: (calls.append(args), orig(*args))[1]",
                    None,
                    Some(&locals),
                )
                .unwrap();
            loop_.setattr("call_soon_threadsafe", wrapper).unwrap();

            events
                .call_method1("_set_running_loop", (py.None(),))
                .unwrap();
            (
                op,
                loop_.unbind(),
                terminal_future.unbind(),
                settle_calls.unbind(),
            )
        });

        // Release native completion while another thread calls op.wait_terminal().
        let wait_op = op.clone();
        let waiter = thread::spawn(move || {
            Python::attach(|py| {
                assert!(wait_op.wait_terminal(py, Some(5.0)).unwrap());
            });
        });
        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        waiter.join().unwrap();

        Python::attach(|py| {
            // Run the event loop until terminal_future settles; it must never hang.
            let asyncio = py.import("asyncio").unwrap();
            let wait_for = asyncio
                .call_method1("wait_for", (terminal_future.bind(py), 5.0))
                .unwrap();
            let status: i32 = loop_
                .bind(py)
                .call_method1("run_until_complete", (wait_for,))
                .unwrap()
                .extract()
                .unwrap();
            assert_eq!(status, AsyncStatus::Completed.0);
            assert!(op.completion_dispatcher.lock().unwrap().is_none());
            assert_eq!(
                settle_calls.bind(py).len(),
                1,
                "CompletionDispatcher::try_settle must schedule settlement exactly once"
            );
            loop_.bind(py).call_method0("close").unwrap();
            println!("wait-terminal-single-shot-ok");
        });
    }

    #[test]
    fn release_owner_settles_pending_completion_dispatcher_single_shot() {
        const ENV_CHILD: &str = "DYNWINRT_ASYNC_RELEASE_OWNER_SETTLE_CHILD";
        if std::env::var(ENV_CHILD).as_deref() != Ok("1") {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "async_runtime::tests::release_owner_settles_pending_completion_dispatcher_single_shot",
                    "--nocapture",
                ])
                .env(ENV_CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "stdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("release-owner-single-shot-ok")
            );
            return;
        }

        use std::sync::mpsc;
        use windows::System::Threading::{ThreadPool, WorkItemHandler};
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
        use windows::core::Interface;

        Python::initialize();
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };

        for owner_kind in ["driver", "async", "async_with_progress"] {
            let gate = Arc::new((Mutex::new(false), Condvar::new()));
            let (started_tx, started_rx) = mpsc::channel();
            let worker_gate = gate.clone();
            let handler = WorkItemHandler::new(move |_| {
                let _ = started_tx.send(());
                let (lock, cv) = &*worker_gate;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = cv.wait(released).unwrap();
                }
                Ok(())
            });
            let action = ThreadPool::RunAsync(&handler).unwrap();
            started_rx.recv().unwrap();

            let (op, loop_, terminal_future, settle_calls) = Python::attach(|py| {
                crate::runtime::tests::initialize_embedded_binding(py);
                let asyncio = py.import("asyncio").unwrap();
                let loop_ = asyncio.call_method0("new_event_loop").unwrap();
                let events = py.import("asyncio.events").unwrap();
                events.call_method1("_set_running_loop", (&loop_,)).unwrap();

                let value = DynWinRTValue::new(dynwinrt::WinRTValue::Async(dynwinrt::AsyncInfo {
                    info: action.cast().unwrap(),
                    async_type: dynwinrt::MetadataTable::new().async_action(),
                }));
                let converter = py
                    .eval(c"lambda value: value", None, None)
                    .unwrap()
                    .unbind();
                let (native, shared) = value.snapshot_async_checked(false).unwrap();
                let op = Arc::new(
                    AsyncOperation::new(py, native, shared, converter.clone_ref(py)).unwrap(),
                );
                let (terminal_future, _result_box) = op.ensure_awaiting_state(py).unwrap();
                assert!(op.completion_dispatcher.lock().unwrap().is_some());

                let settle_calls = PyList::empty(py);
                let orig_call_soon = loop_.getattr("call_soon_threadsafe").unwrap();
                let locals = pyo3::types::PyDict::new(py);
                locals.set_item("orig", orig_call_soon).unwrap();
                locals.set_item("calls", &settle_calls).unwrap();
                let wrapper = py
                    .eval(
                        c"lambda *args, calls=calls, orig=orig: (calls.append(args), orig(*args))[1]",
                        None,
                        Some(&locals),
                    )
                    .unwrap();
                loop_.setattr("call_soon_threadsafe", wrapper).unwrap();

                // Direct op.cancel() without task cancellation must keep
                // release_owner() failing closed while the task still needs
                // driver._get_results(status).
                op.begin_cancel(py).unwrap();

                // Hold the GIL while releasing native completion so `on_complete`
                // cannot acquire the GIL before `release_owner()` runs.
                {
                    let (lock, cv) = &*gate;
                    *lock.lock().unwrap() = true;
                    cv.notify_all();
                }
                let deadline = Instant::now() + Duration::from_secs(5);
                while op.shared.attached_completion_status().unwrap().is_none() {
                    assert!(
                        Instant::now() < deadline,
                        "{owner_kind}: native completion did not publish terminal status"
                    );
                    std::thread::yield_now();
                }
                assert!(
                    op.completion_dispatcher.lock().unwrap().is_some(),
                    "{owner_kind}: dispatcher should still be pending while GIL is held"
                );
                assert!(
                    op.ensure_release_safe(py, ReleaseTarget::Scope).is_err(),
                    "{owner_kind}: direct op.cancel() must fail closed before task consumes result"
                );

                // Once a task enters cancellation drain (`driver._begin_cancel()`),
                // release_owner() is safe and must settle `terminal_future` single-shot.
                op.active_result_drivers.fetch_add(1, Ordering::AcqRel);
                let cancelling_driver = DynWinRTAsyncDriver {
                    operation: Mutex::new(Some(op.clone())),
                    owner_thread: current_native_owner_thread(true),
                    release_any_thread: true,
                    tracks_result_driver: AtomicBool::new(true),
                };
                cancelling_driver._begin_cancel(py).unwrap();
                assert_eq!(op.active_result_drivers.load(Ordering::Acquire), 0);
                assert!(op.task_cancel_draining.load(Ordering::Acquire));

                match owner_kind {
                    "driver" => {
                        cancelling_driver
                            .release_owner(py, ReleaseTarget::Scope)
                            .unwrap();
                    }
                    "async" => {
                        let wrapper = DynWinRTAsync {
                            operation: Mutex::new(Some(op.clone())),
                            coroutine: CoroutineProtocol::new(),
                            owner_thread: current_native_owner_thread(true),
                            release_any_thread: true,
                        };
                        wrapper.release_owner(py, ReleaseTarget::Scope).unwrap();
                        cancelling_driver._detach().unwrap();
                    }
                    "async_with_progress" => {
                        let wrapper = DynWinRTAsyncWithProgress {
                            operation: Mutex::new(Some(op.clone())),
                            coroutine: CoroutineProtocol::new(),
                            progress_converter: Some(converter),
                            owner_thread: current_native_owner_thread(true),
                            release_any_thread: true,
                        };
                        wrapper.release_owner(py, ReleaseTarget::Scope).unwrap();
                        cancelling_driver._detach().unwrap();
                    }
                    _ => unreachable!(),
                }

                assert!(op.completion_dispatcher.lock().unwrap().is_none());
                assert_eq!(settle_calls.len(), 1);

                events
                    .call_method1("_set_running_loop", (py.None(),))
                    .unwrap();
                (
                    op,
                    loop_.unbind(),
                    terminal_future.unbind(),
                    settle_calls.unbind(),
                )
            });

            // Briefly yield outside the GIL so the worker thread's `on_complete`
            // finishes racing against the already-settled dispatcher.
            thread::sleep(Duration::from_millis(20));

            Python::attach(|py| {
                let asyncio = py.import("asyncio").unwrap();
                let wait_for = asyncio
                    .call_method1("wait_for", (terminal_future.bind(py), 5.0))
                    .unwrap();
                let status: i32 = loop_
                    .bind(py)
                    .call_method1("run_until_complete", (wait_for,))
                    .unwrap()
                    .extract()
                    .unwrap();
                assert!(
                    status == AsyncStatus::Canceled.0 || status == AsyncStatus::Completed.0,
                    "{owner_kind}: unexpected terminal status {status}"
                );
                assert!(op.completion_dispatcher.lock().unwrap().is_none());
                assert_eq!(
                    settle_calls.bind(py).len(),
                    1,
                    "{owner_kind}: release_owner + on_complete must settle terminal_future once"
                );
                loop_.bind(py).call_method0("close").unwrap();
            });
            drop(op);
        }

        println!("release-owner-single-shot-ok");
    }

    #[test]
    fn loaded_asyncio_waits_for_concurrent_import_completion() {
        const ENV_CHILD: &str = "DYNWINRT_LOADED_ASYNCIO_CONCURRENT_IMPORT_CHILD";
        if std::env::var(ENV_CHILD).as_deref() != Ok("1") {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "async_runtime::tests::loaded_asyncio_waits_for_concurrent_import_completion",
                    "--nocapture",
                ])
                .env(ENV_CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "stdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                String::from_utf8_lossy(&output.stdout)
                    .contains("loaded-asyncio-concurrent-import-ok")
            );
            return;
        }

        Python::initialize();

        let (entered, release) = Python::attach(|py| {
            let modules = py.import("sys").unwrap().getattr("modules").unwrap();
            assert!(
                modules.call_method1("get", ("asyncio",)).unwrap().is_none(),
                "fresh child process must not pre-import asyncio"
            );
            assert!(loaded_asyncio(py).unwrap().is_none());
            assert!(!has_running_event_loop(py).unwrap());
            assert!(
                !is_asyncio_cancelled_error(py, &py.get_type::<PyRuntimeError>().into_any())
                    .unwrap()
            );
            assert!(
                modules.call_method1("get", ("asyncio",)).unwrap().is_none(),
                "loaded_asyncio fast path must not import asyncio"
            );

            let globals = pyo3::types::PyDict::new(py);
            py.run(
                c"
import importlib.abc
import importlib.machinery
import sys
import threading

entered = threading.Event()
release = threading.Event()

class _PausedAsyncioLoader(importlib.abc.Loader):
    def __init__(self, inner):
        self._inner = inner

    def create_module(self, spec):
        if hasattr(self._inner, 'create_module'):
            return self._inner.create_module(spec)
        return None

    def exec_module(self, module):
        entered.set()
        assert release.wait(5.0), 'timed out waiting to release paused asyncio import'
        return self._inner.exec_module(module)

class _PausedAsyncioFinder(importlib.abc.MetaPathFinder):
    def find_spec(self, fullname, path, target=None):
        if fullname != 'asyncio':
            return None
        sys.meta_path.remove(self)
        spec = importlib.machinery.PathFinder.find_spec(fullname, path, target)
        if spec is not None and spec.loader is not None:
            spec.loader = _PausedAsyncioLoader(spec.loader)
        return spec

sys.meta_path.insert(0, _PausedAsyncioFinder())
",
                Some(&globals),
                Some(&globals),
            )
            .unwrap();
            (
                globals.get_item("entered").unwrap().unwrap().unbind(),
                globals.get_item("release").unwrap().unwrap().unbind(),
            )
        });

        let importer = thread::spawn(|| {
            Python::attach(|py| {
                let asyncio = py.import("asyncio").unwrap();
                assert!(asyncio.hasattr("get_running_loop").unwrap());
                assert!(asyncio.hasattr("CancelledError").unwrap());
            });
        });

        Python::attach(|py| {
            assert!(
                entered
                    .bind(py)
                    .call_method1("wait", (5.0,))
                    .unwrap()
                    .extract::<bool>()
                    .unwrap(),
                "paused asyncio import never entered exec_module"
            );
            let partial = py
                .import("sys")
                .unwrap()
                .getattr("modules")
                .unwrap()
                .call_method1("get", ("asyncio",))
                .unwrap();
            assert!(!partial.is_none());
            assert!(!partial.hasattr("get_running_loop").unwrap());
        });

        let checker_finished = Arc::new(AtomicBool::new(false));
        let checker_finished_bg = checker_finished.clone();
        let checker = thread::spawn(move || {
            let result = Python::attach(|py| {
                let running = has_running_event_loop(py)?;
                let runtime_is_cancelled =
                    is_asyncio_cancelled_error(py, &py.get_type::<PyRuntimeError>().into_any())?;
                let cancelled_cls = py.import("asyncio")?.getattr("CancelledError")?;
                let cancelled_is_cancelled = is_asyncio_cancelled_error(py, &cancelled_cls)?;
                Ok::<_, PyErr>((running, runtime_is_cancelled, cancelled_is_cancelled))
            });
            checker_finished_bg.store(true, Ordering::Release);
            result
        });

        thread::sleep(Duration::from_millis(50));
        assert!(
            !checker_finished.load(Ordering::Acquire),
            "loaded_asyncio must block on the per-module import lock instead of observing partial asyncio"
        );

        Python::attach(|py| {
            release.bind(py).call_method0("set").unwrap();
        });

        importer.join().unwrap();
        let (running, runtime_is_cancelled, cancelled_is_cancelled) =
            checker.join().unwrap().unwrap();
        assert!(!running);
        assert!(!runtime_is_cancelled);
        assert!(cancelled_is_cancelled);
        println!("loaded-asyncio-concurrent-import-ok");
    }
}
