// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python `asyncio` + GIL-released blocking bridge for `dynwinrt::win32::io::IocpRuntime`.
//!
//! Architecture invariants:
//! - Core `IocpRuntime` owns all OS-visible `OVERLAPPED` structs and private
//!   I/O byte buffers; Python buffers are NEVER touched by native IOCP workers.
//! - One pinned background relay thread (`dynwinrt-py-win32-io-relay`) consumes
//!   terminal `IoCompletion` records from the core `mpsc::Receiver` and posts
//!   delivery callbacks to the captured `asyncio` event loop via
//!   `Python::attach` + `loop.call_soon_threadsafe(...)`.
//! - `IoCompletion` (carrying `OwnedResourceAsyncLease` and `CapacityPermit`)
//!   is ALWAYS dropped BEFORE `future.set_result` / `future.set_exception`, so
//!   immediately closing the file handle after `await op` never races with
//!   lease teardown.
//! - Cancelling the `asyncio.Future` invokes `IoCancellation::cancel()`
//!   (`CancelIoEx`) via `future.add_done_callback(...)`.
//! - An `atexit` hook (`_shutdown_io_relay`) cancels pending operations and
//!   drains all retained `Py<PyAny>` references while the interpreter is alive.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, LazyLock, Mutex};

use dynwinrt::win32::io::{IoCancellation, IoCompletion, IoError, IoKind, IocpRuntime, PreparedIo};
use pyo3::exceptions::{PyBufferError, PyOSError, PyRuntimeError, PyValueError};
use pyo3::gc::{PyTraverseError, PyVisit};
use pyo3::prelude::*;

use crate::com_automation::{NativeSend, drop_detached_if_attached};
use crate::win32::{
    DynWin32Resource, copy_into_writable_buffer, snapshot_readonly_buffer, validate_writable_buffer,
};

const ERROR_OPERATION_ABORTED: u32 = 995;

static NEXT_IO_TOKEN: AtomicU64 = AtomicU64::new(1);
static RELAY_SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static COMPLETIONS: LazyLock<Result<PyCompletionRelay, String>> =
    LazyLock::new(PyCompletionRelay::new);

fn last_error(message: impl Into<String>, code: u32) -> PyErr {
    use dynwinrt::error_catalog::{ErrorLanguage, ErrorSurface, classify_win32_error};
    let err = PyOSError::new_err((0, message.into(), Option::<String>::None, code as i32));
    crate::errors::annotate(
        err,
        ErrorSurface::Win32,
        classify_win32_error(code, ErrorLanguage::Python),
        None,
    )
}

fn map_io_error(error: IoError) -> PyErr {
    match error.code() {
        Some(code) => last_error(error.to_string(), code),
        None => {
            let msg = error.to_string();
            if msg.contains("requires") || msg.contains("exceeds") || msg.contains("Invalid") {
                PyValueError::new_err(msg)
            } else {
                PyRuntimeError::new_err(msg)
            }
        }
    }
}

struct PendingAsyncIo {
    future: Py<PyAny>,
    retired: Option<Py<PyAny>>,
    target_buffer: Option<Py<PyAny>>,
    expected_len: usize,
    kind: IoKind,
    cancellation: IoCancellation,
}

#[pyclass(frozen, module = "dynwinrt.dynwinrt._win32")]
struct _IoRetirement(Arc<AtomicBool>);

#[pymethods]
impl _IoRetirement {
    fn is_retired(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

struct RetireOnDrop(Arc<AtomicBool>);

impl Drop for RetireOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

// Shutdown takes only the Python record. The native guard stays registered
// until the relay receives the terminal packet, even with the gate closed.
struct RelaySlot {
    record: Option<PendingAsyncIo>,
    retirement: Option<RetireOnDrop>,
}

// Rust drops fields in declaration order: release the lease before publishing
// retirement on every discard path, including event-loop callback GC.
struct RelayCompletion {
    completion: IoCompletion,
    retirement: Option<RetireOnDrop>,
}

type PendingMap = Mutex<HashMap<u64, RelaySlot>>;

struct PyCompletionRelay {
    sender: Sender<IoCompletion>,
    pending: Arc<PendingMap>,
}

impl PyCompletionRelay {
    fn shared() -> PyResult<&'static Self> {
        if RELAY_SHUTTING_DOWN.load(Ordering::Acquire) {
            return Err(PyRuntimeError::new_err(
                "Win32 OVERLAPPED completion relay is shutting down",
            ));
        }
        COMPLETIONS
            .as_ref()
            .map_err(|error| PyRuntimeError::new_err(error.clone()))
    }

    fn new() -> Result<Self, String> {
        use windows::Win32::Foundation::HMODULE;
        use windows::Win32::System::LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN,
            GetModuleHandleExW,
        };

        // Pin this extension module so the relay thread cannot execute unmapped
        // instructions if the host unloads extension modules at shutdown.
        let mut module = HMODULE::default();
        unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                windows::core::PCWSTR(Self::new as *const () as *const u16),
                &mut module,
            )
        }
        .map_err(|error| {
            format!("Cannot pin the Python OVERLAPPED completion relay module: {error}")
        })?;

        let (sender, receiver) = channel::<IoCompletion>();
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let map = Arc::clone(&pending);

        std::thread::Builder::new()
            .name("dynwinrt-py-win32-io-relay".into())
            .spawn(move || {
                while let Ok(completion) = receiver.recv() {
                    deliver_to_event_loop(completion, &map);
                }
            })
            .map_err(|error| {
                format!("Failed to create Python OVERLAPPED completion relay: {error}")
            })?;

        Ok(Self { sender, pending })
    }

    fn register(&self, token: u64, slot: RelaySlot) -> PyResult<()> {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if RELAY_SHUTTING_DOWN.load(Ordering::Acquire) {
            return Err(PyRuntimeError::new_err(
                "Win32 OVERLAPPED completion relay is shutting down",
            ));
        }
        if pending.contains_key(&token) {
            return Err(PyRuntimeError::new_err(
                "Duplicate OVERLAPPED completion registration",
            ));
        }
        pending
            .try_reserve(1)
            .map_err(|_| PyRuntimeError::new_err("Unable to retain OVERLAPPED completion state"))?;
        pending.insert(token, slot);
        Ok(())
    }

    fn unregister(&self, token: u64) -> Option<RelaySlot> {
        self.pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&token)
    }
}

fn deliver_to_event_loop(completion: IoCompletion, pending: &PendingMap) {
    let token = completion.token();
    let mut deferred = Some(completion);
    // Claim Python references only inside the gate, so concurrent shutdown
    // can still find and wake the waiter if callback admission fails.
    if !RELAY_SHUTTING_DOWN.load(Ordering::Acquire) {
        crate::runtime::with_python_terminal_callback(|py| {
            let slot = pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&token);
            let Some(slot) = slot else { return };
            let completion = RelayCompletion {
                completion: deferred.take().expect("pending completion"),
                retirement: slot.retirement,
            };
            if let Some(record) = slot.record {
                schedule_delivery(py, completion, record);
            } else {
                drop_detached_if_attached(NativeSend(completion));
            }
        });
    }
    if let Some(completion) = deferred {
        drop(completion);
        let mut map = pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = map.get_mut(&token) {
            // Leave any Python references for shutdown on an attached thread.
            if slot.record.is_none() {
                map.remove(&token);
            } else {
                slot.retirement = None;
            }
        }
    }
}

fn schedule_delivery(py: Python<'_>, completion: RelayCompletion, record: PendingAsyncIo) {
    let event_loop = match record.future.call_method0(py, "get_loop") {
        Ok(loop_obj) => loop_obj,
        Err(_) => {
            drop_detached_if_attached(NativeSend(completion));
            drop(record);
            return;
        }
    };
    let is_closed = event_loop
        .call_method0(py, "is_closed")
        .and_then(|value| value.extract::<bool>(py))
        .unwrap_or(true);
    if is_closed {
        drop_detached_if_attached(NativeSend(completion));
        drop(record);
        drop(event_loop);
        return;
    }
    let payload = Arc::new(Mutex::new(Some((completion, record))));
    let callback = match Py::new(
        py,
        _Win32OverlappedDeliverCallback {
            payload: Arc::clone(&payload),
        },
    ) {
        Ok(cb) => cb,
        Err(_) => {
            if let Some((completion, record)) = payload
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take()
            {
                drop_detached_if_attached(NativeSend(completion));
                drop(record);
            }
            drop(event_loop);
            return;
        }
    };
    if event_loop
        .call_method1(py, "call_soon_threadsafe", (callback,))
        .is_err()
    {
        // Loop closed concurrently before callback was queued; drop now
        // while attached so native lease and Python refs are released cleanly.
        if let Some((completion, record)) = payload
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            drop_detached_if_attached(NativeSend(completion));
            drop(record);
        }
    }
    drop(event_loop);
}

#[pyclass(frozen, module = "dynwinrt.dynwinrt._win32")]
struct _Win32OverlappedDeliverCallback {
    payload: Arc<Mutex<Option<(RelayCompletion, PendingAsyncIo)>>>,
}

impl Drop for _Win32OverlappedDeliverCallback {
    fn drop(&mut self) {
        if let Some((completion, record)) = self
            .payload
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            drop_detached_if_attached(NativeSend(completion));
            drop(record);
        }
    }
}

#[pymethods]
impl _Win32OverlappedDeliverCallback {
    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        if let Ok(guard) = self.payload.try_lock()
            && let Some((_, record)) = guard.as_ref()
        {
            visit.call(&record.future)?;
            if let Some(retired) = &record.retired {
                visit.call(retired)?;
            }
            if let Some(target_buffer) = record.target_buffer.as_ref() {
                visit.call(target_buffer)?;
            }
        }
        Ok(())
    }

    fn __clear__(&self) {
        let taken = self
            .payload
            .try_lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some((completion, record)) = taken {
            drop_detached_if_attached(NativeSend(completion));
            drop(record);
        }
    }

    fn __call__(&self, py: Python<'_>) -> PyResult<()> {
        let taken = self
            .payload
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        let Some((completion, record)) = taken else {
            return Ok(());
        };
        let done = record
            .future
            .call_method0(py, "done")
            .and_then(|value| value.extract::<bool>(py))
            .unwrap_or(true);
        if done {
            drop_detached_if_attached(NativeSend(completion));
            // Task cancellation already settled the result future. Skip copy-back
            // even if native success raced cancellation, then unblock cleanup.
            if let Some(retired) = record.retired {
                retired.call_method1(py, "set_result", (py.None(),))?;
            }
            return Ok(());
        }

        let outcome = finalize_completion(
            py,
            completion.completion,
            record.kind,
            record.target_buffer.as_ref().map(|buf| buf.bind(py)),
            record.expected_len,
        );
        drop(completion.retirement);
        // `completion` has ALREADY been dropped inside `finalize_completion`,
        // releasing `OwnedResourceAsyncLease` and `CapacityPermit` BEFORE the
        // awaiting coroutine resumes!
        match outcome {
            Ok(transferred) => {
                let _ = record.future.call_method1(py, "set_result", (transferred,));
            }
            Err(err) => {
                let _ = record
                    .future
                    .call_method1(py, "set_exception", (err.value(py),));
            }
        }
        drop(record);
        Ok(())
    }
}

#[pyclass(frozen, module = "dynwinrt.dynwinrt._win32")]
struct _Win32OverlappedCancelCallback {
    cancellation: IoCancellation,
}

#[pymethods]
impl _Win32OverlappedCancelCallback {
    fn __call__(&self, py: Python<'_>, future: &Bound<'_, PyAny>) -> PyResult<()> {
        let cancelled = future
            .call_method0("cancelled")
            .and_then(|value| value.extract::<bool>())
            .unwrap_or(false);
        if cancelled {
            let cancel = self.cancellation.clone();
            py.detach(move || cancel.cancel());
        }
        Ok(())
    }
}

fn finalize_completion(
    py: Python<'_>,
    completion: IoCompletion,
    kind: IoKind,
    target_buffer: Option<&Bound<'_, PyAny>>,
    expected_len: usize,
) -> PyResult<u32> {
    let outcome = match completion.result() {
        Ok(transferred) => {
            let transferred_usize = transferred as usize;
            if matches!(kind, IoKind::Read | IoKind::ReadDirectoryChanges) {
                if transferred_usize > expected_len || transferred_usize > completion.buffer().len()
                {
                    Err(PyBufferError::new_err(
                        "OVERLAPPED read result exceeded the target buffer capacity",
                    ))
                } else if transferred_usize > 0 {
                    let target = target_buffer.ok_or_else(|| {
                        PyRuntimeError::new_err("Missing target buffer for OVERLAPPED read")
                    })?;
                    copy_into_writable_buffer(
                        py,
                        target,
                        &completion.buffer()[..transferred_usize],
                        "OVERLAPPED read buffer",
                    )
                    .map(|()| transferred)
                } else {
                    Ok(0)
                }
            } else {
                Ok(transferred)
            }
        }
        Err(error) => Err(map_io_error(error.clone())),
    };
    drop_detached_if_attached(NativeSend(completion));
    outcome
}

enum OverlappedOpState {
    Prepared {
        native: PreparedIo,
        target_buffer: Option<Py<PyAny>>,
        expected_len: usize,
        kind: IoKind,
    },
    Started,
    CancelledBeforeStart,
}

/// One-shot OVERLAPPED file I/O operation backed by core `IocpRuntime`.
///
/// Await directly in `asyncio` (`await op` / `await op.to_future()`), wait
/// synchronously with the GIL released (`op.wait()`), or cancel (`op.cancel()`).
#[pyclass(frozen, module = "dynwinrt.win32")]
pub(crate) struct DynWin32OverlappedOperation {
    kind: IoKind,
    state: Mutex<OverlappedOpState>,
    cancellation: IoCancellation,
}

impl Drop for DynWin32OverlappedOperation {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        if let OverlappedOpState::Prepared {
            native,
            target_buffer,
            ..
        } = std::mem::replace(state, OverlappedOpState::CancelledBeforeStart)
        {
            drop(target_buffer);
            drop_detached_if_attached(NativeSend(native));
        }
    }
}

impl DynWin32OverlappedOperation {
    pub(crate) fn prepare_connect_named_pipe(pipe: &DynWin32Resource) -> PyResult<Self> {
        let native = IocpRuntime::shared()
            .and_then(|runtime| runtime.prepare_connect_named_pipe(pipe.inner()))
            .map_err(map_io_error)?;
        Ok(Self::prepared(IoKind::ConnectNamedPipe, native, None, 0))
    }

    pub(crate) fn prepare_read_directory_changes(
        directory: &DynWin32Resource,
        buffer: &Bound<'_, PyAny>,
        watch_subtree: bool,
        notify_filter: u32,
    ) -> PyResult<Self> {
        let len =
            validate_writable_buffer(buffer, "begin_read_directory_changes() buffer", 1, false)?;
        let native = IocpRuntime::shared()
            .and_then(|runtime| {
                runtime.prepare_read_directory_changes(
                    directory.inner(),
                    len,
                    watch_subtree,
                    notify_filter,
                )
            })
            .map_err(map_io_error)?;
        Ok(Self::prepared(
            IoKind::ReadDirectoryChanges,
            native,
            Some(buffer.clone().unbind()),
            len,
        ))
    }

    pub(crate) fn prepare(
        py: Python<'_>,
        kind: IoKind,
        file: &DynWin32Resource,
        buffer: &Bound<'_, PyAny>,
        offset: u64,
    ) -> PyResult<Self> {
        let runtime = IocpRuntime::shared().map_err(map_io_error)?;
        let (native, target_buffer, expected_len) = match kind {
            IoKind::Read => {
                let len = validate_writable_buffer(buffer, "begin_read_file() buffer", 1, false)?;
                let native = runtime
                    .prepare_read(file.inner(), len, offset)
                    .map_err(map_io_error)?;
                (native, Some(buffer.clone().unbind()), len)
            }
            IoKind::Write => {
                let snapshot = snapshot_readonly_buffer(
                    py,
                    buffer,
                    "begin_write_file() buffer",
                    dynwinrt::win32::io::MAX_OPERATION_BUFFER_BYTES,
                )?;
                let len = snapshot.len();
                let native = runtime
                    .prepare_write(file.inner(), snapshot.as_bytes(), offset)
                    .map_err(map_io_error)?;
                (native, None, len)
            }
            IoKind::ConnectNamedPipe
            | IoKind::DeviceIoControl
            | IoKind::ReadDirectoryChanges
            | IoKind::WaitCommEvent => {
                return Err(PyValueError::new_err(
                    "OVERLAPPED read/write adapter supports only ReadFile and WriteFile",
                ));
            }
        };
        Ok(Self::prepared(kind, native, target_buffer, expected_len))
    }

    fn prepared(
        kind: IoKind,
        native: PreparedIo,
        target_buffer: Option<Py<PyAny>>,
        expected_len: usize,
    ) -> Self {
        let cancellation = native.cancellation();
        Self {
            kind,
            state: Mutex::new(OverlappedOpState::Prepared {
                native,
                target_buffer,
                expected_len,
                kind,
            }),
            cancellation,
        }
    }

    fn take_prepared(&self) -> PyResult<(PreparedIo, Option<Py<PyAny>>, usize, IoKind)> {
        let mut guard = self.state.lock().unwrap_or_else(|error| error.into_inner());
        match std::mem::replace(&mut *guard, OverlappedOpState::Started) {
            OverlappedOpState::Prepared {
                native,
                target_buffer,
                expected_len,
                kind,
            } => Ok((native, target_buffer, expected_len, kind)),
            OverlappedOpState::Started => Err(PyRuntimeError::new_err(
                "OVERLAPPED operation was already started",
            )),
            OverlappedOpState::CancelledBeforeStart => {
                *guard = OverlappedOpState::CancelledBeforeStart;
                Err(last_error(
                    "OVERLAPPED operation was cancelled before starting",
                    ERROR_OPERATION_ABORTED,
                ))
            }
        }
    }

    fn submit_future(
        &self,
        py: Python<'_>,
        r#loop: Option<&Bound<'_, PyAny>>,
        retirement: Option<(Py<PyAny>, Arc<AtomicBool>)>,
    ) -> PyResult<Py<PyAny>> {
        if !crate::runtime::python_callback_available() {
            return Err(PyRuntimeError::new_err(
                "Python callbacks have been shut down; cannot start OVERLAPPED asyncio operation",
            ));
        }
        let event_loop = match r#loop {
            Some(explicit) => explicit.clone(),
            None => py.import("asyncio")?.call_method0("get_running_loop")?,
        };
        let is_closed: bool = event_loop.call_method0("is_closed")?.extract()?;
        if is_closed {
            return Err(PyRuntimeError::new_err(
                "Cannot submit OVERLAPPED operation on a closed asyncio event loop",
            ));
        }

        let relay = PyCompletionRelay::shared()?;
        let future = event_loop.call_method0("create_future")?;
        let cancel_cb = Py::new(
            py,
            _Win32OverlappedCancelCallback {
                cancellation: self.cancellation.clone(),
            },
        )?;
        future.call_method1("add_done_callback", (cancel_cb,))?;

        let (native, target_buffer, expected_len, kind) = self.take_prepared()?;

        let token = loop {
            let current = NEXT_IO_TOKEN.load(Ordering::Relaxed);
            let Some(next) = current.checked_add(1) else {
                return Err(PyRuntimeError::new_err(
                    "OVERLAPPED delivery identifiers exhausted",
                ));
            };
            if NEXT_IO_TOKEN
                .compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                break current;
            }
        };

        let (retired, flag) = retirement.unzip();
        relay.register(
            token,
            RelaySlot {
                retirement: flag.map(RetireOnDrop),
                record: Some(PendingAsyncIo {
                    future: future.clone().unbind(),
                    retired,
                    target_buffer,
                    expected_len,
                    kind,
                    cancellation: self.cancellation.clone(),
                }),
            },
        )?;

        let sender = relay.sender.clone();
        let submit_result = py.detach(move || native.submit(token, sender));
        if let Err(error) = submit_result {
            drop(relay.unregister(token));
            return Err(map_io_error(error));
        }

        Ok(future.unbind())
    }
}

#[pymethods]
impl DynWin32OverlappedOperation {
    #[getter]
    fn kind(&self) -> &'static str {
        match self.kind {
            IoKind::Read => "read",
            IoKind::Write => "write",
            IoKind::ConnectNamedPipe => "connectNamedPipe",
            IoKind::DeviceIoControl => "deviceIoControl",
            IoKind::ReadDirectoryChanges => "readDirectoryChanges",
            IoKind::WaitCommEvent => "waitCommEvent",
        }
    }

    #[getter]
    fn started(&self) -> bool {
        matches!(
            *self.state.lock().unwrap_or_else(|error| error.into_inner()),
            OverlappedOpState::Started
        )
    }

    /// Requests cancellation via `CancelIoEx`. If the operation has not yet
    /// started, releases its resource lease and capacity permit immediately.
    fn cancel(&self, py: Python<'_>) -> PyResult<()> {
        let dropped_prepared = {
            let mut guard = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if matches!(*guard, OverlappedOpState::Prepared { .. }) {
                Some(std::mem::replace(
                    &mut *guard,
                    OverlappedOpState::CancelledBeforeStart,
                ))
            } else {
                None
            }
        };
        if let Some(OverlappedOpState::Prepared {
            native,
            target_buffer,
            ..
        }) = dropped_prepared
        {
            drop(target_buffer);
            drop_detached_if_attached(NativeSend(native));
        }
        let cancel = self.cancellation.clone();
        py.detach(move || cancel.cancel());
        Ok(())
    }

    /// Submits the operation and blocks until completion with the GIL released.
    fn wait(&self, py: Python<'_>) -> PyResult<u32> {
        let (native, target_buffer, expected_len, kind) = self.take_prepared()?;
        let (sender, receiver) = channel::<IoCompletion>();
        let outcome = py.detach(move || {
            native.submit(0, sender).map_err(Some)?;
            receiver.recv().map_err(|_| None)
        });
        let completion = match outcome {
            Ok(completion) => completion,
            Err(Some(io_err)) => return Err(map_io_error(io_err)),
            Err(None) => {
                return Err(PyRuntimeError::new_err(
                    "OVERLAPPED completion channel closed before delivering result",
                ));
            }
        };
        finalize_completion(
            py,
            completion,
            kind,
            target_buffer.as_ref().map(|buf| buf.bind(py)),
            expected_len,
        )
    }

    /// Submits the operation to `IocpRuntime` and returns an `asyncio.Future[int]`
    /// resolved on the running (or explicitly provided) `asyncio` event loop.
    #[pyo3(signature = (*, r#loop = None))]
    fn to_future(&self, py: Python<'_>, r#loop: Option<&Bound<'_, PyAny>>) -> PyResult<Py<PyAny>> {
        self.submit_future(py, r#loop, None)
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        if let Ok(guard) = self.state.try_lock()
            && let OverlappedOpState::Prepared {
                target_buffer: Some(buf),
                ..
            } = &*guard
        {
            visit.call(buf)?;
        }
        Ok(())
    }

    fn __clear__(&self) {
        let taken = self.state.try_lock().ok().and_then(|mut guard| {
            if matches!(*guard, OverlappedOpState::Prepared { .. }) {
                Some(std::mem::replace(
                    &mut *guard,
                    OverlappedOpState::CancelledBeforeStart,
                ))
            } else {
                None
            }
        });
        if let Some(OverlappedOpState::Prepared {
            native,
            target_buffer,
            ..
        }) = taken
        {
            drop(target_buffer);
            drop_detached_if_attached(NativeSend(native));
        }
    }

    fn __await__(slf: Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let wait = py.import("dynwinrt.win32")?.getattr("_await_overlapped")?;
        let event_loop = py.import("asyncio")?.call_method0("get_running_loop")?;
        let retired = event_loop.call_method0("create_future")?;
        let retirement = _IoRetirement(Arc::new(AtomicBool::new(false)));
        let future = slf.get().submit_future(
            py,
            Some(&event_loop),
            Some((retired.clone().unbind(), retirement.0.clone())),
        )?;
        Ok(wait
            .call1((future, retired, retirement))?
            .call_method0("__await__")?
            .unbind())
    }

    fn __repr__(&self) -> String {
        format!(
            "DynWin32OverlappedOperation(kind={:?}, started={})",
            self.kind(),
            self.started(),
        )
    }
}

/// Cancel pending asyncio operations when the callback gate or interpreter closes.
#[pyfunction]
pub(crate) fn _shutdown_io_relay(py: Python<'_>) {
    RELAY_SHUTTING_DOWN.store(true, Ordering::Release);
    if let Some(Ok(relay)) = LazyLock::get(&COMPLETIONS) {
        let drained: Vec<PendingAsyncIo> = {
            let mut pending = relay
                .pending
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let mut records = Vec::new();
            pending.retain(|_, slot| {
                if let Some(record) = slot.record.take() {
                    records.push(record);
                }
                slot.retirement.is_some()
            });
            records
        };
        for record in drained {
            let cancel = record.cancellation.clone();
            py.detach(move || cancel.cancel());
            // The task may still await the result or already be draining a
            // cancellation. Wake either wait on its loop, not on this thread.
            if let Err(error) = wake_shutdown_waiters(py, &record) {
                error.write_unraisable(py, Some(record.future.bind(py)));
            }
        }
    }
}

fn wake_shutdown_waiters(py: Python<'_>, record: &PendingAsyncIo) -> PyResult<()> {
    let event_loop = record.future.call_method0(py, "get_loop")?;
    if !event_loop
        .call_method0(py, "is_closed")?
        .extract::<bool>(py)?
    {
        for future in record.retired.iter().chain([&record.future]) {
            event_loop.call_method1(
                py,
                "call_soon_threadsafe",
                (future.getattr(py, "cancel")?,),
            )?;
        }
    }
    Ok(())
}

pub(crate) fn register_io_types(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<DynWin32OverlappedOperation>()?;
    m.add_class::<_Win32OverlappedDeliverCallback>()?;
    m.add_class::<_Win32OverlappedCancelCallback>()?;
    m.add_function(wrap_pyfunction!(_shutdown_io_relay, m)?)?;
    m.py()
        .import("atexit")?
        .call_method1("register", (m.getattr("_shutdown_io_relay")?,))?;
    Ok(())
}
