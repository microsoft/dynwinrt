// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    marker::PhantomData,
    rc::Rc,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, ThreadId},
    time::Instant,
};

use dynwinrt;
use pyo3::buffer::PyBuffer;
use pyo3::exceptions::{
    PyAttributeError, PyBufferError, PyIndexError, PyOverflowError, PyRuntimeError, PyTypeError,
};
use pyo3::prelude::*;
use pyo3::pybacked::PyBackedBytes;
use pyo3::pyclass::{PyTraverseError, PyVisit};
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBytes, PyDict, PyList, PyMemoryView, PyString, PyTuple};
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{CO_E_NOTINITIALIZED, E_POINTER, S_OK};
use windows::Win32::System::Com::{
    APTTYPE, APTTYPE_MAINSTA, APTTYPE_MTA, APTTYPE_NA, APTTYPE_STA, APTTYPEQUALIFIER,
    APTTYPEQUALIFIER_NA_ON_IMPLICIT_MTA, APTTYPEQUALIFIER_NA_ON_MAINSTA,
    APTTYPEQUALIFIER_NA_ON_MTA, APTTYPEQUALIFIER_NA_ON_STA,
};
use windows::Win32::System::WinRT::{
    RO_INIT_MULTITHREADED, RO_INIT_SINGLETHREADED, RO_INIT_TYPE, RoInitialize,
};
use windows::core::{GUID, HSTRING, IInspectable, IUnknown, Interface};

use crate::diagnostics::{self, LiveGuard};
use crate::errors::{
    InputSlot, map_dynwinrt_error, map_dynwinrt_error_with_context, map_windows_error,
    non_object_receiver_error, released_input_error, released_native_container_error,
    released_receiver_error,
};
use crate::utf16::{
    hstring_to_py_str, hstring_to_py_str_strict, py_str_to_hstring,
    wide_to_py_str_preserving_surrogates,
};

/// Shared MetadataTable — created once, used everywhere.
pub(crate) static TABLE: std::sync::LazyLock<Arc<dynwinrt::MetadataTable>> =
    std::sync::LazyLock::new(|| dynwinrt::MetadataTable::new());

pub(crate) static WINUI_MODULES: dynwinrt::WinUiProcessModules =
    dynwinrt::WinUiProcessModules::new();
static PYTHON_SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static INTERPRETER_ATEXIT_FINALIZING: AtomicBool = AtomicBool::new(false);
static CALLBACKS_IN_FLIGHT: Mutex<usize> = Mutex::new(0);
static CALLBACKS_IDLE_CV: Condvar = Condvar::new();
#[cfg(test)]
static CALLBACK_ATTACH_ATTEMPTS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

struct NativeCallbackPermit {
    counted_local: bool,
    _owner_thread: PhantomData<Rc<()>>,
}

impl NativeCallbackPermit {
    fn enter() -> Self {
        let counted_local = CURRENT_THREAD_CALLBACK_PERMITS
            .try_with(|depth| {
                let Some(next) = depth.get().checked_add(1) else {
                    return false;
                };
                depth.set(next);
                true
            })
            .unwrap_or(false);
        Self {
            counted_local,
            _owner_thread: PhantomData,
        }
    }
}

impl Drop for NativeCallbackPermit {
    fn drop(&mut self) {
        if self.counted_local {
            let _ = CURRENT_THREAD_CALLBACK_PERMITS.try_with(|depth| depth.set(depth.get() - 1));
        }
        match CALLBACKS_IN_FLIGHT.lock() {
            Ok(mut active) if *active > 0 => {
                *active -= 1;
                if *active == 0 || PYTHON_SHUTTING_DOWN.load(Ordering::Acquire) {
                    CALLBACKS_IDLE_CV.notify_all();
                }
            }
            _ => {
                PYTHON_SHUTTING_DOWN.store(true, Ordering::Release);
                CALLBACKS_IDLE_CV.notify_all();
                log_unavailable_python_callback();
            }
        }
    }
}

fn wait_callbacks_idle_until(deadline: Option<Instant>, max_self_active: usize) -> bool {
    let mut active = CALLBACKS_IN_FLIGHT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    loop {
        if *active <= max_self_active {
            return true;
        }
        match deadline {
            None => {
                active = CALLBACKS_IDLE_CV
                    .wait(active)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            Some(limit) => {
                let now = Instant::now();
                let Some(remaining) = limit.checked_duration_since(now) else {
                    return *active <= max_self_active;
                };
                if remaining.is_zero() {
                    return *active <= max_self_active;
                }
                let (next, res) = CALLBACKS_IDLE_CV
                    .wait_timeout(active, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                active = next;
                if *active <= max_self_active {
                    return true;
                }
                if res.timed_out() {
                    return false;
                }
            }
        }
    }
}

pub(crate) fn python_is_finalizing() -> bool {
    #[cfg(Py_3_13)]
    {
        unsafe { pyo3::ffi::Py_IsFinalizing() != 0 }
    }
    #[cfg(all(Py_LIMITED_API, not(Py_3_13)))]
    {
        crate::abi3::API
            .is_finalizing
            .is_some_and(|check| unsafe { check() != 0 })
    }
    #[cfg(not(any(Py_LIMITED_API, Py_3_13)))]
    {
        false
    }
}

/// True once `atexit` shutdown has begun, `Py_IsFinalizing()` is set (3.13+),
/// or `Py_IsInitialized() == 0`. Safe across CPython 3.11–3.15.
pub(crate) fn interpreter_shutting_down() -> bool {
    INTERPRETER_ATEXIT_FINALIZING.load(Ordering::Acquire)
        || python_is_finalizing()
        || unsafe { pyo3::ffi::Py_IsInitialized() == 0 }
}

pub(crate) fn python_callback_available() -> bool {
    !PYTHON_SHUTTING_DOWN.load(Ordering::Acquire)
        && unsafe { pyo3::ffi::Py_IsInitialized() != 0 }
        && !python_is_finalizing()
}

pub(crate) fn is_main_interpreter(py: Python<'_>) -> PyResult<bool> {
    // PyGILState attaches callbacks to CPython's main interpreter (ID 0).
    // PyInterpreterState_Main is not part of the Limited API.
    let id = unsafe { pyo3::ffi::PyInterpreterState_GetID(pyo3::ffi::PyInterpreterState_Get()) };
    if id < 0 {
        return Err(PyErr::fetch(py));
    }
    Ok(id == 0)
}

pub(crate) fn ensure_python_callbacks_open() -> PyResult<()> {
    if !python_callback_available() {
        return Err(PyRuntimeError::new_err(
            "Python WinRT callbacks have been shut down; register them before shutdown_python_callbacks()",
        ));
    }
    Ok(())
}

pub(crate) fn log_unavailable_python_callback() {
    unsafe {
        OutputDebugStringA(b"dynwinrt: rejecting a WinRT callback after Python shutdown\0".as_ptr())
    };
}

pub(crate) fn log_progress_drain_timeout() {
    unsafe {
        OutputDebugStringA(
            b"dynwinrt: timed out draining an in-flight WinRT progress callback after terminal completion\0"
                .as_ptr(),
        )
    };
}

thread_local! {
    /// Thread-local queue holding pointer-free internal terminal async settlement
    /// notifications that arrived reentrantly on the active thread during a
    /// Classic COM borrowed-copy transaction. Flushed immediately when the
    /// outermost borrowed-copy transaction exits so terminal `asyncio.Future`s
    /// never hang and no Python code runs reentrantly inside a transaction.
    static DEFERRED_TERMINAL_NOTIFICATIONS: RefCell<Vec<Box<dyn FnOnce()>>> =
        const { RefCell::new(Vec::new()) };
}

pub(crate) fn with_python_callback<R>(
    callback: impl for<'py> FnOnce(Python<'py>) -> R,
) -> Option<R> {
    if dynwinrt::com::borrowed::callbacks_suppressed() {
        return None;
    }
    with_python_gate(true, callback)
}

/// Acquire Python for an internal terminal async settlement callback
/// (`loop.call_soon_threadsafe(...)`). Callers must pair this with
/// [`run_or_defer_terminal_notification`] so settlement never executes inside
/// an active borrowed-copy transaction.
pub(crate) fn with_python_terminal_callback<R>(
    callback: impl for<'py> FnOnce(Python<'py>) -> R,
) -> Option<R> {
    with_python_gate(true, callback)
}

/// Run an internal terminal async notification immediately if no borrowed-copy
/// transaction is active on this thread, or enqueue it on this thread to run
/// as soon as the outermost borrowed-copy transaction exits.
pub(crate) fn run_or_defer_terminal_notification(task: impl FnOnce() + 'static) {
    if dynwinrt::com::borrowed::callbacks_suppressed() {
        let pushed = DEFERRED_TERMINAL_NOTIFICATIONS
            .try_with(|queue| {
                if let Ok(mut entries) = queue.try_borrow_mut() {
                    entries.push(Box::new(task));
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if !pushed {
            log_unavailable_python_callback();
        }
        return;
    }
    task();
}

/// Flush any deferred internal terminal async notifications queued on the
/// current thread once no borrowed-copy transaction remains active.
pub(crate) fn flush_deferred_terminal_notifications() {
    if dynwinrt::com::borrowed::callbacks_suppressed() {
        return;
    }
    loop {
        let batch = DEFERRED_TERMINAL_NOTIFICATIONS
            .try_with(|queue| {
                queue
                    .try_borrow_mut()
                    .map(|mut entries| std::mem::take(&mut *entries))
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        if batch.is_empty() {
            break;
        }
        let mut iter = batch.into_iter();
        while let Some(task) = iter.next() {
            if dynwinrt::com::borrowed::callbacks_suppressed() {
                let _ = DEFERRED_TERMINAL_NOTIFICATIONS.try_with(|queue| {
                    if let Ok(mut entries) = queue.try_borrow_mut() {
                        entries.push(task);
                        entries.extend(iter);
                    }
                });
                return;
            }
            let _ = dynwinrt::diagnostics::catch_ffi_unwind(task);
        }
    }
}

pub(crate) fn clear_deferred_terminal_notifications() {
    let _ = DEFERRED_TERMINAL_NOTIFICATIONS.try_with(|queue| {
        if let Ok(mut entries) = queue.try_borrow_mut() {
            entries.clear();
        }
    });
}

/// RAII guard placed around borrowed-copy / context-effect transactions so any
/// deferred terminal async notifications flush immediately upon exiting the
/// outermost transaction, on both success and failure paths.
pub(crate) struct DeferredTerminalFlushGuard;

impl DeferredTerminalFlushGuard {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl Drop for DeferredTerminalFlushGuard {
    fn drop(&mut self) {
        flush_deferred_terminal_notifications();
    }
}

pub(crate) fn with_python_drop_gil<R>(
    callback: impl for<'py> FnOnce(Python<'py>) -> R,
) -> Option<R> {
    with_python_gate(false, callback)
}

fn with_python_gate<R>(
    enter_callback_guard: bool,
    callback: impl for<'py> FnOnce(Python<'py>) -> R,
) -> Option<R> {
    with_callback_permit(enter_callback_guard, || Python::try_attach(callback))
}

pub(crate) fn with_win32_callback<R>(
    callback: impl for<'py> FnOnce(Python<'py>) -> R,
) -> Option<R> {
    if dynwinrt::com::borrowed::callbacks_suppressed() {
        return None;
    }
    with_callback_permit(true, || {
        // ctypes can detach CPython without decrementing PyO3's attachment
        // count. Restore the actual thread state before PyO3 takes its fast path.
        struct Attachment(pyo3::ffi::PyGILState_STATE);
        impl Drop for Attachment {
            fn drop(&mut self) {
                unsafe { pyo3::ffi::PyGILState_Release(self.0) };
            }
        }
        let _attachment = Attachment(unsafe { pyo3::ffi::PyGILState_Ensure() });
        Python::try_attach(callback)
    })
}

fn with_callback_permit<R>(
    enter_callback_guard: bool,
    attach: impl FnOnce() -> Option<R>,
) -> Option<R> {
    if !python_callback_available() {
        log_unavailable_python_callback();
        return None;
    }
    let permit = {
        let mut active = match CALLBACKS_IN_FLIGHT.lock() {
            Ok(active) => active,
            Err(_) => {
                log_unavailable_python_callback();
                return None;
            }
        };
        if !python_callback_available() {
            log_unavailable_python_callback();
            return None;
        }
        let Some(next) = active.checked_add(1) else {
            log_unavailable_python_callback();
            return None;
        };
        *active = next;
        NativeCallbackPermit::enter()
    };
    #[cfg(test)]
    if enter_callback_guard {
        CALLBACK_ATTACH_ATTEMPTS.fetch_add(1, Ordering::SeqCst);
    }
    let callback_guard = enter_callback_guard.then(NativeCallbackGuard::enter);
    let result = attach();
    drop(callback_guard);
    drop(permit);
    match result {
        Some(result) => Some(result),
        None => {
            log_unavailable_python_callback();
            None
        }
    }
}

#[pyfunction]
pub(crate) fn _dynwinrt_close_callback_gate(py: Python<'_>) {
    INTERPRETER_ATEXIT_FINALIZING.store(true, Ordering::Release);
    PYTHON_SHUTTING_DOWN.store(true, Ordering::Release);
    crate::async_runtime::deactivate_all_async_gates();
    crate::com_completion::close_all_completion_signals();
    let deadline = Instant::now().checked_add(crate::async_runtime::DEFAULT_CANCEL_DRAIN_TIMEOUT);
    let self_permits = CURRENT_THREAD_CALLBACK_PERMITS
        .try_with(Cell::get)
        .unwrap_or(0);
    let self_callback_depth = NATIVE_CALLBACK_DEPTH.try_with(Cell::get).unwrap_or(0);
    let min_self_active = self_permits.max(self_callback_depth);
    let callbacks_idle = py.detach(|| wait_callbacks_idle_until(deadline, min_self_active));
    crate::win32_callback::shutdown(py);
    let remaining_ops = crate::async_runtime::drain_all_cancelled_until(py, deadline);
    crate::com_completion::drain_current_thread_completions_for_atexit(py);
    clear_deferred_terminal_notifications();
    clear_activation_factory_cache_detached(Some(py));
    crate::tracking::clear_current_thread_tracking_caches_for_atexit(py);
    if !callbacks_idle || remaining_ops > 0 {
        unsafe {
            OutputDebugStringA(
                b"dynwinrt: timed out draining native callbacks or cancelled WinRT async operations during Python shutdown\0"
                    .as_ptr(),
            );
        }
    }
}

fn close_native_callback_gate() -> PyResult<()> {
    let active = CALLBACKS_IN_FLIGHT.try_lock().map_err(|error| {
        PyRuntimeError::new_err(format!(
            "cannot shut down Python WinRT callbacks while native callback bookkeeping is busy: {error}"
        ))
    })?;
    if *active != 0 {
        return Err(PyRuntimeError::new_err(format!(
            "cannot shut down Python WinRT callbacks while {} callback(s) are in flight; settle them and retry",
            *active
        )));
    }
    if crate::async_runtime::has_unsettled_cancelled_ops() {
        return Err(PyRuntimeError::new_err(
            "cannot shut down Python WinRT callbacks while a cancelled WinRT async operation is still winding down; settle it and retry",
        ));
    }
    PYTHON_SHUTTING_DOWN.store(true, Ordering::Release);
    Ok(())
}

#[pyfunction]
pub fn shutdown_python_callbacks(py: Python<'_>) -> PyResult<()> {
    let runtime = py
        .import("dynwinrt.dynwinrt")?
        .getattr("_dynwinrt_implementation_runtime")?;
    crate::async_runtime::drain_pending_cancelled_for_shutdown_gate(
        py,
        crate::async_runtime::DEFAULT_CANCEL_DRAIN_TIMEOUT,
    )?;
    close_native_callback_gate()?;
    crate::win32_callback::shutdown(py);
    crate::win32_io::_shutdown_io_relay(py);
    crate::async_runtime::deactivate_all_async_gates();
    crate::com_completion::shutdown_live_completions(py);
    clear_deferred_terminal_notifications();
    clear_activation_factory_cache_detached(Some(py));
    runtime.call_method0("shutdown")?;
    Ok(())
}

pub(crate) fn wrap_python_callback_context(
    py: Python<'_>,
    callback: Py<PyAny>,
) -> PyResult<Py<PyAny>> {
    Ok(py
        .import("dynwinrt.dynwinrt")?
        .getattr("_dynwinrt_wrap_delegate_callback")?
        .call1((callback,))?
        .unbind())
}

fn checked_index(index: i64) -> PyResult<usize> {
    usize::try_from(index)
        .map_err(|_| PyIndexError::new_err(format!("index {index} out of bounds")))
}

fn checked_i8(value: i32, context: &str) -> PyResult<i8> {
    i8::try_from(value)
        .map_err(|_| PyOverflowError::new_err(format!("{context}: {value} does not fit in Int8")))
}

fn checked_u8(value: u32, context: &str) -> PyResult<u8> {
    u8::try_from(value)
        .map_err(|_| PyOverflowError::new_err(format!("{context}: {value} does not fit in UInt8")))
}

fn checked_i16(value: i32, context: &str) -> PyResult<i16> {
    i16::try_from(value)
        .map_err(|_| PyOverflowError::new_err(format!("{context}: {value} does not fit in Int16")))
}

fn checked_u16(value: u32, context: &str) -> PyResult<u16> {
    u16::try_from(value)
        .map_err(|_| PyOverflowError::new_err(format!("{context}: {value} does not fit in UInt16")))
}

fn ensure_field_kind(
    value: &dynwinrt::ValueTypeData,
    index: usize,
    expected: dynwinrt::TypeKind,
    accepted: &[dynwinrt::TypeKind],
) -> PyResult<()> {
    let actual = value
        .field_kind_checked(index)
        .map_err(map_dynwinrt_error)?;
    let enum_storage = matches!(actual, dynwinrt::TypeKind::Enum(_))
        && value.type_handle().field_type(index).underlying_kind() == expected;
    let bool_storage = actual == dynwinrt::TypeKind::Bool && expected == dynwinrt::TypeKind::U8;
    let hresult_storage =
        actual == dynwinrt::TypeKind::HResult && expected == dynwinrt::TypeKind::I32;
    if actual == expected
        || accepted.contains(&actual)
        || enum_storage
        || bool_storage
        || hresult_storage
    {
        Ok(())
    } else {
        Err(map_dynwinrt_error(dynwinrt::Error::InvalidType(
            expected, actual,
        )))
    }
}

fn get_typed_field<T: Copy, U>(
    value: &dynwinrt::ValueTypeData,
    index: i64,
    expected: dynwinrt::TypeKind,
    accepted: &[dynwinrt::TypeKind],
    convert: impl FnOnce(T) -> U,
) -> PyResult<U> {
    let index = checked_index(index)?;
    ensure_field_kind(value, index, expected, accepted)?;
    Ok(convert(value.get_field::<T>(index)))
}

fn set_typed_field<T: Copy>(
    value: &mut dynwinrt::ValueTypeData,
    index: i64,
    field_value: T,
    expected: dynwinrt::TypeKind,
    accepted: &[dynwinrt::TypeKind],
) -> PyResult<()> {
    let index = checked_index(index)?;
    ensure_field_kind(value, index, expected, accepted)?;
    value.set_field(index, field_value);
    Ok(())
}

// ======================================================================
// Runtime initialization
// ======================================================================

#[derive(Clone, Copy)]
struct PendingApartment {
    apartment_type: i32,
    retry_cleanup: bool,
}

struct ForeignDropQueue {
    owner_alive: bool,
    pending: Vec<PendingApartment>,
}

struct OwnerDropQueue(Arc<Mutex<ForeignDropQueue>>);

impl OwnerDropQueue {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(ForeignDropQueue {
            owner_alive: true,
            pending: Vec::new(),
        })))
    }
}

impl Drop for OwnerDropQueue {
    fn drop(&mut self) {
        let (pending, poisoned) = {
            let (mut queue, poisoned) = lock_foreign_drops(&self.0);
            queue.owner_alive = false;
            (queue.pending.len(), poisoned)
        };
        if poisoned {
            native_apartment_diagnostic("RoApartment owner-thread pending state was poisoned");
        }
        if pending != 0 {
            native_apartment_diagnostic(&format!(
                "{} dropped RoApartment initialization(s) were not recovered before their \
                 owner OS thread exited",
                pending
            ));
        }
    }
}

fn lock_foreign_drops(queue: &Mutex<ForeignDropQueue>) -> (MutexGuard<'_, ForeignDropQueue>, bool) {
    match queue.lock() {
        Ok(guard) => (guard, false),
        Err(poisoned) => {
            queue.clear_poison();
            (poisoned.into_inner(), true)
        }
    }
}

fn native_apartment_diagnostic(message: &str) {
    dynwinrt::diagnostics::stderr_ln!("{message}");
}

thread_local! {
    static MANAGED_APARTMENT_DEPTH: Cell<usize> = const { Cell::new(0) };
    static TOTAL_MANAGED_APARTMENT_DEPTH: Cell<usize> = const { Cell::new(0) };
    static MANAGED_STA_EPOCH: Cell<u64> = const { Cell::new(0) };
    static NEXT_STA_EPOCH: Cell<u64> = const { Cell::new(1) };
    static MANUAL_APARTMENT_DEPTH: Cell<usize> = const { Cell::new(0) };
    static PENDING_APARTMENT_CLOSES: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
    static CALLBACK_PENDING_APARTMENTS: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
    static PENDING_RETRY_IN_PROGRESS: Cell<bool> = const { Cell::new(false) };
    static CURRENT_THREAD_CALLBACK_PERMITS: Cell<usize> = const { Cell::new(0) };
    static NATIVE_CALLBACK_DEPTH: Cell<usize> = const { Cell::new(0) };
    static FOREIGN_DROPS: OwnerDropQueue = OwnerDropQueue::new();
}

pub(crate) struct NativeCallbackGuard {
    counted: bool,
    _owner_thread: PhantomData<Rc<()>>,
}

impl NativeCallbackGuard {
    pub(crate) fn enter() -> Self {
        let counted = NATIVE_CALLBACK_DEPTH
            .try_with(|depth| {
                let Some(next) = depth.get().checked_add(1) else {
                    return false;
                };
                depth.set(next);
                true
            })
            .unwrap_or(false);
        Self {
            counted,
            _owner_thread: PhantomData,
        }
    }
}

impl Drop for NativeCallbackGuard {
    fn drop(&mut self) {
        if self.counted {
            let _ = NATIVE_CALLBACK_DEPTH.try_with(|depth| depth.set(depth.get() - 1));
        }
    }
}

pub(crate) fn is_in_native_callback() -> bool {
    NATIVE_CALLBACK_DEPTH
        .try_with(|depth| depth.get() != 0)
        .unwrap_or(false)
}

struct PendingRetryGuard;

impl PendingRetryGuard {
    fn enter() -> PyResult<Self> {
        PENDING_RETRY_IN_PROGRESS
            .try_with(|busy| {
                if busy.replace(true) {
                    return Err(PyRuntimeError::new_err(
                        "an apartment cleanup retry is already in progress on this thread",
                    ));
                }
                Ok(Self)
            })
            .map_err(|_| {
                PyRuntimeError::new_err("owner-thread pending state is unavailable during teardown")
            })?
    }
}

impl Drop for PendingRetryGuard {
    fn drop(&mut self) {
        let _ = PENDING_RETRY_IN_PROGRESS.try_with(|busy| busy.set(false));
    }
}

fn check_reentrant_uninitialize(operation: &str) -> PyResult<()> {
    let callback_active = NATIVE_CALLBACK_DEPTH
        .try_with(|depth| depth.get() != 0)
        .map_err(|_| {
            PyRuntimeError::new_err(format!(
                "{operation}: owner-thread callback state is unavailable during teardown"
            ))
        })?;
    let final_apartment = if callback_active {
        TOTAL_MANAGED_APARTMENT_DEPTH
            .try_with(|depth| depth.get() <= 1)
            .map_err(|_| {
                PyRuntimeError::new_err(
                    "owner-thread apartment state is unavailable during teardown",
                )
            })?
    } else {
        false
    };
    if final_apartment {
        return Err(PyRuntimeError::new_err(format!(
            "{operation} cannot risk uninitializing the final COM apartment during a synchronous \
             native callback on this thread; retry after the callback and native invocation \
             return. Recover a dropped context with RoApartment.recover_pending() on this thread."
        )));
    }
    Ok(())
}

#[derive(Clone, Default)]
struct WinAppSdkRequestKey {
    major: u32,
    minor: u32,
    version_tag: Option<String>,
    min_version: u64,
    options: u32,
    bootstrap_dll_digest: Option<[u8; 32]>,
}

struct GlobalWinAppSdkState<T> {
    request: WinAppSdkRequestKey,
    active_leases: usize,
    context: Arc<T>,
}

impl<T> GlobalWinAppSdkState<T> {
    fn acquire(&mut self, request: &WinAppSdkRequestKey) -> PyResult<Arc<T>> {
        let active = &self.request;
        let conflict = if active.major != request.major || active.minor != request.minor {
            "version (major/minor)"
        } else if active.version_tag != request.version_tag {
            "version_tag"
        } else if active.min_version != request.min_version {
            "min_version"
        } else if active.options != request.options {
            "options"
        } else if request.bootstrap_dll_digest.is_some()
            && active.bootstrap_dll_digest != request.bootstrap_dll_digest
        {
            "bootstrap_dll_path (Bootstrap DLL selection)"
        } else {
            self.active_leases += 1;
            return Ok(self.context.clone());
        };
        Err(pyo3::exceptions::PyValueError::new_err(format!(
            "Windows App SDK is already initialized with a different {conflict}; call shutdown_winappsdk() first"
        )))
    }
}

enum GlobalWinAppSdkSlot<T> {
    Idle,
    Initializing(ThreadId),
    Active(GlobalWinAppSdkState<T>),
    ShuttingDown(ThreadId),
}

struct GlobalWinAppSdk<T> {
    slot: Mutex<GlobalWinAppSdkSlot<T>>,
    changed: Condvar,
}

// Publish only after native work completes. Errors and unwinds restore Idle.
struct BootstrapTransition<'a, T> {
    sdk: &'a GlobalWinAppSdk<T>,
    next: Option<GlobalWinAppSdkState<T>>,
}

impl<T> Drop for BootstrapTransition<'_, T> {
    fn drop(&mut self) {
        use GlobalWinAppSdkSlot::*;
        *self.sdk.lock() = self.next.take().map_or(Idle, Active);
        self.sdk.changed.notify_all();
    }
}

impl<T> GlobalWinAppSdk<T> {
    const fn new() -> Self {
        Self {
            slot: Mutex::new(GlobalWinAppSdkSlot::Idle),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, GlobalWinAppSdkSlot<T>> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait(&self) {
        use GlobalWinAppSdkSlot::*;
        // The owner may have finished between dropping the lock and detaching.
        drop(
            self.changed
                .wait_while(self.lock(), |slot| {
                    matches!(slot, Initializing(_) | ShuttingDown(_))
                })
                .unwrap_or_else(|e| e.into_inner()),
        );
    }

    fn ready(
        &self,
        mut wait: impl FnMut(&Self),
    ) -> PyResult<MutexGuard<'_, GlobalWinAppSdkSlot<T>>> {
        use GlobalWinAppSdkSlot::*;
        loop {
            let slot = self.lock();
            match &*slot {
                Idle | Active(_) => return Ok(slot),
                Initializing(owner) | ShuttingDown(owner) if *owner == thread::current().id() => {
                    return Err(PyRuntimeError::new_err(
                        "Cannot reenter Windows App SDK initialization or shutdown",
                    ));
                }
                _ => {
                    drop(slot);
                    wait(self);
                }
            }
        }
    }

    fn acquire(
        &self,
        request: WinAppSdkRequestKey,
        initialize: impl FnOnce(&WinAppSdkRequestKey) -> PyResult<T>,
        wait: impl FnMut(&Self),
    ) -> PyResult<Arc<T>> {
        use GlobalWinAppSdkSlot::*;
        let mut slot = self.ready(wait)?;
        if let Active(active) = &mut *slot {
            return active.acquire(&request);
        }
        *slot = Initializing(thread::current().id());
        drop(slot);
        let mut transition = BootstrapTransition {
            sdk: self,
            next: None,
        };
        let context = Arc::new(initialize(&request)?);
        transition.next = Some(GlobalWinAppSdkState {
            request,
            active_leases: 1,
            context: context.clone(),
        });
        Ok(context)
    }

    fn release(
        &self,
        lease: Option<&Arc<T>>,
        wait: impl FnMut(&Self),
        shutdown: impl FnOnce(Option<&T>) -> PyResult<()>,
    ) -> PyResult<()> {
        use GlobalWinAppSdkSlot::*;
        let mut slot = self.ready(wait)?;
        if let Some(lease) = lease {
            let Active(active) = &mut *slot else {
                return Ok(());
            };
            // Stale handles must not release a later initialization, even with the same key.
            if !Arc::ptr_eq(lease, &active.context) {
                return Ok(());
            }
            active.active_leases -= 1;
            if active.active_leases != 0 {
                return Ok(());
            }
        }
        let previous = std::mem::replace(&mut *slot, ShuttingDown(thread::current().id()));
        drop(slot);
        let _transition = BootstrapTransition {
            sdk: self,
            next: None,
        };
        shutdown(match &previous {
            Active(active) => Some(&active.context),
            Idle => None,
            _ => unreachable!(),
        })
    }
}

static WINAPP_SDK: GlobalWinAppSdk<dynwinrt::WinAppSdkContext> = GlobalWinAppSdk::new();

fn shutdown_bootstrap(
    py: Python<'_>,
    lease: Option<&Arc<dynwinrt::WinAppSdkContext>>,
) -> PyResult<()> {
    WINAPP_SDK.release(
        lease,
        |sdk| py.detach(|| sdk.wait()),
        |context| {
            clear_activation_factory_cache_detached(Some(py));
            if let Some(context) = context {
                py.detach(|| context.shutdown())
                    .map_err(map_windows_error)?;
            }
            Ok(())
        },
    )
}

// A discarded handle leaves its lease active until module-level shutdown.
#[pyclass(frozen)]
pub struct WinAppSDKContext {
    context: Arc<dynwinrt::WinAppSdkContext>,
    released: AtomicBool,
}

#[pymethods]
impl WinAppSDKContext {
    /// Return the framework resources.pri path selected by init_winappsdk.
    fn resource_pri_path(&self) -> PyResult<String> {
        if self.is_shutdown() {
            return Err(map_windows_error(windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                "Windows App SDK bootstrap context has been shut down",
            )));
        }
        self.context.resource_pri_path().map_err(map_windows_error)
    }

    /// Return whether this bootstrap context lease has been shut down.
    #[getter]
    fn is_shutdown(&self) -> bool {
        self.released.load(Ordering::Acquire) || self.context.is_shutdown()
    }

    /// Release this lease, shutting down Bootstrap only on the last release.
    ///
    /// Idempotent: subsequent calls on the same context are no-ops.
    fn shutdown(&self, py: Python<'_>) -> PyResult<()> {
        if !self.released.swap(true, Ordering::AcqRel) {
            shutdown_bootstrap(py, Some(&self.context))?;
        }
        Ok(())
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        if slf.borrow(py).is_shutdown() {
            return Err(PyRuntimeError::new_err(
                "Windows App SDK bootstrap context has already been shut down",
            ));
        }
        Ok(slf)
    }

    fn __exit__(
        &self,
        py: Python<'_>,
        _exc_type: &Bound<'_, PyAny>,
        _exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        self.shutdown(py)?;
        Ok(false)
    }
}

#[pyclass]
pub struct RoApartment {
    apartment_type: i32,
    active: bool,
    close_rejected: bool,
    owner_thread: ThreadId,
    foreign_drops: Arc<Mutex<ForeignDropQueue>>,
    cleanup_failed: bool,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn OutputDebugStringA(message: *const u8);
}

fn log_unsafe_apartment_teardown() {
    unsafe {
        OutputDebugStringA(
            b"dynwinrt: retaining an apartment that cannot be safely closed on its owner thread\0"
                .as_ptr(),
        )
    };
}

pub(crate) fn log_unsafe_native_owner_drop() {
    unsafe {
        OutputDebugStringA(
            b"dynwinrt: quarantining a native COM owner without its apartment or Python GIL\0"
                .as_ptr(),
        )
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApartmentCategory {
    Sta,
    Mta,
    Uninitialized,
    Other,
}

impl std::fmt::Display for ApartmentCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sta => f.write_str("STA"),
            Self::Mta => f.write_str("MTA"),
            Self::Uninitialized => f.write_str("uninitialized"),
            Self::Other => f.write_str("another apartment"),
        }
    }
}

#[link(name = "ole32")]
unsafe extern "system" {
    #[link_name = "CoGetApartmentType"]
    fn raw_co_get_apartment_type(
        papttype: *mut APTTYPE,
        paptqualifier: *mut APTTYPEQUALIFIER,
    ) -> windows::core::HRESULT;
}

pub(crate) fn current_apartment_category() -> ApartmentCategory {
    let mut apartment_type = APTTYPE::default();
    let mut qualifier = APTTYPEQUALIFIER::default();
    // Inspect the raw HRESULT directly instead of using windows' CoGetApartmentType().ok(),
    // which constructs windows_core::Error -> GetErrorInfo and clears any unrelated TLS
    // IErrorInfo on an uninitialized thread.
    let hr = unsafe { raw_co_get_apartment_type(&mut apartment_type, &mut qualifier) };
    if hr == S_OK {
        match apartment_type {
            APTTYPE_STA | APTTYPE_MAINSTA => ApartmentCategory::Sta,
            APTTYPE_MTA => ApartmentCategory::Mta,
            APTTYPE_NA => match qualifier {
                APTTYPEQUALIFIER_NA_ON_STA | APTTYPEQUALIFIER_NA_ON_MAINSTA => {
                    ApartmentCategory::Sta
                }
                APTTYPEQUALIFIER_NA_ON_MTA | APTTYPEQUALIFIER_NA_ON_IMPLICIT_MTA => {
                    ApartmentCategory::Mta
                }
                _ => ApartmentCategory::Other,
            },
            _ => ApartmentCategory::Other,
        }
    } else if hr == CO_E_NOTINITIALIZED {
        ApartmentCategory::Uninitialized
    } else {
        ApartmentCategory::Other
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NativeOwner {
    thread: ThreadId,
    apartment: ApartmentCategory,
    sta_epoch: u64,
}

impl NativeOwner {
    pub(crate) fn current() -> Self {
        Self {
            thread: thread::current().id(),
            apartment: current_apartment_category(),
            sta_epoch: current_managed_sta_epoch(),
        }
    }
}

fn thread_is_already_sta() -> bool {
    current_apartment_category() == ApartmentCategory::Sta
}

pub(crate) fn current_managed_sta_epoch() -> u64 {
    TOTAL_MANAGED_APARTMENT_DEPTH
        .try_with(|depth| {
            if depth.get() > 0 {
                MANAGED_STA_EPOCH.get()
            } else {
                0
            }
        })
        .unwrap_or(0)
}

pub(crate) fn total_managed_apartment_depth() -> usize {
    TOTAL_MANAGED_APARTMENT_DEPTH
        .try_with(Cell::get)
        .unwrap_or(0)
}

pub(crate) fn record_shared_apartment_enter(is_sta: bool, was_already_sta: bool) {
    let _ = TOTAL_MANAGED_APARTMENT_DEPTH.try_with(|total| {
        let current = total.get();
        if current == 0 {
            if is_sta && !was_already_sta {
                let epoch = NEXT_STA_EPOCH.get();
                NEXT_STA_EPOCH.set(epoch.checked_add(1).unwrap_or(1));
                MANAGED_STA_EPOCH.set(epoch);
            } else {
                MANAGED_STA_EPOCH.set(0);
            }
        }
        total.set(current + 1);
    });
}

pub(crate) fn record_shared_apartment_leave() {
    let _ = TOTAL_MANAGED_APARTMENT_DEPTH.try_with(|total| {
        let current = total.get();
        if current > 0 {
            let next = current - 1;
            total.set(next);
            if next == 0 {
                MANAGED_STA_EPOCH.set(0);
            }
        }
    });
}

pub(crate) fn current_native_owner_thread(owns_com: bool) -> Option<NativeOwner> {
    owns_com.then(NativeOwner::current)
}

fn apartment_mismatch_error(action: &str, owner: NativeOwner, current: NativeOwner) -> PyErr {
    if owner.apartment != current.apartment {
        PyRuntimeError::new_err(format!(
            "{action} requires its owning COM apartment (thread apartment changed from {} to {})",
            owner.apartment, current.apartment
        ))
    } else {
        PyRuntimeError::new_err(format!(
            "{action} requires its owning COM apartment (thread entered a different STA)"
        ))
    }
}

pub(crate) fn ensure_native_access_thread_for(
    owner: Option<NativeOwner>,
    release_any_thread: bool,
    name: &str,
    current: Option<NativeOwner>,
) -> PyResult<()> {
    if !release_any_thread && let Some(owner) = owner {
        let current = current.expect("current NativeOwner must be probed before checking owner");
        if owner.thread != current.thread {
            return Err(PyRuntimeError::new_err(format!(
                "{name} requires its owning COM apartment thread"
            )));
        }
        if owner.apartment != current.apartment || owner.sta_epoch != current.sta_epoch {
            return Err(apartment_mismatch_error(name, owner, current));
        }
    }
    Ok(())
}

pub(crate) fn ensure_native_access_thread(
    owner: Option<NativeOwner>,
    release_any_thread: bool,
    name: &str,
) -> PyResult<()> {
    if !release_any_thread && owner.is_some() {
        ensure_native_access_thread_for(owner, false, name, Some(NativeOwner::current()))?;
    }
    Ok(())
}

pub(crate) fn ensure_native_owner_thread_for(
    owner: Option<NativeOwner>,
    release_any_thread: bool,
    name: &str,
    current: Option<NativeOwner>,
) -> PyResult<()> {
    if !release_any_thread && let Some(owner) = owner {
        let current = current.expect("current NativeOwner must be probed before checking owner");
        if owner.thread != current.thread {
            return Err(PyRuntimeError::new_err(format!(
                "{name}.release() must run on its owning COM apartment thread"
            )));
        }
        if owner.apartment != current.apartment || owner.sta_epoch != current.sta_epoch {
            return Err(apartment_mismatch_error(
                &format!("{name}.release()"),
                owner,
                current,
            ));
        }
    }
    Ok(())
}

pub(crate) fn ensure_native_owner_thread(
    owner: Option<NativeOwner>,
    release_any_thread: bool,
    name: &str,
) -> PyResult<()> {
    if !release_any_thread && owner.is_some() {
        ensure_native_owner_thread_for(owner, false, name, Some(NativeOwner::current()))?;
    }
    Ok(())
}

pub(crate) fn python_gil_held() -> bool {
    #[cfg(not(Py_LIMITED_API))]
    unsafe {
        pyo3::ffi::PyGILState_Check() != 0
    }
    #[cfg(Py_LIMITED_API)]
    {
        // The atexit drain still holds the GIL after closing the callback gate.
        // Never acquire it to probe ownership: its owner may be waiting for this drop.
        crate::abi3::API
            .gil_check
            .is_some_and(|check| unsafe { check() != 0 })
    }
}

pub(crate) fn python_gil_usable() -> bool {
    !python_is_finalizing()
        && unsafe { pyo3::ffi::Py_IsInitialized() != 0 }
        && python_gil_held()
        && Python::try_attach(|_| ()).is_some()
}

pub(crate) fn must_quarantine_owner(owner: Option<NativeOwner>, release_any_thread: bool) -> bool {
    owner.is_some()
        && ((!release_any_thread && owner != Some(NativeOwner::current())) || !python_gil_usable())
}

/// Explicit COM ownership state for managed Python handles.
///
/// Agile COM objects (`NativeOwnership::Agile`) avoid calling `CoGetApartmentType()`
/// (`NativeOwner::current()`) at wrapper creation while still quarantining drops
/// during Python finalization or when `!python_gil_usable()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeOwnership {
    None,
    Agile,
    ThreadBound(NativeOwner),
}

impl NativeOwnership {
    #[inline]
    pub(crate) fn owns_com(self) -> bool {
        !matches!(self, Self::None)
    }

    #[inline]
    pub(crate) fn thread_owner(self) -> Option<NativeOwner> {
        match self {
            Self::ThreadBound(owner) => Some(owner),
            Self::None | Self::Agile => None,
        }
    }

    #[inline]
    fn from_option_and_agility(owner: Option<NativeOwner>, agile: bool) -> Self {
        match owner {
            None => Self::None,
            Some(_) if agile => Self::Agile,
            Some(owner) => Self::ThreadBound(owner),
        }
    }
}

pub(crate) fn must_quarantine_ownership(
    ownership: NativeOwnership,
    release_any_thread: bool,
) -> bool {
    match ownership {
        NativeOwnership::None => false,
        NativeOwnership::Agile => !release_any_thread || !python_gil_usable(),
        NativeOwnership::ThreadBound(owner) => {
            (!release_any_thread && owner != NativeOwner::current()) || !python_gil_usable()
        }
    }
}

// ======================================================================
// Thread-local apartment-scoped activation factory cache
// ======================================================================

const ACTIVATION_FACTORY_CACHE_CAP: usize = 256;

#[derive(Clone)]
struct CachedFactoryEntry {
    iid: GUID,
    factory: Arc<dynwinrt::ComObject>,
    is_agile: bool,
    identity_raw: Option<usize>,
}

struct ApartmentFactoryCache {
    owner: Option<NativeOwner>,
    by_class: HashMap<String, Vec<CachedFactoryEntry>>,
    insertion_order: VecDeque<(String, GUID)>,
    total_entries: usize,
}

impl ApartmentFactoryCache {
    fn new() -> Self {
        Self {
            owner: None,
            by_class: HashMap::new(),
            insertion_order: VecDeque::new(),
            total_entries: 0,
        }
    }

    fn take_all(&mut self) -> (Option<NativeOwner>, Vec<(Arc<dynwinrt::ComObject>, bool)>) {
        let owner = self.owner.take();
        let by_class = std::mem::take(&mut self.by_class);
        self.insertion_order.clear();
        self.total_entries = 0;
        let mut taken = Vec::new();
        for (_, entries) in by_class {
            for entry in entries {
                taken.push((entry.factory, entry.is_agile));
            }
        }
        (owner, taken)
    }

    fn insert_bounded(
        &mut self,
        class_name: String,
        entry: CachedFactoryEntry,
    ) -> Option<(Arc<dynwinrt::ComObject>, bool)> {
        let iid = entry.iid;
        if let Some(list) = self.by_class.get_mut(&class_name)
            && let Some(existing) = list.iter_mut().find(|e| e.iid == iid)
        {
            let old = std::mem::replace(existing, entry);
            return Some((old.factory, old.is_agile));
        }

        let mut evicted = None;
        while self.total_entries >= ACTIVATION_FACTORY_CACHE_CAP {
            let Some((old_class, old_iid)) = self.insertion_order.pop_front() else {
                break;
            };
            let mut remove_bucket = false;
            if let Some(list) = self.by_class.get_mut(&old_class) {
                if let Some(pos) = list.iter().position(|e| e.iid == old_iid) {
                    let removed = list.remove(pos);
                    self.total_entries -= 1;
                    evicted = Some((removed.factory, removed.is_agile));
                }
                remove_bucket = list.is_empty();
            }
            if remove_bucket {
                self.by_class.remove(&old_class);
            }
            if evicted.is_some() {
                break;
            }
        }

        self.insertion_order.push_back((class_name.clone(), iid));
        self.by_class.entry(class_name).or_default().push(entry);
        self.total_entries += 1;
        evicted
    }
}

impl Drop for ApartmentFactoryCache {
    fn drop(&mut self) {
        if self.by_class.is_empty() {
            return;
        }
        let (owner, entries) = self.take_all();
        let shutting_down = PYTHON_SHUTTING_DOWN.load(Ordering::Acquire)
            || INTERPRETER_ATEXIT_FINALIZING.load(Ordering::Acquire)
            || python_is_finalizing();
        for (factory, is_agile) in entries {
            let quarantine = shutting_down || (!is_agile && owner != Some(NativeOwner::current()));
            if quarantine {
                std::mem::forget(factory);
            }
        }
    }
}

thread_local! {
    static APARTMENT_FACTORY_CACHE: RefCell<ApartmentFactoryCache> =
        RefCell::new(ApartmentFactoryCache::new());
}

pub(crate) fn cached_activation_factories() -> usize {
    APARTMENT_FACTORY_CACHE
        .try_with(|cell| cell.try_borrow().map_or(0, |cache| cache.total_entries))
        .unwrap_or(0)
}

// Called only while detached on the invoking OS thread. No TLS borrow
// survives activation, release, or the subsequent native call.
fn cached_factory(class_str: &str, target_iid: GUID) -> dynwinrt::Result<CachedFactoryEntry> {
    let current_owner = NativeOwner::current();

    let (stale, hit) = APARTMENT_FACTORY_CACHE
        .try_with(|cell| {
            let mut cache = cell.borrow_mut();
            if cache.owner.is_some() && cache.owner != Some(current_owner) {
                return (Some(cache.take_all()), None);
            }
            if cache.owner == Some(current_owner)
                && let Some(list) = cache.by_class.get(class_str)
                && let Some(entry) = list.iter().find(|e| e.iid == target_iid)
            {
                return (None, Some(entry.clone()));
            }
            (None, None)
        })
        .unwrap_or((None, None));

    if let Some((old_owner, entries)) = stale {
        dispose_factory_entries(FactoryRelease::Detached, old_owner, entries);
    }

    if let Some(entry) = hit {
        return Ok(entry);
    }

    let hs = HSTRING::from(class_str);
    let raw_factory = WINUI_MODULES.activation_factory(&hs)?;
    let base = raw_factory.as_object().ok_or_else(|| {
        dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(E_POINTER))
    })?;
    let queried = dynwinrt::ComObject::query_interface(&base, &target_iid)?;
    let is_agile = queried.cast::<windows::core::imp::IAgileObject>().is_ok();
    let identity_raw = queried
        .cast::<IUnknown>()
        .ok()
        .map(|unk| unk.as_raw() as usize)
        .filter(|&addr| addr != 0);
    let entry = CachedFactoryEntry {
        iid: target_iid,
        factory: Arc::new(queried),
        is_agile,
        identity_raw,
    };

    // Probe `NativeOwner::current()` AFTER `activation_factory` so an
    // initially uninitialized thread records its active implicit MTA.
    let post_owner = NativeOwner::current();
    if !PYTHON_SHUTTING_DOWN.load(Ordering::Acquire)
        && !INTERPRETER_ATEXIT_FINALIZING.load(Ordering::Acquire)
        && !python_is_finalizing()
    {
        let (stale_after, evicted) = APARTMENT_FACTORY_CACHE
            .try_with(|cell| {
                let mut cache = cell.borrow_mut();
                let stale_after = if cache.owner.is_some() && cache.owner != Some(post_owner) {
                    Some(cache.take_all())
                } else {
                    None
                };
                cache.owner = Some(post_owner);
                let evicted = cache.insert_bounded(class_str.to_owned(), entry.clone());
                (stale_after, evicted)
            })
            .unwrap_or((None, None));
        if let Some((old_owner, entries)) = stale_after {
            dispose_factory_entries(FactoryRelease::Detached, old_owner, entries);
        }
        if let Some(evicted_entry) = evicted {
            dispose_factory_entries(
                FactoryRelease::Detached,
                Some(post_owner),
                vec![evicted_entry],
            );
        }
    }
    Ok(entry)
}

enum FactoryRelease<'py> {
    Detached,
    Drain(Option<Python<'py>>),
}

fn dispose_factory_entries(
    release: FactoryRelease<'_>,
    owner: Option<NativeOwner>,
    entries: Vec<(Arc<dynwinrt::ComObject>, bool)>,
) {
    if entries.is_empty() {
        return;
    }
    let mut to_release = Vec::with_capacity(entries.len());
    for (factory, is_agile) in entries {
        // An intentional detach is not a failed attempt to attach at teardown:
        // PyGILState_Check would quarantine every eviction during a native call.
        let quarantine = match release {
            FactoryRelease::Detached => {
                interpreter_shutting_down() || (!is_agile && owner != Some(NativeOwner::current()))
            }
            FactoryRelease::Drain(_) => must_quarantine_owner(owner, is_agile),
        };
        if quarantine {
            std::mem::forget(factory);
            log_unsafe_native_owner_drop();
        } else {
            to_release.push(factory);
        }
    }
    if !to_release.is_empty() {
        if let FactoryRelease::Drain(Some(py)) = release {
            detach_native(py, to_release, drop);
        } else {
            drop(to_release);
        }
    }
}

pub(crate) fn clear_activation_factory_cache_detached(py: Option<Python<'_>>) {
    let taken = APARTMENT_FACTORY_CACHE
        .try_with(|cell| {
            let mut cache = cell.borrow_mut();
            if cache.by_class.is_empty() {
                cache.owner = None;
                return None;
            }
            Some(cache.take_all())
        })
        .unwrap_or(None);
    if let Some((owner, entries)) = taken {
        dispose_factory_entries(FactoryRelease::Drain(py), owner, entries);
    }
}

fn managed_apartment_depth() -> usize {
    MANAGED_APARTMENT_DEPTH.with(Cell::get)
}

fn enter_managed_apartment(apartment_type: i32) -> PyResult<()> {
    MANAGED_APARTMENT_DEPTH.try_with(|_| ()).map_err(|_| {
        PyRuntimeError::new_err("owner-thread apartment state is unavailable during teardown")
    })?;
    let init_type = ro_init_type(apartment_type);
    // Distinguish entering a brand-new STA from nesting onto an already-active
    // external or outer STA (where RoInitialize returns S_FALSE).
    let was_already_sta = init_type == RO_INIT_SINGLETHREADED && thread_is_already_sta();
    unsafe { RoInitialize(init_type) }.map_err(map_windows_error)?;
    record_shared_apartment_enter(init_type == RO_INIT_SINGLETHREADED, was_already_sta);
    MANAGED_APARTMENT_DEPTH.with(|depth| {
        depth.set(depth.get() + 1);
    });
    Ok(())
}

fn leave_managed_apartment_with_drain(
    operation: &str,
    drain: impl FnOnce() -> PyResult<()>,
) -> PyResult<()> {
    check_reentrant_uninitialize(operation)?;
    let depth = managed_apartment_depth();
    if depth == 0 {
        return Err(PyRuntimeError::new_err(
            "no successful dynwinrt RoInitialize call remains on this thread",
        ));
    }
    if total_managed_apartment_depth() == 1 {
        drain()?;
        // Clear any remaining cached factories (including any populated during
        // teardown hooks or test-only custom drains) deterministically BEFORE
        // `RoUninitialize()`.
        let cleared_detached =
            Python::try_attach(|py| clear_activation_factory_cache_detached(Some(py))).is_some();
        if !cleared_detached {
            clear_activation_factory_cache_detached(None);
        }
    }
    // Releasing an owner can run Python finalizers that successfully initialize again.
    MANAGED_APARTMENT_DEPTH.with(|state| {
        state.set(state.get() - 1);
    });
    record_shared_apartment_leave();
    unsafe { windows::Win32::System::WinRT::RoUninitialize() };
    Ok(())
}

fn drain_winrt_apartment_owners(py: Python<'_>) -> PyResult<bool> {
    let owner = NativeOwner::current();
    // Deterministically clear cached activation factories before draining
    // apartment owners and before CoUninitialize/RoUninitialize.
    clear_activation_factory_cache_detached(Some(py));
    let drained_before = crate::async_runtime::drain_pending_cancelled_for_owner(
        py,
        owner,
        crate::async_runtime::DEFAULT_CANCEL_DRAIN_TIMEOUT,
    )?;
    let drained_registry = py
        .import("dynwinrt.dynwinrt")?
        .getattr("_dynwinrt_drain_apartment_owners")?
        .call0()?
        .is_truthy()?;
    clear_activation_factory_cache_detached(Some(py));
    let drained_after = crate::async_runtime::drain_pending_cancelled_for_owner(
        py,
        owner,
        crate::async_runtime::DEFAULT_CANCEL_DRAIN_TIMEOUT,
    )?;
    Ok(drained_before || drained_registry || drained_after)
}

thread_local! {
    static SHARED_APARTMENT_DRAIN_IN_PROGRESS: Cell<bool> = const { Cell::new(false) };
}

struct SharedApartmentDrainGuard;

impl Drop for SharedApartmentDrainGuard {
    fn drop(&mut self) {
        let _ = SHARED_APARTMENT_DRAIN_IN_PROGRESS.try_with(|flag| flag.set(false));
    }
}

/// Quiescent fixed-point final teardown across both Classic COM and WinRT
/// apartment registries so objects spawned in one registry while draining the
/// other are also drained before `CoUninitialize()` / `RoUninitialize()`.
pub(crate) fn drain_all_shared_apartment_owners(py: Python<'_>) -> PyResult<()> {
    let already_draining = SHARED_APARTMENT_DRAIN_IN_PROGRESS
        .try_with(|flag| flag.replace(true))
        .unwrap_or(false);
    if already_draining {
        return Err(PyRuntimeError::new_err(
            "COM/WinRT apartment teardown cannot be reentered on the same thread",
        ));
    }
    let _guard = SharedApartmentDrainGuard;
    for _ in 0..1024 {
        let drained_com = crate::com::drain_all_com_apartment_state(py)?;
        let drained_winrt = drain_winrt_apartment_owners(py)?;
        if !drained_com && !drained_winrt {
            return Ok(());
        }
    }
    Err(PyRuntimeError::new_err(
        "COM apartment cleanup did not settle across Classic COM and WinRT registries; retry on the owner thread.",
    ))
}

fn drain_apartment_owners(py: Python<'_>) -> PyResult<()> {
    drain_all_shared_apartment_owners(py)
}

fn leave_managed_apartment(py: Python<'_>, operation: &str) -> PyResult<()> {
    leave_managed_apartment_with_drain(operation, || drain_apartment_owners(py))
}

#[cfg(test)]
pub(crate) fn test_ro_uninitialize_with_cancelled_drain(py: Python<'_>) -> PyResult<()> {
    let depth = MANUAL_APARTMENT_DEPTH.with(Cell::get);
    if depth == 0 {
        return Err(PyRuntimeError::new_err(
            "ro_uninitialize() requires a successful ro_initialize() on this thread",
        ));
    }
    MANUAL_APARTMENT_DEPTH.with(|state| state.set(depth - 1));
    let result = leave_managed_apartment_with_drain("ro_uninitialize()", || {
        crate::async_runtime::drain_pending_cancelled_for_owner(
            py,
            NativeOwner::current(),
            std::time::Duration::from_millis(50),
        )
        .map(|_| ())
    });
    if result.is_err() {
        MANUAL_APARTMENT_DEPTH.with(|state| state.set(state.get() + 1));
    }
    result
}

/// `apartment_type` used when Python omits it: the multithreaded apartment.
const DEFAULT_APARTMENT_TYPE: i32 = RO_INIT_MULTITHREADED.0;

/// Module constants naming the `apartment_type` values Python passes to
/// `RoApartment(...)` and `ro_initialize(...)`.
pub(crate) const APARTMENT_TYPE_CONSTANTS: [(&str, RO_INIT_TYPE); 2] = [
    ("RO_INIT_SINGLETHREADED", RO_INIT_SINGLETHREADED),
    ("RO_INIT_MULTITHREADED", RO_INIT_MULTITHREADED),
];

/// The `RoInitialize` model for a Python `apartment_type`. Values other than
/// `RO_INIT_SINGLETHREADED` keep their historical multithreaded meaning.
fn ro_init_type(apartment_type: i32) -> RO_INIT_TYPE {
    if apartment_type == RO_INIT_SINGLETHREADED.0 {
        RO_INIT_SINGLETHREADED
    } else {
        RO_INIT_MULTITHREADED
    }
}

impl RoApartment {
    fn enqueue_owner_recovery(&self) -> (bool, bool) {
        let (mut queue, poisoned) = lock_foreign_drops(&self.foreign_drops);
        if queue.owner_alive {
            queue.pending.push(PendingApartment {
                apartment_type: self.apartment_type,
                retry_cleanup: self.cleanup_failed,
            });
            (true, poisoned)
        } else {
            (false, poisoned)
        }
    }

    fn check_owner_thread(&self, operation: &str) -> PyResult<()> {
        if thread::current().id() != self.owner_thread {
            return Err(PyRuntimeError::new_err(format!(
                "{operation} must run on the OS thread where RoApartment was created; \
                 its initializing thread and apartment are unchanged. Retry on that owner thread, or recover a \
                 guard dropped on another thread with RoApartment.recover_pending()."
            )));
        }
        Ok(())
    }

    fn initialize(&mut self) -> PyResult<()> {
        self.check_owner_thread("RoApartment.__enter__()")?;
        if self.active {
            return Err(PyRuntimeError::new_err(
                "the COM apartment context is already active",
            ));
        }
        enter_managed_apartment(self.apartment_type)?;
        self.active = true;
        self.close_rejected = false;
        self.cleanup_failed = false;
        Ok(())
    }

    fn finish_with_drain(
        &mut self,
        operation: &str,
        drain: impl FnOnce() -> PyResult<()>,
    ) -> PyResult<()> {
        self.check_owner_thread(operation)?;
        if !self.active {
            return Ok(());
        }
        if let Err(error) = check_reentrant_uninitialize(operation) {
            self.close_rejected = true;
            return Err(error);
        }
        self.close_rejected = false;
        if let Err(error) = leave_managed_apartment_with_drain(operation, drain) {
            self.cleanup_failed = true;
            return Err(error);
        }
        self.active = false;
        self.cleanup_failed = false;
        Ok(())
    }

    fn finish(&mut self, py: Python<'_>, operation: &str) -> PyResult<()> {
        self.finish_with_drain(operation, || drain_apartment_owners(py))
    }

    #[cfg(test)]
    fn uninitialize(&mut self, operation: &str) -> PyResult<()> {
        self.finish_with_drain(operation, || Ok(()))
    }
}

impl Drop for RoApartment {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        if thread::current().id() != self.owner_thread {
            let (queued, poisoned) = self.enqueue_owner_recovery();
            self.active = false;
            if poisoned {
                native_apartment_diagnostic(
                    "RoApartment owner-thread pending state was poisoned; its native \
                     initialization remains recoverable on the owner thread.",
                );
            }
            let message = if queued {
                "RoApartment was dropped on a different OS thread; its COM apartment remains \
                 active on the creating thread. Call RoApartment.recover_pending().close() \
                 there after native calls and retained references have been released."
            } else {
                "RoApartment was dropped after its owner OS thread exited; its COM apartment \
                 cannot be recovered on a different thread."
            };
            native_apartment_diagnostic(message);
            return;
        }
        let gil_usable = python_gil_usable();
        if !gil_usable {
            log_unsafe_apartment_teardown();
        }
        if !self.close_rejected
            && !self.cleanup_failed
            && gil_usable
            && check_reentrant_uninitialize("RoApartment.close()").is_ok()
            && Python::try_attach(|py| match self.finish(py, "RoApartment.close()") {
                Ok(()) => true,
                Err(error) => {
                    if !self.close_rejected {
                        error.write_unraisable(py, None);
                    }
                    false
                }
            }) == Some(true)
        {
            return;
        }
        self.active = false;
        if self.cleanup_failed {
            if PENDING_APARTMENT_CLOSES
                .try_with(|pending| {
                    pending
                        .try_borrow_mut()
                        .map(|mut pending| pending.push(self.apartment_type))
                })
                .is_ok_and(|result| result.is_ok())
            {
                return;
            }
        } else if CALLBACK_PENDING_APARTMENTS
            .try_with(|pending| {
                pending
                    .try_borrow_mut()
                    .map(|mut pending| pending.push(self.apartment_type))
            })
            .is_ok_and(|result| result.is_ok())
        {
            if !self.close_rejected {
                native_apartment_diagnostic(
                    "RoApartment was dropped during a synchronous native callback or without \
                     a usable Python GIL; its COM apartment remains active. Call \
                     RoApartment.recover_pending().close() on this thread after the native call.",
                );
            }
            return;
        }
        let (queued, poisoned) = self.enqueue_owner_recovery();
        if poisoned {
            native_apartment_diagnostic("RoApartment owner-thread pending queue was poisoned");
        }
        if queued {
            native_apartment_diagnostic(
                "RoApartment owner-thread pending state is unavailable; native initialization \
                 remains recoverable with RoApartment.recover_pending()",
            );
        } else {
            native_apartment_diagnostic(
                "RoApartment owner-thread state and recovery queue were unavailable during \
                 teardown; native uninitialization was not attempted",
            );
        }
    }
}

#[pymethods]
impl RoApartment {
    #[new]
    #[pyo3(signature = (apartment_type=None))]
    fn new(apartment_type: Option<i32>) -> PyResult<Self> {
        MANAGED_APARTMENT_DEPTH.try_with(|_| ()).map_err(|_| {
            PyRuntimeError::new_err(
                "RoApartment cannot be created after its owner-thread state was destroyed",
            )
        })?;
        let foreign_drops = FOREIGN_DROPS
            .try_with(|queue| queue.0.clone())
            .map_err(|_| {
                PyRuntimeError::new_err(
                    "RoApartment cannot be created after its owner-thread state was destroyed",
                )
            })?;
        Ok(Self {
            apartment_type: apartment_type.unwrap_or(DEFAULT_APARTMENT_TYPE),
            active: false,
            close_rejected: false,
            owner_thread: thread::current().id(),
            foreign_drops,
            cleanup_failed: false,
        })
    }

    fn __enter__(mut slf: PyRefMut<'_, Self>) -> PyResult<PyRefMut<'_, Self>> {
        slf.initialize()?;
        Ok(slf)
    }

    fn __exit__(
        &mut self,
        _exc_type: &Bound<'_, PyAny>,
        _exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let py = _exc_type.py();
        match self.finish(py, "RoApartment.__exit__()") {
            Ok(()) => Ok(false),
            Err(cleanup_error) if !_exc_value.is_none() => {
                py.import("dynwinrt.dynwinrt")?
                    .getattr("_dynwinrt_append_exception_cause")?
                    .call1((_exc_value, cleanup_error.value(py)))?;
                Ok(false)
            }
            Err(cleanup_error) => Err(cleanup_error),
        }
    }

    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        self.finish(py, "RoApartment.close()")
    }

    #[staticmethod]
    fn recover_pending() -> PyResult<Self> {
        let callback_active = NATIVE_CALLBACK_DEPTH
            .try_with(|depth| depth.get() != 0)
            .map_err(|_| {
                PyRuntimeError::new_err(
                    "owner-thread callback state is unavailable during teardown",
                )
            })?;
        if callback_active {
            return Err(PyRuntimeError::new_err(
                "recover_pending() must be called on the owner thread after the synchronous \
                 native callback and invocation return",
            ));
        }
        if PENDING_RETRY_IN_PROGRESS.try_with(Cell::get).map_err(|_| {
            PyRuntimeError::new_err("owner-thread pending state is unavailable during teardown")
        })? {
            return Err(PyRuntimeError::new_err(
                "an apartment cleanup retry is already in progress on this thread",
            ));
        }
        let foreign_drops = FOREIGN_DROPS
            .try_with(|queue| queue.0.clone())
            .map_err(|_| {
                PyRuntimeError::new_err(
                    "owner-thread apartment recovery queue is unavailable during teardown",
                )
            })?;
        let local = CALLBACK_PENDING_APARTMENTS
            .try_with(|state| -> PyResult<Option<i32>> {
                let mut state = state.try_borrow_mut().map_err(|_| {
                    PyRuntimeError::new_err("owner-thread apartment state is already in use")
                })?;
                Ok(state.pop())
            })
            .map_err(|_| {
                PyRuntimeError::new_err(
                    "owner-thread apartment state is unavailable during teardown",
                )
            })??;
        let pending = match local {
            Some(apartment_type) => PendingApartment {
                apartment_type,
                retry_cleanup: false,
            },
            None => {
                let (pending, poisoned) = {
                    let (mut queue, poisoned) = lock_foreign_drops(&foreign_drops);
                    (queue.pending.pop(), poisoned)
                };
                if poisoned {
                    native_apartment_diagnostic(
                        "RoApartment owner-thread pending state was poisoned; recovering its \
                         native initialization before any COM uninitialization.",
                    );
                }
                match pending {
                    Some(pending) => pending,
                    None => {
                        let cleanup_pending = PENDING_APARTMENT_CLOSES
                            .try_with(|state| {
                                state
                                    .try_borrow_mut()
                                    .map(|mut state| state.pop())
                                    .map_err(|_| {
                                        PyRuntimeError::new_err(
                                            "owner-thread pending state is already in use",
                                        )
                                    })
                            })
                            .map_err(|_| {
                                PyRuntimeError::new_err(
                                    "owner-thread pending state is unavailable during teardown",
                                )
                            })??
                            .ok_or_else(|| {
                                PyRuntimeError::new_err(
                                    "no dropped RoApartment is pending on this thread",
                                )
                            })?;
                        PendingApartment {
                            apartment_type: cleanup_pending,
                            retry_cleanup: true,
                        }
                    }
                }
            }
        };
        Ok(Self {
            apartment_type: pending.apartment_type,
            active: true,
            close_rejected: false,
            cleanup_failed: pending.retry_cleanup,
            owner_thread: thread::current().id(),
            foreign_drops,
        })
    }

    fn __repr__(&self) -> PyResult<String> {
        self.check_owner_thread("RoApartment.__repr__()")?;
        Ok(format!(
            "RoApartment(apartment_type={}, active={})",
            self.apartment_type, self.active
        ))
    }
}

/// Register a directory to search for regfree WinRT component DLLs during
/// activation fallback (`DllGetActivationFactory`).
///
/// Registration is process-wide and irreversible (unlike `os.add_dll_directory()`,
/// which returns a removable cookie). Duplicate directories are ignored.
#[pyfunction]
pub fn add_component_dll_directory(py: Python<'_>, path: &Bound<'_, PyAny>) -> PyResult<()> {
    let path_obj = py.import("os")?.call_method1("fspath", (path,))?;
    let path_str: String = path_obj.extract().map_err(|_| {
        PyTypeError::new_err("add_component_dll_directory() path must be a str or os.PathLike[str]")
    })?;
    dynwinrt::add_component_dll_directory(&path_str).map_err(|error| {
        use windows::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_DIRECTORY, ERROR_FILE_NOT_FOUND, ERROR_INVALID_NAME,
            ERROR_INVALID_PARAMETER, ERROR_PATH_NOT_FOUND,
        };
        use windows::core::HRESULT;
        let code = error.code();
        if code == HRESULT::from_win32(ERROR_INVALID_PARAMETER.0)
            || code == HRESULT::from_win32(ERROR_INVALID_NAME.0)
        {
            pyo3::exceptions::PyValueError::new_err(error.message())
        } else if code == HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0)
            || code == HRESULT::from_win32(ERROR_PATH_NOT_FOUND.0)
        {
            pyo3::exceptions::PyFileNotFoundError::new_err(error.message())
        } else if code == HRESULT::from_win32(ERROR_DIRECTORY.0) {
            pyo3::exceptions::PyNotADirectoryError::new_err(error.message())
        } else if code == HRESULT::from_win32(ERROR_ACCESS_DENIED.0) {
            pyo3::exceptions::PyPermissionError::new_err(error.message())
        } else {
            map_windows_error(error)
        }
    })
}

fn parse_winappsdk_min_version(value: &Bound<'_, PyAny>) -> PyResult<u64> {
    use pyo3::exceptions::PyValueError;
    use pyo3::ffi;
    use pyo3::types::{PyBool, PyString, PyTuple};

    if value.is_instance_of::<PyBool>() {
        return Err(PyTypeError::new_err(
            "min_version must be an int, a 'major.minor.build.revision' str, or a 4-tuple of ints, not bool",
        ));
    }
    if let Ok(text) = value.cast::<PyString>() {
        let s = text.to_str()?;
        return dynwinrt::parse_package_version(s)
            .map_err(|error| PyValueError::new_err(error.message()));
    }
    if unsafe { ffi::PyIndex_Check(value.as_ptr()) } != 0 {
        let ptr = unsafe { ffi::PyNumber_Index(value.as_ptr()) };
        let index = unsafe { Bound::from_owned_ptr_or_err(value.py(), ptr) }?;
        return index.extract::<u64>().map_err(|_| {
            PyOverflowError::new_err(
                "min_version integer must fit in an unsigned 64-bit PACKAGE_VERSION (0..=2**64-1)",
            )
        });
    }
    if let Ok(tuple) = value.cast::<PyTuple>() {
        if tuple.len() != 4 {
            return Err(PyValueError::new_err(
                "min_version tuple must have exactly 4 components: (major, minor, build, revision)",
            ));
        }
        let mut parts = [0u16; 4];
        for (idx, item) in tuple.iter().enumerate() {
            if item.is_instance_of::<PyBool>() || unsafe { ffi::PyIndex_Check(item.as_ptr()) } == 0
            {
                return Err(PyTypeError::new_err(
                    "min_version tuple components must be integers (0..=65535), not bool",
                ));
            }
            let ptr = unsafe { ffi::PyNumber_Index(item.as_ptr()) };
            let index = unsafe { Bound::from_owned_ptr_or_err(value.py(), ptr) }?;
            parts[idx] = index.extract::<u16>().map_err(|_| {
                PyOverflowError::new_err("min_version tuple components must be between 0 and 65535")
            })?;
        }
        return Ok(dynwinrt::pack_package_version(
            parts[0], parts[1], parts[2], parts[3],
        ));
    }
    Err(PyTypeError::new_err(
        "min_version must be None, an int, a 'major.minor.build.revision' str, or a 4-tuple of ints",
    ))
}

fn parse_winappsdk_options(value: &Bound<'_, PyAny>) -> PyResult<u32> {
    use pyo3::ffi;
    use pyo3::types::PyBool;

    if value.is_instance_of::<PyBool>() {
        return Err(PyTypeError::new_err(
            "options must be an integer or WinAppSDKInitializeOptions flag, not bool",
        ));
    }
    if unsafe { ffi::PyIndex_Check(value.as_ptr()) } == 0 {
        return Err(PyTypeError::new_err(
            "options must be an integer or WinAppSDKInitializeOptions flag",
        ));
    }
    let ptr = unsafe { ffi::PyNumber_Index(value.as_ptr()) };
    let index = unsafe { Bound::from_owned_ptr_or_err(value.py(), ptr) }?;
    index.extract::<u32>().map_err(|_| {
        PyOverflowError::new_err("options must fit in an unsigned 32-bit flag mask (0..=2**32-1)")
    })
}

#[pyfunction]
#[pyo3(signature = (major, minor, *, version_tag=None, min_version=None, options=None, bootstrap_dll_path=None))]
pub fn init_winappsdk(
    py: Python<'_>,
    major: u32,
    minor: u32,
    version_tag: Option<String>,
    min_version: Option<&Bound<'_, PyAny>>,
    options: Option<&Bound<'_, PyAny>>,
    bootstrap_dll_path: Option<String>,
) -> PyResult<WinAppSDKContext> {
    let min_version = match min_version {
        Some(value) if !value.is_none() => Some(parse_winappsdk_min_version(value)?),
        _ => None,
    };
    let options_flags = match options {
        Some(value) if !value.is_none() => parse_winappsdk_options(value)?,
        _ => dynwinrt::WinAppSdkInitializeOptions::NONE,
    };
    let (bootstrap_dll_path, bootstrap_dll_digest) = py.detach(move || -> std::io::Result<_> {
        let Some(path) = bootstrap_dll_path else {
            return Ok((None, None));
        };
        let path = std::fs::canonicalize(path)?;
        let mut file = std::fs::File::open(&path)?;
        let mut digest = Sha256::new();
        std::io::copy(&mut file, &mut digest)?;
        Ok((
            Some(path.to_string_lossy().into_owned()),
            Some(digest.finalize().into()),
        ))
    })?;
    let request = WinAppSdkRequestKey {
        major,
        minor,
        version_tag: version_tag.filter(|tag| !tag.is_empty()),
        min_version: min_version.unwrap_or(0),
        options: options_flags,
        bootstrap_dll_digest,
    };
    let context = WINAPP_SDK.acquire(
        request,
        |request| {
            py.detach(move || {
                dynwinrt::initialize_winappsdk_with_options(dynwinrt::WinAppSdkBootstrapOptions {
                    major_version: request.major,
                    minor_version: request.minor,
                    version_tag: request.version_tag.clone(),
                    min_version: Some(request.min_version),
                    options: request.options,
                    bootstrap_dll_path,
                    ..Default::default()
                })
            })
            .map_err(map_windows_error)
        },
        |sdk| py.detach(|| sdk.wait()),
    )?;
    Ok(WinAppSDKContext {
        context,
        released: AtomicBool::new(false),
    })
}

/// Shut down the shared Windows App SDK bootstrap and invalidate all outstanding leases.
#[pyfunction]
pub fn shutdown_winappsdk(py: Python<'_>) -> PyResult<()> {
    shutdown_bootstrap(py, None)
}

#[pyfunction]
pub fn ro_initialize(apartment_type: Option<i32>) -> PyResult<()> {
    enter_managed_apartment(apartment_type.unwrap_or(DEFAULT_APARTMENT_TYPE))?;
    MANUAL_APARTMENT_DEPTH.with(|depth| depth.set(depth.get() + 1));
    Ok(())
}

#[pyfunction]
pub fn ro_uninitialize(py: Python<'_>) -> PyResult<()> {
    let depth = MANUAL_APARTMENT_DEPTH.with(Cell::get);
    if depth == 0 {
        return Err(PyRuntimeError::new_err(
            "ro_uninitialize() requires a successful ro_initialize() on this thread",
        ));
    }
    // Reserve the closing manual lease so cleanup cannot consume it a second time.
    MANUAL_APARTMENT_DEPTH.with(|state| state.set(depth - 1));
    let result = leave_managed_apartment(py, "ro_uninitialize()");
    if result.is_err() {
        MANUAL_APARTMENT_DEPTH.with(|state| state.set(state.get() + 1));
    }
    result
}

fn retry_pending_apartment_close_with_drain(drain: impl FnOnce() -> PyResult<()>) -> PyResult<()> {
    let _retry = PendingRetryGuard::enter()?;
    let local_pending = PENDING_APARTMENT_CLOSES
        .try_with(|pending| {
            pending
                .try_borrow()
                .map(|pending| !pending.is_empty())
                .map_err(|_| {
                    PyRuntimeError::new_err("owner-thread pending state is already in use")
                })
        })
        .map_err(|_| {
            PyRuntimeError::new_err("owner-thread pending state is unavailable during teardown")
        })??;
    let foreign_pending = if !local_pending {
        FOREIGN_DROPS
            .try_with(|owner| {
                let (queue, poisoned) = lock_foreign_drops(&owner.0);
                if poisoned {
                    native_apartment_diagnostic(
                        "RoApartment owner-thread pending state was poisoned during cleanup retry",
                    );
                }
                queue.pending.iter().any(|pending| pending.retry_cleanup)
            })
            .map_err(|_| {
                PyRuntimeError::new_err(
                    "owner-thread apartment recovery queue is unavailable during teardown",
                )
            })?
    } else {
        false
    };
    if !local_pending && !foreign_pending {
        return Err(PyRuntimeError::new_err(
            "no failed RoApartment close is pending on this thread",
        ));
    }
    // Reserve this lease, not an entry added by a finalizer during the drain.
    let (pending, foreign_index) = if local_pending {
        let apartment_type = PENDING_APARTMENT_CLOSES.with(|pending| {
            pending
                .borrow_mut()
                .pop()
                .expect("pending cleanup was checked")
        });
        (
            PendingApartment {
                apartment_type,
                retry_cleanup: true,
            },
            None,
        )
    } else {
        FOREIGN_DROPS.with(|owner| {
            let (mut queue, _) = lock_foreign_drops(&owner.0);
            let index = queue
                .pending
                .iter()
                .rposition(|pending| pending.retry_cleanup)
                .expect("pending foreign cleanup was checked");
            (queue.pending.remove(index), Some(index))
        })
    };
    let result = leave_managed_apartment_with_drain("retry_pending_apartment_close()", drain);
    if result.is_err() {
        if let Some(index) = foreign_index {
            FOREIGN_DROPS.with(|owner| {
                let (mut queue, _) = lock_foreign_drops(&owner.0);
                queue.pending.insert(index, pending);
            });
        } else {
            PENDING_APARTMENT_CLOSES.with(|state| {
                state.borrow_mut().push(pending.apartment_type);
            });
        }
    }
    result
}

#[pyfunction]
pub fn retry_pending_apartment_close(py: Python<'_>) -> PyResult<()> {
    retry_pending_apartment_close_with_drain(|| drain_apartment_owners(py))
}

#[pyfunction]
pub(crate) fn _managed_apartment_depth() -> usize {
    total_managed_apartment_depth()
}

// ======================================================================
// Process-local named XAML runtime classes
// ======================================================================

struct XamlInstanceRoots(Mutex<Vec<Py<PyAny>>>);

impl XamlInstanceRoots {
    fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    fn push(&self, instance: Py<PyAny>) -> PyResult<()> {
        self.0
            .lock()
            .map_err(|_| PyRuntimeError::new_err("registered XAML instance state is poisoned"))?
            .push(instance);
        Ok(())
    }

    fn take_all(&self) -> PyResult<Vec<Py<PyAny>>> {
        let mut instances = self
            .0
            .lock()
            .map_err(|_| PyRuntimeError::new_err("registered XAML instance state is poisoned"))?;
        Ok(std::mem::take(&mut *instances))
    }
}

impl Drop for XamlInstanceRoots {
    fn drop(&mut self) {
        let instances = std::mem::take(self.0.get_mut().unwrap_or_else(|error| error.into_inner()));
        if instances.is_empty() {
            return;
        }
        if PYTHON_SHUTTING_DOWN.load(Ordering::Acquire)
            || INTERPRETER_ATEXIT_FINALIZING.load(Ordering::Acquire)
        {
            std::mem::forget(instances);
            log_unsafe_native_owner_drop();
            return;
        }
        if python_gil_usable() {
            drop(instances);
            return;
        }
        let mut instances = Some(instances);
        let dropped = with_python_drop_gil(|_py| {
            drop(instances.take());
        })
        .is_some();
        if !dropped && let Some(instances) = instances.take() {
            std::mem::forget(instances);
            log_unsafe_native_owner_drop();
        }
    }
}

#[pyclass(frozen)]
pub struct DynWinRTXamlRegistration {
    registration: Mutex<Option<dynwinrt::XamlRuntimeClassRegistration>>,
    instances: Arc<XamlInstanceRoots>,
}

impl Drop for DynWinRTXamlRegistration {
    fn drop(&mut self) {
        let registration = self
            .registration
            .get_mut()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        drop(registration);
    }
}

#[pymethods]
impl DynWinRTXamlRegistration {
    #[getter]
    fn name(&self) -> Option<String> {
        self.registration
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .map(|registration| registration.name().to_string())
    }

    #[getter]
    fn active(&self) -> bool {
        self.registration
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
    }

    #[getter]
    fn supported_overrides(&self) -> Vec<String> {
        self.registration
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .map(|registration| registration.supported_overrides().to_vec())
            .unwrap_or_default()
    }

    fn unregister(&self) -> bool {
        let registration = self
            .registration
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        registration.is_some_and(|registration| registration.unregister())
    }

    fn release_instances(&self) -> PyResult<usize> {
        let instances = self.instances.take_all()?;
        let count = instances.len();
        drop(instances);
        Ok(count)
    }

    fn close(&self) -> bool {
        self.unregister()
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __exit__(
        &self,
        _exc_type: &Bound<'_, PyAny>,
        _exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> bool {
        self.unregister();
        false
    }
}

/// Register a Python constructor with the process-local XAML metadata provider.
///
/// The registration is only visible to `Application.create()` /
/// `create_xaml_application`; it never changes machine or package activation
/// metadata. The callback is apartment-bound to the registering thread.
#[pyfunction]
#[pyo3(signature = (runtime_class_name, base_type_name, base_iid, constructor, supported_overrides=None))]
pub fn register_xaml_runtime_class(
    py: Python<'_>,
    runtime_class_name: String,
    base_type_name: String,
    base_iid: &WinGUID,
    constructor: Py<PyAny>,
    supported_overrides: Option<Vec<String>>,
) -> PyResult<DynWinRTXamlRegistration> {
    ensure_python_callbacks_open()?;
    if !constructor.bind(py).is_callable() {
        return Err(PyRuntimeError::new_err(
            "register_xaml_runtime_class: constructor must be callable",
        ));
    }
    let context = py
        .import("contextvars")?
        .call_method0("copy_context")?
        .unbind();
    let callback = constructor.clone_ref(py);
    let callback_for_error = constructor.clone_ref(py);
    let thread_id = std::thread::current().id();
    let instances = Arc::new(XamlInstanceRoots::new());
    let active_instances = Arc::clone(&instances);
    let activator: dynwinrt::XamlRuntimeClassActivator = Arc::new(move || {
        if std::thread::current().id() != thread_id {
            return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                0x8001010Eu32 as i32,
            )));
        }
        with_python_callback(|py| {
            let result = (|| -> PyResult<IUnknown> {
                let invocation_context = context.call_method0(py, "copy")?;
                let instance = invocation_context.call_method1(py, "run", (callback.bind(py),))?;
                let native = match instance.getattr(py, "_obj") {
                    Ok(native) => native,
                    Err(error)
                        if error.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) =>
                    {
                        instance.clone_ref(py)
                    }
                    Err(error) => return Err(error),
                };
                let value = native.bind(py).cast::<DynWinRTValue>()?;
                let object = value.get().snapshot_object()?.ok_or_else(|| {
                    PyRuntimeError::new_err(
                        "registered XAML constructor must return an object with a DynWinRTValue '_obj'",
                    )
                })?;
                active_instances.push(instance)?;
                Ok(object)
            })();
            match result {
                Ok(instance) => Ok(instance),
                Err(error) => {
                    error.write_unraisable(py, Some(callback_for_error.bind(py)));
                    Err(windows::core::Error::from_hresult(
                        PYWINRT_E_UNRAISABLE_PYTHON_EXCEPTION,
                    ))
                }
            }
        })
        .unwrap_or_else(|| {
            Err(windows::core::Error::from_hresult(
                PYWINRT_E_INTERPRETER_CLOSED,
            ))
        })
    });
    let registration = dynwinrt::register_xaml_runtime_class(
        &runtime_class_name,
        &base_type_name,
        base_iid.0,
        supported_overrides.unwrap_or_default(),
        activator,
    )
    .map_err(map_windows_error)?;
    Ok(DynWinRTXamlRegistration {
        registration: Mutex::new(Some(registration)),
        instances,
    })
}

// ======================================================================
// WinGUID
// ======================================================================

#[pyclass(frozen, from_py_object)]
#[derive(Debug, Clone, Copy)]
pub struct WinGUID(pub(crate) GUID);

#[pymethods]
impl WinGUID {
    #[staticmethod]
    fn parse(guid_str: &str) -> PyResult<Self> {
        let guid = GUID::try_from(guid_str)
            .map_err(|e| PyRuntimeError::new_err(format!("Invalid GUID: {:?}", e)))?;
        Ok(WinGUID(guid))
    }

    fn to_string(&self) -> String {
        format!("{:?}", self.0)
    }

    fn __repr__(&self) -> String {
        format!("WinGUID({:?})", self.0)
    }
}

// ======================================================================
// DynWinRTType — wraps TypeHandle
// ======================================================================

#[pyclass(frozen, from_py_object)]
#[derive(Clone)]
pub struct DynWinRTType(pub(crate) dynwinrt::TypeHandle);

#[pymethods]
impl DynWinRTType {
    // -- Primitive types --

    #[staticmethod]
    fn i32_type() -> Self {
        DynWinRTType(TABLE.i32_type())
    }
    #[staticmethod]
    fn i64_type() -> Self {
        DynWinRTType(TABLE.i64_type())
    }
    #[staticmethod]
    fn hstring() -> Self {
        DynWinRTType(TABLE.hstring())
    }
    #[staticmethod]
    fn object() -> Self {
        DynWinRTType(TABLE.object())
    }
    #[staticmethod]
    fn f64_type() -> Self {
        DynWinRTType(TABLE.f64_type())
    }
    #[staticmethod]
    fn f32_type() -> Self {
        DynWinRTType(TABLE.f32_type())
    }
    #[staticmethod]
    fn u8_type() -> Self {
        DynWinRTType(TABLE.u8_type())
    }
    #[staticmethod]
    fn u16_type() -> Self {
        DynWinRTType(TABLE.u16_type())
    }
    #[staticmethod]
    fn u32_type() -> Self {
        DynWinRTType(TABLE.u32_type())
    }
    #[staticmethod]
    fn u64_type() -> Self {
        DynWinRTType(TABLE.u64_type())
    }
    #[staticmethod]
    fn i8_type() -> Self {
        DynWinRTType(TABLE.i8_type())
    }
    #[staticmethod]
    fn i16_type() -> Self {
        DynWinRTType(TABLE.i16_type())
    }
    #[staticmethod]
    fn bool_type() -> Self {
        DynWinRTType(TABLE.bool_type())
    }
    #[staticmethod]
    fn guid_type() -> Self {
        DynWinRTType(TABLE.guid_type())
    }
    #[staticmethod]
    fn char16() -> Self {
        DynWinRTType(TABLE.char16_type())
    }
    #[staticmethod]
    fn hresult() -> Self {
        DynWinRTType(TABLE.hresult())
    }

    // -- Class / interface types --

    #[staticmethod]
    fn runtime_class(name: String, default_interface_type: &DynWinRTType) -> Self {
        DynWinRTType(TABLE.runtime_class(name, &default_interface_type.0))
    }

    #[staticmethod]
    fn interface(iid: &WinGUID) -> Self {
        DynWinRTType(TABLE.interface(iid.0))
    }

    #[staticmethod]
    fn delegate(iid: &WinGUID) -> Self {
        DynWinRTType(TABLE.delegate(iid.0))
    }

    // -- Async types --

    #[staticmethod]
    fn i_async_action() -> Self {
        DynWinRTType(TABLE.async_action())
    }

    #[staticmethod]
    fn i_async_action_with_progress(progress_type: &DynWinRTType) -> Self {
        DynWinRTType(TABLE.async_action_with_progress(&progress_type.0))
    }

    #[staticmethod]
    fn i_async_operation(result_type: &DynWinRTType) -> Self {
        DynWinRTType(TABLE.async_operation(&result_type.0))
    }

    #[staticmethod]
    fn i_async_operation_with_progress(
        result_type: &DynWinRTType,
        progress_type: &DynWinRTType,
    ) -> Self {
        DynWinRTType(TABLE.async_operation_with_progress(&result_type.0, &progress_type.0))
    }

    // -- Composite types --

    #[staticmethod]
    fn struct_type(name: String, fields: Vec<DynWinRTType>) -> Self {
        let handles: Vec<dynwinrt::TypeHandle> = fields.iter().map(|f| f.0.clone()).collect();
        DynWinRTType(TABLE.struct_type(&name, &handles))
    }

    #[staticmethod]
    #[pyo3(signature = (name, member_names=None, member_values=None, underlying_type=None))]
    fn enum_type(
        name: String,
        member_names: Option<Vec<String>>,
        member_values: Option<Vec<i64>>,
        underlying_type: Option<&DynWinRTType>,
    ) -> PyResult<Self> {
        let underlying = underlying_type.map_or(dynwinrt::TypeKind::I32, |typ| typ.0.kind());
        if !matches!(
            underlying,
            dynwinrt::TypeKind::I32 | dynwinrt::TypeKind::U32
        ) {
            return Err(PyTypeError::new_err(
                "enum_type requires an i32 or u32 backing type",
            ));
        }
        let members = match (member_names, member_values) {
            (None, None) => Vec::new(),
            (Some(names), Some(values)) if names.len() == values.len() => names
                .into_iter()
                .zip(values)
                .map(|(name, value)| {
                    let bits = if underlying == dynwinrt::TypeKind::U32 {
                        u32::try_from(value).ok().map(|value| value as i32)
                    } else {
                        i32::try_from(value).ok()
                    }
                    .ok_or_else(|| {
                        PyOverflowError::new_err(format!(
                            "enum_type member {name}: {value} does not fit {underlying:?}"
                        ))
                    })?;
                    Ok((name, bits))
                })
                .collect::<PyResult<Vec<_>>>()?,
            _ => {
                return Err(PyTypeError::new_err(
                    "enum_type requires equally sized member name and value arrays",
                ));
            }
        };
        TABLE
            .enum_type_with_underlying(&name, members, underlying)
            .map(DynWinRTType)
            .map_err(map_dynwinrt_error)
    }

    /// Look up an enum member's signed or unsigned numeric value by name.
    #[staticmethod]
    fn get_enum_value(enum_name: String, member_name: String) -> Option<i64> {
        TABLE.get_enum_value_i64(&enum_name, &member_name)
    }

    #[staticmethod]
    fn parameterized(generic_iid: &WinGUID, args: Vec<DynWinRTType>) -> Self {
        let handles: Vec<dynwinrt::TypeHandle> = args.iter().map(|a| a.0.clone()).collect();
        let generic = TABLE.generic(generic_iid.0, handles.len() as u32);
        DynWinRTType(TABLE.parameterized(&generic, &handles))
    }

    #[staticmethod]
    fn array_type(element_type: &DynWinRTType) -> Self {
        DynWinRTType(TABLE.array(&element_type.0))
    }

    // -- Interface registration & method management --

    #[staticmethod]
    fn register_interface(name: String, iid: &WinGUID) -> Self {
        DynWinRTType(TABLE.register_interface(&name, iid.0))
    }

    /// Add a method to this interface. Returns new DynWinRTType for chaining.
    fn add_method(&self, name: String, sig: &DynWinRTMethodSig) -> DynWinRTType {
        DynWinRTType(self.0.clone().add_method(&name, sig.0.clone()))
    }

    /// Get a MethodHandle by vtable index (6 = first user method).
    fn method(&self, vtable_index: usize) -> PyResult<DynWinRTMethodHandle> {
        self.0
            .method(vtable_index)
            .map(DynWinRTMethodHandle)
            .ok_or_else(|| {
                PyRuntimeError::new_err(format!("No method at vtable index {}", vtable_index))
            })
    }

    /// Get a MethodHandle by method name.
    fn method_by_name(&self, name: &str) -> PyResult<DynWinRTMethodHandle> {
        self.0
            .method_by_name(name)
            .map(DynWinRTMethodHandle)
            .ok_or_else(|| PyRuntimeError::new_err(format!("Method '{}' not found", name)))
    }

    /// Compute the IID for this type.
    fn iid(&self) -> PyResult<WinGUID> {
        self.0
            .iid()
            .map(WinGUID)
            .ok_or_else(|| PyRuntimeError::new_err("Type has no IID"))
    }

    fn __repr__(&self) -> String {
        format!("DynWinRTType({:?})", self.0.kind())
    }
}

// ======================================================================
// DynWinRTMethodSig — builder for method parameter descriptions
// ======================================================================

#[pyclass(frozen, from_py_object)]
#[derive(Clone)]
pub struct DynWinRTMethodSig(pub(crate) dynwinrt::MethodSignature);

#[pymethods]
impl DynWinRTMethodSig {
    #[new]
    fn new() -> Self {
        DynWinRTMethodSig(dynwinrt::MethodSignature::new(&*TABLE))
    }

    /// Add an [in] parameter. Returns new sig for chaining.
    fn add_in(&self, typ: &DynWinRTType) -> DynWinRTMethodSig {
        DynWinRTMethodSig(self.0.clone().add_in(typ.0.clone()))
    }

    /// Add an [out] parameter. Returns new sig for chaining.
    fn add_out(&self, typ: &DynWinRTType) -> DynWinRTMethodSig {
        DynWinRTMethodSig(self.0.clone().add_out(typ.0.clone()))
    }

    /// Add a FillArray [out] parameter. Returns new sig for chaining.
    fn add_out_fill(&self, typ: &DynWinRTType) -> DynWinRTMethodSig {
        DynWinRTMethodSig(self.0.clone().add_out_fill(typ.0.clone()))
    }

    /// Keep the full FillArray when a trailing UInt32 output is not a count.
    fn without_fill_count(&self) -> DynWinRTMethodSig {
        DynWinRTMethodSig(self.0.clone().without_fill_count())
    }

    /// Bind a private `DynWinRTMethodHandle` directly to vtable `vtable_index`
    /// without consulting or mutating the global IID registration table.
    fn _bind_slot(&self, vtable_index: usize) -> PyResult<DynWinRTMethodHandle> {
        if vtable_index < 6 {
            return Err(pyo3::exceptions::PyValueError::new_err(format!(
                "WinRT method vtable slot must be >= 6 (got {vtable_index})"
            )));
        }
        Ok(DynWinRTMethodHandle(
            dynwinrt::MethodHandle::from_signature(
                Arc::clone(&*TABLE),
                vtable_index,
                self.0.clone(),
            ),
        ))
    }
}

// ======================================================================
// Same-thread GIL detachment for native COM / WinRT calls
// ======================================================================

/// Marker for pure native COM/WinRT values (never GIL-bound PyO3 types) that
/// may cross `Python::detach` on the **same OS thread**.
///
/// `Python::detach` executes synchronously on the caller's OS thread and
/// restores the GIL before returning. Types implementing this trait are `!Send`
/// only because they hold raw COM pointers (`IUnknown` / `IAsyncInfo`), never
/// because they carry a Python `'py` lifetime or GIL-bound reference.
///
/// # Safety
/// Implementors must not contain any GIL-bound PyO3 handle (`Python<'_>`,
/// `Bound<'_, _>`, `PyRef<'_, _>`, `PyRefMut<'_, _>`) or value whose drop or
/// access requires holding the Python GIL.
pub(crate) unsafe trait SameThreadNative {}

struct SameThread<T>(T);

impl<T> SameThread<T> {
    fn into_inner(self) -> T {
        self.0
    }
}

// SAFETY: `SameThread` is private to `detach_native`, which moves it into
// `Python::detach` (executed synchronously on the caller's OS thread) and
// unwraps the result before returning. Values never cross OS threads or COM
// apartments, and `SameThreadNative` excludes all GIL-bound PyO3 types.
unsafe impl<T: SameThreadNative> Send for SameThread<T> {}

unsafe impl SameThreadNative for () {}
unsafe impl SameThreadNative for bool {}
unsafe impl SameThreadNative for i32 {}
unsafe impl SameThreadNative for u32 {}
unsafe impl SameThreadNative for i64 {}
unsafe impl SameThreadNative for u64 {}
unsafe impl SameThreadNative for f32 {}
unsafe impl SameThreadNative for f64 {}
unsafe impl SameThreadNative for usize {}
unsafe impl SameThreadNative for String {}
unsafe impl SameThreadNative for Vec<u8> {}
unsafe impl SameThreadNative for Vec<bool> {}
unsafe impl SameThreadNative for GUID {}
unsafe impl SameThreadNative for HSTRING {}
unsafe impl SameThreadNative for IUnknown {}
unsafe impl SameThreadNative for &IUnknown {}
unsafe impl SameThreadNative for dynwinrt::ComObject {}
unsafe impl SameThreadNative for Arc<dynwinrt::ComObject> {}
unsafe impl SameThreadNative for Vec<Arc<dynwinrt::ComObject>> {}
unsafe impl SameThreadNative for Arc<IUnknown> {}
unsafe impl SameThreadNative for Vec<Arc<IUnknown>> {}
unsafe impl SameThreadNative for PinnedArcReceiver {}
unsafe impl SameThreadNative for Vec<PinnedArcReceiver> {}
unsafe impl SameThreadNative for dynwinrt::WinRTValue {}
unsafe impl SameThreadNative for &dynwinrt::WinRTValue {}
unsafe impl SameThreadNative for Vec<dynwinrt::WinRTValue> {}
unsafe impl SameThreadNative for &[dynwinrt::WinRTValue] {}
unsafe impl SameThreadNative for &[(dynwinrt::WinRTValue, dynwinrt::WinRTValue)] {}
unsafe impl SameThreadNative for dynwinrt::com::Value {}
unsafe impl SameThreadNative for &[dynwinrt::com::Value] {}
unsafe impl SameThreadNative for dynwinrt::com::PointerOutputKind {}
unsafe impl SameThreadNative for Vec<(dynwinrt::com::Value, dynwinrt::com::PointerOutputKind)> {}
unsafe impl SameThreadNative for &dynwinrt::com::MethodHandle {}
unsafe impl SameThreadNative for dynwinrt::ArrayData {}
unsafe impl SameThreadNative for &dynwinrt::ArrayData {}
unsafe impl SameThreadNative for dynwinrt::ValueTypeData {}
unsafe impl SameThreadNative for Arc<dynwinrt::ValueTypeData> {}
unsafe impl SameThreadNative for &dynwinrt::ValueTypeData {}
unsafe impl SameThreadNative for &mut dynwinrt::ValueTypeData {}
unsafe impl SameThreadNative for dynwinrt::AsyncInfo {}
unsafe impl SameThreadNative for &dynwinrt::AsyncInfo {}
unsafe impl SameThreadNative for dynwinrt::AsyncCompletion {}
unsafe impl SameThreadNative for dynwinrt::AsyncStatus {}
unsafe impl SameThreadNative for dynwinrt::IBufferLease {}
unsafe impl SameThreadNative for dynwinrt::MemoryBufferLease {}
unsafe impl SameThreadNative for WinRtBufferLease {}
unsafe impl SameThreadNative for WeakParent {}
unsafe impl SameThreadNative for &WeakParent {}
unsafe impl SameThreadNative for dynwinrt::PropertyValueData {}
unsafe impl SameThreadNative for &dynwinrt::PropertyValueData {}
unsafe impl SameThreadNative for dynwinrt::PropertyValueUnboxResult {}
unsafe impl SameThreadNative for DetachedValue {}
unsafe impl SameThreadNative for dynwinrt::ComposedOuterController {}
unsafe impl SameThreadNative for Vec<DetachedValue> {}
unsafe impl SameThreadNative for PinnedReceiver {}
unsafe impl SameThreadNative for &PinnedReceiver {}
unsafe impl<T: SameThreadNative> SameThreadNative for Option<T> {}
unsafe impl<T: SameThreadNative, E: Send> SameThreadNative for Result<T, E> {}
unsafe impl<A: SameThreadNative, B: SameThreadNative> SameThreadNative for (A, B) {}
unsafe impl<A: SameThreadNative, B: SameThreadNative, C: SameThreadNative> SameThreadNative
    for (A, B, C)
{
}
unsafe impl<A: SameThreadNative, B: SameThreadNative, C: SameThreadNative, D: SameThreadNative>
    SameThreadNative for (A, B, C, D)
{
}

/// Run `operation` synchronously on the current OS thread with the Python GIL
/// released.
///
/// The closure itself must be `Send` (`Ungil`), so Rust statically rejects
/// capturing `Python<'_>`, `Bound<'_, _>`, `PyRef<'_, _>`, or `PyRefMut<'_, _>`.
/// Only pure native COM/WinRT values whitelisted by [`SameThreadNative`] may
/// pass through `input` and the return value.
pub(crate) fn detach_native<I, O, F>(py: Python<'_>, input: I, operation: F) -> O
where
    I: SameThreadNative,
    O: SameThreadNative,
    F: FnOnce(I) -> O + Send,
{
    let input = SameThread(input);
    py.detach(move || SameThread(operation(input.into_inner())))
        .into_inner()
}

/// Pinned native COM receiver cloned from a `DynWinRTValue` before releasing
/// its Python borrow and detaching the GIL.
pub(crate) enum PinnedReceiver {
    Object(IUnknown),
    Async(dynwinrt::AsyncInfo),
}

impl PinnedReceiver {
    pub(crate) fn with_iunknown<R>(&self, f: impl FnOnce(&IUnknown) -> R) -> Option<R> {
        match self {
            Self::Object(object) => Some(f(object)),
            Self::Async(info) => info.info.cast::<IUnknown>().ok().map(|object| f(&object)),
        }
    }

    pub(crate) fn query_iunknown(&self, iid: &GUID) -> dynwinrt::Result<IUnknown> {
        let mut raw = std::ptr::null_mut();
        match self {
            Self::Object(object) => unsafe { object.query(iid, &mut raw) }.ok()?,
            Self::Async(info) => unsafe { info.info.query(iid, &mut raw) }.ok()?,
        }
        Ok(unsafe { IUnknown::from_raw(raw) })
    }

    pub(crate) fn query_inspectable(&self) -> Option<IInspectable> {
        let mut raw = std::ptr::null_mut();
        let hr = match self {
            Self::Object(object) => unsafe { object.query(&IInspectable::IID, &mut raw) },
            Self::Async(info) => unsafe { info.info.query(&IInspectable::IID, &mut raw) },
        };
        if hr.is_ok() && !raw.is_null() {
            Some(unsafe { IInspectable::from_raw(raw) })
        } else {
            None
        }
    }
}

/// Non-owning weak COM reference to the parent `IMemoryBuffer` that created an
/// `IMemoryBufferReference` via `CreateReference()`. Carried on the child
/// `DynWinRTValue` and propagated across `cast()` without keeping the parent
/// alive or populating any global raw-address table.
#[derive(Clone)]
pub(crate) struct WeakParent(Arc<windows::core::Weak<IUnknown>>);

impl WeakParent {
    fn from_object(object: &IUnknown) -> Option<Self> {
        object.downgrade().ok().map(|weak| Self(Arc::new(weak)))
    }

    fn upgrade(&self) -> Option<IUnknown> {
        self.0.upgrade()
    }
}

/// Borrowed `Arc<WinRTValue>` receiver pinned across `detach_native` without
/// performing an extra COM `IUnknown::AddRef`/`Release` round-trip.
///
/// Dropping `PinnedArcReceiver` inside `detach_native` guarantees that if a
/// concurrent or reentrant `release()` took the owner's `Arc`, the final COM
/// `Release` executes off-GIL on the caller's thread.
pub(crate) struct PinnedArcReceiver(Arc<dynwinrt::WinRTValue>);

#[inline]
fn drop_pinned_receiver_off_gil(py: Python<'_>, receiver: PinnedArcReceiver) {
    if receiver.0.contains_com_references() {
        detach_native(py, receiver, drop);
    } else {
        drop(receiver);
    }
}

#[inline]
fn drop_pinned_receivers_off_gil(py: Python<'_>, receivers: Vec<PinnedArcReceiver>) {
    if receivers.iter().any(|r| r.0.contains_com_references()) {
        detach_native(py, receivers, drop);
    } else {
        drop(receivers);
    }
}

impl PinnedArcReceiver {
    fn with_method_receiver<R>(
        &self,
        method: &dynwinrt::MethodHandle,
        f: impl FnOnce(&IUnknown) -> dynwinrt::Result<R>,
    ) -> Option<dynwinrt::Result<R>> {
        match &*self.0 {
            dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => Some(f(object)),
            dynwinrt::WinRTValue::Async(info) => {
                let target_iid = method.interface_iid();
                if target_iid == GUID::zeroed() {
                    // Fail closed: an unbound MethodHandle (e.g. `_bind_slot`) has
                    // no registered interface IID, and canonical `IUnknown` does not
                    // establish the target WinRT interface vtable/slot.
                    return None;
                }
                let mut raw = std::ptr::null_mut();
                match unsafe { info.info.query(&target_iid, &mut raw) }.ok() {
                    Ok(()) if !raw.is_null() => {
                        let queried = unsafe { IUnknown::from_raw(raw) };
                        Some(f(&queried))
                    }
                    Ok(()) => Some(Err(dynwinrt::Error::WindowsError(
                        windows::core::Error::from_hresult(E_POINTER),
                    ))),
                    Err(err) => Some(Err(dynwinrt::Error::WindowsError(err))),
                }
            }
            _ => None,
        }
    }

    fn query_iunknown(&self, iid: &GUID) -> dynwinrt::Result<IUnknown> {
        let mut raw = std::ptr::null_mut();
        match &*self.0 {
            dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => {
                unsafe { object.query(iid, &mut raw) }.ok()?;
            }
            dynwinrt::WinRTValue::Async(info) => {
                unsafe { info.info.query(iid, &mut raw) }.ok()?;
            }
            _ => {
                return Err(dynwinrt::Error::WindowsError(
                    windows::core::Error::from_hresult(E_POINTER),
                ));
            }
        }
        if raw.is_null() {
            return Err(dynwinrt::Error::WindowsError(
                windows::core::Error::from_hresult(E_POINTER),
            ));
        }
        Ok(unsafe { IUnknown::from_raw(raw) })
    }

    fn query_base(&self, iid: &GUID) -> dynwinrt::Result<dynwinrt::WinRTValue> {
        let base = match &*self.0 {
            dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => {
                dynwinrt::query_base_interface(object, iid)?
            }
            dynwinrt::WinRTValue::Async(info) => {
                let unknown: IUnknown = info.info.cast()?;
                dynwinrt::query_base_interface(&unknown, iid)?
            }
            _ => {
                return Err(dynwinrt::Error::WindowsError(
                    windows::core::Error::from_hresult(E_POINTER),
                ));
            }
        };
        Ok(dynwinrt::WinRTValue::object(base))
    }
}

/// A native return value whose `IAgileObject` agility and canonical `IUnknown`
/// identity have already been probed inside the detached native call, avoiding
/// redundant GIL transitions and `QueryInterface` calls.
pub(crate) struct DetachedValue {
    value: dynwinrt::WinRTValue,
    access_any_thread: bool,
    release_any_thread: bool,
    weak_parent: Option<WeakParent>,
    identity_raw: Option<usize>,
    known_iid: Option<GUID>,
}

impl DetachedValue {
    pub(crate) fn scalar(value: dynwinrt::WinRTValue) -> Self {
        debug_assert!(!value.contains_com_references());
        Self {
            value,
            access_any_thread: true,
            release_any_thread: true,
            weak_parent: None,
            identity_raw: None,
            known_iid: None,
        }
    }

    pub(crate) fn with_known_agility(value: dynwinrt::WinRTValue, agile: bool) -> Self {
        Self::with_thread_policy(value, agile, agile)
    }

    pub(crate) fn with_thread_policy(
        value: dynwinrt::WinRTValue,
        access_any_thread: bool,
        release_any_thread: bool,
    ) -> Self {
        let known_iid = match &value {
            dynwinrt::WinRTValue::Object(object) => object.known_iid_opt(),
            _ => None,
        };
        Self {
            value,
            access_any_thread,
            release_any_thread,
            weak_parent: None,
            identity_raw: None,
            known_iid,
        }
    }

    pub(crate) fn with_identity_and_iid(
        mut self,
        identity_raw: Option<usize>,
        known_iid: Option<GUID>,
    ) -> Self {
        self.identity_raw = identity_raw;
        self.known_iid = known_iid;
        self
    }

    pub(crate) fn with_weak_parent(
        mut self,
        weak_parent: Option<WeakParent>,
        parent_agile: bool,
    ) -> Self {
        if weak_parent.is_some() && !parent_agile {
            self.access_any_thread = false;
            self.release_any_thread = false;
        }
        self.weak_parent = weak_parent;
        self
    }

    pub(crate) fn resolve(value: dynwinrt::WinRTValue) -> dynwinrt::Result<Self> {
        Self::resolve_with_policy(value, false)
    }

    pub(crate) fn resolve_with_policy(
        value: dynwinrt::WinRTValue,
        release_any_thread: bool,
    ) -> dynwinrt::Result<Self> {
        match &value {
            dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => {
                let agile =
                    release_any_thread || object.cast::<windows::core::imp::IAgileObject>().is_ok();
                let identity_raw = object
                    .cast::<IUnknown>()
                    .ok()
                    .map(|unk| unk.as_raw() as usize)
                    .filter(|&addr| addr != 0);
                let known_iid = object.known_iid_opt();
                Ok(Self {
                    value,
                    access_any_thread: agile,
                    release_any_thread: agile,
                    weak_parent: None,
                    identity_raw,
                    known_iid,
                })
            }
            dynwinrt::WinRTValue::Async(info) => {
                let agile = release_any_thread
                    || info.info.cast::<windows::core::imp::IAgileObject>().is_ok();
                let identity_raw = info
                    .info
                    .cast::<IUnknown>()
                    .ok()
                    .map(|unk| unk.as_raw() as usize)
                    .filter(|&addr| addr != 0);
                Ok(Self {
                    value,
                    access_any_thread: agile,
                    release_any_thread: agile,
                    weak_parent: None,
                    identity_raw,
                    known_iid: None,
                })
            }
            _ => {
                let agile = release_any_thread
                    || !value.contains_com_references()
                    || native_value_is_agile_core(&value)?;
                Ok(Self::with_known_agility(value, agile))
            }
        }
    }

    pub(crate) fn into_value(self) -> dynwinrt::WinRTValue {
        self.value
    }
}

// ======================================================================
// DynWinRTMethodHandle — method invocation wrapper
// ======================================================================

#[pyclass(frozen)]
pub struct DynWinRTMethodHandle(dynwinrt::MethodHandle);

mod factory;
mod struct_fields;
pub use factory::DynWinRTFactoryMethodHandle;

#[pyclass(frozen, module = "dynwinrt")]
pub struct DynWinRTOverrideInterface {
    definition: dynwinrt::WinRtInterfaceDefinition,
    overridden_slots: Vec<usize>,
    callback: Py<PyAny>,
}

#[pymethods]
impl DynWinRTOverrideInterface {
    /// Construct a complete-signature local override interface from a validated
    /// `DynWinRTInterfacePlan` and synchronous `(vtable_index, args) -> outputs` callback.
    #[staticmethod]
    fn from_plan(
        py: Python<'_>,
        plan: &crate::implementation::DynWinRTInterfacePlan,
        overridden_slots: Vec<usize>,
        callback: Py<PyAny>,
    ) -> PyResult<Self> {
        ensure_python_callbacks_open()?;
        let definition = plan.0.clone();
        // Validate slots and signatures immediately before composition.
        dynwinrt::ComposedOverridePlan::new(vec![dynwinrt::ComposedOverrideInterface {
            definition: definition.clone(),
            overridden_slots: overridden_slots.clone(),
        }])
        .map_err(map_windows_error)?;
        let module = py.import("dynwinrt.dynwinrt")?;
        let checked = module
            .getattr("_dynwinrt_checked_override_callback")?
            .call1((callback,))?
            .unbind();
        Ok(Self {
            definition,
            overridden_slots,
            callback: checked,
        })
    }

    #[new]
    fn new(
        py: Python<'_>,
        iid: &WinGUID,
        abi_shapes: Vec<String>,
        callbacks: &Bound<'_, PyDict>,
    ) -> PyResult<Self> {
        ensure_python_callbacks_open()?;
        if abi_shapes.is_empty() {
            return Err(PyRuntimeError::new_err(
                "native override interface must contain at least one method",
            ));
        }
        let size_t = TABLE.struct_type(
            "Windows.Foundation.Size",
            &[TABLE.f32_type(), TABLE.f32_type()],
        );
        let mut methods = Vec::with_capacity(abi_shapes.len());
        for (index, shape) in abi_shapes.iter().enumerate() {
            let sig = match shape.as_str() {
                "void0" => dynwinrt::MethodSignature::new(&TABLE),
                "size_f32_to_size_f32" => dynwinrt::MethodSignature::new(&TABLE)
                    .add_in(size_t.clone())
                    .add_out(size_t.clone()),
                "hstring_bool_to_bool" => dynwinrt::MethodSignature::new(&TABLE)
                    .add_in(TABLE.hstring())
                    .add_in(TABLE.bool_type())
                    .add_out(TABLE.bool_type()),
                _ => {
                    return Err(PyRuntimeError::new_err(format!(
                        "unsupported native override ABI shape '{shape}' at vtable index {}",
                        index + 6
                    )));
                }
            };
            methods.push(dynwinrt::WinRtMethodDefinition {
                name: format!("Slot{}", index + 6),
                vtable_index: index + 6,
                signature: sig,
            });
        }

        let mut overridden_slots = Vec::with_capacity(callbacks.len());
        let captured = PyDict::new(py);
        for (key, value) in callbacks.iter() {
            let vtable_index = key.extract::<usize>().map_err(|_| {
                PyRuntimeError::new_err("native override callback keys must be vtable indexes")
            })?;
            let Some(method_index) = vtable_index.checked_sub(6) else {
                return Err(PyRuntimeError::new_err(format!(
                    "native override vtable index {vtable_index} is below IInspectable slot 6"
                )));
            };
            if !matches!(
                abi_shapes.get(method_index).map(String::as_str),
                Some("void0" | "size_f32_to_size_f32")
            ) {
                return Err(PyRuntimeError::new_err(format!(
                    "native override callback at vtable index {vtable_index} has an unsupported ABI shape"
                )));
            }
            if !value.is_callable() {
                return Err(PyRuntimeError::new_err(format!(
                    "native override callback at vtable index {vtable_index} is not callable"
                )));
            }
            overridden_slots.push(vtable_index);
            captured.set_item(vtable_index, value)?;
        }
        overridden_slots.sort_unstable();
        let definition = dynwinrt::WinRtInterfaceDefinition {
            name: format!("LegacyOverride_{:?}", iid.0),
            interface_type: TABLE.interface(iid.0),
            required_iids: Vec::new(),
            methods,
        };
        dynwinrt::ComposedOverridePlan::new(vec![dynwinrt::ComposedOverrideInterface {
            definition: definition.clone(),
            overridden_slots: overridden_slots.clone(),
        }])
        .map_err(map_windows_error)?;
        let module = py.import("dynwinrt.dynwinrt")?;
        let adapter = module
            .getattr("_dynwinrt_legacy_override_adapter")?
            .call1((abi_shapes, captured))?
            .unbind();
        Ok(Self {
            definition,
            overridden_slots,
            callback: adapter,
        })
    }
}

/// Per-handle GC link stored on each internal `DynWinRTValue` owned by a composed
/// Python wrapper (`_obj` and, when present, `_collection_obj`). Each linked
/// value holds one real Python reference to the shared `DynWinRTCompositionOwner`
/// hub and tracks `live_count`, so CPython's GC sees external aliases on ANY
/// owned handle without ever double-visiting `CallbackCell`'s callback reference.
pub(crate) struct ComposedValueLink {
    owner: Option<Py<DynWinRTCompositionOwner>>,
    controller: dynwinrt::ComposedOuterController,
    live_count: Arc<AtomicUsize>,
}

impl ComposedValueLink {
    fn attach(py: Python<'_>, owner: &Py<DynWinRTCompositionOwner>) -> Self {
        let borrowed = owner.get();
        let controller = borrowed.controller.clone();
        let live_count = borrowed.linked_live_count.clone();
        live_count.fetch_add(1, Ordering::AcqRel);
        Self {
            owner: Some(owner.clone_ref(py)),
            controller,
            live_count,
        }
    }
}

impl Drop for ComposedValueLink {
    fn drop(&mut self) {
        self.live_count.fetch_sub(1, Ordering::AcqRel);
        let Some(owner) = self.owner.take() else {
            return;
        };
        if python_gil_usable() {
            drop(owner);
            return;
        }
        let mut owner = Some(owner);
        let dropped = with_python_drop_gil(|_py| {
            drop(owner.take());
        })
        .is_some();
        if !dropped && let Some(owner) = owner.take() {
            std::mem::forget(owner);
            log_unsafe_native_owner_drop();
        }
    }
}

/// Non-owning diagnostics, disconnect, and star-hub GC anchor for a composed
/// Python subclass with native overrides.
#[pyclass(frozen, weakref, module = "dynwinrt")]
pub struct DynWinRTCompositionOwner {
    controller: dynwinrt::ComposedOuterController,
    callbacks: Vec<Weak<crate::implementation::CallbackCell>>,
    interpreter: Arc<crate::implementation::InterpreterState>,
    linked_live_count: Arc<AtomicUsize>,
}

#[pymethods]
impl DynWinRTCompositionOwner {
    fn disconnect(&self) -> PyResult<()> {
        self.controller.disconnect().map_err(map_windows_error)
    }

    #[getter]
    fn is_closed(&self) -> bool {
        self.interpreter.is_stopping() || self.controller.is_closed()
    }

    #[getter]
    fn is_alive(&self) -> bool {
        self.controller.is_alive()
    }

    fn take_error(&self) -> Option<String> {
        self.controller.take_error()
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        let expected = self.linked_live_count.load(Ordering::Acquire);
        if expected > 0 && self.controller.has_only_refs(expected) {
            for weak in &self.callbacks {
                if let Some(cell) = weak.upgrade()
                    && let Ok(captured) = cell.callback_slot().try_lock()
                    && let Some(captured) = captured.as_ref()
                {
                    visit.call(captured)?;
                }
            }
        }
        Ok(())
    }

    fn __clear__(slf: &Bound<'_, Self>) {
        let result = (|| -> PyResult<()> {
            let (controller, expected) = {
                let borrowed = slf.try_borrow()?;
                (
                    borrowed.controller.clone(),
                    borrowed.linked_live_count.load(Ordering::Acquire),
                )
            };
            if controller.has_only_refs(expected) {
                controller.disconnect().map_err(map_windows_error)?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            error.write_unraisable(slf.py(), Some(slf.as_any()));
        }
    }
}

fn prepare_composed_overrides(
    py: Python<'_>,
    override_interfaces: &[PyRef<'_, DynWinRTOverrideInterface>],
) -> PyResult<(
    dynwinrt::ComposedOverridePlan,
    dynwinrt::WinRtOverrideCallback,
    Vec<Weak<crate::implementation::CallbackCell>>,
    Arc<crate::implementation::InterpreterState>,
)> {
    let mut specs = Vec::with_capacity(override_interfaces.len());
    let mut cells = Vec::with_capacity(override_interfaces.len());
    let mut interpreter = None;
    for interface in override_interfaces {
        specs.push(dynwinrt::ComposedOverrideInterface {
            definition: interface.definition.clone(),
            overridden_slots: interface.overridden_slots.clone(),
        });
        let (cell, state) = crate::implementation::register_override_callback(
            py,
            interface.callback.clone_ref(py),
        )?;
        cells.push(cell);
        interpreter = Some(state);
    }
    let plan = dynwinrt::ComposedOverridePlan::new(specs).map_err(map_windows_error)?;
    let weak_cells = cells.iter().map(Arc::downgrade).collect::<Vec<_>>();
    let interpreter = match interpreter {
        Some(state) => state,
        None => crate::implementation::implementation_interpreter(py)?,
    };
    let callback: dynwinrt::WinRtOverrideCallback =
        Arc::new(move |interface_index, vtable_index, args| {
            let Some(cell) = cells.get(interface_index) else {
                return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                    0x80070057u32 as i32,
                )));
            };
            cell.invoke_override(vtable_index, args)
        });
    Ok((plan, callback, weak_cells, interpreter))
}

fn pin_object_receiver(obj: &Bound<'_, DynWinRTValue>, operation: &str) -> PyResult<IUnknown> {
    obj.get().receiver(operation)
}

pub(crate) fn pin_com_receiver(
    obj: &Bound<'_, DynWinRTValue>,
    operation: &str,
) -> PyResult<PinnedReceiver> {
    obj.get().pin_com_receiver(operation)
}

fn pin_xaml_argument(
    obj: &Bound<'_, DynWinRTValue>,
    slot: InputSlot,
    error_message: &'static str,
) -> PyResult<PinnedReceiver> {
    let native = obj
        .get()
        .snapshot_input("create_xaml_application()", slot)?;
    match native {
        dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => {
            Ok(PinnedReceiver::Object(object.into_unknown()))
        }
        dynwinrt::WinRTValue::Async(info) => Ok(PinnedReceiver::Async(info)),
        _ => Err(PyRuntimeError::new_err(error_message)),
    }
}

fn attach_memory_buffer_parent(
    detached: DetachedValue,
    receiver: &IUnknown,
    receiver_has_owner: bool,
    receiver_release_any_thread: bool,
) -> dynwinrt::Result<DetachedValue> {
    if detached.value.as_object().is_none() {
        return Ok(detached);
    }
    let weak_parent = WeakParent::from_object(receiver);
    let parent_agile = if weak_parent.is_none() {
        true
    } else {
        let probed = native_value_is_agile_core(&dynwinrt::WinRTValue::object(receiver.clone()))?;
        if receiver_has_owner {
            receiver_release_any_thread && probed
        } else {
            probed
        }
    };
    Ok(detached.with_weak_parent(weak_parent, parent_agile))
}

fn string_result<'py>(
    py: Python<'py>,
    out: Option<dynwinrt::WinRTValue>,
) -> PyResult<Bound<'py, PyString>> {
    let out = out.ok_or_else(|| PyRuntimeError::new_err("invoke_hstring_to_str: no result"))?;
    match out {
        dynwinrt::WinRTValue::HString(res_hs) => wide_to_py_str_preserving_surrogates(py, &res_hs),
        other => {
            let kind = other.get_type_kind();
            if other.contains_com_references() {
                detach_native(py, other, drop);
            }
            Err(PyRuntimeError::new_err(format!(
                "invoke_hstring_to_str: expected HString result, got {:?}",
                kind
            )))
        }
    }
}

fn bool_result(py: Python<'_>, out: Option<dynwinrt::WinRTValue>) -> PyResult<bool> {
    let out = out.ok_or_else(|| PyRuntimeError::new_err("invoke_obj_to_bool: no result"))?;
    match out {
        dynwinrt::WinRTValue::Bool(flag) => Ok(flag),
        other => {
            let kind = other.get_type_kind();
            if other.contains_com_references() {
                detach_native(py, other, drop);
            }
            Err(PyRuntimeError::new_err(format!(
                "invoke_obj_to_bool: expected Bool result, got {:?}",
                kind
            )))
        }
    }
}

#[inline]
fn invoke_handle_single_or_first(
    method: &dynwinrt::MethodHandle,
    raw: *mut std::ffi::c_void,
    args: &[dynwinrt::WinRTValue],
) -> dynwinrt::Result<Option<dynwinrt::WinRTValue>> {
    if method.out_count() <= 1 {
        method.invoke_single(raw, args)
    } else {
        Ok(method.invoke(raw, args)?.into_iter().next())
    }
}

fn unbound_async_receiver_error(operation: &str) -> PyErr {
    PyTypeError::new_err(format!(
        "{operation}: cannot invoke an unbound MethodHandle directly on an Async value; \
         cast() to the target interface or use a get_*_on_iid() fast path"
    ))
}

impl DynWinRTMethodHandle {
    fn object_getter(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        operation: &str,
    ) -> PyResult<DetachedValue> {
        let method = &self.0;
        let is_create_ref = method.is_memory_buffer_create_reference();
        let (has_owner, release_any_thread) = if is_create_ref {
            obj.get().owner_agility()?
        } else {
            (false, false)
        };
        let receiver = self.pin_method_receiver(obj, operation)?;
        self.call_method_receiver(py, receiver, operation, move |object| {
            let detached = DetachedValue::resolve(method.call_getter_object(object.as_raw())?)?;
            if is_create_ref {
                attach_memory_buffer_parent(detached, object, has_owner, release_any_thread)
            } else {
                Ok(detached)
            }
        })
    }

    fn pin_object_arc(
        obj: &Bound<'_, DynWinRTValue>,
        operation: &str,
    ) -> PyResult<PinnedArcReceiver> {
        let value_arc = obj.get().snapshot_live_arc()?;
        match &*value_arc {
            dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => {
                Ok(PinnedArcReceiver(value_arc))
            }
            other => {
                let kind = value_kind(other);
                drop_pinned_receiver_off_gil(obj.py(), PinnedArcReceiver(value_arc));
                Err(non_object_receiver_error(operation, kind))
            }
        }
    }

    fn pin_method_receiver(
        &self,
        obj: &Bound<'_, DynWinRTValue>,
        operation: &str,
    ) -> PyResult<PinnedArcReceiver> {
        let value_arc = obj.get().snapshot_live_arc()?;
        match &*value_arc {
            dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => {
                Ok(PinnedArcReceiver(value_arc))
            }
            dynwinrt::WinRTValue::Async(_) => {
                if self.0.interface_iid() == GUID::zeroed() {
                    drop_pinned_receiver_off_gil(obj.py(), PinnedArcReceiver(value_arc));
                    return Err(unbound_async_receiver_error(operation));
                }
                Ok(PinnedArcReceiver(value_arc))
            }
            other => {
                let kind = value_kind(other);
                drop_pinned_receiver_off_gil(obj.py(), PinnedArcReceiver(value_arc));
                Err(non_object_receiver_error(operation, kind))
            }
        }
    }

    fn pin_com_arc_with_context(
        obj: &Bound<'_, DynWinRTValue>,
        operation: &str,
    ) -> PyResult<(
        PinnedArcReceiver,
        Option<crate::com_borrowed::RetainedComContextSlot>,
    )> {
        let receiver_cell = obj.get();
        let current = receiver_cell.probe_access_owner();
        let (value_arc, com_context) = {
            let state = receiver_cell.lock_state()?;
            receiver_cell.ensure_live_state(&state, current)?;
            let value_arc = state
                .value
                .as_ref()
                .map(Arc::clone)
                .ok_or_else(released_receiver_error)?;
            (value_arc, state.com_context.clone())
        };
        match &*value_arc {
            dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => {
                Ok((PinnedArcReceiver(value_arc), com_context))
            }
            dynwinrt::WinRTValue::Async(_) => Ok((PinnedArcReceiver(value_arc), com_context)),
            other => {
                let kind = value_kind(other);
                drop_pinned_receiver_off_gil(obj.py(), PinnedArcReceiver(value_arc));
                Err(non_object_receiver_error(operation, kind))
            }
        }
    }

    fn pin_argument(
        method: &dynwinrt::MethodHandle,
        operation: &str,
        index: usize,
        arg: &Bound<'_, PyAny>,
    ) -> PyResult<PinnedArcReceiver> {
        if let Ok(value) = arg.cast::<DynWinRTValue>() {
            return value
                .get()
                .pin_input_arc(operation, InputSlot::Argument(index))
                .map(PinnedArcReceiver);
        }
        let Some(typ) = method
            .in_param_types()
            .nth(index)
            .filter(|t| matches!(t.kind(), dynwinrt::TypeKind::Struct(_)))
        else {
            return Err(PyTypeError::new_err(format!(
                "{operation} argument {index} requires DynWinRTValue"
            )));
        };
        let data = if let Ok(s) = arg.cast::<DynWinRTStruct>() {
            s.get().with_pinned_data(arg.py(), |data| {
                if data.type_handle() != &typ {
                    return Err(PyTypeError::new_err(format!(
                        "{operation} argument {index} expected {}, got {}",
                        typ.display_name(),
                        data.type_handle().display_name()
                    )));
                }
                Ok(if typ.contains_com_references() {
                    detach_native(arg.py(), data, Clone::clone)
                } else {
                    data.clone()
                })
            })?
        } else {
            struct_fields::pack(&typ, arg.cast::<PyTuple>()?)?
        };
        Ok(PinnedArcReceiver(Arc::new(dynwinrt::WinRTValue::Struct(
            data,
        ))))
    }

    fn pin_input_arcs(
        method: &dynwinrt::MethodHandle,
        py: Python<'_>,
        operation: &str,
        args: &[Py<PyAny>],
    ) -> PyResult<Vec<PinnedArcReceiver>> {
        let mut pinned = Vec::with_capacity(args.len());
        for (index, arg) in args.iter().enumerate() {
            match Self::pin_argument(method, operation, index, arg.bind(py)) {
                Ok(arc) => pinned.push(arc),
                Err(err) => {
                    drop_pinned_receivers_off_gil(py, pinned);
                    return Err(err);
                }
            }
        }
        Ok(pinned)
    }

    fn call_method_receiver<O: SameThreadNative>(
        &self,
        py: Python<'_>,
        receiver: PinnedArcReceiver,
        operation: &str,
        call: impl FnOnce(&IUnknown) -> dynwinrt::Result<O> + Send,
    ) -> PyResult<O> {
        let method = &self.0;
        let result = detach_native(py, receiver, move |receiver| {
            receiver.with_method_receiver(method, call)
        });
        match result {
            Some(result) => result.map_err(map_dynwinrt_error),
            None => Err(unbound_async_receiver_error(operation)),
        }
    }

    fn call_method_on_iid<O: SameThreadNative>(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        iid: &WinGUID,
        operation: &str,
        call: impl FnOnce(&IUnknown) -> dynwinrt::Result<O> + Send,
    ) -> PyResult<O> {
        let registered_iid = self.0.interface_iid();
        if registered_iid != GUID::zeroed() && registered_iid != iid.0 {
            return Err(PyRuntimeError::new_err(format!(
                "{operation}: iid does not match the method handle's registered interface IID"
            )));
        }
        let (receiver, com_context) = Self::pin_com_arc_with_context(obj, operation)?;
        let target_iid = iid.0;
        detach_native(
            py,
            (receiver, com_context),
            move |(receiver, com_context)| {
                if let Some(ref ctx) = com_context {
                    match &*receiver.0 {
                        dynwinrt::WinRTValue::Object(object) => {
                            ctx.ensure_tracked_idle_off_gil(object)?;
                        }
                        dynwinrt::WinRTValue::Async(_) => {
                            ctx.ensure_tracked_idle_slot_off_gil()?;
                        }
                        _ => {}
                    }
                }
                let queried = receiver.query_iunknown(&target_iid)?;
                let output = call(&queried)?;
                drop(queried);
                drop(com_context);
                drop(receiver);
                Ok::<O, dynwinrt::Error>(output)
            },
        )
        .map_err(map_dynwinrt_error)
    }

    fn invoke_detached_with<O: SameThreadNative>(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        args: Vec<Py<PyAny>>,
        operation: &str,
        finish: impl FnOnce(&IUnknown, Vec<dynwinrt::WinRTValue>) -> dynwinrt::Result<O> + Send,
    ) -> PyResult<O> {
        crate::tracking::preflight_active_scope_owner(py)?;
        let receiver = Self::pin_object_arc(obj, operation)?;
        let pinned_args = match Self::pin_input_arcs(&self.0, py, operation, &args) {
            Ok(pinned) => pinned,
            Err(err) => {
                drop_pinned_receiver_off_gil(py, receiver);
                return Err(err);
            }
        };
        let method = &self.0;
        detach_native(
            py,
            (receiver, pinned_args),
            move |(receiver, pinned_args)| {
                let dynwinrt::WinRTValue::Object(object) = &*receiver.0 else {
                    unreachable!("pin_object_arc verified Object");
                };
                let owned_args: Vec<dynwinrt::WinRTValue> =
                    pinned_args.iter().map(|a| (*a.0).clone()).collect();
                let results = method.invoke(object.as_raw(), &owned_args)?;
                let out = finish(object, results);
                drop(owned_args);
                drop(pinned_args);
                drop(receiver);
                out
            },
        )
        .map_err(map_dynwinrt_error)
    }

    fn finish_single_result(
        result: Option<dynwinrt::WinRTValue>,
        receiver: &IUnknown,
        is_create_ref: bool,
        receiver_has_owner: bool,
        receiver_release_any_thread: bool,
    ) -> dynwinrt::Result<DetachedValue> {
        match result {
            Some(value) => {
                let detached = DetachedValue::resolve(value)?;
                if is_create_ref {
                    attach_memory_buffer_parent(
                        detached,
                        receiver,
                        receiver_has_owner,
                        receiver_release_any_thread,
                    )
                } else {
                    Ok(detached)
                }
            }
            None => Ok(DetachedValue::scalar(dynwinrt::WinRTValue::I32(0))),
        }
    }

    fn invoke_single(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        args: Vec<Py<PyAny>>,
        operation: &str,
    ) -> PyResult<Py<DynWinRTValue>> {
        crate::tracking::preflight_active_scope_owner(py)?;
        let is_create_ref = self.0.is_memory_buffer_create_reference();
        let (receiver_has_owner, receiver_release_any_thread) = if is_create_ref {
            obj.get().owner_agility()?
        } else {
            (false, false)
        };
        let receiver = Self::pin_object_arc(obj, operation)?;
        let method = &self.0;
        let value = match args.as_slice() {
            [] => detach_native(py, receiver, move |receiver| {
                let dynwinrt::WinRTValue::Object(object) = &*receiver.0 else {
                    unreachable!("pin_object_arc verified Object");
                };
                let result = invoke_handle_single_or_first(method, object.as_raw(), &[])?;
                Self::finish_single_result(
                    result,
                    object,
                    is_create_ref,
                    receiver_has_owner,
                    receiver_release_any_thread,
                )
            }),
            [a0] => {
                let arg0 = match Self::pin_argument(method, operation, 0, a0.bind(py)) {
                    Ok(arc) => arc,
                    Err(err) => {
                        drop_pinned_receiver_off_gil(py, receiver);
                        return Err(err);
                    }
                };
                detach_native(py, (receiver, arg0), move |(receiver, arg0)| {
                    let dynwinrt::WinRTValue::Object(object) = &*receiver.0 else {
                        unreachable!("pin_object_arc verified Object");
                    };
                    let result = invoke_handle_single_or_first(
                        method,
                        object.as_raw(),
                        std::slice::from_ref(&*arg0.0),
                    )?;
                    let out = Self::finish_single_result(
                        result,
                        object,
                        is_create_ref,
                        receiver_has_owner,
                        receiver_release_any_thread,
                    );
                    drop(arg0);
                    drop(receiver);
                    out
                })
            }
            [a0, a1] => {
                let arg0 = match Self::pin_argument(method, operation, 0, a0.bind(py)) {
                    Ok(arc) => arc,
                    Err(err) => {
                        drop_pinned_receiver_off_gil(py, receiver);
                        return Err(err);
                    }
                };
                let arg1 = match Self::pin_argument(method, operation, 1, a1.bind(py)) {
                    Ok(arc) => arc,
                    Err(err) => {
                        drop_pinned_receivers_off_gil(py, vec![receiver, arg0]);
                        return Err(err);
                    }
                };
                detach_native(py, (receiver, arg0, arg1), move |(receiver, arg0, arg1)| {
                    let dynwinrt::WinRTValue::Object(object) = &*receiver.0 else {
                        unreachable!("pin_object_arc verified Object");
                    };
                    let owned = [(*arg0.0).clone(), (*arg1.0).clone()];
                    let result = invoke_handle_single_or_first(method, object.as_raw(), &owned)?;
                    let out = Self::finish_single_result(
                        result,
                        object,
                        is_create_ref,
                        receiver_has_owner,
                        receiver_release_any_thread,
                    );
                    drop(owned);
                    drop(arg1);
                    drop(arg0);
                    drop(receiver);
                    out
                })
            }
            _ => {
                let pinned_args = match Self::pin_input_arcs(method, py, operation, &args) {
                    Ok(pinned) => pinned,
                    Err(err) => {
                        drop_pinned_receiver_off_gil(py, receiver);
                        return Err(err);
                    }
                };
                detach_native(
                    py,
                    (receiver, pinned_args),
                    move |(receiver, pinned_args)| {
                        let dynwinrt::WinRTValue::Object(object) = &*receiver.0 else {
                            unreachable!("pin_object_arc verified Object");
                        };
                        let owned_args: Vec<dynwinrt::WinRTValue> =
                            pinned_args.iter().map(|a| (*a.0).clone()).collect();
                        let result =
                            invoke_handle_single_or_first(method, object.as_raw(), &owned_args)?;
                        let out = Self::finish_single_result(
                            result,
                            object,
                            is_create_ref,
                            receiver_has_owner,
                            receiver_release_any_thread,
                        );
                        drop(owned_args);
                        drop(pinned_args);
                        drop(receiver);
                        out
                    },
                )
            }
        }
        .map_err(map_dynwinrt_error)?;
        tracked_detached_value(py, value)
    }

    fn invoke_typed_single_value(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        operation: &str,
        no_result_error: &'static str,
        arg: dynwinrt::WinRTValue,
    ) -> PyResult<Py<DynWinRTValue>> {
        let is_create_ref = self.0.is_memory_buffer_create_reference();
        let (receiver_has_owner, receiver_release_any_thread) = if is_create_ref {
            obj.get().owner_agility()?
        } else {
            (false, false)
        };
        let receiver = self.pin_method_receiver(obj, operation)?;
        let method = &self.0;
        let result = detach_native(py, (receiver, arg), move |(receiver, arg)| {
            receiver.with_method_receiver(method, |object| {
                let out = invoke_handle_single_or_first(
                    method,
                    object.as_raw(),
                    std::slice::from_ref(&arg),
                )?;
                match out {
                    Some(value) => {
                        let detached = DetachedValue::resolve(value)?;
                        if is_create_ref {
                            Ok(Some(attach_memory_buffer_parent(
                                detached,
                                object,
                                receiver_has_owner,
                                receiver_release_any_thread,
                            )?))
                        } else {
                            Ok(Some(detached))
                        }
                    }
                    None => Ok(None),
                }
            })
        });
        let value = match result {
            Some(res) => res.map_err(map_dynwinrt_error)?,
            None => return Err(unbound_async_receiver_error(operation)),
        }
        .ok_or_else(|| PyRuntimeError::new_err(no_result_error))?;
        tracked_detached_value(py, value)
    }

    fn call_com_receiver<O: SameThreadNative>(
        py: Python<'_>,
        receiver: &PinnedReceiver,
        operation: &str,
        call: impl FnOnce(&IUnknown) -> dynwinrt::Result<O> + Send,
    ) -> PyResult<O> {
        let result = detach_native(py, receiver, move |receiver| receiver.with_iunknown(call));
        match result {
            Some(result) => result.map_err(map_dynwinrt_error),
            None => Err(non_object_receiver_error(operation, "Async")),
        }
    }
}

#[pymethods]
impl DynWinRTMethodHandle {
    fn bind_factory(
        &self,
        class_name: &str,
        iid: &WinGUID,
    ) -> PyResult<DynWinRTFactoryMethodHandle> {
        if iid.0 == GUID::zeroed() || self.0.interface_iid() != iid.0 {
            return Err(PyRuntimeError::new_err(
                "bind_factory(): iid does not match the method handle's registered interface IID",
            ));
        }
        Ok(DynWinRTFactoryMethodHandle {
            method: self.0.clone(),
            class_name: Arc::from(class_name),
            iid: iid.0,
        })
    }

    /// Invoke this method on a COM object, releasing the Python GIL on the
    /// caller's native thread so other Python threads and cross-thread native
    /// callbacks can run without blocking or deadlocking.
    fn invoke(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        args: Vec<Py<PyAny>>,
    ) -> PyResult<Py<DynWinRTValue>> {
        self.invoke_single(py, obj, args, "invoke()")
    }

    /// Compatibility alias for `invoke()`. Both release the Python GIL on the
    /// caller's native thread.
    fn invoke_detached(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        args: Vec<Py<PyAny>>,
    ) -> PyResult<Py<DynWinRTValue>> {
        self.invoke_single(py, obj, args, "invoke_detached()")
    }

    /// Like `invoke`, but returns all out-parameters as a list.
    /// Used for methods with multiple out params (e.g. IVector.IndexOf → [index, found]).
    fn invoke_all(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        args: Vec<Py<PyAny>>,
    ) -> PyResult<Vec<Py<DynWinRTValue>>> {
        let is_create_ref = self.0.is_memory_buffer_create_reference();
        let (receiver_has_owner, receiver_release_any_thread) = if is_create_ref {
            obj.get().owner_agility()?
        } else {
            (false, false)
        };
        let results =
            self.invoke_detached_with(py, obj, args, "invoke_all()", move |receiver, results| {
                let mut resolved = results
                    .into_iter()
                    .map(DetachedValue::resolve)
                    .collect::<dynwinrt::Result<Vec<_>>>()?;
                if is_create_ref && !resolved.is_empty() {
                    let first = resolved.remove(0);
                    let updated = attach_memory_buffer_parent(
                        first,
                        receiver,
                        receiver_has_owner,
                        receiver_release_any_thread,
                    )?;
                    resolved.insert(0, updated);
                }
                Ok(resolved)
            })?;
        results
            .into_iter()
            .map(|value| tracked_detached_value(py, value))
            .collect()
    }

    /// Invoke a WinRT composable factory with a runtime-provided outer host.
    #[allow(clippy::too_many_arguments)]
    fn invoke_composed(
        &self,
        py: Python<'_>,
        factory: &Bound<'_, DynWinRTValue>,
        args: Vec<Py<DynWinRTValue>>,
        outer_index: usize,
        inner_output_index: usize,
        instance_output_index: usize,
        agile: bool,
    ) -> PyResult<Py<DynWinRTValue>> {
        let factory = pin_com_receiver(factory, "invoke_composed() factory")?;
        let args = native_arguments(py, "invoke_composed()", args)?;
        let args_slice = args.as_slice();
        let method = &self.0;
        let value =
            Self::call_com_receiver(py, &factory, "invoke_composed() factory", move |factory| {
                let value = dynwinrt::compose_winrt(
                    factory,
                    method,
                    args_slice,
                    outer_index,
                    inner_output_index,
                    instance_output_index,
                    agile,
                )?;
                DetachedValue::resolve(value)
            })?;
        tracked_detached_value(py, value)
    }

    /// Invoke a composable factory with metadata-described local overrides.
    #[allow(clippy::too_many_arguments)]
    fn invoke_composed_with_overrides(
        &self,
        py: Python<'_>,
        factory: &Bound<'_, DynWinRTValue>,
        args: Vec<Py<DynWinRTValue>>,
        outer_index: usize,
        inner_output_index: usize,
        instance_output_index: usize,
        agile: bool,
        override_interfaces: Vec<PyRef<'_, DynWinRTOverrideInterface>>,
    ) -> PyResult<Py<DynWinRTValue>> {
        if override_interfaces.is_empty() {
            drop(override_interfaces);
            return self.invoke_composed(
                py,
                factory,
                args,
                outer_index,
                inner_output_index,
                instance_output_index,
                agile,
            );
        }
        let factory = pin_com_receiver(factory, "invoke_composed_with_overrides() factory")?;
        let args = native_arguments(py, "invoke_composed_with_overrides()", args)?;
        let args_slice = args.as_slice();
        let (plan, callback, _weak_cells, _interpreter) =
            prepare_composed_overrides(py, &override_interfaces)?;
        drop(override_interfaces);
        let method = &self.0;
        let value = Self::call_com_receiver(
            py,
            &factory,
            "invoke_composed_with_overrides() factory",
            move |factory| {
                let value = dynwinrt::compose_winrt_with_override_plans(
                    factory,
                    method,
                    args_slice,
                    outer_index,
                    inner_output_index,
                    instance_output_index,
                    agile,
                    plan,
                    callback,
                )?;
                DetachedValue::resolve(value)
            },
        )?;
        tracked_detached_value(py, value)
    }

    /// Invoke a composable factory with complete-signature local overrides and
    /// return `(instance, composition_owner)` for GC cycle-breaking and diagnostics.
    #[allow(clippy::too_many_arguments)]
    fn invoke_composed_with_plan(
        &self,
        py: Python<'_>,
        factory: &Bound<'_, DynWinRTValue>,
        args: Vec<Py<DynWinRTValue>>,
        outer_index: usize,
        inner_output_index: usize,
        instance_output_index: usize,
        agile: bool,
        override_interfaces: Vec<PyRef<'_, DynWinRTOverrideInterface>>,
    ) -> PyResult<(Py<DynWinRTValue>, Option<Py<DynWinRTCompositionOwner>>)> {
        if override_interfaces.is_empty() {
            drop(override_interfaces);
            let value = self.invoke_composed(
                py,
                factory,
                args,
                outer_index,
                inner_output_index,
                instance_output_index,
                agile,
            )?;
            return Ok((value, None));
        }
        let factory = pin_com_receiver(factory, "invoke_composed_with_plan() factory")?;
        let args = native_arguments(py, "invoke_composed_with_plan()", args)?;
        let args_slice = args.as_slice();
        let (plan, callback, weak_cells, interpreter) =
            prepare_composed_overrides(py, &override_interfaces)?;
        drop(override_interfaces);
        let method = &self.0;
        let (value, controller) = Self::call_com_receiver(
            py,
            &factory,
            "invoke_composed_with_plan() factory",
            move |factory| {
                let (value, controller) =
                    dynwinrt::compose_winrt_with_override_plans_and_controller(
                        factory,
                        method,
                        args_slice,
                        outer_index,
                        inner_output_index,
                        instance_output_index,
                        agile,
                        plan,
                        callback,
                    )?;
                Ok((DetachedValue::resolve(value)?, controller))
            },
        )?;
        let py_value = tracked_detached_value(py, value)?;
        let owner = Py::new(
            py,
            DynWinRTCompositionOwner {
                controller,
                callbacks: weak_cells,
                interpreter,
                linked_live_count: Arc::new(AtomicUsize::new(0)),
            },
        )?;
        py_value
            .get()
            .set_composition_link(ComposedValueLink::attach(py, &owner))?;
        Ok((py_value, Some(owner)))
    }

    // --- Fast paths: skip Vec alloc + direct UTF-16 for common getter/setter/invoke patterns ---

    /// Getter → string (0 args, direct UTF-16 PyUnicode, zero Vec allocation)
    fn get_string<'py>(
        &self,
        py: Python<'py>,
        obj: &Bound<'_, DynWinRTValue>,
    ) -> PyResult<Bound<'py, PyString>> {
        let receiver = self.pin_method_receiver(obj, "get_string()")?;
        let method = &self.0;
        let hs = self.call_method_receiver(py, receiver, "get_string()", move |object| {
            method.call_getter_hstring(object.as_raw())
        })?;
        wide_to_py_str_preserving_surrogates(py, &hs)
    }

    /// Getter → i32 (0 args, zero Vec allocation)
    fn get_i32(&self, py: Python<'_>, obj: &Bound<'_, DynWinRTValue>) -> PyResult<i32> {
        let receiver = self.pin_method_receiver(obj, "get_i32()")?;
        let method = &self.0;
        self.call_method_receiver(py, receiver, "get_i32()", move |object| {
            method.call_getter_i32(object.as_raw())
        })
    }

    /// Getter → u32 (0 args, zero Vec allocation)
    fn get_u32(&self, py: Python<'_>, obj: &Bound<'_, DynWinRTValue>) -> PyResult<u32> {
        let receiver = self.pin_method_receiver(obj, "get_u32()")?;
        let method = &self.0;
        self.call_method_receiver(py, receiver, "get_u32()", move |object| {
            method.call_getter_u32(object.as_raw())
        })
    }

    /// Getter → i64 (0 args, zero Vec allocation)
    fn get_i64(&self, py: Python<'_>, obj: &Bound<'_, DynWinRTValue>) -> PyResult<i64> {
        let receiver = self.pin_method_receiver(obj, "get_i64()")?;
        let method = &self.0;
        self.call_method_receiver(py, receiver, "get_i64()", move |object| {
            method.call_getter_i64(object.as_raw())
        })
    }

    /// Getter → u64 (0 args, zero Vec allocation)
    fn get_u64(&self, py: Python<'_>, obj: &Bound<'_, DynWinRTValue>) -> PyResult<u64> {
        let receiver = self.pin_method_receiver(obj, "get_u64()")?;
        let method = &self.0;
        self.call_method_receiver(py, receiver, "get_u64()", move |object| {
            method.call_getter_u64(object.as_raw())
        })
    }

    /// Getter → f32 (0 args, zero Vec allocation)
    fn get_f32(&self, py: Python<'_>, obj: &Bound<'_, DynWinRTValue>) -> PyResult<f64> {
        let receiver = self.pin_method_receiver(obj, "get_f32()")?;
        let method = &self.0;
        let value = self.call_method_receiver(py, receiver, "get_f32()", move |object| {
            method.call_getter_f32(object.as_raw())
        })?;
        Ok(f64::from(value))
    }

    /// Getter → f64 (0 args, zero Vec allocation)
    fn get_f64(&self, py: Python<'_>, obj: &Bound<'_, DynWinRTValue>) -> PyResult<f64> {
        let receiver = self.pin_method_receiver(obj, "get_f64()")?;
        let method = &self.0;
        self.call_method_receiver(py, receiver, "get_f64()", move |object| {
            method.call_getter_f64(object.as_raw())
        })
    }

    /// Getter → bool (0 args, zero Vec allocation)
    fn get_bool(&self, py: Python<'_>, obj: &Bound<'_, DynWinRTValue>) -> PyResult<bool> {
        let receiver = self.pin_method_receiver(obj, "get_bool()")?;
        let method = &self.0;
        self.call_method_receiver(py, receiver, "get_bool()", move |object| {
            method.call_getter_bool(object.as_raw())
        })
    }

    /// Getter → DynWinRTValue object (0 args, zero Vec allocation)
    fn get_obj(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
    ) -> PyResult<Py<DynWinRTValue>> {
        tracked_detached_value(py, self.object_getter(py, obj, "get_obj()")?)
    }

    fn get_obj_or_none(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
    ) -> PyResult<Option<Py<DynWinRTValue>>> {
        crate::tracking::preflight_active_scope_owner(py)?;
        track_nullable_object(py, self.object_getter(py, obj, "get_obj_or_none()")?)
    }

    // --- Fused non-default interface getters: QI + call + deterministic Release in one detach ---

    fn get_string_on_iid<'py>(
        &self,
        py: Python<'py>,
        obj: &Bound<'_, DynWinRTValue>,
        iid: &WinGUID,
    ) -> PyResult<Bound<'py, PyString>> {
        let method = &self.0;
        let hs = self.call_method_on_iid(py, obj, iid, "get_string_on_iid()", move |queried| {
            method.call_getter_hstring(queried.as_raw())
        })?;
        wide_to_py_str_preserving_surrogates(py, &hs)
    }

    fn get_i32_on_iid(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        iid: &WinGUID,
    ) -> PyResult<i32> {
        let method = &self.0;
        self.call_method_on_iid(py, obj, iid, "get_i32_on_iid()", move |queried| {
            method.call_getter_i32(queried.as_raw())
        })
    }

    fn get_u32_on_iid(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        iid: &WinGUID,
    ) -> PyResult<u32> {
        let method = &self.0;
        self.call_method_on_iid(py, obj, iid, "get_u32_on_iid()", move |queried| {
            method.call_getter_u32(queried.as_raw())
        })
    }

    fn get_bool_on_iid(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        iid: &WinGUID,
    ) -> PyResult<bool> {
        let method = &self.0;
        self.call_method_on_iid(py, obj, iid, "get_bool_on_iid()", move |queried| {
            method.call_getter_bool(queried.as_raw())
        })
    }

    fn get_f64_on_iid(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        iid: &WinGUID,
    ) -> PyResult<f64> {
        let method = &self.0;
        self.call_method_on_iid(py, obj, iid, "get_f64_on_iid()", move |queried| {
            method.call_getter_f64(queried.as_raw())
        })
    }

    fn get_obj_on_iid(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        iid: &WinGUID,
    ) -> PyResult<Py<DynWinRTValue>> {
        let is_create_ref = self.0.is_memory_buffer_create_reference();
        let (receiver_has_owner, receiver_release_any_thread) = if is_create_ref {
            obj.get().owner_agility()?
        } else {
            (false, false)
        };
        let method = &self.0;
        let value = self.call_method_on_iid(py, obj, iid, "get_obj_on_iid()", move |queried| {
            let detached = DetachedValue::resolve(method.call_getter_object(queried.as_raw())?)?;
            if is_create_ref {
                attach_memory_buffer_parent(
                    detached,
                    queried,
                    receiver_has_owner,
                    receiver_release_any_thread,
                )
            } else {
                Ok(detached)
            }
        })?;
        tracked_detached_value(py, value)
    }

    // --- Fast setters ---

    fn set_hstring(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        value: &Bound<'_, PyString>,
    ) -> PyResult<()> {
        let receiver = self.pin_method_receiver(obj, "set_hstring()")?;
        let hs = match py_str_to_hstring(value) {
            Ok(hs) => hs,
            Err(err) => {
                drop_pinned_receiver_off_gil(py, receiver);
                return Err(err);
            }
        };
        let method = &self.0;
        let result = detach_native(py, (receiver, hs), move |(receiver, hs)| {
            receiver.with_method_receiver(method, |object| {
                method.call_setter_hstring(object.as_raw(), &hs)
            })
        });
        match result {
            Some(res) => res.map_err(map_dynwinrt_error),
            None => Err(unbound_async_receiver_error("set_hstring()")),
        }
    }

    fn set_bool(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        value: bool,
    ) -> PyResult<()> {
        let receiver = self.pin_method_receiver(obj, "set_bool()")?;
        let method = &self.0;
        self.call_method_receiver(py, receiver, "set_bool()", move |object| {
            method.call_setter_bool(object.as_raw(), value)
        })
    }

    fn set_i32(&self, py: Python<'_>, obj: &Bound<'_, DynWinRTValue>, value: i32) -> PyResult<()> {
        let receiver = self.pin_method_receiver(obj, "set_i32()")?;
        let method = &self.0;
        self.call_method_receiver(py, receiver, "set_i32()", move |object| {
            method.call_setter_i32(object.as_raw(), value)
        })
    }

    fn set_u32(&self, py: Python<'_>, obj: &Bound<'_, DynWinRTValue>, value: u32) -> PyResult<()> {
        let receiver = self.pin_method_receiver(obj, "set_u32()")?;
        let method = &self.0;
        self.call_method_receiver(py, receiver, "set_u32()", move |object| {
            method.call_setter_u32(object.as_raw(), value)
        })
    }

    fn set_i64(&self, py: Python<'_>, obj: &Bound<'_, DynWinRTValue>, value: i64) -> PyResult<()> {
        let receiver = self.pin_method_receiver(obj, "set_i64()")?;
        let method = &self.0;
        self.call_method_receiver(py, receiver, "set_i64()", move |object| {
            method.call_setter_i64(object.as_raw(), value)
        })
    }

    fn set_u64(&self, py: Python<'_>, obj: &Bound<'_, DynWinRTValue>, value: u64) -> PyResult<()> {
        let receiver = self.pin_method_receiver(obj, "set_u64()")?;
        let method = &self.0;
        self.call_method_receiver(py, receiver, "set_u64()", move |object| {
            method.call_setter_u64(object.as_raw(), value)
        })
    }

    fn set_f32(&self, py: Python<'_>, obj: &Bound<'_, DynWinRTValue>, value: f32) -> PyResult<()> {
        let receiver = self.pin_method_receiver(obj, "set_f32()")?;
        let method = &self.0;
        self.call_method_receiver(py, receiver, "set_f32()", move |object| {
            method.call_setter_f32(object.as_raw(), value)
        })
    }

    fn set_f64(&self, py: Python<'_>, obj: &Bound<'_, DynWinRTValue>, value: f64) -> PyResult<()> {
        let receiver = self.pin_method_receiver(obj, "set_f64()")?;
        let method = &self.0;
        self.call_method_receiver(py, receiver, "set_f64()", move |object| {
            method.call_setter_f64(object.as_raw(), value)
        })
    }

    fn set_obj(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        value: &Bound<'_, DynWinRTValue>,
    ) -> PyResult<()> {
        let receiver = self.pin_method_receiver(obj, "set_obj()")?;
        let arg = match value
            .get()
            .pin_input_arc("set_obj()", InputSlot::Argument(0))
        {
            Ok(arc) => PinnedArcReceiver(arc),
            Err(err) => {
                drop_pinned_receiver_off_gil(py, receiver);
                return Err(err);
            }
        };
        let method = &self.0;
        let result = detach_native(py, (receiver, arg), move |(receiver, arg)| {
            let out = receiver.with_method_receiver(method, |object| {
                method.call_setter_object(object.as_raw(), &arg.0)
            });
            drop(arg);
            drop(receiver);
            out
        });
        match result {
            Some(res) => res.map_err(map_dynwinrt_error),
            None => Err(unbound_async_receiver_error("set_obj()")),
        }
    }

    // --- Typed 1-in & 2-in direct invokes ---

    /// 1-arg invoke with hstring input → DynWinRTValue result
    fn invoke_hstring(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        arg: &Bound<'_, PyString>,
    ) -> PyResult<Py<DynWinRTValue>> {
        let is_create_ref = self.0.is_memory_buffer_create_reference();
        let (receiver_has_owner, receiver_release_any_thread) = if is_create_ref {
            obj.get().owner_agility()?
        } else {
            (false, false)
        };
        let receiver = self.pin_method_receiver(obj, "invoke_hstring()")?;
        let hs = match py_str_to_hstring(arg) {
            Ok(hs) => hs,
            Err(err) => {
                drop_pinned_receiver_off_gil(py, receiver);
                return Err(err);
            }
        };
        let method = &self.0;
        let result = detach_native(py, (receiver, hs), move |(receiver, hs)| {
            receiver.with_method_receiver(method, |object| {
                let out = invoke_handle_single_or_first(
                    method,
                    object.as_raw(),
                    &[dynwinrt::WinRTValue::HString(hs)],
                )?;
                match out {
                    Some(value) => {
                        let detached = DetachedValue::resolve(value)?;
                        if is_create_ref {
                            Ok(Some(attach_memory_buffer_parent(
                                detached,
                                object,
                                receiver_has_owner,
                                receiver_release_any_thread,
                            )?))
                        } else {
                            Ok(Some(detached))
                        }
                    }
                    None => Ok(None),
                }
            })
        });
        let value = match result {
            Some(res) => res.map_err(map_dynwinrt_error)?,
            None => return Err(unbound_async_receiver_error("invoke_hstring()")),
        }
        .ok_or_else(|| PyRuntimeError::new_err("invoke_hstring: no result"))?;
        tracked_detached_value(py, value)
    }

    /// 2-arg invoke with two hstring inputs → DynWinRTValue result
    fn invoke_2_hstring(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        arg1: &Bound<'_, PyString>,
        arg2: &Bound<'_, PyString>,
    ) -> PyResult<Py<DynWinRTValue>> {
        let is_create_ref = self.0.is_memory_buffer_create_reference();
        let (receiver_has_owner, receiver_release_any_thread) = if is_create_ref {
            obj.get().owner_agility()?
        } else {
            (false, false)
        };
        let receiver = self.pin_method_receiver(obj, "invoke_2_hstring()")?;
        let hs1 = match py_str_to_hstring(arg1) {
            Ok(hs) => hs,
            Err(err) => {
                drop_pinned_receiver_off_gil(py, receiver);
                return Err(err);
            }
        };
        let hs2 = match py_str_to_hstring(arg2) {
            Ok(hs) => hs,
            Err(err) => {
                drop_pinned_receiver_off_gil(py, receiver);
                return Err(err);
            }
        };
        let method = &self.0;
        let result = detach_native(py, (receiver, hs1, hs2), move |(receiver, hs1, hs2)| {
            receiver.with_method_receiver(method, |object| {
                let args = [
                    dynwinrt::WinRTValue::HString(hs1),
                    dynwinrt::WinRTValue::HString(hs2),
                ];
                let out = method.invoke_single(object.as_raw(), &args)?;
                match out {
                    Some(value) => {
                        let detached = DetachedValue::resolve(value)?;
                        if is_create_ref {
                            Ok(Some(attach_memory_buffer_parent(
                                detached,
                                object,
                                receiver_has_owner,
                                receiver_release_any_thread,
                            )?))
                        } else {
                            Ok(Some(detached))
                        }
                    }
                    None => Ok(None),
                }
            })
        });
        let value = match result {
            Some(res) => res.map_err(map_dynwinrt_error)?,
            None => return Err(unbound_async_receiver_error("invoke_2_hstring()")),
        }
        .ok_or_else(|| PyRuntimeError::new_err("invoke_2_hstring: no result"))?;
        tracked_detached_value(py, value)
    }

    /// 1-arg invoke with hstring input → Python str directly (via UTF-16)
    fn invoke_hstring_to_str<'py>(
        &self,
        py: Python<'py>,
        obj: &Bound<'_, DynWinRTValue>,
        arg: &Bound<'_, PyString>,
    ) -> PyResult<Bound<'py, PyString>> {
        let receiver = self.pin_method_receiver(obj, "invoke_hstring_to_str()")?;
        let hs = match py_str_to_hstring(arg) {
            Ok(hs) => hs,
            Err(err) => {
                drop_pinned_receiver_off_gil(py, receiver);
                return Err(err);
            }
        };
        let method = &self.0;
        let result = detach_native(py, (receiver, hs), move |(receiver, hs)| {
            receiver.with_method_receiver(method, |object| {
                method.invoke_single(object.as_raw(), &[dynwinrt::WinRTValue::HString(hs)])
            })
        });
        let out = match result {
            Some(res) => res.map_err(map_dynwinrt_error)?,
            None => return Err(unbound_async_receiver_error("invoke_hstring_to_str()")),
        };
        string_result(py, out)
    }

    /// 1-arg invoke with i32 input → DynWinRTValue result
    fn invoke_i32(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        arg: i32,
    ) -> PyResult<Py<DynWinRTValue>> {
        self.invoke_typed_single_value(
            py,
            obj,
            "invoke_i32()",
            "invoke_i32: no result",
            dynwinrt::WinRTValue::I32(arg),
        )
    }

    /// 1-arg invoke with u32 input → DynWinRTValue result
    fn invoke_u32(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        arg: u32,
    ) -> PyResult<Py<DynWinRTValue>> {
        self.invoke_typed_single_value(
            py,
            obj,
            "invoke_u32()",
            "invoke_u32: no result",
            dynwinrt::WinRTValue::U32(arg),
        )
    }

    /// 1-arg invoke with f64 input → DynWinRTValue result
    fn invoke_f64(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        arg: f64,
    ) -> PyResult<Py<DynWinRTValue>> {
        self.invoke_typed_single_value(
            py,
            obj,
            "invoke_f64()",
            "invoke_f64: no result",
            dynwinrt::WinRTValue::F64(arg),
        )
    }

    /// 1-arg invoke with bool input → DynWinRTValue result
    fn invoke_bool(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        arg: bool,
    ) -> PyResult<Py<DynWinRTValue>> {
        self.invoke_typed_single_value(
            py,
            obj,
            "invoke_bool()",
            "invoke_bool: no result",
            dynwinrt::WinRTValue::Bool(arg),
        )
    }

    /// 1-arg invoke with object/null DynWinRTValue input → DynWinRTValue result
    fn invoke_obj(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        arg: &Bound<'_, DynWinRTValue>,
    ) -> PyResult<Py<DynWinRTValue>> {
        let is_create_ref = self.0.is_memory_buffer_create_reference();
        let (receiver_has_owner, receiver_release_any_thread) = if is_create_ref {
            obj.get().owner_agility()?
        } else {
            (false, false)
        };
        let receiver = self.pin_method_receiver(obj, "invoke_obj()")?;
        let native_arg = match arg
            .get()
            .pin_input_arc("invoke_obj()", InputSlot::Argument(0))
        {
            Ok(arc) => PinnedArcReceiver(arc),
            Err(err) => {
                drop_pinned_receiver_off_gil(py, receiver);
                return Err(err);
            }
        };
        let method = &self.0;
        let result = detach_native(py, (receiver, native_arg), move |(receiver, native_arg)| {
            let out = receiver.with_method_receiver(method, |object| {
                let res = invoke_handle_single_or_first(
                    method,
                    object.as_raw(),
                    std::slice::from_ref(&*native_arg.0),
                )?;
                match res {
                    Some(value) => {
                        let detached = DetachedValue::resolve(value)?;
                        if is_create_ref {
                            Ok(Some(attach_memory_buffer_parent(
                                detached,
                                object,
                                receiver_has_owner,
                                receiver_release_any_thread,
                            )?))
                        } else {
                            Ok(Some(detached))
                        }
                    }
                    None => Ok(None),
                }
            });
            drop(native_arg);
            drop(receiver);
            out
        });
        let value = match result {
            Some(res) => res.map_err(map_dynwinrt_error)?,
            None => return Err(unbound_async_receiver_error("invoke_obj()")),
        }
        .ok_or_else(|| PyRuntimeError::new_err("invoke_obj: no result"))?;
        tracked_detached_value(py, value)
    }

    /// 1-arg invoke with object/null DynWinRTValue input → bool directly
    fn invoke_obj_to_bool(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynWinRTValue>,
        arg: &Bound<'_, DynWinRTValue>,
    ) -> PyResult<bool> {
        let receiver = self.pin_method_receiver(obj, "invoke_obj_to_bool()")?;
        let native_arg = match arg
            .get()
            .pin_input_arc("invoke_obj_to_bool()", InputSlot::Argument(0))
        {
            Ok(arc) => PinnedArcReceiver(arc),
            Err(err) => {
                drop_pinned_receiver_off_gil(py, receiver);
                return Err(err);
            }
        };
        let method = &self.0;
        let result = detach_native(py, (receiver, native_arg), move |(receiver, native_arg)| {
            let out = receiver.with_method_receiver(method, |object| {
                method.invoke_single(object.as_raw(), std::slice::from_ref(&*native_arg.0))
            });
            drop(native_arg);
            drop(receiver);
            out
        });
        let out = match result {
            Some(res) => res.map_err(map_dynwinrt_error)?,
            None => return Err(unbound_async_receiver_error("invoke_obj_to_bool()")),
        };
        bool_result(py, out)
    }
}

// ======================================================================
// DynWinRTValue — main value container
// ======================================================================

struct DynWinRTValueState {
    value: Option<Arc<dynwinrt::WinRTValue>>,
    lifecycle: Lifecycle,
    async_state: Option<Arc<crate::async_runtime::SharedAsyncState>>,
    weak_parent: Option<WeakParent>,
    composition_link: Option<ComposedValueLink>,
    com_context: Option<crate::com_borrowed::RetainedComContextSlot>,
}

#[pyclass(frozen, weakref)]
pub struct DynWinRTValue {
    state: Mutex<DynWinRTValueState>,
    ownership: NativeOwnership,
    access_any_thread: bool,
    release_any_thread: bool,
    identity_raw: AtomicUsize,
    known_iid: Option<GUID>,
    buffer_exports: OnceLock<Arc<AtomicUsize>>,
}

impl Clone for DynWinRTValue {
    fn clone(&self) -> Self {
        let (value_arc, async_state, weak_parent, com_context) = {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            (
                state.value.as_ref().map(Arc::clone),
                state.async_state.clone(),
                state.weak_parent.clone(),
                state.com_context.clone(),
            )
        };
        let cloned_value = value_arc.map(|v| Arc::new((*v).clone()));
        Self {
            state: Mutex::new(DynWinRTValueState {
                lifecycle: cloned_value
                    .as_deref()
                    .map_or(Lifecycle::Released, Lifecycle::live),
                value: cloned_value,
                async_state,
                weak_parent,
                composition_link: None,
                com_context,
            }),
            ownership: self.ownership,
            access_any_thread: self.access_any_thread,
            release_any_thread: self.release_any_thread,
            identity_raw: AtomicUsize::new(self.identity_raw.load(Ordering::Acquire)),
            known_iid: self.known_iid,
            buffer_exports: OnceLock::new(),
        }
    }
}

pub(crate) struct PyBytesBacking(pub(crate) PyBackedBytes);

// Safety: PyBackedBytes is immutable, Send + Sync, and holds no COM references.
unsafe impl dynwinrt::RawArrayBacking for PyBytesBacking {
    fn as_ptr(&self) -> *const u8 {
        self.0.as_ref().as_ptr()
    }

    fn byte_len(&self) -> usize {
        self.0.as_ref().len()
    }

    fn alignment(&self) -> usize {
        1
    }
}

fn snapshot_1d_byte_buffer(data: &Bound<'_, PyAny>) -> PyResult<Vec<u8>> {
    if let Ok(bytes) = data.cast::<PyBytes>() {
        return Ok(bytes.as_bytes().to_vec());
    }
    let py = data.py();
    match PyBuffer::<u8>::get(data) {
        Ok(buf) => {
            if buf.dimensions() != 1 {
                return Err(PyTypeError::new_err(
                    "from_bytes: expected bytes, bytearray, or a 1D 1-byte buffer such as memoryview",
                ));
            }
            // Always snapshot mutable Python buffers via PyBuffer::to_vec rather
            // than forming a `&[u8]` slice directly over memory another thread
            // could mutate concurrently under free-threaded Python.
            buf.to_vec(py)
        }
        Err(err)
            if err.is_instance_of::<PyTypeError>(py) || err.is_instance_of::<PyBufferError>(py) =>
        {
            Err(PyTypeError::new_err(
                "from_bytes: expected bytes, bytearray, or a 1D 1-byte buffer such as memoryview",
            ))
        }
        Err(err) => Err(err),
    }
}

fn u8_array_from_bytes_like(data: &Bound<'_, PyAny>) -> PyResult<dynwinrt::ArrayData> {
    if let Ok(bytes) = data.cast::<PyBytes>() {
        if bytes.as_bytes().is_empty() {
            return Ok(dynwinrt::ArrayData::empty(TABLE.u8_type()));
        }
        let backed = PyBackedBytes::from(bytes.to_owned());
        return dynwinrt::ArrayData::from_raw_backing(
            TABLE.u8_type(),
            Arc::new(PyBytesBacking(backed)),
        )
        .map_err(map_dynwinrt_error);
    }
    let bytes = snapshot_1d_byte_buffer(data)?;
    dynwinrt::ArrayData::from_u8_slice(TABLE.u8_type(), &bytes).map_err(map_dynwinrt_error)
}

#[pyfunction]
pub(crate) fn _dynwinrt_bytes_array_value(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
) -> PyResult<Py<DynWinRTValue>> {
    let array = u8_array_from_bytes_like(data)?;
    Py::new(py, DynWinRTValue::new(dynwinrt::WinRTValue::Array(array)))
}

const IID_IBUFFER: GUID = GUID::from_u128(0x905a0fe0_bc53_11df_8c49_001e4fc686da);

enum WinRtBufferLease {
    IBuffer(dynwinrt::IBufferLease),
    MemoryBuffer(dynwinrt::MemoryBufferLease),
}

impl WinRtBufferLease {
    fn len(&self) -> usize {
        match self {
            Self::IBuffer(lease) => lease.len(),
            Self::MemoryBuffer(lease) => lease.len(),
        }
    }

    fn as_mut_ptr(&mut self) -> *mut u8 {
        match self {
            Self::IBuffer(lease) => lease.as_mut_ptr(),
            Self::MemoryBuffer(lease) => lease.as_mut_ptr(),
        }
    }

    fn quarantine(self) {
        match self {
            Self::IBuffer(lease) => std::mem::forget(lease),
            Self::MemoryBuffer(lease) => lease.quarantine(),
        }
    }
}

#[derive(Clone, Copy)]
enum BufferExportKind {
    Auto,
    IBuffer,
    MemoryBuffer,
    MemoryBufferReference,
}

fn acquire_winrt_buffer_lease(
    value: &dynwinrt::WinRTValue,
    kind: BufferExportKind,
    parent: Option<&IUnknown>,
) -> dynwinrt::Result<WinRtBufferLease> {
    match kind {
        BufferExportKind::IBuffer => {
            dynwinrt::acquire_ibuffer_lease(value).map(WinRtBufferLease::IBuffer)
        }
        BufferExportKind::MemoryBuffer => dynwinrt::acquire_memory_buffer_lease_from_buffer(value)
            .map(WinRtBufferLease::MemoryBuffer),
        BufferExportKind::MemoryBufferReference => {
            dynwinrt::acquire_memory_buffer_lease_from_reference_with_parent(value, parent)
                .map(WinRtBufferLease::MemoryBuffer)
        }
        BufferExportKind::Auto => match dynwinrt::acquire_ibuffer_lease(value) {
            Ok(lease) => Ok(WinRtBufferLease::IBuffer(lease)),
            Err(dynwinrt::Error::WindowsError(err))
                if err.code() == windows::Win32::Foundation::E_NOINTERFACE =>
            {
                dynwinrt::acquire_memory_buffer_lease_with_parent(value, parent)
                    .map(WinRtBufferLease::MemoryBuffer)
            }
            Err(err) => Err(err),
        },
    }
}

fn detect_buffer_export_kind(obj: &Bound<'_, PyAny>) -> BufferExportKind {
    let cls = obj.get_type();
    for attr in ["_dynwinrt_interface_iid", "_dynwinrt_default_iid"] {
        if let Ok(val) = cls.getattr(attr)
            && let Ok(guid) = val.extract::<WinGUID>()
        {
            if guid.0 == IID_IBUFFER {
                return BufferExportKind::IBuffer;
            }
            if guid.0 == dynwinrt::IID_IMEMORY_BUFFER {
                return BufferExportKind::MemoryBuffer;
            }
            if guid.0 == dynwinrt::IID_IMEMORY_BUFFER_REFERENCE {
                return BufferExportKind::MemoryBufferReference;
            }
        }
    }
    BufferExportKind::Auto
}

struct ExportedWinRtBuffer {
    lease: Option<WinRtBufferLease>,
    exports: Arc<AtomicUsize>,
    _owner_value: Py<DynWinRTValue>,
    ownership: NativeOwnership,
    release_any_thread: bool,
    shape: pyo3::ffi::Py_ssize_t,
    stride: pyo3::ffi::Py_ssize_t,
}

unsafe fn export_winrt_buffer_to_py_buffer(
    exporter: *mut pyo3::ffi::PyObject,
    owner: &Bound<'_, DynWinRTValue>,
    kind: BufferExportKind,
    view: *mut pyo3::ffi::Py_buffer,
    flags: std::ffi::c_int,
) -> PyResult<()> {
    if view.is_null() {
        return Err(PyBufferError::new_err("null Py_buffer pointer"));
    }
    unsafe {
        (*view).obj = std::ptr::null_mut();
        (*view).internal = std::ptr::null_mut();
    }

    struct ExportReserveGuard(Option<Arc<AtomicUsize>>);
    impl Drop for ExportReserveGuard {
        fn drop(&mut self) {
            if let Some(exports) = self.0.take() {
                exports.fetch_sub(1, Ordering::Release);
            }
        }
    }

    let (pinned, weak_parent, ownership, release_any_thread, mut reserve) = {
        let (pinned, weak_parent, ownership, release_any_thread, exports) =
            owner.get().reserve_buffer_export()?;
        (
            pinned,
            weak_parent,
            ownership,
            release_any_thread,
            ExportReserveGuard(Some(exports)),
        )
    };
    let mut lease = detach_native(
        owner.py(),
        (&pinned, weak_parent.as_ref()),
        move |(pinned, weak_parent)| {
            let parent = weak_parent.and_then(WeakParent::upgrade);
            acquire_winrt_buffer_lease(pinned, kind, parent.as_ref())
        },
    )
    .map_err(map_dynwinrt_error)?;
    let len = pyo3::ffi::Py_ssize_t::try_from(lease.len()).map_err(|_| {
        PyBufferError::new_err(format!(
            "WinRT buffer length {} exceeds platform Py_ssize_t maximum",
            lease.len()
        ))
    })?;
    let buf_ptr = lease.as_mut_ptr().cast::<std::ffi::c_void>();
    let exports = reserve.0.take().expect("buffer export counter reserved");

    let exported = Box::new(ExportedWinRtBuffer {
        lease: Some(lease),
        exports,
        _owner_value: owner.clone().unbind(),
        ownership,
        release_any_thread,
        shape: len,
        stride: 1,
    });
    let raw = Box::into_raw(exported);

    let shape_ptr = if (flags & pyo3::ffi::PyBUF_ND) == pyo3::ffi::PyBUF_ND {
        unsafe { std::ptr::addr_of_mut!((*raw).shape) }
    } else {
        std::ptr::null_mut()
    };
    let strides_ptr = if (flags & pyo3::ffi::PyBUF_STRIDES) == pyo3::ffi::PyBUF_STRIDES {
        unsafe { std::ptr::addr_of_mut!((*raw).stride) }
    } else {
        std::ptr::null_mut()
    };
    let format_ptr = if (flags & pyo3::ffi::PyBUF_FORMAT) == pyo3::ffi::PyBUF_FORMAT {
        c"B".as_ptr().cast_mut()
    } else {
        std::ptr::null_mut()
    };

    unsafe {
        pyo3::ffi::Py_INCREF(exporter);
        (*view).buf = buf_ptr;
        (*view).obj = exporter;
        (*view).len = len;
        (*view).itemsize = 1;
        (*view).readonly = 0;
        (*view).ndim = 1;
        (*view).format = format_ptr;
        (*view).shape = shape_ptr;
        (*view).strides = strides_ptr;
        (*view).suboffsets = std::ptr::null_mut();
        (*view).internal = raw.cast::<std::ffi::c_void>();
    }
    Ok(())
}

unsafe fn release_exported_winrt_buffer(view: *mut pyo3::ffi::Py_buffer) {
    if view.is_null() {
        return;
    }
    let internal = unsafe { (*view).internal };
    if internal.is_null() {
        return;
    }
    unsafe {
        (*view).internal = std::ptr::null_mut();
        (*view).shape = std::ptr::null_mut();
        (*view).strides = std::ptr::null_mut();
    }
    let mut exported = unsafe { Box::from_raw(internal.cast::<ExportedWinRtBuffer>()) };
    if exported.lease.is_some() {
        if must_quarantine_ownership(exported.ownership, exported.release_any_thread)
            || !python_gil_usable()
            || INTERPRETER_ATEXIT_FINALIZING.load(Ordering::Acquire)
        {
            if let Some(lease) = exported.lease.take() {
                lease.quarantine();
            }
            log_unsafe_native_owner_drop();
        } else {
            let _ = Python::try_attach(|py| {
                if let Some(lease) = exported.lease.take() {
                    detach_native(py, lease, drop);
                }
            });
            if let Some(lease) = exported.lease.take() {
                lease.quarantine();
                log_unsafe_native_owner_drop();
            }
        }
    }
    exported.exports.fetch_sub(1, Ordering::Release);
    drop(exported);
}

unsafe extern "C" fn buffer_base_getbuffer(
    exporter: *mut pyo3::ffi::PyObject,
    view: *mut pyo3::ffi::Py_buffer,
    flags: std::ffi::c_int,
) -> std::ffi::c_int {
    if !view.is_null() {
        unsafe {
            (*view).obj = std::ptr::null_mut();
            (*view).internal = std::ptr::null_mut();
        }
    }
    let result = std::panic::catch_unwind(|| {
        // Safety: CPython invokes bf_getbuffer while attached to Python with a valid borrowed `exporter`.
        let py = unsafe { Python::assume_attached() };
        let borrowed = unsafe { pyo3::Borrowed::from_ptr(py, exporter) };
        let obj = borrowed.getattr("_obj").map_err(|err| {
            if err.is_instance_of::<PyAttributeError>(py) {
                PyTypeError::new_err(
                    "buffer wrapper is missing its native DynWinRTValue '_obj' handle",
                )
            } else {
                err
            }
        })?;
        let owner = obj.cast::<DynWinRTValue>().map_err(|_| {
            PyTypeError::new_err("buffer wrapper '_obj' attribute must be a DynWinRTValue")
        })?;
        let kind = detect_buffer_export_kind(&borrowed);
        unsafe { export_winrt_buffer_to_py_buffer(exporter, owner, kind, view, flags) }
    });
    match result {
        Ok(Ok(())) => 0,
        Ok(Err(err)) => {
            let py = unsafe { Python::assume_attached() };
            err.restore(py);
            -1
        }
        Err(_) => {
            let py = unsafe { Python::assume_attached() };
            PyRuntimeError::new_err("internal Rust panic in _DynWinRTBufferBase.__getbuffer__")
                .restore(py);
            -1
        }
    }
}

unsafe extern "C" fn buffer_base_releasebuffer(
    _exporter: *mut pyo3::ffi::PyObject,
    view: *mut pyo3::ffi::Py_buffer,
) {
    let _ = std::panic::catch_unwind(|| unsafe { release_exported_winrt_buffer(view) });
}

/// Create the internal `_DynWinRTBufferBase` mixin type using `PyType_FromSpec`
/// with `basicsize = 0` so subclasses (`Buffer`, `IBuffer`, `MemoryBuffer`,
/// `IMemoryBuffer`, `IMemoryBufferReference`, and user subclasses) keep
/// `object`'s exact C layout and `object.__new__` compatibility while exposing
/// C-level `bf_getbuffer`/`bf_releasebuffer` on Python 3.11–3.15.
pub(crate) fn create_buffer_base_type(py: Python<'_>) -> PyResult<Py<PyAny>> {
    let mut slots = [
        pyo3::ffi::PyType_Slot {
            slot: pyo3::ffi::Py_bf_getbuffer,
            pfunc: buffer_base_getbuffer as *mut std::ffi::c_void,
        },
        pyo3::ffi::PyType_Slot {
            slot: pyo3::ffi::Py_bf_releasebuffer,
            pfunc: buffer_base_releasebuffer as *mut std::ffi::c_void,
        },
        pyo3::ffi::PyType_Slot {
            slot: 0,
            pfunc: std::ptr::null_mut(),
        },
    ];
    let mut spec = pyo3::ffi::PyType_Spec {
        name: c"dynwinrt.dynwinrt._DynWinRTBufferBase".as_ptr(),
        basicsize: 0,
        itemsize: 0,
        flags: (pyo3::ffi::Py_TPFLAGS_DEFAULT | pyo3::ffi::Py_TPFLAGS_BASETYPE) as std::ffi::c_uint,
        slots: slots.as_mut_ptr(),
    };
    let raw = unsafe { pyo3::ffi::PyType_FromSpec(&mut spec) };
    if raw.is_null() {
        return Err(PyErr::fetch(py));
    }
    Ok(unsafe { Bound::from_owned_ptr(py, raw) }.unbind())
}

/// Internal buffer exporter backing `DynWinRTValue.as_memoryview()`.
#[pyclass(frozen, name = "_DynWinRTIBufferExport")]
pub struct DynWinRTIBufferExport(Py<DynWinRTValue>);

#[pymethods]
impl DynWinRTIBufferExport {
    unsafe fn __getbuffer__(
        slf: Bound<'_, Self>,
        view: *mut pyo3::ffi::Py_buffer,
        flags: std::ffi::c_int,
    ) -> PyResult<()> {
        if !view.is_null() {
            unsafe {
                (*view).obj = std::ptr::null_mut();
                (*view).internal = std::ptr::null_mut();
            }
        }
        let owner = slf.get().0.clone_ref(slf.py());
        unsafe {
            export_winrt_buffer_to_py_buffer(
                slf.as_ptr(),
                owner.bind(slf.py()),
                BufferExportKind::Auto,
                view,
                flags,
            )
        }
    }

    unsafe fn __releasebuffer__(&self, view: *mut pyo3::ffi::Py_buffer) {
        unsafe { release_exported_winrt_buffer(view) };
    }
}

impl Drop for DynWinRTValue {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        let safe_foreign = self.release_any_thread
            && state
                .async_state
                .as_ref()
                .is_none_or(|s| s.can_drop_on_foreign_thread());
        if matches!(state.lifecycle, Lifecycle::Live { .. })
            && state
                .value
                .as_ref()
                .is_some_and(|value| value.contains_com_references())
            && must_quarantine_ownership(self.ownership, safe_foreign)
        {
            std::mem::forget(state.value.take());
            std::mem::forget(state.async_state.take());
            std::mem::forget(state.weak_parent.take());
            std::mem::forget(state.com_context.take());
            log_unsafe_native_owner_drop();
        }
    }
}

static REQUIRE_SYNC_DELEGATE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static VALIDATE_DELEGATE_OUTPUTS: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
pub(crate) static ACTIVE_PROJECTED_SCOPES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static NEXT_PROJECTED_SCOPE_SERIAL: AtomicU64 = AtomicU64::new(1);

#[pyfunction]
pub(crate) fn _dynwinrt_next_scope_serial() -> u64 {
    NEXT_PROJECTED_SCOPE_SERIAL.fetch_add(1, Ordering::Relaxed)
}

#[pyfunction]
pub(crate) fn _dynwinrt_scope_entered() {
    ACTIVE_PROJECTED_SCOPES.fetch_add(1, Ordering::AcqRel);
}

#[pyfunction]
pub(crate) fn _dynwinrt_scope_exited() {
    let mut current = ACTIVE_PROJECTED_SCOPES.load(Ordering::Acquire);
    while current > 0 {
        match ACTIVE_PROJECTED_SCOPES.compare_exchange_weak(
            current,
            current - 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break,
            Err(observed) => current = observed,
        }
    }
}

#[pyfunction]
pub(crate) fn _active_projected_scope_count() -> usize {
    ACTIVE_PROJECTED_SCOPES.load(Ordering::Acquire)
}

pub(crate) fn init_native_tracking(module: &Bound<'_, PyModule>) -> PyResult<()> {
    INTERPRETER_ATEXIT_FINALIZING.store(false, Ordering::Release);
    PYTHON_SHUTTING_DOWN.store(false, Ordering::Release);
    ACTIVE_PROJECTED_SCOPES.store(0, Ordering::Release);
    crate::tracking::init_tracking_handles(module)?;
    let py = module.py();
    REQUIRE_SYNC_DELEGATE.get_or_try_init(py, || {
        Ok::<Py<PyAny>, PyErr>(
            module
                .getattr("_dynwinrt_require_sync_delegate_callable")?
                .unbind(),
        )
    })?;
    VALIDATE_DELEGATE_OUTPUTS.get_or_try_init(py, || {
        Ok::<Py<PyAny>, PyErr>(
            module
                .getattr("_dynwinrt_validate_delegate_outputs")?
                .unbind(),
        )
    })?;
    Ok(())
}

fn delegate_helper<'py>(
    py: Python<'py>,
    slot: &PyOnceLock<Py<PyAny>>,
    name: &str,
) -> PyResult<Bound<'py, PyAny>> {
    let helper = slot.get_or_try_init(py, || {
        Ok::<Py<PyAny>, PyErr>(py.import("dynwinrt.dynwinrt")?.getattr(name)?.unbind())
    })?;
    Ok(helper.bind(py).clone())
}

pub(crate) fn track_native_owner(py: Python<'_>, owner: Py<PyAny>) -> PyResult<()> {
    if total_managed_apartment_depth() == 0 && ACTIVE_PROJECTED_SCOPES.load(Ordering::Acquire) == 0
    {
        return Ok(());
    }
    crate::tracking::track_native_owner_bound(py, owner.bind(py), false)
}

fn track_nullable_object(
    py: Python<'_>,
    value: DetachedValue,
) -> PyResult<Option<Py<DynWinRTValue>>> {
    if value.value.is_null_object() {
        return Ok(None);
    }
    tracked_detached_value(py, value).map(Some)
}

/// Keep native COM ownership on the creating thread until the active lifetime
/// scope closes. Python retains the exact returned value, not an extra AddRef.
pub(crate) fn tracked_detached_value(
    py: Python<'_>,
    detached: DetachedValue,
) -> PyResult<Py<DynWinRTValue>> {
    tracked_detached_value_impl(py, detached, None, None)
}

pub(crate) fn tracked_detached_value_with_com_context(
    py: Python<'_>,
    detached: DetachedValue,
    com_context: crate::com_borrowed::RetainedComContextSlot,
) -> PyResult<Py<DynWinRTValue>> {
    tracked_detached_value_impl(py, detached, Some(com_context), None)
}

fn tracked_detached_value_impl(
    py: Python<'_>,
    detached: DetachedValue,
    com_context: Option<crate::com_borrowed::RetainedComContextSlot>,
    explicit_owner: Option<NativeOwner>,
) -> PyResult<Py<DynWinRTValue>> {
    let owns_native = detached.value.contains_com_references();
    let is_async = matches!(detached.value, dynwinrt::WinRTValue::Async(_));
    let output = Bound::new(
        py,
        DynWinRTValue::new_managed_full(
            detached.value,
            detached.access_any_thread,
            detached.release_any_thread,
            detached.weak_parent,
            com_context,
            detached.identity_raw,
            detached.known_iid,
            explicit_owner,
        ),
    )?;
    if owns_native {
        crate::tracking::track_fresh_dynwinrt_value(py, &output, is_async)?;
    }
    Ok(output.unbind())
}

fn resolve_detached_value(py: Python<'_>, value: dynwinrt::WinRTValue) -> PyResult<DetachedValue> {
    if !value.contains_com_references() {
        return Ok(DetachedValue::scalar(value));
    }
    let agile =
        detach_native(py, &value, native_value_is_agile_core).map_err(map_dynwinrt_error)?;
    Ok(DetachedValue::with_known_agility(value, agile))
}

fn native_array_is_agile_core(array: &dynwinrt::ArrayData) -> dynwinrt::Result<bool> {
    if !array.contains_com_references() {
        return Ok(true);
    }
    for index in 0..array.len() {
        if !native_value_is_agile_core(&array.try_get(index)?)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn native_struct_is_agile_core(data: &dynwinrt::ValueTypeData) -> dynwinrt::Result<bool> {
    for index in 0..data.type_handle().field_count() {
        let kind = data.field_kind_checked(index)?;
        if kind.is_com_pointer() {
            if let Some(object) = data.get_field_object(index)?
                && object.cast::<windows::core::imp::IAgileObject>().is_err()
            {
                return Ok(false);
            }
        } else if matches!(kind, dynwinrt::TypeKind::Struct(_)) {
            let nested = data.get_field_struct_checked(index)?;
            if !native_struct_is_agile_core(&nested)? {
                return Ok(false);
            }
        } else if data
            .type_handle()
            .field_type(index)
            .contains_com_references()
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn native_value_is_agile_core(value: &dynwinrt::WinRTValue) -> dynwinrt::Result<bool> {
    match value {
        dynwinrt::WinRTValue::Object(object) => {
            Ok(object.cast::<windows::core::imp::IAgileObject>().is_ok())
        }
        dynwinrt::WinRTValue::Async(info) => {
            Ok(info.info.cast::<windows::core::imp::IAgileObject>().is_ok())
        }
        dynwinrt::WinRTValue::ArrayOfIUnknown(values) => Ok((0..values.0.len()).all(|index| {
            values.0[index]
                .as_ref()
                .is_none_or(|object| object.cast::<windows::core::imp::IAgileObject>().is_ok())
        })),
        dynwinrt::WinRTValue::Array(array) => native_array_is_agile_core(array),
        dynwinrt::WinRTValue::Struct(data) => native_struct_is_agile_core(data),
        _ => Ok(true),
    }
}

pub(crate) fn callback_native_argument(
    py: Python<'_>,
    value: dynwinrt::WinRTValue,
) -> PyResult<Py<DynWinRTValue>> {
    if value.contains_com_references() {
        let detached =
            detach_native(py, value, DetachedValue::resolve).map_err(map_dynwinrt_error)?;
        let is_agile = detached.release_any_thread;
        let output = Bound::new(
            py,
            DynWinRTValue::new_managed_full(
                detached.value,
                detached.access_any_thread,
                detached.release_any_thread,
                detached.weak_parent,
                None,
                detached.identity_raw,
                detached.known_iid,
                None,
            ),
        )?;
        if !is_agile && total_managed_apartment_depth() > 0 {
            crate::tracking::track_apartment_native(py, output.as_any())?;
        }
        return Ok(output.unbind());
    }
    Py::new(py, DynWinRTValue::new(value))
}

fn tracked_detached_array(
    py: Python<'_>,
    array: dynwinrt::ArrayData,
    owns_com: bool,
    agile: bool,
) -> PyResult<Py<DynWinRTArray>> {
    let ownership = if !owns_com {
        NativeOwnership::None
    } else if agile {
        NativeOwnership::Agile
    } else {
        NativeOwnership::ThreadBound(NativeOwner::current())
    };
    let output = Py::new(
        py,
        DynWinRTArray::new_with_ownership(Some(array), ownership, agile),
    )?;
    if owns_com {
        track_native_owner(py, output.clone_ref(py).into_any())?;
    }
    Ok(output)
}

fn tracked_native_array(py: Python<'_>, array: dynwinrt::ArrayData) -> PyResult<Py<DynWinRTArray>> {
    let owns_com = array.contains_com_references();
    let agile = owns_com
        && detach_native(py, &array, native_array_is_agile_core).map_err(map_dynwinrt_error)?;
    tracked_detached_array(py, array, owns_com, agile)
}

fn tracked_native_struct(
    py: Python<'_>,
    data: dynwinrt::ValueTypeData,
) -> PyResult<Py<DynWinRTStruct>> {
    let owns_com = data.type_handle().contains_com_references();
    let agile = owns_com
        && detach_native(py, &data, native_struct_is_agile_core).map_err(map_dynwinrt_error)?;
    let output = Py::new(
        py,
        DynWinRTStruct::new(Some(data), current_native_owner_thread(owns_com), agile),
    )?;
    if owns_com {
        track_native_owner(py, output.clone_ref(py).into_any())?;
    }
    Ok(output)
}

/// A WinRT null reference is still a live value until released.
enum Lifecycle {
    Live {
        _value: LiveGuard,
        _event_token: Option<LiveGuard>,
    },
    Released,
}

impl Lifecycle {
    fn live(value: &dynwinrt::WinRTValue) -> Self {
        let is_token = matches!(value, dynwinrt::WinRTValue::Struct(data)
            if data.is_event_registration_token());
        Self::Live {
            _value: LiveGuard::new(&diagnostics::WINRT_VALUES),
            _event_token: is_token.then(|| LiveGuard::new(&diagnostics::EVENT_TOKENS)),
        }
    }
}

impl DynWinRTValue {
    fn lock_state(&self) -> PyResult<std::sync::MutexGuard<'_, DynWinRTValueState>> {
        self.state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynWinRTValue state is poisoned"))
    }

    fn lock_state_infallible(&self) -> std::sync::MutexGuard<'_, DynWinRTValueState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn probe_access_owner(&self) -> Option<NativeOwner> {
        match self.ownership {
            NativeOwnership::ThreadBound(_) if !self.access_any_thread => {
                Some(NativeOwner::current())
            }
            _ => None,
        }
    }

    fn probe_release_owner(&self) -> Option<NativeOwner> {
        match self.ownership {
            NativeOwnership::ThreadBound(_) if !self.release_any_thread => {
                Some(NativeOwner::current())
            }
            _ => None,
        }
    }

    fn ensure_live_state(
        &self,
        state: &DynWinRTValueState,
        current: Option<NativeOwner>,
    ) -> PyResult<()> {
        match state.lifecycle {
            Lifecycle::Live { .. } => ensure_native_access_thread_for(
                self.ownership.thread_owner(),
                self.access_any_thread,
                "DynWinRTValue",
                current,
            ),
            Lifecycle::Released => Err(released_receiver_error()),
        }
    }

    fn check_input_state(
        &self,
        state: &DynWinRTValueState,
        operation: &str,
        slot: InputSlot,
        current: Option<NativeOwner>,
    ) -> PyResult<()> {
        match state.lifecycle {
            Lifecycle::Live { .. } => ensure_native_access_thread_for(
                self.ownership.thread_owner(),
                self.access_any_thread,
                "DynWinRTValue",
                current,
            ),
            Lifecycle::Released => Err(released_input_error(operation, slot)),
        }
    }

    pub(crate) fn clone_owned(&self, py: Python<'_>) -> PyResult<Py<Self>> {
        let current = self.probe_access_owner();
        let (source, weak_parent, context) = {
            let state = self.lock_state()?;
            self.ensure_live_state(&state, current)?;
            let value = state.value.as_ref().ok_or_else(released_receiver_error)?;
            match value.as_ref() {
                dynwinrt::WinRTValue::Async(_) => {
                    return Err(PyTypeError::new_err(
                        "Cannot unwrap a single-shot WinRT async operation",
                    ));
                }
                dynwinrt::WinRTValue::RawPtr(_) | dynwinrt::WinRTValue::OutValue(..) => {
                    return Err(PyTypeError::new_err(
                        "Cannot unwrap native pointer storage as a WinRT value",
                    ));
                }
                _ => {}
            }
            (
                PinnedArcReceiver(value.clone()),
                state.weak_parent.clone(),
                state.com_context.clone(),
            )
        };
        let value = detach_native(py, source, |source| (*source.0).clone());
        let detached = DetachedValue {
            value,
            access_any_thread: self.access_any_thread,
            release_any_thread: self.release_any_thread,
            weak_parent,
            identity_raw: None,
            known_iid: self.known_iid,
        };
        tracked_detached_value_impl(py, detached, context, self.ownership.thread_owner())
    }

    pub(crate) fn snapshot_live_arc(&self) -> PyResult<Arc<dynwinrt::WinRTValue>> {
        let current = self.probe_access_owner();
        let state = self.lock_state()?;
        self.ensure_live_state(&state, current)?;
        state
            .value
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(released_receiver_error)
    }

    fn snapshot_live_arc_and_async(
        &self,
    ) -> PyResult<(
        Arc<dynwinrt::WinRTValue>,
        Option<Arc<crate::async_runtime::SharedAsyncState>>,
    )> {
        let current = self.probe_access_owner();
        let state = self.lock_state()?;
        self.ensure_live_state(&state, current)?;
        let value = state
            .value
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(released_receiver_error)?;
        Ok((value, state.async_state.clone()))
    }

    fn snapshot_value_arc_infallible(&self) -> Option<Arc<dynwinrt::WinRTValue>> {
        self.lock_state_infallible().value.as_ref().map(Arc::clone)
    }

    fn snapshot_value_arc(&self) -> PyResult<Option<Arc<dynwinrt::WinRTValue>>> {
        Ok(self.lock_state()?.value.as_ref().map(Arc::clone))
    }

    fn async_state_for_with_agility(
        value: &dynwinrt::WinRTValue,
        is_agile: bool,
    ) -> Option<Arc<crate::async_runtime::SharedAsyncState>> {
        match value {
            dynwinrt::WinRTValue::Async(_) => Some(Arc::new(
                crate::async_runtime::SharedAsyncState::with_agility(is_agile),
            )),
            _ => None,
        }
    }

    fn async_state_for(
        value: &dynwinrt::WinRTValue,
    ) -> Option<Arc<crate::async_runtime::SharedAsyncState>> {
        match value {
            dynwinrt::WinRTValue::Async(info) => {
                Some(Arc::new(crate::async_runtime::SharedAsyncState::new(info)))
            }
            _ => None,
        }
    }

    pub(crate) fn new(value: dynwinrt::WinRTValue) -> Self {
        let known_iid = match &value {
            dynwinrt::WinRTValue::Object(object) => object.known_iid_opt(),
            _ => None,
        };
        let shared = Self::async_state_for(&value);
        Self {
            state: Mutex::new(DynWinRTValueState {
                lifecycle: Lifecycle::live(&value),
                value: Some(Arc::new(value)),
                async_state: shared,
                weak_parent: None,
                composition_link: None,
                com_context: None,
            }),
            ownership: NativeOwnership::None,
            access_any_thread: false,
            release_any_thread: false,
            identity_raw: AtomicUsize::new(0),
            known_iid,
            buffer_exports: OnceLock::new(),
        }
    }

    pub(crate) fn new_managed(value: dynwinrt::WinRTValue, release_any_thread: bool) -> Self {
        Self::new_managed_with_policy(value, release_any_thread, release_any_thread, None)
    }

    pub(crate) fn new_managed_with_policy(
        value: dynwinrt::WinRTValue,
        access_any_thread: bool,
        release_any_thread: bool,
        weak_parent: Option<WeakParent>,
    ) -> Self {
        Self::new_managed_full(
            value,
            access_any_thread,
            release_any_thread,
            weak_parent,
            None,
            None,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_managed_full(
        value: dynwinrt::WinRTValue,
        access_any_thread: bool,
        release_any_thread: bool,
        weak_parent: Option<WeakParent>,
        com_context: Option<crate::com_borrowed::RetainedComContextSlot>,
        identity_raw: Option<usize>,
        known_iid: Option<GUID>,
        explicit_owner: Option<NativeOwner>,
    ) -> Self {
        let owns_com = value.contains_com_references();
        let is_async = matches!(value, dynwinrt::WinRTValue::Async(_));
        // Agile non-async COM objects skip `CoGetApartmentType()` completely.
        // Async values retain their owning `NativeOwner` so `can_drop_on_foreign_thread()`
        // quarantine checks remain exact if raw progress callbacks are later attached.
        let ownership = if !owns_com {
            NativeOwnership::None
        } else if access_any_thread && release_any_thread && !is_async {
            NativeOwnership::Agile
        } else {
            NativeOwnership::ThreadBound(explicit_owner.unwrap_or_else(NativeOwner::current))
        };
        let shared = Self::async_state_for_with_agility(&value, access_any_thread);
        Self {
            state: Mutex::new(DynWinRTValueState {
                lifecycle: Lifecycle::live(&value),
                value: Some(Arc::new(value)),
                async_state: shared,
                weak_parent,
                composition_link: None,
                com_context,
            }),
            ownership,
            access_any_thread,
            release_any_thread,
            identity_raw: AtomicUsize::new(identity_raw.unwrap_or(0)),
            known_iid,
            buffer_exports: OnceLock::new(),
        }
    }

    pub(crate) fn is_null_fast(&self) -> bool {
        self.lock_state_infallible()
            .value
            .as_ref()
            .is_none_or(|value| value.is_null_object())
    }

    pub(crate) fn register_lifetime_scope_fast(&self, scope_id: u64) {
        let shared = self.lock_state_infallible().async_state.clone();
        if let Some(shared) = shared {
            shared.register_scope_id(scope_id);
        }
    }

    pub(crate) fn check_apartment_release_fast(&self, slf: &Bound<'_, Self>) -> PyResult<()> {
        self.ensure_no_active_buffer_exports()?;
        Self::check_async_release(slf, super::async_runtime::ReleaseTarget::Apartment)
    }

    pub(crate) fn check_scope_release_fast(&self, slf: &Bound<'_, Self>) -> PyResult<()> {
        self.ensure_no_active_buffer_exports()?;
        Self::check_async_release(slf, super::async_runtime::ReleaseTarget::Scope)
    }

    pub(crate) fn release_fast(&self) -> PyResult<()> {
        self.release()
    }

    /// Pin an input argument's `Arc<WinRTValue>` under the state lock without
    /// performing COM `AddRef` on-GIL.
    pub(crate) fn pin_input_arc(
        &self,
        operation: &str,
        slot: InputSlot,
    ) -> PyResult<Arc<dynwinrt::WinRTValue>> {
        let current = self.probe_access_owner();
        let state = self.lock_state()?;
        self.check_input_state(&state, operation, slot, current)?;
        state
            .value
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(|| released_input_error(operation, slot))
    }

    /// Return the canonical `IUnknown` identity address as `usize`.
    ///
    /// Hits the lock-only cached `identity_raw` fast path when available and
    /// `com_context` is absent, avoiding `detach_native` and `QueryInterface`.
    /// On a cache miss, pins `Arc<WinRTValue>` with zero on-GIL COM `AddRef`/`Release`.
    pub(crate) fn fast_identity_raw(&self, slf: &Bound<'_, Self>) -> PyResult<usize> {
        let py = slf.py();
        let current = self.probe_access_owner();
        let (value_arc, com_context) = {
            let state = self.lock_state()?;
            self.ensure_live_state(&state, current)?;
            if state.com_context.is_none() {
                let cached = self.identity_raw.load(Ordering::Acquire);
                if cached != 0 {
                    return Ok(cached);
                }
            }
            let value_arc = state
                .value
                .as_ref()
                .map(Arc::clone)
                .ok_or_else(released_receiver_error)?;
            (value_arc, state.com_context.clone())
        };
        let has_com_context = com_context.is_some();
        match &*value_arc {
            dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => {}
            dynwinrt::WinRTValue::Async(_) => {}
            other => {
                let kind = value_kind(other);
                drop_pinned_receiver_off_gil(py, PinnedArcReceiver(value_arc));
                return Err(non_object_receiver_error("identity_raw()", kind));
            }
        }
        let addr = detach_native(
            py,
            (PinnedArcReceiver(value_arc), com_context),
            |(receiver, com_context)| {
                if let Some(ref ctx) = com_context {
                    match &*receiver.0 {
                        dynwinrt::WinRTValue::Object(object) => {
                            ctx.ensure_tracked_idle_off_gil(object)?
                        }
                        dynwinrt::WinRTValue::Async(_) => ctx.ensure_tracked_idle_slot_off_gil()?,
                        _ => {}
                    }
                }
                let identity = match &*receiver.0 {
                    dynwinrt::WinRTValue::Object(object) => object.cast::<IUnknown>(),
                    dynwinrt::WinRTValue::Async(info) => info.info.cast::<IUnknown>(),
                    _ => unreachable!("checked Object or Async above"),
                }
                .map_err(dynwinrt::Error::WindowsError)?;
                let raw_addr = identity.as_raw() as usize;
                drop(identity);
                drop(com_context);
                drop(receiver);
                Ok::<usize, dynwinrt::Error>(raw_addr)
            },
        )
        .map_err(map_dynwinrt_error)?;
        if !has_com_context && addr != 0 {
            self.identity_raw.store(addr, Ordering::Release);
        }
        Ok(addr)
    }

    fn active_buffer_exports(&self) -> usize {
        self.buffer_exports
            .get()
            .map_or(0, |counter| counter.load(Ordering::Acquire))
    }

    fn increment_buffer_exports(&self) -> Arc<AtomicUsize> {
        let counter = self
            .buffer_exports
            .get_or_init(|| Arc::new(AtomicUsize::new(0)));
        counter.fetch_add(1, Ordering::AcqRel);
        Arc::clone(counter)
    }

    fn ensure_no_active_buffer_exports(&self) -> PyResult<()> {
        let count = self.active_buffer_exports();
        if count > 0 {
            return Err(crate::errors::buffer_in_use(format!(
                "cannot release a WinRT buffer while {count} exported memoryview(s) are still active; release all memoryviews and retry"
            )));
        }
        Ok(())
    }

    fn reserve_buffer_export(
        &self,
    ) -> PyResult<(
        dynwinrt::WinRTValue,
        Option<WeakParent>,
        NativeOwnership,
        bool,
        Arc<AtomicUsize>,
    )> {
        let current = self.probe_access_owner();
        let (value_arc, weak_parent, exports) = {
            let state = self.lock_state()?;
            self.ensure_live_state(&state, current)?;
            let value_arc = state
                .value
                .as_ref()
                .map(Arc::clone)
                .ok_or_else(released_receiver_error)?;
            let exports = self.increment_buffer_exports();
            (value_arc, state.weak_parent.clone(), exports)
        };
        Ok((
            (*value_arc).clone(),
            weak_parent,
            self.ownership,
            self.release_any_thread,
            exports,
        ))
    }

    fn owner_agility(&self) -> PyResult<(bool, bool)> {
        Ok((self.ownership.owns_com(), self.release_any_thread))
    }

    fn set_composition_link(&self, link: ComposedValueLink) -> PyResult<()> {
        let old = self.lock_state()?.composition_link.replace(link);
        drop(old);
        Ok(())
    }

    /// Release resources owned by this value, dropping native COM handles off-GIL.
    fn release_off_gil(&self, py: Python<'_>) -> PyResult<()> {
        let current = self.probe_release_owner();
        let (composition_link, shared, weak_parent, value, com_context) = {
            let mut state = self.lock_state()?;
            if matches!(state.lifecycle, Lifecycle::Released) {
                return Ok(());
            }
            ensure_native_owner_thread_for(
                self.ownership.thread_owner(),
                self.release_any_thread,
                "DynWinRTValue",
                current,
            )?;
            self.ensure_no_active_buffer_exports()?;
            let composition_link = state.composition_link.take();
            let shared = state.async_state.take();
            let weak_parent = state.weak_parent.take();
            let value = state.value.take();
            let com_context = state.com_context.take();
            state.lifecycle = Lifecycle::Released;
            (composition_link, shared, weak_parent, value, com_context)
        };
        if let Some(shared) = shared {
            shared.clear_raw_progress();
        }
        drop(composition_link);
        if value.is_some() || weak_parent.is_some() || com_context.is_some() {
            detach_native(
                py,
                (value.map(PinnedArcReceiver), weak_parent, com_context),
                drop,
            );
        }
        Ok(())
    }

    pub(crate) fn snapshot_input(
        &self,
        operation: &str,
        slot: InputSlot,
    ) -> PyResult<dynwinrt::WinRTValue> {
        let current = self.probe_access_owner();
        let value_arc = {
            let state = self.lock_state()?;
            self.check_input_state(&state, operation, slot, current)?;
            state
                .value
                .as_ref()
                .map(Arc::clone)
                .ok_or_else(|| released_input_error(operation, slot))?
        };
        Ok((*value_arc).clone())
    }

    fn snapshot_object(&self) -> PyResult<Option<IUnknown>> {
        let value_arc = self.snapshot_live_arc()?;
        Ok(value_arc.as_object())
    }

    pub(crate) fn snapshot_async_checked(
        &self,
        require_progress: bool,
    ) -> PyResult<(
        dynwinrt::WinRTValue,
        Option<Arc<crate::async_runtime::SharedAsyncState>>,
    )> {
        let (value_arc, async_state) = self.snapshot_live_arc_and_async()?;
        let info = match &*value_arc {
            dynwinrt::WinRTValue::Async(info) => info,
            _ => {
                return Err(PyRuntimeError::new_err(
                    "value is not a WinRT async operation",
                ));
            }
        };
        if require_progress && info.progress_type().is_none() {
            return Err(PyRuntimeError::new_err(
                "value is not a WinRT async operation with progress",
            ));
        }
        Ok(((*value_arc).clone(), async_state))
    }

    #[cfg(test)]
    pub(crate) fn is_agile_flag(&self) -> bool {
        self.access_any_thread
    }

    #[cfg(test)]
    pub(crate) fn has_owner_flag(&self) -> bool {
        self.ownership.owns_com()
    }

    #[cfg(test)]
    pub(crate) fn native_value_clone(&self) -> dynwinrt::WinRTValue {
        self.snapshot_value_arc_infallible()
            .map_or(dynwinrt::WinRTValue::Null, |v| (*v).clone())
    }

    fn check_async_release(
        slf: &Bound<'_, Self>,
        target: super::async_runtime::ReleaseTarget,
    ) -> PyResult<()> {
        let py = slf.py();
        let extracted = {
            let state = slf.get().lock_state()?;
            if matches!(state.lifecycle, Lifecycle::Released) {
                return Ok(());
            }
            (
                state.value.as_ref().map(Arc::clone),
                state.async_state.clone(),
            )
        };
        let extracted = match extracted.0.as_deref() {
            Some(dynwinrt::WinRTValue::Async(info)) => Some((info.clone(), extracted.1)),
            _ => None,
        };
        if let Some((info, shared)) = extracted {
            if let Some(shared) = shared {
                shared.check_release_safe(py, &info, false, target)?;
            } else {
                let non_agile_pending = detach_native(py, &info, |info| {
                    Ok::<bool, dynwinrt::Error>(info.is_started()? && !info.is_agile())
                })
                .map_err(map_dynwinrt_error)?;
                if non_agile_pending {
                    let subject = match target {
                        super::async_runtime::ReleaseTarget::Apartment => "the COM apartment",
                        super::async_runtime::ReleaseTarget::Scope => {
                            "the projection lifetime scope"
                        }
                    };
                    return Err(PyRuntimeError::new_err(format!(
                        "cannot close {subject} while a non-agile WinRT async reference is pending; settle it and retry on its owner thread"
                    )));
                }
            }
        }
        Ok(())
    }

    /// The WinRT object receiving `operation`.
    fn receiver(&self, operation: &str) -> PyResult<IUnknown> {
        let value_arc = self.snapshot_live_arc()?;
        match &*value_arc {
            dynwinrt::WinRTValue::Object(object) => Ok(object.as_unknown().clone()),
            other => Err(non_object_receiver_error(operation, value_kind(other))),
        }
    }

    /// Pin the COM receiver if this live value holds an Object or Async,
    /// without running `QueryInterface` under the GIL or `AddRef` under the Mutex.
    fn try_pin_com_receiver(&self) -> PyResult<Option<PinnedReceiver>> {
        let value_arc = self.snapshot_live_arc()?;
        Ok(match &*value_arc {
            dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => {
                Some(PinnedReceiver::Object(object.as_unknown().clone()))
            }
            dynwinrt::WinRTValue::Async(info) => Some(PinnedReceiver::Async(info.clone())),
            _ => None,
        })
    }

    /// Pin the COM receiver without running `QueryInterface` under the GIL
    /// or `AddRef` under the Mutex. Unlike `receiver`, this also accepts async operations.
    fn pin_com_receiver(&self, operation: &str) -> PyResult<PinnedReceiver> {
        let value_arc = self.snapshot_live_arc()?;
        match &*value_arc {
            dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => {
                Ok(PinnedReceiver::Object(object.as_unknown().clone()))
            }
            dynwinrt::WinRTValue::Async(info) => Ok(PinnedReceiver::Async(info.clone())),
            other => Err(non_object_receiver_error(operation, value_kind(other))),
        }
    }

    #[cfg(test)]
    fn ensure_live(&self) -> PyResult<()> {
        let current = self.probe_access_owner();
        let state = self.lock_state()?;
        self.ensure_live_state(&state, current)
    }

    /// Match a native runtime class only after confirming its class interface.
    /// Custom collections with the same generic IID need not provide a class
    /// name (or accept the stock class's element contract).
    fn matches_runtime_class_detached(
        py: Python<'_>,
        receiver: &IUnknown,
        iid: GUID,
        name: &str,
    ) -> PyResult<bool> {
        let matched = detach_native(py, receiver, move |receiver| {
            let mut raw = std::ptr::null_mut();
            match unsafe { receiver.query(&iid, &mut raw) }.ok() {
                Ok(()) => {
                    let class_interface = unsafe { IUnknown::from_raw(raw) };
                    let inspectable: IInspectable = class_interface.cast()?;
                    let actual = inspectable.GetRuntimeClassName()?;
                    Ok(actual == name)
                }
                Err(error) if error.code() == windows::Win32::Foundation::E_NOINTERFACE => {
                    Ok(false)
                }
                Err(error) => Err(error),
            }
        });
        matched.map_err(map_windows_error)
    }

    fn to_number_value(value: &dynwinrt::WinRTValue) -> PyResult<i64> {
        if let Some(value) = value.as_enum_number() {
            return Ok(value);
        }
        match value {
            dynwinrt::WinRTValue::Bool(b) => Ok(if *b { 1 } else { 0 }),
            dynwinrt::WinRTValue::I8(i) => Ok(*i as i64),
            dynwinrt::WinRTValue::U8(i) => Ok(*i as i64),
            dynwinrt::WinRTValue::I16(i) => Ok(*i as i64),
            dynwinrt::WinRTValue::U16(i) => Ok(*i as i64),
            dynwinrt::WinRTValue::I32(i) => Ok(*i as i64),
            dynwinrt::WinRTValue::U32(i) => Ok(*i as i64),
            dynwinrt::WinRTValue::HResult(hr) => Ok(hr.0 as i64),
            _ => Err(PyRuntimeError::new_err(format!(
                "Cannot convert {:?} to number",
                value.get_type_kind()
            ))),
        }
    }

    /// Extract an owned `+1` `IUnknown` and any retained borrowed-copy COM
    /// context slot from a live COM-object `DynWinRTValue`, enforcing apartment
    /// and borrowed-copy idle checks off-GIL (Rust-internal WinRT↔COM bridge).
    pub(crate) fn extract_com_iunknown_with_context(
        &self,
        py: Python<'_>,
        operation: &str,
    ) -> PyResult<(IUnknown, Option<crate::com_borrowed::OwnedContextSlot>)> {
        let current = self.probe_access_owner();
        let (value_arc, com_context) = {
            let state = self.lock_state()?;
            self.ensure_live_state(&state, current)?;
            let value_arc = state
                .value
                .as_ref()
                .map(Arc::clone)
                .ok_or_else(released_receiver_error)?;
            (value_arc, state.com_context.clone())
        };
        let slot = com_context
            .as_ref()
            .map(|ctx| ctx.clone_slot_on_owner_thread(operation))
            .transpose()?;
        drop(com_context);
        let kind_err = match &*value_arc {
            dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => None,
            dynwinrt::WinRTValue::Async(_) => None,
            other => Some(PyTypeError::new_err(format!(
                "{operation} requires a live COM object DynWinRTValue, got {}",
                value_kind(other)
            ))),
        };
        if let Some(err) = kind_err {
            if let Some(slot) = slot {
                detach_native(py, slot, drop);
            }
            return Err(err);
        }
        let extracted = detach_native(
            py,
            crate::com_automation::NativeSend((value_arc, slot)),
            |crate::com_automation::NativeSend((value_arc, mut slot))| {
                let unk = match &*value_arc {
                    dynwinrt::WinRTValue::Object(object) => {
                        // A managed WinRT clone can preserve ComObject without the
                        // Python sidecar. Never strip its lifetime when unwrapping it.
                        if let Some(retention) = object.subsystem_retention() {
                            let context = slot.get_or_insert_with(|| {
                                crate::com_borrowed::OwnedContextSlot::for_object_off_gil(
                                    object,
                                    crate::com_value::ComOwner::current(),
                                )
                            });
                            context.subsystem = Some(retention);
                            context.factory_origin = object.factory_origin();
                        }
                        object.as_unknown().clone()
                    }
                    dynwinrt::WinRTValue::Async(info) => info
                        .info
                        .cast::<IUnknown>()
                        .map_err(dynwinrt::Error::WindowsError)?,
                    _ => unreachable!("checked above"),
                };
                if let Some(ref s) = slot {
                    s.ensure_tracked_idle_off_gil(&unk)?;
                } else if dynwinrt::com::borrowed::has_live_contexts()?
                    && let Some(id) = dynwinrt::com::borrowed::Identity::lookup(&unk)?
                {
                    id.ensure_idle()?;
                }
                Ok::<
                    crate::com_automation::NativeSend<(
                        IUnknown,
                        Option<crate::com_borrowed::OwnedContextSlot>,
                    )>,
                    dynwinrt::Error,
                >(crate::com_automation::NativeSend((unk, slot)))
            },
        )
        .map_err(crate::com::map_com_error)?
        .0;
        Ok(extracted)
    }

    #[cfg(test)]
    pub(crate) fn check_input(&self, operation: &str, slot: InputSlot) -> PyResult<()> {
        let current = self.probe_access_owner();
        let state = self.lock_state()?;
        self.check_input_state(&state, operation, slot, current)
    }
}

/// The native values `operation` received, rejecting released values. `slot`
/// maps each position to where it was passed, such as an argument or element.
fn native_inputs(
    py: Python<'_>,
    operation: &str,
    values: Vec<Py<DynWinRTValue>>,
    slot: fn(usize) -> InputSlot,
) -> PyResult<Vec<dynwinrt::WinRTValue>> {
    let _ = py;
    values
        .into_iter()
        .enumerate()
        .map(|(index, value)| value.get().snapshot_input(operation, slot(index)))
        .collect()
}

/// The native arguments of `operation`, rejecting released values.
pub(crate) fn native_arguments(
    py: Python<'_>,
    operation: &str,
    args: Vec<Py<DynWinRTValue>>,
) -> PyResult<Vec<dynwinrt::WinRTValue>> {
    native_inputs(py, operation, args, InputSlot::Argument)
}

/// The native values a Python `operation` callback returned, rejecting
/// released values instead of returning them as WinRT null.
pub(crate) fn native_outputs(
    py: Python<'_>,
    operation: &str,
    outputs: Vec<Py<DynWinRTValue>>,
) -> PyResult<Vec<dynwinrt::WinRTValue>> {
    native_inputs(py, operation, outputs, InputSlot::Output)
}

fn value_kind(value: &dynwinrt::WinRTValue) -> &'static str {
    use dynwinrt::WinRTValue;
    match value {
        WinRTValue::Bool(_) => "Bool",
        WinRTValue::I8(_) => "I8",
        WinRTValue::U8(_) => "U8",
        WinRTValue::I16(_) => "I16",
        WinRTValue::U16(_) => "U16",
        WinRTValue::I32(_) => "I32",
        WinRTValue::U32(_) => "U32",
        WinRTValue::I64(_) => "I64",
        WinRTValue::U64(_) => "U64",
        WinRTValue::F32(_) => "F32",
        WinRTValue::F64(_) => "F64",
        WinRTValue::Object(_) => "Object",
        WinRTValue::Null => "null",
        WinRTValue::HString(_) => "HString",
        WinRTValue::HResult(_) => "HResult",
        WinRTValue::Guid(_) => "Guid",
        WinRTValue::RawPtr(_) => "RawPtr",
        WinRTValue::OutValue(..) => "OutValue",
        WinRTValue::Async(_) => "Async",
        WinRTValue::ArrayOfIUnknown(_) => "ArrayOfIUnknown",
        WinRTValue::Enum { .. } => "Enum",
        WinRTValue::Struct(_) => "Struct",
        WinRTValue::Array(_) => "Array",
    }
}

fn create_vector_impl(
    py: Python<'_>,
    operation: &str,
    items: Vec<Py<DynWinRTValue>>,
    element_type: &DynWinRTType,
    read_only_view: bool,
) -> PyResult<Py<DynWinRTValue>> {
    let element_type = element_type.0.clone();
    let iids = TABLE
        .try_vector_iids(&element_type)
        .map_err(map_dynwinrt_error)?;
    let wrt_items = native_inputs(py, operation, items, InputSlot::Element)?;
    let vector = detach_native(py, wrt_items.as_slice(), move |wrt_items| {
        let vector = if read_only_view {
            dynwinrt::vector::create_vector_view_value_from_values(wrt_items, &element_type, iids)?
        } else {
            dynwinrt::vector::create_vector_value_from_values(wrt_items, &element_type, iids)?
        };
        DetachedValue::resolve(vector)
    })
    .map_err(map_dynwinrt_error)?;
    tracked_detached_value(py, vector)
}

fn create_map_impl(
    py: Python<'_>,
    operation: &str,
    method_name: &str,
    keys: Vec<Py<DynWinRTValue>>,
    values: Vec<Py<DynWinRTValue>>,
    key_type: &DynWinRTType,
    value_type: &DynWinRTType,
    read_only_view: bool,
) -> PyResult<Py<DynWinRTValue>> {
    if keys.len() != values.len() {
        return Err(PyRuntimeError::new_err(format!(
            "{method_name}: keys and values must have the same length"
        )));
    }
    let key_type = key_type.0.clone();
    let value_type = value_type.0.clone();
    let iids = TABLE
        .try_map_iids(&key_type, &value_type)
        .map_err(map_dynwinrt_error)?;
    let keys = native_inputs(py, operation, keys, InputSlot::Key)?;
    let values = native_inputs(py, operation, values, InputSlot::Value)?;
    let entries: Vec<(dynwinrt::WinRTValue, dynwinrt::WinRTValue)> =
        keys.into_iter().zip(values).collect();
    let map = detach_native(py, entries.as_slice(), move |entries| {
        let map = if read_only_view {
            dynwinrt::map::create_map_view_value_from_values(entries, &key_type, &value_type, iids)?
        } else {
            dynwinrt::map::create_map_value_from_values(entries, &key_type, &value_type, iids)?
        };
        DetachedValue::resolve(map)
    })
    .map_err(map_dynwinrt_error)?;
    tracked_detached_value(py, map)
}

fn snapshot_live_com_receiver(
    slf: &DynWinRTValue,
) -> PyResult<
    Option<(
        Arc<dynwinrt::WinRTValue>,
        Option<crate::com_borrowed::RetainedComContextSlot>,
    )>,
> {
    let current = slf.probe_access_owner();
    let state = slf.lock_state()?;
    slf.ensure_live_state(&state, current)?;
    let value_arc = state
        .value
        .as_ref()
        .map(Arc::clone)
        .ok_or_else(released_receiver_error)?;
    let com_context = state.com_context.clone();
    drop(state);
    match &*value_arc {
        dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => {
            Ok(Some((value_arc, com_context)))
        }
        dynwinrt::WinRTValue::Async(_) => Ok(Some((value_arc, com_context))),
        _ => Ok(None),
    }
}

fn ensure_pinned_com_idle(
    receiver: &dynwinrt::WinRTValue,
    com_context: &Option<crate::com_borrowed::RetainedComContextSlot>,
) -> dynwinrt::Result<()> {
    if let Some(ctx) = com_context {
        match receiver {
            dynwinrt::WinRTValue::Object(object) => ctx.ensure_tracked_idle_off_gil(object)?,
            dynwinrt::WinRTValue::Async(_) => ctx.ensure_tracked_idle_slot_off_gil()?,
            _ => {}
        }
    }
    Ok(())
}

fn query_iterable_off_gil(
    receiver: &dynwinrt::WinRTValue,
    iterable_iid: &GUID,
) -> dynwinrt::Result<Option<IUnknown>> {
    let mut raw = std::ptr::null_mut();
    let hr = match receiver {
        dynwinrt::WinRTValue::Object(object) => unsafe {
            object.as_unknown().query(iterable_iid, &mut raw)
        },
        dynwinrt::WinRTValue::Async(info) => unsafe { info.info.query(iterable_iid, &mut raw) },
        _ => unreachable!("snapshot_live_com_receiver only returns Object or Async"),
    };
    match hr.ok() {
        Ok(()) if raw.is_null() => Err(dynwinrt::Error::WindowsError(
            windows::core::Error::from_hresult(E_POINTER),
        )),
        Ok(()) => Ok(Some(unsafe { IUnknown::from_raw(raw) })),
        Err(error) if error.code() == windows::Win32::Foundation::E_NOINTERFACE => Ok(None),
        Err(error) => Err(dynwinrt::Error::WindowsError(error)),
    }
}

fn open_native_iterator_off_gil(
    iterable: &IUnknown,
    iterator_iid: GUID,
) -> dynwinrt::Result<dynwinrt::ComObject> {
    let first_fn = dynwinrt::MethodHandle::from_signature(
        Arc::clone(&TABLE),
        6,
        dynwinrt::MethodSignature::new(&TABLE).add_out(TABLE.interface(iterator_iid)),
    );
    let iter_val = first_fn
        .invoke_single(iterable.as_raw(), &[])?
        .ok_or_else(|| {
            dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(E_POINTER))
        })?;
    match iter_val {
        dynwinrt::WinRTValue::Object(iter_obj) if !iter_obj.as_raw().is_null() => Ok(iter_obj),
        _ => Err(dynwinrt::Error::WindowsError(
            windows::core::Error::from_hresult(E_POINTER),
        )),
    }
}

fn collect_native_items_off_gil(
    receiver: &dynwinrt::WinRTValue,
    iids: &dynwinrt::vector::VectorIids,
    element_type: &dynwinrt::TypeHandle,
    from_iterator: bool,
) -> dynwinrt::Result<Option<Vec<dynwinrt::WinRTValue>>> {
    let iterator = if from_iterator {
        // Query the cursor itself: First() would restart an already advanced iterator.
        let Some(cursor) = query_iterable_off_gil(receiver, &iids.iterator)? else {
            return Ok(None);
        };
        cursor.into()
    } else {
        let Some(iterable) = query_iterable_off_gil(receiver, &iids.iterable)? else {
            return Ok(None);
        };
        open_native_iterator_off_gil(&iterable, iids.iterator)?
    };
    let current_fn = dynwinrt::MethodHandle::from_signature(
        Arc::clone(&TABLE),
        6,
        dynwinrt::MethodSignature::new(&TABLE).add_out(element_type.clone()),
    );
    let has_current_fn = dynwinrt::MethodHandle::from_signature(
        Arc::clone(&TABLE),
        7,
        dynwinrt::MethodSignature::new(&TABLE).add_out(TABLE.bool_type()),
    );
    let move_next_fn = dynwinrt::MethodHandle::from_signature(
        Arc::clone(&TABLE),
        8,
        dynwinrt::MethodSignature::new(&TABLE).add_out(TABLE.bool_type()),
    );
    let mut items = Vec::new();
    let mut has_current = has_current_fn.call_getter_bool(iterator.as_raw())?;
    while has_current {
        let item = current_fn
            .invoke_single(iterator.as_raw(), &[])?
            .ok_or_else(|| {
                dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(E_POINTER))
            })?;
        items.push(item);
        has_current = move_next_fn.call_getter_bool(iterator.as_raw())?;
    }
    Ok(Some(items))
}

// get_Key, get_Current and GetAt occupy slot 6, but their signatures differ. Only
// select a reader for the declared projection, then QI the actual receiver.
#[pyclass(frozen, name = "_StringCollectionReader")]
pub(crate) struct StringCollectionReader {
    iid: WinGUID,
    indexed: bool,
}

static STRING_VECTOR_IDS: std::sync::LazyLock<dynwinrt::vector::VectorIids> =
    std::sync::LazyLock::new(|| TABLE.vector_iids(&TABLE.hstring()));

#[pymethods]
impl StringCollectionReader {
    #[staticmethod]
    fn for_map(iid: &WinGUID, value_type: &DynWinRTType) -> PyResult<Option<Self>> {
        let ids = TABLE
            .try_map_iids(&TABLE.hstring(), &value_type.0)
            .map_err(map_dynwinrt_error)?;
        Ok((iid.0 == ids.map || iid.0 == ids.map_view).then_some(Self {
            iid: WinGUID(ids.kvp),
            indexed: false,
        }))
    }

    #[staticmethod]
    fn for_pair_method(iid: &WinGUID, method: &DynWinRTMethodHandle) -> Option<Self> {
        (iid.0 != GUID::zeroed()
            && iid.0 == method.0.interface_iid()
            && method.0.vtable_index() == 6
            && method.0.is_hstring_getter())
        .then_some(Self {
            iid: *iid,
            indexed: false,
        })
    }

    #[staticmethod]
    fn for_iterator(iid: &WinGUID) -> Option<Self> {
        (iid.0 == STRING_VECTOR_IDS.iterator).then_some(Self {
            iid: *iid,
            indexed: false,
        })
    }

    #[staticmethod]
    fn for_vector(iid: &WinGUID) -> Option<Self> {
        let ids = &*STRING_VECTOR_IDS;
        // IObservableVector exposes events; GetAt belongs to its required IVector.
        let target = if iid.0 == ids.vector || iid.0 == ids.observable_vector {
            ids.vector
        } else if iid.0 == ids.vector_view {
            ids.vector_view
        } else {
            return None;
        };
        Some(Self {
            iid: WinGUID(target),
            indexed: true,
        })
    }

    #[pyo3(signature = (obj, index=None))]
    fn __call__<'py>(
        &self,
        py: Python<'py>,
        obj: &Bound<'_, DynWinRTValue>,
        index: Option<u32>,
    ) -> PyResult<Bound<'py, PyString>> {
        static KEY: OnceLock<DynWinRTMethodHandle> = OnceLock::new();
        static GET_AT: OnceLock<DynWinRTMethodHandle> = OnceLock::new();
        if self.indexed != index.is_some() {
            return Err(PyTypeError::new_err("expected an index only for a vector"));
        }
        let method = (if self.indexed { &GET_AT } else { &KEY }).get_or_init(|| {
            let mut sig = dynwinrt::MethodSignature::new(&TABLE);
            if self.indexed {
                sig = sig.add_in(TABLE.u32_type());
            }
            DynWinRTMethodHandle(dynwinrt::MethodHandle::from_signature(
                Arc::clone(&TABLE),
                6,
                sig.add_out(TABLE.hstring()),
            ))
        });
        let hs =
            method.call_method_on_iid(py, obj, &self.iid, "string collection read", |object| {
                let Some(index) = index else {
                    return method.0.call_getter_hstring(object.as_raw());
                };
                match method
                    .0
                    .invoke_single(object.as_raw(), &[dynwinrt::WinRTValue::U32(index)])?
                {
                    Some(dynwinrt::WinRTValue::HString(value)) => Ok(value),
                    _ => Err(dynwinrt::Error::WindowsError(
                        windows::core::Error::from_hresult(E_POINTER),
                    )),
                }
            })?;
        wide_to_py_str_preserving_surrogates(py, &hs)
    }
}

fn collect_native_map_entries_off_gil(
    receiver: &dynwinrt::WinRTValue,
    iids: &dynwinrt::map::MapIids,
    key_type: &dynwinrt::TypeHandle,
    value_type: &dynwinrt::TypeHandle,
) -> dynwinrt::Result<Option<Vec<(dynwinrt::WinRTValue, dynwinrt::WinRTValue)>>> {
    let Some(iterable) = query_iterable_off_gil(receiver, &iids.iterable)? else {
        return Ok(None);
    };
    let iterator = open_native_iterator_off_gil(&iterable, iids.iterator)?;
    let current_fn = dynwinrt::MethodHandle::from_signature(
        Arc::clone(&TABLE),
        6,
        dynwinrt::MethodSignature::new(&TABLE).add_out(TABLE.interface(iids.kvp)),
    );
    let has_current_fn = dynwinrt::MethodHandle::from_signature(
        Arc::clone(&TABLE),
        7,
        dynwinrt::MethodSignature::new(&TABLE).add_out(TABLE.bool_type()),
    );
    let move_next_fn = dynwinrt::MethodHandle::from_signature(
        Arc::clone(&TABLE),
        8,
        dynwinrt::MethodSignature::new(&TABLE).add_out(TABLE.bool_type()),
    );
    let key_fn = dynwinrt::MethodHandle::from_signature(
        Arc::clone(&TABLE),
        6,
        dynwinrt::MethodSignature::new(&TABLE).add_out(key_type.clone()),
    );
    let value_fn = dynwinrt::MethodHandle::from_signature(
        Arc::clone(&TABLE),
        7,
        dynwinrt::MethodSignature::new(&TABLE).add_out(value_type.clone()),
    );
    let mut entries = Vec::new();
    let mut has_current = has_current_fn.call_getter_bool(iterator.as_raw())?;
    while has_current {
        let pair_val = current_fn
            .invoke_single(iterator.as_raw(), &[])?
            .ok_or_else(|| {
                dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(E_POINTER))
            })?;
        let dynwinrt::WinRTValue::Object(pair_obj) = pair_val else {
            return Err(dynwinrt::Error::WindowsError(
                windows::core::Error::from_hresult(E_POINTER),
            ));
        };
        if pair_obj.as_raw().is_null() {
            return Err(dynwinrt::Error::WindowsError(
                windows::core::Error::from_hresult(E_POINTER),
            ));
        }
        let key = key_fn
            .invoke_single(pair_obj.as_raw(), &[])?
            .ok_or_else(|| {
                dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(E_POINTER))
            })?;
        let value = value_fn
            .invoke_single(pair_obj.as_raw(), &[])?
            .ok_or_else(|| {
                dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(E_POINTER))
            })?;
        entries.push((key, value));
        has_current = move_next_fn.call_getter_bool(iterator.as_raw())?;
    }
    Ok(Some(entries))
}

fn collect_native_map_keys_off_gil(
    receiver: &dynwinrt::WinRTValue,
    iids: &dynwinrt::map::MapIids,
    key_type: &dynwinrt::TypeHandle,
) -> dynwinrt::Result<Option<Vec<dynwinrt::WinRTValue>>> {
    let Some(iterable) = query_iterable_off_gil(receiver, &iids.iterable)? else {
        return Ok(None);
    };
    let iterator = open_native_iterator_off_gil(&iterable, iids.iterator)?;
    let current_fn = dynwinrt::MethodHandle::from_signature(
        Arc::clone(&TABLE),
        6,
        dynwinrt::MethodSignature::new(&TABLE).add_out(TABLE.interface(iids.kvp)),
    );
    let has_current_fn = dynwinrt::MethodHandle::from_signature(
        Arc::clone(&TABLE),
        7,
        dynwinrt::MethodSignature::new(&TABLE).add_out(TABLE.bool_type()),
    );
    let move_next_fn = dynwinrt::MethodHandle::from_signature(
        Arc::clone(&TABLE),
        8,
        dynwinrt::MethodSignature::new(&TABLE).add_out(TABLE.bool_type()),
    );
    let key_fn = dynwinrt::MethodHandle::from_signature(
        Arc::clone(&TABLE),
        6,
        dynwinrt::MethodSignature::new(&TABLE).add_out(key_type.clone()),
    );
    let mut keys = Vec::new();
    let mut has_current = has_current_fn.call_getter_bool(iterator.as_raw())?;
    while has_current {
        let pair_val = current_fn
            .invoke_single(iterator.as_raw(), &[])?
            .ok_or_else(|| {
                dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(E_POINTER))
            })?;
        let dynwinrt::WinRTValue::Object(pair_obj) = pair_val else {
            return Err(dynwinrt::Error::WindowsError(
                windows::core::Error::from_hresult(E_POINTER),
            ));
        };
        if pair_obj.as_raw().is_null() {
            return Err(dynwinrt::Error::WindowsError(
                windows::core::Error::from_hresult(E_POINTER),
            ));
        }
        let key = key_fn
            .invoke_single(pair_obj.as_raw(), &[])?
            .ok_or_else(|| {
                dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(E_POINTER))
            })?;
        keys.push(key);
        has_current = move_next_fn.call_getter_bool(iterator.as_raw())?;
    }
    Ok(Some(keys))
}

enum PreparedNativeItem {
    Verbatim(dynwinrt::WinRTValue),
    Convert {
        value: dynwinrt::WinRTValue,
        src_type: dynwinrt::TypeHandle,
    },
    ConvertObject(DetachedValue),
}

// Safety: `PreparedNativeItem` holds only pure native WinRT values and
// `DetachedValue` metadata (no Python objects or GIL tokens).
unsafe impl Send for PreparedNativeItem {}
unsafe impl SameThreadNative for PreparedNativeItem {}
unsafe impl SameThreadNative for Vec<PreparedNativeItem> {}
unsafe impl SameThreadNative for Vec<(PreparedNativeItem, PreparedNativeItem)> {}
unsafe impl SameThreadNative for Vec<(dynwinrt::WinRTValue, dynwinrt::WinRTValue)> {}

fn prepare_native_item_for_slot_off_gil(
    value: dynwinrt::WinRTValue,
    src_type: &dynwinrt::TypeHandle,
    dst_type: &dynwinrt::TypeHandle,
) -> dynwinrt::Result<PreparedNativeItem> {
    if src_type == dst_type {
        return Ok(PreparedNativeItem::Verbatim(value));
    }
    if let Some(inner_type) = src_type.ireference_inner_type()
        && dst_type.kind() != dynwinrt::TypeKind::Object
    {
        match value {
            dynwinrt::WinRTValue::Null => {
                return Ok(PreparedNativeItem::Convert {
                    value: dynwinrt::WinRTValue::Null,
                    src_type: inner_type,
                });
            }
            dynwinrt::WinRTValue::Object(ref obj) if !obj.as_raw().is_null() => {
                let get_value = dynwinrt::MethodHandle::from_signature(
                    Arc::clone(&TABLE),
                    6,
                    dynwinrt::MethodSignature::new(&TABLE).add_out(inner_type.clone()),
                );
                let inner = get_value.invoke_single(obj.as_raw(), &[])?.ok_or_else(|| {
                    dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(E_POINTER))
                })?;
                return prepare_native_item_for_slot_off_gil(inner, &inner_type, dst_type);
            }
            _ => {}
        }
    }
    if matches!(value, dynwinrt::WinRTValue::Struct(_))
        && dst_type.ireference_inner_type().as_ref() == Some(src_type)
    {
        let boxed = dynwinrt::box_ireference(value, src_type.clone())?;
        return Ok(PreparedNativeItem::Verbatim(boxed));
    }
    if matches!(
        value,
        dynwinrt::WinRTValue::Object(_) | dynwinrt::WinRTValue::Async(_)
    ) {
        return Ok(PreparedNativeItem::ConvertObject(DetachedValue::resolve(
            value,
        )?));
    }
    Ok(PreparedNativeItem::Convert {
        value,
        src_type: src_type.clone(),
    })
}

fn strict_native_scalar_to_py(
    py: Python<'_>,
    value: &dynwinrt::WinRTValue,
    src_type: &dynwinrt::TypeHandle,
) -> PyResult<Py<PyAny>> {
    use pyo3::IntoPyObjectExt;
    match value {
        dynwinrt::WinRTValue::Null => Ok(py.None()),
        dynwinrt::WinRTValue::Bool(v) => v.into_py_any(py),
        dynwinrt::WinRTValue::I8(v) => v.into_py_any(py),
        dynwinrt::WinRTValue::U8(v) => v.into_py_any(py),
        dynwinrt::WinRTValue::I16(v) => v.into_py_any(py),
        dynwinrt::WinRTValue::U16(v) => {
            if src_type.kind() == dynwinrt::TypeKind::Char16 {
                let raw = unsafe { pyo3::ffi::PyUnicode_FromOrdinal(std::ffi::c_int::from(*v)) };
                if raw.is_null() {
                    return Err(PyErr::fetch(py));
                }
                Ok(unsafe { Bound::from_owned_ptr(py, raw) }.unbind())
            } else {
                v.into_py_any(py)
            }
        }
        dynwinrt::WinRTValue::I32(v) => v.into_py_any(py),
        dynwinrt::WinRTValue::U32(v) => v.into_py_any(py),
        dynwinrt::WinRTValue::I64(v) => v.into_py_any(py),
        dynwinrt::WinRTValue::U64(v) => v.into_py_any(py),
        dynwinrt::WinRTValue::F32(v) => f64::from(*v).into_py_any(py),
        dynwinrt::WinRTValue::F64(v) => v.into_py_any(py),
        dynwinrt::WinRTValue::HResult(hr) => hr.0.into_py_any(py),
        dynwinrt::WinRTValue::Enum { value, type_handle } => {
            if type_handle.underlying_kind() == dynwinrt::TypeKind::U32 {
                (*value as u32).into_py_any(py)
            } else {
                value.into_py_any(py)
            }
        }
        dynwinrt::WinRTValue::Guid(guid) => Ok(py
            .import("uuid")?
            .getattr("UUID")?
            .call1((WinGUID(*guid).to_string(),))?
            .unbind()),
        dynwinrt::WinRTValue::HString(hs) => {
            Ok(hstring_to_py_str_strict(py, hs)?.into_any().unbind())
        }
        dynwinrt::WinRTValue::Struct(data) => {
            if data.type_handle() != src_type {
                return Err(PyTypeError::new_err(format!(
                    "WinRT struct value '{}' does not match declared collection element type '{}'",
                    data.type_handle().display_name(),
                    src_type.display_name()
                )));
            }
            let Some((name, fields)) = data.type_handle().struct_name_and_fields() else {
                return Err(PyTypeError::new_err(format!(
                    "Cannot losslessly convert WinRT struct '{}' across collection element types",
                    src_type.display_name()
                )));
            };
            use dynwinrt::TypeKind;
            match (name.as_str(), fields.as_slice()) {
                ("Windows.Foundation.DateTime", [TypeKind::I64]) => Ok(py
                    .import("dynwinrt.dynwinrt")?
                    .getattr("_dynwinrt_ticks_to_datetime")?
                    .call1((data.get_field::<i64>(0),))?
                    .unbind()),
                ("Windows.Foundation.TimeSpan", [TypeKind::I64]) => Ok(py
                    .import("dynwinrt.dynwinrt")?
                    .getattr("_dynwinrt_ticks_to_timedelta")?
                    .call1((data.get_field::<i64>(0),))?
                    .unbind()),
                ("Windows.Foundation.Point", [TypeKind::F32, TypeKind::F32]) => Ok(py
                    .import("dynwinrt.values")?
                    .getattr("Point")?
                    .call1((
                        f64::from(data.get_field::<f32>(0)),
                        f64::from(data.get_field::<f32>(1)),
                    ))?
                    .unbind()),
                ("Windows.Foundation.Size", [TypeKind::F32, TypeKind::F32]) => Ok(py
                    .import("dynwinrt.values")?
                    .getattr("Size")?
                    .call1((
                        f64::from(data.get_field::<f32>(0)),
                        f64::from(data.get_field::<f32>(1)),
                    ))?
                    .unbind()),
                (
                    "Windows.Foundation.Rect",
                    [TypeKind::F32, TypeKind::F32, TypeKind::F32, TypeKind::F32],
                ) => Ok(py
                    .import("dynwinrt.values")?
                    .getattr("Rect")?
                    .call1((
                        f64::from(data.get_field::<f32>(0)),
                        f64::from(data.get_field::<f32>(1)),
                        f64::from(data.get_field::<f32>(2)),
                        f64::from(data.get_field::<f32>(3)),
                    ))?
                    .unbind()),
                _ => Err(PyTypeError::new_err(format!(
                    "Cannot losslessly convert WinRT struct '{}' across collection element types",
                    src_type.display_name()
                ))),
            }
        }
        other => Err(PyTypeError::new_err(format!(
            "Cannot convert WinRT value ({}) across collection element types",
            value_kind(other)
        ))),
    }
}

fn convert_prepared_item_on_gil(
    py: Python<'_>,
    prepared: PreparedNativeItem,
    wrap: &Bound<'_, PyAny>,
    operation: &str,
    slot: InputSlot,
) -> PyResult<dynwinrt::WinRTValue> {
    match prepared {
        PreparedNativeItem::Verbatim(val) => Ok(val),
        PreparedNativeItem::ConvertObject(detached) => {
            let temp = Py::new(
                py,
                DynWinRTValue::new_managed_full(
                    detached.value,
                    detached.access_any_thread,
                    detached.release_any_thread,
                    detached.weak_parent,
                    None,
                    detached.identity_raw,
                    detached.known_iid,
                    None,
                ),
            )?;
            let call_res = wrap.call1((temp.bind(py),));
            let snapshot_res = call_res.and_then(|wrapped| {
                let val_ref = wrapped.cast::<DynWinRTValue>().map_err(|_| {
                    PyTypeError::new_err(format!("{operation}: wrapper must return DynWinRTValue"))
                })?;
                val_ref.get().snapshot_input(operation, slot)
            });
            let release_res = temp.get().release_off_gil(py);
            let value = snapshot_res?;
            release_res?;
            Ok(value)
        }
        PreparedNativeItem::Convert { value, src_type } => {
            let py_res = strict_native_scalar_to_py(py, &value, &src_type);
            if value.contains_com_references() {
                detach_native(py, value, drop);
            }
            let py_item = py_res?;
            let wrapped = wrap.call1((py_item,))?;
            let val_ref = wrapped.cast::<DynWinRTValue>().map_err(|_| {
                PyTypeError::new_err(format!("{operation}: wrapper must return DynWinRTValue"))
            })?;
            val_ref.get().snapshot_input(operation, slot)
        }
    }
}

fn convert_prepared_items_on_gil(
    py: Python<'_>,
    prepared: Vec<PreparedNativeItem>,
    wrap: &Bound<'_, PyAny>,
    operation: &str,
    slot_fn: fn(usize) -> InputSlot,
) -> PyResult<Vec<dynwinrt::WinRTValue>> {
    let mut converted = Vec::with_capacity(prepared.len());
    let mut iter = prepared.into_iter().enumerate();
    while let Some((index, item)) = iter.next() {
        match convert_prepared_item_on_gil(py, item, wrap, operation, slot_fn(index)) {
            Ok(val) => converted.push(val),
            Err(err) => {
                let remaining: Vec<PreparedNativeItem> = iter.map(|(_, item)| item).collect();
                detach_native(py, (converted, remaining), drop);
                return Err(err);
            }
        }
    }
    Ok(converted)
}

fn convert_prepared_entries_on_gil(
    py: Python<'_>,
    prepared: Vec<(PreparedNativeItem, PreparedNativeItem)>,
    wrap_key: &Bound<'_, PyAny>,
    wrap_value: &Bound<'_, PyAny>,
    operation: &str,
) -> PyResult<Vec<(dynwinrt::WinRTValue, dynwinrt::WinRTValue)>> {
    let mut converted = Vec::with_capacity(prepared.len());
    let mut iter = prepared.into_iter().enumerate();
    while let Some((index, (key_item, val_item))) = iter.next() {
        let key_val = match convert_prepared_item_on_gil(
            py,
            key_item,
            wrap_key,
            operation,
            InputSlot::Key(index),
        ) {
            Ok(k) => k,
            Err(err) => {
                let remaining: Vec<(PreparedNativeItem, PreparedNativeItem)> =
                    iter.map(|(_, pair)| pair).collect();
                detach_native(py, (converted, val_item, remaining), drop);
                return Err(err);
            }
        };
        let val = match convert_prepared_item_on_gil(
            py,
            val_item,
            wrap_value,
            operation,
            InputSlot::Value(index),
        ) {
            Ok(v) => v,
            Err(err) => {
                let remaining: Vec<(PreparedNativeItem, PreparedNativeItem)> =
                    iter.map(|(_, pair)| pair).collect();
                detach_native(py, (converted, key_val, remaining), drop);
                return Err(err);
            }
        };
        converted.push((key_val, val));
    }
    Ok(converted)
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
pub(crate) fn _dynwinrt_try_copy_native_map_from_source(
    py: Python<'_>,
    raw: &Bound<'_, DynWinRTValue>,
    src_key_type: &DynWinRTType,
    src_value_type: &DynWinRTType,
    wrap_key: &Bound<'_, PyAny>,
    wrap_value: &Bound<'_, PyAny>,
    dst_key_type: &DynWinRTType,
    dst_value_type: &DynWinRTType,
    read_only_view: bool,
) -> PyResult<Option<Py<DynWinRTValue>>> {
    let src_key = src_key_type.0.clone();
    let src_val = src_value_type.0.clone();
    let dst_key = dst_key_type.0.clone();
    let dst_val = dst_value_type.0.clone();
    let src_iids = TABLE
        .try_map_iids(&src_key, &src_val)
        .map_err(map_dynwinrt_error)?;
    let dst_iids = TABLE
        .try_map_iids(&dst_key, &dst_val)
        .map_err(map_dynwinrt_error)?;
    let Some((value_arc, com_context)) = snapshot_live_com_receiver(raw.get())? else {
        return Ok(None);
    };
    let dst_key_prep = dst_key.clone();
    let dst_val_prep = dst_val.clone();
    let prepared = detach_native(
        py,
        (PinnedArcReceiver(value_arc), com_context),
        move |(receiver, com_context)| {
            ensure_pinned_com_idle(&receiver.0, &com_context)?;
            let entries =
                collect_native_map_entries_off_gil(&receiver.0, &src_iids, &src_key, &src_val)?;
            drop((receiver, com_context));
            let Some(entries) = entries else {
                return Ok(None);
            };
            let mut out = Vec::with_capacity(entries.len());
            for (k, v) in entries {
                let pk = prepare_native_item_for_slot_off_gil(k, &src_key, &dst_key_prep)?;
                let pv = prepare_native_item_for_slot_off_gil(v, &src_val, &dst_val_prep)?;
                out.push((pk, pv));
            }
            Ok(Some(out))
        },
    )
    .map_err(map_dynwinrt_error)?;
    let Some(prepared) = prepared else {
        return Ok(None);
    };
    let operation = if read_only_view {
        "DynWinRTValue.create_map_view()"
    } else {
        "DynWinRTValue.create_map()"
    };
    let converted = convert_prepared_entries_on_gil(py, prepared, wrap_key, wrap_value, operation)?;
    let detached = detach_native(py, converted, move |entries| {
        let result = if read_only_view {
            dynwinrt::map::create_map_view_value_from_values(
                &entries, &dst_key, &dst_val, dst_iids,
            )?
        } else {
            dynwinrt::map::create_map_value_from_values(&entries, &dst_key, &dst_val, dst_iids)?
        };
        DetachedValue::resolve(result)
    })
    .map_err(map_dynwinrt_error)?;
    tracked_detached_value(py, detached).map(Some)
}

#[pyfunction(signature = (raw, src_element_type, wrap, dst_element_type, read_only_view, *, from_iterator=false))]
pub(crate) fn _dynwinrt_try_copy_native_vector_from_source(
    py: Python<'_>,
    raw: &Bound<'_, DynWinRTValue>,
    src_element_type: &DynWinRTType,
    wrap: &Bound<'_, PyAny>,
    dst_element_type: &DynWinRTType,
    read_only_view: bool,
    from_iterator: bool,
) -> PyResult<Option<Py<DynWinRTValue>>> {
    let src_elem = src_element_type.0.clone();
    let dst_elem = dst_element_type.0.clone();
    let src_iids = TABLE
        .try_vector_iids(&src_elem)
        .map_err(map_dynwinrt_error)?;
    let dst_iids = TABLE
        .try_vector_iids(&dst_elem)
        .map_err(map_dynwinrt_error)?;
    let Some((value_arc, com_context)) = snapshot_live_com_receiver(raw.get())? else {
        return Ok(None);
    };
    let dst_elem_prep = dst_elem.clone();
    let prepared = detach_native(
        py,
        (PinnedArcReceiver(value_arc), com_context),
        move |(receiver, com_context)| {
            ensure_pinned_com_idle(&receiver.0, &com_context)?;
            let items =
                collect_native_items_off_gil(&receiver.0, &src_iids, &src_elem, from_iterator)?;
            drop((receiver, com_context));
            let Some(items) = items else {
                return Ok(None);
            };
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(prepare_native_item_for_slot_off_gil(
                    item,
                    &src_elem,
                    &dst_elem_prep,
                )?);
            }
            Ok(Some(out))
        },
    )
    .map_err(map_dynwinrt_error)?;
    let Some(prepared) = prepared else {
        return Ok(None);
    };
    let operation = if read_only_view {
        "DynWinRTValue.create_vector_view()"
    } else {
        "DynWinRTValue.create_vector()"
    };
    let converted =
        convert_prepared_items_on_gil(py, prepared, wrap, operation, InputSlot::Element)?;
    let detached = detach_native(py, converted, move |items| {
        let result = if read_only_view {
            dynwinrt::vector::create_vector_view_value_from_values(&items, &dst_elem, dst_iids)?
        } else {
            dynwinrt::vector::create_vector_value_from_values(&items, &dst_elem, dst_iids)?
        };
        DetachedValue::resolve(result)
    })
    .map_err(map_dynwinrt_error)?;
    tracked_detached_value(py, detached).map(Some)
}

#[pyfunction(signature = (raw, src_element_type, wrap, dst_element_type, *, from_iterator=false))]
pub(crate) fn _dynwinrt_try_copy_native_array_from_source(
    py: Python<'_>,
    raw: &Bound<'_, DynWinRTValue>,
    src_element_type: &DynWinRTType,
    wrap: &Bound<'_, PyAny>,
    dst_element_type: &DynWinRTType,
    from_iterator: bool,
) -> PyResult<Option<Py<DynWinRTValue>>> {
    let src_elem = src_element_type.0.clone();
    let dst_elem = dst_element_type.0.clone();
    let src_iids = TABLE
        .try_vector_iids(&src_elem)
        .map_err(map_dynwinrt_error)?;
    let Some((value_arc, com_context)) = snapshot_live_com_receiver(raw.get())? else {
        return Ok(None);
    };
    let dst_elem_prep = dst_elem.clone();
    let prepared = detach_native(
        py,
        (PinnedArcReceiver(value_arc), com_context),
        move |(receiver, com_context)| {
            ensure_pinned_com_idle(&receiver.0, &com_context)?;
            let items =
                collect_native_items_off_gil(&receiver.0, &src_iids, &src_elem, from_iterator)?;
            drop((receiver, com_context));
            let Some(items) = items else {
                return Ok(None);
            };
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(prepare_native_item_for_slot_off_gil(
                    item,
                    &src_elem,
                    &dst_elem_prep,
                )?);
            }
            Ok(Some(out))
        },
    )
    .map_err(map_dynwinrt_error)?;
    let Some(prepared) = prepared else {
        return Ok(None);
    };
    let converted = convert_prepared_items_on_gil(
        py,
        prepared,
        wrap,
        "DynWinRTArray.from_values()",
        InputSlot::Element,
    )?;
    let detached = detach_native(py, converted, move |items| {
        let array = dynwinrt::ArrayData::try_from_values(dst_elem, &items)
            .map_err(dynwinrt::Error::WindowsError)?;
        if array.contains_com_references() {
            dynwinrt::ensure_winrt_apartment()?;
        }
        DetachedValue::resolve(dynwinrt::WinRTValue::Array(array))
    })
    .map_err(map_dynwinrt_error)?;
    tracked_detached_value(py, detached).map(Some)
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
pub(crate) fn _dynwinrt_try_copy_native_map_keys_from_source(
    py: Python<'_>,
    raw: &Bound<'_, DynWinRTValue>,
    src_key_type: &DynWinRTType,
    src_value_type: &DynWinRTType,
    wrap: &Bound<'_, PyAny>,
    dst_element_type: &DynWinRTType,
    as_array: bool,
    read_only_view: bool,
) -> PyResult<Option<Py<DynWinRTValue>>> {
    let src_key = src_key_type.0.clone();
    let src_val = src_value_type.0.clone();
    let dst_elem = dst_element_type.0.clone();
    let src_iids = TABLE
        .try_map_iids(&src_key, &src_val)
        .map_err(map_dynwinrt_error)?;
    let dst_iids = if as_array {
        None
    } else {
        Some(
            TABLE
                .try_vector_iids(&dst_elem)
                .map_err(map_dynwinrt_error)?,
        )
    };
    let Some((value_arc, com_context)) = snapshot_live_com_receiver(raw.get())? else {
        return Ok(None);
    };
    let dst_elem_prep = dst_elem.clone();
    let prepared = detach_native(
        py,
        (PinnedArcReceiver(value_arc), com_context),
        move |(receiver, com_context)| {
            ensure_pinned_com_idle(&receiver.0, &com_context)?;
            let keys = collect_native_map_keys_off_gil(&receiver.0, &src_iids, &src_key)?;
            drop((receiver, com_context));
            let Some(keys) = keys else {
                return Ok(None);
            };
            let mut out = Vec::with_capacity(keys.len());
            for key in keys {
                out.push(prepare_native_item_for_slot_off_gil(
                    key,
                    &src_key,
                    &dst_elem_prep,
                )?);
            }
            Ok(Some(out))
        },
    )
    .map_err(map_dynwinrt_error)?;
    let Some(prepared) = prepared else {
        return Ok(None);
    };
    let operation = if as_array {
        "DynWinRTArray.from_values()"
    } else if read_only_view {
        "DynWinRTValue.create_vector_view()"
    } else {
        "DynWinRTValue.create_vector()"
    };
    let converted =
        convert_prepared_items_on_gil(py, prepared, wrap, operation, InputSlot::Element)?;
    let detached = detach_native(py, converted, move |items| {
        if let Some(dst_iids) = dst_iids {
            let result = if read_only_view {
                dynwinrt::vector::create_vector_view_value_from_values(&items, &dst_elem, dst_iids)?
            } else {
                dynwinrt::vector::create_vector_value_from_values(&items, &dst_elem, dst_iids)?
            };
            DetachedValue::resolve(result)
        } else {
            let array = dynwinrt::ArrayData::try_from_values(dst_elem, &items)
                .map_err(dynwinrt::Error::WindowsError)?;
            if array.contains_com_references() {
                dynwinrt::ensure_winrt_apartment()?;
            }
            DetachedValue::resolve(dynwinrt::WinRTValue::Array(array))
        }
    })
    .map_err(map_dynwinrt_error)?;
    tracked_detached_value(py, detached).map(Some)
}

#[pyfunction]
pub(crate) fn _dynwinrt_try_copy_native_iterator(
    py: Python<'_>,
    raw: &Bound<'_, DynWinRTValue>,
    element_type: &DynWinRTType,
    read_only_view: bool,
) -> PyResult<Option<Py<DynWinRTValue>>> {
    copy_native_vector(py, raw, element_type, read_only_view, true)
}

#[pyfunction]
pub(crate) fn _dynwinrt_try_copy_native_vector(
    py: Python<'_>,
    raw: &Bound<'_, DynWinRTValue>,
    element_type: &DynWinRTType,
    read_only_view: bool,
) -> PyResult<Option<Py<DynWinRTValue>>> {
    copy_native_vector(py, raw, element_type, read_only_view, false)
}

fn copy_native_vector(
    py: Python<'_>,
    raw: &Bound<'_, DynWinRTValue>,
    element_type: &DynWinRTType,
    read_only_view: bool,
    from_iterator: bool,
) -> PyResult<Option<Py<DynWinRTValue>>> {
    let element_type = element_type.0.clone();
    let iids = TABLE
        .try_vector_iids(&element_type)
        .map_err(map_dynwinrt_error)?;
    let Some((value_arc, com_context)) = snapshot_live_com_receiver(raw.get())? else {
        return Ok(None);
    };
    let detached = detach_native(
        py,
        (PinnedArcReceiver(value_arc), com_context),
        move |(receiver, com_context)| {
            ensure_pinned_com_idle(&receiver.0, &com_context)?;
            let items =
                collect_native_items_off_gil(&receiver.0, &iids, &element_type, from_iterator)?;
            drop((receiver, com_context));
            let Some(items) = items else {
                return Ok(None);
            };
            let result = if read_only_view {
                dynwinrt::vector::create_vector_view_value_from_values(&items, &element_type, iids)?
            } else {
                dynwinrt::vector::create_vector_value_from_values(&items, &element_type, iids)?
            };
            DetachedValue::resolve(result).map(Some)
        },
    )
    .map_err(map_dynwinrt_error)?;
    detached.map(|v| tracked_detached_value(py, v)).transpose()
}

#[pyfunction]
pub(crate) fn _dynwinrt_try_copy_native_map(
    py: Python<'_>,
    raw: &Bound<'_, DynWinRTValue>,
    key_type: &DynWinRTType,
    value_type: &DynWinRTType,
    read_only_view: bool,
) -> PyResult<Option<Py<DynWinRTValue>>> {
    let key_type = key_type.0.clone();
    let value_type = value_type.0.clone();
    let iids = TABLE
        .try_map_iids(&key_type, &value_type)
        .map_err(map_dynwinrt_error)?;
    let Some((value_arc, com_context)) = snapshot_live_com_receiver(raw.get())? else {
        return Ok(None);
    };
    let detached = detach_native(
        py,
        (PinnedArcReceiver(value_arc), com_context),
        move |(receiver, com_context)| {
            ensure_pinned_com_idle(&receiver.0, &com_context)?;
            let entries =
                collect_native_map_entries_off_gil(&receiver.0, &iids, &key_type, &value_type)?;
            drop((receiver, com_context));
            let Some(entries) = entries else {
                return Ok(None);
            };
            let result = if read_only_view {
                dynwinrt::map::create_map_view_value_from_values(
                    &entries,
                    &key_type,
                    &value_type,
                    iids,
                )?
            } else {
                dynwinrt::map::create_map_value_from_values(&entries, &key_type, &value_type, iids)?
            };
            DetachedValue::resolve(result).map(Some)
        },
    )
    .map_err(map_dynwinrt_error)?;
    detached.map(|v| tracked_detached_value(py, v)).transpose()
}

#[pyfunction(signature = (raw, element_type, *, from_iterator=false))]
pub(crate) fn _dynwinrt_try_copy_native_array(
    py: Python<'_>,
    raw: &Bound<'_, DynWinRTValue>,
    element_type: &DynWinRTType,
    from_iterator: bool,
) -> PyResult<Option<Py<DynWinRTValue>>> {
    let element_type = element_type.0.clone();
    let iids = TABLE
        .try_vector_iids(&element_type)
        .map_err(map_dynwinrt_error)?;
    let Some((value_arc, com_context)) = snapshot_live_com_receiver(raw.get())? else {
        return Ok(None);
    };
    let detached = detach_native(
        py,
        (PinnedArcReceiver(value_arc), com_context),
        move |(receiver, com_context)| {
            ensure_pinned_com_idle(&receiver.0, &com_context)?;
            let items =
                collect_native_items_off_gil(&receiver.0, &iids, &element_type, from_iterator)?;
            drop((receiver, com_context));
            let Some(items) = items else {
                return Ok(None);
            };
            let array = dynwinrt::ArrayData::try_from_values(element_type, &items)
                .map_err(dynwinrt::Error::WindowsError)?;
            if array.contains_com_references() {
                dynwinrt::ensure_winrt_apartment()?;
            }
            DetachedValue::resolve(dynwinrt::WinRTValue::Array(array)).map(Some)
        },
    )
    .map_err(map_dynwinrt_error)?;
    detached.map(|v| tracked_detached_value(py, v)).transpose()
}

#[pymethods]
impl DynWinRTValue {
    #[staticmethod]
    fn activation_factory(
        py: Python<'_>,
        name: &Bound<'_, PyString>,
    ) -> PyResult<Py<DynWinRTValue>> {
        let hs = py_str_to_hstring(name)?;
        let value = detach_native(py, hs, move |hs| {
            let value = WINUI_MODULES.activation_factory(&hs)?;
            DetachedValue::resolve(value)
        })
        .map_err(map_dynwinrt_error)?;
        tracked_detached_value(py, value)
    }

    /// Return a QI'd WinRT activation factory for `(class_name, iid)` from a
    /// bounded thread-local, apartment-scoped cache.
    ///
    /// Returns a fresh owned/tracked `DynWinRTValue` whose `.release()` never
    /// invalidates the cache entry. The thread-local cache is deterministically
    /// cleared on apartment transitions, inside `leave_managed_apartment_with_drain()`
    /// before `RoUninitialize()`/`CoUninitialize()`, and during `atexit`.
    #[staticmethod]
    fn _cached_activation_factory(
        py: Python<'_>,
        class_name: &Bound<'_, PyString>,
        iid: &WinGUID,
    ) -> PyResult<Py<DynWinRTValue>> {
        let class_str = class_name.to_str()?;
        let target_iid = iid.0;
        let (returned_factory, is_agile, identity_raw) = detach_native(py, (), move |_| {
            let entry = cached_factory(class_str, target_iid)?;
            Ok::<_, dynwinrt::Error>((
                dynwinrt::ComObject::clone(&entry.factory),
                entry.is_agile,
                entry.identity_raw,
            ))
        })
        .map_err(map_dynwinrt_error)?;
        let post_owner = NativeOwner::current();
        let detached = DetachedValue::with_known_agility(
            dynwinrt::WinRTValue::Object(returned_factory),
            is_agile,
        )
        .with_identity_and_iid(identity_raw, Some(target_iid));
        tracked_detached_value_impl(py, detached, None, Some(post_owner))
    }

    /// Create an owned WinRT IBuffer by copying Python bytes, bytearray, or a 1D 1-byte buffer.
    #[staticmethod]
    fn from_bytes(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<Py<DynWinRTValue>> {
        if let Ok(bytes) = data.cast::<PyBytes>() {
            // `PyBytes` is immutable, so borrowing its bytes across `detach_native`
            // is data-race free while `backed` stays pinned on this frame and drops
            // with the GIL held.
            let backed = PyBackedBytes::from(bytes.to_owned());
            let slice: &[u8] = backed.as_ref();
            let value = detach_native(py, (), move |_| {
                let value = dynwinrt::copy_to_ibuffer(slice)?;
                DetachedValue::resolve(value)
            })
            .map_err(map_dynwinrt_error)?;
            drop(backed);
            return tracked_detached_value(py, value);
        }
        // Snapshot mutable buffers (`bytearray` / `memoryview`) once into an owned
        // Vec while attached to Python so another thread cannot mutate or resize
        // the buffer while `copy_to_ibuffer` runs detached.
        let bytes = snapshot_1d_byte_buffer(data)?;
        let value = detach_native(py, (), move |_| {
            let value = dynwinrt::copy_to_ibuffer(&bytes)?;
            DetachedValue::resolve(value)
        })
        .map_err(map_dynwinrt_error)?;
        tracked_detached_value(py, value)
    }

    /// Compose a WinUI `Microsoft.UI.Xaml.Application` whose outer object
    /// exposes the supplied `IXamlMetadataProvider`.
    ///
    /// Mirrors JS `DynWinRtValue.createXamlApplication(metadataProvider, launchedCallback)`.
    #[staticmethod]
    #[pyo3(signature = (metadata_provider, launched_callback=None))]
    fn create_xaml_application(
        py: Python<'_>,
        metadata_provider: &Bound<'_, DynWinRTValue>,
        launched_callback: Option<&Bound<'_, DynWinRTValue>>,
    ) -> PyResult<Py<DynWinRTValue>> {
        let provider = pin_xaml_argument(
            metadata_provider,
            InputSlot::Argument(0),
            "create_xaml_application: metadata_provider must be an Object",
        )?;
        let callback = launched_callback
            .map(|value| {
                pin_xaml_argument(
                    value,
                    InputSlot::Argument(1),
                    "create_xaml_application: launched_callback must be an Object",
                )
            })
            .transpose()?;
        enum XamlArgError {
            InvalidProvider,
            InvalidCallback,
            Native(dynwinrt::Error),
        }
        let result = detach_native(
            py,
            (&provider, callback.as_ref()),
            |(provider, callback)| {
                let provider_res = provider.with_iunknown(|provider| match callback {
                    Some(callback) => match callback.with_iunknown(|callback| {
                        WINUI_MODULES
                            .create_xaml_application(provider, Some(callback))
                            .and_then(DetachedValue::resolve)
                    }) {
                        Some(res) => res.map_err(XamlArgError::Native),
                        None => Err(XamlArgError::InvalidCallback),
                    },
                    None => WINUI_MODULES
                        .create_xaml_application(provider, None)
                        .and_then(DetachedValue::resolve)
                        .map_err(XamlArgError::Native),
                });
                match provider_res {
                    Some(res) => res,
                    None => Err(XamlArgError::InvalidProvider),
                }
            },
        );
        let value = result.map_err(|error| match error {
            XamlArgError::InvalidProvider => PyRuntimeError::new_err(
                "create_xaml_application: metadata_provider must be an Object",
            ),
            XamlArgError::InvalidCallback => PyRuntimeError::new_err(
                "create_xaml_application: launched_callback must be an Object",
            ),
            XamlArgError::Native(error) => map_dynwinrt_error(error),
        })?;
        tracked_detached_value(py, value)
    }

    // -- Scalar constructors (full parity with JS) --

    #[staticmethod]
    fn from_bool(value: bool) -> DynWinRTValue {
        DynWinRTValue::new(dynwinrt::WinRTValue::Bool(value))
    }
    #[staticmethod]
    fn from_i8(value: i32) -> PyResult<DynWinRTValue> {
        Ok(DynWinRTValue::new(dynwinrt::WinRTValue::I8(checked_i8(
            value, "from_i8",
        )?)))
    }
    #[staticmethod]
    fn from_u8(value: u32) -> PyResult<DynWinRTValue> {
        Ok(DynWinRTValue::new(dynwinrt::WinRTValue::U8(checked_u8(
            value, "from_u8",
        )?)))
    }
    #[staticmethod]
    fn from_i16(value: i32) -> PyResult<DynWinRTValue> {
        Ok(DynWinRTValue::new(dynwinrt::WinRTValue::I16(checked_i16(
            value, "from_i16",
        )?)))
    }
    #[staticmethod]
    fn from_u16(value: u32) -> PyResult<DynWinRTValue> {
        Ok(DynWinRTValue::new(dynwinrt::WinRTValue::U16(checked_u16(
            value, "from_u16",
        )?)))
    }
    #[staticmethod]
    fn from_i32(value: i32) -> DynWinRTValue {
        DynWinRTValue::new(dynwinrt::WinRTValue::I32(value))
    }
    #[staticmethod]
    fn from_hresult(value: i32) -> DynWinRTValue {
        DynWinRTValue::new(dynwinrt::WinRTValue::HResult(windows::core::HRESULT(value)))
    }
    #[staticmethod]
    fn from_u32(value: u32) -> DynWinRTValue {
        DynWinRTValue::new(dynwinrt::WinRTValue::U32(value))
    }
    #[staticmethod]
    fn from_i64(value: i64) -> DynWinRTValue {
        DynWinRTValue::new(dynwinrt::WinRTValue::I64(value))
    }
    #[staticmethod]
    fn from_u64(value: u64) -> DynWinRTValue {
        DynWinRTValue::new(dynwinrt::WinRTValue::U64(value))
    }
    #[staticmethod]
    fn from_f32(value: f32) -> DynWinRTValue {
        DynWinRTValue::new(dynwinrt::WinRTValue::F32(value))
    }
    #[staticmethod]
    fn from_f64(value: f64) -> DynWinRTValue {
        DynWinRTValue::new(dynwinrt::WinRTValue::F64(value))
    }
    #[staticmethod]
    fn from_hstring(value: &Bound<'_, PyString>) -> PyResult<DynWinRTValue> {
        Ok(DynWinRTValue::new(dynwinrt::WinRTValue::HString(
            py_str_to_hstring(value)?,
        )))
    }
    #[staticmethod]
    fn from_guid(value: &WinGUID) -> DynWinRTValue {
        DynWinRTValue::new(dynwinrt::WinRTValue::Guid(value.0))
    }
    #[staticmethod]
    fn null_value() -> DynWinRTValue {
        DynWinRTValue::new(dynwinrt::WinRTValue::Null)
    }

    /// Create an enum value within the enum's declared i32 or u32 range.
    #[staticmethod]
    fn enum_value(enum_type: &DynWinRTType, value: i64) -> PyResult<DynWinRTValue> {
        enum_type
            .0
            .enum_value(value)
            .map(DynWinRTValue::new)
            .map_err(map_dynwinrt_error)
    }

    #[staticmethod]
    fn box_reference(
        py: Python<'_>,
        value: &Bound<'_, DynWinRTValue>,
        value_type: &DynWinRTType,
    ) -> PyResult<Py<DynWinRTValue>> {
        let native = value
            .get()
            .snapshot_input("DynWinRTValue.box_reference()", InputSlot::Argument(0))?;
        let value_type = value_type.0.clone();
        let boxed = detach_native(py, native, move |native| {
            let boxed = dynwinrt::box_ireference(native, value_type)?;
            DetachedValue::resolve(boxed)
        })
        .map_err(map_dynwinrt_error)?;
        tracked_detached_value(py, boxed)
    }

    /// Get the signed or unsigned numeric value of an enum. Returns None if not an enum.
    fn get_enum_int(&self) -> Option<i64> {
        self.snapshot_value_arc_infallible()
            .and_then(|value| value.as_enum_number())
    }

    /// Get the member name of an enum value.
    fn get_enum_name(&self) -> Option<String> {
        let value = self.snapshot_value_arc_infallible()?;
        match &*value {
            dynwinrt::WinRTValue::Enum { value, type_handle } => {
                type_handle.enum_member_name(*value)
            }
            _ => None,
        }
    }

    /// Create an IVector<T> from items.
    #[staticmethod]
    fn create_vector(
        py: Python<'_>,
        items: Vec<Py<DynWinRTValue>>,
        element_type: &DynWinRTType,
    ) -> PyResult<Py<DynWinRTValue>> {
        create_vector_impl(
            py,
            "DynWinRTValue.create_vector()",
            items,
            element_type,
            false,
        )
    }

    /// Create an immutable IVectorView<T> snapshot from items.
    #[staticmethod]
    fn create_vector_view(
        py: Python<'_>,
        items: Vec<Py<DynWinRTValue>>,
        element_type: &DynWinRTType,
    ) -> PyResult<Py<DynWinRTValue>> {
        create_vector_impl(
            py,
            "DynWinRTValue.create_vector_view()",
            items,
            element_type,
            true,
        )
    }

    /// Create an IMap<K,V> from parallel key/value lists.
    #[staticmethod]
    fn create_map(
        py: Python<'_>,
        keys: Vec<Py<DynWinRTValue>>,
        values: Vec<Py<DynWinRTValue>>,
        key_type: &DynWinRTType,
        value_type: &DynWinRTType,
    ) -> PyResult<Py<DynWinRTValue>> {
        create_map_impl(
            py,
            "DynWinRTValue.create_map()",
            "create_map",
            keys,
            values,
            key_type,
            value_type,
            false,
        )
    }

    /// Create an immutable IMapView<K,V> snapshot from parallel key/value lists.
    #[staticmethod]
    fn create_map_view(
        py: Python<'_>,
        keys: Vec<Py<DynWinRTValue>>,
        values: Vec<Py<DynWinRTValue>>,
        key_type: &DynWinRTType,
        value_type: &DynWinRTType,
    ) -> PyResult<Py<DynWinRTValue>> {
        create_map_impl(
            py,
            "DynWinRTValue.create_map_view()",
            "create_map_view",
            keys,
            values,
            key_type,
            value_type,
            true,
        )
    }

    /// Await an async WinRT operation (blocks the current thread).
    /// Releases the Python GIL while waiting so other threads can proceed.
    fn wait(slf: &Bound<'_, Self>) -> PyResult<Py<DynWinRTValue>> {
        let py = slf.py();
        let (value_arc, shared) = slf.get().snapshot_live_arc_and_async()?;
        let value = (*value_arc).clone();
        let result = super::async_runtime::wait_for_async(&value, shared.as_ref(), py)?;
        tracked_detached_value(py, result)
    }

    #[pyo3(signature = (timeout=None))]
    fn wait_terminal(slf: &Bound<'_, Self>, timeout: Option<f64>) -> PyResult<bool> {
        let py = slf.py();
        let (value_arc, shared) = slf.get().snapshot_live_arc_and_async()?;
        let info = match &*value_arc {
            dynwinrt::WinRTValue::Async(info) => info.clone(),
            _ => {
                return Err(PyRuntimeError::new_err("wait_terminal: not an async value"));
            }
        };
        if let Some(shared) = shared {
            shared.wait_terminal(py, &info, timeout)
        } else {
            let agile = detach_native(py, &info, |info| info.is_agile());
            super::async_runtime::SharedAsyncState::with_agility(agile)
                .wait_terminal(py, &info, timeout)
        }
    }

    fn _get_async_results(slf: &Bound<'_, Self>) -> PyResult<Py<DynWinRTValue>> {
        let py = slf.py();
        let value_arc = slf.get().snapshot_live_arc()?;
        let value = (*value_arc).clone();
        let result = detach_native(py, &value, |value| {
            let result = dynwinrt::get_async_results(value)?;
            DetachedValue::resolve(result)
        })
        .map_err(map_dynwinrt_error)?;
        tracked_detached_value(py, result)
    }

    fn _async_is_started(slf: &Bound<'_, Self>) -> PyResult<bool> {
        let py = slf.py();
        let value_arc = slf.get().snapshot_live_arc()?;
        let info = match &*value_arc {
            dynwinrt::WinRTValue::Async(info) => info.clone(),
            _ => {
                return Err(PyRuntimeError::new_err(
                    "value is not a WinRT async operation",
                ));
            }
        };
        detach_native(py, &info, |info| info.is_started()).map_err(map_dynwinrt_error)
    }

    fn _register_lifetime_scope(&self, scope_id: u64) {
        let shared = self.lock_state_infallible().async_state.clone();
        if let Some(shared) = shared {
            shared.register_scope_id(scope_id);
        }
    }

    fn _check_apartment_release(slf: &Bound<'_, Self>) -> PyResult<()> {
        slf.get().ensure_no_active_buffer_exports()?;
        Self::check_async_release(slf, super::async_runtime::ReleaseTarget::Apartment)
    }

    fn _check_scope_release(slf: &Bound<'_, Self>) -> PyResult<()> {
        slf.get().ensure_no_active_buffer_exports()?;
        Self::check_async_release(slf, super::async_runtime::ReleaseTarget::Scope)
    }

    /// Cancel the underlying WinRT async operation (calls `IAsyncInfo::Cancel`).
    /// Safe to call multiple times or on already-completed operations.
    ///
    /// Raises if this value is not an async operation.
    fn cancel(slf: &Bound<'_, Self>) -> PyResult<()> {
        let py = slf.py();
        let (value_arc, shared) = slf.get().snapshot_live_arc_and_async()?;
        let async_info = match &*value_arc {
            dynwinrt::WinRTValue::Async(a) => a.clone(),
            _ => return Err(PyRuntimeError::new_err("cancel: not an async value")),
        };
        if let Some(shared) = shared {
            shared.request_cancel(py, &async_info)
        } else {
            detach_native(py, &async_info, |info| info.cancel())
                .map_err(|error| map_dynwinrt_error_with_context(error, "Cancel failed"))
        }
    }

    /// Register a progress callback on an async-with-progress operation.
    fn on_progress(slf: &Bound<'_, Self>, callback: Py<PyAny>) -> PyResult<()> {
        let py = slf.py();
        let (value_arc, shared) = slf.get().snapshot_live_arc_and_async()?;
        let async_info = match &*value_arc {
            dynwinrt::WinRTValue::Async(a) => a.clone(),
            _ => return Err(PyRuntimeError::new_err("on_progress: not an async value")),
        };
        if let Some(shared) = shared {
            shared.register_raw_progress(py, &async_info, callback)
        } else {
            Err(PyRuntimeError::new_err("on_progress: not an async value"))
        }
    }

    // -- Conversion methods --

    fn _to_string_exact<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyString>> {
        match self.snapshot_value_arc()?.as_deref() {
            Some(dynwinrt::WinRTValue::HString(s)) => wide_to_py_str_preserving_surrogates(py, s),
            _ => Err(PyTypeError::new_err("expected an HSTRING")),
        }
    }

    fn to_string<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyString>> {
        let Some(value) = self.snapshot_value_arc_infallible() else {
            return Ok(PyString::new(py, "Unsupported type"));
        };
        match &*value {
            dynwinrt::WinRTValue::HString(s) => hstring_to_py_str(py, s),
            dynwinrt::WinRTValue::I32(i) => Ok(PyString::new(py, &i.to_string())),
            dynwinrt::WinRTValue::I64(i) => Ok(PyString::new(py, &i.to_string())),
            dynwinrt::WinRTValue::U32(i) => Ok(PyString::new(py, &i.to_string())),
            dynwinrt::WinRTValue::U64(i) => Ok(PyString::new(py, &i.to_string())),
            dynwinrt::WinRTValue::F32(f) => Ok(PyString::new(py, &f.to_string())),
            dynwinrt::WinRTValue::F64(f) => Ok(PyString::new(py, &f.to_string())),
            dynwinrt::WinRTValue::Bool(b) => Ok(PyString::new(py, &b.to_string())),
            dynwinrt::WinRTValue::Object(o) => {
                Ok(PyString::new(py, &format!("Object({:?})", o.as_unknown())))
            }
            dynwinrt::WinRTValue::Enum { value, type_handle } => {
                if let Some(name) = type_handle.enum_member_name(*value) {
                    Ok(PyString::new(py, &name))
                } else if type_handle.underlying_kind() == dynwinrt::TypeKind::U32 {
                    Ok(PyString::new(py, &(*value as u32).to_string()))
                } else {
                    Ok(PyString::new(py, &value.to_string()))
                }
            }
            _ => Ok(PyString::new(py, "Unsupported type")),
        }
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let inner = self.to_string(py)?;
        Ok(format!("DynWinRTValue({})", inner.to_string_lossy()))
    }

    fn __str__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyString>> {
        self.to_string(py)
    }

    fn to_number(&self) -> PyResult<i64> {
        let value = self.snapshot_value_arc()?;
        Self::to_number_value(value.as_deref().unwrap_or(&dynwinrt::WinRTValue::Null))
    }

    fn to_int(&self) -> PyResult<i128> {
        let value = self.snapshot_value_arc()?;
        let value = value.as_deref().unwrap_or(&dynwinrt::WinRTValue::Null);
        if let Some(value) = value.as_enum_number() {
            return Ok(i128::from(value));
        }
        match value {
            dynwinrt::WinRTValue::I32(i) => Ok(*i as i128),
            dynwinrt::WinRTValue::I64(i) => Ok(*i as i128),
            dynwinrt::WinRTValue::U32(i) => Ok(*i as i128),
            dynwinrt::WinRTValue::U64(i) => Ok(*i as i128),
            dynwinrt::WinRTValue::Bool(b) => Ok(*b as i128),
            dynwinrt::WinRTValue::I8(i) => Ok(*i as i128),
            dynwinrt::WinRTValue::U8(i) => Ok(*i as i128),
            dynwinrt::WinRTValue::I16(i) => Ok(*i as i128),
            dynwinrt::WinRTValue::U16(i) => Ok(*i as i128),
            _ => Err(PyRuntimeError::new_err("Cannot convert to int")),
        }
    }

    fn to_float(&self) -> PyResult<f64> {
        let value = self.snapshot_value_arc()?;
        match value.as_deref().unwrap_or(&dynwinrt::WinRTValue::Null) {
            dynwinrt::WinRTValue::F32(f) => Ok(*f as f64),
            dynwinrt::WinRTValue::F64(f) => Ok(*f),
            dynwinrt::WinRTValue::I32(i) => Ok(*i as f64),
            dynwinrt::WinRTValue::I64(i) => Ok(*i as f64),
            _ => Err(PyRuntimeError::new_err("Cannot convert to float")),
        }
    }

    fn to_bool(&self) -> PyResult<bool> {
        let value = self.snapshot_value_arc()?;
        match value.as_deref().unwrap_or(&dynwinrt::WinRTValue::Null) {
            dynwinrt::WinRTValue::Bool(b) => Ok(*b),
            other => Self::to_number_value(other).map(|n| n != 0),
        }
    }

    fn to_i64(&self) -> PyResult<i64> {
        let value = self.snapshot_value_arc()?;
        match value.as_deref().unwrap_or(&dynwinrt::WinRTValue::Null) {
            dynwinrt::WinRTValue::I64(i) => Ok(*i),
            dynwinrt::WinRTValue::U64(i) => i64::try_from(*i)
                .map_err(|_| PyRuntimeError::new_err("UInt64 value does not fit in Int64")),
            other => Self::to_number_value(other),
        }
    }

    fn to_u32(&self) -> PyResult<u32> {
        let value = self.snapshot_value_arc()?;
        match value.as_deref().unwrap_or(&dynwinrt::WinRTValue::Null) {
            dynwinrt::WinRTValue::U32(i) => Ok(*i),
            _ => Err(PyRuntimeError::new_err("Value is not a UInt32")),
        }
    }

    fn to_u64(&self) -> PyResult<u64> {
        let value = self.snapshot_value_arc()?;
        match value.as_deref().unwrap_or(&dynwinrt::WinRTValue::Null) {
            dynwinrt::WinRTValue::U64(i) => Ok(*i),
            _ => Err(PyRuntimeError::new_err("Value is not a UInt64")),
        }
    }

    fn to_f64(&self) -> PyResult<f64> {
        let value = self.snapshot_value_arc()?;
        match value.as_deref().unwrap_or(&dynwinrt::WinRTValue::Null) {
            dynwinrt::WinRTValue::F64(f) => Ok(*f),
            dynwinrt::WinRTValue::F32(f) => Ok(*f as f64),
            other => Self::to_number_value(other).map(|n| n as f64),
        }
    }

    fn to_guid(&self) -> PyResult<WinGUID> {
        let value = self.snapshot_value_arc()?;
        match value.as_deref().unwrap_or(&dynwinrt::WinRTValue::Null) {
            dynwinrt::WinRTValue::Guid(g) => Ok(WinGUID(*g)),
            _ => Err(PyRuntimeError::new_err("Value is not a GUID")),
        }
    }

    /// Copy the initialized bytes from a WinRT IBuffer into Python bytes.
    fn to_bytes<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyBytes>> {
        let py = slf.py();
        let value_arc = slf.get().snapshot_live_arc()?;
        let value = (*value_arc).clone();
        let bytes =
            detach_native(py, &value, dynwinrt::copy_from_ibuffer).map_err(map_dynwinrt_error)?;
        Ok(PyBytes::new(py, &bytes))
    }

    /// Return a live, writable, zero-copy `memoryview` over the initialized
    /// (`Length`) bytes of a WinRT IBuffer via `IBufferByteAccess`.
    fn as_memoryview<'py>(
        slf: &Bound<'py, Self>,
        py: Python<'py>,
    ) -> PyResult<Bound<'py, PyMemoryView>> {
        let exporter = Bound::new(py, DynWinRTIBufferExport(slf.clone().unbind()))?;
        PyMemoryView::from(exporter.as_any())
    }

    fn is_null(&self) -> bool {
        self.is_null_fast()
    }

    /// Query `IInspectable::GetRuntimeClassName()` on a live COM object.
    ///
    /// Returns `None` for null values, non-COM values, pure `IUnknown` objects
    /// that do not implement `IInspectable`, empty names, or COM failures.
    fn get_runtime_class_name<'py>(
        slf: &Bound<'py, Self>,
    ) -> PyResult<Option<Bound<'py, PyString>>> {
        let py = slf.py();
        let Some(receiver) = slf.get().try_pin_com_receiver()? else {
            return Ok(None);
        };
        let name = detach_native(py, &receiver, move |receiver| {
            let inspectable = receiver.query_inspectable()?;
            let hstring = inspectable.GetRuntimeClassName().ok()?;
            (!hstring.is_empty()).then_some(hstring)
        });
        name.map(|hs| hstring_to_py_str(py, &hs)).transpose()
    }

    /// Explicitly unbox a WinRT `IPropertyValue` (delegating to `unbox_object`).
    #[pyo3(signature = (preserve_type = false))]
    fn unbox(slf: &Bound<'_, Self>, preserve_type: bool) -> PyResult<Py<PyAny>> {
        crate::object_value::unbox_dynwinrt_value(slf, preserve_type)
    }

    fn _matches_runtime_class(slf: &Bound<'_, Self>, iid: &WinGUID, name: &str) -> PyResult<bool> {
        let receiver = pin_object_receiver(slf, "collection runtime-class check")?;
        Self::matches_runtime_class_detached(slf.py(), &receiver, iid.0, name)
    }

    /// Validate the receiver-specific native collection contract before any
    /// method call. An array may already contain nulls when supplied as a
    /// DynWinRTArray or a raw DynWinRTValue.
    fn _validate_non_null_collection_input(
        slf: &Bound<'_, Self>,
        value: Py<DynWinRTValue>,
        iid: &WinGUID,
        name: &str,
    ) -> PyResult<Py<DynWinRTValue>> {
        let py = slf.py();
        let receiver = value.get();
        let current = receiver.probe_access_owner();
        let value_arc =
            {
                let state = receiver.lock_state()?;
                receiver.check_input_state(
                    &state,
                    "collection input",
                    InputSlot::Argument(0),
                    current,
                )?;
                state.value.as_ref().map(Arc::clone).ok_or_else(|| {
                    released_input_error("collection input", InputSlot::Argument(0))
                })?
            };
        let has_owner = receiver.ownership.owns_com();
        let access_any_thread = receiver.access_any_thread;
        let release_any_thread = receiver.release_any_thread;
        let cached_identity = receiver.identity_raw.load(Ordering::Acquire);
        let cached_iid = receiver.known_iid;
        let contains_null = match &*value_arc {
            dynwinrt::WinRTValue::Array(data) => {
                data.contains_com_references()
                    && (0..data.len()).any(|index| data.get(index).is_null_object())
            }
            other => other.is_null_object(),
        };
        if contains_null {
            let receiver = pin_object_receiver(slf, "collection runtime-class check")?;
            if Self::matches_runtime_class_detached(py, &receiver, iid.0, name)? {
                return Err(PyTypeError::new_err(format!(
                    "{name} requires a non-null IJsonValue; use JsonValue.create_null_value() for JSON null"
                )));
            }
        }
        let detached = if !value_arc.contains_com_references() {
            DetachedValue::scalar((*value_arc).clone())
        } else {
            detach_native(py, PinnedArcReceiver(value_arc), move |pinned| {
                let native = (*pinned.0).clone();
                drop(pinned);
                if has_owner || access_any_thread || release_any_thread {
                    Ok::<DetachedValue, dynwinrt::Error>(
                        DetachedValue::with_thread_policy(
                            native,
                            access_any_thread,
                            release_any_thread,
                        )
                        .with_identity_and_iid(
                            (cached_identity != 0).then_some(cached_identity),
                            cached_iid,
                        ),
                    )
                } else {
                    DetachedValue::resolve(native)
                }
            })
            .map_err(map_dynwinrt_error)?
        };
        tracked_detached_value(py, detached)
    }

    /// Guard-only QueryInterface probe; never treats a native failure as a non-match.
    fn _try_query_interface(slf: &Bound<'_, Self>, iid: &WinGUID) -> PyResult<bool> {
        let py = slf.py();
        let Some(receiver) = slf.get().try_pin_com_receiver()? else {
            return Ok(false);
        };
        let iid = iid.0;
        let query_result = detach_native(py, &receiver, move |receiver| {
            receiver.query_iunknown(&iid).map(|_| ())
        });
        match query_result {
            Ok(()) => Ok(true),
            Err(dynwinrt::Error::WindowsError(error))
                if error.code() == windows::Win32::Foundation::E_NOINTERFACE =>
            {
                Ok(false)
            }
            Err(error) => Err(map_dynwinrt_error(error)),
        }
    }

    /// Whether `release()` has run on this value, directly or through
    /// `release_projected()` or a closing `projected_lifetime_scope()`.
    ///
    /// A released value is also `is_null()`; this tells it apart from a WinRT
    /// null reference, which remains usable as a null input.
    fn is_released(&self) -> bool {
        matches!(self.lock_state_infallible().lifecycle, Lifecycle::Released)
    }

    /// Release resources owned by this value and replace it with Null.
    ///
    /// This is idempotent so projected lifetime scopes can safely retry
    /// cleanup without double-releasing COM references.
    fn release(&self) -> PyResult<()> {
        let current = self.probe_release_owner();
        let (composition_link, shared, weak_parent, value, com_context) = {
            let mut state = self.lock_state()?;
            if matches!(state.lifecycle, Lifecycle::Released) {
                return Ok(());
            }
            ensure_native_owner_thread_for(
                self.ownership.thread_owner(),
                self.release_any_thread,
                "DynWinRTValue",
                current,
            )?;
            self.ensure_no_active_buffer_exports()?;
            let composition_link = state.composition_link.take();
            let shared = state.async_state.take();
            let weak_parent = state.weak_parent.take();
            let value = state.value.take();
            let com_context = state.com_context.take();
            state.lifecycle = Lifecycle::Released;
            (composition_link, shared, weak_parent, value, com_context)
        };
        if let Some(shared) = shared {
            shared.clear_raw_progress();
        }
        drop(composition_link);
        drop(value);
        drop(weak_parent);
        drop(com_context);
        Ok(())
    }

    /// Transfer composition GC hub tracking from `source` to `self` when a
    /// composed wrapper replaces its temporary factory return with a default-IID view.
    fn _transfer_composition_gc(
        slf: &Bound<'_, Self>,
        source: &Bound<'_, DynWinRTValue>,
    ) -> PyResult<()> {
        if slf.as_ptr() == source.as_ptr() {
            return Ok(());
        }
        let old = {
            let (mut dst, mut src) = if (slf.as_ptr() as usize) < (source.as_ptr() as usize) {
                let dst = slf.get().lock_state()?;
                let src = source.get().lock_state()?;
                (dst, src)
            } else {
                let src = source.get().lock_state()?;
                let dst = slf.get().lock_state()?;
                (dst, src)
            };
            if !matches!(dst.lifecycle, Lifecycle::Live { .. })
                || !matches!(dst.value.as_deref(), Some(dynwinrt::WinRTValue::Object(_)))
            {
                return Ok(());
            }
            src.composition_link
                .take()
                .and_then(|link| dst.composition_link.replace(link))
        };
        drop(old);
        Ok(())
    }

    /// Attach an additional internal wrapper handle (e.g. `_collection_obj`)
    /// to the shared `DynWinRTCompositionOwner` GC star-hub atomically with the
    /// `Live` check so a concurrent `release()` cannot leave a released value
    /// counted in `linked_live_count`.
    fn _attach_composition_gc(
        slf: &Bound<'_, Self>,
        owner: &Bound<'_, DynWinRTCompositionOwner>,
    ) -> PyResult<()> {
        let owner_py = owner.clone().unbind();
        let owner_ref = owner.get();
        let controller = owner_ref.controller.clone();
        let live_count = owner_ref.linked_live_count.clone();
        let old = {
            let mut state = slf.get().lock_state()?;
            if !matches!(state.lifecycle, Lifecycle::Live { .. })
                || !matches!(
                    state.value.as_deref(),
                    Some(dynwinrt::WinRTValue::Object(_))
                )
            {
                return Ok(());
            }
            if state
                .composition_link
                .as_ref()
                .and_then(|link| link.owner.as_ref())
                .is_some_and(|existing| existing.as_ptr() == owner.as_ptr())
            {
                return Ok(());
            }
            live_count.fetch_add(1, Ordering::AcqRel);
            let link = ComposedValueLink {
                owner: Some(owner_py),
                controller,
                live_count,
            };
            state.composition_link.replace(link)
        };
        drop(old);
        Ok(())
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        if let Ok(state) = self.state.try_lock()
            && let Some(link) = state.composition_link.as_ref()
            && let Some(owner) = link.owner.as_ref()
        {
            visit.call(owner)?;
        }
        Ok(())
    }

    fn __clear__(slf: &Bound<'_, Self>) {
        let Ok(mut state) = slf.get().state.try_lock() else {
            return;
        };
        let Some(link) = state.composition_link.as_ref() else {
            return;
        };
        let expected = link.live_count.load(Ordering::Acquire);
        let should_disconnect = matches!(state.lifecycle, Lifecycle::Live { .. })
            && matches!(
                state.value.as_deref(),
                Some(dynwinrt::WinRTValue::Object(_))
            )
            && link.controller.has_only_refs(expected);
        let safe_foreign = slf.get().release_any_thread
            && state
                .async_state
                .as_ref()
                .is_none_or(|s| s.can_drop_on_foreign_thread());
        let ownership = slf.get().ownership;
        let link = state.composition_link.take();
        let (old_value, shared, weak_parent) = if should_disconnect {
            let shared = state.async_state.take();
            let weak_parent = state.weak_parent.take();
            state.lifecycle = Lifecycle::Released;
            (state.value.take(), shared, weak_parent)
        } else {
            (None, None, None)
        };
        drop(state);
        let quarantine = must_quarantine_ownership(ownership, safe_foreign);
        if let Some(shared) = shared {
            if quarantine {
                std::mem::forget(shared);
            } else {
                shared.clear_raw_progress();
            }
        }
        if let Some(link) = link {
            if should_disconnect {
                let _ = link.controller.disconnect();
            }
            drop(link);
        }
        if let Some(old_value) = old_value {
            if quarantine {
                std::mem::forget(old_value);
                std::mem::forget(weak_parent);
                log_unsafe_native_owner_drop();
            } else {
                drop(old_value);
                drop(weak_parent);
            }
        }
    }

    fn as_raw(&self) -> PyResult<i64> {
        Ok(self.receiver("as_raw()")?.as_raw() as usize as i64)
    }

    fn identity_raw(slf: &Bound<'_, Self>) -> PyResult<i64> {
        slf.get().fast_identity_raw(slf).map(|addr| addr as i64)
    }

    /// COM QueryInterface — cast to a different interface.
    pub(crate) fn cast(slf: &Bound<'_, Self>, iid: &WinGUID) -> PyResult<Py<DynWinRTValue>> {
        let py = slf.py();
        let receiver_cell = slf.get();
        let current = receiver_cell.probe_access_owner();
        let (value_arc, weak_parent, com_context) = {
            let state = receiver_cell.lock_state()?;
            receiver_cell.ensure_live_state(&state, current)?;
            let value_arc = state
                .value
                .as_ref()
                .map(Arc::clone)
                .ok_or_else(released_receiver_error)?;
            (
                value_arc,
                state.weak_parent.clone(),
                state.com_context.clone(),
            )
        };
        let has_owner = receiver_cell.ownership.owns_com();
        let access_any_thread = receiver_cell.access_any_thread;
        let release_any_thread = receiver_cell.release_any_thread;
        let cached_identity = receiver_cell.identity_raw.load(Ordering::Acquire);
        let known_identity = (cached_identity != 0).then_some(cached_identity);
        let target_iid = iid.0;

        // Fast path: when this value was already verified to point to `target_iid`
        // (from a prior `cast()` or `_cached_activation_factory()`), clone its
        // `IUnknown` (+1 ref) off-GIL without a redundant `QueryInterface`.
        if target_iid != GUID::zeroed()
            && receiver_cell.known_iid == Some(target_iid)
            && com_context.is_none()
            && has_owner
            && matches!(
                &*value_arc,
                dynwinrt::WinRTValue::Object(object)
                    if !object.as_raw().is_null() && object.known_iid() == target_iid
            )
        {
            let cloned = detach_native(py, PinnedArcReceiver(value_arc), |receiver| {
                let dynwinrt::WinRTValue::Object(object) = &*receiver.0 else {
                    unreachable!("checked Object above");
                };
                object.clone()
            });
            let mut detached = DetachedValue::with_thread_policy(
                dynwinrt::WinRTValue::Object(cloned),
                access_any_thread,
                release_any_thread,
            )
            .with_identity_and_iid(known_identity, Some(target_iid));
            detached.weak_parent = weak_parent;
            return tracked_detached_value(py, detached);
        }

        match &*value_arc {
            dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => {}
            dynwinrt::WinRTValue::Async(_) => {}
            other => {
                let kind = value_kind(other);
                drop_pinned_receiver_off_gil(py, PinnedArcReceiver(value_arc));
                return Err(non_object_receiver_error("cast()", kind));
            }
        }
        let (mut value, com_context) = detach_native(
            py,
            (PinnedArcReceiver(value_arc), com_context),
            move |(receiver, com_context)| {
                if let Some(ref ctx) = com_context {
                    match &*receiver.0 {
                        dynwinrt::WinRTValue::Object(object) => {
                            ctx.ensure_tracked_idle_off_gil(object)?
                        }
                        dynwinrt::WinRTValue::Async(_) => ctx.ensure_tracked_idle_slot_off_gil()?,
                        _ => {}
                    }
                }
                let casted = (*receiver.0).cast(&target_iid)?;
                let mut detached = if has_owner {
                    let identity_raw = known_identity.or_else(|| {
                        casted
                            .as_object()
                            .and_then(|obj| obj.cast::<IUnknown>().ok())
                            .map(|unk| unk.as_raw() as usize)
                            .filter(|&addr| addr != 0)
                    });
                    DetachedValue::with_thread_policy(casted, access_any_thread, release_any_thread)
                        .with_identity_and_iid(identity_raw, Some(target_iid))
                } else {
                    DetachedValue::resolve_with_policy(casted, release_any_thread)?
                        .with_identity_and_iid(known_identity, Some(target_iid))
                };
                if detached.identity_raw.is_none()
                    && let dynwinrt::WinRTValue::Object(ref obj) = detached.value
                {
                    detached.identity_raw = obj
                        .cast::<IUnknown>()
                        .ok()
                        .map(|unk| unk.as_raw() as usize)
                        .filter(|&addr| addr != 0);
                }
                drop(receiver);
                Ok::<
                    (
                        DetachedValue,
                        Option<crate::com_borrowed::RetainedComContextSlot>,
                    ),
                    dynwinrt::Error,
                >((detached, com_context))
            },
        )
        .map_err(map_dynwinrt_error)?;
        if com_context.is_none()
            && cached_identity == 0
            && let Some(addr) = value.identity_raw
        {
            receiver_cell.identity_raw.store(addr, Ordering::Release);
        }
        value.weak_parent = weak_parent;
        match com_context {
            Some(ctx) => tracked_detached_value_with_com_context(py, value, ctx),
            None => tracked_detached_value(py, value),
        }
    }

    /// Query the aggregated base (`inner`) implementation of `iid`, bypassing
    /// local override vtables on a composed outer so `super()` calls reach the
    /// WinRT base class without recursion. Falls back to `cast(iid)` when not composed.
    fn cast_base(slf: &Bound<'_, Self>, iid: &WinGUID) -> PyResult<Py<DynWinRTValue>> {
        let py = slf.py();
        let receiver_cell = slf.get();
        let current = receiver_cell.probe_access_owner();
        let (value_arc, weak_parent, com_context) = {
            let state = receiver_cell.lock_state()?;
            receiver_cell.ensure_live_state(&state, current)?;
            let value_arc = state
                .value
                .as_ref()
                .map(Arc::clone)
                .ok_or_else(released_receiver_error)?;
            (
                value_arc,
                state.weak_parent.clone(),
                state.com_context.clone(),
            )
        };
        let has_owner = receiver_cell.ownership.owns_com();
        let access_any_thread = receiver_cell.access_any_thread;
        let release_any_thread = receiver_cell.release_any_thread;
        match &*value_arc {
            dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => {}
            dynwinrt::WinRTValue::Async(_) => {}
            other => {
                let kind = value_kind(other);
                drop_pinned_receiver_off_gil(py, PinnedArcReceiver(value_arc));
                return Err(non_object_receiver_error("cast_base()", kind));
            }
        }
        let iid = iid.0;
        let (mut value, com_context) = detach_native(
            py,
            (PinnedArcReceiver(value_arc), com_context),
            move |(receiver, com_context)| {
                if let Some(ref ctx) = com_context {
                    match &*receiver.0 {
                        dynwinrt::WinRTValue::Object(object) => {
                            ctx.ensure_tracked_idle_off_gil(object)?
                        }
                        dynwinrt::WinRTValue::Async(_) => ctx.ensure_tracked_idle_slot_off_gil()?,
                        _ => {}
                    }
                }
                let casted = receiver.query_base(&iid)?;
                // Do not copy outer `identity_raw` or `known_iid` onto an aggregated
                // inner base view; subsequent `cast(iid)` must still delegate QI to outer.
                let detached = if has_owner {
                    DetachedValue::with_thread_policy(casted, access_any_thread, release_any_thread)
                } else {
                    DetachedValue::resolve_with_policy(casted, release_any_thread)?
                };
                drop(receiver);
                Ok::<
                    (
                        DetachedValue,
                        Option<crate::com_borrowed::RetainedComContextSlot>,
                    ),
                    dynwinrt::Error,
                >((detached, com_context))
            },
        )
        .map_err(map_dynwinrt_error)?;
        value.weak_parent = weak_parent;
        match com_context {
            Some(ctx) => tracked_detached_value_with_com_context(py, value, ctx),
            None => tracked_detached_value(py, value),
        }
    }

    /// Invoke metadata-described Invoke on an IUnknown-rooted WinRT delegate.
    fn invoke_delegate(
        slf: &Bound<'_, Self>,
        iid: &WinGUID,
        signature: &DynWinRTMethodSig,
        args: Vec<Py<DynWinRTValue>>,
    ) -> PyResult<Vec<Py<DynWinRTValue>>> {
        crate::delegate_method::DynWinRTDelegateMethod::create(iid, signature)?.invoke(slf, args)
    }

    /// Call IActivationFactory::ActivateInstance (vtable[6]) to create a default instance.
    /// Use on the result of activation_factory() for classes with parameterless constructors.
    fn activate(slf: &Bound<'_, Self>) -> PyResult<Py<DynWinRTValue>> {
        let py = slf.py();
        let receiver = pin_com_receiver(slf, "activate()")?;
        let method = dynwinrt::MethodSignature::new(&*TABLE)
            .add_out(TABLE.object())
            .build(6);
        let value =
            DynWinRTMethodHandle::call_com_receiver(py, &receiver, "activate()", move |object| {
                let result = method
                    .call_dynamic(object.as_raw(), &[])
                    .map_err(dynwinrt::Error::WindowsError)?;
                result
                    .into_iter()
                    .next()
                    .map(DetachedValue::resolve)
                    .transpose()
            })?
            .ok_or_else(|| PyRuntimeError::new_err("activate: no result"))?;
        tracked_detached_value(py, value)
    }

    // -- Convenience call methods (match JS API) --

    /// Call a method with no args and one out param.
    fn call_0(
        slf: &Bound<'_, Self>,
        method_index: usize,
        return_type: &DynWinRTType,
    ) -> PyResult<Py<DynWinRTValue>> {
        let py = slf.py();
        let object = pin_object_receiver(slf, "call_0()")?;
        let method = dynwinrt::MethodSignature::new(&*TABLE)
            .add_out(return_type.0.clone())
            .build(method_index);
        let value = detach_native(py, &object, move |object| {
            let result = method
                .call_dynamic(object.as_raw(), &[])
                .map_err(dynwinrt::Error::WindowsError)?;
            DetachedValue::resolve(result.into_iter().next().expect("call_0 has one output"))
        })
        .map_err(map_dynwinrt_error)?;
        tracked_detached_value(py, value)
    }

    /// Call a method with one arg and one out param.
    fn call_1(
        slf: &Bound<'_, Self>,
        method_index: usize,
        return_type: &DynWinRTType,
        v1: &Bound<'_, DynWinRTValue>,
    ) -> PyResult<Py<DynWinRTValue>> {
        let py = slf.py();
        let object = pin_object_receiver(slf, "call_1()")?;
        let arg = v1
            .get()
            .snapshot_input("call_1()", InputSlot::Argument(0))?;
        let in_type = TABLE.handle_from_kind(arg.get_type_kind());
        let method = dynwinrt::MethodSignature::new(&*TABLE)
            .add_in(in_type)
            .add_out(return_type.0.clone())
            .build(method_index);
        let arg_slice = std::slice::from_ref(&arg);
        let value = detach_native(py, &object, move |object| {
            let result = method
                .call_dynamic(object.as_raw(), arg_slice)
                .map_err(dynwinrt::Error::WindowsError)?;
            DetachedValue::resolve(result.into_iter().next().expect("call_1 has one output"))
        })
        .map_err(map_dynwinrt_error)?;
        tracked_detached_value(py, value)
    }

    /// General-purpose method call with explicit types and args.
    fn call(
        slf: &Bound<'_, Self>,
        method_index: usize,
        return_type: &DynWinRTType,
        in_types: Vec<DynWinRTType>,
        args: Vec<Py<DynWinRTValue>>,
    ) -> PyResult<Py<DynWinRTValue>> {
        let py = slf.py();
        let mut method = dynwinrt::MethodSignature::new(&*TABLE);
        for t in &in_types {
            method = method.add_in(t.0.clone());
        }
        method = method.add_out(return_type.0.clone());

        let object = pin_object_receiver(slf, "call()")?;
        let winrt_args = native_arguments(py, "call()", args)?;
        let winrt_args_slice = winrt_args.as_slice();

        let mut iface =
            dynwinrt::InterfaceSignature::define_from_iinspectable("", Default::default(), &*TABLE);
        let target_index = method_index;
        for _ in 6..target_index {
            iface.add_method(dynwinrt::MethodSignature::new(&*TABLE));
        }
        iface.add_method(method);

        let target_method = &iface.methods[target_index];
        let value = detach_native(py, &object, move |object| {
            let result = target_method
                .call_dynamic(object.as_raw(), winrt_args_slice)
                .map_err(dynwinrt::Error::WindowsError)?;
            match result.into_iter().next() {
                Some(value) => DetachedValue::resolve(value),
                None => Ok(DetachedValue::scalar(dynwinrt::WinRTValue::I32(0))),
            }
        })
        .map_err(map_dynwinrt_error)?;
        tracked_detached_value(py, value)
    }

    // -- Array / Struct extraction --

    fn is_array(&self) -> bool {
        self.snapshot_value_arc_infallible()
            .is_some_and(|value| value.as_array().is_some())
    }

    fn as_array(slf: &Bound<'_, Self>) -> PyResult<Py<DynWinRTArray>> {
        let py = slf.py();
        let value_arc = slf.get().snapshot_live_arc()?;
        let data = match &*value_arc {
            dynwinrt::WinRTValue::Array(data) => data.clone(),
            _ => return Err(PyRuntimeError::new_err("Value is not an Array")),
        };
        tracked_native_array(py, data)
    }

    fn is_struct(&self) -> bool {
        self.snapshot_value_arc_infallible()
            .is_some_and(|value| value.as_struct().is_some())
    }

    #[pyo3(signature = (expected_type=None))]
    fn to_struct_fields<'py>(
        &self,
        py: Python<'py>,
        expected_type: Option<&DynWinRTType>,
    ) -> PyResult<Bound<'py, PyTuple>> {
        let value = self.snapshot_live_arc()?;
        let result = match &*value {
            dynwinrt::WinRTValue::Struct(data) => struct_fields::unpack(py, data, expected_type),
            _ => Err(PyRuntimeError::new_err("Value is not a Struct")),
        };
        drop_pinned_receiver_off_gil(py, PinnedArcReceiver(value));
        result
    }

    fn as_struct(slf: &Bound<'_, Self>) -> PyResult<Py<DynWinRTStruct>> {
        let py = slf.py();
        let value_arc = slf.get().snapshot_live_arc()?;
        let data = match &*value_arc {
            dynwinrt::WinRTValue::Struct(data) => data.clone(),
            _ => return Err(PyRuntimeError::new_err("Value is not a Struct")),
        };
        tracked_native_struct(py, data)
    }
}

// ======================================================================
// DynWinRTArray — array container with blittable fast paths
// ======================================================================

struct DynWinRTArrayState {
    data: Option<Arc<dynwinrt::ArrayData>>,
    live: Option<LiveGuard>,
}

#[pyclass(frozen, weakref)]
pub struct DynWinRTArray {
    state: Mutex<DynWinRTArrayState>,
    ownership: NativeOwnership,
    release_any_thread: bool,
    buffer_exports: OnceLock<Arc<AtomicUsize>>,
}

// Interior Mutex serializes state access cleanly across free-threaded Python
// threads; off-thread COM reads still require every contained reference to have
// passed IAgileObject QI. Native payloads are held in an Arc so COM AddRef/Release
// never execute while the Mutex is held.
unsafe impl Send for DynWinRTArray {}
unsafe impl Sync for DynWinRTArray {}

impl Drop for DynWinRTArray {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        if state
            .data
            .as_ref()
            .is_some_and(|data| data.contains_com_references())
            && must_quarantine_ownership(self.ownership, self.release_any_thread)
        {
            std::mem::forget(state.data.take());
            log_unsafe_native_owner_drop();
        }
    }
}

impl DynWinRTArray {
    fn new(data: Option<dynwinrt::ArrayData>, owner: Option<NativeOwner>, agile: bool) -> Self {
        Self::new_with_ownership(
            data,
            NativeOwnership::from_option_and_agility(owner, agile),
            agile,
        )
    }

    fn new_with_ownership(
        data: Option<dynwinrt::ArrayData>,
        ownership: NativeOwnership,
        agile: bool,
    ) -> Self {
        Self {
            state: Mutex::new(DynWinRTArrayState {
                live: data
                    .as_ref()
                    .map(|_| LiveGuard::new(&diagnostics::WINRT_ARRAYS)),
                data: data.map(Arc::new),
            }),
            ownership,
            release_any_thread: agile,
            buffer_exports: OnceLock::new(),
        }
    }

    fn lock_state(&self) -> PyResult<std::sync::MutexGuard<'_, DynWinRTArrayState>> {
        self.state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynWinRTArray state is poisoned"))
    }

    fn probe_owner(&self) -> Option<NativeOwner> {
        match self.ownership {
            NativeOwnership::ThreadBound(_) if !self.release_any_thread => {
                Some(NativeOwner::current())
            }
            _ => None,
        }
    }

    fn snapshot_data(&self) -> PyResult<Arc<dynwinrt::ArrayData>> {
        let current = self.probe_owner();
        let state = self.lock_state()?;
        ensure_native_access_thread_for(
            self.ownership.thread_owner(),
            self.release_any_thread,
            "DynWinRTArray",
            current,
        )?;
        state
            .data
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(|| released_native_container_error("DynWinRTArray"))
    }

    pub(crate) fn reserve_buffer_export(
        &self,
    ) -> PyResult<(Arc<dynwinrt::ArrayData>, Arc<AtomicUsize>)> {
        let current = self.probe_owner();
        let state = self.lock_state()?;
        ensure_native_access_thread_for(
            self.ownership.thread_owner(),
            self.release_any_thread,
            "DynWinRTArray",
            current,
        )?;
        let data = state
            .data
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(|| released_native_container_error("DynWinRTArray"))?;
        let exports = self.increment_buffer_exports();
        Ok((data, exports))
    }

    pub(crate) fn with_data<T>(
        &self,
        f: impl FnOnce(&dynwinrt::ArrayData) -> PyResult<T>,
    ) -> PyResult<T> {
        let data = self.snapshot_data()?;
        f(&data)
    }

    fn active_buffer_exports(&self) -> usize {
        self.buffer_exports
            .get()
            .map_or(0, |counter| counter.load(Ordering::Acquire))
    }

    pub(crate) fn increment_buffer_exports(&self) -> Arc<AtomicUsize> {
        let counter = self
            .buffer_exports
            .get_or_init(|| Arc::new(AtomicUsize::new(0)));
        counter.fetch_add(1, Ordering::AcqRel);
        Arc::clone(counter)
    }

    pub(crate) fn ensure_no_active_buffer_exports(&self) -> PyResult<()> {
        let count = self.active_buffer_exports();
        if count > 0 {
            return Err(crate::errors::buffer_in_use(format!(
                "cannot release a DynWinRTArray while {count} exported memoryview(s) are still active; release all memoryviews and retry"
            )));
        }
        Ok(())
    }

    pub(crate) fn release_fast(&self) -> PyResult<()> {
        self.release()
    }

    fn scalar_array(typ: dynwinrt::TypeHandle, values: &[dynwinrt::WinRTValue]) -> Self {
        Self::new(
            Some(dynwinrt::ArrayData::from_values(typ, values)),
            None,
            false,
        )
    }

    fn from_elements(
        py: Python<'_>,
        operation: &str,
        values: Vec<Py<DynWinRTValue>>,
        element_type: &DynWinRTType,
    ) -> PyResult<Py<DynWinRTArray>> {
        let values = native_inputs(py, operation, values, InputSlot::Element)?;
        let element_type = element_type.0.clone();
        let (array, owns_com, agile) = detach_native(py, values.as_slice(), move |values| {
            let array = dynwinrt::ArrayData::try_from_values(element_type, values)
                .map_err(dynwinrt::Error::WindowsError)?;
            let owns_com = array.contains_com_references();
            if owns_com {
                dynwinrt::ensure_winrt_apartment()?;
            }
            let agile = owns_com && native_array_is_agile_core(&array)?;
            Ok::<_, dynwinrt::Error>((array, owns_com, agile))
        })
        .map_err(map_dynwinrt_error)?;
        tracked_detached_array(py, array, owns_com, agile)
    }
}

#[pymethods]
impl DynWinRTArray {
    fn __len__(&self) -> PyResult<usize> {
        self.with_data(|data| Ok(data.len()))
    }

    /// Per-element access.
    fn get(slf: &Bound<'_, Self>, index: i64) -> PyResult<Py<DynWinRTValue>> {
        let py = slf.py();
        let index = checked_index(index)?;
        let value = slf
            .get()
            .with_data(|data| data.try_get(index).map_err(map_dynwinrt_error))?;
        let detached = resolve_detached_value(py, value)?;
        tracked_detached_value(py, detached)
    }

    /// Convert all elements to a list of DynWinRTValue.
    fn to_values(slf: &Bound<'_, Self>) -> PyResult<Vec<Py<DynWinRTValue>>> {
        let py = slf.py();
        let values: Vec<dynwinrt::WinRTValue> = slf
            .get()
            .with_data(|data| Ok((0..data.len()).map(|i| data.get(i)).collect()))?;
        if !values
            .iter()
            .any(dynwinrt::WinRTValue::contains_com_references)
        {
            return values
                .into_iter()
                .map(|value| tracked_detached_value(py, DetachedValue::scalar(value)))
                .collect();
        }
        let agilities = detach_native(py, values.as_slice(), |values| {
            values
                .iter()
                .map(|value| {
                    if value.contains_com_references() {
                        native_value_is_agile_core(value)
                    } else {
                        Ok(true)
                    }
                })
                .collect::<dynwinrt::Result<Vec<bool>>>()
        })
        .map_err(map_dynwinrt_error)?;
        values
            .into_iter()
            .zip(agilities)
            .map(|(value, agile)| {
                tracked_detached_value(py, DetachedValue::with_known_agility(value, agile))
            })
            .collect()
    }

    // -- Typed list extraction (fast contiguous paths for Raw & CoTaskMem arrays) --

    fn to_i8_list(&self) -> PyResult<Vec<i32>> {
        self.with_data(|data| {
            if data.element_type.kind() == dynwinrt::TypeKind::I8
                && let Some(slice) = unsafe { data.try_as_typed_slice::<i8>() }
            {
                return Ok(slice.iter().map(|&v| i32::from(v)).collect());
            }
            Ok((0..data.len())
                .map(|i| data.get(i).as_i32().unwrap_or(0))
                .collect())
        })
    }
    fn to_u8_list<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        self.to_bytes(py)
    }
    fn to_i16_list(&self) -> PyResult<Vec<i32>> {
        self.with_data(|data| {
            if data.element_type.kind() == dynwinrt::TypeKind::I16
                && let Some(slice) = unsafe { data.try_as_typed_slice::<i16>() }
            {
                return Ok(slice.iter().map(|&v| i32::from(v)).collect());
            }
            Ok((0..data.len())
                .map(|i| data.get(i).as_i32().unwrap_or(0))
                .collect())
        })
    }
    fn to_u16_list(&self) -> PyResult<Vec<u32>> {
        self.with_data(|data| {
            if matches!(
                data.element_type.kind(),
                dynwinrt::TypeKind::U16 | dynwinrt::TypeKind::Char16
            ) && let Some(slice) = unsafe { data.try_as_typed_slice::<u16>() }
            {
                return Ok(slice.iter().map(|&v| u32::from(v)).collect());
            }
            Ok((0..data.len())
                .map(|i| data.get(i).as_i32().unwrap_or(0) as u32)
                .collect())
        })
    }
    fn to_i32_list(&self) -> PyResult<Vec<i32>> {
        self.with_data(|data| {
            if matches!(
                data.element_type.underlying_kind(),
                dynwinrt::TypeKind::I32 | dynwinrt::TypeKind::HResult
            ) && let Some(slice) = unsafe { data.try_as_typed_slice::<i32>() }
            {
                return Ok(slice.to_vec());
            }
            (0..data.len())
                .map(|i| data.get_i32(i).map_err(map_dynwinrt_error))
                .collect()
        })
    }
    fn to_u32_list(&self) -> PyResult<Vec<u32>> {
        self.with_data(|data| {
            if data.element_type.underlying_kind() == dynwinrt::TypeKind::U32
                && let Some(slice) = unsafe { data.try_as_typed_slice::<u32>() }
            {
                return Ok(slice.to_vec());
            }
            (0..data.len())
                .map(|i| data.get_u32(i).map_err(map_dynwinrt_error))
                .collect()
        })
    }
    fn to_f32_list(&self) -> PyResult<Vec<f32>> {
        self.with_data(|data| {
            if data.element_type.kind() == dynwinrt::TypeKind::F32
                && let Some(slice) = unsafe { data.try_as_typed_slice::<f32>() }
            {
                return Ok(slice.to_vec());
            }
            Ok((0..data.len())
                .map(|i| match data.get(i) {
                    dynwinrt::WinRTValue::F32(v) => v,
                    dynwinrt::WinRTValue::F64(v) => v as f32,
                    other => other.as_i32().unwrap_or(0) as f32,
                })
                .collect())
        })
    }
    fn to_f64_list(&self) -> PyResult<Vec<f64>> {
        self.with_data(|data| {
            if data.element_type.kind() == dynwinrt::TypeKind::F64
                && let Some(slice) = unsafe { data.try_as_typed_slice::<f64>() }
            {
                return Ok(slice.to_vec());
            }
            Ok((0..data.len())
                .map(|i| match data.get(i) {
                    dynwinrt::WinRTValue::F64(v) => v,
                    dynwinrt::WinRTValue::F32(v) => v as f64,
                    other => other.as_i32().unwrap_or(0) as f64,
                })
                .collect())
        })
    }
    fn to_i64_list(&self) -> PyResult<Vec<i64>> {
        self.with_data(|data| {
            if data.element_type.kind() == dynwinrt::TypeKind::I64
                && let Some(slice) = unsafe { data.try_as_typed_slice::<i64>() }
            {
                return Ok(slice.to_vec());
            }
            Ok((0..data.len())
                .map(|i| match data.get(i) {
                    dynwinrt::WinRTValue::I64(v) => v,
                    other => other.as_i32().unwrap_or(0) as i64,
                })
                .collect())
        })
    }
    fn to_u64_list(&self) -> PyResult<Vec<u64>> {
        self.with_data(|data| {
            if data.element_type.kind() == dynwinrt::TypeKind::U64
                && let Some(slice) = unsafe { data.try_as_typed_slice::<u64>() }
            {
                return Ok(slice.to_vec());
            }
            Ok((0..data.len())
                .map(|i| match data.get(i) {
                    dynwinrt::WinRTValue::U64(v) => v,
                    other => other.as_i32().unwrap_or(0) as u64,
                })
                .collect())
        })
    }
    fn to_string_list<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        self.with_data(|data| {
            let mut items = Vec::with_capacity(data.len());
            for i in 0..data.len() {
                let s = match data.get(i) {
                    dynwinrt::WinRTValue::HString(s) => {
                        wide_to_py_str_preserving_surrogates(py, &s)?
                    }
                    other => PyString::new(py, &format!("{:?}", other)),
                };
                items.push(s);
            }
            PyList::new(py, items)
        })
    }

    // -- Construction from Python lists (contiguous aligned storage) --

    #[staticmethod]
    fn from_i8_values(values: Vec<i32>) -> PyResult<DynWinRTArray> {
        let raw: Vec<i8> = values
            .into_iter()
            .map(|value| checked_i8(value, "from_i8_values"))
            .collect::<PyResult<_>>()?;
        let data = dynwinrt::ArrayData::from_i8_slice(TABLE.i8_type(), &raw)
            .map_err(map_dynwinrt_error)?;
        Ok(Self::new(Some(data), None, false))
    }
    #[staticmethod]
    fn from_u8_values(values: Vec<u8>) -> PyResult<DynWinRTArray> {
        let data = dynwinrt::ArrayData::from_u8_slice(TABLE.u8_type(), &values)
            .map_err(map_dynwinrt_error)?;
        Ok(Self::new(Some(data), None, false))
    }
    #[staticmethod]
    fn from_i16_values(values: Vec<i32>) -> PyResult<DynWinRTArray> {
        let raw: Vec<i16> = values
            .into_iter()
            .map(|value| checked_i16(value, "from_i16_values"))
            .collect::<PyResult<_>>()?;
        let data = dynwinrt::ArrayData::from_i16_slice(TABLE.i16_type(), &raw)
            .map_err(map_dynwinrt_error)?;
        Ok(Self::new(Some(data), None, false))
    }
    #[staticmethod]
    fn from_u16_values(values: Vec<u32>) -> PyResult<DynWinRTArray> {
        let raw: Vec<u16> = values
            .into_iter()
            .map(|value| checked_u16(value, "from_u16_values"))
            .collect::<PyResult<_>>()?;
        let data = dynwinrt::ArrayData::from_u16_slice(TABLE.u16_type(), &raw)
            .map_err(map_dynwinrt_error)?;
        Ok(Self::new(Some(data), None, false))
    }
    #[staticmethod]
    fn from_i32_values(values: Vec<i32>) -> PyResult<DynWinRTArray> {
        let data = dynwinrt::ArrayData::from_i32_slice(TABLE.i32_type(), &values)
            .map_err(map_dynwinrt_error)?;
        Ok(Self::new(Some(data), None, false))
    }
    #[staticmethod]
    fn from_u32_values(values: Vec<u32>) -> PyResult<DynWinRTArray> {
        let data = dynwinrt::ArrayData::from_u32_slice(TABLE.u32_type(), &values)
            .map_err(map_dynwinrt_error)?;
        Ok(Self::new(Some(data), None, false))
    }
    #[staticmethod]
    fn from_f32_values(values: Vec<f32>) -> PyResult<DynWinRTArray> {
        let data = dynwinrt::ArrayData::from_f32_slice(TABLE.f32_type(), &values)
            .map_err(map_dynwinrt_error)?;
        Ok(Self::new(Some(data), None, false))
    }
    #[staticmethod]
    fn from_f64_values(values: Vec<f64>) -> PyResult<DynWinRTArray> {
        let data = dynwinrt::ArrayData::from_f64_slice(TABLE.f64_type(), &values)
            .map_err(map_dynwinrt_error)?;
        Ok(Self::new(Some(data), None, false))
    }
    #[staticmethod]
    fn from_i64_values(values: Vec<i64>) -> PyResult<DynWinRTArray> {
        let data = dynwinrt::ArrayData::from_i64_slice(TABLE.i64_type(), &values)
            .map_err(map_dynwinrt_error)?;
        Ok(Self::new(Some(data), None, false))
    }
    #[staticmethod]
    fn from_u64_values(values: Vec<u64>) -> PyResult<DynWinRTArray> {
        let data = dynwinrt::ArrayData::from_u64_slice(TABLE.u64_type(), &values)
            .map_err(map_dynwinrt_error)?;
        Ok(Self::new(Some(data), None, false))
    }
    #[staticmethod]
    fn from_string_values(values: Vec<Bound<'_, PyString>>) -> PyResult<DynWinRTArray> {
        let mut wvals: Vec<dynwinrt::WinRTValue> = Vec::with_capacity(values.len());
        for s in &values {
            wvals.push(dynwinrt::WinRTValue::HString(py_str_to_hstring(s)?));
        }
        Ok(Self::scalar_array(
            TABLE.make(dynwinrt::TypeKind::HString),
            &wvals,
        ))
    }

    #[staticmethod]
    fn from_values(
        py: Python<'_>,
        values: Vec<Py<DynWinRTValue>>,
        element_type: &DynWinRTType,
    ) -> PyResult<Py<DynWinRTArray>> {
        Self::from_elements(py, "DynWinRTArray.from_values()", values, element_type)
    }

    /// Build a DynWinRTArray of WinRT object/interface elements.
    ///
    /// Use for `T[]` ABI in-parameters where `T` is a runtime class or
    /// interface — for example, `ModelCatalog(ModelCatalogSource[] sources)`.
    /// Items are passed as DynWinRTValue handles (typically Object-wrapped),
    /// and the element type drives ABI size and IID computation.
    #[staticmethod]
    fn from_object_values(
        py: Python<'_>,
        values: Vec<Py<DynWinRTValue>>,
        element_type: &DynWinRTType,
    ) -> PyResult<Py<DynWinRTArray>> {
        Self::from_elements(
            py,
            "DynWinRTArray.from_object_values()",
            values,
            element_type,
        )
    }

    /// Return the u8 array data as a Python `bytes` object. Fast-paths contiguous
    /// `Raw` and `CoTaskMem` storage and falls back safely for `Values` arrays.
    fn to_bytes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        self.with_data(|data| {
            if data.element_type.kind() == dynwinrt::TypeKind::U8
                && let Some(slice) = unsafe { data.try_as_typed_slice::<u8>() }
            {
                return Ok(PyBytes::new(py, slice));
            }
            let len = data.len();
            let mut buf: Vec<u8> = Vec::with_capacity(len);
            for i in 0..len {
                buf.push(match data.get(i) {
                    dynwinrt::WinRTValue::U8(v) => v,
                    other => other.as_i32().unwrap_or(0) as u8,
                });
            }
            Ok(PyBytes::new(py, &buf))
        })
    }

    /// Build a u8 DynWinRTArray from Python `bytes` (zero-copy immutable backing),
    /// `bytearray`, or a 1-byte buffer such as `memoryview`.
    #[staticmethod]
    fn from_bytes(data: &Bound<'_, PyAny>) -> PyResult<DynWinRTArray> {
        Ok(Self::new(
            Some(u8_array_from_bytes_like(data)?),
            None,
            false,
        ))
    }

    /// Build a strictly-blittable DynWinRTArray from a contiguous 1D Python
    /// buffer (`bytes`, `bytearray`, `memoryview`, `array.array`, `ctypes`,
    /// NumPy `ndarray`, or another `DynWinRTArray`) via single-`memcpy`
    /// ingestion with strict format/size/contiguity validation and `bool`
    /// normalization (`0`/`1`).
    #[staticmethod]
    fn from_buffer(
        py: Python<'_>,
        obj: &Bound<'_, PyAny>,
        element_type: &DynWinRTType,
    ) -> PyResult<DynWinRTArray> {
        let data = crate::array_buffer::array_from_buffer(py, obj, &element_type.0)?;
        Ok(Self::new(Some(data), None, false))
    }

    unsafe fn __getbuffer__(
        slf: Bound<'_, Self>,
        view: *mut pyo3::ffi::Py_buffer,
        flags: std::ffi::c_int,
    ) -> PyResult<()> {
        unsafe { crate::array_buffer::export_array_to_py_buffer(&slf, view, flags) }
    }

    unsafe fn __releasebuffer__(&self, view: *mut pyo3::ffi::Py_buffer) {
        unsafe { crate::array_buffer::release_exported_array_buffer(view) };
    }

    /// Wrap as DynWinRTValue::Array for passing to call().
    fn to_value(slf: &Bound<'_, Self>) -> PyResult<Py<DynWinRTValue>> {
        let py = slf.py();
        let data = slf.get().with_data(|data| Ok(data.clone()))?;
        let detached = resolve_detached_value(py, dynwinrt::WinRTValue::Array(data))?;
        tracked_detached_value(py, detached)
    }

    fn is_released(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .data
            .is_none()
    }

    fn _check_apartment_release(&self) -> PyResult<()> {
        self.ensure_no_active_buffer_exports()
    }

    fn _check_scope_release(&self) -> PyResult<()> {
        self.ensure_no_active_buffer_exports()
    }

    fn release(&self) -> PyResult<()> {
        let current = self.probe_owner();
        let old = {
            let mut state = self.lock_state()?;
            ensure_native_owner_thread_for(
                self.ownership.thread_owner(),
                self.release_any_thread,
                "DynWinRTArray",
                current,
            )?;
            self.ensure_no_active_buffer_exports()?;
            state.live = None;
            state.data.take()
        };
        drop(old);
        Ok(())
    }

    fn __repr__(&self) -> String {
        match &self
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .data
        {
            Some(data) => format!("DynWinRTArray(len={})", data.len()),
            None => "DynWinRTArray(released)".to_string(),
        }
    }
}

// ======================================================================
// DynWinRTStruct — typed field access by index
// ======================================================================

const STRUCT_MUTATION_IN_PROGRESS_ERR: &str = "DynWinRTStruct cannot be accessed, mutated, or released while another field mutation is in progress";

struct StructMutationGuard {
    state: Arc<Mutex<DynWinRTStructState>>,
    armed: bool,
}

impl StructMutationGuard {
    fn disarm(&mut self, state: &mut DynWinRTStructState) {
        if self.armed {
            state.mutation_in_progress = false;
            self.armed = false;
        }
    }
}

impl Drop for StructMutationGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.mutation_in_progress = false;
        }
    }
}

struct DynWinRTStructState {
    data: Option<Arc<dynwinrt::ValueTypeData>>,
    live: Option<LiveGuard>,
    release_any_thread: bool,
    mutation_in_progress: bool,
}

#[pyclass(frozen, weakref)]
pub struct DynWinRTStruct {
    state: Arc<Mutex<DynWinRTStructState>>,
    owner: Option<NativeOwner>,
}

// Interior Mutex serializes state access and the mutation_in_progress lease
// atomically across free-threaded Python threads; non-agile COM field access
// stays on its creating thread and a foreign Drop quarantines such fields
// without Release. Native payloads are held in an Arc so COM AddRef/Release
// never execute while the Mutex is held.
unsafe impl Send for DynWinRTStruct {}
unsafe impl Sync for DynWinRTStruct {}

impl Drop for DynWinRTStruct {
    fn drop(&mut self) {
        let (data, release_any_thread) = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            (state.data.take(), state.release_any_thread)
        };
        if data
            .as_ref()
            .is_some_and(|data| data.type_handle().contains_com_references())
            && must_quarantine_owner(self.owner, release_any_thread)
        {
            std::mem::forget(data);
            log_unsafe_native_owner_drop();
        }
    }
}

impl DynWinRTStruct {
    fn new(data: Option<dynwinrt::ValueTypeData>, owner: Option<NativeOwner>, agile: bool) -> Self {
        Self {
            state: Arc::new(Mutex::new(DynWinRTStructState {
                live: data
                    .as_ref()
                    .map(|_| LiveGuard::new(&diagnostics::WINRT_STRUCTS)),
                data: data.map(Arc::new),
                release_any_thread: agile,
                mutation_in_progress: false,
            })),
            owner,
        }
    }

    fn lock_state(&self) -> PyResult<std::sync::MutexGuard<'_, DynWinRTStructState>> {
        self.state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynWinRTStruct state is poisoned"))
    }

    fn probe_owner(&self) -> Option<NativeOwner> {
        self.owner.map(|_| NativeOwner::current())
    }

    fn ensure_not_mutating_state(state: &DynWinRTStructState) -> PyResult<()> {
        if state.mutation_in_progress {
            return Err(PyRuntimeError::new_err(STRUCT_MUTATION_IN_PROGRESS_ERR));
        }
        Ok(())
    }

    fn acquire_mutation_guard_locked(
        &self,
        state: &mut DynWinRTStructState,
    ) -> PyResult<StructMutationGuard> {
        Self::ensure_not_mutating_state(state)?;
        state.mutation_in_progress = true;
        Ok(StructMutationGuard {
            state: Arc::clone(&self.state),
            armed: true,
        })
    }

    fn snapshot_data(&self) -> PyResult<Arc<dynwinrt::ValueTypeData>> {
        let current = self.probe_owner();
        let state = self.lock_state()?;
        Self::ensure_not_mutating_state(&state)?;
        ensure_native_access_thread_for(
            self.owner,
            state.release_any_thread,
            "DynWinRTStruct",
            current,
        )?;
        state
            .data
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(|| released_native_container_error("DynWinRTStruct"))
    }

    fn with_data<T>(&self, f: impl FnOnce(&dynwinrt::ValueTypeData) -> PyResult<T>) -> PyResult<T> {
        let data = self.snapshot_data()?;
        f(&data)
    }

    // A detached operation can race release() on an agile source, leaving
    // this snapshot responsible for the final Release of every COM field.
    fn with_pinned_data<T>(
        &self,
        py: Python<'_>,
        f: impl FnOnce(&dynwinrt::ValueTypeData) -> PyResult<T>,
    ) -> PyResult<T> {
        let data = self.snapshot_data()?;
        let result = f(&data);
        if data.type_handle().contains_com_references() {
            detach_native(py, data, drop);
        }
        result
    }

    fn with_data_mut<T>(
        &self,
        f: impl FnOnce(&mut dynwinrt::ValueTypeData) -> PyResult<T>,
    ) -> PyResult<T> {
        let current = self.probe_owner();
        let contended = {
            let mut state = self.lock_state()?;
            Self::ensure_not_mutating_state(&state)?;
            ensure_native_access_thread_for(
                self.owner,
                state.release_any_thread,
                "DynWinRTStruct",
                current,
            )?;
            let arc = state
                .data
                .as_mut()
                .ok_or_else(|| released_native_container_error("DynWinRTStruct"))?;
            if let Some(data) = Arc::get_mut(arc) {
                return f(data);
            }
            if !arc.type_handle().contains_com_references() {
                // Non-COM struct: cloning only copies raw bytes/HSTRINGs (zero COM calls),
                // so COW under the Mutex stays fully serialized with concurrent readers/release.
                let mut working = (**arc).clone();
                let output = f(&mut working)?;
                *arc = Arc::new(working);
                return Ok(output);
            }
            // COM-bearing struct with a concurrent reader holding an Arc snapshot: clone and
            // mutate outside the lock so COM AddRef/Release never run while holding the Mutex.
            let arc_clone = Arc::clone(arc);
            let guard = self.acquire_mutation_guard_locked(&mut state)?;
            (arc_clone, guard)
        };
        let (arc, mut guard) = contended;
        let mut working = (*arc).clone();
        drop(arc);
        let output = f(&mut working)?;
        let old = {
            let mut state = self.lock_state()?;
            guard.disarm(&mut state);
            if state.data.is_none() {
                return Err(released_native_container_error("DynWinRTStruct"));
            }
            state.data.replace(Arc::new(working))
        };
        drop(old);
        Ok(output)
    }

    fn apply_field_mutation_result_state(
        state: &mut DynWinRTStructState,
        py: Python<'_>,
        mutation: PyResult<()>,
        agility: PyResult<bool>,
    ) -> PyResult<()> {
        // Derive foreign-thread eligibility from the payload even if a setter failed.
        state.release_any_thread = match &agility {
            Ok(agile) => *agile,
            Err(_) => false,
        };
        match (mutation, agility) {
            (Ok(()), Ok(_)) => Ok(()),
            (Err(error), Ok(_)) | (Ok(()), Err(error)) => Err(error),
            (Err(error), Err(agility_error)) => {
                error.set_cause(py, Some(agility_error));
                Err(error)
            }
        }
    }

    pub(crate) fn release_fast(&self) -> PyResult<()> {
        self.release()
    }

    #[cfg(test)]
    fn is_agile_flag(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .release_any_thread
    }

    #[cfg(test)]
    fn is_mutating_flag(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .mutation_in_progress
    }

    #[cfg(test)]
    fn complete_field_mutation(&self, py: Python<'_>, mutation: PyResult<()>) -> PyResult<()> {
        let data = self.lock_state()?.data.as_ref().map(Arc::clone);
        let agility = match data.as_deref() {
            Some(data) => {
                detach_native(py, data, native_struct_is_agile_core).map_err(map_dynwinrt_error)
            }
            None => Err(released_native_container_error("DynWinRTStruct")),
        };
        let mut state = self.lock_state()?;
        Self::apply_field_mutation_result_state(&mut state, py, mutation, agility)
    }
}

#[pymethods]
impl DynWinRTStruct {
    #[staticmethod]
    fn from_fields(typ: &DynWinRTType, fields: &Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        tracked_native_struct(fields.py(), struct_fields::pack(&typ.0, fields)?)
    }

    #[pyo3(signature = (expected_type=None))]
    fn to_fields<'py>(
        &self,
        py: Python<'py>,
        expected_type: Option<&DynWinRTType>,
    ) -> PyResult<Bound<'py, PyTuple>> {
        self.with_pinned_data(py, |data| struct_fields::unpack(py, data, expected_type))
    }

    /// Create a zero-initialized struct of the given type.
    #[staticmethod]
    fn create(py: Python<'_>, typ: &DynWinRTType) -> PyResult<Py<DynWinRTStruct>> {
        let data = typ.0.default_value();
        if data.type_handle().contains_com_references() {
            detach_native(py, (), |_| dynwinrt::ensure_winrt_apartment())
                .map_err(map_dynwinrt_error)?;
        }
        tracked_native_struct(py, data)
    }

    // -- Blittable field access (get/set pairs) --

    fn get_i8(&self, index: i64) -> PyResult<i32> {
        self.with_data(|data| {
            get_typed_field(data, index, dynwinrt::TypeKind::I8, &[], |value: i8| {
                value as i32
            })
        })
    }
    fn set_i8(&self, index: i64, value: i32) -> PyResult<()> {
        let checked = checked_i8(value, "set_i8")?;
        self.with_data_mut(|data| {
            set_typed_field(data, index, checked, dynwinrt::TypeKind::I8, &[])
        })
    }

    fn get_u8(&self, index: i64) -> PyResult<u32> {
        self.with_data(|data| {
            get_typed_field(data, index, dynwinrt::TypeKind::U8, &[], |value: u8| {
                value as u32
            })
        })
    }
    fn set_u8(&self, index: i64, value: u32) -> PyResult<()> {
        let checked = checked_u8(value, "set_u8")?;
        self.with_data_mut(|data| {
            set_typed_field(data, index, checked, dynwinrt::TypeKind::U8, &[])
        })
    }

    fn get_i16(&self, index: i64) -> PyResult<i32> {
        self.with_data(|data| {
            get_typed_field(data, index, dynwinrt::TypeKind::I16, &[], |value: i16| {
                value as i32
            })
        })
    }
    fn set_i16(&self, index: i64, value: i32) -> PyResult<()> {
        let checked = checked_i16(value, "set_i16")?;
        self.with_data_mut(|data| {
            set_typed_field(data, index, checked, dynwinrt::TypeKind::I16, &[])
        })
    }

    fn get_u16(&self, index: i64) -> PyResult<u32> {
        self.with_data(|data| {
            get_typed_field(
                data,
                index,
                dynwinrt::TypeKind::U16,
                &[dynwinrt::TypeKind::Char16],
                |value: u16| value as u32,
            )
        })
    }
    fn set_u16(&self, index: i64, value: u32) -> PyResult<()> {
        let checked = checked_u16(value, "set_u16")?;
        self.with_data_mut(|data| {
            set_typed_field(
                data,
                index,
                checked,
                dynwinrt::TypeKind::U16,
                &[dynwinrt::TypeKind::Char16],
            )
        })
    }

    fn get_i32(&self, index: i64) -> PyResult<i32> {
        self.with_data(|data| {
            get_typed_field(data, index, dynwinrt::TypeKind::I32, &[], |value: i32| {
                value
            })
        })
    }
    fn set_i32(&self, index: i64, value: i32) -> PyResult<()> {
        self.with_data_mut(|data| set_typed_field(data, index, value, dynwinrt::TypeKind::I32, &[]))
    }

    fn get_u32(&self, index: i64) -> PyResult<u32> {
        self.with_data(|data| {
            get_typed_field(data, index, dynwinrt::TypeKind::U32, &[], |value: u32| {
                value
            })
        })
    }
    fn set_u32(&self, index: i64, value: u32) -> PyResult<()> {
        self.with_data_mut(|data| set_typed_field(data, index, value, dynwinrt::TypeKind::U32, &[]))
    }

    fn get_f32(&self, index: i64) -> PyResult<f64> {
        self.with_data(|data| {
            get_typed_field(data, index, dynwinrt::TypeKind::F32, &[], |value: f32| {
                value as f64
            })
        })
    }
    fn set_f32(&self, index: i64, value: f64) -> PyResult<()> {
        self.with_data_mut(|data| {
            set_typed_field(data, index, value as f32, dynwinrt::TypeKind::F32, &[])
        })
    }

    fn get_f64(&self, index: i64) -> PyResult<f64> {
        self.with_data(|data| {
            get_typed_field(data, index, dynwinrt::TypeKind::F64, &[], |value: f64| {
                value
            })
        })
    }
    fn set_f64(&self, index: i64, value: f64) -> PyResult<()> {
        self.with_data_mut(|data| set_typed_field(data, index, value, dynwinrt::TypeKind::F64, &[]))
    }

    fn get_i64(&self, index: i64) -> PyResult<i64> {
        self.with_data(|data| {
            get_typed_field(data, index, dynwinrt::TypeKind::I64, &[], |value: i64| {
                value
            })
        })
    }
    fn set_i64(&self, index: i64, value: i64) -> PyResult<()> {
        self.with_data_mut(|data| set_typed_field(data, index, value, dynwinrt::TypeKind::I64, &[]))
    }

    fn get_u64(&self, index: i64) -> PyResult<u64> {
        self.with_data(|data| {
            get_typed_field(data, index, dynwinrt::TypeKind::U64, &[], |value: u64| {
                value
            })
        })
    }
    fn set_u64(&self, index: i64, value: u64) -> PyResult<()> {
        self.with_data_mut(|data| set_typed_field(data, index, value, dynwinrt::TypeKind::U64, &[]))
    }

    // -- Non-blittable field access --

    fn get_hstring<'py>(&self, py: Python<'py>, index: i64) -> PyResult<Bound<'py, PyString>> {
        let index = checked_index(index)?;
        let hs =
            self.with_data(|data| data.get_field_hstring(index).map_err(map_dynwinrt_error))?;
        wide_to_py_str_preserving_surrogates(py, &hs)
    }

    fn set_hstring(&self, index: i64, value: &Bound<'_, PyString>) -> PyResult<()> {
        let index = checked_index(index)?;
        let hs = py_str_to_hstring(value)?;
        self.with_data_mut(|data| {
            data.set_field_hstring(index, hs)
                .map_err(map_dynwinrt_error)
        })
    }

    fn get_guid(&self, index: i64) -> PyResult<WinGUID> {
        self.with_data(|data| get_typed_field(data, index, dynwinrt::TypeKind::Guid, &[], WinGUID))
    }

    fn set_guid(&self, index: i64, value: &WinGUID) -> PyResult<()> {
        self.with_data_mut(|data| {
            set_typed_field(data, index, value.0, dynwinrt::TypeKind::Guid, &[])
        })
    }

    fn get_struct(slf: &Bound<'_, Self>, index: i64) -> PyResult<Py<DynWinRTStruct>> {
        let py = slf.py();
        let index = checked_index(index)?;
        let data = slf.get().with_data(|data| {
            data.get_field_struct_checked(index)
                .map_err(map_dynwinrt_error)
        })?;
        tracked_native_struct(py, data)
    }

    fn set_struct(
        slf: &Bound<'_, Self>,
        index: i64,
        value: &Bound<'_, DynWinRTStruct>,
    ) -> PyResult<()> {
        enum SetStructError {
            ForeignNonAgile,
            Native(dynwinrt::Error),
        }

        let py = slf.py();
        let index = checked_index(index)?;
        // Validate receiver liveness / thread affinity / non-reentrancy first
        // without acquiring the lease yet, then snapshot `value` so passing
        // `slf` as `value` does not trip `slf`'s own lease before validation.
        slf.get().with_data(|_| Ok(()))?;
        let nested = value.get().with_data(|data| Ok(data.clone()))?;
        let receiver = slf.get();
        let current = receiver.probe_owner();
        let (working_arc, foreign_thread, mut mutation_guard) = {
            let mut state = receiver.lock_state()?;
            Self::ensure_not_mutating_state(&state)?;
            ensure_native_access_thread_for(
                receiver.owner,
                state.release_any_thread,
                "DynWinRTStruct",
                current,
            )?;
            let data = state
                .data
                .as_ref()
                .map(Arc::clone)
                .ok_or_else(|| released_native_container_error("DynWinRTStruct"))?;
            let guard = receiver.acquire_mutation_guard_locked(&mut state)?;
            let foreign = receiver.owner.is_some_and(|owner| Some(owner) != current);
            (data, foreign, guard)
        };
        let working = (*working_arc).clone();
        drop(working_arc);
        let (working, outcome) =
            detach_native(py, (working, &nested), move |(mut working, nested)| {
                if foreign_thread {
                    match native_struct_is_agile_core(nested) {
                        Ok(true) => {}
                        Ok(false) => {
                            return (working, Err(SetStructError::ForeignNonAgile));
                        }
                        Err(error) => {
                            return (working, Err(SetStructError::Native(error)));
                        }
                    }
                }
                if let Err(error) = working.set_field_struct_checked(index, nested) {
                    return (working, Err(SetStructError::Native(error)));
                }
                let agility = native_struct_is_agile_core(&working);
                (working, Ok(agility))
            });
        let agility = match outcome {
            Ok(agility) => agility,
            Err(SetStructError::ForeignNonAgile) => {
                return Err(PyRuntimeError::new_err(
                    "cannot store non-agile COM fields in a struct from another apartment thread",
                ));
            }
            Err(SetStructError::Native(error)) => return Err(map_dynwinrt_error(error)),
        };
        let (old, result) = {
            let mut state = slf.get().lock_state()?;
            mutation_guard.disarm(&mut state);
            if state.data.is_none() {
                return Err(released_native_container_error("DynWinRTStruct"));
            }
            let old = state.data.replace(Arc::new(working));
            let result = Self::apply_field_mutation_result_state(
                &mut state,
                py,
                Ok(()),
                agility.map_err(map_dynwinrt_error),
            );
            (old, result)
        };
        drop(old);
        result
    }

    fn get_object(slf: &Bound<'_, Self>, index: i64) -> PyResult<Py<DynWinRTValue>> {
        let py = slf.py();
        let index = checked_index(index)?;
        slf.get()
            .with_pinned_data(py, |data| struct_fields::object_field(py, data, index))
    }

    fn set_object(
        slf: &Bound<'_, Self>,
        index: i64,
        value: &Bound<'_, DynWinRTValue>,
    ) -> PyResult<()> {
        enum SetObjectError {
            ForeignNonAgile,
            Native(dynwinrt::Error),
        }

        let py = slf.py();
        let index = checked_index(index)?;
        slf.get().with_data(|_| Ok(()))?;
        let object = match value
            .get()
            .snapshot_input("DynWinRTStruct.set_object()", InputSlot::Field(index))?
        {
            dynwinrt::WinRTValue::Object(obj) => Some(obj.into_unknown()),
            dynwinrt::WinRTValue::Null => None,
            _ => {
                return Err(PyTypeError::new_err(
                    "set_object requires a WinRT object or null value",
                ));
            }
        };
        let receiver = slf.get();
        let current = receiver.probe_owner();
        let (working_arc, foreign_thread, mut mutation_guard) = {
            let mut state = receiver.lock_state()?;
            Self::ensure_not_mutating_state(&state)?;
            ensure_native_access_thread_for(
                receiver.owner,
                state.release_any_thread,
                "DynWinRTStruct",
                current,
            )?;
            let data = state
                .data
                .as_ref()
                .map(Arc::clone)
                .ok_or_else(|| released_native_container_error("DynWinRTStruct"))?;
            let guard = receiver.acquire_mutation_guard_locked(&mut state)?;
            let foreign = receiver.owner.is_some_and(|owner| Some(owner) != current);
            (data, foreign, guard)
        };
        let working = (*working_arc).clone();
        drop(working_arc);
        let (working, outcome) = detach_native(
            py,
            (working, object.as_ref()),
            move |(mut working, object)| {
                if foreign_thread
                    && let Some(object) = object
                    && object.cast::<windows::core::imp::IAgileObject>().is_err()
                {
                    return (working, Err(SetObjectError::ForeignNonAgile));
                }
                if let Err(error) = working.set_field_object(index, object) {
                    return (working, Err(SetObjectError::Native(error)));
                }
                let agility = native_struct_is_agile_core(&working);
                (working, Ok(agility))
            },
        );
        let agility = match outcome {
            Ok(agility) => agility,
            Err(SetObjectError::ForeignNonAgile) => {
                return Err(PyRuntimeError::new_err(
                    "cannot store a non-agile COM field from another apartment thread",
                ));
            }
            Err(SetObjectError::Native(error)) => return Err(map_dynwinrt_error(error)),
        };
        let (old, result) = {
            let mut state = slf.get().lock_state()?;
            mutation_guard.disarm(&mut state);
            if state.data.is_none() {
                return Err(released_native_container_error("DynWinRTStruct"));
            }
            let old = state.data.replace(Arc::new(working));
            let result = Self::apply_field_mutation_result_state(
                &mut state,
                py,
                Ok(()),
                agility.map_err(map_dynwinrt_error),
            );
            (old, result)
        };
        drop(old);
        result
    }

    /// Wrap as DynWinRTValue::Struct for passing to call().
    fn to_value(slf: &Bound<'_, Self>) -> PyResult<Py<DynWinRTValue>> {
        let py = slf.py();
        let data = slf.get().with_data(|data| Ok(data.clone()))?;
        let detached = resolve_detached_value(py, dynwinrt::WinRTValue::Struct(data))?;
        tracked_detached_value(py, detached)
    }

    fn is_released(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .data
            .is_none()
    }

    fn release(&self) -> PyResult<()> {
        let current = self.probe_owner();
        let old = {
            let mut state = self.lock_state()?;
            Self::ensure_not_mutating_state(&state)?;
            ensure_native_owner_thread_for(
                self.owner,
                state.release_any_thread,
                "DynWinRTStruct",
                current,
            )?;
            state.live = None;
            state.data.take()
        };
        drop(old);
        Ok(())
    }

    fn __repr__(&self) -> String {
        if self.is_released() {
            "DynWinRTStruct(released)".to_string()
        } else {
            "DynWinRTStruct(...)".to_string()
        }
    }
}

// ======================================================================
// DynWinRtDelegate — dynamic WinRT delegate (callback) binding
// ======================================================================

#[pyclass(frozen, weakref)]
pub struct DynWinRtDelegate {
    value: Mutex<Option<Arc<dynwinrt::WinRTValue>>>,
    ownership: NativeOwnership,
}

impl Drop for DynWinRtDelegate {
    fn drop(&mut self) {
        let value = self
            .value
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        if value.is_some() && must_quarantine_ownership(self.ownership, true) {
            std::mem::forget(value.take());
            log_unsafe_native_owner_drop();
        }
    }
}

pub(crate) const PYWINRT_E_UNRAISABLE_PYTHON_EXCEPTION: windows::core::HRESULT =
    windows::core::HRESULT(0xA0EE4005_u32 as i32);
pub(crate) const PYWINRT_E_INTERPRETER_CLOSED: windows::core::HRESULT =
    windows::core::HRESULT(0x80000013_u32 as i32);

fn create_python_delegate_cell(
    iid: GUID,
    type_handles: Vec<dynwinrt::TypeHandle>,
    cell: Arc<crate::implementation::CallbackCell>,
) -> PyResult<dynwinrt::WinRTValue> {
    let delegate_callback: dynwinrt::delegate::DelegateCallback =
        Box::new(move |args: &[dynwinrt::WinRTValue]| {
            with_python_callback(|py| {
                let callback = match cell.clone_callback(py) {
                    Ok(callback) => callback,
                    Err(error) => return error.code(),
                };
                let result = (|| -> PyResult<()> {
                    let py_args = args
                        .iter()
                        .map(|arg| Ok(callback_native_argument(py, arg.clone())?.into_any()))
                        .collect::<PyResult<Vec<Py<PyAny>>>>()?;
                    let py_tuple = pyo3::types::PyTuple::new(py, &py_args)?;
                    let _ = callback.call1(py, py_tuple)?;
                    Ok(())
                })();
                match result {
                    Ok(()) => windows::core::HRESULT(0),
                    Err(error) => {
                        error.write_unraisable(py, Some(callback.bind(py)));
                        PYWINRT_E_UNRAISABLE_PYTHON_EXCEPTION
                    }
                }
            })
            .unwrap_or(PYWINRT_E_INTERPRETER_CLOSED)
        });
    dynwinrt::delegate::try_create_delegate_value(iid, type_handles, delegate_callback)
        .map_err(|error| map_dynwinrt_error_with_context(error, "DynWinRtDelegate.create failed"))
}

#[cfg(test)]
fn create_python_delegate(
    iid: GUID,
    type_handles: Vec<dynwinrt::TypeHandle>,
    callback: Py<PyAny>,
) -> PyResult<dynwinrt::WinRTValue> {
    create_python_delegate_cell(
        iid,
        type_handles,
        crate::implementation::CallbackCell::standalone(callback),
    )
}

fn validate_python_delegate(
    py: Python<'_>,
    callback: &Py<PyAny>,
    require_sync: bool,
) -> PyResult<()> {
    ensure_python_callbacks_open()?;
    if !is_main_interpreter(py)? {
        return Err(PyRuntimeError::new_err(
            "WinRT delegates do not support Python subinterpreters",
        ));
    }
    if require_sync {
        delegate_helper(
            py,
            &REQUIRE_SYNC_DELEGATE,
            "_dynwinrt_require_sync_delegate_callable",
        )?
        .call1((callback,))?;
    } else if !callback.bind(py).is_callable() {
        return Err(PyTypeError::new_err(
            "WinRT delegate callback must be callable",
        ));
    }
    Ok(())
}

#[pymethods]
impl DynWinRtDelegate {
    /// Create a delegate COM object from a Python callback function.
    ///
    /// - `iid`: delegate interface IID
    /// - `param_types`: Invoke parameter types
    /// - `callback`: Python callable invoked when WinRT fires the event
    #[staticmethod]
    fn create(
        py: Python<'_>,
        iid: &WinGUID,
        param_types: Vec<PyRef<DynWinRTType>>,
        callback: Py<PyAny>,
    ) -> PyResult<Py<DynWinRtDelegate>> {
        validate_python_delegate(py, &callback, false)?;
        let cell = crate::implementation::register_callback(py, callback)?;
        let type_handles: Vec<dynwinrt::TypeHandle> =
            param_types.iter().map(|t| t.0.clone()).collect();
        let value = create_python_delegate_cell(iid.0, type_handles, cell)?;
        ensure_python_callbacks_open()?;
        let output = Py::new(
            py,
            DynWinRtDelegate {
                value: Mutex::new(Some(Arc::new(value))),
                ownership: NativeOwnership::Agile,
            },
        )?;
        track_native_owner(py, output.clone_ref(py).into_any())?;
        Ok(output)
    }

    /// Create a delegate with every Invoke input, output and fill-array contract.
    /// The callback returns a list of native outputs in signature order.
    #[staticmethod]
    fn create_with_signature(
        py: Python<'_>,
        iid: &WinGUID,
        signature: &DynWinRTMethodSig,
        callback: Py<PyAny>,
    ) -> PyResult<Py<DynWinRtDelegate>> {
        validate_python_delegate(py, &callback, true)?;
        let cell = crate::implementation::register_callback(py, callback)?;
        let native_callback: dynwinrt::delegate::SignatureDelegateCallback =
            Box::new(move |args| {
                with_python_callback(|py| {
                    let callback = cell.clone_callback(py)?;
                    let result = (|| {
                        let args = args
                            .iter()
                            .map(|value| callback_native_argument(py, value.clone()))
                            .collect::<PyResult<Vec<_>>>()?;
                        let result = callback.call1(py, pyo3::types::PyTuple::new(py, args)?)?;
                        let outputs = delegate_helper(
                            py,
                            &VALIDATE_DELEGATE_OUTPUTS,
                            "_dynwinrt_validate_delegate_outputs",
                        )?
                        .call1((result,))?
                        .extract::<Vec<Py<DynWinRTValue>>>()?;
                        native_outputs(py, "delegate callback outputs", outputs)
                    })();
                    result.map_err(|error| {
                        error.write_unraisable(py, Some(callback.bind(py)));
                        windows::core::Error::from_hresult(PYWINRT_E_UNRAISABLE_PYTHON_EXCEPTION)
                    })
                })
                .unwrap_or_else(|| {
                    Err(windows::core::Error::from_hresult(
                        PYWINRT_E_INTERPRETER_CLOSED,
                    ))
                })
            });
        let delegate_value = dynwinrt::delegate::try_create_delegate_value_with_signature(
            iid.0,
            signature.0.clone(),
            dynwinrt::delegate::DelegateThreadingPolicy::Agile,
            native_callback,
        )
        .map_err(|error| {
            map_dynwinrt_error_with_context(error, "DynWinRtDelegate.create_with_signature failed")
        })?;
        ensure_python_callbacks_open()?;
        let output = Py::new(
            py,
            DynWinRtDelegate {
                value: Mutex::new(Some(Arc::new(delegate_value))),
                ownership: NativeOwnership::Agile,
            },
        )?;
        track_native_owner(py, output.clone_ref(py).into_any())?;
        Ok(output)
    }

    /// Get the delegate as a DynWinRTValue for passing to WinRT methods.
    fn to_value(&self, py: Python<'_>) -> PyResult<Py<DynWinRTValue>> {
        let value_arc = self
            .value
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynWinRtDelegate state is poisoned"))?
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(|| PyRuntimeError::new_err("DynWinRtDelegate has been released"))?;
        tracked_detached_value(
            py,
            DetachedValue::with_known_agility((*value_arc).clone(), true),
        )
    }

    fn is_released(&self) -> bool {
        self.value
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_none()
    }

    fn release(&self) -> PyResult<()> {
        ensure_native_owner_thread(self.ownership.thread_owner(), true, "DynWinRtDelegate")?;
        let old = self
            .value
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynWinRtDelegate state is poisoned"))?
            .take();
        drop(old);
        Ok(())
    }

    fn __repr__(&self) -> String {
        "DynWinRtDelegate(...)".to_string()
    }
}

// ======================================================================
// DynWinRtElementFactory — synchronous WinUI IElementFactory binding
// ======================================================================

struct ElementFactoryCallback {
    invoke: Py<PyAny>,
    error_target: Py<PyAny>,
}

struct ElementFactoryCallbacks {
    get_element: Option<ElementFactoryCallback>,
    recycle_element: Option<ElementFactoryCallback>,
}

#[pyclass(frozen, weakref)]
pub struct DynWinRtElementFactory {
    value: Mutex<Option<Arc<dynwinrt::WinRTValue>>>,
    callbacks: Arc<Mutex<ElementFactoryCallbacks>>,
    ownership: NativeOwnership,
}

impl Drop for DynWinRtElementFactory {
    fn drop(&mut self) {
        let value = self
            .value
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        if value.is_some() && must_quarantine_ownership(self.ownership, true) {
            std::mem::forget(value.take());
            log_unsafe_native_owner_drop();
        }
    }
}

impl DynWinRtElementFactory {
    fn clear_callbacks(&self) -> PyResult<()> {
        let released = {
            let mut callbacks = self.callbacks.lock().map_err(|_| {
                PyRuntimeError::new_err("IElementFactory callback state is poisoned")
            })?;
            (
                callbacks.get_element.take(),
                callbacks.recycle_element.take(),
            )
        };
        drop(released);
        Ok(())
    }
}

#[pymethods]
impl DynWinRtElementFactory {
    #[staticmethod]
    fn create(
        py: Python<'_>,
        element_iid: &WinGUID,
        get_element: Py<PyAny>,
        recycle_element: Py<PyAny>,
    ) -> PyResult<Py<Self>> {
        const E_FAIL: windows::core::HRESULT = windows::core::HRESULT(0x80004005_u32 as i32);
        const RO_E_CLOSED: windows::core::HRESULT = windows::core::HRESULT(0x80000013_u32 as i32);

        ensure_python_callbacks_open()?;
        let element_iid = element_iid.0;
        let get_element = ElementFactoryCallback {
            error_target: get_element.clone_ref(py),
            invoke: wrap_python_callback_context(py, get_element)?,
        };
        let recycle_element = ElementFactoryCallback {
            error_target: recycle_element.clone_ref(py),
            invoke: wrap_python_callback_context(py, recycle_element)?,
        };
        let callbacks = Arc::new(Mutex::new(ElementFactoryCallbacks {
            get_element: Some(get_element),
            recycle_element: Some(recycle_element),
        }));

        let get_callbacks = callbacks.clone();
        let get_callback: dynwinrt::ElementFactoryGetCallback = Box::new(move |args| {
            with_python_callback(|py| {
                let (callback, error_target) = {
                    let callbacks = get_callbacks.lock().map_err(|_| E_FAIL)?;
                    let callback = callbacks.get_element.as_ref().ok_or(RO_E_CLOSED)?;
                    (
                        callback.invoke.clone_ref(py),
                        callback.error_target.clone_ref(py),
                    )
                };
                let result = (|| -> PyResult<dynwinrt::WinRTValue> {
                    let argument = callback_native_argument(py, args.clone())?;
                    let result = callback.call1(py, (argument,))?;
                    let value = result.bind(py).cast::<DynWinRTValue>()?;
                    let native = value
                        .get()
                        .snapshot_input("IElementFactory.GetElement()", InputSlot::Output(0))?;
                    native.cast(&element_iid).map_err(map_dynwinrt_error)
                })();
                match result {
                    Ok(value) => Ok(value),
                    Err(error) => {
                        error.write_unraisable(py, Some(error_target.bind(py)));
                        Err(E_FAIL)
                    }
                }
            })
            .unwrap_or(Err(PYWINRT_E_INTERPRETER_CLOSED))
        });

        let recycle_callbacks = callbacks.clone();
        let recycle_callback: dynwinrt::ElementFactoryRecycleCallback = Box::new(move |args| {
            with_python_callback(|py| {
                let (callback, error_target) = {
                    let callbacks = match recycle_callbacks.lock() {
                        Ok(callbacks) => callbacks,
                        Err(_) => return E_FAIL,
                    };
                    let Some(callback) = callbacks.recycle_element.as_ref() else {
                        return RO_E_CLOSED;
                    };
                    (
                        callback.invoke.clone_ref(py),
                        callback.error_target.clone_ref(py),
                    )
                };
                let result = (|| -> PyResult<()> {
                    let argument = callback_native_argument(py, args.clone())?;
                    callback.call1(py, (argument,))?;
                    Ok(())
                })();
                match result {
                    Ok(()) => windows::core::HRESULT(0),
                    Err(error) => {
                        error.write_unraisable(py, Some(error_target.bind(py)));
                        E_FAIL
                    }
                }
            })
            .unwrap_or(PYWINRT_E_INTERPRETER_CLOSED)
        });

        ensure_python_callbacks_open()?;
        let output = Py::new(
            py,
            Self {
                value: Mutex::new(Some(Arc::new(dynwinrt::create_element_factory_value(
                    get_callback,
                    recycle_callback,
                )))),
                callbacks,
                ownership: NativeOwnership::Agile,
            },
        )?;
        track_native_owner(py, output.clone_ref(py).into_any())?;
        Ok(output)
    }

    fn to_value(&self, py: Python<'_>) -> PyResult<Py<DynWinRTValue>> {
        let value_arc = self
            .value
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynWinRtElementFactory state is poisoned"))?
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(|| PyRuntimeError::new_err("DynWinRtElementFactory has been released"))?;
        tracked_detached_value(
            py,
            DetachedValue::with_known_agility((*value_arc).clone(), true),
        )
    }

    fn release_callbacks(&self) -> PyResult<()> {
        self.clear_callbacks()
    }

    fn release(&self) -> PyResult<()> {
        ensure_native_owner_thread(
            self.ownership.thread_owner(),
            true,
            "DynWinRtElementFactory",
        )?;
        self.clear_callbacks()?;
        let old = self
            .value
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynWinRtElementFactory state is poisoned"))?
            .take();
        drop(old);
        Ok(())
    }

    pub(crate) fn _release_apartment_owner(&self) -> PyResult<()> {
        ensure_native_owner_thread(
            self.ownership.thread_owner(),
            true,
            "DynWinRtElementFactory",
        )?;
        let old = self
            .value
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynWinRtElementFactory state is poisoned"))?
            .take();
        drop(old);
        Ok(())
    }

    fn __repr__(&self) -> &'static str {
        "DynWinRtElementFactory(...)"
    }
}

// ======================================================================
// System info utilities
// ======================================================================

#[pyfunction]
pub fn has_package_identity() -> PyResult<bool> {
    dynwinrt::has_package_identity().map_err(map_windows_error)
}

/// Return the framework resources.pri path selected by init_winappsdk.
/// The Windows App SDK must have been initialized (via `init_winappsdk`)
/// before calling this function.
#[pyfunction]
pub fn get_winappsdk_resource_pri_path() -> PyResult<String> {
    dynwinrt::winappsdk_resource_pri_path().map_err(map_windows_error)
}

#[pyfunction]
pub fn get_computer_name() -> PyResult<String> {
    use windows::Win32::System::WindowsProgramming::GetComputerNameW;
    use windows::core::PWSTR;

    let mut buffer = [0u16; 256];
    let mut size = buffer.len() as u32;

    unsafe {
        if GetComputerNameW(Some(PWSTR(buffer.as_mut_ptr())), &mut size).is_ok() {
            Ok(String::from_utf16_lossy(&buffer[..size as usize]))
        } else {
            Err(PyRuntimeError::new_err("Failed to get computer name"))
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use pyo3::types::PyDict;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    fn release_bootstrap(sdk: &GlobalWinAppSdk<u32>, lease: Option<&Arc<u32>>) -> Option<u32> {
        let mut released = None;
        sdk.release(lease, GlobalWinAppSdk::wait, |context| {
            released = context.copied();
            Ok(())
        })
        .unwrap();
        released
    }

    #[test]
    fn winappsdk_reuses_matching_leases_and_rejects_conflicts_without_acquiring() {
        let sdk = GlobalWinAppSdk::new();
        let key = WinAppSdkRequestKey {
            major: 1,
            minor: 8,
            bootstrap_dll_digest: Some([1; 32]),
            ..Default::default()
        };
        let acquire = |key| {
            sdk.acquire(
                key,
                |_| panic!("unexpected native init"),
                |_| unreachable!(),
            )
        };
        let first = sdk
            .acquire(key.clone(), |_| Ok(1), |_| unreachable!())
            .unwrap();
        let second = acquire(WinAppSdkRequestKey {
            bootstrap_dll_digest: None,
            ..key.clone()
        })
        .unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        for conflict in [
            WinAppSdkRequestKey {
                major: 2,
                ..key.clone()
            },
            WinAppSdkRequestKey {
                minor: 7,
                ..key.clone()
            },
            WinAppSdkRequestKey {
                version_tag: Some("preview".into()),
                ..key.clone()
            },
            WinAppSdkRequestKey {
                min_version: 1,
                ..key.clone()
            },
            WinAppSdkRequestKey {
                options: 16,
                ..key.clone()
            },
            WinAppSdkRequestKey {
                bootstrap_dll_digest: Some([2; 32]),
                ..key.clone()
            },
        ] {
            assert!(acquire(conflict).is_err());
        }
        assert_eq!(release_bootstrap(&sdk, Some(&second)), None);
        assert_eq!(release_bootstrap(&sdk, Some(&first)), Some(1));
        assert_eq!(release_bootstrap(&sdk, None), None);
    }

    #[test]
    fn winappsdk_discarded_and_stale_leases_do_not_affect_next_generation() {
        let sdk = GlobalWinAppSdk::new();
        let acquire = |minor| {
            sdk.acquire(
                WinAppSdkRequestKey {
                    minor,
                    ..Default::default()
                },
                |_| Ok(minor),
                |_| unreachable!(),
            )
        };
        drop(acquire(8).unwrap());
        let stale = acquire(8).unwrap();
        assert!(acquire(7).is_err());
        assert_eq!(release_bootstrap(&sdk, None), Some(8));
        let current = acquire(7).unwrap();
        assert_eq!(release_bootstrap(&sdk, Some(&stale)), None);
        assert_eq!(release_bootstrap(&sdk, Some(&current)), Some(7));
    }

    #[test]
    fn winappsdk_first_call_reserves_native_initialization() {
        Python::initialize();
        for matching in [true, false] {
            let sdk = GlobalWinAppSdk::new();
            let init_calls = AtomicUsize::new(0);
            let (waiting, observed) = std::sync::mpsc::channel();
            let key = |minor| WinAppSdkRequestKey {
                minor,
                ..Default::default()
            };
            thread::scope(|scope| {
                let first = sdk
                    .acquire(
                        key(8),
                        |_| {
                            init_calls.fetch_add(1, Ordering::Relaxed);
                            scope.spawn(|| {
                                let result = sdk.acquire(
                                    key(if matching { 8 } else { 7 }),
                                    |_| {
                                        init_calls.fetch_add(1, Ordering::Relaxed);
                                        Ok(7)
                                    },
                                    |sdk| {
                                        waiting.send(()).unwrap();
                                        sdk.wait();
                                    },
                                );
                                if matching {
                                    assert_eq!(*result.unwrap(), 8);
                                } else {
                                    Python::attach(|py| {
                                        assert!(
                                            result
                                                .unwrap_err()
                                                .is_instance_of::<pyo3::exceptions::PyValueError>(
                                                    py
                                                )
                                        )
                                    });
                                }
                            });
                            observed.recv_timeout(Duration::from_secs(5)).unwrap();
                            Ok(8)
                        },
                        |_| unreachable!(),
                    )
                    .unwrap();
                assert_eq!(*first, 8);
            });
            assert_eq!(init_calls.load(Ordering::Relaxed), 1);
            assert_eq!(release_bootstrap(&sdk, None), Some(8));
        }
    }

    #[test]
    fn winappsdk_shutdown_blocks_next_initialization_until_cleanup_finishes() {
        for global in [false, true] {
            let sdk = GlobalWinAppSdk::new();
            let first = sdk
                .acquire(Default::default(), |_| Ok(1), |_| unreachable!())
                .unwrap();
            let (waiting, observed) = std::sync::mpsc::channel();
            let finished = AtomicBool::new(false);
            thread::scope(|scope| {
                sdk.release(
                    (!global).then_some(&first),
                    |_| unreachable!(),
                    |context| {
                        assert_eq!(context, Some(&1));
                        scope.spawn(|| {
                            sdk.acquire(
                                Default::default(),
                                |_| {
                                    assert!(finished.load(Ordering::Acquire));
                                    Ok(2)
                                },
                                |sdk| {
                                    waiting.send(()).unwrap();
                                    sdk.wait();
                                },
                            )
                            .unwrap();
                        });
                        observed.recv_timeout(Duration::from_secs(5)).unwrap();
                        finished.store(true, Ordering::Release);
                        Ok(())
                    },
                )
                .unwrap();
            });
            assert_eq!(release_bootstrap(&sdk, None), Some(2));
        }
    }

    #[test]
    fn winappsdk_transitions_reject_reentry_and_recover_after_failure() {
        Python::initialize();
        let sdk = GlobalWinAppSdk::new();
        let check_reentry = || {
            let init = sdk.acquire(Default::default(), |_| unreachable!(), |_| unreachable!());
            let shutdown = sdk.release(None, |_| unreachable!(), |_| unreachable!());
            Python::attach(|py| {
                assert!(init.unwrap_err().is_instance_of::<PyRuntimeError>(py));
                assert!(shutdown.unwrap_err().is_instance_of::<PyRuntimeError>(py));
            });
        };
        let failed = sdk.acquire(
            Default::default(),
            |_| {
                check_reentry();
                Err(PyRuntimeError::new_err("init failed"))
            },
            |_| unreachable!(),
        );
        assert!(failed.is_err());
        let initialize = || {
            sdk.acquire(Default::default(), |_| Ok(1), |_| unreachable!())
                .unwrap()
        };
        initialize();
        assert!(
            sdk.release(
                None,
                |_| unreachable!(),
                |_| {
                    check_reentry();
                    Err(PyRuntimeError::new_err("shutdown failed"))
                }
            )
            .is_err()
        );
        initialize();
        assert_eq!(release_bootstrap(&sdk, None), Some(1));
    }

    struct LateDropProbe {
        apartment: Option<RoApartment>,
        state_was_destroyed: Arc<std::sync::atomic::AtomicBool>,
        creation_was_rejected: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Drop for LateDropProbe {
        fn drop(&mut self) {
            self.state_was_destroyed.store(
                CALLBACK_PENDING_APARTMENTS.try_with(|_| ()).is_err(),
                Ordering::SeqCst,
            );
            self.creation_was_rejected
                .store(RoApartment::new(None).is_err(), Ordering::SeqCst);
            drop(self.apartment.take());
        }
    }

    thread_local! {
        static LATE_APARTMENT_DROP: RefCell<Option<LateDropProbe>> = const { RefCell::new(None) };
    }

    fn test_ro_uninitialize() -> PyResult<()> {
        let depth = MANUAL_APARTMENT_DEPTH.with(Cell::get);
        if depth == 0 {
            return Err(PyRuntimeError::new_err(
                "ro_uninitialize() requires a successful ro_initialize() on this thread",
            ));
        }
        leave_managed_apartment_with_drain("ro_uninitialize()", || Ok(()))?;
        MANUAL_APARTMENT_DEPTH.with(|state| state.set(depth - 1));
        Ok(())
    }

    #[test]
    fn reentrant_apartment_guard_preserves_nested_and_manual_initializations() {
        Python::initialize();
        std::thread::spawn(|| {
            Python::attach(|py| {
                let mut apartment = RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
                apartment.initialize().unwrap();
                let outer_callback = NativeCallbackGuard::enter();
                let inner_callback = NativeCallbackGuard::enter();
                let error = apartment.uninitialize("RoApartment.close()").unwrap_err();
                assert!(error.is_instance_of::<PyRuntimeError>(py));
                assert!(error.to_string().contains("retry after the callback"));
                assert!(apartment.active);

                let mut nested = RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
                nested.initialize().unwrap();
                nested.uninitialize("RoApartment.close()").unwrap();
                ro_initialize(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
                test_ro_uninitialize().unwrap();
                assert!(test_ro_uninitialize().is_err());
                assert!(apartment.active);
                drop(inner_callback);
                assert!(apartment.uninitialize("RoApartment.close()").is_err());
                drop(outer_callback);

                assert!(test_ro_uninitialize().is_err());
                apartment.uninitialize("RoApartment.close()").unwrap();
                assert!(!apartment.active);
                apartment.uninitialize("RoApartment.close()").unwrap();
                let mut other_model = RoApartment::new(Some(RO_INIT_MULTITHREADED.0)).unwrap();
                other_model.initialize().unwrap();
                other_model.uninitialize("RoApartment.close()").unwrap();
            });
        })
        .join()
        .unwrap();
    }

    #[test]
    fn dropped_final_apartment_requires_owner_thread_recovery() {
        Python::initialize();
        std::thread::spawn(|| {
            Python::attach(|py| {
                let mut apartment = RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
                apartment.initialize().unwrap();
                let callback = NativeCallbackGuard::enter();
                apartment
                    .uninitialize("RoApartment.__exit__()")
                    .unwrap_err();
                drop(apartment);
                assert!(RoApartment::recover_pending().is_err());
                drop(callback);

                let wrong_thread_error = py.detach(|| {
                    std::thread::spawn(|| {
                        Python::attach(|py| {
                            RoApartment::recover_pending()
                                .err()
                                .expect("wrong-thread recovery should fail")
                                .value(py)
                                .str()
                                .unwrap()
                                .to_str()
                                .unwrap()
                                .to_owned()
                        })
                    })
                    .join()
                    .unwrap()
                });
                assert!(wrong_thread_error.contains("on this thread"));

                let mut recovered = RoApartment::recover_pending().unwrap();
                assert!(recovered.active);
                assert!(RoApartment::recover_pending().is_err());
                recovered.uninitialize("RoApartment.close()").unwrap();
                assert!(!recovered.active);
            });
        })
        .join()
        .unwrap();
    }

    #[test]
    fn foreign_close_and_drop_preserve_owner_thread_retry() {
        let _serial = crate::errors::UNRAISABLE_HOOK_TEST_LOCK.lock().unwrap();
        Python::initialize();
        std::thread::spawn(|| {
            let mut apartment = RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
            apartment.initialize().unwrap();
            let apartment = std::thread::spawn(move || {
                assert!(apartment.uninitialize("RoApartment.close()").is_err());
                assert!(apartment.active);
                apartment
            })
            .join()
            .unwrap();
            assert!(apartment.active);

            let callback = NativeCallbackGuard::enter();
            std::thread::spawn(move || drop(apartment)).join().unwrap();
            assert!(RoApartment::recover_pending().is_err());
            drop(callback);

            let mut recovered = RoApartment::recover_pending().unwrap();
            assert!(recovered.active);
            recovered.uninitialize("RoApartment.close()").unwrap();
            let mut other_model = RoApartment::new(Some(RO_INIT_MULTITHREADED.0)).unwrap();
            other_model.initialize().unwrap();
            other_model.uninitialize("RoApartment.close()").unwrap();
        })
        .join()
        .unwrap();
    }

    #[test]
    fn poisoned_foreign_drop_queue_keeps_lease_recoverable() {
        let _serial = crate::errors::UNRAISABLE_HOOK_TEST_LOCK.lock().unwrap();
        Python::initialize();
        std::thread::spawn(|| {
            let mut apartment = RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
            apartment.initialize().unwrap();
            let queue = apartment.foreign_drops.clone();
            let poisoned = std::panic::catch_unwind(|| {
                let _guard = queue.lock().unwrap();
                panic!("poison the owner-thread recovery queue");
            });
            assert!(poisoned.is_err());

            std::thread::spawn(move || drop(apartment)).join().unwrap();
            assert!(!queue.is_poisoned());
            let poisoned_again = std::panic::catch_unwind(|| {
                let _guard = queue.lock().unwrap();
                panic!("poison the owner-thread queue before recovery");
            });
            assert!(poisoned_again.is_err());
            let mut recovered = RoApartment::recover_pending().unwrap();
            assert!(!queue.is_poisoned());
            recovered.uninitialize("RoApartment.close()").unwrap();
            assert!(RoApartment::recover_pending().is_err());
        })
        .join()
        .unwrap();
    }

    #[test]
    fn closed_owner_queue_rejects_foreign_drop_without_native_cleanup() {
        let _serial = crate::errors::UNRAISABLE_HOOK_TEST_LOCK.lock().unwrap();
        Python::initialize();
        let (sender, receiver) = std::sync::mpsc::channel();
        let owner = std::thread::spawn(move || {
            let mut apartment = RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
            apartment.initialize().unwrap();
            sender.send(apartment).unwrap();
        });
        let apartment = receiver.recv().unwrap();
        owner.join().unwrap();

        let queue = apartment.foreign_drops.clone();
        assert!(!lock_foreign_drops(&queue).0.owner_alive);
        drop(apartment);
        let (queue, _) = lock_foreign_drops(&queue);
        assert!(queue.pending.is_empty());
    }

    #[test]
    fn foreign_drop_does_not_wait_for_owners_python_gil() {
        Python::initialize();
        std::thread::spawn(|| {
            Python::attach(|_py| {
                let mut apartment = RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
                apartment.initialize().unwrap();
                let callback = NativeCallbackGuard::enter();
                let (sent, received) = std::sync::mpsc::channel();
                let worker = std::thread::spawn(move || {
                    drop(apartment);
                    sent.send(()).unwrap();
                });
                assert!(
                    received.recv_timeout(Duration::from_secs(3)).is_ok(),
                    "foreign Drop waited for the owner to release Python's GIL"
                );
                worker.join().unwrap();
                assert!(RoApartment::recover_pending().is_err());
                drop(callback);
                let mut recovered = RoApartment::recover_pending().unwrap();
                recovered.uninitialize("RoApartment.close()").unwrap();
            });
        })
        .join()
        .unwrap();
    }

    #[test]
    fn owner_queue_closes_with_unrecovered_foreign_drop() {
        let (sent, received) = std::sync::mpsc::channel();
        let (continue_owner, owner_waits) = std::sync::mpsc::channel::<()>();
        let owner = std::thread::spawn(move || {
            let mut apartment = RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
            apartment.initialize().unwrap();
            sent.send(apartment).unwrap();
            owner_waits.recv().unwrap();
        });
        let apartment = received.recv().unwrap();
        let queue = apartment.foreign_drops.clone();
        drop(apartment);
        assert_eq!(lock_foreign_drops(&queue).0.pending.len(), 1);
        continue_owner.send(()).unwrap();
        owner.join().unwrap();
        let (queue, _) = lock_foreign_drops(&queue);
        assert!(!queue.owner_alive);
        assert_eq!(queue.pending.len(), 1);
    }

    #[test]
    fn owner_drop_while_pending_state_is_borrowed_remains_recoverable() {
        Python::initialize();
        std::thread::spawn(|| {
            let mut apartment = RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
            apartment.initialize().unwrap();
            CALLBACK_PENDING_APARTMENTS.with(|pending| {
                let borrowed = pending.borrow();
                drop(apartment);
                assert!(borrowed.is_empty());
            });
            let mut recovered = RoApartment::recover_pending().unwrap();
            assert_eq!(recovered.apartment_type, RO_INIT_SINGLETHREADED.0);
            recovered.uninitialize("RoApartment.close()").unwrap();
            let mut other_model = RoApartment::new(Some(RO_INIT_MULTITHREADED.0)).unwrap();
            other_model.initialize().unwrap();
            other_model.uninitialize("RoApartment.close()").unwrap();
        })
        .join()
        .unwrap();
    }

    #[test]
    fn owner_drop_after_apartment_tls_teardown_fails_closed() {
        let state_was_destroyed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let creation_was_rejected = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed = state_was_destroyed.clone();
        let rejected = creation_was_rejected.clone();
        std::thread::spawn(move || {
            LATE_APARTMENT_DROP.with(|_| ());
            CALLBACK_PENDING_APARTMENTS.with(|_| ());
            let mut apartment = RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
            apartment.initialize().unwrap();
            LATE_APARTMENT_DROP.with(|slot| {
                *slot.borrow_mut() = Some(LateDropProbe {
                    apartment: Some(apartment),
                    state_was_destroyed: observed,
                    creation_was_rejected: rejected,
                });
            });
        })
        .join()
        .unwrap();
        assert!(state_was_destroyed.load(Ordering::SeqCst));
        assert!(creation_was_rejected.load(Ordering::SeqCst));
    }

    #[test]
    fn manual_uninitialize_requires_matching_owner_thread_initialization() {
        Python::initialize();
        std::thread::spawn(|| {
            assert!(test_ro_uninitialize().is_err());
            ro_initialize(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
            assert!(
                std::thread::spawn(|| test_ro_uninitialize().is_err())
                    .join()
                    .unwrap()
            );
            test_ro_uninitialize().unwrap();

            let mut apartment = RoApartment::new(Some(RO_INIT_MULTITHREADED.0)).unwrap();
            apartment.initialize().unwrap();
            apartment.uninitialize("RoApartment.close()").unwrap();
        })
        .join()
        .unwrap();
    }

    pub(crate) fn initialize_embedded_binding(py: Python<'_>) {
        let package_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("python")
            .join("dynwinrt");
        let package = PyModule::new(py, "dynwinrt").unwrap();
        package
            .setattr("__path__", vec![package_path.to_string_lossy().to_string()])
            .unwrap();
        package.setattr("__package__", "dynwinrt").unwrap();
        let native = PyModule::new(py, "dynwinrt.dynwinrt").unwrap();
        native.setattr("__package__", "dynwinrt").unwrap();
        let spec = py
            .import("importlib.machinery")
            .unwrap()
            .getattr("ModuleSpec")
            .unwrap()
            .call1(("dynwinrt.dynwinrt", py.None()))
            .unwrap();
        spec.setattr(
            "origin",
            package_path
                .join("dynwinrt.pyd")
                .to_string_lossy()
                .to_string(),
        )
        .unwrap();
        native.setattr("__spec__", spec).unwrap();
        let modules = py.import("sys").unwrap().getattr("modules").unwrap();
        modules.set_item("dynwinrt", &package).unwrap();
        modules.set_item("dynwinrt.dynwinrt", &native).unwrap();
        package.setattr("dynwinrt", &native).unwrap();
        crate::dynwinrt::init(&native).unwrap();

        let source = std::fs::read_to_string(package_path.join("__init__.py")).unwrap();
        let source = std::ffi::CString::new(source).unwrap();
        py.run(source.as_c_str(), Some(&package.dict()), None)
            .unwrap();
    }

    #[test]
    fn guarded_python_native_containers_are_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<DynWinRTArray>();
        assert_send_sync::<DynWinRTStruct>();
    }

    #[derive(Default)]
    struct QueryCounts {
        queries: AtomicU32,
        addrefs: AtomicU32,
        releases: AtomicU32,
        wrong_thread_addrefs: AtomicU32,
        wrong_thread_releases: AtomicU32,
        agile: bool,
        pause_addref: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
        releases_with_gil: AtomicU32,
    }

    #[repr(C)]
    struct QueryProbe {
        vtable: *const windows::core::IUnknown_Vtbl,
        references: AtomicU32,
        owner_thread: ThreadId,
        counts: Arc<QueryCounts>,
    }

    impl QueryProbe {
        const SUPPORTED: GUID = IUnknown::IID;
        const FAILURE: GUID = GUID::from_u128(0x12113896_999b_42d5_87c1_7c68e83592eb);
        const UNKNOWN: GUID = GUID::from_u128(0x6192657c_dbc2_4262_98c8_8ead575ac434);
        const VTABLE: windows::core::IUnknown_Vtbl = windows::core::IUnknown_Vtbl {
            QueryInterface: Self::query,
            AddRef: Self::add_ref,
            Release: Self::release,
        };

        fn new() -> (IUnknown, Arc<QueryCounts>) {
            Self::with_agility(false)
        }

        fn with_agility(agile: bool) -> (IUnknown, Arc<QueryCounts>) {
            let counts = Arc::new(QueryCounts {
                agile,
                ..Default::default()
            });
            let object = Box::new(Self {
                vtable: &Self::VTABLE,
                references: AtomicU32::new(1),
                owner_thread: thread::current().id(),
                counts: counts.clone(),
            });
            (
                unsafe { IUnknown::from_raw(Box::into_raw(object).cast()) },
                counts,
            )
        }

        unsafe extern "system" fn query(
            this: *mut c_void,
            iid: *const GUID,
            result: *mut *mut c_void,
        ) -> windows::core::HRESULT {
            if iid.is_null() || result.is_null() {
                return windows::core::HRESULT(0x80004003u32 as i32);
            }
            let object = unsafe { &*this.cast::<Self>() };
            object.counts.queries.fetch_add(1, Ordering::SeqCst);
            unsafe { *result = std::ptr::null_mut() };
            match unsafe { *iid } {
                iid if iid == Self::SUPPORTED
                    || (object.counts.agile && iid == windows::core::imp::IAgileObject::IID) =>
                {
                    unsafe { *result = this };
                    unsafe { Self::add_ref(this) };
                    windows::core::HRESULT(0)
                }
                Self::FAILURE => windows::core::HRESULT(0x80004005u32 as i32),
                _ => windows::Win32::Foundation::E_NOINTERFACE,
            }
        }

        fn received_finalization_array(source: &IUnknown, nested: bool) -> DynWinRTArray {
            use dynwinrt::{
                WinRtImplementation, WinRtImplementationPlan, WinRtInterfaceDefinition,
                WinRtMethodDefinition, WinRtThreadingPolicy,
            };

            let table = dynwinrt::MetadataTable::new();
            let element = if nested {
                let inner =
                    table.struct_type("Tests.FinalizationInner", &[table.interface(IUnknown::IID)]);
                table.struct_type("Tests.FinalizationOuter", &[inner])
            } else {
                table.interface(IUnknown::IID)
            };
            let item = if nested {
                let inner_type = element.field_type(0);
                let mut inner = inner_type.default_value();
                inner.set_field_object(0, Some(source)).unwrap();
                let mut outer = element.default_value();
                outer.set_field_struct_checked(0, &inner).unwrap();
                dynwinrt::WinRTValue::Struct(outer)
            } else {
                dynwinrt::WinRTValue::object(source.clone())
            };
            let signature = dynwinrt::MethodSignature::new(&table).add_out(table.array(&element));
            let iid = if nested {
                GUID::from_u128(0x38684d40_bab3_42de_998d_26e4cce87c52)
            } else {
                GUID::from_u128(0x38684d40_bab3_42de_998d_26e4cce87c51)
            };
            let plan = WinRtImplementationPlan::new(
                vec![WinRtInterfaceDefinition {
                    name: "Tests.IFinalizationReceivedArray".into(),
                    interface_type: table.interface(iid),
                    required_iids: vec![],
                    methods: vec![WinRtMethodDefinition {
                        name: "GetItems".into(),
                        vtable_index: 6,
                        signature: signature.clone(),
                    }],
                }],
                WinRtThreadingPolicy::OwnerThread,
            )
            .unwrap();
            let outputs = Mutex::new(Some(dynwinrt::WinRTValue::Array(
                dynwinrt::ArrayData::from_values(element, &[item]),
            )));
            let host = WinRtImplementation::new(
                plan,
                Arc::new(move |_, _, _| Ok(vec![outputs.lock().unwrap().take().unwrap()])),
                None,
            )
            .unwrap();
            let receiver = host.to_value().unwrap().cast(&iid).unwrap();
            let receiver_object = receiver.as_object().unwrap();
            let mut results = signature
                .build(6)
                .call_dynamic(receiver_object.as_raw(), &[])
                .unwrap();
            drop((receiver_object, receiver));
            host.release();
            let dynwinrt::WinRTValue::Array(array) = results.remove(0) else {
                panic!("expected a received native array");
            };
            assert!(format!("{array:?}").contains("CoTaskMem("));
            DynWinRTArray::new(Some(array), Some(NativeOwner::current()), false)
        }

        unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
            let object = unsafe { &*this.cast::<Self>() };
            let pause = object
                .counts
                .pause_addref
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some((started, resume)) = pause {
                let _ = started.send(());
                let _ = resume.recv_timeout(Duration::from_secs(10));
            }
            if thread::current().id() != object.owner_thread {
                object
                    .counts
                    .wrong_thread_addrefs
                    .fetch_add(1, Ordering::SeqCst);
            }
            object.counts.addrefs.fetch_add(1, Ordering::SeqCst);
            object.references.fetch_add(1, Ordering::SeqCst) + 1
        }

        unsafe extern "system" fn release(this: *mut c_void) -> u32 {
            let object = unsafe { &*this.cast::<Self>() };
            if object.counts.agile && python_gil_held() {
                object
                    .counts
                    .releases_with_gil
                    .fetch_add(1, Ordering::SeqCst);
            }
            if thread::current().id() != object.owner_thread {
                object
                    .counts
                    .wrong_thread_releases
                    .fetch_add(1, Ordering::SeqCst);
            }
            object.counts.releases.fetch_add(1, Ordering::SeqCst);
            let remaining = object.references.fetch_sub(1, Ordering::SeqCst) - 1;
            if remaining == 0 {
                unsafe { drop(Box::from_raw(this.cast::<Self>())) };
            }
            remaining
        }
    }

    #[test]
    #[cfg(not(Py_GIL_DISABLED))]
    fn get_object_drops_last_agile_struct_snapshot_off_gil() {
        use std::sync::mpsc::channel;

        Python::initialize();
        let (first, first_counts) = QueryProbe::with_agility(true);
        let (second, second_counts) = QueryProbe::with_agility(true);
        let field = TABLE.interface(IUnknown::IID);
        let mut data = TABLE
            .struct_type("Tests.AgileSnapshot", &[field.clone(), field])
            .default_value();
        data.set_field_object(0, Some(&first)).unwrap();
        data.set_field_object(1, Some(&second)).unwrap();
        drop((first, second));
        Python::attach(|py| {
            let source = tracked_native_struct(py, data).unwrap();
            assert!(source.get().is_agile_flag());
            let (started, wait) = channel();
            let (resume, paused) = channel();
            *first_counts.pause_addref.lock().unwrap() = Some((started, paused));
            let other = source.clone_ref(py);
            let worker = thread::spawn(move || {
                wait.recv_timeout(Duration::from_secs(10)).unwrap();
                Python::attach(|_| other.get().release().unwrap());
                resume.send(()).unwrap();
            });
            let result = DynWinRTStruct::get_object(source.bind(py), 0);
            py.detach(move || worker.join().unwrap());
            result.unwrap().get().release().unwrap();
            assert!(source.get().is_released());
            assert_eq!(
                second_counts.releases.load(Ordering::SeqCst),
                second_counts.addrefs.load(Ordering::SeqCst) + 1
            );
            assert_eq!(second_counts.releases_with_gil.load(Ordering::SeqCst), 0);
        });
    }

    #[repr(C)]
    struct TestDelegateVtbl {
        base: windows::core::IUnknown_Vtbl,
        invoke: unsafe extern "system" fn(
            *mut std::ffi::c_void,
            *mut std::ffi::c_void,
            *mut std::ffi::c_void,
        ) -> windows::core::HRESULT,
    }

    unsafe fn invoke_delegate(value: &dynwinrt::WinRTValue) -> windows::core::HRESULT {
        let dynwinrt::WinRTValue::Object(object) = value else {
            panic!("expected delegate object")
        };
        let raw = object.as_raw();
        let vtable = unsafe { *(raw as *const *const TestDelegateVtbl) };
        unsafe { ((*vtable).invoke)(raw, std::ptr::null_mut(), std::ptr::null_mut()) }
    }

    #[test]
    fn hresult_arrays_convert_to_signed_integers() {
        let values = [
            dynwinrt::WinRTValue::HResult(windows::core::HRESULT(0)),
            dynwinrt::WinRTValue::HResult(windows::core::HRESULT(0x80004005u32 as i32)),
        ];
        let array = DynWinRTArray::scalar_array(TABLE.hresult(), &values);

        assert_eq!(array.to_i32_list().unwrap(), vec![0, 0x80004005u32 as i32]);
    }

    #[test]
    fn failed_field_mutation_reclassifies_partially_written_com_fields() {
        Python::initialize();
        for nested in [false, true] {
            let (source, counts) = QueryProbe::new();
            let field_type = TABLE.interface(QueryProbe::SUPPORTED);
            let record = if nested {
                let inner_type =
                    TABLE.struct_type("Tests.PartialAgilityInner", &[field_type.clone()]);
                let outer_type =
                    TABLE.struct_type("Tests.PartialAgilityOuter", &[inner_type.clone()]);
                let mut inner = inner_type.default_value();
                inner.set_field_object(0, Some(&source)).unwrap();
                let outer = DynWinRTStruct::new(
                    Some(outer_type.default_value()),
                    Some(NativeOwner::current()),
                    true,
                );
                outer
                    .with_data_mut(|data| {
                        data.set_field_struct_checked(0, &inner)
                            .map_err(map_dynwinrt_error)
                    })
                    .unwrap();
                outer
            } else {
                let struct_type = TABLE.struct_type("Tests.PartialAgilityObject", &[field_type]);
                let direct = DynWinRTStruct::new(
                    Some(struct_type.default_value()),
                    Some(NativeOwner::current()),
                    true,
                );
                direct
                    .with_data_mut(|data| {
                        data.set_field_object(0, Some(&source))
                            .map_err(map_dynwinrt_error)
                    })
                    .unwrap();
                direct
            };

            Python::attach(|py| {
                let error = record
                    .complete_field_mutation(
                        py,
                        Err(PyIndexError::new_err("native setter failed after writing")),
                    )
                    .unwrap_err();
                assert!(error.is_instance_of::<PyIndexError>(py));
                assert!(error.to_string().contains("failed after writing"));
            });
            assert!(
                !record.is_agile_flag(),
                "the partially written COM field is non-agile"
            );
            let record = thread::spawn(move || {
                assert!(record.release().is_err());
                assert!(!record.is_released());
                record
            })
            .join()
            .unwrap();
            assert_eq!(counts.wrong_thread_addrefs.load(Ordering::SeqCst), 0);
            assert_eq!(counts.wrong_thread_releases.load(Ordering::SeqCst), 0);
            let actual = if nested {
                record
                    .with_data(|data| {
                        Ok(data
                            .get_field_struct_checked(0)
                            .unwrap()
                            .get_field_object(0)
                            .unwrap()
                            .unwrap())
                    })
                    .unwrap()
            } else {
                record
                    .with_data(|data| Ok(data.get_field_object(0).unwrap().unwrap()))
                    .unwrap()
            };
            assert_eq!(actual.as_raw(), source.as_raw());
            drop(actual);
            record.release().unwrap();
            drop(source);
            assert_eq!(
                counts.releases.load(Ordering::SeqCst),
                counts.addrefs.load(Ordering::SeqCst) + 1
            );
        }
    }

    #[test]
    fn failed_set_object_and_set_struct_preserve_existing_agility() {
        Python::initialize();
        Python::attach(|py| {
            let (source, _counts) = QueryProbe::new();
            let field_type = TABLE.interface(QueryProbe::SUPPORTED);
            let inner_type =
                TABLE.struct_type("Tests.FailedMutationPreserveInner", &[field_type.clone()]);
            let outer_type =
                TABLE.struct_type("Tests.FailedMutationPreserveOuter", &[inner_type.clone()]);
            let other_type =
                TABLE.struct_type("Tests.FailedMutationPreserveOther", &[TABLE.i32_type()]);

            // Seed a sentinel struct with `self.2 = true` and a non-agile COM
            // field so any spurious agility recomputation on a failed setter
            // would immediately flip `self.2` to `false`.
            let mut inner_data = inner_type.default_value();
            inner_data.set_field_object(0, Some(&source)).unwrap();
            let direct = Bound::new(
                py,
                DynWinRTStruct::new(Some(inner_data.clone()), Some(NativeOwner::current()), true),
            )
            .unwrap();
            let mut outer_data = outer_type.default_value();
            outer_data.set_field_struct_checked(0, &inner_data).unwrap();
            let outer = Bound::new(
                py,
                DynWinRTStruct::new(Some(outer_data), Some(NativeOwner::current()), true),
            )
            .unwrap();

            let probe_val = Bound::new(
                py,
                DynWinRTValue::new(dynwinrt::WinRTValue::object(source.clone())),
            )
            .unwrap();
            let wrong_nested = Bound::new(
                py,
                DynWinRTStruct::new(Some(other_type.default_value()), None, true),
            )
            .unwrap();

            // Failing set_object (out-of-bounds index) must not clobber agility.
            assert!(DynWinRTStruct::set_object(&direct, 99, &probe_val).is_err());
            assert!(direct.get().is_agile_flag());

            // Failing set_object (QI failure) must not clobber agility.
            let incompatible_type = TABLE.struct_type(
                "Tests.FailedMutationPreserveUnknownIid",
                &[TABLE.interface(QueryProbe::UNKNOWN)],
            );
            let incompatible = Bound::new(
                py,
                DynWinRTStruct::new(
                    Some(incompatible_type.default_value()),
                    Some(NativeOwner::current()),
                    true,
                ),
            )
            .unwrap();
            assert!(DynWinRTStruct::set_object(&incompatible, 0, &probe_val).is_err());
            assert!(incompatible.get().is_agile_flag());

            // Failing set_struct (out-of-bounds index and wrong struct type) must not clobber agility.
            assert!(DynWinRTStruct::set_struct(&outer, 99, &direct).is_err());
            assert!(outer.get().is_agile_flag());
            assert!(DynWinRTStruct::set_struct(&outer, 0, &wrong_nested).is_err());
            assert!(outer.get().is_agile_flag());

            // Foreign-thread pre-check rejection must also leave agility intact.
            let foreign_owner = thread::spawn(NativeOwner::current).join().unwrap();
            let foreign_outer = Bound::new(
                py,
                DynWinRTStruct::new(Some(outer_type.default_value()), Some(foreign_owner), true),
            )
            .unwrap();
            let foreign_direct = Bound::new(
                py,
                DynWinRTStruct::new(Some(inner_type.default_value()), Some(foreign_owner), true),
            )
            .unwrap();
            let err = DynWinRTStruct::set_struct(&foreign_outer, 0, &direct).unwrap_err();
            assert!(err.to_string().contains("non-agile"), "{err}");
            assert!(foreign_outer.get().is_agile_flag());
            let err = DynWinRTStruct::set_object(&foreign_direct, 0, &probe_val).unwrap_err();
            assert!(err.to_string().contains("non-agile"), "{err}");
            assert!(foreign_direct.get().is_agile_flag());

            // Clean up on this thread.
            direct.get().release().unwrap();
            outer.get().release().unwrap();
            incompatible.get().release().unwrap();
            foreign_outer.get().release().unwrap();
            foreign_direct.get().release().unwrap();
        });
    }

    #[test]
    fn detached_struct_mutation_holds_exclusive_lease_and_releases_on_exit() {
        use std::sync::Barrier;

        #[repr(C)]
        struct BlockingLeaseProbe {
            vtable: *const windows::core::IUnknown_Vtbl,
            references: AtomicU32,
            pause_iid: GUID,
            pause_once: AtomicBool,
            accept_pause_iid: bool,
            entered: Arc<Barrier>,
            resume: Arc<Barrier>,
        }

        impl BlockingLeaseProbe {
            const VTABLE: windows::core::IUnknown_Vtbl = windows::core::IUnknown_Vtbl {
                QueryInterface: Self::query,
                AddRef: Self::add_ref,
                Release: Self::release,
            };

            fn new(
                pause_iid: GUID,
                accept_pause_iid: bool,
                entered: Arc<Barrier>,
                resume: Arc<Barrier>,
            ) -> IUnknown {
                let object = Box::new(Self {
                    vtable: &Self::VTABLE,
                    references: AtomicU32::new(1),
                    pause_iid,
                    pause_once: AtomicBool::new(false),
                    accept_pause_iid,
                    entered,
                    resume,
                });
                unsafe { IUnknown::from_raw(Box::into_raw(object).cast()) }
            }

            fn arm(object: &IUnknown) {
                let probe = unsafe { &*object.as_raw().cast::<Self>() };
                probe.pause_once.store(true, Ordering::SeqCst);
            }

            unsafe extern "system" fn query(
                this: *mut c_void,
                iid: *const GUID,
                result: *mut *mut c_void,
            ) -> windows::core::HRESULT {
                if iid.is_null() || result.is_null() {
                    return windows::core::HRESULT(0x80004003u32 as i32);
                }
                let probe = unsafe { &*this.cast::<Self>() };
                unsafe { *result = std::ptr::null_mut() };
                let requested = unsafe { *iid };
                if requested == probe.pause_iid && probe.pause_once.swap(false, Ordering::SeqCst) {
                    probe.entered.wait();
                    probe.resume.wait();
                }
                if requested == probe.pause_iid && !probe.accept_pause_iid {
                    return windows::Win32::Foundation::E_NOINTERFACE;
                }
                if requested == IUnknown::IID
                    || requested == IInspectable::IID
                    || requested == windows::core::imp::IAgileObject::IID
                {
                    unsafe { *result = this };
                    unsafe { Self::add_ref(this) };
                    windows::core::HRESULT(0)
                } else {
                    windows::Win32::Foundation::E_NOINTERFACE
                }
            }

            unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
                let probe = unsafe { &*this.cast::<Self>() };
                probe.references.fetch_add(1, Ordering::SeqCst) + 1
            }

            unsafe extern "system" fn release(this: *mut c_void) -> u32 {
                let probe = unsafe { &*this.cast::<Self>() };
                let remaining = probe.references.fetch_sub(1, Ordering::SeqCst) - 1;
                if remaining == 0 {
                    unsafe { drop(Box::from_raw(this.cast::<Self>())) };
                }
                remaining
            }
        }

        fn assert_mutation_in_progress(py: Python<'_>, err: PyErr) {
            assert!(err.is_instance_of::<PyRuntimeError>(py), "{err}");
            assert!(
                err.to_string().contains(STRUCT_MUTATION_IN_PROGRESS_ERR),
                "unexpected error: {err}"
            );
        }

        Python::initialize();

        let inner_type = TABLE.struct_type(
            "Tests.LeaseInnerStruct",
            &[TABLE.object(), TABLE.i32_type()],
        );
        let outer_type = TABLE.struct_type(
            "Tests.LeaseOuterStruct",
            &[inner_type.clone(), TABLE.i32_type()],
        );

        // Case 1 & 2: set_object (success and QI error)
        for succeed in [true, false] {
            let entered = Arc::new(Barrier::new(2));
            let resume = Arc::new(Barrier::new(2));
            let probe = BlockingLeaseProbe::new(
                IInspectable::IID,
                succeed,
                entered.clone(),
                resume.clone(),
            );
            BlockingLeaseProbe::arm(&probe);

            let (target, outer, probe_val, null_val) = Python::attach(|py| {
                let mut data = inner_type.default_value();
                data.set_field(1, 7i32);
                let target = Py::new(
                    py,
                    DynWinRTStruct::new(Some(data), Some(NativeOwner::current()), true),
                )
                .unwrap();
                let outer = Py::new(
                    py,
                    DynWinRTStruct::new(
                        Some(outer_type.default_value()),
                        Some(NativeOwner::current()),
                        true,
                    ),
                )
                .unwrap();
                let probe_val = Py::new(
                    py,
                    DynWinRTValue::new(dynwinrt::WinRTValue::object(probe.clone())),
                )
                .unwrap();
                let null_val = Py::new(py, DynWinRTValue::null_value()).unwrap();
                (target, outer, probe_val, null_val)
            });

            let worker_target = Python::attach(|py| target.clone_ref(py));
            let worker_probe = Python::attach(|py| probe_val.clone_ref(py));
            let worker = thread::spawn(move || {
                Python::attach(|py| {
                    DynWinRTStruct::set_object(worker_target.bind(py), 0, worker_probe.bind(py))
                        .is_ok()
                })
            });

            // Wait until the worker is detached inside set_object() with the lease held.
            entered.wait();

            Python::attach(|py| {
                let bound = target.bind(py);
                assert_mutation_in_progress(py, bound.get().get_i32(1).unwrap_err());
                assert_mutation_in_progress(py, bound.get().set_i32(1, 42).unwrap_err());
                assert_mutation_in_progress(py, DynWinRTStruct::get_object(bound, 0).unwrap_err());
                assert_mutation_in_progress(
                    py,
                    DynWinRTStruct::set_object(bound, 0, null_val.bind(py)).unwrap_err(),
                );
                assert_mutation_in_progress(
                    py,
                    DynWinRTStruct::set_struct(outer.bind(py), 0, bound).unwrap_err(),
                );
                assert_mutation_in_progress(py, DynWinRTStruct::to_value(bound).unwrap_err());
                assert_mutation_in_progress(py, bound.get().release().unwrap_err());
            });

            resume.wait();
            assert_eq!(worker.join().unwrap(), succeed);

            Python::attach(|py| {
                let bound = target.bind(py);
                assert!(!bound.get().is_mutating_flag());
                assert_eq!(bound.get().get_i32(1).unwrap(), 7);
                bound.get().set_i32(1, 99).unwrap();
                assert_eq!(bound.get().get_i32(1).unwrap(), 99);
                let field_obj = DynWinRTStruct::get_object(bound, 0).unwrap();
                assert_eq!(field_obj.get().is_null(), !succeed);
                field_obj.get().release().unwrap();
                let as_val = DynWinRTStruct::to_value(bound).unwrap();
                as_val.get().release().unwrap();
                bound.get().release().unwrap();
                outer.get().release().unwrap();
            });
        }

        // Case 3 & 4: set_struct (success and foreign non-agile error)
        for succeed in [true, false] {
            let entered = Arc::new(Barrier::new(2));
            let resume = Arc::new(Barrier::new(2));
            let probe = BlockingLeaseProbe::new(
                windows::core::imp::IAgileObject::IID,
                succeed,
                entered.clone(),
                resume.clone(),
            );

            let (outer, nested, empty_nested) = Python::attach(|py| {
                let mut inner_data = inner_type.default_value();
                inner_data.set_field_object(0, Some(&probe)).unwrap();
                inner_data.set_field(1, 13i32);
                let mut outer_data = outer_type.default_value();
                outer_data.set_field(1, 21i32);
                // Arm AFTER setup so pausing occurs inside set_struct()'s detached probe.
                BlockingLeaseProbe::arm(&probe);
                let outer = Py::new(
                    py,
                    DynWinRTStruct::new(Some(outer_data), Some(NativeOwner::current()), true),
                )
                .unwrap();
                let nested =
                    Py::new(py, DynWinRTStruct::new(Some(inner_data), None, true)).unwrap();
                let empty_nested = Py::new(
                    py,
                    DynWinRTStruct::new(Some(inner_type.default_value()), None, true),
                )
                .unwrap();
                (outer, nested, empty_nested)
            });

            let worker_outer = Python::attach(|py| outer.clone_ref(py));
            let worker_nested = Python::attach(|py| nested.clone_ref(py));
            let worker = thread::spawn(move || {
                Python::attach(|py| {
                    DynWinRTStruct::set_struct(worker_outer.bind(py), 0, worker_nested.bind(py))
                        .is_ok()
                })
            });

            entered.wait();

            Python::attach(|py| {
                let bound = outer.bind(py);
                assert_mutation_in_progress(py, bound.get().get_i32(1).unwrap_err());
                assert_mutation_in_progress(py, bound.get().set_i32(1, 42).unwrap_err());
                assert_mutation_in_progress(py, DynWinRTStruct::get_struct(bound, 0).unwrap_err());
                assert_mutation_in_progress(
                    py,
                    DynWinRTStruct::set_struct(bound, 0, empty_nested.bind(py)).unwrap_err(),
                );
                assert_mutation_in_progress(py, DynWinRTStruct::to_value(bound).unwrap_err());
                assert_mutation_in_progress(py, bound.get().release().unwrap_err());
            });

            resume.wait();
            assert_eq!(worker.join().unwrap(), succeed);

            Python::attach(|py| {
                let bound = outer.bind(py);
                assert!(!bound.get().is_mutating_flag());
                assert!(bound.get().is_agile_flag());
                assert_eq!(bound.get().get_i32(1).unwrap(), 21);
                bound.get().set_i32(1, 77).unwrap();
                assert_eq!(bound.get().get_i32(1).unwrap(), 77);
                let inner_after = DynWinRTStruct::get_struct(bound, 0).unwrap();
                assert_eq!(
                    inner_after.get().get_i32(1).unwrap(),
                    if succeed { 13 } else { 0 }
                );
                inner_after.get().release().unwrap();
                let as_val = DynWinRTStruct::to_value(bound).unwrap();
                as_val.get().release().unwrap();
                bound.get().release().unwrap();
                nested.get().release().unwrap();
                empty_nested.get().release().unwrap();
            });
        }
    }

    #[test]
    fn private_query_guard_releases_successful_qi_and_preserves_other_failures() {
        Python::initialize();
        Python::attach(|py| {
            let (object, counts) = QueryProbe::new();
            let value =
                Bound::new(py, DynWinRTValue::new(dynwinrt::WinRTValue::object(object))).unwrap();
            assert!(
                DynWinRTValue::_try_query_interface(&value, &WinGUID(QueryProbe::SUPPORTED))
                    .unwrap()
            );
            // 1 pin AddRef + 1 QueryInterface AddRef, both balanced on return.
            assert_eq!(counts.addrefs.load(Ordering::SeqCst), 2);
            assert_eq!(counts.releases.load(Ordering::SeqCst), 2);
            assert!(
                !DynWinRTValue::_try_query_interface(&value, &WinGUID(QueryProbe::UNKNOWN))
                    .unwrap()
            );
            let error = DynWinRTValue::_try_query_interface(&value, &WinGUID(QueryProbe::FAILURE))
                .unwrap_err();
            assert!(error.is_instance_of::<pyo3::exceptions::PyOSError>(py));
            assert_eq!(
                error
                    .value(py)
                    .getattr("winerror")
                    .unwrap()
                    .extract::<i32>()
                    .unwrap(),
                0x80004005u32 as i32
            );
            assert_eq!(counts.queries.load(Ordering::SeqCst), 3);
            assert_eq!(counts.addrefs.load(Ordering::SeqCst), 4);
            assert_eq!(counts.releases.load(Ordering::SeqCst), 4);

            for payload in [
                dynwinrt::WinRTValue::I32(5),
                dynwinrt::WinRTValue::HString("scalar".into()),
                dynwinrt::WinRTValue::Null,
                dynwinrt::WinRTValue::RawPtr(std::ptr::null_mut()),
            ] {
                let candidate = Bound::new(py, DynWinRTValue::new(payload)).unwrap();
                assert!(
                    !DynWinRTValue::_try_query_interface(
                        &candidate,
                        &WinGUID(QueryProbe::SUPPORTED)
                    )
                    .unwrap()
                );
            }
            assert_eq!(counts.queries.load(Ordering::SeqCst), 3);

            value.get().release().unwrap();
            assert_eq!(counts.releases.load(Ordering::SeqCst), 5);
            let released =
                DynWinRTValue::_try_query_interface(&value, &WinGUID(QueryProbe::SUPPORTED))
                    .unwrap_err();
            assert!(released.is_instance_of::<PyRuntimeError>(py));
            assert!(released.to_string().contains("released"));
        });
    }

    #[test]
    fn detached_invocation_releases_the_gil_on_the_same_native_thread() {
        use dynwinrt::{
            WinRtImplementation, WinRtImplementationPlan, WinRtInterfaceDefinition,
            WinRtMethodDefinition, WinRtThreadingPolicy,
        };
        use std::sync::Mutex;

        Python::initialize();
        Python::attach(|py| {
            let table = dynwinrt::MetadataTable::new();
            let iid = GUID::from_u128(0x96369f54_8eb6_48f0_abce_c1b211e627c3);
            let signature = dynwinrt::MethodSignature::new(&table).add_out(table.hstring());
            let interface = table
                .register_interface("Windows.Foundation.IStringable", iid)
                .add_method("ToString", signature.clone());
            let plan = WinRtImplementationPlan::new(
                vec![WinRtInterfaceDefinition {
                    name: "Windows.Foundation.IStringable".into(),
                    interface_type: interface.clone(),
                    required_iids: vec![],
                    methods: vec![WinRtMethodDefinition {
                        name: "ToString".into(),
                        vtable_index: 6,
                        signature,
                    }],
                }],
                WinRtThreadingPolicy::OwnerThread,
            )
            .unwrap();
            let observed = Arc::new(Mutex::new(Vec::new()));
            let callback_observed = observed.clone();
            let owner = WinRtImplementation::new(
                plan,
                Arc::new(move |_, slot, args| {
                    assert_eq!(slot, 6);
                    assert!(args.is_empty());
                    // Observe the native boundary before a Python handler's
                    // Python::attach would reacquire the GIL and mask its state.
                    let gil = i32::from(python_gil_held());
                    callback_observed
                        .lock()
                        .unwrap()
                        .push((gil, std::thread::current().id()));
                    Ok(vec![dynwinrt::WinRTValue::HString(
                        "native observer".into(),
                    )])
                }),
                None,
            )
            .unwrap();
            let receiver = Bound::new(
                py,
                DynWinRTValue::new(owner.to_value().unwrap().cast(&iid).unwrap()),
            )
            .unwrap();
            let method = DynWinRTMethodHandle(interface.method(6).unwrap());
            let direct = method.invoke(py, &receiver, vec![]).unwrap();
            let detached = method.invoke_detached(py, &receiver, vec![]).unwrap();
            let all = method.invoke_all(py, &receiver, vec![]).unwrap();
            let fast_str = method.get_string(py, &receiver).unwrap();
            let call0 =
                DynWinRTValue::call_0(&receiver, 6, &DynWinRTType(table.hstring())).unwrap();
            let call_general =
                DynWinRTValue::call(&receiver, 6, &DynWinRTType(table.hstring()), vec![], vec![])
                    .unwrap();
            for result in [&direct, &detached, &all[0], &call0, &call_general] {
                assert!(matches!(
                    result.get().native_value_clone(),
                    dynwinrt::WinRTValue::HString(value) if value == "native observer"
                ));
            }
            assert_eq!(fast_str, "native observer");

            let invalid_receiver =
                Bound::new(py, DynWinRTValue::new(dynwinrt::WinRTValue::I32(0))).unwrap();
            let invalid = method
                .invoke_detached(py, &invalid_receiver, vec![])
                .err()
                .expect("non-object receiver must be rejected");
            assert!(invalid.is_instance_of::<PyRuntimeError>(py));
            assert!(invalid.to_string().contains("requires an Object value"));
            let thread = std::thread::current().id();
            assert_eq!(*observed.lock().unwrap(), vec![(0, thread); 6]);
            owner.dispose().unwrap();
        });
    }

    #[test]
    fn all_synchronous_winrt_entry_points_release_the_gil_on_the_same_thread() {
        use dynwinrt::{
            WinRtImplementation, WinRtImplementationPlan, WinRtInterfaceDefinition,
            WinRtMethodDefinition, WinRtThreadingPolicy,
        };

        #[repr(C)]
        struct GilDelegateVtbl {
            base: windows::core::IUnknown_Vtbl,
            invoke: unsafe extern "system" fn(*mut c_void, i32, *mut i32) -> windows::core::HRESULT,
        }

        #[repr(C)]
        struct GilProbe {
            vtable: *const GilDelegateVtbl,
            references: AtomicU32,
            delegate_iid: GUID,
            observed: Arc<Mutex<Vec<(&'static str, i32, ThreadId)>>>,
        }

        impl GilProbe {
            const DELEGATE_IID: GUID = GUID::from_u128(0x4128a6c0_93b1_4b5e_8f42_1234567890ab);
            const VTABLE: GilDelegateVtbl = GilDelegateVtbl {
                base: windows::core::IUnknown_Vtbl {
                    QueryInterface: Self::query,
                    AddRef: Self::add_ref,
                    Release: Self::release,
                },
                invoke: Self::invoke,
            };

            fn new(observed: Arc<Mutex<Vec<(&'static str, i32, ThreadId)>>>) -> IUnknown {
                let object = Box::new(Self {
                    vtable: &Self::VTABLE,
                    references: AtomicU32::new(1),
                    delegate_iid: Self::DELEGATE_IID,
                    observed,
                });
                unsafe { IUnknown::from_raw(Box::into_raw(object).cast()) }
            }

            unsafe extern "system" fn query(
                this: *mut c_void,
                iid: *const GUID,
                result: *mut *mut c_void,
            ) -> windows::core::HRESULT {
                let probe = unsafe { &*this.cast::<Self>() };
                let gil = i32::from(python_gil_held());
                probe
                    .observed
                    .lock()
                    .unwrap()
                    .push(("qi", gil, thread::current().id()));
                unsafe { *result = std::ptr::null_mut() };
                let requested = unsafe { *iid };
                if requested == IUnknown::IID
                    || requested == IInspectable::IID
                    || requested == probe.delegate_iid
                {
                    unsafe { *result = this };
                    unsafe { Self::add_ref(this) };
                    windows::core::HRESULT(0)
                } else {
                    windows::Win32::Foundation::E_NOINTERFACE
                }
            }

            unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
                let probe = unsafe { &*this.cast::<Self>() };
                probe.references.fetch_add(1, Ordering::SeqCst) + 1
            }

            unsafe extern "system" fn release(this: *mut c_void) -> u32 {
                let probe = unsafe { &*this.cast::<Self>() };
                let remaining = probe.references.fetch_sub(1, Ordering::SeqCst) - 1;
                if remaining == 0 {
                    unsafe { drop(Box::from_raw(this.cast::<Self>())) };
                }
                remaining
            }

            unsafe extern "system" fn invoke(
                this: *mut c_void,
                input: i32,
                output: *mut i32,
            ) -> windows::core::HRESULT {
                let probe = unsafe { &*this.cast::<Self>() };
                let gil = i32::from(python_gil_held());
                probe.observed.lock().unwrap().push((
                    "delegate_invoke",
                    gil,
                    thread::current().id(),
                ));
                unsafe { *output = input + 1 };
                windows::core::HRESULT(0)
            }
        }

        Python::initialize();
        Python::attach(|py| {
            let table = dynwinrt::MetadataTable::new();
            let iid = GUID::from_u128(0x7412b83e_5a4f_4e11_9c62_887766554433);
            let sig_i32 = dynwinrt::MethodSignature::new(&table).add_out(table.i32_type());
            let sig_bool = dynwinrt::MethodSignature::new(&table).add_out(table.bool_type());
            let sig_obj = dynwinrt::MethodSignature::new(&table).add_out(table.object());
            let sig_hstr = dynwinrt::MethodSignature::new(&table)
                .add_in(table.hstring())
                .add_out(table.hstring());
            let sig_echo_i32 = dynwinrt::MethodSignature::new(&table)
                .add_in(table.i32_type())
                .add_out(table.i32_type());
            let sig_multi = dynwinrt::MethodSignature::new(&table)
                .add_out(table.i32_type())
                .add_out(table.hstring());
            let interface = table
                .register_interface("Tests.IGilProbeMethods", iid)
                .add_method("GetI32", sig_i32.clone())
                .add_method("GetBool", sig_bool.clone())
                .add_method("GetObj", sig_obj.clone())
                .add_method("EchoString", sig_hstr.clone())
                .add_method("EchoI32", sig_echo_i32.clone())
                .add_method("MultiOut", sig_multi.clone());
            let plan = WinRtImplementationPlan::new(
                vec![WinRtInterfaceDefinition {
                    name: "Tests.IGilProbeMethods".into(),
                    interface_type: interface.clone(),
                    required_iids: vec![],
                    methods: vec![
                        WinRtMethodDefinition {
                            name: "GetI32".into(),
                            vtable_index: 6,
                            signature: sig_i32,
                        },
                        WinRtMethodDefinition {
                            name: "GetBool".into(),
                            vtable_index: 7,
                            signature: sig_bool,
                        },
                        WinRtMethodDefinition {
                            name: "GetObj".into(),
                            vtable_index: 8,
                            signature: sig_obj,
                        },
                        WinRtMethodDefinition {
                            name: "EchoString".into(),
                            vtable_index: 9,
                            signature: sig_hstr,
                        },
                        WinRtMethodDefinition {
                            name: "EchoI32".into(),
                            vtable_index: 10,
                            signature: sig_echo_i32,
                        },
                        WinRtMethodDefinition {
                            name: "MultiOut".into(),
                            vtable_index: 11,
                            signature: sig_multi,
                        },
                    ],
                }],
                WinRtThreadingPolicy::OwnerThread,
            )
            .unwrap();

            let observed = Arc::new(Mutex::new(Vec::new()));
            let callback_observed = observed.clone();
            let owner = WinRtImplementation::new(
                plan,
                Arc::new(move |_, slot, args| {
                    let gil = i32::from(python_gil_held());
                    callback_observed
                        .lock()
                        .unwrap()
                        .push(("method", gil, thread::current().id()));
                    match slot {
                        6 => Ok(vec![dynwinrt::WinRTValue::I32(42)]),
                        7 => Ok(vec![dynwinrt::WinRTValue::Bool(true)]),
                        8 => Ok(vec![dynwinrt::WinRTValue::Null]),
                        9 => Ok(vec![args[0].clone()]),
                        10 => Ok(vec![dynwinrt::WinRTValue::I32(
                            args[0].as_i32().unwrap() + 10,
                        )]),
                        11 => Ok(vec![
                            dynwinrt::WinRTValue::I32(7),
                            dynwinrt::WinRTValue::HString("pair".into()),
                        ]),
                        _ => unreachable!(),
                    }
                }),
                None,
            )
            .unwrap();
            let receiver = Bound::new(
                py,
                DynWinRTValue::new(owner.to_value().unwrap().cast(&iid).unwrap()),
            )
            .unwrap();

            assert_eq!(
                DynWinRTMethodHandle(interface.method(6).unwrap())
                    .get_i32(py, &receiver)
                    .unwrap(),
                42
            );
            assert!(
                DynWinRTMethodHandle(interface.method(7).unwrap())
                    .get_bool(py, &receiver)
                    .unwrap()
            );
            assert!(
                DynWinRTMethodHandle(interface.method(8).unwrap())
                    .get_obj(py, &receiver)
                    .unwrap()
                    .borrow(py)
                    .is_null()
            );
            assert_eq!(
                DynWinRTMethodHandle(interface.method(9).unwrap())
                    .invoke_hstring(py, &receiver, &PyString::new(py, "hello"))
                    .unwrap()
                    .borrow(py)
                    .to_string(py)
                    .unwrap(),
                "hello"
            );
            assert_eq!(
                DynWinRTMethodHandle(interface.method(10).unwrap())
                    .invoke_i32(py, &receiver, 5)
                    .unwrap()
                    .borrow(py)
                    .to_number()
                    .unwrap(),
                15
            );
            let multi = DynWinRTMethodHandle(interface.method(11).unwrap())
                .invoke_all(py, &receiver, vec![])
                .unwrap();
            assert_eq!(multi[0].borrow(py).to_number().unwrap(), 7);
            assert_eq!(multi[1].borrow(py).to_string(py).unwrap(), "pair");

            let arg = Bound::new(
                py,
                DynWinRTValue::new(dynwinrt::WinRTValue::HString("via-call1".into())),
            )
            .unwrap();
            assert_eq!(
                DynWinRTValue::call_1(&receiver, 9, &DynWinRTType(table.hstring()), &arg)
                    .unwrap()
                    .borrow(py)
                    .to_string(py)
                    .unwrap(),
                "via-call1"
            );

            // Probe QI (cast, _try_query_interface, identity_raw), delegate invoke, and unbox_object.
            let probe_obj = GilProbe::new(observed.clone());
            let probe_val = Bound::new(
                py,
                DynWinRTValue::new(dynwinrt::WinRTValue::object(probe_obj)),
            )
            .unwrap();
            let casted = DynWinRTValue::cast(&probe_val, &WinGUID(GilProbe::DELEGATE_IID)).unwrap();
            assert!(
                DynWinRTValue::_try_query_interface(&probe_val, &WinGUID(GilProbe::DELEGATE_IID))
                    .unwrap()
            );
            assert!(DynWinRTValue::identity_raw(&probe_val).unwrap() != 0);
            let del_sig = DynWinRTMethodSig(
                dynwinrt::MethodSignature::new(&*TABLE)
                    .add_in(TABLE.i32_type())
                    .add_out(TABLE.i32_type()),
            );
            let del_arg = Py::new(py, DynWinRTValue::from_i32(99)).unwrap();
            let del_out = DynWinRTValue::invoke_delegate(
                casted.bind(py),
                &WinGUID(GilProbe::DELEGATE_IID),
                &del_sig,
                vec![del_arg],
            )
            .unwrap();
            assert_eq!(del_out[0].borrow(py).to_number().unwrap(), 100);

            // unbox_object QIs IPropertyValue while detached (returns probe unchanged on E_NOINTERFACE),
            // and InspectableArray boxing/unboxing QIs IInspectable, IPropertyValue, and IAgileObject
            // while detached.
            let native_mod = py.import("dynwinrt.dynwinrt").unwrap_or_else(|_| {
                initialize_embedded_binding(py);
                py.import("dynwinrt.dynwinrt").unwrap()
            });
            let unboxed =
                crate::object_value::unbox_object(&native_mod, probe_val.as_any(), false).unwrap();
            assert!(unboxed.bind(py).is(&probe_val));
            unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.unwrap();
            let items = pyo3::types::PyList::new(py, [probe_val.as_any()]).unwrap();
            let prop_type = windows::Foundation::PropertyType::InspectableArray
                .0
                .into_pyobject(py)
                .unwrap();
            let boxed_array = crate::object_value::to_winrt_object(
                &native_mod,
                items.as_any(),
                Some(prop_type.as_any()),
            )
            .unwrap();
            let unboxed_array =
                crate::object_value::unbox_object(&native_mod, boxed_array.bind(py), false)
                    .unwrap();
            assert_eq!(unboxed_array.bind(py).len().unwrap(), 1);
            drop(unboxed_array);
            boxed_array
                .bind(py)
                .cast::<DynWinRTValue>()
                .unwrap()
                .get()
                .release()
                .unwrap();
            unsafe { windows::Win32::System::WinRT::RoUninitialize() };

            // tracked_native_array / tracked_native_struct probe IAgileObject while detached.
            let probe_iunk = probe_val.get().native_value_clone().as_object().unwrap();
            let array_val = Bound::new(
                py,
                DynWinRTValue::new(dynwinrt::WinRTValue::Array(
                    dynwinrt::ArrayData::from_values(
                        table.object(),
                        &[dynwinrt::WinRTValue::object(probe_iunk.clone())],
                    ),
                )),
            )
            .unwrap();
            let before_array = observed.lock().unwrap().len();
            let extracted_array = DynWinRTValue::as_array(&array_val).unwrap();
            assert!(observed.lock().unwrap().len() > before_array);
            extracted_array.get().release().unwrap();

            let struct_type = table.struct_type("Tests.GilProbeStruct", &[table.object()]);
            let mut struct_data = struct_type.default_value();
            let before_setup = observed.lock().unwrap().len();
            struct_data.set_field_object(0, Some(&probe_iunk)).unwrap();
            // Discard the QI performed by raw Rust test setup above.
            observed.lock().unwrap().truncate(before_setup);
            let struct_val = Bound::new(
                py,
                DynWinRTValue::new(dynwinrt::WinRTValue::Struct(struct_data)),
            )
            .unwrap();
            let extracted_struct = DynWinRTValue::as_struct(&struct_val).unwrap();
            assert!(observed.lock().unwrap().len() > before_setup);
            extracted_struct.get().release().unwrap();

            // Container / array / struct entry points detach COM QI & IAgileObject checks.
            let probe_py = probe_val.clone().unbind();
            let obj_type = DynWinRTType(TABLE.object());
            let key_type = DynWinRTType(TABLE.hstring());

            let before = observed.lock().unwrap().len();
            let vec_val =
                DynWinRTValue::create_vector(py, vec![probe_py.clone_ref(py)], &obj_type).unwrap();
            assert!(observed.lock().unwrap().len() > before);
            vec_val.get().release().unwrap();

            let before = observed.lock().unwrap().len();
            let map_key = Py::new(
                py,
                DynWinRTValue::from_hstring(&PyString::new(py, "k")).unwrap(),
            )
            .unwrap();
            let map_val = DynWinRTValue::create_map(
                py,
                vec![map_key],
                vec![probe_py.clone_ref(py)],
                &key_type,
                &obj_type,
            )
            .unwrap();
            assert!(observed.lock().unwrap().len() > before);
            map_val.get().release().unwrap();

            let before = observed.lock().unwrap().len();
            let built_array =
                DynWinRTArray::from_values(py, vec![probe_py.clone_ref(py)], &obj_type).unwrap();
            assert!(observed.lock().unwrap().len() > before);
            let before = observed.lock().unwrap().len();
            let got_elem = DynWinRTArray::get(built_array.bind(py), 0).unwrap();
            assert!(observed.lock().unwrap().len() > before);
            got_elem.get().release().unwrap();
            let before = observed.lock().unwrap().len();
            let all_elems = DynWinRTArray::to_values(built_array.bind(py)).unwrap();
            assert!(observed.lock().unwrap().len() > before);
            for elem in all_elems {
                elem.get().release().unwrap();
            }
            let before = observed.lock().unwrap().len();
            let arr_as_val = DynWinRTArray::to_value(built_array.bind(py)).unwrap();
            assert!(observed.lock().unwrap().len() > before);
            arr_as_val.get().release().unwrap();
            built_array.get().release().unwrap();

            let struct_py_type =
                DynWinRTType(TABLE.struct_type("Tests.GilProbeObjStruct", &[TABLE.object()]));
            let outer_py_type = DynWinRTType(
                TABLE.struct_type("Tests.GilProbeOuterStruct", &[struct_py_type.0.clone()]),
            );
            let s = DynWinRTStruct::create(py, &struct_py_type).unwrap();
            let before = observed.lock().unwrap().len();
            DynWinRTStruct::set_object(s.bind(py), 0, &probe_val).unwrap();
            assert!(observed.lock().unwrap().len() > before);
            let before = observed.lock().unwrap().len();
            let got_obj = DynWinRTStruct::get_object(s.bind(py), 0).unwrap();
            assert!(observed.lock().unwrap().len() > before);
            got_obj.get().release().unwrap();
            let before = observed.lock().unwrap().len();
            let s_as_val = DynWinRTStruct::to_value(s.bind(py)).unwrap();
            assert!(observed.lock().unwrap().len() > before);
            s_as_val.get().release().unwrap();

            let outer_s = DynWinRTStruct::create(py, &outer_py_type).unwrap();
            let before = observed.lock().unwrap().len();
            DynWinRTStruct::set_struct(outer_s.bind(py), 0, s.bind(py)).unwrap();
            assert!(observed.lock().unwrap().len() > before);
            outer_s.get().release().unwrap();
            s.get().release().unwrap();

            let caller_thread = thread::current().id();
            let events = observed.lock().unwrap();
            assert!(
                events.len() >= 12,
                "expected all entry points to record GIL state: {events:?}"
            );
            for &(kind, gil, tid) in events.iter() {
                assert_eq!(
                    gil, 0,
                    "entry point '{kind}' executed native COM/WinRT code while holding the Python GIL"
                );
                assert_eq!(
                    tid, caller_thread,
                    "entry point '{kind}' did not stay on the caller's native OS thread"
                );
            }
            owner.dispose().unwrap();
        });
    }

    #[test]
    fn cross_thread_native_to_python_callback_does_not_deadlock() {
        use dynwinrt::{
            WinRtImplementation, WinRtImplementationPlan, WinRtInterfaceDefinition,
            WinRtMethodDefinition, WinRtThreadingPolicy,
        };

        fn invoke_python_callback_from_worker_thread(delegate: &dynwinrt::WinRTValue) {
            let worker_delegate = delegate.clone();
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let handle = thread::spawn(move || {
                let hr = unsafe { invoke_delegate(&worker_delegate) };
                let _ = done_tx.send(hr);
            });
            let hr = done_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("GIL deadlock: cross-thread native-to-Python callback timed out");
            handle.join().unwrap();
            assert_eq!(hr, windows::core::HRESULT(0));
        }

        #[repr(C)]
        struct BlockingDelegateVtbl {
            base: windows::core::IUnknown_Vtbl,
            invoke: unsafe extern "system" fn(*mut c_void, *mut i32) -> windows::core::HRESULT,
        }

        #[repr(C)]
        struct BlockingProbe {
            vtable: *const BlockingDelegateVtbl,
            references: AtomicU32,
            delegate: dynwinrt::WinRTValue,
        }

        impl BlockingProbe {
            const DELEGATE_IID: GUID = GUID::from_u128(0x9a8b7c6d_5e4f_4321_9876_fedcba098765);
            const VTABLE: BlockingDelegateVtbl = BlockingDelegateVtbl {
                base: windows::core::IUnknown_Vtbl {
                    QueryInterface: Self::query,
                    AddRef: Self::add_ref,
                    Release: Self::release,
                },
                invoke: Self::invoke,
            };

            fn new(delegate: dynwinrt::WinRTValue) -> IUnknown {
                let object = Box::new(Self {
                    vtable: &Self::VTABLE,
                    references: AtomicU32::new(1),
                    delegate,
                });
                unsafe { IUnknown::from_raw(Box::into_raw(object).cast()) }
            }

            unsafe extern "system" fn query(
                this: *mut c_void,
                iid: *const GUID,
                result: *mut *mut c_void,
            ) -> windows::core::HRESULT {
                let probe = unsafe { &*this.cast::<Self>() };
                let requested = unsafe { *iid };
                if requested == Self::DELEGATE_IID {
                    invoke_python_callback_from_worker_thread(&probe.delegate);
                    unsafe { *result = this };
                    unsafe { Self::add_ref(this) };
                    windows::core::HRESULT(0)
                } else if requested == IUnknown::IID {
                    unsafe { *result = this };
                    unsafe { Self::add_ref(this) };
                    windows::core::HRESULT(0)
                } else {
                    unsafe { *result = std::ptr::null_mut() };
                    windows::Win32::Foundation::E_NOINTERFACE
                }
            }

            unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
                let probe = unsafe { &*this.cast::<Self>() };
                probe.references.fetch_add(1, Ordering::SeqCst) + 1
            }

            unsafe extern "system" fn release(this: *mut c_void) -> u32 {
                let probe = unsafe { &*this.cast::<Self>() };
                let remaining = probe.references.fetch_sub(1, Ordering::SeqCst) - 1;
                if remaining == 0 {
                    unsafe { drop(Box::from_raw(this.cast::<Self>())) };
                }
                remaining
            }

            unsafe extern "system" fn invoke(
                this: *mut c_void,
                output: *mut i32,
            ) -> windows::core::HRESULT {
                let probe = unsafe { &*this.cast::<Self>() };
                invoke_python_callback_from_worker_thread(&probe.delegate);
                unsafe { *output = 777 };
                windows::core::HRESULT(0)
            }
        }

        Python::initialize();
        Python::attach(|py| {
            let locals = PyDict::new(py);
            py.run(
                c"hits = []\ndef on_callback():\n    hits.append(1)\n",
                Some(&locals),
                Some(&locals),
            )
            .unwrap();
            let py_callback = locals.get_item("on_callback").unwrap().unwrap().unbind();
            let delegate_iid = GUID::from_u128(0x6e4f3d2c_1b0a_4f8e_9d7c_6b5a49382716);
            let delegate = create_python_delegate(delegate_iid, Vec::new(), py_callback).unwrap();

            let table = dynwinrt::MetadataTable::new();
            let iid = GUID::from_u128(0x55443322_1100_4abc_8def_0123456789ab);
            let sig_str = dynwinrt::MethodSignature::new(&table).add_out(table.hstring());
            let sig_i32 = dynwinrt::MethodSignature::new(&table).add_out(table.i32_type());
            let sig_bool = dynwinrt::MethodSignature::new(&table).add_out(table.bool_type());
            let sig_obj = dynwinrt::MethodSignature::new(&table).add_out(table.object());
            let sig_hstr_in = dynwinrt::MethodSignature::new(&table)
                .add_in(table.hstring())
                .add_out(table.hstring());
            let sig_i32_in = dynwinrt::MethodSignature::new(&table)
                .add_in(table.i32_type())
                .add_out(table.i32_type());
            let sig_multi = dynwinrt::MethodSignature::new(&table)
                .add_out(table.i32_type())
                .add_out(table.hstring());
            let interface = table
                .register_interface("Tests.ICrossThreadCallbackDeadlock", iid)
                .add_method("GetString", sig_str.clone())
                .add_method("GetI32", sig_i32.clone())
                .add_method("GetBool", sig_bool.clone())
                .add_method("GetObj", sig_obj.clone())
                .add_method("EchoString", sig_hstr_in.clone())
                .add_method("EchoI32", sig_i32_in.clone())
                .add_method("MultiOut", sig_multi.clone());
            let plan = WinRtImplementationPlan::new(
                vec![WinRtInterfaceDefinition {
                    name: "Tests.ICrossThreadCallbackDeadlock".into(),
                    interface_type: interface.clone(),
                    required_iids: vec![],
                    methods: vec![
                        WinRtMethodDefinition {
                            name: "GetString".into(),
                            vtable_index: 6,
                            signature: sig_str,
                        },
                        WinRtMethodDefinition {
                            name: "GetI32".into(),
                            vtable_index: 7,
                            signature: sig_i32,
                        },
                        WinRtMethodDefinition {
                            name: "GetBool".into(),
                            vtable_index: 8,
                            signature: sig_bool,
                        },
                        WinRtMethodDefinition {
                            name: "GetObj".into(),
                            vtable_index: 9,
                            signature: sig_obj,
                        },
                        WinRtMethodDefinition {
                            name: "EchoString".into(),
                            vtable_index: 10,
                            signature: sig_hstr_in,
                        },
                        WinRtMethodDefinition {
                            name: "EchoI32".into(),
                            vtable_index: 11,
                            signature: sig_i32_in,
                        },
                        WinRtMethodDefinition {
                            name: "MultiOut".into(),
                            vtable_index: 12,
                            signature: sig_multi,
                        },
                    ],
                }],
                WinRtThreadingPolicy::OwnerThread,
            )
            .unwrap();

            let worker_delegate = delegate.clone();
            let owner = WinRtImplementation::new(
                plan,
                Arc::new(move |_, slot, args| {
                    invoke_python_callback_from_worker_thread(&worker_delegate);
                    match slot {
                        6 => Ok(vec![dynwinrt::WinRTValue::HString("ok".into())]),
                        7 => Ok(vec![dynwinrt::WinRTValue::I32(123)]),
                        8 => Ok(vec![dynwinrt::WinRTValue::Bool(true)]),
                        9 => Ok(vec![dynwinrt::WinRTValue::Null]),
                        10 => Ok(vec![args[0].clone()]),
                        11 => Ok(vec![args[0].clone()]),
                        12 => Ok(vec![
                            dynwinrt::WinRTValue::I32(9),
                            dynwinrt::WinRTValue::HString("multi".into()),
                        ]),
                        _ => unreachable!(),
                    }
                }),
                None,
            )
            .unwrap();
            let receiver = Bound::new(
                py,
                DynWinRTValue::new(owner.to_value().unwrap().cast(&iid).unwrap()),
            )
            .unwrap();

            // 1. invoke(), invoke_detached(), invoke_all()
            assert_eq!(
                DynWinRTMethodHandle(interface.method(6).unwrap())
                    .invoke(py, &receiver, vec![])
                    .unwrap()
                    .borrow(py)
                    .to_string(py)
                    .unwrap(),
                "ok"
            );
            assert_eq!(
                DynWinRTMethodHandle(interface.method(6).unwrap())
                    .invoke_detached(py, &receiver, vec![])
                    .unwrap()
                    .borrow(py)
                    .to_string(py)
                    .unwrap(),
                "ok"
            );
            assert_eq!(
                DynWinRTMethodHandle(interface.method(12).unwrap())
                    .invoke_all(py, &receiver, vec![])
                    .unwrap()
                    .len(),
                2
            );
            // 2. Typed fast paths
            assert_eq!(
                DynWinRTMethodHandle(interface.method(6).unwrap())
                    .get_string(py, &receiver)
                    .unwrap(),
                "ok"
            );
            assert_eq!(
                DynWinRTMethodHandle(interface.method(7).unwrap())
                    .get_i32(py, &receiver)
                    .unwrap(),
                123
            );
            assert!(
                DynWinRTMethodHandle(interface.method(8).unwrap())
                    .get_bool(py, &receiver)
                    .unwrap()
            );
            assert!(
                DynWinRTMethodHandle(interface.method(9).unwrap())
                    .get_obj(py, &receiver)
                    .unwrap()
                    .borrow(py)
                    .is_null()
            );
            assert_eq!(
                DynWinRTMethodHandle(interface.method(10).unwrap())
                    .invoke_hstring(py, &receiver, &PyString::new(py, "hi"))
                    .unwrap()
                    .borrow(py)
                    .to_string(py)
                    .unwrap(),
                "hi"
            );
            assert_eq!(
                DynWinRTMethodHandle(interface.method(11).unwrap())
                    .invoke_i32(py, &receiver, 55)
                    .unwrap()
                    .borrow(py)
                    .to_number()
                    .unwrap(),
                55
            );
            // 3. call_0 / call_1 / call
            assert_eq!(
                DynWinRTValue::call_0(&receiver, 6, &DynWinRTType(table.hstring()))
                    .unwrap()
                    .borrow(py)
                    .to_string(py)
                    .unwrap(),
                "ok"
            );
            let call1_arg = Bound::new(py, DynWinRTValue::from_i32(88)).unwrap();
            assert_eq!(
                DynWinRTValue::call_1(&receiver, 11, &DynWinRTType(table.i32_type()), &call1_arg)
                    .unwrap()
                    .borrow(py)
                    .to_number()
                    .unwrap(),
                88
            );
            assert_eq!(
                DynWinRTValue::call(&receiver, 6, &DynWinRTType(table.hstring()), vec![], vec![])
                    .unwrap()
                    .borrow(py)
                    .to_string(py)
                    .unwrap(),
                "ok"
            );

            // 4. cast(), _try_query_interface(), and DynWinRTDelegateMethod::invoke()
            let probe = Bound::new(
                py,
                DynWinRTValue::new(dynwinrt::WinRTValue::object(BlockingProbe::new(delegate))),
            )
            .unwrap();
            let casted =
                DynWinRTValue::cast(&probe, &WinGUID(BlockingProbe::DELEGATE_IID)).unwrap();
            assert!(
                DynWinRTValue::_try_query_interface(&probe, &WinGUID(BlockingProbe::DELEGATE_IID))
                    .unwrap()
            );
            let del_sig = DynWinRTMethodSig(
                dynwinrt::MethodSignature::new(&*TABLE).add_out(TABLE.i32_type()),
            );
            let del_results = DynWinRTValue::invoke_delegate(
                casted.bind(py),
                &WinGUID(BlockingProbe::DELEGATE_IID),
                &del_sig,
                vec![],
            )
            .unwrap();
            assert_eq!(del_results[0].borrow(py).to_number().unwrap(), 777);

            // 12 method calls + cast (1) + _try_query_interface (1) + invoke_delegate (QI + Invoke = 2) = 16
            let hits = locals.get_item("hits").unwrap().unwrap().len().unwrap();
            assert_eq!(hits, 16);
            owner.dispose().unwrap();
        });
    }

    #[test]
    fn python_delegate_reports_unraisable_callback_errors() {
        let _serial = crate::errors::UNRAISABLE_HOOK_TEST_LOCK.lock().unwrap();
        Python::initialize();
        Python::attach(|py| {
            let locals = PyDict::new(py);
            py.run(
                c"captured = []\ndef hook(args):\n    captured.append(args)\ndef success():\n    pass\ndef failure():\n    raise RuntimeError('callback failed')",
                Some(&locals),
                Some(&locals),
            )
            .unwrap();

            let sys = py.import("sys").unwrap();
            let original_hook = sys.getattr("unraisablehook").unwrap().unbind();
            sys.setattr("unraisablehook", locals.get_item("hook").unwrap().unwrap())
                .unwrap();

            let test_iid = GUID::from_u128(0x4b120286_99f3_4c2a_8e4f_1b9f4e6a9c01);
            let success = create_python_delegate(
                test_iid,
                Vec::new(),
                locals.get_item("success").unwrap().unwrap().unbind(),
            )
            .unwrap();
            let failure = create_python_delegate(
                test_iid,
                Vec::new(),
                locals
                    .get_item("failure")
                    .unwrap()
                    .unwrap()
                    .clone()
                    .unbind(),
            )
            .unwrap();
            let cross_thread_failure = create_python_delegate(
                test_iid,
                Vec::new(),
                locals.get_item("failure").unwrap().unwrap().unbind(),
            )
            .unwrap();

            let success_result = unsafe { invoke_delegate(&success) };
            let failure_result = unsafe { invoke_delegate(&failure) };
            let cross_thread_result = py.detach(|| {
                std::thread::spawn(move || unsafe { invoke_delegate(&cross_thread_failure) })
                    .join()
                    .unwrap()
            });
            sys.setattr("unraisablehook", original_hook).unwrap();

            assert_eq!(success_result, windows::core::HRESULT(0));
            assert_eq!(failure_result, PYWINRT_E_UNRAISABLE_PYTHON_EXCEPTION);
            assert_eq!(cross_thread_result, PYWINRT_E_UNRAISABLE_PYTHON_EXCEPTION);
            let captured = locals
                .get_item("captured")
                .unwrap()
                .unwrap()
                .cast_into::<pyo3::types::PyList>()
                .unwrap();
            assert_eq!(captured.len(), 2);
            assert!(
                captured
                    .get_item(0)
                    .unwrap()
                    .getattr("exc_value")
                    .unwrap()
                    .is_instance_of::<pyo3::exceptions::PyRuntimeError>()
            );
        });
    }

    #[cfg(not(Py_GIL_DISABLED))]
    #[test]
    fn detached_gil_probes_do_not_wait_for_the_gil_holder() {
        use std::sync::mpsc;

        Python::initialize();
        Python::attach(|py| {
            assert!(python_gil_held());
            py.detach(|| {
                let (ready, held) = mpsc::channel();
                let (done, observed) = mpsc::channel();
                let holder = thread::spawn(move || {
                    Python::attach(|_| {
                        ready.send(()).unwrap();
                        // Bound the wait so a blocking probe fails instead of hanging the suite.
                        observed.recv_timeout(Duration::from_secs(5))
                    })
                });
                held.recv_timeout(Duration::from_secs(10)).unwrap();
                let probes = (python_gil_held(), python_gil_usable());
                let _ = done.send(probes);
                assert_eq!(holder.join().unwrap(), Ok((false, false)));
            });
        });
    }

    #[test]
    fn managed_native_owner_never_releases_com_on_foreign_thread_or_without_gil() {
        Python::initialize();

        for foreign in [false, true] {
            let (source, counts) = QueryProbe::new();
            let previous = MANAGED_APARTMENT_DEPTH.with(|depth| depth.replace(1));
            assert_eq!(previous, 0);
            let owned =
                DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false);
            MANAGED_APARTMENT_DEPTH.with(|depth| depth.set(previous));
            if foreign {
                std::thread::spawn(move || {
                    assert!(owned.release().is_err());
                    assert!(!owned.is_released());
                    drop(owned);
                })
                .join()
                .unwrap();
            } else {
                assert!(!python_gil_held());
                drop(owned);
            }
            assert_eq!(counts.releases.load(Ordering::SeqCst), 0);
            drop(source);
            assert_eq!(counts.releases.load(Ordering::SeqCst), 1);
            assert_eq!(counts.addrefs.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn no_gil_apartment_finalizer_retains_initialization_for_owner_thread_cleanup() {
        Python::initialize();
        std::thread::spawn(|| {
            assert!(!python_gil_held());
            let mut apartment = RoApartment::new(Some(1)).unwrap();
            apartment.initialize().unwrap();
            assert_eq!(managed_apartment_depth(), 1);
            drop(apartment);
            assert_eq!(managed_apartment_depth(), 1);
            // This Rust-only test has no initialized Python owner registry.
            unsafe { windows::Win32::System::WinRT::RoUninitialize() };
            MANAGED_APARTMENT_DEPTH.with(|depth| depth.set(0));
            assert_eq!(managed_apartment_depth(), 0);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn owner_drain_preserves_reentrant_initializations_and_failed_close() {
        Python::initialize();
        for apartment_type in [0, 1] {
            for fail_drain in [false, true] {
                thread::spawn(move || {
                    assert_eq!(managed_apartment_depth(), 0);
                    enter_managed_apartment(apartment_type).unwrap();
                    let result = leave_managed_apartment_with_drain("owner drain test", || {
                        enter_managed_apartment(apartment_type)?;
                        if fail_drain {
                            Err(PyRuntimeError::new_err(
                                "owner drain failed after initialization",
                            ))
                        } else {
                            Ok(())
                        }
                    });
                    assert_eq!(result.is_err(), fail_drain);
                    assert_eq!(managed_apartment_depth(), if fail_drain { 2 } else { 1 });
                    if fail_drain {
                        leave_managed_apartment_with_drain("owner drain test", || {
                            panic!("a non-final close must not drain owners")
                        })
                        .unwrap();
                        assert_eq!(managed_apartment_depth(), 1);
                    }
                    leave_managed_apartment_with_drain("owner drain test", || Ok(())).unwrap();
                    assert_eq!(managed_apartment_depth(), 0);
                    unsafe { RoInitialize(ro_init_type(1 - apartment_type)) }.unwrap();
                    unsafe { windows::Win32::System::WinRT::RoUninitialize() };
                })
                .join()
                .unwrap();
            }
        }
    }

    #[test]
    fn pending_retry_reserves_exact_lease_and_restores_after_reentrant_failure() {
        Python::initialize();
        for apartment_type in [0, 1] {
            for foreign in [false, true] {
                for fail_drain in [false, true] {
                    thread::spawn(move || {
                        let enqueue = |apartment_type| {
                            if foreign {
                                FOREIGN_DROPS.with(|owner| {
                                    lock_foreign_drops(&owner.0)
                                        .0
                                        .pending
                                        .push(PendingApartment {
                                            apartment_type,
                                            retry_cleanup: true,
                                        });
                                });
                            } else {
                                PENDING_APARTMENT_CLOSES.with(|state| {
                                    state.borrow_mut().push(apartment_type);
                                });
                            }
                        };
                        let pending_types = || {
                            if foreign {
                                FOREIGN_DROPS.with(|owner| {
                                    lock_foreign_drops(&owner.0)
                                        .0
                                        .pending
                                        .iter()
                                        .map(|pending| pending.apartment_type)
                                        .collect::<Vec<_>>()
                                })
                            } else {
                                PENDING_APARTMENT_CLOSES.with(|state| state.borrow().clone())
                            }
                        };
                        enter_managed_apartment(apartment_type).unwrap();
                        enqueue(apartment_type);
                        let new_type = if apartment_type == 1 { 7 } else { 0 };
                        let result = retry_pending_apartment_close_with_drain(|| {
                            assert!(
                                pending_types().is_empty(),
                                "the closing lease was not reserved"
                            );
                            assert!(RoApartment::recover_pending().is_err());
                            enter_managed_apartment(new_type)?;
                            enqueue(new_type);
                            assert!(
                                retry_pending_apartment_close_with_drain(|| {
                                    panic!("a nested retry must not consume another pending lease")
                                })
                                .is_err()
                            );
                            assert!(RoApartment::recover_pending().is_err());
                            if fail_drain {
                                Err(PyRuntimeError::new_err(
                                    "owner drain failed after initialization",
                                ))
                            } else {
                                Ok(())
                            }
                        });
                        assert_eq!(result.is_err(), fail_drain);
                        assert_eq!(managed_apartment_depth(), if fail_drain { 2 } else { 1 });
                        assert!(!PENDING_RETRY_IN_PROGRESS.with(Cell::get));
                        if fail_drain {
                            assert_eq!(
                                pending_types(),
                                if foreign {
                                    vec![apartment_type, new_type]
                                } else {
                                    vec![new_type, apartment_type]
                                }
                            );
                        } else {
                            assert_eq!(pending_types(), vec![new_type]);
                        }
                        for _ in 0..if fail_drain { 2 } else { 1 } {
                            retry_pending_apartment_close_with_drain(|| Ok(())).unwrap();
                        }
                        assert!(pending_types().is_empty());
                        assert!(RoApartment::recover_pending().is_err());
                        assert_eq!(managed_apartment_depth(), 0);
                        unsafe { RoInitialize(ro_init_type(1 - apartment_type)) }.unwrap();
                        unsafe { windows::Win32::System::WinRT::RoUninitialize() };
                    })
                    .join()
                    .unwrap();
                }
            }
        }
    }

    #[test]
    fn foreign_python_array_and_vector_inputs_reject_before_com_addref() {
        Python::initialize();
        let (source, counts) = QueryProbe::new();
        let (value, element_type, key_type) = Python::attach(|py| {
            (
                Py::new(
                    py,
                    DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false),
                )
                .unwrap(),
                Py::new(py, DynWinRTType(TABLE.interface(QueryProbe::SUPPORTED))).unwrap(),
                Py::new(py, DynWinRTType(TABLE.hstring())).unwrap(),
            )
        });
        let (value, element_type, key_type) = thread::spawn(move || {
            Python::attach(|py| {
                let module = PyModule::new(py, "native_input_probe").unwrap();
                module.add_class::<DynWinRTValue>().unwrap();
                module.add_class::<DynWinRTArray>().unwrap();
                module.add_class::<DynWinRTType>().unwrap();
                for name in ["from_values", "from_object_values"] {
                    let error = module
                        .getattr("DynWinRTArray")
                        .unwrap()
                        .call_method1(
                            name,
                            (vec![value.clone_ref(py)], element_type.clone_ref(py)),
                        )
                        .unwrap_err();
                    assert!(error.is_instance_of::<PyRuntimeError>(py));
                    assert!(error.to_string().contains("owning COM apartment thread"));
                }
                let error = module
                    .getattr("DynWinRTValue")
                    .unwrap()
                    .call_method1(
                        "create_vector",
                        (vec![value.clone_ref(py)], element_type.clone_ref(py)),
                    )
                    .unwrap_err();
                assert!(error.is_instance_of::<PyRuntimeError>(py));
                assert!(error.to_string().contains("owning COM apartment thread"));
                let error = module
                    .getattr("DynWinRTValue")
                    .unwrap()
                    .call_method1(
                        "create_vector_view",
                        (vec![value.clone_ref(py)], element_type.clone_ref(py)),
                    )
                    .unwrap_err();
                assert!(error.is_instance_of::<PyRuntimeError>(py));
                assert!(error.to_string().contains("owning COM apartment thread"));
                let key = Py::new(
                    py,
                    DynWinRTValue::new(dynwinrt::WinRTValue::HString("key".into())),
                )
                .unwrap();
                let error = module
                    .getattr("DynWinRTValue")
                    .unwrap()
                    .call_method1(
                        "create_map",
                        (
                            vec![key.clone_ref(py)],
                            vec![value.clone_ref(py)],
                            key_type.clone_ref(py),
                            element_type.clone_ref(py),
                        ),
                    )
                    .unwrap_err();
                assert!(error.is_instance_of::<PyRuntimeError>(py));
                assert!(error.to_string().contains("owning COM apartment thread"));
                let error = module
                    .getattr("DynWinRTValue")
                    .unwrap()
                    .call_method1(
                        "create_map_view",
                        (
                            vec![key],
                            vec![value.clone_ref(py)],
                            key_type.clone_ref(py),
                            element_type.clone_ref(py),
                        ),
                    )
                    .unwrap_err();
                assert!(error.is_instance_of::<PyRuntimeError>(py));
                assert!(error.to_string().contains("owning COM apartment thread"));
                let error =
                    native_outputs(py, "implementation callback", vec![value.clone_ref(py)])
                        .unwrap_err();
                assert!(error.is_instance_of::<PyRuntimeError>(py));
                assert!(error.to_string().contains("owning COM apartment thread"));
            });
            (value, element_type, key_type)
        })
        .join()
        .unwrap();
        assert_eq!(
            counts.wrong_thread_addrefs.load(Ordering::SeqCst),
            0,
            "a foreign Python argument was cloned before its thread check"
        );
        assert_eq!(counts.wrong_thread_releases.load(Ordering::SeqCst), 0);
        Python::attach(|_py| value.get().release().unwrap());
        drop((value, element_type, key_type, source));
    }

    #[test]
    fn empty_mutable_collections_stay_non_agile_and_block_foreign_thread_access_and_release() {
        Python::initialize();
        let (
            vec_val,
            pod_vec_val,
            map_val,
            agile_map_val,
            vec_cast,
            map_cast,
            vec_view,
            map_view,
            vec_iter,
            map_iter,
            managed_non_agile_cast,
        ) = Python::attach(|py| {
            let i32_type = DynWinRTType(TABLE.i32_type());
            let obj_type = DynWinRTType(TABLE.object());
            let key_type = DynWinRTType(TABLE.hstring());

            let vec_val = DynWinRTValue::create_vector(py, Vec::new(), &obj_type).unwrap();
            let pod_vec_val = DynWinRTValue::create_vector(py, Vec::new(), &i32_type).unwrap();
            let map_val =
                DynWinRTValue::create_map(py, Vec::new(), Vec::new(), &key_type, &obj_type)
                    .unwrap();
            let agile_map_val =
                DynWinRTValue::create_map(py, Vec::new(), Vec::new(), &key_type, &i32_type)
                    .unwrap();
            let direct_map_view =
                DynWinRTValue::create_map_view(py, Vec::new(), Vec::new(), &key_type, &obj_type)
                    .unwrap();
            let agile_direct_map_view =
                DynWinRTValue::create_map_view(py, Vec::new(), Vec::new(), &key_type, &i32_type)
                    .unwrap();
            let direct_vec_view =
                DynWinRTValue::create_vector_view(py, Vec::new(), &obj_type).unwrap();
            let agile_direct_vec_view =
                DynWinRTValue::create_vector_view(py, Vec::new(), &i32_type).unwrap();

            assert!(!vec_val.get().is_agile_flag());
            assert!(!pod_vec_val.get().is_agile_flag());
            assert!(!map_val.get().is_agile_flag());
            assert!(agile_map_val.get().is_agile_flag());
            assert!(!direct_map_view.get().is_agile_flag());
            assert!(agile_direct_map_view.get().is_agile_flag());
            assert!(!direct_vec_view.get().is_agile_flag());
            assert!(agile_direct_vec_view.get().is_agile_flag());

            let vec_iids = TABLE.vector_iids(&obj_type.0);
            let direct_vec_view_cast =
                DynWinRTValue::cast(direct_vec_view.bind(py), &WinGUID(vec_iids.vector_view))
                    .unwrap();
            assert!(!direct_vec_view_cast.get().is_agile_flag());
            assert!(
                DynWinRTValue::cast(direct_vec_view.bind(py), &WinGUID(vec_iids.vector)).is_err()
            );
            direct_vec_view_cast.get().release().unwrap();
            direct_vec_view.get().release().unwrap();
            agile_direct_vec_view.get().release().unwrap();

            let map_iids = TABLE.map_iids(&key_type.0, &obj_type.0);
            let direct_map_view_cast =
                DynWinRTValue::cast(direct_map_view.bind(py), &WinGUID(map_iids.map_view)).unwrap();
            assert!(!direct_map_view_cast.get().is_agile_flag());
            assert!(DynWinRTValue::cast(direct_map_view.bind(py), &WinGUID(map_iids.map)).is_err());
            direct_map_view_cast.get().release().unwrap();
            direct_map_view.get().release().unwrap();
            agile_direct_map_view.get().release().unwrap();

            // cast() on non-agile collections stays non-agile.
            let vec_cast =
                DynWinRTValue::cast(vec_val.bind(py), &WinGUID(vec_iids.vector)).unwrap();
            let map_cast = DynWinRTValue::cast(map_val.bind(py), &WinGUID(map_iids.map)).unwrap();
            assert!(!vec_cast.get().is_agile_flag());
            assert!(!map_cast.get().is_agile_flag());

            // Register local vtable signatures for GetView() and First().
            let local_table = dynwinrt::MetadataTable::new();
            let get_view_vec = local_table
                .register_interface("Tests.IVectorGetView", vec_iids.vector)
                .add_method("GetAt", dynwinrt::MethodSignature::new(&local_table)) // 6
                .add_method("get_Size", dynwinrt::MethodSignature::new(&local_table)) // 7
                .add_method(
                    "GetView",
                    dynwinrt::MethodSignature::new(&local_table).add_out(local_table.object()),
                ); // 8
            let first_iface = local_table
                .register_interface("Tests.IIterableFirst", vec_iids.iterable)
                .add_method(
                    "First",
                    dynwinrt::MethodSignature::new(&local_table).add_out(local_table.object()),
                ); // 6
            let get_view_map = local_table
                .register_interface("Tests.IMapGetView", map_iids.map)
                .add_method("Lookup", dynwinrt::MethodSignature::new(&local_table)) // 6
                .add_method("get_Size", dynwinrt::MethodSignature::new(&local_table)) // 7
                .add_method("HasKey", dynwinrt::MethodSignature::new(&local_table)) // 8
                .add_method(
                    "GetView",
                    dynwinrt::MethodSignature::new(&local_table).add_out(local_table.object()),
                ); // 9

            // GetView() and First() on COM-bearing collections stay non-agile, while
            // snapshots/iterators of pure non-COM vectors are agile.
            let vec_view = DynWinRTMethodHandle(get_view_vec.method(8).unwrap())
                .invoke(py, vec_cast.bind(py), Vec::new())
                .unwrap();
            let vec_iter = DynWinRTMethodHandle(first_iface.method(6).unwrap())
                .invoke(py, vec_val.bind(py), Vec::new())
                .unwrap();
            assert!(!vec_view.get().is_agile_flag());
            assert!(!vec_iter.get().is_agile_flag());

            let pod_vec_iids = TABLE.vector_iids(&i32_type.0);
            let pod_vec_cast =
                DynWinRTValue::cast(pod_vec_val.bind(py), &WinGUID(pod_vec_iids.vector)).unwrap();
            let pod_vec_view = DynWinRTMethodHandle(get_view_vec.method(8).unwrap())
                .invoke(py, pod_vec_cast.bind(py), Vec::new())
                .unwrap();
            let pod_vec_iter = DynWinRTMethodHandle(first_iface.method(6).unwrap())
                .invoke(py, pod_vec_val.bind(py), Vec::new())
                .unwrap();
            assert!(pod_vec_view.get().is_agile_flag());
            assert!(pod_vec_iter.get().is_agile_flag());
            pod_vec_view.get().release().unwrap();
            pod_vec_iter.get().release().unwrap();
            pod_vec_cast.get().release().unwrap();

            let map_view = DynWinRTMethodHandle(get_view_map.method(9).unwrap())
                .invoke(py, map_cast.bind(py), Vec::new())
                .unwrap();
            let map_iter = DynWinRTMethodHandle(first_iface.method(6).unwrap())
                .invoke(py, map_val.bind(py), Vec::new())
                .unwrap();
            assert!(!map_view.get().is_agile_flag());
            assert!(!map_iter.get().is_agile_flag());

            // cast() on ANY managed non-agile handle must NEVER upgrade agility to true,
            // even if the underlying COM object implements IAgileObject.
            let agile_raw = agile_map_val.get().native_value_clone();
            let managed_non_agile =
                Py::new(py, DynWinRTValue::new_managed(agile_raw, false)).unwrap();
            assert!(managed_non_agile.get().has_owner_flag());
            assert!(!managed_non_agile.get().is_agile_flag());
            let managed_non_agile_cast =
                DynWinRTValue::cast(managed_non_agile.bind(py), &WinGUID(IUnknown::IID)).unwrap();
            assert!(!managed_non_agile_cast.get().is_agile_flag());
            managed_non_agile.get().release().unwrap();

            (
                vec_val,
                pod_vec_val,
                map_val,
                agile_map_val,
                vec_cast,
                map_cast,
                vec_view,
                map_view,
                vec_iter,
                map_iter,
                managed_non_agile_cast,
            )
        });
        let (
            vec_val,
            pod_vec_val,
            map_val,
            agile_map_val,
            vec_cast,
            map_cast,
            vec_view,
            map_view,
            vec_iter,
            map_iter,
            managed_non_agile_cast,
        ) = std::thread::spawn(move || {
            Python::attach(|py| {
                for container in [
                    &vec_val,
                    &pod_vec_val,
                    &map_val,
                    &vec_cast,
                    &map_cast,
                    &vec_view,
                    &map_view,
                    &vec_iter,
                    &map_iter,
                    &managed_non_agile_cast,
                ] {
                    let access_err = container
                        .get()
                        .check_input("foreign access", InputSlot::Argument(0))
                        .unwrap_err();
                    assert!(access_err.is_instance_of::<PyRuntimeError>(py));
                    assert!(
                        access_err
                            .to_string()
                            .contains("owning COM apartment thread")
                    );

                    let release_err = container.get().release().unwrap_err();
                    assert!(release_err.is_instance_of::<PyRuntimeError>(py));
                    assert!(
                        release_err
                            .to_string()
                            .contains("owning COM apartment thread")
                    );
                }
                // Pure non-COM map allows foreign-thread access.
                agile_map_val
                    .get()
                    .check_input("foreign access", InputSlot::Argument(0))
                    .unwrap();
            });
            (
                vec_val,
                pod_vec_val,
                map_val,
                agile_map_val,
                vec_cast,
                map_cast,
                vec_view,
                map_view,
                vec_iter,
                map_iter,
                managed_non_agile_cast,
            )
        })
        .join()
        .unwrap();
        Python::attach(|_py| {
            for container in [
                &vec_val,
                &pod_vec_val,
                &map_val,
                &agile_map_val,
                &vec_cast,
                &map_cast,
                &vec_view,
                &map_view,
                &vec_iter,
                &map_iter,
                &managed_non_agile_cast,
            ] {
                container.get().release().unwrap();
            }
        });
    }

    #[test]
    fn real_interpreter_shutdown_quarantines_native_owner_and_apartment() {
        if std::env::var("DYNWINRT_FINALIZE_CHILD").as_deref() != Ok("1") {
            for mode in ["explicit", "skipped", "explicit-last-alias", "atexit"] {
                let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "runtime::tests::real_interpreter_shutdown_quarantines_native_owner_and_apartment",
                        "--nocapture",
                    ])
                    .env("DYNWINRT_FINALIZE_CHILD", "1")
                    .env("DYNWINRT_FINALIZE_GATE_MODE", mode)
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
                while child.try_wait().unwrap().is_none() {
                    if std::time::Instant::now() >= deadline {
                        child.kill().unwrap();
                        let output = child.wait_with_output().unwrap();
                        panic!(
                            "Python finalization child deadlocked ({mode}):\n{}\n{}",
                            String::from_utf8_lossy(&output.stdout),
                            String::from_utf8_lossy(&output.stderr)
                        );
                    }
                    thread::sleep(std::time::Duration::from_millis(25));
                }
                let child = child.wait_with_output().unwrap();
                assert!(
                    child.status.success(),
                    "{mode}:\n{}\n{}",
                    String::from_utf8_lossy(&child.stdout),
                    String::from_utf8_lossy(&child.stderr)
                );
                assert!(
                    String::from_utf8_lossy(&child.stdout)
                        .contains(&format!("real-Py_FinalizeEx-quarantined-{mode}"))
                );
            }
            return;
        }

        Python::initialize();
        Python::attach(initialize_embedded_binding);
        let mut apartment = RoApartment::new(Some(1)).unwrap();
        apartment.initialize().unwrap();
        let (source, counts) = QueryProbe::new();
        let owned = DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false);
        let values = DynWinRTArray::new(
            Some(dynwinrt::ArrayData::from_values(
                TABLE.interface(IUnknown::IID),
                &[dynwinrt::WinRTValue::object(source.clone())],
            )),
            Some(NativeOwner::current()),
            false,
        );
        let inner_type = TABLE.struct_type(
            "Tests.FinalizationNested",
            &[TABLE.interface(IUnknown::IID)],
        );
        let outer_type = TABLE.struct_type("Tests.FinalizationRecord", &[inner_type.clone()]);
        let mut inner = inner_type.default_value();
        inner.set_field_object(0, Some(&source)).unwrap();
        let mut record = outer_type.default_value();
        record.set_field_struct_checked(0, &inner).unwrap();
        drop(inner);
        let structured = DynWinRTStruct::new(Some(record), Some(NativeOwner::current()), false);
        let cotaskmem = QueryProbe::received_finalization_array(&source, false);
        let cotaskmem_nested = QueryProbe::received_finalization_array(&source, true);
        let callback =
            Python::attach(|py| py.eval(c"lambda *args: None", None, None).unwrap().unbind());
        let delegate = DynWinRtDelegate {
            value: Mutex::new(Some(Arc::new(
                create_python_delegate(
                    GUID::from_u128(0x4b120286_99f3_4c2a_8e4f_1b9f4e6a9c02),
                    vec![],
                    callback,
                )
                .unwrap(),
            ))),
            ownership: NativeOwnership::Agile,
        };
        let (element_factory, factory_interface) = Python::attach(|py| {
            let callback = py.eval(c"lambda args: None", None, None).unwrap().unbind();
            let native = DynWinRtElementFactory::create(
                py,
                &WinGUID(QueryProbe::SUPPORTED),
                callback.clone_ref(py),
                callback,
            )
            .unwrap();
            let (value, callbacks, ownership) = {
                let factory = native.get();
                (
                    factory.value.lock().unwrap().take(),
                    factory.callbacks.clone(),
                    factory.ownership,
                )
            };
            drop(native);
            let interface = value
                .as_ref()
                .unwrap()
                .cast(&dynwinrt::element_factory::IID_IELEMENT_FACTORY)
                .unwrap()
                .as_object()
                .unwrap();
            (
                DynWinRtElementFactory {
                    value: Mutex::new(value),
                    callbacks,
                    ownership,
                },
                interface,
            )
        });
        let recycle = dynwinrt::MethodSignature::new(&*TABLE)
            .add_in(TABLE.object())
            .build(7);
        let releases_before = counts.releases.load(Ordering::SeqCst);

        let mode = std::env::var("DYNWINRT_FINALIZE_GATE_MODE").unwrap();
        let delegate_alias = if mode == "explicit-last-alias" {
            let alias = delegate
                .value
                .lock()
                .unwrap()
                .as_ref()
                .map(|v| (**v).clone())
                .unwrap();
            delegate.release().unwrap();
            element_factory._release_apartment_owner().unwrap();
            Some(alias)
        } else {
            None
        };
        let delegate_slot_guard = delegate.value.lock().unwrap();
        let active_delegate = delegate_alias
            .clone()
            .or_else(|| delegate_slot_guard.as_ref().map(|v| (**v).clone()))
            .unwrap();
        drop(delegate_slot_guard);
        if mode != "skipped" {
            if mode == "atexit" {
                Python::attach(|py| {
                    let counts = cache_factory_probe("Tests.AtexitFactory");
                    _dynwinrt_close_callback_gate(py);
                    assert_eq!(cached_activation_factories(), 0);
                    assert_eq!(counts.releases.load(Ordering::SeqCst), 1);
                    assert_eq!(counts.wrong_thread_releases.load(Ordering::SeqCst), 0);
                });
            } else {
                close_native_callback_gate().unwrap();
            }
            assert_eq!(unsafe { pyo3::ffi::Py_IsInitialized() }, 1);
            assert_eq!(
                unsafe { invoke_delegate(&active_delegate) },
                PYWINRT_E_INTERPRETER_CLOSED
            );
            let error = recycle
                .call_dynamic(
                    factory_interface.as_raw(),
                    &[dynwinrt::WinRTValue::object(factory_interface.clone())],
                )
                .unwrap_err();
            assert_eq!(error.code(), PYWINRT_E_INTERPRETER_CLOSED);
        }
        unsafe { pyo3::ffi::PyGILState_Ensure() };
        assert_eq!(unsafe { pyo3::ffi::Py_FinalizeEx() }, 0);
        assert_eq!(unsafe { pyo3::ffi::Py_IsInitialized() }, 0);
        assert_eq!(
            unsafe { invoke_delegate(&active_delegate) },
            windows::core::HRESULT(0x80000013u32 as i32),
            "a native callback must fail closed once Python has finalized"
        );
        let error = recycle
            .call_dynamic(
                factory_interface.as_raw(),
                &[dynwinrt::WinRTValue::object(factory_interface.clone())],
            )
            .unwrap_err();
        assert_eq!(error.code(), PYWINRT_E_INTERPRETER_CLOSED);
        if mode == "explicit-last-alias" {
            drop(delegate_alias);
            drop(factory_interface);
            assert_eq!(Arc::strong_count(&element_factory.callbacks), 1);
        } else {
            std::mem::forget(factory_interface);
        }
        drop((
            owned,
            values,
            structured,
            cotaskmem,
            cotaskmem_nested,
            delegate,
            element_factory,
        ));
        assert_eq!(counts.releases.load(Ordering::SeqCst), releases_before);
        assert_eq!(counts.wrong_thread_releases.load(Ordering::SeqCst), 0);
        drop(apartment);
        assert_eq!(managed_apartment_depth(), 1);
        drop(source);
        assert_eq!(counts.releases.load(Ordering::SeqCst), releases_before + 1);
        println!("real-Py_FinalizeEx-quarantined-{mode}");
    }

    #[test]
    fn embedded_public_callback_gate_survives_real_finalization() {
        fn native_reference_count(object: &IUnknown) -> u32 {
            let raw = object.as_raw();
            let vtable = unsafe { *(raw as *const *const windows::core::IUnknown_Vtbl) };
            let added = unsafe { ((*vtable).AddRef)(raw) };
            let remaining = unsafe { ((*vtable).Release)(raw) };
            assert_eq!(added, remaining + 1);
            remaining
        }

        fn assert_native_callbacks_closed(aliases: &[IUnknown; 3]) {
            let delegate = dynwinrt::WinRTValue::object(aliases[0].clone());
            assert_eq!(
                unsafe { invoke_delegate(&delegate) },
                PYWINRT_E_INTERPRETER_CLOSED
            );
            drop(delegate);

            let recycle = dynwinrt::MethodSignature::new(&*TABLE)
                .add_in(TABLE.object())
                .build(7);
            let error = recycle
                .call_dynamic(
                    aliases[1].as_raw(),
                    &[dynwinrt::WinRTValue::object(aliases[1].clone())],
                )
                .unwrap_err();
            assert_eq!(error.code(), PYWINRT_E_INTERPRETER_CLOSED);

            let to_string = dynwinrt::MethodSignature::new(&*TABLE)
                .add_out(TABLE.hstring())
                .build(6);
            let error = to_string
                .call_dynamic(aliases[2].as_raw(), &[])
                .unwrap_err();
            assert_eq!(error.code(), PYWINRT_E_INTERPRETER_CLOSED);
        }

        if std::env::var("DYNWINRT_EMBEDDED_GATE_CHILD").as_deref() != Ok("1") {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "runtime::tests::embedded_public_callback_gate_survives_real_finalization",
                    "--nocapture",
                ])
                .env("DYNWINRT_EMBEDDED_GATE_CHILD", "1")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while child.try_wait().unwrap().is_none() {
                if std::time::Instant::now() >= deadline {
                    child.kill().unwrap();
                    let output = child.wait_with_output().unwrap();
                    panic!(
                        "embedded host child deadlocked:\n{}\n{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                thread::sleep(std::time::Duration::from_millis(25));
            }
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "embedded host child exited {:?}:\n{}\n{}",
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("embedded-public-gate-complete")
            );
            return;
        }

        Python::initialize();
        let owner_thread = thread::current().id();
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.unwrap();
        let (aliases, attempts_after_gate) = Python::attach(|py| {
            initialize_embedded_binding(py);

            let locals = PyDict::new(py);
            let script = std::ffi::CString::new(
                r#"
import threading
from dynwinrt import (
    DynWinRTImplementation, DynWinRTImplementationMethod, DynWinRTInterfacePlan,
    DynWinRTMethodSig, DynWinRTType, DynWinRTValue, DynWinRtDelegate,
    DynWinRtElementFactory, RoApartment, WinGUID, shutdown_python_callbacks,
)

apartment = RoApartment(1)
apartment.__enter__()
calls = []
errors = []
started = threading.Event()
proceed = threading.Event()
object_type = DynWinRTType.object()
stringable_iid = WinGUID.parse('96369f54-8eb6-48f0-abce-c1b211e627c3')
delegate_iid = WinGUID.parse('13fd99ec-a997-4497-aabc-247345013f26')
factory_iid = WinGUID.parse('75faba47-2cf2-54ae-91e6-0581556fddaa')
delegate_sig = DynWinRTMethodSig().add_in(object_type).add_in(object_type)
string_sig = DynWinRTMethodSig().add_out(DynWinRTType.hstring())
string_type = DynWinRTType.register_interface(
    'Tests.IEmbeddedHostStringable', stringable_iid
).add_method('ToString', string_sig)
string_plan = DynWinRTInterfacePlan.create(
    'Tests.IEmbeddedHostStringable', string_type,
    [DynWinRTImplementationMethod('ToString', 6, string_sig)],
)
factory_type = DynWinRTType.register_interface(
    'Tests.IEmbeddedHostElementFactory', factory_iid
).add_method(
    'GetElement', DynWinRTMethodSig().add_in(object_type).add_out(object_type)
).add_method('RecycleElement', DynWinRTMethodSig().add_in(object_type))

def delegate_callback(_first, _second):
    calls.append('delegate')

def implementation_callback(*_args):
    calls.append('implementation')
    return [DynWinRTValue.from_hstring('alive')]

def recycle(_args):
    calls.append('factory')
    started.set()
    assert proceed.wait(8), 'host did not settle its native callback'

delegate = DynWinRtDelegate.create(
    delegate_iid, [object_type, object_type], delegate_callback
)
delegate_view = delegate.to_value().cast(delegate_iid)
factory = DynWinRtElementFactory.create(
    stringable_iid, lambda _args: DynWinRTValue.null_value(), recycle
)
factory_view = factory.to_value().cast(factory_iid)
implementation = DynWinRTImplementation.create(
    [string_plan], implementation_callback
)
implementation_view = implementation.to_value().cast(stringable_iid)

def invoke_delegate():
    return delegate_view.invoke_delegate(
        delegate_iid, delegate_sig,
        [DynWinRTValue.null_value(), DynWinRTValue.null_value()],
    )

assert invoke_delegate() == []
assert string_type.method(6).invoke(implementation_view, []).to_string() == 'alive'

def invoke_factory():
    with RoApartment(1):
        factory_type.method(7).invoke(factory_view, [factory_view])

def worker():
    try:
        invoke_factory()
    except BaseException as error:
        errors.append(error)

thread = threading.Thread(target=worker)
thread.start()
assert started.wait(5), 'native factory callback did not start'
try:
    shutdown_python_callbacks()
except RuntimeError as error:
    assert 'callback(s) are in flight' in str(error), error
else:
    raise AssertionError('public gate closed while a callback was in flight')
assert invoke_delegate() == [], 'failed gate attempt closed unrelated callbacks'
proceed.set()
thread.join(10)
assert not thread.is_alive() and not errors, errors

delegate.release()
factory._release_apartment_owner()
implementation.release()
assert invoke_delegate() == []
assert string_type.method(6).invoke(implementation_view, []).to_string() == 'alive'
factory_type.method(7).invoke(factory_view, [factory_view])
assert calls == [
    'delegate', 'implementation', 'factory', 'delegate',
    'delegate', 'implementation', 'factory',
]
shutdown_python_callbacks()
shutdown_python_callbacks()
state = {
    'apartment': apartment,
    'views': (delegate_view, factory_view, implementation_view),
    'scalar': DynWinRTValue.from_u32(77),
    'calls': calls,
}
"#,
            )
            .unwrap();
            py.run(script.as_c_str(), Some(&locals), None).unwrap();
            let state = locals.get_item("state").unwrap().unwrap();
            let views = state.get_item("views").unwrap();
            // The host AddRefs each borrowed Python view before apartment cleanup.
            let aliases: [IUnknown; 3] = std::array::from_fn(|index| {
                let raw = views
                    .get_item(index)
                    .unwrap()
                    .call_method0("as_raw")
                    .unwrap()
                    .extract::<i64>()
                    .unwrap() as usize as *mut c_void;
                unsafe { IUnknown::from_raw_borrowed(&raw) }
                    .expect("a live native alias")
                    .clone()
            });
            state
                .get_item("apartment")
                .unwrap()
                .call_method0("close")
                .unwrap();
            assert_eq!(managed_apartment_depth(), 0);
            for index in 0..3 {
                assert!(
                    views
                        .get_item(index)
                        .unwrap()
                        .call_method0("is_released")
                        .unwrap()
                        .extract::<bool>()
                        .unwrap()
                );
            }
            assert_eq!(
                state
                    .get_item("scalar")
                    .unwrap()
                    .call_method0("to_u32")
                    .unwrap()
                    .extract::<u32>()
                    .unwrap(),
                77
            );
            for alias in &aliases {
                assert_eq!(native_reference_count(alias), 1);
            }
            let attempts_after_gate = CALLBACK_ATTACH_ATTEMPTS.load(Ordering::SeqCst);
            assert_native_callbacks_closed(&aliases);
            assert_eq!(
                CALLBACK_ATTACH_ATTEMPTS.load(Ordering::SeqCst),
                attempts_after_gate
            );
            assert_eq!(state.get_item("calls").unwrap().len().unwrap(), 7);
            (aliases, attempts_after_gate)
        });

        assert_eq!(thread::current().id(), owner_thread);
        unsafe { pyo3::ffi::PyGILState_Ensure() };
        assert_eq!(unsafe { pyo3::ffi::Py_FinalizeEx() }, 0);
        assert_eq!(unsafe { pyo3::ffi::Py_IsInitialized() }, 0);
        assert_native_callbacks_closed(&aliases);
        assert_eq!(
            CALLBACK_ATTACH_ATTEMPTS.load(Ordering::SeqCst),
            attempts_after_gate
        );
        for alias in &aliases {
            assert_eq!(native_reference_count(alias), 1);
        }
        drop(aliases);
        assert_eq!(thread::current().id(), owner_thread);
        unsafe { windows::Win32::System::WinRT::RoUninitialize() };
        let mut apartment_type = windows::Win32::System::Com::APTTYPE_CURRENT;
        let mut qualifier = windows::Win32::System::Com::APTTYPEQUALIFIER_NONE;
        let error = unsafe {
            windows::Win32::System::Com::CoGetApartmentType(&mut apartment_type, &mut qualifier)
        }
        .unwrap_err();
        assert_eq!(
            error.code(),
            windows::Win32::Foundation::CO_E_NOTINITIALIZED
        );
        println!(
            "embedded-public-gate-complete: {attempts_after_gate} pre-gate Python attachments, \
             none after gate, three native aliases released on their owner thread"
        );
    }

    #[test]
    fn non_agile_owner_rejects_access_and_quarantines_after_entering_managed_sta() {
        Python::initialize();
        std::thread::spawn(|| {
            Python::attach(|py| {
                dynwinrt::ensure_winrt_apartment().unwrap();
                assert_eq!(current_apartment_category(), ApartmentCategory::Mta);
                let (source, counts) = QueryProbe::new();
                // Created outside a managed STA (under implicit MTA).
                let value =
                    DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false);
                let dropped_in_sta =
                    DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false);
                assert!(value.ensure_live().is_ok());

                let mut sta = RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
                sta.initialize().unwrap();

                let access_error = value.ensure_live().unwrap_err();
                assert!(access_error.is_instance_of::<PyRuntimeError>(py));
                assert!(
                    access_error
                        .to_string()
                        .contains("thread apartment changed")
                );

                let releases_before = counts.releases.load(Ordering::SeqCst);
                drop(dropped_in_sta);
                assert_eq!(
                    counts.releases.load(Ordering::SeqCst),
                    releases_before,
                    "dropping a non-agile implicit-MTA value inside managed STA must quarantine it"
                );

                sta.uninitialize("RoApartment.close()").unwrap();

                // After leaving managed STA, the owner apartment matches again.
                assert!(value.ensure_live().is_ok());
                value.release().unwrap();
                assert_eq!(counts.releases.load(Ordering::SeqCst), releases_before + 1);
                drop(source);
            });
        })
        .join()
        .unwrap();
    }

    #[test]
    fn existing_host_and_manual_sta_keep_preexisting_non_agile_objects_accessible() {
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
        };
        use windows::Win32::System::WinRT::RoUninitialize;

        Python::initialize();

        // (a) External COM host STA (CoInitializeEx) + nested RoApartment(STA) / ro_initialize(STA).
        std::thread::spawn(|| {
            Python::attach(|_py| {
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
                    .ok()
                    .unwrap();
                let (source, counts) = QueryProbe::new();
                let preexisting =
                    DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false);
                assert!(preexisting.ensure_live().is_ok());

                let mut nested_apartment =
                    RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
                nested_apartment.initialize().unwrap();
                assert!(preexisting.ensure_live().is_ok());

                ro_initialize(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
                assert!(preexisting.ensure_live().is_ok());
                test_ro_uninitialize().unwrap();
                assert!(preexisting.ensure_live().is_ok());

                nested_apartment
                    .uninitialize("RoApartment.close()")
                    .unwrap();
                assert!(preexisting.ensure_live().is_ok());

                let releases_before = counts.releases.load(Ordering::SeqCst);
                preexisting.release().unwrap();
                assert_eq!(counts.releases.load(Ordering::SeqCst), releases_before + 1);
                drop(source);
                unsafe { CoUninitialize() };
            });
        })
        .join()
        .unwrap();

        // (b) External WinRT host STA (RoInitialize) + nested RoApartment(STA).
        std::thread::spawn(|| {
            Python::attach(|_py| {
                unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.unwrap();
                let (source, counts) = QueryProbe::new();
                let preexisting =
                    DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false);

                let mut nested_apartment =
                    RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
                nested_apartment.initialize().unwrap();
                assert!(preexisting.ensure_live().is_ok());
                nested_apartment
                    .uninitialize("RoApartment.close()")
                    .unwrap();
                assert!(preexisting.ensure_live().is_ok());

                let releases_before = counts.releases.load(Ordering::SeqCst);
                preexisting.release().unwrap();
                assert_eq!(counts.releases.load(Ordering::SeqCst), releases_before + 1);
                drop(source);
                unsafe { RoUninitialize() };
            });
        })
        .join()
        .unwrap();

        // (c) Prior manual ro_initialize(STA) + nested RoApartment(STA).
        std::thread::spawn(|| {
            Python::attach(|_py| {
                ro_initialize(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
                let (source, counts) = QueryProbe::new();
                let preexisting =
                    DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false);

                let mut nested_apartment =
                    RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
                nested_apartment.initialize().unwrap();
                assert!(preexisting.ensure_live().is_ok());
                nested_apartment
                    .uninitialize("RoApartment.close()")
                    .unwrap();
                assert!(preexisting.ensure_live().is_ok());

                let releases_before = counts.releases.load(Ordering::SeqCst);
                preexisting.release().unwrap();
                assert_eq!(counts.releases.load(Ordering::SeqCst), releases_before + 1);
                drop(source);
                test_ro_uninitialize().unwrap();
            });
        })
        .join()
        .unwrap();
    }

    #[test]
    fn manual_ro_initialize_sta_rejects_and_quarantines_non_agile_implicit_mta_owners() {
        Python::initialize();
        std::thread::spawn(|| {
            Python::attach(|py| {
                dynwinrt::ensure_winrt_apartment().unwrap();
                assert_eq!(current_apartment_category(), ApartmentCategory::Mta);
                let (source, counts) = QueryProbe::new();
                let value =
                    DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false);
                let dropped_in_manual_sta =
                    DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false);
                assert!(value.ensure_live().is_ok());

                ro_initialize(Some(RO_INIT_SINGLETHREADED.0)).unwrap();

                let access_error = value.ensure_live().unwrap_err();
                assert!(access_error.is_instance_of::<PyRuntimeError>(py));
                assert!(
                    access_error
                        .to_string()
                        .contains("thread apartment changed")
                );

                let release_error = value.release().unwrap_err();
                assert!(release_error.is_instance_of::<PyRuntimeError>(py));
                assert!(
                    release_error
                        .to_string()
                        .contains("thread apartment changed")
                );

                let releases_before = counts.releases.load(Ordering::SeqCst);
                drop(dropped_in_manual_sta);
                assert_eq!(
                    counts.releases.load(Ordering::SeqCst),
                    releases_before,
                    "dropping a non-agile implicit-MTA value inside manual STA must quarantine it"
                );

                test_ro_uninitialize().unwrap();

                assert!(value.ensure_live().is_ok());
                value.release().unwrap();
                assert_eq!(counts.releases.load(Ordering::SeqCst), releases_before + 1);
                drop(source);
            });
        })
        .join()
        .unwrap();
    }

    #[test]
    fn external_sta_and_implicit_mta_transitions_block_and_quarantine_non_agile_owners() {
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
        };

        Python::initialize();

        // Transitions (1) & (2): Implicit MTA -> external STA -> nested RoApartment(STA).
        std::thread::spawn(|| {
            Python::attach(|py| {
                // Ensure the process implicit MTA is active on this thread (depth == 0).
                let _factory =
                    dynwinrt::ro_get_activation_factory_2(&HSTRING::from("Windows.Foundation.Uri"))
                        .unwrap();
                assert_eq!(managed_apartment_depth(), 0);
                assert_eq!(current_apartment_category(), ApartmentCategory::Mta);

                let (source, counts) = QueryProbe::new();
                let mta_value =
                    DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false);
                let dropped_in_ext_sta =
                    DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false);
                assert!(mta_value.ensure_live().is_ok());

                // (1) Enter external STA directly via CoInitializeEx (depth remains 0).
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
                    .ok()
                    .unwrap();
                assert_eq!(current_apartment_category(), ApartmentCategory::Sta);

                let err = mta_value.ensure_live().unwrap_err();
                assert!(err.is_instance_of::<PyRuntimeError>(py));
                assert!(
                    err.to_string()
                        .contains("thread apartment changed from MTA to STA"),
                    "{err}"
                );
                assert!(mta_value.release().is_err());

                let releases_before = counts.releases.load(Ordering::SeqCst);
                drop(dropped_in_ext_sta);
                assert_eq!(
                    counts.releases.load(Ordering::SeqCst),
                    releases_before,
                    "dropping a non-agile implicit-MTA value in external STA must quarantine it"
                );

                // Create an external-STA object while in external STA.
                let ext_sta_value =
                    DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false);
                assert!(ext_sta_value.ensure_live().is_ok());

                // (2) Nest RoApartment(STA) on top of the external STA (was_already_sta == true).
                let mut nested_sta = RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
                nested_sta.initialize().unwrap();
                assert!(
                    mta_value.ensure_live().is_err(),
                    "non-agile implicit-MTA object must stay blocked inside nested RoApartment(STA)"
                );
                assert!(
                    ext_sta_value.ensure_live().is_ok(),
                    "pre-existing external-STA object must stay accessible inside nested RoApartment(STA)"
                );
                nested_sta.uninitialize("RoApartment.close()").unwrap();

                // (3) CoUninitialize external STA back to implicit MTA: external-STA object must
                // now be blocked on access/release and quarantined on drop.
                let dropped_after_ext_sta =
                    DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false);
                unsafe { CoUninitialize() };
                assert_eq!(current_apartment_category(), ApartmentCategory::Mta);

                let sta_err = ext_sta_value.ensure_live().unwrap_err();
                assert!(sta_err.is_instance_of::<PyRuntimeError>(py));
                assert!(
                    sta_err
                        .to_string()
                        .contains("thread apartment changed from STA to MTA"),
                    "{sta_err}"
                );
                assert!(ext_sta_value.release().is_err());

                let releases_after_uninit = counts.releases.load(Ordering::SeqCst);
                drop(dropped_after_ext_sta);
                drop(ext_sta_value);
                assert_eq!(
                    counts.releases.load(Ordering::SeqCst),
                    releases_after_uninit,
                    "dropping a non-agile external-STA value after CoUninitialize must quarantine it"
                );

                // The implicit-MTA object is usable and releasable again back in implicit MTA.
                assert!(mta_value.ensure_live().is_ok());
                mta_value.release().unwrap();
                assert_eq!(
                    counts.releases.load(Ordering::SeqCst),
                    releases_after_uninit + 1
                );
                drop(source);
            });
        })
        .join()
        .unwrap();
    }

    #[test]
    fn callback_native_argument_protects_non_agile_objects_without_managed_apartment() {
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
        };

        Python::initialize();
        std::thread::spawn(|| {
            let (source, counts) = QueryProbe::new();
            let (for_foreign_access, for_foreign_drop, for_sta_switch, for_sta_drop) =
                Python::attach(|py| {
                    let _factory = dynwinrt::ro_get_activation_factory_2(&HSTRING::from(
                        "Windows.Foundation.Uri",
                    ))
                    .unwrap();
                    assert_eq!(managed_apartment_depth(), 0);
                    assert_eq!(current_apartment_category(), ApartmentCategory::Mta);

                    let a =
                        callback_native_argument(py, dynwinrt::WinRTValue::object(source.clone()))
                            .unwrap();
                    let b =
                        callback_native_argument(py, dynwinrt::WinRTValue::object(source.clone()))
                            .unwrap();
                    let c =
                        callback_native_argument(py, dynwinrt::WinRTValue::object(source.clone()))
                            .unwrap();
                    let d =
                        callback_native_argument(py, dynwinrt::WinRTValue::object(source.clone()))
                            .unwrap();
                    assert!(a.borrow(py).ensure_live().is_ok());
                    (a, b, c, d)
                });

            // Foreign thread access & release fail; foreign drop quarantines without Release.
            let releases_before_foreign = counts.releases.load(Ordering::SeqCst);
            let for_foreign_access = std::thread::spawn(move || {
                Python::attach(|py| {
                    let err = for_foreign_access.get().ensure_live().unwrap_err();
                    assert!(err.is_instance_of::<PyRuntimeError>(py));
                    assert!(err.to_string().contains("owning COM apartment thread"));
                    assert!(for_foreign_access.get().release().is_err());
                    drop(for_foreign_drop);
                });
                for_foreign_access
            })
            .join()
            .unwrap();
            assert_eq!(counts.wrong_thread_releases.load(Ordering::SeqCst), 0);
            assert_eq!(
                counts.releases.load(Ordering::SeqCst),
                releases_before_foreign
            );

            // Same-thread switch to external STA rejects access/release and quarantines drop.
            Python::attach(|py| {
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
                    .ok()
                    .unwrap();
                let err = for_sta_switch.get().ensure_live().unwrap_err();
                assert!(err.is_instance_of::<PyRuntimeError>(py));
                assert!(
                    err.to_string()
                        .contains("thread apartment changed from MTA to STA"),
                    "{err}"
                );
                assert!(for_sta_switch.get().release().is_err());
                let releases_before_sta_drop = counts.releases.load(Ordering::SeqCst);
                drop(for_sta_drop);
                assert_eq!(
                    counts.releases.load(Ordering::SeqCst),
                    releases_before_sta_drop
                );
                unsafe { CoUninitialize() };

                // Back in implicit MTA: owner-thread release succeeds cleanly.
                for_foreign_access.get().release().unwrap();
                for_sta_switch.get().release().unwrap();
                assert_eq!(
                    counts.releases.load(Ordering::SeqCst),
                    releases_before_sta_drop + 2
                );
            });
            drop(source);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn struct_setters_reject_non_agile_fields_after_same_thread_apartment_switch() {
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
        };

        Python::initialize();
        std::thread::spawn(|| {
            Python::attach(|py| {
                let _factory =
                    dynwinrt::ro_get_activation_factory_2(&HSTRING::from("Windows.Foundation.Uri"))
                        .unwrap();
                assert_eq!(managed_apartment_depth(), 0);
                assert_eq!(current_apartment_category(), ApartmentCategory::Mta);

                let field_type = TABLE.interface(QueryProbe::SUPPORTED);
                let inner_type = TABLE.struct_type("Tests.SameThreadSwitchInner", &[field_type]);
                let outer_type =
                    TABLE.struct_type("Tests.SameThreadSwitchOuter", &[inner_type.clone()]);

                // Agile structs created under implicit MTA.
                let mta_direct = Bound::new(
                    py,
                    DynWinRTStruct::new(
                        Some(inner_type.default_value()),
                        Some(NativeOwner::current()),
                        true,
                    ),
                )
                .unwrap();
                let mta_outer = Bound::new(
                    py,
                    DynWinRTStruct::new(
                        Some(outer_type.default_value()),
                        Some(NativeOwner::current()),
                        true,
                    ),
                )
                .unwrap();

                // Switch same thread to external STA and try storing STA non-agile fields.
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
                    .ok()
                    .unwrap();
                let (source, _counts) = QueryProbe::new();
                let sta_obj = Bound::new(
                    py,
                    DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false),
                )
                .unwrap();
                let mut sta_inner_data = inner_type.default_value();
                sta_inner_data.set_field_object(0, Some(&source)).unwrap();
                let sta_inner = Bound::new(
                    py,
                    DynWinRTStruct::new(Some(sta_inner_data), Some(NativeOwner::current()), false),
                )
                .unwrap();

                let err = DynWinRTStruct::set_object(&mta_direct, 0, &sta_obj).unwrap_err();
                assert!(err.to_string().contains("non-agile"), "{err}");
                assert!(mta_direct.get().is_agile_flag());

                let err = DynWinRTStruct::set_struct(&mta_outer, 0, &sta_inner).unwrap_err();
                assert!(err.to_string().contains("non-agile"), "{err}");
                assert!(mta_outer.get().is_agile_flag());

                sta_inner.get().release().unwrap();
                sta_obj.get().release().unwrap();
                unsafe { CoUninitialize() };

                // Also verify RoApartment(RO_INIT_SINGLETHREADED) transition.
                let mut sta_apt = RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
                sta_apt.initialize().unwrap();
                let sta_obj2 = Bound::new(
                    py,
                    DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(source.clone()), false),
                )
                .unwrap();
                let err = DynWinRTStruct::set_object(&mta_direct, 0, &sta_obj2).unwrap_err();
                assert!(err.to_string().contains("non-agile"), "{err}");
                assert!(mta_direct.get().is_agile_flag());
                sta_obj2.get().release().unwrap();
                sta_apt.uninitialize("RoApartment.close()").unwrap();

                mta_direct.get().release().unwrap();
                mta_outer.get().release().unwrap();
                drop(source);
            });
        })
        .join()
        .unwrap();
    }

    #[test]
    fn xaml_registration_drop_releases_retained_instances_without_global_leak() {
        Python::initialize();
        Python::attach(|py| {
            let weakref = py.import("weakref").unwrap();
            let gc = py.import("gc").unwrap();
            let make_obj = py
                .eval(c"type('DummyXamlControl', (), {})", None, None)
                .unwrap();

            // Case 1: unregister() keeps instances alive until release_instances() is called.
            let obj1 = make_obj.call0().unwrap();
            let ref1 = weakref.call_method1("ref", (&obj1,)).unwrap();
            let roots1 = Arc::new(XamlInstanceRoots::new());
            roots1.push(obj1.unbind()).unwrap();
            let reg1 = DynWinRTXamlRegistration {
                registration: Mutex::new(None),
                instances: roots1,
            };
            assert!(!reg1.unregister());
            gc.call_method0("collect").unwrap();
            assert!(!ref1.call0().unwrap().is_none());
            assert_eq!(reg1.release_instances().unwrap(), 1);
            gc.call_method0("collect").unwrap();
            assert!(ref1.call0().unwrap().is_none());
            drop(reg1);

            // Case 2: dropping DynWinRTXamlRegistration without release_instances() frees roots.
            let obj2 = make_obj.call0().unwrap();
            let ref2 = weakref.call_method1("ref", (&obj2,)).unwrap();
            let roots2 = Arc::new(XamlInstanceRoots::new());
            roots2.push(obj2.unbind()).unwrap();
            let reg2 = DynWinRTXamlRegistration {
                registration: Mutex::new(None),
                instances: roots2,
            };
            gc.call_method0("collect").unwrap();
            assert!(!ref2.call0().unwrap().is_none());
            drop(reg2);
            gc.call_method0("collect").unwrap();
            assert!(ref2.call0().unwrap().is_none());
        });
    }

    #[test]
    fn frozen_containers_serialize_concurrent_access_and_release_without_borrow_errors() {
        use std::sync::Barrier;

        Python::initialize();
        for _ in 0..16 {
            let (val, arr, st, del) = Python::attach(|py| {
                let val = Py::new(py, DynWinRTValue::new(dynwinrt::WinRTValue::I32(42))).unwrap();
                let arr = Py::new(
                    py,
                    DynWinRTArray::from_i32_values(vec![1, 2, 3, 4]).unwrap(),
                )
                .unwrap();
                let st_type = TABLE.struct_type("Tests.ConcurrentStruct", &[TABLE.i32_type()]);
                let st = Py::new(
                    py,
                    DynWinRTStruct::new(Some(st_type.default_value()), None, true),
                )
                .unwrap();
                let cb = py.eval(c"lambda *args: None", None, None).unwrap().unbind();
                let del = Py::new(
                    py,
                    DynWinRtDelegate {
                        value: Mutex::new(Some(Arc::new(
                            create_python_delegate(
                                GUID::from_u128(0x5c120286_99f3_4c2a_8e4f_1b9f4e6a9c03),
                                vec![],
                                cb,
                            )
                            .unwrap(),
                        ))),
                        ownership: NativeOwnership::None,
                    },
                )
                .unwrap();
                (val, arr, st, del)
            });

            let barrier = Arc::new(Barrier::new(5));
            let mut handles = Vec::new();
            for worker in 0..4 {
                let b = Arc::clone(&barrier);
                let (v, a, s, d) = Python::attach(|py| {
                    (
                        val.clone_ref(py),
                        arr.clone_ref(py),
                        st.clone_ref(py),
                        del.clone_ref(py),
                    )
                });
                handles.push(std::thread::spawn(move || {
                    b.wait();
                    for _ in 0..50 {
                        let _ = v.get().is_released();
                        let _ = v.get().to_number();
                        let _ = a.get().__len__();
                        let _ = s.get().get_i32(0);
                        let _ = s.get().set_i32(0, worker);
                        let _ = d.get().is_released();
                    }
                }));
            }
            let b = Arc::clone(&barrier);
            let release_handle = std::thread::spawn(move || {
                b.wait();
                val.get().release().unwrap();
                arr.get().release().unwrap();
                st.get().release().unwrap();
                del.get().release().unwrap();
            });
            for handle in handles {
                handle.join().unwrap();
            }
            release_handle.join().unwrap();
        }
    }

    #[test]
    fn reentrant_com_addref_and_qi_never_deadlock_container_mutexes() {
        use std::ffi::c_void;
        use std::sync::atomic::AtomicU32;

        type ReenterFn = Box<dyn Fn() + Send + Sync>;

        #[repr(C)]
        struct ReentrantProbe {
            vtable: *const windows::core::IUnknown_Vtbl,
            references: AtomicU32,
            reenter: Mutex<Option<ReenterFn>>,
            reentered: Arc<AtomicUsize>,
        }

        impl ReentrantProbe {
            const VTABLE: windows::core::IUnknown_Vtbl = windows::core::IUnknown_Vtbl {
                QueryInterface: Self::query_interface,
                AddRef: Self::add_ref,
                Release: Self::release,
            };

            fn new() -> (IUnknown, Arc<AtomicUsize>, *const Self) {
                let reentered = Arc::new(AtomicUsize::new(0));
                let raw = Box::into_raw(Box::new(Self {
                    vtable: &Self::VTABLE,
                    references: AtomicU32::new(1),
                    reenter: Mutex::new(None),
                    reentered: Arc::clone(&reentered),
                }));
                let unknown = unsafe { IUnknown::from_raw(raw.cast()) };
                (unknown, reentered, raw)
            }

            unsafe fn set_reenter(raw: *const Self, callback: Option<ReenterFn>) {
                *unsafe { &*raw }.reenter.lock().unwrap() = callback;
            }

            fn invoke_reenter(&self) {
                if let Ok(mut guard) = self.reenter.try_lock()
                    && let Some(cb) = guard.take()
                {
                    drop(guard);
                    cb();
                    self.reentered.fetch_add(1, Ordering::SeqCst);
                }
            }

            unsafe extern "system" fn query_interface(
                this: *mut c_void,
                iid: *const GUID,
                interface: *mut *mut c_void,
            ) -> windows::core::HRESULT {
                let probe = unsafe { &*(this as *const Self) };
                probe.invoke_reenter();
                let iid = unsafe { *iid };
                const IID_IASYNC_INFO: GUID =
                    GUID::from_u128(0x00000036_0000_0000_c000_000000000046);
                if iid == IUnknown::IID
                    || iid == IInspectable::IID
                    || iid == windows::core::imp::IAgileObject::IID
                    || iid == IID_IASYNC_INFO
                {
                    probe.references.fetch_add(1, Ordering::Relaxed);
                    unsafe { *interface = this };
                    return windows::core::HRESULT(0);
                }
                unsafe { *interface = std::ptr::null_mut() };
                windows::Win32::Foundation::E_NOINTERFACE
            }

            unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
                let probe = unsafe { &*(this as *const Self) };
                let next = probe.references.fetch_add(1, Ordering::Relaxed) + 1;
                probe.invoke_reenter();
                next
            }

            unsafe extern "system" fn release(this: *mut c_void) -> u32 {
                let probe = unsafe { &*(this as *const Self) };
                let prev = probe.references.fetch_sub(1, Ordering::AcqRel);
                if prev == 1 {
                    drop(unsafe { Box::from_raw(this as *mut Self) });
                    return 0;
                }
                prev - 1
            }
        }

        Python::initialize();
        Python::attach(|py| {
            // 1. DynWinRTValue: AddRef during receiver() and QI during snapshot_object() (Async)
            let (obj, reentered, raw) = ReentrantProbe::new();
            let val = Py::new(
                py,
                DynWinRTValue::new(dynwinrt::WinRTValue::object(obj.clone())),
            )
            .unwrap();
            let val_for_cb = val.clone_ref(py);
            unsafe {
                ReentrantProbe::set_reenter(
                    raw,
                    Some(Box::new(move || {
                        assert!(!val_for_cb.get().is_released());
                        assert!(!val_for_cb.get().is_null());
                    })),
                );
            }
            let _pinned = val.get().receiver("reentrant_test").unwrap();
            assert_eq!(reentered.load(Ordering::SeqCst), 1);
            val.get().release().unwrap();

            // Async path: snapshot_object() calls QueryInterface on AsyncInfo.info outside Mutex
            let async_val = Py::new(
                py,
                DynWinRTValue::new(dynwinrt::WinRTValue::Async(dynwinrt::AsyncInfo {
                    info: obj.cast().unwrap(),
                    async_type: TABLE.async_action(),
                })),
            )
            .unwrap();
            let async_for_cb = async_val.clone_ref(py);
            unsafe {
                ReentrantProbe::set_reenter(
                    raw,
                    Some(Box::new(move || {
                        assert!(!async_for_cb.get().is_released());
                    })),
                );
            }
            assert!(async_val.get().snapshot_object().unwrap().is_some());
            assert_eq!(reentered.load(Ordering::SeqCst), 2);
            async_val.get().release().unwrap();

            // 2. DynWinRTArray: element read AddRef re-enters array without deadlocking Mutex
            let arr = Py::new(
                py,
                DynWinRTArray::new(
                    Some(dynwinrt::ArrayData::from_values(
                        TABLE.object(),
                        &[dynwinrt::WinRTValue::object(obj.clone())],
                    )),
                    None,
                    true,
                ),
            )
            .unwrap();
            let arr_for_cb = arr.clone_ref(py);
            unsafe {
                ReentrantProbe::set_reenter(
                    raw,
                    Some(Box::new(move || {
                        assert!(!arr_for_cb.get().is_released());
                        assert_eq!(arr_for_cb.get().__len__().unwrap(), 1);
                    })),
                );
            }
            let elem = DynWinRTArray::get(arr.bind(py), 0).unwrap();
            assert_eq!(reentered.load(Ordering::SeqCst), 3);
            elem.get().release().unwrap();
            arr.get().release().unwrap();

            // 3. DynWinRTStruct: get_object AddRef re-enters struct without deadlocking Mutex
            let st_type = TABLE.struct_type("Tests.ReentrantStruct", &[TABLE.object()]);
            let mut st_data = st_type.default_value();
            st_data.set_field_object(0, Some(&obj)).unwrap();
            let st = Py::new(py, DynWinRTStruct::new(Some(st_data), None, true)).unwrap();
            let st_for_cb = st.clone_ref(py);
            unsafe {
                ReentrantProbe::set_reenter(
                    raw,
                    Some(Box::new(move || {
                        assert!(!st_for_cb.get().is_released());
                    })),
                );
            }
            let field = DynWinRTStruct::get_object(st.bind(py), 0).unwrap();
            assert_eq!(reentered.load(Ordering::SeqCst), 4);
            field.get().release().unwrap();
            st.get().release().unwrap();

            unsafe { ReentrantProbe::set_reenter(raw, None) };
            drop(obj);
        });
    }

    #[test]
    fn attach_composition_gc_is_atomic_with_release() {
        use std::ffi::c_void;
        use std::sync::Barrier;
        use std::sync::atomic::AtomicU32;

        #[repr(C)]
        struct FakeFactoryVtbl {
            base: windows::core::IUnknown_Vtbl,
            get_iids: unsafe extern "system" fn(
                *mut c_void,
                *mut u32,
                *mut *mut GUID,
            ) -> windows::core::HRESULT,
            get_runtime_class_name:
                unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> windows::core::HRESULT,
            get_trust_level:
                unsafe extern "system" fn(*mut c_void, *mut i32) -> windows::core::HRESULT,
            create_instance: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *mut *mut c_void,
                *mut *mut c_void,
            ) -> windows::core::HRESULT,
        }

        #[repr(C)]
        struct FakeFactory {
            vtable: *const FakeFactoryVtbl,
            references: AtomicU32,
        }

        impl FakeFactory {
            const VTABLE: FakeFactoryVtbl = FakeFactoryVtbl {
                base: windows::core::IUnknown_Vtbl {
                    QueryInterface: Self::qi,
                    AddRef: Self::add_ref,
                    Release: Self::release,
                },
                get_iids: Self::stub_iids,
                get_runtime_class_name: Self::stub_name,
                get_trust_level: Self::stub_trust,
                create_instance: Self::create_instance,
            };

            fn new() -> IUnknown {
                let raw = Box::into_raw(Box::new(Self {
                    vtable: &Self::VTABLE,
                    references: AtomicU32::new(1),
                }));
                unsafe { IUnknown::from_raw(raw.cast()) }
            }

            unsafe extern "system" fn qi(
                this: *mut c_void,
                iid: *const GUID,
                out: *mut *mut c_void,
            ) -> windows::core::HRESULT {
                let iid = unsafe { *iid };
                if iid == IUnknown::IID || iid == windows::core::imp::IAgileObject::IID {
                    unsafe { Self::add_ref(this) };
                    unsafe { *out = this };
                    return windows::core::HRESULT(0);
                }
                unsafe { *out = std::ptr::null_mut() };
                windows::Win32::Foundation::E_NOINTERFACE
            }

            unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
                unsafe { &*(this as *const Self) }
                    .references
                    .fetch_add(1, Ordering::Relaxed)
                    + 1
            }

            unsafe extern "system" fn release(this: *mut c_void) -> u32 {
                let prev = unsafe { &*(this as *const Self) }
                    .references
                    .fetch_sub(1, Ordering::AcqRel);
                if prev == 1 {
                    drop(unsafe { Box::from_raw(this as *mut Self) });
                    return 0;
                }
                prev - 1
            }

            unsafe extern "system" fn stub_iids(
                _: *mut c_void,
                _: *mut u32,
                _: *mut *mut GUID,
            ) -> windows::core::HRESULT {
                windows::Win32::Foundation::E_NOTIMPL
            }

            unsafe extern "system" fn stub_name(
                _: *mut c_void,
                _: *mut *mut c_void,
            ) -> windows::core::HRESULT {
                windows::Win32::Foundation::E_NOTIMPL
            }

            unsafe extern "system" fn stub_trust(
                _: *mut c_void,
                _: *mut i32,
            ) -> windows::core::HRESULT {
                windows::Win32::Foundation::E_NOTIMPL
            }

            unsafe extern "system" fn create_instance(
                _this: *mut c_void,
                outer: *mut c_void,
                inner_out: *mut *mut c_void,
                instance_out: *mut *mut c_void,
            ) -> windows::core::HRESULT {
                let (inner, _) = QueryProbe::new();
                unsafe { *inner_out = inner.into_raw() };
                let outer_ref: IUnknown = unsafe { IUnknown::from_raw_borrowed(&outer) }
                    .unwrap()
                    .clone();
                unsafe { *instance_out = outer_ref.into_raw() };
                windows::core::HRESULT(0)
            }
        }

        Python::initialize();
        let table = dynwinrt::MetadataTable::new();
        let factory_iface = table
            .register_interface(
                "Tests.AtomicAttachFactory",
                GUID::from_u128(0x6d120286_99f3_4c2a_8e4f_1b9f4e6a9c04),
            )
            .add_method(
                "CreateInstance",
                dynwinrt::MethodSignature::new(&table)
                    .add_in(table.object())
                    .add_out(table.object())
                    .add_out(table.object()),
            );
        let factory_method = factory_iface.method(6).unwrap();
        let iid = windows::Foundation::IStringable::IID;
        let signature = dynwinrt::MethodSignature::new(&table).add_out(table.hstring());
        let typ = table
            .register_interface("Tests.AtomicAttachIStringable", iid)
            .add_method("ToString", signature.clone());
        let plan = dynwinrt::ComposedOverridePlan::new(vec![dynwinrt::ComposedOverrideInterface {
            definition: dynwinrt::WinRtInterfaceDefinition {
                name: "Tests.AtomicAttachIStringable".into(),
                interface_type: typ,
                required_iids: vec![],
                methods: vec![dynwinrt::WinRtMethodDefinition {
                    name: "ToString".into(),
                    vtable_index: 6,
                    signature,
                }],
            },
            overridden_slots: vec![6],
        }])
        .unwrap();
        let factory = FakeFactory::new();

        for _ in 0..32 {
            let (composed, controller) =
                dynwinrt::compose_winrt_with_override_plans_and_controller(
                    &factory,
                    &factory_method,
                    &[],
                    0,
                    0,
                    1,
                    true,
                    plan.clone(),
                    Arc::new(|_, _, _| Ok(vec![dynwinrt::WinRTValue::HString("x".into())])),
                )
                .unwrap();
            let (val, owner) = Python::attach(|py| {
                let val = Py::new(py, DynWinRTValue::new(composed)).unwrap();
                let owner = Py::new(
                    py,
                    DynWinRTCompositionOwner {
                        controller,
                        callbacks: Vec::new(),
                        interpreter: Arc::new(crate::implementation::InterpreterState::default()),
                        linked_live_count: Arc::new(AtomicUsize::new(0)),
                    },
                )
                .unwrap();
                (val, owner)
            });

            let (val_a, owner_a) = Python::attach(|py| (val.clone_ref(py), owner.clone_ref(py)));
            let val_r = Python::attach(|py| val.clone_ref(py));
            let barrier = Arc::new(Barrier::new(2));
            let b1 = Arc::clone(&barrier);
            let t1 = std::thread::spawn(move || {
                b1.wait();
                Python::attach(|py| {
                    DynWinRTValue::_attach_composition_gc(val_a.bind(py), owner_a.bind(py))
                        .unwrap();
                });
            });
            let b2 = Arc::clone(&barrier);
            let t2 = std::thread::spawn(move || {
                b2.wait();
                val_r.get().release().unwrap();
            });
            t1.join().unwrap();
            t2.join().unwrap();

            assert!(val.get().is_released());
            assert_eq!(
                owner.get().linked_live_count.load(Ordering::Acquire),
                0,
                "concurrent _attach_composition_gc + release must never leak linked_live_count"
            );
        }
    }

    #[test]
    fn struct_mutation_lease_excludes_fast_path_under_same_state_lock() {
        use std::sync::Barrier;

        Python::initialize();
        let st_type = TABLE.struct_type(
            "Tests.AtomicStructLease",
            &[TABLE.object(), TABLE.i32_type()],
        );
        for iter in 0..32 {
            let (st, null_val) = Python::attach(|py| {
                let st = Py::new(
                    py,
                    DynWinRTStruct::new(Some(st_type.default_value()), None, true),
                )
                .unwrap();
                st.get().set_i32(1, 100).unwrap();
                let null_val = Py::new(py, DynWinRTValue::new(dynwinrt::WinRTValue::Null)).unwrap();
                (st, null_val)
            });

            // Hold a real mutation guard acquired under the state lock and prove
            // fast-path set_i32, get_i32, and release all fail closed atomically
            // without losing updates when the lease is released.
            let guard = {
                let mut state = st.get().lock_state().unwrap();
                st.get().acquire_mutation_guard_locked(&mut state).unwrap()
            };
            assert!(st.get().is_mutating_flag());
            assert!(st.get().set_i32(1, 999).is_err());
            assert!(st.get().get_i32(1).is_err());
            assert!(st.get().release().is_err());
            drop(guard);
            assert!(!st.get().is_mutating_flag());
            assert_eq!(st.get().get_i32(1).unwrap(), 100);

            // Race fast-path set_i32 against detached set_object: if set_i32 returns Ok,
            // it must either run strictly before set_object's snapshot or strictly after
            // set_object's commit — never silently clobbered!
            let (st_a, st_b, null_b) =
                Python::attach(|py| (st.clone_ref(py), st.clone_ref(py), null_val.clone_ref(py)));
            let barrier = Arc::new(Barrier::new(2));
            let b1 = Arc::clone(&barrier);
            let target_val = 200 + iter;
            let t1 = std::thread::spawn(move || {
                b1.wait();
                st_a.get().set_i32(1, target_val).is_ok()
            });
            let b2 = Arc::clone(&barrier);
            let t2 = std::thread::spawn(move || {
                b2.wait();
                Python::attach(|py| {
                    DynWinRTStruct::set_object(st_b.bind(py), 0, null_b.bind(py)).is_ok()
                })
            });
            let fast_ok = t1.join().unwrap();
            let detached_ok = t2.join().unwrap();
            assert!(fast_ok || detached_ok);
            if fast_ok {
                assert_eq!(
                    st.get().get_i32(1).unwrap(),
                    target_val,
                    "successful fast-path set_i32 must never be clobbered by concurrent set_object"
                );
            }
            st.get().release().unwrap();
        }
    }

    #[test]
    fn native_owner_current_preserves_tls_error_info_on_uninitialized_thread() {
        const CHILD_ENV: &str = "DYNWINRT_PY_TEST_UNINIT_ERROR_INFO";
        if std::env::var_os(CHILD_ENV).is_none() {
            let exe = std::env::current_exe().unwrap();
            let status = std::process::Command::new(exe)
                .args([
                    "--exact",
                    "runtime::tests::native_owner_current_preserves_tls_error_info_on_uninitialized_thread",
                    "--nocapture",
                ])
                .env(CHILD_ENV, "1")
                .status()
                .unwrap();
            assert!(status.success(), "child process test failed: {status}");
            return;
        }

        #[link(name = "oleaut32")]
        unsafe extern "system" {
            fn CreateErrorInfo(pperrinfo: *mut *mut std::ffi::c_void) -> windows::core::HRESULT;
            fn SetErrorInfo(
                dwreserved: u32,
                perrinfo: *mut std::ffi::c_void,
            ) -> windows::core::HRESULT;
            fn GetErrorInfo(
                dwreserved: u32,
                pperrinfo: *mut *mut std::ffi::c_void,
            ) -> windows::core::HRESULT;
        }

        const IID_IERRORINFO: GUID = GUID::from_u128(0x1cf2b120_547d_101b_8e65_08002b2bd119);

        // Fresh process with no COM initialization: CoGetApartmentType returns CO_E_NOTINITIALIZED.
        assert_eq!(
            current_apartment_category(),
            ApartmentCategory::Uninitialized
        );

        let mut raw_create_err: *mut std::ffi::c_void = std::ptr::null_mut();
        assert_eq!(unsafe { CreateErrorInfo(&mut raw_create_err) }, S_OK);
        assert!(!raw_create_err.is_null());
        let create_err = unsafe { IUnknown::from_raw(raw_create_err) };
        let mut raw_err_info: *mut std::ffi::c_void = std::ptr::null_mut();
        assert_eq!(
            unsafe { create_err.query(&IID_IERRORINFO, &mut raw_err_info) },
            S_OK
        );
        assert!(!raw_err_info.is_null());
        let err_info = unsafe { IUnknown::from_raw(raw_err_info) };
        assert_eq!(unsafe { SetErrorInfo(0, err_info.as_raw()) }, S_OK);

        // NativeOwner::current() must NOT call windows' HRESULT::ok() -> GetErrorInfo().
        let owner = NativeOwner::current();
        assert_eq!(owner.apartment, ApartmentCategory::Uninitialized);

        // Verify TLS IErrorInfo is still intact and identical.
        let mut fetched_raw: *mut std::ffi::c_void = std::ptr::null_mut();
        assert_eq!(unsafe { GetErrorInfo(0, &mut fetched_raw) }, S_OK);
        assert_eq!(
            fetched_raw,
            err_info.as_raw(),
            "NativeOwner::current() cleared or replaced TLS IErrorInfo on an uninitialized thread"
        );
        let _fetched = unsafe { IUnknown::from_raw(fetched_raw) };

        // Ownerless scalar/array/struct probes must also skip CoGetApartmentType entirely.
        let scalar = DynWinRTValue::new(dynwinrt::WinRTValue::I32(42));
        assert!(scalar.probe_access_owner().is_none());
        assert!(scalar.probe_release_owner().is_none());
        let arr = DynWinRTArray::new(
            Some(dynwinrt::ArrayData::empty(TABLE.i32_type())),
            None,
            false,
        );
        assert!(arr.probe_owner().is_none());
        let st_type = TABLE.struct_type("Tests.OwnerlessStructProbe", &[TABLE.i32_type()]);
        let st = DynWinRTStruct::new(Some(st_type.default_value()), None, false);
        assert!(st.probe_owner().is_none());
    }

    #[test]
    fn agile_ownership_skips_thread_owner_and_preserves_quarantine_semantics() {
        Python::initialize();
        Python::attach(|_py| {
            let (probe, _counts) = QueryProbe::new();
            let agile =
                DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(probe.clone()), true);
            assert_eq!(agile.ownership, NativeOwnership::Agile);
            assert!(agile.ownership.owns_com());
            assert!(agile.ownership.thread_owner().is_none());
            assert!(agile.probe_access_owner().is_none());
            assert!(agile.probe_release_owner().is_none());
            assert!(!must_quarantine_ownership(NativeOwnership::Agile, true));
            assert!(must_quarantine_ownership(NativeOwnership::Agile, false));
            assert!(!must_quarantine_ownership(NativeOwnership::None, false));

            let non_agile =
                DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(probe.clone()), false);
            assert!(matches!(
                non_agile.ownership,
                NativeOwnership::ThreadBound(_)
            ));
            assert!(non_agile.ownership.owns_com());
            assert!(non_agile.ownership.thread_owner().is_some());
            assert!(non_agile.probe_access_owner().is_some());
            assert!(non_agile.probe_release_owner().is_some());

            agile.release().unwrap();
            non_agile.release().unwrap();
        });
    }

    fn cache_factory_probe(name: &str) -> Arc<QueryCounts> {
        let (probe, counts) = QueryProbe::new();
        APARTMENT_FACTORY_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            cache.owner = Some(NativeOwner::current());
            cache.insert_bounded(
                name.into(),
                CachedFactoryEntry {
                    iid: QueryProbe::SUPPORTED,
                    factory: Arc::new(dynwinrt::ComObject::new(probe)),
                    is_agile: false,
                    identity_raw: None,
                },
            );
        });
        counts
    }

    #[test]
    fn detached_factory_pin_survives_reentrant_drain_without_com_refcount_churn() {
        Python::initialize();
        thread::spawn(|| {
            Python::attach(|py| {
                let name = "Tests.ReentrantFactory";
                let counts = cache_factory_probe(name);
                detach_native(py, (), |_| {
                    let pin = cached_factory(name, QueryProbe::SUPPORTED).unwrap();
                    assert_eq!(Arc::strong_count(&pin.factory), 2);
                    let (owner, entries) =
                        APARTMENT_FACTORY_CACHE.with(|cell| cell.borrow_mut().take_all());
                    assert!(!interpreter_shutting_down());
                    assert_eq!(owner, Some(NativeOwner::current()));
                    dispose_factory_entries(FactoryRelease::Detached, owner, entries);
                    assert_eq!(Arc::strong_count(&pin.factory), 1);
                    assert_eq!(counts.addrefs.load(Ordering::SeqCst), 0);
                    assert_eq!(counts.releases.load(Ordering::SeqCst), 0);
                    drop(pin);
                    assert_eq!(counts.releases.load(Ordering::SeqCst), 1);
                    assert_eq!(counts.wrong_thread_releases.load(Ordering::SeqCst), 0);
                });
            });
        })
        .join()
        .unwrap();
    }

    #[test]
    fn activation_factory_cache_clears_on_apartment_leave_and_enforces_cap() {
        Python::initialize();
        thread::spawn(|| {
            Python::attach(|py| {
                // Verify bounded cap eviction (256 entries) in ApartmentFactoryCache directly.
                let (probe, _counts) = QueryProbe::new();
                let mut cache = ApartmentFactoryCache::new();
                let dummy_owner = NativeOwner::current();
                cache.owner = Some(dummy_owner);
                for i in 0..(ACTIVATION_FACTORY_CACHE_CAP + 5) {
                    let evicted = cache.insert_bounded(
                        format!("Tests.Class{i}"),
                        CachedFactoryEntry {
                            iid: GUID::from_u128(i as u128 + 1),
                            factory: Arc::new(dynwinrt::ComObject::new(probe.clone())),
                            is_agile: true,
                            identity_raw: Some(probe.as_raw() as usize),
                        },
                    );
                    if i < ACTIVATION_FACTORY_CACHE_CAP {
                        assert!(evicted.is_none());
                    } else {
                        assert!(evicted.is_some());
                    }
                }
                assert_eq!(cache.total_entries, ACTIVATION_FACTORY_CACHE_CAP);
                let _ = cache.take_all();
                assert_eq!(cache.total_entries, 0);

                // Live STA RoApartment cycle: cache populates on first call, hits on second,
                // survives caller release(), and clears deterministically before RoUninitialize().
                const IID_URI_FACTORY: GUID =
                    GUID::from_u128(0x44a9796f_723e_4fdf_a218_033e75b0c084);
                let mut apt = RoApartment::new(Some(RO_INIT_SINGLETHREADED.0)).unwrap();
                apt.initialize().unwrap();
                let name = PyString::new(py, "Windows.Foundation.Uri");
                let iid = WinGUID(IID_URI_FACTORY);

                let first = DynWinRTValue::_cached_activation_factory(py, &name, &iid).unwrap();
                let cached_count = APARTMENT_FACTORY_CACHE.with(|c| c.borrow().total_entries);
                assert_eq!(cached_count, 1);
                let id1 = first.get().fast_identity_raw(first.bind(py)).unwrap();
                assert_ne!(id1, 0);
                first.get().release().unwrap();

                let second = DynWinRTValue::_cached_activation_factory(py, &name, &iid).unwrap();
                let id2 = second.get().fast_identity_raw(second.bind(py)).unwrap();
                assert_eq!(id1, id2);
                assert_eq!(second.get().known_iid, Some(IID_URI_FACTORY));
                second.get().release().unwrap();

                // Leave apartment via finish_with_drain -> cache must clear BEFORE RoUninitialize().
                apt.finish_with_drain("test leave", || Ok(())).unwrap();
                let after_leave = APARTMENT_FACTORY_CACHE.with(|c| c.borrow().total_entries);
                assert_eq!(after_leave, 0);
            });
        })
        .join()
        .unwrap();
    }

    #[test]
    fn cached_identity_raw_and_same_iid_cast_skip_redundant_qi() {
        use std::ffi::c_void;
        use std::sync::atomic::AtomicU32;

        #[repr(C)]
        struct CountingProbe {
            vtable: *const windows::core::IUnknown_Vtbl,
            refs: AtomicU32,
            iunknown_qis: Arc<AtomicUsize>,
            target_qis: Arc<AtomicUsize>,
        }

        const TARGET_IID: GUID = GUID::from_u128(0x71001122_3344_5566_7788_99aabbccddee);

        impl CountingProbe {
            const VTABLE: windows::core::IUnknown_Vtbl = windows::core::IUnknown_Vtbl {
                QueryInterface: Self::qi,
                AddRef: Self::add_ref,
                Release: Self::release,
            };

            fn new() -> (IUnknown, Arc<AtomicUsize>, Arc<AtomicUsize>) {
                let iunknown_qis = Arc::new(AtomicUsize::new(0));
                let target_qis = Arc::new(AtomicUsize::new(0));
                let raw = Box::into_raw(Box::new(Self {
                    vtable: &Self::VTABLE,
                    refs: AtomicU32::new(1),
                    iunknown_qis: Arc::clone(&iunknown_qis),
                    target_qis: Arc::clone(&target_qis),
                }));
                (
                    unsafe { IUnknown::from_raw(raw.cast()) },
                    iunknown_qis,
                    target_qis,
                )
            }

            unsafe extern "system" fn qi(
                this: *mut c_void,
                iid: *const GUID,
                out: *mut *mut c_void,
            ) -> windows::core::HRESULT {
                let obj = unsafe { &*this.cast::<Self>() };
                let iid = unsafe { *iid };
                if iid == IUnknown::IID {
                    obj.iunknown_qis.fetch_add(1, Ordering::SeqCst);
                    unsafe { Self::add_ref(this) };
                    unsafe { *out = this };
                    return S_OK;
                }
                if iid == TARGET_IID {
                    obj.target_qis.fetch_add(1, Ordering::SeqCst);
                    unsafe { Self::add_ref(this) };
                    unsafe { *out = this };
                    return S_OK;
                }
                if iid == windows::core::imp::IAgileObject::IID {
                    unsafe { Self::add_ref(this) };
                    unsafe { *out = this };
                    return S_OK;
                }
                unsafe { *out = std::ptr::null_mut() };
                windows::Win32::Foundation::E_NOINTERFACE
            }

            unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
                unsafe { &*this.cast::<Self>() }
                    .refs
                    .fetch_add(1, Ordering::SeqCst)
                    + 1
            }

            unsafe extern "system" fn release(this: *mut c_void) -> u32 {
                let rem = unsafe { &*this.cast::<Self>() }
                    .refs
                    .fetch_sub(1, Ordering::SeqCst)
                    - 1;
                if rem == 0 {
                    unsafe { drop(Box::from_raw(this.cast::<Self>())) };
                }
                rem
            }
        }

        Python::initialize();
        Python::attach(|py| {
            let (obj, iunknown_qis, target_qis) = CountingProbe::new();
            let detached = DetachedValue::resolve(dynwinrt::WinRTValue::object(obj)).unwrap();
            assert_eq!(iunknown_qis.load(Ordering::SeqCst), 1);
            let py_val = tracked_detached_value(py, detached).unwrap();

            // Repeated identity_raw() must hit the AtomicUsize cache with 0 extra QI(IUnknown).
            let id1 = DynWinRTValue::identity_raw(py_val.bind(py)).unwrap();
            let id2 = DynWinRTValue::identity_raw(py_val.bind(py)).unwrap();
            assert_eq!(id1, id2);
            assert_eq!(iunknown_qis.load(Ordering::SeqCst), 1);

            // First cast(TARGET_IID) runs 1 QI(TARGET_IID) and propagates identity_raw without QI(IUnknown).
            let casted1 = DynWinRTValue::cast(py_val.bind(py), &WinGUID(TARGET_IID)).unwrap();
            assert_eq!(target_qis.load(Ordering::SeqCst), 1);
            assert_eq!(iunknown_qis.load(Ordering::SeqCst), 1);
            assert_eq!(DynWinRTValue::identity_raw(casted1.bind(py)).unwrap(), id1);
            assert_eq!(iunknown_qis.load(Ordering::SeqCst), 1);

            // Second cast(TARGET_IID) on `casted1` hits known_iid fast path: 0 extra QI!
            let casted2 = DynWinRTValue::cast(casted1.bind(py), &WinGUID(TARGET_IID)).unwrap();
            assert_eq!(target_qis.load(Ordering::SeqCst), 1);
            assert_eq!(iunknown_qis.load(Ordering::SeqCst), 1);

            casted2.get().release().unwrap();
            casted1.get().release().unwrap();
            py_val.get().release().unwrap();
        });
    }

    #[test]
    fn p5_paths_never_call_com_addref_release_or_qi_on_gil() {
        use std::ffi::c_void;
        use std::sync::atomic::AtomicU32;

        #[repr(C)]
        struct GilCheckingComVtbl {
            base: windows::core::IUnknown_Vtbl,
            get_iids: unsafe extern "system" fn(
                *mut c_void,
                *mut u32,
                *mut *mut GUID,
            ) -> windows::core::HRESULT,
            get_runtime_class_name:
                unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> windows::core::HRESULT,
            get_trust_level:
                unsafe extern "system" fn(*mut c_void, *mut i32) -> windows::core::HRESULT,
            set_obj: unsafe extern "system" fn(*mut c_void, *mut c_void) -> windows::core::HRESULT,
            obj_to_bool: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *mut bool,
            ) -> windows::core::HRESULT,
            two_obj: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *mut c_void,
                *mut bool,
            ) -> windows::core::HRESULT,
        }

        #[repr(C)]
        struct GilCheckingCom {
            vtable: *const GilCheckingComVtbl,
            refs: AtomicU32,
            on_gil_calls: Arc<AtomicUsize>,
        }

        const TEST_IID: GUID = GUID::from_u128(0x88112233_4455_6677_8899_aabbccddeeff);

        impl GilCheckingCom {
            const VTABLE: GilCheckingComVtbl = GilCheckingComVtbl {
                base: windows::core::IUnknown_Vtbl {
                    QueryInterface: Self::qi,
                    AddRef: Self::add_ref,
                    Release: Self::release,
                },
                get_iids: Self::stub_iids,
                get_runtime_class_name: Self::stub_name,
                get_trust_level: Self::stub_trust,
                set_obj: Self::set_obj,
                obj_to_bool: Self::obj_to_bool,
                two_obj: Self::two_obj,
            };

            fn new() -> (IUnknown, Arc<AtomicUsize>) {
                let on_gil_calls = Arc::new(AtomicUsize::new(0));
                let raw = Box::into_raw(Box::new(Self {
                    vtable: &Self::VTABLE,
                    refs: AtomicU32::new(1),
                    on_gil_calls: Arc::clone(&on_gil_calls),
                }));
                (unsafe { IUnknown::from_raw(raw.cast()) }, on_gil_calls)
            }

            fn record_if_gil(this: *mut c_void) {
                if python_gil_held() {
                    unsafe { &*this.cast::<Self>() }
                        .on_gil_calls
                        .fetch_add(1, Ordering::SeqCst);
                }
            }

            unsafe extern "system" fn qi(
                this: *mut c_void,
                iid: *const GUID,
                out: *mut *mut c_void,
            ) -> windows::core::HRESULT {
                Self::record_if_gil(this);
                let iid = unsafe { *iid };
                if iid == IUnknown::IID
                    || iid == IInspectable::IID
                    || iid == windows::core::imp::IAgileObject::IID
                    || iid == TEST_IID
                {
                    unsafe { Self::add_ref(this) };
                    unsafe { *out = this };
                    return S_OK;
                }
                unsafe { *out = std::ptr::null_mut() };
                windows::Win32::Foundation::E_NOINTERFACE
            }

            unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
                Self::record_if_gil(this);
                unsafe { &*this.cast::<Self>() }
                    .refs
                    .fetch_add(1, Ordering::SeqCst)
                    + 1
            }

            unsafe extern "system" fn release(this: *mut c_void) -> u32 {
                Self::record_if_gil(this);
                let rem = unsafe { &*this.cast::<Self>() }
                    .refs
                    .fetch_sub(1, Ordering::SeqCst)
                    - 1;
                if rem == 0 {
                    unsafe { drop(Box::from_raw(this.cast::<Self>())) };
                }
                rem
            }

            unsafe extern "system" fn stub_iids(
                _: *mut c_void,
                _: *mut u32,
                _: *mut *mut GUID,
            ) -> windows::core::HRESULT {
                windows::Win32::Foundation::E_NOTIMPL
            }

            unsafe extern "system" fn stub_name(
                _: *mut c_void,
                _: *mut *mut c_void,
            ) -> windows::core::HRESULT {
                windows::Win32::Foundation::E_NOTIMPL
            }

            unsafe extern "system" fn stub_trust(
                _: *mut c_void,
                _: *mut i32,
            ) -> windows::core::HRESULT {
                windows::Win32::Foundation::E_NOTIMPL
            }

            unsafe extern "system" fn set_obj(
                this: *mut c_void,
                _arg: *mut c_void,
            ) -> windows::core::HRESULT {
                Self::record_if_gil(this);
                S_OK
            }

            unsafe extern "system" fn obj_to_bool(
                this: *mut c_void,
                arg: *mut c_void,
                out: *mut bool,
            ) -> windows::core::HRESULT {
                Self::record_if_gil(this);
                unsafe { *out = !arg.is_null() };
                S_OK
            }

            unsafe extern "system" fn two_obj(
                this: *mut c_void,
                a: *mut c_void,
                b: *mut c_void,
                out: *mut bool,
            ) -> windows::core::HRESULT {
                Self::record_if_gil(this);
                unsafe { *out = !a.is_null() && !b.is_null() };
                S_OK
            }
        }

        Python::initialize();
        Python::attach(|py| {
            let table = dynwinrt::MetadataTable::new();
            let iface = table
                .register_interface("Tests.GilCheckingCom", TEST_IID)
                .add_method(
                    "SetObj",
                    dynwinrt::MethodSignature::new(&table).add_in(table.object()),
                )
                .add_method(
                    "ObjToBool",
                    dynwinrt::MethodSignature::new(&table)
                        .add_in(table.object())
                        .add_out(table.bool_type()),
                )
                .add_method(
                    "TwoObj",
                    dynwinrt::MethodSignature::new(&table)
                        .add_in(table.object())
                        .add_in(table.object())
                        .add_out(table.bool_type()),
                );

            let (raw_recv, recv_on_gil) = GilCheckingCom::new();
            let (raw_arg, arg_on_gil) = GilCheckingCom::new();
            // Construct uncached-identity DynWinRTValue so identity_raw() exercises cache miss.
            let recv = Bound::new(
                py,
                DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(raw_recv), true),
            )
            .unwrap();
            let arg = Bound::new(
                py,
                DynWinRTValue::new_managed(dynwinrt::WinRTValue::object(raw_arg), true),
            )
            .unwrap();
            let released = Py::new(py, DynWinRTValue::from_i32(0)).unwrap();
            released.get().release().unwrap();

            // 1. identity_raw() cache miss
            assert_ne!(DynWinRTValue::identity_raw(&recv).unwrap(), 0);
            // 2. cast() different-IID + same-IID fast path
            let c1 = DynWinRTValue::cast(&recv, &WinGUID(TEST_IID)).unwrap();
            let c2 = DynWinRTValue::cast(c1.bind(py), &WinGUID(TEST_IID)).unwrap();
            // 3. set_obj, invoke_obj_to_bool
            DynWinRTMethodHandle(iface.method(6).unwrap())
                .set_obj(py, &recv, &arg)
                .unwrap();
            assert!(
                DynWinRTMethodHandle(iface.method(7).unwrap())
                    .invoke_obj_to_bool(py, &recv, &arg)
                    .unwrap()
            );
            // 4. invoke() [a0], [a0, a1], and [a0, released] rollback
            let m_two = DynWinRTMethodHandle(iface.method(8).unwrap());
            assert!(
                m_two
                    .invoke(
                        py,
                        &recv,
                        vec![
                            arg.clone().into_any().unbind(),
                            arg.clone().into_any().unbind()
                        ]
                    )
                    .unwrap()
                    .get()
                    .to_bool()
                    .unwrap()
            );
            assert!(
                m_two
                    .invoke(
                        py,
                        &recv,
                        vec![arg.clone().into_any().unbind(), released.into_any()]
                    )
                    .is_err()
            );

            assert_eq!(
                recv_on_gil.load(Ordering::SeqCst),
                0,
                "receiver COM AddRef/Release/QI ran with Python GIL held"
            );
            assert_eq!(
                arg_on_gil.load(Ordering::SeqCst),
                0,
                "argument COM AddRef/Release/QI ran with Python GIL held"
            );

            // Release off-GIL before test teardown.
            let c1_val = c1
                .get()
                .lock_state()
                .unwrap()
                .value
                .take()
                .map(PinnedArcReceiver);
            let c2_val = c2
                .get()
                .lock_state()
                .unwrap()
                .value
                .take()
                .map(PinnedArcReceiver);
            let r_val = recv
                .get()
                .lock_state()
                .unwrap()
                .value
                .take()
                .map(PinnedArcReceiver);
            let a_val = arg
                .get()
                .lock_state()
                .unwrap()
                .value
                .take()
                .map(PinnedArcReceiver);
            detach_native(py, (c1_val, c2_val), drop);
            detach_native(py, (r_val, a_val), drop);
        });
    }

    #[test]
    fn detached_value_propagates_verified_provenance_and_cast_fails_closed_on_is_inspectable() {
        use std::ffi::c_void;
        use std::sync::atomic::AtomicU32;

        const INTEROP_IID: GUID = GUID::from_u128(0x73001122_3344_5566_7788_99aabbccddee);

        #[repr(C)]
        struct ProvenanceProbe {
            vtable: *const windows::core::IUnknown_Vtbl,
            refs: AtomicU32,
            inspectable_qis: Arc<AtomicUsize>,
            interop_qis: Arc<AtomicUsize>,
        }

        impl ProvenanceProbe {
            const VTABLE: windows::core::IUnknown_Vtbl = windows::core::IUnknown_Vtbl {
                QueryInterface: Self::qi,
                AddRef: Self::add_ref,
                Release: Self::release,
            };

            fn new() -> (IUnknown, Arc<AtomicUsize>, Arc<AtomicUsize>) {
                let inspectable_qis = Arc::new(AtomicUsize::new(0));
                let interop_qis = Arc::new(AtomicUsize::new(0));
                let raw = Box::into_raw(Box::new(Self {
                    vtable: &Self::VTABLE,
                    refs: AtomicU32::new(1),
                    inspectable_qis: Arc::clone(&inspectable_qis),
                    interop_qis: Arc::clone(&interop_qis),
                }));
                (
                    unsafe { IUnknown::from_raw(raw.cast()) },
                    inspectable_qis,
                    interop_qis,
                )
            }

            unsafe extern "system" fn qi(
                this: *mut c_void,
                iid: *const GUID,
                out: *mut *mut c_void,
            ) -> windows::core::HRESULT {
                let obj = unsafe { &*this.cast::<Self>() };
                let iid = unsafe { *iid };
                if iid == IInspectable::IID {
                    obj.inspectable_qis.fetch_add(1, Ordering::SeqCst);
                    unsafe { Self::add_ref(this) };
                    unsafe { *out = this };
                    return S_OK;
                }
                if iid == INTEROP_IID {
                    obj.interop_qis.fetch_add(1, Ordering::SeqCst);
                    unsafe { Self::add_ref(this) };
                    unsafe { *out = this };
                    return S_OK;
                }
                if iid == IUnknown::IID || iid == windows::core::imp::IAgileObject::IID {
                    unsafe { Self::add_ref(this) };
                    unsafe { *out = this };
                    return S_OK;
                }
                unsafe { *out = std::ptr::null_mut() };
                windows::Win32::Foundation::E_NOINTERFACE
            }

            unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
                unsafe { &*this.cast::<Self>() }
                    .refs
                    .fetch_add(1, Ordering::SeqCst)
                    + 1
            }

            unsafe extern "system" fn release(this: *mut c_void) -> u32 {
                let rem = unsafe { &*this.cast::<Self>() }
                    .refs
                    .fetch_sub(1, Ordering::SeqCst)
                    - 1;
                if rem == 0 {
                    unsafe { drop(Box::from_raw(this.cast::<Self>())) };
                }
                rem
            }
        }

        Python::initialize();
        Python::attach(|py| {
            let (raw_obj, inspectable_qis, interop_qis) = ProvenanceProbe::new();
            let queried =
                dynwinrt::WinRTValue::query_interface(&raw_obj, &IInspectable::IID).unwrap();
            assert_eq!(inspectable_qis.load(Ordering::SeqCst), 1);
            let detached = DetachedValue::resolve(queried).unwrap();
            assert_eq!(detached.known_iid, Some(IInspectable::IID));
            let py_val = tracked_detached_value(py, detached).unwrap();
            assert_eq!(py_val.get().known_iid, Some(IInspectable::IID));

            // Matching cast(IInspectable::IID) skips QI (0 additional QI calls) and preserves is_inspectable=true.
            let same = DynWinRTValue::cast(py_val.bind(py), &WinGUID(IInspectable::IID)).unwrap();
            assert_eq!(inspectable_qis.load(Ordering::SeqCst), 1);
            match &*same.get().snapshot_live_arc().unwrap() {
                dynwinrt::WinRTValue::Object(obj) => {
                    assert_eq!(obj.known_iid(), IInspectable::IID);
                    assert!(obj.is_inspectable());
                }
                other => panic!("expected Object, got {other:?}"),
            }

            // Different cast(INTEROP_IID) runs 1 QI and MUST reset is_inspectable=false!
            let interop = DynWinRTValue::cast(py_val.bind(py), &WinGUID(INTEROP_IID)).unwrap();
            assert_eq!(interop_qis.load(Ordering::SeqCst), 1);
            match &*interop.get().snapshot_live_arc().unwrap() {
                dynwinrt::WinRTValue::Object(obj) => {
                    assert_eq!(obj.known_iid(), INTEROP_IID);
                    assert!(!obj.is_inspectable());
                }
                other => panic!("expected Object, got {other:?}"),
            }

            // Second cast(INTEROP_IID) hits known_iid fast path: 0 additional QIs!
            let interop2 = DynWinRTValue::cast(interop.bind(py), &WinGUID(INTEROP_IID)).unwrap();
            assert_eq!(interop_qis.load(Ordering::SeqCst), 1);

            interop2.get().release().unwrap();
            interop.get().release().unwrap();
            same.get().release().unwrap();
            py_val.get().release().unwrap();
        });
    }
}
