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

use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE, ReadDirectoryChangesW, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{
    CancelIoEx, CreateIoCompletionPort, DeviceIoControl, GetOverlappedResult,
    GetQueuedCompletionStatus, OVERLAPPED, OVERLAPPED_0_0, PostQueuedCompletionStatus,
};
use windows::Win32::System::Threading::CreateEventW;
use windows::Win32::System::WindowsProgramming::FILE_SKIP_COMPLETION_PORT_ON_SUCCESS;

use super::{Cleanup, OwnedResource, OwnedResourceAsyncLease};

windows_link::link!("kernel32.dll" "system" "ConnectNamedPipe" fn connect_named_pipe_raw(
    hnamedpipe: HANDLE,
    lpoverlapped: *mut OVERLAPPED,
) -> i32);
windows_link::link!("kernel32.dll" "system" "WaitCommEvent" fn wait_comm_event_raw(
    hfile: HANDLE,
    lpevtmask: *mut u32,
    lpoverlapped: *mut OVERLAPPED,
) -> i32);

pub const COMPLETION_WORKERS_MAX: usize = 4;
pub const MAX_PENDING_OPERATIONS: usize = 1024;
pub const MAX_OPERATION_BUFFER_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_PENDING_BUFFER_BYTES: usize = 256 * 1024 * 1024;

const ERROR_IO_PENDING: u32 = 997;
const ERROR_OPERATION_ABORTED: u32 = 995;
const ERROR_HANDLE_EOF: u32 = 38;
const ERROR_BROKEN_PIPE: u32 = 109;
const ERROR_PIPE_CONNECTED: u32 = 535;
const ERROR_NOT_FOUND: u32 = 1168;
const WAIT_TIMEOUT: u32 = 258;
const COMPLETION_WAIT_TIMEOUT_MS: u32 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoKind {
    Read,
    Write,
    ConnectNamedPipe,
    DeviceIoControl,
    ReadDirectoryChanges,
    WaitCommEvent,
}

impl IoKind {
    const fn native_function_name(self) -> &'static str {
        match self {
            Self::Read => "ReadFile",
            Self::Write => "WriteFile",
            Self::ConnectNamedPipe => "ConnectNamedPipe",
            Self::DeviceIoControl => "DeviceIoControl",
            Self::ReadDirectoryChanges => "ReadDirectoryChangesW",
            Self::WaitCommEvent => "WaitCommEvent",
        }
    }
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

impl fmt::Debug for IoCancellation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IoCancellation")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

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

enum IoBuffer {
    Bytes(Vec<u8>),
    /// 4-byte aligned backing required by `ReadDirectoryChangesW` (`FILE_NOTIFY_INFORMATION`).
    AlignedU32 {
        words: Vec<u32>,
        byte_len: usize,
    },
}

impl IoBuffer {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Bytes(bytes) => bytes.as_slice(),
            Self::AlignedU32 { words, byte_len } => unsafe {
                std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), *byte_len)
            },
        }
    }

    fn as_mut_ptr_and_len(&mut self) -> (*mut u8, usize) {
        match self {
            Self::Bytes(bytes) => (bytes.as_mut_ptr(), bytes.len()),
            Self::AlignedU32 { words, byte_len } => (words.as_mut_ptr().cast::<u8>(), *byte_len),
        }
    }

    #[cfg(test)]
    fn as_ptr(&self) -> *const u8 {
        self.as_slice().as_ptr()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.as_slice().len()
    }
}

/// Owned manual-reset Win32 event handle attached to `OVERLAPPED.hEvent` for
/// `WaitCommEvent` (with low bit 0 so IOCP completion packets still queue) and
/// closed strictly after IOCP retirement.
struct ManualResetEvent(HANDLE);

// Win32 event HANDLEs are process-wide kernel handles safe to transfer across threads.
unsafe impl Send for ManualResetEvent {}

impl ManualResetEvent {
    fn new() -> IoResult<Self> {
        let handle = unsafe { CreateEventW(None, true, false, None) }.map_err(|error| {
            IoError::new(format!(
                "CreateEventW failed for WaitCommEvent OVERLAPPED.hEvent: {error}"
            ))
        })?;
        if handle.is_invalid() || ((handle.0 as usize) & 1) != 0 {
            let _ = unsafe { CloseHandle(handle) };
            return Err(IoError::new(
                "CreateEventW returned an invalid manual-reset event handle",
            ));
        }
        Ok(Self(handle))
    }

    fn handle(&self) -> HANDLE {
        self.0
    }
}

impl Drop for ManualResetEvent {
    fn drop(&mut self) {
        if let Err(error) = unsafe { CloseHandle(self.0) } {
            crate::diagnostics::stderr_ln!(
                "[dynwinrt] WaitCommEvent OVERLAPPED.hEvent CloseHandle failed: {error}"
            );
        }
    }
}

enum IoParams {
    ReadWrite,
    ConnectNamedPipe,
    DeviceIoControl {
        io_control_code: u32,
        input: Vec<u8>,
    },
    ReadDirectoryChanges {
        watch_subtree: bool,
        notify_filter: u32,
    },
    WaitCommEvent {
        event: ManualResetEvent,
    },
}

#[derive(Clone, Copy)]
enum SyscallParams {
    ReadWrite,
    ConnectNamedPipe,
    DeviceIoControl {
        io_control_code: u32,
        in_ptr: *const c_void,
        in_len: u32,
    },
    ReadDirectoryChanges {
        watch_subtree: bool,
        notify_filter: u32,
    },
    WaitCommEvent,
}

struct IoStorage {
    kind: IoKind,
    lease: OwnedResourceAsyncLease,
    buffer: IoBuffer,
    params: IoParams,
    event_mask: u32,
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
        self.storage.buffer.as_slice()
    }

    /// Returns the pinned `DWORD` event mask written by `WaitCommEvent`, or
    /// `None` for other operation kinds.
    pub fn event_mask(&self) -> Option<u32> {
        (self.storage.kind == IoKind::WaitCommEvent).then_some(self.storage.event_mask)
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

// Walk FILE_NOTIFY_INFORMATION only within the IOCP completion, never the
// allocation's unused tail. Zero bytes signals overflow and requires a rescan.
fn validate_directory_changes(buffer: &[u8], transferred: u32) -> IoResult<u32> {
    let invalid = || IoError::new("Invalid ReadDirectoryChangesW completion records");
    let mut rest = buffer.get(..transferred as usize).ok_or_else(invalid)?;
    if rest.is_empty() {
        return Ok(0);
    }
    loop {
        let header = rest.first_chunk::<12>().ok_or_else(invalid)?;
        let next = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        let name_len = u32::from_le_bytes(header[8..].try_into().unwrap()) as usize;
        if name_len == 0 || name_len % 2 != 0 || name_len > rest.len() - header.len() {
            return Err(invalid());
        }
        if next == 0 {
            return Ok(transferred);
        }
        if next % 4 != 0 || next < header.len() + name_len {
            return Err(invalid());
        }
        rest = rest.get(next..).ok_or_else(invalid)?;
    }
}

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
            None if self.storage.kind == IoKind::ReadDirectoryChanges => {
                validate_directory_changes(self.storage.buffer.as_slice(), transferred)
            }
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
        if !workers.is_empty() && !port.0.is_null() {
            // Best-effort instant wake; if any post fails, workers still observe
            // `stopping` within `COMPLETION_WAIT_TIMEOUT_MS`. Keep the IOCP handle
            // open until every worker thread has joined to avoid handle-reuse races.
            for _ in 0..workers.len() {
                let _ = self.core.post_wake(port);
            }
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
        self.prepare_read_write(resource, IoKind::Read, length, &[], offset)
    }

    /// Takes an immediate native snapshot; no caller-owned buffer is retained
    /// or subsequently read by Windows.
    pub fn prepare_write(
        self: &Arc<Self>,
        resource: &Arc<OwnedResource>,
        bytes: &[u8],
        offset: u64,
    ) -> IoResult<PreparedIo> {
        self.prepare_read_write(resource, IoKind::Write, bytes.len(), bytes, offset)
    }

    /// Prepares an overlapped `ConnectNamedPipe` operation on a server pipe
    /// handle opened with `FILE_FLAG_OVERLAPPED`.
    pub fn prepare_connect_named_pipe(
        self: &Arc<Self>,
        resource: &Arc<OwnedResource>,
    ) -> IoResult<PreparedIo> {
        let (lease, permit) = self.acquire_handle_and_permit(resource, 0)?;
        Ok(PreparedIo {
            runtime: Arc::clone(self),
            storage: IoStorage {
                kind: IoKind::ConnectNamedPipe,
                lease,
                buffer: IoBuffer::Bytes(Vec::new()),
                params: IoParams::ConnectNamedPipe,
                event_mask: 0,
                _permit: permit,
            },
            offset: 0,
            cancellation: IoCancellation::new(),
        })
    }

    /// Submits an overlapped `ConnectNamedPipe` operation. When a client is
    /// already connected (`ERROR_PIPE_CONNECTED`), completes inline with
    /// `Ok(0)` without expecting an IOCP packet.
    pub fn submit_connect_named_pipe(
        self: &Arc<Self>,
        resource: &Arc<OwnedResource>,
        token: u64,
        completions: Sender<IoCompletion>,
    ) -> IoResult<(Submission, IoCancellation)> {
        let prepared = self.prepare_connect_named_pipe(resource)?;
        let cancellation = prepared.cancellation();
        let submission = prepared.submit(token, completions)?;
        Ok((submission, cancellation))
    }

    /// Prepares an overlapped `DeviceIoControl` with pinned private snapshots
    /// of both input and output buffers retained until IOCP retirement.
    ///
    /// # Safety
    ///
    /// Generic `DeviceIoControl` accepts arbitrary driver-defined IOCTL codes
    /// whose input/output layouts may embed nested user-mode pointers or handle
    /// contracts that top-level byte copying cannot validate or pin. The caller
    /// must ensure `io_control_code`, `input`, and `output_length` satisfy the
    /// target device driver's ABI contract and that `input` does not contain
    /// embedded user-mode pointers whose pointees could be invalidated before
    /// the returned `IoCompletion` is received.
    pub unsafe fn prepare_device_io_control(
        self: &Arc<Self>,
        resource: &Arc<OwnedResource>,
        io_control_code: u32,
        input: &[u8],
        output_length: usize,
    ) -> IoResult<PreparedIo> {
        let total_bytes = input
            .len()
            .checked_add(output_length)
            .ok_or_else(|| IoError::new("IOCP operation Buffer accounting overflow"))?;
        let (lease, permit) = self.acquire_handle_and_permit(resource, total_bytes)?;
        let mut pinned_input = Vec::new();
        pinned_input
            .try_reserve_exact(input.len())
            .map_err(|_| IoError::new("Unable to allocate private DeviceIoControl input buffer"))?;
        pinned_input.extend_from_slice(input);
        let mut output = Vec::new();
        output.try_reserve_exact(output_length).map_err(|_| {
            IoError::new("Unable to allocate private DeviceIoControl output buffer")
        })?;
        output.resize(output_length, 0);
        Ok(PreparedIo {
            runtime: Arc::clone(self),
            storage: IoStorage {
                kind: IoKind::DeviceIoControl,
                lease,
                buffer: IoBuffer::Bytes(output),
                params: IoParams::DeviceIoControl {
                    io_control_code,
                    input: pinned_input,
                },
                event_mask: 0,
                _permit: permit,
            },
            offset: 0,
            cancellation: IoCancellation::new(),
        })
    }

    /// Submits an overlapped `DeviceIoControl` operation with pinned input and
    /// output buffers.
    ///
    /// # Safety
    ///
    /// Same IOCTL buffer contract and nested-pointer lifetime obligations as
    /// [`Self::prepare_device_io_control`].
    pub unsafe fn submit_device_io_control(
        self: &Arc<Self>,
        resource: &Arc<OwnedResource>,
        io_control_code: u32,
        input: &[u8],
        output_length: usize,
        token: u64,
        completions: Sender<IoCompletion>,
    ) -> IoResult<(Submission, IoCancellation)> {
        let prepared = unsafe {
            self.prepare_device_io_control(resource, io_control_code, input, output_length)
        }?;
        let cancellation = prepared.cancellation();
        let submission = prepared.submit(token, completions)?;
        Ok((submission, cancellation))
    }

    /// Prepares an overlapped `ReadDirectoryChangesW` watch with a pinned
    /// DWORD-aligned output buffer.
    pub fn prepare_read_directory_changes(
        self: &Arc<Self>,
        resource: &Arc<OwnedResource>,
        buffer_length: usize,
        watch_subtree: bool,
        notify_filter: u32,
    ) -> IoResult<PreparedIo> {
        if buffer_length == 0 {
            return Err(IoError::new(
                "ReadDirectoryChangesW requires a non-empty output buffer",
            ));
        }
        let (lease, permit) = self.acquire_handle_and_permit(resource, buffer_length)?;
        let word_count = buffer_length.div_ceil(size_of::<u32>());
        let mut words = Vec::new();
        words.try_reserve_exact(word_count).map_err(|_| {
            IoError::new("Unable to allocate private ReadDirectoryChangesW output buffer")
        })?;
        words.resize(word_count, 0u32);
        Ok(PreparedIo {
            runtime: Arc::clone(self),
            storage: IoStorage {
                kind: IoKind::ReadDirectoryChanges,
                lease,
                buffer: IoBuffer::AlignedU32 {
                    words,
                    byte_len: buffer_length,
                },
                params: IoParams::ReadDirectoryChanges {
                    watch_subtree,
                    notify_filter,
                },
                event_mask: 0,
                _permit: permit,
            },
            offset: 0,
            cancellation: IoCancellation::new(),
        })
    }

    /// Submits an overlapped `ReadDirectoryChangesW` watch on an overlapped
    /// directory handle.
    pub fn submit_read_directory_changes(
        self: &Arc<Self>,
        resource: &Arc<OwnedResource>,
        buffer_length: usize,
        watch_subtree: bool,
        notify_filter: u32,
        token: u64,
        completions: Sender<IoCompletion>,
    ) -> IoResult<(Submission, IoCancellation)> {
        let prepared = self.prepare_read_directory_changes(
            resource,
            buffer_length,
            watch_subtree,
            notify_filter,
        )?;
        let cancellation = prepared.cancellation();
        let submission = prepared.submit(token, completions)?;
        Ok((submission, cancellation))
    }

    /// Prepares an overlapped `WaitCommEvent` with pinned `u32` event mask
    /// storage and a dedicated manual-reset `OVERLAPPED.hEvent` retained until
    /// IOCP retirement.
    pub fn prepare_wait_comm_event(
        self: &Arc<Self>,
        resource: &Arc<OwnedResource>,
    ) -> IoResult<PreparedIo> {
        let (lease, permit) = self.acquire_handle_and_permit(resource, 0)?;
        let event = ManualResetEvent::new()?;
        Ok(PreparedIo {
            runtime: Arc::clone(self),
            storage: IoStorage {
                kind: IoKind::WaitCommEvent,
                lease,
                buffer: IoBuffer::Bytes(Vec::new()),
                params: IoParams::WaitCommEvent { event },
                event_mask: 0,
                _permit: permit,
            },
            offset: 0,
            cancellation: IoCancellation::new(),
        })
    }

    /// Submits an overlapped `WaitCommEvent` operation with pinned `u32` event
    /// mask storage.
    pub fn submit_wait_comm_event(
        self: &Arc<Self>,
        resource: &Arc<OwnedResource>,
        token: u64,
        completions: Sender<IoCompletion>,
    ) -> IoResult<(Submission, IoCancellation)> {
        let prepared = self.prepare_wait_comm_event(resource)?;
        let cancellation = prepared.cancellation();
        let submission = prepared.submit(token, completions)?;
        Ok((submission, cancellation))
    }

    fn acquire_handle_and_permit(
        &self,
        resource: &Arc<OwnedResource>,
        buffer_bytes: usize,
    ) -> IoResult<(OwnedResourceAsyncLease, CapacityPermit)> {
        if self.core.shutting_down.load(Ordering::Acquire) {
            return Err(IoError::new("IOCP runtime is shutting down"));
        }
        if resource.cleanup() != Cleanup::CloseHandle {
            return Err(IoError::new(
                "OVERLAPPED I/O requires a CloseHandle resource",
            ));
        }
        validate_operation_buffer(buffer_bytes)?;
        let permit = CapacityPermit::acquire(&self.core.capacity, buffer_bytes)?;
        let lease = resource
            .async_lease(Cleanup::CloseHandle)
            .map_err(|error| IoError::new(error.message()))?;
        if lease.raw() == usize::MAX {
            return Err(IoError::new("OVERLAPPED I/O requires a valid file HANDLE"));
        }
        Ok((lease, permit))
    }

    fn prepare_read_write(
        self: &Arc<Self>,
        resource: &Arc<OwnedResource>,
        kind: IoKind,
        length: usize,
        bytes: &[u8],
        offset: u64,
    ) -> IoResult<PreparedIo> {
        let (lease, permit) = self.acquire_handle_and_permit(resource, length)?;
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(length)
            .map_err(|_| IoError::new("Unable to allocate private OVERLAPPED I/O buffer"))?;
        match kind {
            IoKind::Read => buffer.resize(length, 0),
            IoKind::Write => buffer.extend_from_slice(bytes),
            _ => unreachable!("prepare_read_write handles only Read/Write"),
        }
        Ok(PreparedIo {
            runtime: Arc::clone(self),
            storage: IoStorage {
                kind,
                lease,
                buffer: IoBuffer::Bytes(buffer),
                params: IoParams::ReadWrite,
                event_mask: 0,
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
        if task.storage.kind == IoKind::ReadDirectoryChanges
            && completion_modes & FILE_SKIP_COMPLETION_PORT_ON_SUCCESS != 0
        {
            return Err(IoError::new(
                "ReadDirectoryChangesW does not support FILE_SKIP_COMPLETION_PORT_ON_SUCCESS because Win32 conflates STATUS_PENDING and synchronous completion",
            ));
        }
        if task.cancellation.is_cancelled() {
            return Err(IoError::new("OVERLAPPED operation was aborted"));
        }

        let mut overlapped = OVERLAPPED::default();
        overlapped.Anonymous.Anonymous = OVERLAPPED_0_0 {
            Offset: task.offset as u32,
            OffsetHigh: (task.offset >> 32) as u32,
        };
        if let IoParams::WaitCommEvent { event } = &task.storage.params {
            // WaitCommEvent requires a valid manual-reset event in OVERLAPPED.hEvent;
            // low bit stays 0 so IOCP completion packets continue to queue normally.
            overlapped.hEvent = event.handle();
        }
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
        let (buf_ptr, buf_len, kind, params_snapshot, event_mask_ptr) = unsafe {
            let storage = std::ptr::addr_of_mut!((*raw).storage);
            let (buf_ptr, buf_len) = (*storage).buffer.as_mut_ptr_and_len();
            let event_mask_ptr = std::ptr::addr_of_mut!((*storage).event_mask);
            let params_snapshot = match &(*storage).params {
                IoParams::ReadWrite => SyscallParams::ReadWrite,
                IoParams::ConnectNamedPipe => SyscallParams::ConnectNamedPipe,
                IoParams::DeviceIoControl {
                    io_control_code,
                    input,
                } => SyscallParams::DeviceIoControl {
                    io_control_code: *io_control_code,
                    in_ptr: if input.is_empty() {
                        std::ptr::null()
                    } else {
                        input.as_ptr().cast()
                    },
                    in_len: input.len() as u32,
                },
                IoParams::ReadDirectoryChanges {
                    watch_subtree,
                    notify_filter,
                } => SyscallParams::ReadDirectoryChanges {
                    watch_subtree: *watch_subtree,
                    notify_filter: *notify_filter,
                },
                IoParams::WaitCommEvent { .. } => SyscallParams::WaitCommEvent,
            };
            (
                buf_ptr,
                buf_len,
                (*storage).kind,
                params_snapshot,
                event_mask_ptr,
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

        let error = unsafe {
            match (kind, params_snapshot) {
                (IoKind::Read, SyscallParams::ReadWrite) => ReadFile(
                    HANDLE(handle as *mut c_void),
                    Some(std::slice::from_raw_parts_mut(buf_ptr, buf_len)),
                    None,
                    Some(overlapped_ptr),
                )
                .err()
                .map(|error| win32_error_code(&error)),
                (IoKind::Write, SyscallParams::ReadWrite) => WriteFile(
                    HANDLE(handle as *mut c_void),
                    Some(std::slice::from_raw_parts(buf_ptr, buf_len)),
                    None,
                    Some(overlapped_ptr),
                )
                .err()
                .map(|error| win32_error_code(&error)),
                (IoKind::ConnectNamedPipe, SyscallParams::ConnectNamedPipe) => {
                    if connect_named_pipe_raw(HANDLE(handle as *mut c_void), overlapped_ptr) != 0 {
                        None
                    } else {
                        Some(GetLastError().0)
                    }
                }
                (
                    IoKind::DeviceIoControl,
                    SyscallParams::DeviceIoControl {
                        io_control_code,
                        in_ptr,
                        in_len,
                    },
                ) => DeviceIoControl(
                    HANDLE(handle as *mut c_void),
                    io_control_code,
                    (in_len != 0).then_some(in_ptr),
                    in_len,
                    (buf_len != 0).then_some(buf_ptr.cast()),
                    buf_len as u32,
                    None,
                    Some(overlapped_ptr),
                )
                .err()
                .map(|error| win32_error_code(&error)),
                (
                    IoKind::ReadDirectoryChanges,
                    SyscallParams::ReadDirectoryChanges {
                        watch_subtree,
                        notify_filter,
                    },
                ) => ReadDirectoryChangesW(
                    HANDLE(handle as *mut c_void),
                    buf_ptr.cast(),
                    buf_len as u32,
                    watch_subtree,
                    FILE_NOTIFY_CHANGE(notify_filter),
                    None,
                    Some(overlapped_ptr),
                    None,
                )
                .err()
                .map(|error| win32_error_code(&error)),
                (IoKind::WaitCommEvent, SyscallParams::WaitCommEvent) => {
                    if wait_comm_event_raw(
                        HANDLE(handle as *mut c_void),
                        event_mask_ptr,
                        overlapped_ptr,
                    ) != 0
                    {
                        None
                    } else {
                        Some(GetLastError().0)
                    }
                }
                _ => unreachable!("IoKind must match IoParams"),
            }
        };
        let expects_packet = match error {
            Some(code) if code != ERROR_IO_PENDING => false,
            None if kind != IoKind::ReadDirectoryChanges
                && completion_modes & FILE_SKIP_COMPLETION_PORT_ON_SUCCESS != 0 =>
            {
                false
            }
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
                "synchronous OVERLAPPED failure/inline completion must not queue an IOCP packet"
            );
            self.remove_entry(key, &entry);
            let mut operation = unsafe { entry.reclaim() };
            if let Some(completed) = stashed {
                operation.deliver(completed.transferred, completed.error);
                return Ok(Submission::CompletionPacket);
            }
            if (kind == IoKind::ConnectNamedPipe && error == ERROR_PIPE_CONNECTED)
                || is_read_eof(kind, error)
            {
                operation.deliver(0, None);
                return Ok(Submission::Inline);
            }
            operation.deactivate();
            return Err(IoError::native(kind.native_function_name(), error));
        }

        if error.is_none()
            && kind != IoKind::ReadDirectoryChanges
            && completion_modes & FILE_SKIP_COMPLETION_PORT_ON_SUCCESS != 0
        {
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

        let submission = if error.is_some() || kind == IoKind::ReadDirectoryChanges {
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
                    COMPLETION_WAIT_TIMEOUT_MS,
                )
            };
            if overlapped.is_null() {
                if self.stopping.load(Ordering::Acquire) {
                    return;
                }
                if let Err(error) = result
                    && win32_error_code(&error) != WAIT_TIMEOUT
                {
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
