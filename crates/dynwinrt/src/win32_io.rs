// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Bounded native file I/O. An owning completion carries its buffer, resource
//! lease and capacity permit until the receiver consumes or drops it. Operations
//! publish tokenized records to native channels; adapters own their receivers
//! and notification registrations independently of this runtime.

use core::ffi::c_void;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, LazyLock, Mutex};

use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows::Win32::System::IO::{
    CancelIoEx, CreateIoCompletionPort, GetOverlappedResult, GetQueuedCompletionStatus, OVERLAPPED,
    OVERLAPPED_0_0, PostQueuedCompletionStatus,
};
use windows::Win32::System::WindowsProgramming::FILE_SKIP_COMPLETION_PORT_ON_SUCCESS;

use super::{Cleanup, OwnedResource, OwnedResourceAsyncLease};

pub const COMPLETION_WORKERS_MAX: usize = 4;
pub const MAX_PENDING_OPERATIONS: usize = 1024;
pub const MAX_OPERATION_BUFFER_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_PENDING_BUFFER_BYTES: usize = 256 * 1024 * 1024;

const ERROR_IO_PENDING: u32 = 997;
const ERROR_OPERATION_ABORTED: u32 = 995;
const ERROR_HANDLE_EOF: u32 = 38;
const ERROR_BROKEN_PIPE: u32 = 109;
const ERROR_NOT_FOUND: u32 = 1168;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoKind {
    Read,
    Write,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Submission {
    Pending,
    CompletionPacket,
    Inline,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IoError {
    message: String,
    code: Option<u32>,
}

impl IoError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
        }
    }

    fn native(function: &str, code: u32) -> Self {
        Self {
            message: format!("{function} failed with Win32 error {code}"),
            code: Some(code),
        }
    }

    pub fn code(&self) -> Option<u32> {
        self.code
    }
}

impl fmt::Display for IoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.message.fmt(formatter)
    }
}

impl std::error::Error for IoError {}

type IoResult<T> = std::result::Result<T, IoError>;

struct NativeControl {
    active: bool,
    handle: usize,
    overlapped: *const OVERLAPPED,
}

struct OperationState {
    control: Mutex<NativeControl>,
    cancelled: AtomicBool,
}

// The pointer is accessed only with `control` locked. It remains in a stable
// registry allocation until deactivation clears it under that same lock.
unsafe impl Send for OperationState {}
unsafe impl Sync for OperationState {}

impl OperationState {
    fn activate(&self, handle: usize, overlapped: *const OVERLAPPED) {
        let mut control = self
            .control
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        control.handle = handle;
        control.overlapped = overlapped;
        control.active = true;
    }

    fn deactivate(&self) {
        let mut control = self
            .control
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        control.active = false;
        control.handle = 0;
        control.overlapped = std::ptr::null();
    }
}

#[derive(Clone)]
pub struct IoCancellation(Arc<OperationState>);

impl IoCancellation {
    fn new() -> Self {
        Self(Arc::new(OperationState {
            control: Mutex::new(NativeControl {
                active: false,
                handle: 0,
                overlapped: std::ptr::null(),
            }),
            cancelled: AtomicBool::new(false),
        }))
    }

    /// Requests cancellation; it does not retire OS-owned storage.
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Release);
        let control = self
            .0
            .control
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if control.active {
            if let Err(error) = unsafe {
                CancelIoEx(
                    HANDLE(control.handle as *mut c_void),
                    Some(control.overlapped),
                )
            } {
                if win32_error_code(&error) != ERROR_NOT_FOUND {
                    crate::diagnostics::stderr_ln!(
                        "[dynwinrt] native I/O cancellation request failed: {error}"
                    );
                }
            }
        }
    }

    fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CapacityUsage {
    pub operations: usize,
    pub buffer_bytes: usize,
}

struct CapacityPermit {
    capacity: Arc<Mutex<CapacityUsage>>,
    buffer_bytes: usize,
}

impl CapacityPermit {
    fn acquire(capacity: &Arc<Mutex<CapacityUsage>>, buffer_bytes: usize) -> IoResult<Self> {
        let mut state = capacity.lock().unwrap_or_else(|error| error.into_inner());
        validate_capacity(state.operations, state.buffer_bytes, buffer_bytes)?;
        state.operations += 1;
        state.buffer_bytes += buffer_bytes;
        drop(state);
        Ok(Self {
            capacity: Arc::clone(capacity),
            buffer_bytes,
        })
    }
}

impl Drop for CapacityPermit {
    fn drop(&mut self) {
        let mut state = self
            .capacity
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.operations = state
            .operations
            .checked_sub(1)
            .expect("IOCP operation accounting remains balanced");
        state.buffer_bytes = state
            .buffer_bytes
            .checked_sub(self.buffer_bytes)
            .expect("IOCP buffer accounting remains balanced");
    }
}

struct IoStorage {
    kind: IoKind,
    lease: OwnedResourceAsyncLease,
    buffer: Vec<u8>,
    _permit: CapacityPermit,
}

/// Prepared work is not yet owned by the OS. Dropping it returns its lease and
/// capacity without submitting anything.
pub struct PreparedIo {
    runtime: Arc<IocpRuntime>,
    storage: IoStorage,
    offset: u64,
    cancellation: IoCancellation,
}

impl PreparedIo {
    pub fn cancellation(&self) -> IoCancellation {
        self.cancellation.clone()
    }

    /// Publishes one terminal record to a native, nonblocking channel. The
    /// capacity permit bounds queued records as well as active operations.
    /// A closed receiver discards the record only after native completion.
    /// Synchronous submission errors return without publishing a record.
    pub fn submit(self, token: u64, completions: Sender<IoCompletion>) -> IoResult<Submission> {
        let runtime = Arc::clone(&self.runtime);
        runtime.submit(self, token, completions)
    }
}

/// A terminal result, including ownership of all storage still awaiting
/// delivery. Merely receiving a native packet does not return capacity.
pub struct IoCompletion {
    token: u64,
    storage: IoStorage,
    result: IoResult<u32>,
}

impl IoCompletion {
    pub fn token(&self) -> u64 {
        self.token
    }

    pub fn kind(&self) -> IoKind {
        self.storage.kind
    }

    pub fn result(&self) -> std::result::Result<u32, &IoError> {
        self.result.as_ref().copied()
    }

    pub fn buffer(&self) -> &[u8] {
        &self.storage.buffer
    }
}

struct NativeOperation {
    overlapped: OVERLAPPED,
    storage: IoStorage,
    cancellation: IoCancellation,
    token: u64,
    completions: Sender<IoCompletion>,
}

// The operation is moved only into or out of the mutex-protected registry.
// Windows can access its stable allocation only between activation and the
// terminal packet (or verified synchronous completion without a packet).
unsafe impl Send for NativeOperation {}

impl NativeOperation {
    fn deactivate(&mut self) {
        self.cancellation.0.deactivate();
        self.storage.lease.mark_inactive();
    }

    fn deliver(mut self: Box<Self>, transferred: u32, error: Option<u32>) {
        self.deactivate();
        let result = match error {
            Some(error) if is_read_eof(self.storage.kind, error) => Ok(0),
            Some(error) => Err(IoError::native(
                if error == ERROR_OPERATION_ABORTED {
                    "OVERLAPPED operation"
                } else {
                    "IOCP completion"
                },
                error,
            )),
            None => Ok(transferred),
        };
        let Self {
            token,
            storage,
            completions,
            ..
        } = *self;
        let completion = IoCompletion {
            token,
            storage,
            result,
        };
        // SendError owns the rejected record. Dropping it releases only native
        // storage, after the OS has stopped accessing the OVERLAPPED and bytes.
        drop(completions.send(completion));
    }
}

struct StashedCompletion {
    transferred: u32,
    error: Option<u32>,
}

enum OperationPhase {
    /// `submit()` is executing the native `ReadFile`/`WriteFile` call without
    /// holding the global registry lock. If an IOCP worker dequeues the packet
    /// before `submit()` returns, it stashes the completion here.
    Submitting { stashed: Option<StashedCompletion> },
    /// `submit()` finished and handed terminal ownership to the IOCP workers.
    Pending,
    /// Exclusive ownership of `raw` has been claimed by one thread.
    Taken,
}

struct RegisteredOperation {
    raw: *mut NativeOperation,
    cancellation: IoCancellation,
    phase: Mutex<OperationPhase>,
}

// SAFETY: `raw` points to a heap-allocated `NativeOperation` created via
// `Box::into_raw`. Exclusive ownership returns via `Box::from_raw` to whichever
// single thread transitions `phase` to `Taken`. While `Submitting`, only the
// submitting thread and the OS touch `OVERLAPPED` and the I/O buffer; while
// `Pending`, only the OS touches them until the IOCP worker claims `Taken`.
// `IoCancellation::cancel` accesses `OVERLAPPED` only while `control.active` is
// true, and `reclaim()` clears `control.active` under `control` before
// reconstructing `Box<NativeOperation>`.
unsafe impl Send for RegisteredOperation {}
unsafe impl Sync for RegisteredOperation {}

impl RegisteredOperation {
    fn lock_phase(&self) -> std::sync::MutexGuard<'_, OperationPhase> {
        self.phase.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Deactivates cancellation before reconstructing `Box<NativeOperation>` so
    /// no concurrent `CancelIoEx` call can still be reading `OVERLAPPED`.
    ///
    /// # Safety
    ///
    /// Must be called at most once, exclusively by the thread that transitioned
    /// `self.phase` to `OperationPhase::Taken` after the OS is done accessing
    /// `OVERLAPPED` and the buffer.
    unsafe fn reclaim(&self) -> Box<NativeOperation> {
        self.cancellation.0.deactivate();
        unsafe { Box::from_raw(self.raw) }
    }
}

struct RegistryState {
    entries: HashMap<usize, Arc<RegisteredOperation>>,
    active_submits: usize,
    shutting_down: bool,
}

#[cfg(test)]
struct SubmitTestHooks {
    target_token: u64,
    before_io: Option<Box<dyn FnOnce() + Send>>,
    after_io: Option<Box<dyn FnOnce(&RegisteredOperation) + Send>>,
}

struct IocpCore {
    port: AtomicUsize,
    registry: Mutex<RegistryState>,
    idle: Condvar,
    capacity: Arc<Mutex<CapacityUsage>>,
    shutting_down: AtomicBool,
    stopping: AtomicBool,
    worker_count: usize,
    #[cfg(test)]
    hooks: Mutex<Option<SubmitTestHooks>>,
    #[cfg(test)]
    fail_wake_after: Mutex<Option<usize>>,
}

struct ActiveSubmitGuard<'a> {
    core: &'a IocpCore,
}

impl Drop for ActiveSubmitGuard<'_> {
    fn drop(&mut self) {
        let mut registry = self.core.lock_registry();
        registry.active_submits = registry
            .active_submits
            .checked_sub(1)
            .expect("IOCP active submit accounting remains balanced");
        if registry.entries.is_empty() && registry.active_submits == 0 {
            self.core.idle.notify_all();
        }
    }
}

/// Cleans up a `Submitting` entry if `submit()` unwinds before transitioning
/// ownership, preventing leaked registry entries or shutdown hangs while never
/// freeing `OVERLAPPED` while an OS IRP may still reference it.
struct SubmittingGuard<'a> {
    core: &'a IocpCore,
    key: usize,
    entry: Arc<RegisteredOperation>,
    expects_packet: bool,
    armed: bool,
}

impl SubmittingGuard<'_> {
    fn set_expects_packet(&mut self, expects_packet: bool) {
        self.expects_packet = expects_packet;
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SubmittingGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if !self.expects_packet {
            let mut phase = self.entry.lock_phase();
            *phase = OperationPhase::Taken;
            drop(phase);
            self.core.remove_entry(self.key, &self.entry);
            let mut operation = unsafe { self.entry.reclaim() };
            operation.deactivate();
            return;
        }
        let stashed = {
            let mut phase = self.entry.lock_phase();
            match &mut *phase {
                OperationPhase::Submitting { stashed } => {
                    if let Some(completed) = stashed.take() {
                        *phase = OperationPhase::Taken;
                        Some(completed)
                    } else {
                        *phase = OperationPhase::Pending;
                        None
                    }
                }
                OperationPhase::Pending | OperationPhase::Taken => None,
            }
        };
        if let Some(completed) = stashed {
            self.core.remove_entry(self.key, &self.entry);
            let operation = unsafe { self.entry.reclaim() };
            operation.deliver(completed.transferred, completed.error);
        } else {
            self.entry.cancellation.cancel();
        }
    }
}

pub struct IocpRuntime {
    core: Arc<IocpCore>,
    workers: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

static RUNTIME: LazyLock<IoResult<Arc<IocpRuntime>>> = LazyLock::new(IocpRuntime::new);

impl IocpRuntime {
    pub fn shared() -> IoResult<&'static Arc<Self>> {
        RUNTIME.as_ref().map_err(Clone::clone)
    }

    fn new() -> IoResult<Arc<Self>> {
        use windows::Win32::Foundation::HMODULE;
        use windows::Win32::System::LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN,
            GetModuleHandleExW,
        };

        // Workers can outlive the embedding environment and any loaded addon.
        let mut module = HMODULE::default();
        unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                windows_core::PCWSTR(Self::new as *const () as *const u16),
                &mut module,
            )
        }
        .map_err(|error| IoError::new(format!("Cannot pin the IOCP worker module: {error}")))?;
        let worker_count = std::thread::available_parallelism()
            .map(|count| count.get().min(COMPLETION_WORKERS_MAX))
            .unwrap_or(2)
            .max(1);
        let port =
            unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, None, 0, worker_count as u32) }
                .map_err(|error| IoError::new(format!("CreateIoCompletionPort failed: {error}")))?;
        let core = Arc::new(IocpCore {
            port: AtomicUsize::new(port.0 as usize),
            registry: Mutex::new(RegistryState {
                entries: HashMap::new(),
                active_submits: 0,
                shutting_down: false,
            }),
            idle: Condvar::new(),
            capacity: Arc::new(Mutex::new(CapacityUsage::default())),
            shutting_down: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            worker_count,
            #[cfg(test)]
            hooks: Mutex::new(None),
            #[cfg(test)]
            fail_wake_after: Mutex::new(None),
        });
        let mut workers = Vec::with_capacity(worker_count);
        for index in 0..worker_count {
            let worker = Arc::clone(&core);
            match std::thread::Builder::new()
                .name(format!("dynwinrt-iocp-completion-{index}"))
                .spawn(move || worker.completion_loop())
            {
                Ok(handle) => workers.push(handle),
                Err(error) => {
                    let runtime = Self {
                        core,
                        workers: Mutex::new(workers),
                    };
                    runtime.shutdown();
                    return Err(IoError::new(format!(
                        "Failed to create IOCP completion worker: {error}"
                    )));
                }
            }
        }
        Ok(Arc::new(Self {
            core,
            workers: Mutex::new(workers),
        }))
    }

    pub fn worker_count(&self) -> usize {
        self.core.worker_count
    }

    pub fn capacity_usage(&self) -> CapacityUsage {
        *self
            .core
            .capacity
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn shutdown(&self) {
        let cancellations = {
            let mut registry = self.core.lock_registry();
            self.core.shutting_down.store(true, Ordering::Release);
            registry.shutting_down = true;
            registry
                .entries
                .values()
                .map(|entry| entry.cancellation.clone())
                .collect::<Vec<_>>()
        };
        for cancellation in cancellations {
            cancellation.cancel();
        }
        {
            let mut registry = self.core.lock_registry();
            while !registry.entries.is_empty() || registry.active_submits != 0 {
                registry = self
                    .core
                    .idle
                    .wait(registry)
                    .unwrap_or_else(|error| error.into_inner());
            }
        }
        let mut guard = self
            .workers
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.core.stopping.store(true, Ordering::Release);
        let workers = std::mem::take(&mut *guard);
        let current = std::thread::current().id();
        let has_self = workers.iter().any(|handle| handle.thread().id() == current);
        let port = self.core.port();
        let mut all_posted = true;
        if !workers.is_empty() && !port.0.is_null() {
            for _ in 0..workers.len() {
                if self.core.post_wake(port).is_err() {
                    all_posted = false;
                    break;
                }
            }
        }
        // All operations are drained and `stopping` is published. If any wake
        // packet failed to post, close the completion port immediately so
        // waiting workers wake with ERROR_ABANDONED_WAIT_0 instead of hanging.
        if !all_posted && !has_self {
            self.core.close_port();
        }
        for handle in workers {
            if handle.thread().id() == current {
                continue;
            }
            let _ = handle.join();
        }
        if !has_self {
            self.core.close_port();
        }
    }

    pub fn prepare_read(
        self: &Arc<Self>,
        resource: &Arc<OwnedResource>,
        length: usize,
        offset: u64,
    ) -> IoResult<PreparedIo> {
        self.prepare(resource, IoKind::Read, length, &[], offset)
    }

    /// Takes an immediate native snapshot; no caller-owned buffer is retained
    /// or subsequently read by Windows.
    pub fn prepare_write(
        self: &Arc<Self>,
        resource: &Arc<OwnedResource>,
        bytes: &[u8],
        offset: u64,
    ) -> IoResult<PreparedIo> {
        self.prepare(resource, IoKind::Write, bytes.len(), bytes, offset)
    }

    fn prepare(
        self: &Arc<Self>,
        resource: &Arc<OwnedResource>,
        kind: IoKind,
        length: usize,
        bytes: &[u8],
        offset: u64,
    ) -> IoResult<PreparedIo> {
        if self.core.shutting_down.load(Ordering::Acquire) {
            return Err(IoError::new("IOCP runtime is shutting down"));
        }
        if resource.cleanup() != Cleanup::CloseHandle {
            return Err(IoError::new(
                "OVERLAPPED I/O requires a CloseHandle resource",
            ));
        }
        validate_operation_buffer(length)?;
        let permit = CapacityPermit::acquire(&self.core.capacity, length)?;
        let lease = resource
            .async_lease(Cleanup::CloseHandle)
            .map_err(|error| IoError::new(error.message()))?;
        if lease.raw() == usize::MAX {
            return Err(IoError::new("OVERLAPPED I/O requires a valid file HANDLE"));
        }
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(length)
            .map_err(|_| IoError::new("Unable to allocate private OVERLAPPED I/O buffer"))?;
        match kind {
            IoKind::Read => buffer.resize(length, 0),
            IoKind::Write => buffer.extend_from_slice(bytes),
        }
        Ok(PreparedIo {
            runtime: Arc::clone(self),
            storage: IoStorage {
                kind,
                lease,
                buffer,
                _permit: permit,
            },
            offset,
            cancellation: IoCancellation::new(),
        })
    }

    fn submit(
        &self,
        task: PreparedIo,
        token: u64,
        completions: Sender<IoCompletion>,
    ) -> IoResult<Submission> {
        self.core.submit(task, token, completions)
    }
}

impl Drop for IocpRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl IocpCore {
    fn lock_registry(&self) -> std::sync::MutexGuard<'_, RegistryState> {
        self.registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn port(&self) -> HANDLE {
        HANDLE(self.port.load(Ordering::Acquire) as *mut c_void)
    }

    fn close_port(&self) {
        let raw = self.port.swap(0, Ordering::AcqRel);
        if raw != 0 {
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(HANDLE(raw as *mut c_void)) };
        }
    }

    fn post_wake(&self, port: HANDLE) -> windows_core::Result<()> {
        #[cfg(test)]
        {
            let mut fail_after = self
                .fail_wake_after
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(remaining) = fail_after.as_mut() {
                if *remaining == 0 {
                    return Err(windows_core::Error::from_hresult(windows_core::HRESULT(
                        0x8007_000E_u32 as i32,
                    )));
                }
                *remaining -= 1;
            }
        }
        unsafe { PostQueuedCompletionStatus(port, 0, 0, None) }
    }

    fn remove_entry(&self, key: usize, expected: &Arc<RegisteredOperation>) {
        let mut registry = self.lock_registry();
        let removed = registry.entries.remove(&key);
        debug_assert!(
            removed
                .as_ref()
                .is_some_and(|entry| Arc::ptr_eq(entry, expected)),
            "removed IOCP operation must match claimed entry"
        );
        if registry.entries.is_empty() && registry.active_submits == 0 {
            self.idle.notify_all();
        }
    }

    #[cfg(test)]
    fn run_before_io_hook(&self, token: u64) {
        let hook = {
            let mut hooks = self.hooks.lock().unwrap_or_else(|error| error.into_inner());
            hooks
                .as_mut()
                .filter(|hook| hook.target_token == token)
                .and_then(|hook| hook.before_io.take())
        };
        if let Some(hook) = hook {
            hook();
        }
    }

    #[cfg(test)]
    fn run_after_io_hook(&self, token: u64, entry: &RegisteredOperation) {
        let hook = {
            let mut hooks = self.hooks.lock().unwrap_or_else(|error| error.into_inner());
            hooks
                .as_mut()
                .filter(|hook| hook.target_token == token)
                .and_then(|hook| hook.after_io.take())
        };
        if let Some(hook) = hook {
            hook(entry);
        }
    }

    fn submit(
        &self,
        task: PreparedIo,
        token: u64,
        completions: Sender<IoCompletion>,
    ) -> IoResult<Submission> {
        if task.cancellation.is_cancelled() {
            return Err(IoError::new("OVERLAPPED operation was aborted"));
        }
        let _submit_guard = {
            let mut registry = self.lock_registry();
            if registry.shutting_down {
                return Err(IoError::new("IOCP runtime is shutting down"));
            }
            registry.active_submits += 1;
            ActiveSubmitGuard { core: self }
        };

        let port = self.port.load(Ordering::Acquire);
        debug_assert!(port != 0);
        let handle = task.storage.lease.raw();
        task.storage
            .lease
            .associate_completion_port(port)
            .map_err(|error| IoError::new(error.message()))?;
        let completion_modes = task
            .storage
            .lease
            .completion_modes()
            .map_err(|error| IoError::new(error.message()))?;
        if task.cancellation.is_cancelled() {
            return Err(IoError::new("OVERLAPPED operation was aborted"));
        }

        let mut overlapped = OVERLAPPED::default();
        overlapped.Anonymous.Anonymous = OVERLAPPED_0_0 {
            Offset: task.offset as u32,
            OffsetHigh: (task.offset >> 32) as u32,
        };
        let cancellation = task.cancellation.clone();
        let mut operation = Box::new(NativeOperation {
            overlapped,
            storage: task.storage,
            cancellation: task.cancellation,
            token,
            completions,
        });
        operation.storage.lease.mark_active();
        let raw = Box::into_raw(operation);
        let overlapped_ptr = unsafe { std::ptr::addr_of_mut!((*raw).overlapped) };
        let (buf_ptr, buf_len, kind) = unsafe {
            let storage = std::ptr::addr_of_mut!((*raw).storage);
            (
                (*storage).buffer.as_mut_ptr(),
                (*storage).buffer.len(),
                (*storage).kind,
            )
        };
        let key = overlapped_ptr as usize;
        let entry = Arc::new(RegisteredOperation {
            raw,
            cancellation: cancellation.clone(),
            phase: Mutex::new(OperationPhase::Submitting { stashed: None }),
        });

        cancellation.0.activate(handle, overlapped_ptr);
        {
            let mut registry = self.lock_registry();
            let reject = if registry.shutting_down {
                Some(IoError::new("IOCP runtime is shutting down"))
            } else if cancellation.is_cancelled() {
                Some(IoError::new("OVERLAPPED operation was aborted"))
            } else if registry.entries.contains_key(&key) {
                Some(IoError::new("duplicate OVERLAPPED operation address"))
            } else if registry.entries.try_reserve(1).is_err() {
                Some(IoError::new("Unable to register OVERLAPPED operation"))
            } else {
                None
            };
            if let Some(error) = reject {
                drop(registry);
                let mut operation = unsafe { entry.reclaim() };
                operation.deactivate();
                return Err(error);
            }
            registry.entries.insert(key, Arc::clone(&entry));
        }
        let mut submitting_guard = SubmittingGuard {
            core: self,
            key,
            entry: Arc::clone(&entry),
            expects_packet: false,
            armed: true,
        };

        #[cfg(test)]
        self.run_before_io_hook(token);

        let result = unsafe {
            match kind {
                IoKind::Read => ReadFile(
                    HANDLE(handle as *mut c_void),
                    Some(std::slice::from_raw_parts_mut(buf_ptr, buf_len)),
                    None,
                    Some(overlapped_ptr),
                ),
                IoKind::Write => WriteFile(
                    HANDLE(handle as *mut c_void),
                    Some(std::slice::from_raw_parts(buf_ptr, buf_len)),
                    None,
                    Some(overlapped_ptr),
                ),
            }
        };
        let error = result.err().map(|error| win32_error_code(&error));
        let expects_packet = match error {
            Some(code) if code != ERROR_IO_PENDING => false,
            None if completion_modes & FILE_SKIP_COMPLETION_PORT_ON_SUCCESS != 0 => false,
            _ => true,
        };
        submitting_guard.set_expects_packet(expects_packet);

        #[cfg(test)]
        self.run_after_io_hook(token, &entry);

        if let Some(error) = error.filter(|error| *error != ERROR_IO_PENDING) {
            let stashed = {
                let mut phase = entry.lock_phase();
                match std::mem::replace(&mut *phase, OperationPhase::Taken) {
                    OperationPhase::Submitting { stashed } => stashed,
                    OperationPhase::Pending | OperationPhase::Taken => {
                        unreachable!("only submit() exits Submitting")
                    }
                }
            };
            submitting_guard.disarm();
            debug_assert!(
                stashed.is_none(),
                "synchronous ReadFile/WriteFile failure must not queue an IOCP packet"
            );
            self.remove_entry(key, &entry);
            let mut operation = unsafe { entry.reclaim() };
            if let Some(completed) = stashed {
                operation.deliver(completed.transferred, completed.error);
                return Ok(Submission::CompletionPacket);
            }
            if is_read_eof(kind, error) {
                operation.deliver(0, None);
                return Ok(Submission::Inline);
            }
            operation.deactivate();
            return Err(IoError::native(
                match kind {
                    IoKind::Read => "ReadFile",
                    IoKind::Write => "WriteFile",
                },
                error,
            ));
        }

        if error.is_none() && completion_modes & FILE_SKIP_COMPLETION_PORT_ON_SUCCESS != 0 {
            let mut transferred = 0;
            let result = unsafe {
                GetOverlappedResult(
                    HANDLE(handle as *mut c_void),
                    overlapped_ptr,
                    &mut transferred,
                    false,
                )
            };
            let overlapped_error = result.err().map(|error| win32_error_code(&error));
            let stashed = {
                let mut phase = entry.lock_phase();
                match std::mem::replace(&mut *phase, OperationPhase::Taken) {
                    OperationPhase::Submitting { stashed } => stashed,
                    OperationPhase::Pending | OperationPhase::Taken => {
                        unreachable!("only submit() exits Submitting")
                    }
                }
            };
            submitting_guard.disarm();
            debug_assert!(
                stashed.is_none(),
                "FILE_SKIP_COMPLETION_PORT_ON_SUCCESS inline success must not queue an IOCP packet"
            );
            self.remove_entry(key, &entry);
            let operation = unsafe { entry.reclaim() };
            if let Some(completed) = stashed {
                operation.deliver(completed.transferred, completed.error);
                return Ok(Submission::CompletionPacket);
            }
            operation.deliver(transferred, overlapped_error);
            return Ok(Submission::Inline);
        }

        let submission = if error.is_some() {
            Submission::Pending
        } else {
            Submission::CompletionPacket
        };
        let stashed = {
            let mut phase = entry.lock_phase();
            match &mut *phase {
                OperationPhase::Submitting { stashed } => {
                    if let Some(completed) = stashed.take() {
                        *phase = OperationPhase::Taken;
                        Some(completed)
                    } else {
                        *phase = OperationPhase::Pending;
                        None
                    }
                }
                OperationPhase::Pending | OperationPhase::Taken => {
                    unreachable!("only submit() exits Submitting")
                }
            }
        };
        submitting_guard.disarm();
        if let Some(completed) = stashed {
            self.remove_entry(key, &entry);
            let operation = unsafe { entry.reclaim() };
            operation.deliver(completed.transferred, completed.error);
            return Ok(submission);
        }
        if cancellation.is_cancelled() || self.shutting_down.load(Ordering::Acquire) {
            // A cancel() or shutdown() may have raced activation before
            // ReadFile/WriteFile submitted the IRP. Retry cancellation once.
            cancellation.cancel();
        }
        Ok(submission)
    }

    fn completion_loop(self: &Arc<Self>) {
        loop {
            if self.stopping.load(Ordering::Acquire) {
                return;
            }
            let port = self.port();
            if port.0.is_null() {
                return;
            }
            let mut transferred = 0;
            let mut completion_key = 0;
            let mut overlapped = std::ptr::null_mut();
            let result = unsafe {
                GetQueuedCompletionStatus(
                    port,
                    &mut transferred,
                    &mut completion_key,
                    &mut overlapped,
                    u32::MAX,
                )
            };
            if overlapped.is_null() {
                if self.stopping.load(Ordering::Acquire) {
                    return;
                }
                if let Err(error) = result {
                    crate::diagnostics::stderr_ln!(
                        "[dynwinrt] IOCP completion wait failed: {error}"
                    );
                }
                continue;
            }
            let key = overlapped as usize;
            let error = result.err().map(|error| win32_error_code(&error));
            let entry = self.lock_registry().entries.get(&key).cloned();
            let Some(entry) = entry else {
                crate::diagnostics::stderr_ln!(
                    "[dynwinrt] ignored completion for unknown OVERLAPPED {overlapped:p}"
                );
                continue;
            };
            let claimed = {
                let mut phase = entry.lock_phase();
                match &mut *phase {
                    OperationPhase::Submitting { stashed } => {
                        debug_assert!(
                            stashed.is_none(),
                            "duplicate IOCP completion packet while Submitting"
                        );
                        *stashed = Some(StashedCompletion { transferred, error });
                        false
                    }
                    OperationPhase::Pending => {
                        *phase = OperationPhase::Taken;
                        true
                    }
                    OperationPhase::Taken => {
                        crate::diagnostics::stderr_ln!(
                            "[dynwinrt] ignored duplicate completion for OVERLAPPED {overlapped:p}"
                        );
                        false
                    }
                }
            };
            if claimed {
                self.remove_entry(key, &entry);
                let operation = unsafe { entry.reclaim() };
                operation.deliver(transferred, error);
            }
        }
    }
}

fn is_read_eof(kind: IoKind, error: u32) -> bool {
    kind == IoKind::Read && matches!(error, ERROR_HANDLE_EOF | ERROR_BROKEN_PIPE)
}

fn win32_error_code(error: &windows_core::Error) -> u32 {
    let code = error.code().0 as u32;
    if code & 0xffff_0000 == 0x8007_0000 {
        code & 0xffff
    } else {
        code
    }
}

fn validate_operation_buffer(bytes: usize) -> IoResult<()> {
    if bytes > MAX_OPERATION_BUFFER_BYTES {
        return Err(IoError::new(format!(
            "IOCP operation Buffer exceeds the {MAX_OPERATION_BUFFER_BYTES} byte limit"
        )));
    }
    Ok(())
}

fn validate_capacity(operations: usize, bytes: usize, requested: usize) -> IoResult<()> {
    validate_operation_buffer(requested)?;
    if operations >= MAX_PENDING_OPERATIONS {
        return Err(IoError::new(format!(
            "IOCP pending operation limit ({MAX_PENDING_OPERATIONS}) was reached"
        )));
    }
    let total = bytes
        .checked_add(requested)
        .ok_or_else(|| IoError::new("IOCP pending Buffer accounting overflow"))?;
    if total > MAX_PENDING_BUFFER_BYTES {
        return Err(IoError::new(format!(
            "IOCP pending native Buffer limit ({MAX_PENDING_BUFFER_BYTES} bytes) would be exceeded"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "win32_io_tests.rs"]
mod tests;
