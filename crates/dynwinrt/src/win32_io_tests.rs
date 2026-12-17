// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::IntoRawHandle;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, SetFileCompletionNotificationModes,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_core::HSTRING;

use super::super::ResourceAccess;

static TEST_LOCK: Mutex<()> = Mutex::new(());
static NEXT_NAME: AtomicUsize = AtomicUsize::new(1);
const TIMEOUT: Duration = Duration::from_secs(10);
const COMPLETION_TOKEN: u64 = 0x1234_5678_9abc_def0;

#[test]
fn directory_records_are_bounded_by_completed_bytes() {
    let mut bytes = [0u8; 32];
    bytes[0] = 16;
    bytes[8] = 2;
    bytes[24] = 4;
    assert_eq!(validate_directory_changes(&bytes, 0).unwrap(), 0);
    assert_eq!(validate_directory_changes(&bytes, 32).unwrap(), 32);
    for count in [1, 12, 16, 31, 33] {
        assert!(validate_directory_changes(&bytes, count).is_err());
    }
    for next in [4, 12, 14, 32, 36] {
        bytes[0] = next;
        assert!(validate_directory_changes(&bytes, 32).is_err());
    }
    bytes[0] = 16;
    for length in [0, 1, 6, 24] {
        bytes[8] = length;
        assert!(validate_directory_changes(&bytes, 32).is_err());
    }
}

struct LocalFile {
    resource: Arc<OwnedResource>,
    path: PathBuf,
}

impl LocalFile {
    fn new(write: bool) -> Self {
        let path = PathBuf::from(format!(
            "dynwinrt-native-iocp-{}-{}.bin",
            std::process::id(),
            NEXT_NAME.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::write(&path, b"native-iocp").unwrap();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(write)
            .custom_flags(FILE_FLAG_OVERLAPPED.0)
            .open(&path)
            .unwrap();
        let resource =
            unsafe { OwnedResource::adopt(file.into_raw_handle() as usize, Cleanup::CloseHandle) }
                .unwrap();
        Self { resource, path }
    }
}

impl Drop for LocalFile {
    fn drop(&mut self) {
        let _ = self.resource.close();
        let _ = std::fs::remove_file(&self.path);
    }
}

struct Pipe {
    client: Arc<OwnedResource>,
    peer: Arc<OwnedResource>,
}

impl Pipe {
    fn new(modes: u8) -> Self {
        let name = HSTRING::from(format!(
            "\\\\.\\pipe\\dynwinrt-native-iocp-{}-{}",
            std::process::id(),
            NEXT_NAME.fetch_add(1, Ordering::Relaxed),
        ));
        let peer = unsafe {
            CreateNamedPipeW(
                &name,
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4096,
                4096,
                0,
                None,
            )
        };
        assert!(!peer.is_invalid(), "CreateNamedPipeW failed");
        let peer = unsafe { OwnedResource::adopt(peer.0 as usize, Cleanup::CloseHandle) }.unwrap();
        let client = unsafe {
            CreateFileW(
                &name,
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .unwrap();
        let client =
            unsafe { OwnedResource::adopt(client.0 as usize, Cleanup::CloseHandle) }.unwrap();
        let connected = unsafe { ConnectNamedPipe(HANDLE(peer.raw() as *mut c_void), None) };
        assert!(
            connected.is_ok()
                || connected
                    .as_ref()
                    .is_err_and(|error| win32_error_code(error) == 535),
            "ConnectNamedPipe failed: {connected:?}"
        );
        // Deliberately bypass the capability cache: submission must query the
        // native file state, including changes made outside a tracked call.
        unsafe { SetFileCompletionNotificationModes(HANDLE(client.raw() as *mut c_void), modes) }
            .unwrap();
        unsafe { SetFileCompletionNotificationModes(HANDLE(client.raw() as *mut c_void), 0) }
            .unwrap();
        Self { client, peer }
    }

    fn write(&self, bytes: &[u8]) {
        let lease = self.peer.lease(Cleanup::CloseHandle).unwrap();
        let mut written = 0;
        unsafe {
            WriteFile(
                HANDLE(lease.raw() as *mut c_void),
                Some(bytes),
                Some(&mut written),
                None,
            )
        }
        .unwrap();
        assert_eq!(written as usize, bytes.len());
    }

    fn read(&self, bytes: &mut [u8]) {
        let lease = self.peer.lease(Cleanup::CloseHandle).unwrap();
        let mut read = 0;
        unsafe {
            ReadFile(
                HANDLE(lease.raw() as *mut c_void),
                Some(bytes),
                Some(&mut read),
                None,
            )
        }
        .unwrap();
        assert_eq!(read as usize, bytes.len());
    }
}

struct CancelOnDrop(IoCancellation);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

fn submit(task: PreparedIo) -> (Submission, Receiver<IoCompletion>, CancelOnDrop) {
    let cancellation = CancelOnDrop(task.cancellation());
    let (sender, receiver) = channel();
    let submission = task.submit(COMPLETION_TOKEN, sender).unwrap();
    (submission, receiver, cancellation)
}

fn receive(receiver: &Receiver<IoCompletion>) -> IoCompletion {
    receiver
        .recv_timeout(TIMEOUT)
        .expect("native I/O did not complete")
}

fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !condition() {
        assert!(Instant::now() < deadline, "native I/O state did not settle");
        std::thread::yield_now();
    }
}

fn assert_idle(runtime: &IocpRuntime, resource: &OwnedResource) {
    assert!(!resource.has_async_leases());
    assert!(!resource.has_active_async_io());
    assert_eq!(runtime.capacity_usage(), CapacityUsage::default());
    let registry = runtime.core.lock_registry();
    assert!(registry.entries.is_empty());
    assert_eq!(registry.active_submits, 0);
}

#[test]
fn native_io_types_are_send_without_a_language_runtime() {
    fn send<T: Send>() {}
    fn send_sync<T: Send + Sync>() {}
    send::<PreparedIo>();
    send::<IoCompletion>();
    send_sync::<Sender<IoCompletion>>();
    send_sync::<IoCancellation>();
    send_sync::<IocpRuntime>();
    send_sync::<OwnedResource>();
    let _: fn(PreparedIo, u64, Sender<IoCompletion>) -> IoResult<Submission> = PreparedIo::submit;
}

#[test]
fn capacity_bounds_operations_and_native_buffers() {
    validate_capacity(MAX_PENDING_OPERATIONS - 1, 0, 1).unwrap();
    assert!(
        validate_capacity(MAX_PENDING_OPERATIONS, 0, 1)
            .unwrap_err()
            .to_string()
            .contains("operation limit")
    );
    validate_capacity(0, MAX_PENDING_BUFFER_BYTES - 1, 1).unwrap();
    assert!(
        validate_capacity(0, MAX_PENDING_BUFFER_BYTES, 1)
            .unwrap_err()
            .to_string()
            .contains("Buffer limit")
    );
    assert!(
        validate_operation_buffer(MAX_OPERATION_BUFFER_BYTES + 1)
            .unwrap_err()
            .to_string()
            .contains("operation Buffer")
    );
    assert!(
        validate_capacity(0, usize::MAX, 1)
            .unwrap_err()
            .to_string()
            .contains("accounting overflow")
    );
    let capacity = Arc::new(Mutex::new(CapacityUsage::default()));
    let permit = CapacityPermit::acquire(&capacity, 16).unwrap();
    assert_eq!(
        *capacity.lock().unwrap(),
        CapacityUsage {
            operations: 1,
            buffer_bytes: 16,
        }
    );
    drop(permit);
    assert_eq!(*capacity.lock().unwrap(), CapacityUsage::default());
    let error = windows_core::Error::from_hresult(windows_core::HRESULT(
        0x8007_0000u32.wrapping_add(ERROR_IO_PENDING) as i32,
    ));
    assert_eq!(win32_error_code(&error), ERROR_IO_PENDING);
}

fn capacity_state(capacity: &Mutex<CapacityUsage>) -> (usize, usize) {
    let state = capacity.lock().unwrap();
    (state.operations, state.buffer_bytes)
}

#[test]
fn byte_capacity_and_operation_capacity_are_independent_and_failure_is_transactional() {
    let base = MAX_PENDING_BUFFER_BYTES - MAX_OPERATION_BUFFER_BYTES;
    let capacity = Arc::new(Mutex::new(CapacityUsage {
        operations: 0,
        buffer_bytes: base,
    }));
    let permit = CapacityPermit::acquire(&capacity, MAX_OPERATION_BUFFER_BYTES).unwrap();
    assert_eq!(capacity_state(&capacity), (1, MAX_PENDING_BUFFER_BYTES));
    assert!(CapacityPermit::acquire(&capacity, 1).is_err());
    assert_eq!(capacity_state(&capacity), (1, MAX_PENDING_BUFFER_BYTES));
    let zero = CapacityPermit::acquire(&capacity, 0).unwrap();
    assert_eq!(capacity_state(&capacity), (2, MAX_PENDING_BUFFER_BYTES));
    drop((zero, permit));
    assert_eq!(capacity_state(&capacity), (0, base));
    assert!(CapacityPermit::acquire(&capacity, MAX_OPERATION_BUFFER_BYTES + 1).is_err());
    assert_eq!(capacity_state(&capacity), (0, base));
    let failure = (|| -> IoResult<()> {
        let _permit = CapacityPermit::acquire(&capacity, 16)?;
        Err(IoError::new("operation preparation failed"))
    })();
    assert!(failure.is_err());
    assert_eq!(capacity_state(&capacity), (0, base));
    let panicked = std::panic::catch_unwind(|| {
        let _permit = CapacityPermit::acquire(&capacity, 16).unwrap();
        panic!("operation preparation unwound");
    });
    assert!(panicked.is_err());
    assert_eq!(capacity_state(&capacity), (0, base));
}

#[test]
fn racing_capacity_reservations_admit_only_one_operation_without_timing_assumptions() {
    use std::sync::Barrier;
    const WORKERS: usize = 4;
    let base = CapacityUsage {
        operations: MAX_PENDING_OPERATIONS - 1,
        buffer_bytes: MAX_PENDING_BUFFER_BYTES - 8,
    };
    let capacity = Arc::new(Mutex::new(base));
    let gate = Arc::new(Barrier::new(WORKERS + 1));
    let (result_tx, result_rx) = channel();
    let mut releases = Vec::new();
    let mut workers = Vec::new();
    for _ in 0..WORKERS {
        let capacity = Arc::clone(&capacity);
        let gate = Arc::clone(&gate);
        let result_tx = result_tx.clone();
        let (release_tx, release_rx) = channel();
        releases.push(release_tx);
        workers.push(std::thread::spawn(move || {
            gate.wait();
            let permit = CapacityPermit::acquire(&capacity, 8);
            result_tx.send(permit.is_ok()).unwrap();
            let _ = release_rx.recv();
            drop(permit);
        }));
    }
    gate.wait();
    let outcomes = (0..WORKERS)
        .map(|_| result_rx.recv_timeout(TIMEOUT))
        .collect::<Vec<_>>();
    let held = capacity_state(&capacity);
    for release in releases {
        let _ = release.send(());
    }
    for worker in workers {
        worker.join().unwrap();
    }
    assert_eq!(
        outcomes
            .into_iter()
            .map(Result::unwrap)
            .filter(|admitted| *admitted)
            .count(),
        1
    );
    assert_eq!(held, (MAX_PENDING_OPERATIONS, MAX_PENDING_BUFFER_BYTES));
    assert_eq!(
        capacity_state(&capacity),
        (base.operations, base.buffer_bytes)
    );
}

#[test]
fn completion_deactivation_removes_addresses_before_late_cancellation() {
    let state = IoCancellation::new();
    let event = unsafe { windows::Win32::System::Threading::CreateEventW(None, true, false, None) }
        .unwrap();
    let event = unsafe { OwnedResource::adopt(event.0 as usize, Cleanup::CloseHandle) }.unwrap();
    let overlapped = Box::new(OVERLAPPED::default());
    state.0.activate(event.raw(), &*overlapped);
    {
        let control = state.0.control.lock().unwrap();
        assert!(control.active);
        assert_eq!(control.overlapped, std::ptr::from_ref(&*overlapped));
    }
    state.0.deactivate();
    drop(overlapped);
    state.cancel();
    state.cancel();
    let control = state.0.control.lock().unwrap();
    assert!(!control.active);
    assert_eq!(control.handle, 0);
    assert!(control.overlapped.is_null());
    assert!(state.is_cancelled());
}

#[test]
fn native_modes_preserve_inline_packets_pending_cancellation_and_eof() {
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let runtime = IocpRuntime::shared().unwrap();
    assert!((1..=COMPLETION_WORKERS_MAX).contains(&runtime.worker_count()));
    for modes in [0, 1, 2, 3] {
        let pipe = Pipe::new(modes);
        assert_eq!(
            pipe.client.file_capability().cached_completion_modes(),
            None
        );
        pipe.write(b"ready");
        let (submission, receiver, cancel) =
            submit(runtime.prepare_read(&pipe.client, 5, 0).unwrap());
        assert_eq!(
            submission,
            if modes & 1 == 0 {
                Submission::CompletionPacket
            } else {
                Submission::Inline
            }
        );
        let completed = receive(&receiver);
        assert_eq!(completed.token(), COMPLETION_TOKEN);
        assert_eq!(completed.result().unwrap(), 5);
        assert_eq!(completed.buffer(), b"ready");
        assert_eq!(
            pipe.client.file_capability().cached_completion_modes(),
            Some(u32::from(modes))
        );
        assert!(!pipe.client.has_active_async_io());
        assert!(pipe.client.has_async_leases());
        assert!(pipe.client.close().is_err());
        assert!(
            pipe.client
                .lock_for_call(ResourceAccess::MutateState("file completion modes"))
                .is_err()
        );
        assert_eq!(runtime.capacity_usage().buffer_bytes, 5);
        drop(completed);
        cancel.0.cancel();
        assert_idle(runtime, &pipe.client);

        let (submission, receiver, cancel) =
            submit(runtime.prepare_read(&pipe.client, 4, 0).unwrap());
        assert_eq!(submission, Submission::Pending);
        {
            // Hold registry retirement, not cancellation. Even after CancelIoEx
            // returns, the OVERLAPPED, native bytes and lease remain owned.
            let registry = runtime.core.lock_registry();
            let entry = registry.entries.values().next().unwrap();
            let (pointer, len) = unsafe {
                let buffer = &(*entry.raw).storage.buffer;
                (buffer.as_ptr(), buffer.len())
            };
            cancel.0.cancel();
            cancel.0.cancel();
            assert!(pipe.client.has_active_async_io());
            assert!(pipe.client.has_async_leases());
            let (pointer_after, len_after) = unsafe {
                let buffer = &(*entry.raw).storage.buffer;
                (buffer.as_ptr(), buffer.len())
            };
            assert_eq!(pointer_after, pointer);
            assert_eq!(len_after, len);
            assert_eq!(len_after, 4);
            assert_eq!(runtime.capacity_usage().operations, 1);
            assert!(pipe.client.close().is_err());
        }
        let completed = receive(&receiver);
        assert_eq!(
            completed.result().unwrap_err().code(),
            Some(ERROR_OPERATION_ABORTED)
        );
        assert!(!pipe.client.has_active_async_io());
        assert!(pipe.client.has_async_leases());
        assert_eq!(runtime.capacity_usage().buffer_bytes, 4);
        drop(completed);
        assert_idle(runtime, &pipe.client);

        let (_, receiver, _cancel) = submit(runtime.prepare_read(&pipe.client, 4, 0).unwrap());
        pipe.write(b"next");
        let completed = receive(&receiver);
        assert_eq!(completed.result().unwrap(), 4);
        assert_eq!(completed.buffer(), b"next");
        drop(completed);

        let mut original = Vec::from(b"back");
        let write = runtime.prepare_write(&pipe.client, &original, 0).unwrap();
        original.fill(0);
        let (_, receiver, _cancel) = submit(write);
        let completed = receive(&receiver);
        assert_eq!(completed.kind(), IoKind::Write);
        assert_eq!(completed.result().unwrap(), 4);
        let mut received = [0; 4];
        pipe.read(&mut received);
        assert_eq!(&received, b"back");
        drop(completed);

        pipe.peer.close().unwrap();
        let (_, receiver, _cancel) = submit(runtime.prepare_read(&pipe.client, 4, 0).unwrap());
        let completed = receive(&receiver);
        assert_eq!(completed.result().unwrap(), 0);
        drop(completed);
        assert_idle(runtime, &pipe.client);
        pipe.client.close().unwrap();
    }
}

#[test]
fn prepared_cancellation_submission_errors_and_file_offsets_retire_once() {
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let runtime = IocpRuntime::shared().unwrap();
    let file = LocalFile::new(false);
    let prepared = runtime.prepare_read(&file.resource, 16, 0).unwrap();
    assert!(file.resource.has_async_leases());
    drop(prepared);
    assert_idle(runtime, &file.resource);

    let prepared = runtime.prepare_read(&file.resource, 16, 0).unwrap();
    prepared.cancellation().cancel();
    let (sender, receiver) = channel();
    let error = prepared.submit(COMPLETION_TOKEN, sender).unwrap_err();
    assert!(error.to_string().contains("aborted"));
    assert!(matches!(
        receiver.try_recv(),
        Err(TryRecvError::Disconnected)
    ));
    assert_idle(runtime, &file.resource);

    let write = runtime.prepare_write(&file.resource, b"denied", 0).unwrap();
    let (sender, receiver) = channel();
    let error = write.submit(COMPLETION_TOKEN, sender).unwrap_err();
    assert!(error.to_string().contains("WriteFile"));
    assert!(matches!(
        receiver.try_recv(),
        Err(TryRecvError::Disconnected)
    ));
    assert_idle(runtime, &file.resource);

    let event = unsafe { windows::Win32::System::Threading::CreateEventW(None, true, false, None) }
        .unwrap();
    let event = unsafe { OwnedResource::adopt(event.0 as usize, Cleanup::CloseHandle) }.unwrap();
    let invalid = runtime.prepare_read(&event, 1, 0).unwrap();
    let (sender, receiver) = channel();
    let error = invalid.submit(COMPLETION_TOKEN, sender).unwrap_err();
    assert!(error.to_string().contains("associate"));
    assert!(matches!(
        receiver.try_recv(),
        Err(TryRecvError::Disconnected)
    ));
    assert_idle(runtime, &event);
    event.close().unwrap();

    let (_, receiver, _cancel) = submit(runtime.prepare_read(&file.resource, 12, 7).unwrap());
    let completed = receive(&receiver);
    assert_eq!(completed.result().unwrap(), 4);
    assert_eq!(&completed.buffer()[..4], b"iocp");
    assert!(completed.buffer()[4..].iter().all(|byte| *byte == 0));
    drop(completed);
    let (_, receiver, _cancel) = submit(runtime.prepare_read(&file.resource, 4, 1 << 32).unwrap());
    let completed = receive(&receiver);
    assert_eq!(completed.result().unwrap(), 0);
    drop(completed);
    assert_idle(runtime, &file.resource);
}

#[test]
fn one_native_channel_routes_independent_operations_and_retains_their_leases() {
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let runtime = IocpRuntime::shared().unwrap();
    let ready = Pipe::new(FILE_SKIP_COMPLETION_PORT_ON_SUCCESS as u8);
    let pending = Pipe::new(0);
    let (sender, receiver) = channel();
    ready.write(b"data");
    assert_eq!(
        runtime
            .prepare_read(&ready.client, 4, 0)
            .unwrap()
            .submit(u64::MAX, sender.clone())
            .unwrap(),
        Submission::Inline
    );
    let task = runtime.prepare_read(&pending.client, 4, 0).unwrap();
    let cancellation = CancelOnDrop(task.cancellation());
    assert_eq!(task.submit(0, sender).unwrap(), Submission::Pending);
    cancellation.0.cancel();

    let completed = receive(&receiver);
    assert_eq!(completed.token(), u64::MAX);
    assert_eq!(completed.result().unwrap(), 4);
    assert_eq!(completed.buffer(), b"data");
    let cancelled = receive(&receiver);
    assert_eq!(cancelled.token(), 0);
    assert_eq!(
        cancelled.result().unwrap_err().code(),
        Some(ERROR_OPERATION_ABORTED)
    );
    assert_eq!(runtime.capacity_usage().operations, 2);
    assert!(ready.client.has_async_leases());
    assert!(pending.client.has_async_leases());
    assert!(!ready.client.has_active_async_io());
    assert!(!pending.client.has_active_async_io());
    assert!(matches!(
        receiver.recv_timeout(TIMEOUT),
        Err(RecvTimeoutError::Disconnected)
    ));
    drop(completed);
    assert!(!ready.client.has_async_leases());
    assert!(pending.client.has_async_leases());
    assert_eq!(runtime.capacity_usage().operations, 1);
    drop(cancelled);
    assert_idle(runtime, &pending.client);
}

#[test]
fn dropped_receivers_keep_pending_storage_until_terminal_and_retire_once() {
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let runtime = IocpRuntime::shared().unwrap();
    let pipe = Pipe::new(0);
    let prepared = runtime.prepare_read(&pipe.client, 4, 0).unwrap();
    let cancellation = CancelOnDrop(prepared.cancellation());
    let (sender, receiver) = channel();
    assert_eq!(
        prepared.submit(COMPLETION_TOKEN, sender).unwrap(),
        Submission::Pending
    );
    drop(receiver);
    {
        let registry = runtime.core.lock_registry();
        cancellation.0.cancel();
        assert_eq!(registry.entries.len(), 1);
        assert!(pipe.client.has_async_leases());
        assert!(pipe.client.has_active_async_io());
        assert_eq!(runtime.capacity_usage().buffer_bytes, 4);
    }
    wait_for(|| runtime.capacity_usage().operations == 0);
    assert_idle(runtime, &pipe.client);

    for modes in [0, 1, 2, 3] {
        let pipe = Pipe::new(modes);
        pipe.write(b"drop");
        let (sender, receiver) = channel();
        drop(receiver);
        assert_eq!(
            runtime
                .prepare_read(&pipe.client, 4, 0)
                .unwrap()
                .submit(COMPLETION_TOKEN, sender)
                .unwrap(),
            if modes & 1 == 0 {
                Submission::CompletionPacket
            } else {
                Submission::Inline
            }
        );
        wait_for(|| runtime.capacity_usage().operations == 0);
        assert_idle(runtime, &pipe.client);
    }

    let (_, receiver, cancellation) = submit(runtime.prepare_read(&pipe.client, 4, 0).unwrap());
    let weak = Arc::downgrade(&pipe.client);
    drop(pipe.client);
    assert!(weak.upgrade().is_some());
    cancellation.0.cancel();
    let completed = receive(&receiver);
    assert_eq!(
        completed.result().unwrap_err().code(),
        Some(ERROR_OPERATION_ABORTED)
    );
    assert!(weak.upgrade().is_some());
    drop(completed);
    assert!(weak.upgrade().is_none());
    assert_eq!(runtime.capacity_usage(), CapacityUsage::default());
}

#[test]
fn cancellation_racing_success_has_one_terminal_delivery() {
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let runtime = IocpRuntime::shared().unwrap();
    for modes in [0, 1, 2, 3] {
        for _ in 0..4 {
            let pipe = Pipe::new(modes);
            let (_, receiver, cancellation) =
                submit(runtime.prepare_read(&pipe.client, 4, 0).unwrap());
            std::thread::scope(|scope| {
                scope.spawn(|| pipe.write(b"race"));
                cancellation.0.cancel();
            });
            let completed = receive(&receiver);
            assert_eq!(completed.token(), COMPLETION_TOKEN);
            match completed.result() {
                Ok(bytes) => {
                    assert_eq!(bytes, 4);
                    assert_eq!(completed.buffer(), b"race");
                }
                Err(error) => assert_eq!(error.code(), Some(ERROR_OPERATION_ABORTED)),
            }
            assert!(pipe.client.has_async_leases());
            assert!(!pipe.client.has_active_async_io());
            drop(completed);
            cancellation.0.cancel();
            assert!(matches!(
                receiver.recv_timeout(TIMEOUT),
                Err(RecvTimeoutError::Disconnected)
            ));
            assert_idle(runtime, &pipe.client);
        }
    }
}

#[test]
fn queued_completions_hold_operation_and_native_byte_quotas_until_consumed() {
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let runtime = IocpRuntime::shared().unwrap();
    let pipe = Pipe::new(FILE_SKIP_COMPLETION_PORT_ON_SUCCESS as u8);
    let (sender, receiver) = channel();
    pipe.write(&vec![b'q'; MAX_PENDING_OPERATIONS]);
    for token in 0..MAX_PENDING_OPERATIONS {
        assert_eq!(
            runtime
                .prepare_read(&pipe.client, 1, 0)
                .unwrap()
                .submit(token as u64, sender.clone())
                .unwrap(),
            Submission::Inline
        );
    }
    assert!(!pipe.client.has_active_async_io());
    assert_eq!(
        runtime.capacity_usage(),
        CapacityUsage {
            operations: MAX_PENDING_OPERATIONS,
            buffer_bytes: MAX_PENDING_OPERATIONS,
        }
    );
    let error = runtime.prepare_read(&pipe.client, 0, 0).err().unwrap();
    assert!(error.to_string().contains("operation limit"));
    assert!(pipe.client.close().is_err());
    drop(receiver);
    assert_idle(runtime, &pipe.client);

    let (sender, receiver) = channel();
    for token in 0..MAX_PENDING_BUFFER_BYTES / MAX_OPERATION_BUFFER_BYTES {
        pipe.write(b"native-iocp");
        assert_eq!(
            runtime
                .prepare_read(&pipe.client, MAX_OPERATION_BUFFER_BYTES, 0)
                .unwrap()
                .submit(token as u64, sender.clone())
                .unwrap(),
            Submission::Inline
        );
    }
    assert!(!pipe.client.has_active_async_io());
    assert_eq!(
        runtime.capacity_usage().buffer_bytes,
        MAX_PENDING_BUFFER_BYTES
    );
    let error = runtime.prepare_read(&pipe.client, 1, 0).err().unwrap();
    assert!(error.to_string().contains("Buffer limit"));
    let error = runtime
        .prepare_read(&pipe.client, MAX_OPERATION_BUFFER_BYTES + 1, 0)
        .err()
        .unwrap();
    assert!(error.to_string().contains("operation Buffer"));
    let completed = receive(&receiver);
    assert_eq!(completed.token(), 0);
    assert_eq!(completed.result().unwrap(), 11);
    assert_eq!(&completed.buffer()[..11], b"native-iocp");
    assert_eq!(
        runtime.capacity_usage().buffer_bytes,
        MAX_PENDING_BUFFER_BYTES
    );
    drop(completed);
    assert_eq!(
        runtime.capacity_usage().buffer_bytes,
        3 * MAX_OPERATION_BUFFER_BYTES
    );
    drop(runtime.prepare_read(&pipe.client, 1, 0).unwrap());
    drop(receiver);
    assert_idle(runtime, &pipe.client);
}

fn install_submit_hooks(
    runtime: &IocpRuntime,
    target_token: u64,
    before_io: Option<Box<dyn FnOnce() + Send>>,
    after_io: Option<Box<dyn FnOnce(&RegisteredOperation) + Send>>,
) {
    *runtime.core.hooks.lock().unwrap() = Some(SubmitTestHooks {
        target_token,
        before_io,
        after_io,
    });
}

#[test]
fn submit_does_not_hold_registry_lock_across_native_io() {
    let runtime = IocpRuntime::new().unwrap();
    let pipe_a = Pipe::new(0);
    let pipe_b = Pipe::new(0);

    // Submit op A first; it remains Pending waiting for pipe A data.
    let task_a = runtime.prepare_read(&pipe_a.client, 4, 0).unwrap();
    let _cancel_a = CancelOnDrop(task_a.cancellation());
    let (tx_a, rx_a) = channel();
    assert_eq!(task_a.submit(1, tx_a).unwrap(), Submission::Pending);

    // Pause op B right after releasing `registry` and before calling ReadFile.
    let (entered_tx, entered_rx) = channel();
    let (resume_tx, resume_rx) = channel();
    install_submit_hooks(
        &runtime,
        2,
        Some(Box::new(move || {
            entered_tx.send(()).unwrap();
            resume_rx.recv_timeout(TIMEOUT).unwrap();
        })),
        None,
    );

    let task_b = runtime.prepare_read(&pipe_b.client, 4, 0).unwrap();
    let _cancel_b = CancelOnDrop(task_b.cancellation());
    let (tx_b, rx_b) = channel();
    let submit_b = std::thread::spawn(move || task_b.submit(2, tx_b));

    entered_rx
        .recv_timeout(TIMEOUT)
        .expect("op B did not enter Submitting");

    // While op B is paused in Submitting, complete op A. This would deadlock if
    // `submit()` still held `registry` across the OS syscall.
    pipe_a.write(b"free");
    let completed_a = receive(&rx_a);
    assert_eq!(completed_a.token(), 1);
    assert_eq!(completed_a.result().unwrap(), 4);
    assert_eq!(completed_a.buffer(), b"free");
    drop(completed_a);
    assert!(!pipe_a.client.has_async_leases());
    assert!(!pipe_a.client.has_active_async_io());
    assert_eq!(runtime.capacity_usage().operations, 1);

    // Release op B and finish cleanly.
    resume_tx.send(()).unwrap();
    assert_eq!(submit_b.join().unwrap().unwrap(), Submission::Pending);
    pipe_b.write(b"done");
    let completed_b = receive(&rx_b);
    assert_eq!(completed_b.token(), 2);
    assert_eq!(completed_b.result().unwrap(), 4);
    assert_eq!(completed_b.buffer(), b"done");
    drop(completed_b);
    assert_idle(&runtime, &pipe_a.client);
    assert_idle(&runtime, &pipe_b.client);
}

#[test]
fn completion_packet_arriving_before_submit_returns_delivers_once() {
    let runtime = IocpRuntime::new().unwrap();

    // Case 1: Immediate success with IOCP completion packet (modes = 0).
    // Worker dequeues and stashes the packet before `submit()` locks `phase`.
    let pipe = Pipe::new(0);
    pipe.write(b"fast");
    install_submit_hooks(
        &runtime,
        10,
        None,
        Some(Box::new(|entry| {
            wait_for(|| {
                matches!(
                    *entry.lock_phase(),
                    OperationPhase::Submitting { stashed: Some(_) }
                )
            });
        })),
    );
    let task = runtime.prepare_read(&pipe.client, 4, 0).unwrap();
    let (tx, rx) = channel();
    assert_eq!(task.submit(10, tx).unwrap(), Submission::CompletionPacket);
    let completed = receive(&rx);
    assert_eq!(completed.token(), 10);
    assert_eq!(completed.result().unwrap(), 4);
    assert_eq!(completed.buffer(), b"fast");
    assert!(matches!(
        rx.recv_timeout(TIMEOUT),
        Err(RecvTimeoutError::Disconnected)
    ));
    drop(completed);
    assert_idle(&runtime, &pipe.client);

    // Case 2: Pending read completes and is stashed by worker before `submit()` returns.
    let pipe = Pipe::new(0);
    let peer = Arc::clone(&pipe.peer);
    install_submit_hooks(
        &runtime,
        11,
        None,
        Some(Box::new(move |entry| {
            let lease = peer.lease(Cleanup::CloseHandle).unwrap();
            let mut written = 0;
            unsafe {
                WriteFile(
                    HANDLE(lease.raw() as *mut c_void),
                    Some(b"race"),
                    Some(&mut written),
                    None,
                )
            }
            .unwrap();
            assert_eq!(written, 4);
            wait_for(|| {
                matches!(
                    *entry.lock_phase(),
                    OperationPhase::Submitting { stashed: Some(_) }
                )
            });
        })),
    );
    let task = runtime.prepare_read(&pipe.client, 4, 0).unwrap();
    let (tx, rx) = channel();
    assert_eq!(task.submit(11, tx).unwrap(), Submission::Pending);
    let completed = receive(&rx);
    assert_eq!(completed.token(), 11);
    assert_eq!(completed.result().unwrap(), 4);
    assert_eq!(completed.buffer(), b"race");
    assert!(matches!(
        rx.recv_timeout(TIMEOUT),
        Err(RecvTimeoutError::Disconnected)
    ));
    drop(completed);
    assert_idle(&runtime, &pipe.client);
}

#[test]
fn cancellation_during_submitting_retires_once_without_leaks() {
    let runtime = IocpRuntime::new().unwrap();

    // Case A: cancel() fires while registered in Submitting BEFORE ReadFile enters kernel.
    {
        let pipe = Pipe::new(0);
        let (entered_tx, entered_rx) = channel();
        let (resume_tx, resume_rx) = channel();
        install_submit_hooks(
            &runtime,
            20,
            Some(Box::new(move || {
                entered_tx.send(()).unwrap();
                resume_rx.recv_timeout(TIMEOUT).unwrap();
            })),
            None,
        );
        let task = runtime.prepare_read(&pipe.client, 4, 0).unwrap();
        let cancel = task.cancellation();
        let (tx, rx) = channel();
        let worker = std::thread::spawn(move || task.submit(20, tx));
        entered_rx.recv_timeout(TIMEOUT).unwrap();
        cancel.cancel();
        resume_tx.send(()).unwrap();
        assert_eq!(worker.join().unwrap().unwrap(), Submission::Pending);
        let completed = receive(&rx);
        assert_eq!(completed.token(), 20);
        assert_eq!(
            completed.result().unwrap_err().code(),
            Some(ERROR_OPERATION_ABORTED)
        );
        assert!(matches!(
            rx.recv_timeout(TIMEOUT),
            Err(RecvTimeoutError::Disconnected)
        ));
        drop(completed);
        cancel.cancel();
        assert_idle(&runtime, &pipe.client);
    }

    // Case B: cancel() fires after ReadFile returns ERROR_IO_PENDING and the IOCP worker
    // stashes the abort packet before `submit()` finishes transitioning out of Submitting.
    {
        let pipe = Pipe::new(0);
        let (entered_tx, entered_rx) = channel();
        let (resume_tx, resume_rx) = channel();
        install_submit_hooks(
            &runtime,
            21,
            None,
            Some(Box::new(move |entry| {
                entered_tx.send(()).unwrap();
                resume_rx.recv_timeout(TIMEOUT).unwrap();
                wait_for(|| {
                    matches!(
                        *entry.lock_phase(),
                        OperationPhase::Submitting { stashed: Some(_) }
                    )
                });
            })),
        );
        let task = runtime.prepare_read(&pipe.client, 4, 0).unwrap();
        let cancel = task.cancellation();
        let (tx, rx) = channel();
        let worker = std::thread::spawn(move || task.submit(21, tx));
        entered_rx.recv_timeout(TIMEOUT).unwrap();
        cancel.cancel();
        resume_tx.send(()).unwrap();
        assert_eq!(worker.join().unwrap().unwrap(), Submission::Pending);
        let completed = receive(&rx);
        assert_eq!(completed.token(), 21);
        assert_eq!(
            completed.result().unwrap_err().code(),
            Some(ERROR_OPERATION_ABORTED)
        );
        assert!(matches!(
            rx.recv_timeout(TIMEOUT),
            Err(RecvTimeoutError::Disconnected)
        ));
        drop(completed);
        assert_idle(&runtime, &pipe.client);
    }

    // Case C: cancel() races an inline FILE_SKIP_COMPLETION_PORT_ON_SUCCESS read.
    {
        let pipe = Pipe::new(FILE_SKIP_COMPLETION_PORT_ON_SUCCESS as u8);
        pipe.write(b"fast");
        let (entered_tx, entered_rx) = channel();
        let (resume_tx, resume_rx) = channel();
        install_submit_hooks(
            &runtime,
            22,
            Some(Box::new(move || {
                entered_tx.send(()).unwrap();
                resume_rx.recv_timeout(TIMEOUT).unwrap();
            })),
            None,
        );
        let task = runtime.prepare_read(&pipe.client, 4, 0).unwrap();
        let cancel = task.cancellation();
        let (tx, rx) = channel();
        let worker = std::thread::spawn(move || task.submit(22, tx));
        entered_rx.recv_timeout(TIMEOUT).unwrap();
        cancel.cancel();
        resume_tx.send(()).unwrap();
        assert_eq!(worker.join().unwrap().unwrap(), Submission::Inline);
        let completed = receive(&rx);
        assert_eq!(completed.token(), 22);
        assert_eq!(completed.result().unwrap(), 4);
        assert_eq!(completed.buffer(), b"fast");
        assert!(matches!(
            rx.recv_timeout(TIMEOUT),
            Err(RecvTimeoutError::Disconnected)
        ));
        drop(completed);
        assert_idle(&runtime, &pipe.client);
    }

    // Case D: cancel() races a synchronous WriteFile failure on a read-only file.
    {
        let file = LocalFile::new(false);
        let (entered_tx, entered_rx) = channel();
        let (resume_tx, resume_rx) = channel();
        install_submit_hooks(
            &runtime,
            23,
            Some(Box::new(move || {
                entered_tx.send(()).unwrap();
                resume_rx.recv_timeout(TIMEOUT).unwrap();
            })),
            None,
        );
        let task = runtime.prepare_write(&file.resource, b"nope", 0).unwrap();
        let cancel = task.cancellation();
        let (tx, rx) = channel();
        let worker = std::thread::spawn(move || task.submit(23, tx));
        entered_rx.recv_timeout(TIMEOUT).unwrap();
        cancel.cancel();
        resume_tx.send(()).unwrap();
        let error = worker.join().unwrap().unwrap_err();
        assert!(error.to_string().contains("WriteFile"));
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Disconnected)));
        assert_idle(&runtime, &file.resource);
    }
}

#[test]
fn runtime_shutdown_drains_submitting_and_pending_operations_cleanly() {
    // Part 1: Explicit shutdown while one op is Pending and another is Submitting.
    {
        let runtime = IocpRuntime::new().unwrap();
        let pipe_pending = Pipe::new(0);
        let pipe_submitting = Pipe::new(0);
        let pipe_rejected = Pipe::new(0);

        let pending_task = runtime.prepare_read(&pipe_pending.client, 4, 0).unwrap();
        let (tx_pending, rx_pending) = channel();
        assert_eq!(
            pending_task.submit(30, tx_pending).unwrap(),
            Submission::Pending
        );

        let prepared_before_shutdown = runtime.prepare_read(&pipe_rejected.client, 4, 0).unwrap();

        let (entered_tx, entered_rx) = channel();
        let (resume_tx, resume_rx) = channel();
        install_submit_hooks(
            &runtime,
            31,
            Some(Box::new(move || {
                entered_tx.send(()).unwrap();
                resume_rx.recv_timeout(TIMEOUT).unwrap();
            })),
            None,
        );
        let submitting_task = runtime.prepare_read(&pipe_submitting.client, 4, 0).unwrap();
        let (tx_submitting, rx_submitting) = channel();
        let submit_thread = std::thread::spawn(move || submitting_task.submit(31, tx_submitting));
        entered_rx.recv_timeout(TIMEOUT).unwrap();

        let shutdown_runtime = Arc::clone(&runtime);
        let shutdown_thread = std::thread::spawn(move || shutdown_runtime.shutdown());
        wait_for(|| runtime.core.shutting_down.load(Ordering::Acquire));

        // New preparations and submissions fail closed during/after shutdown.
        assert!(
            runtime
                .prepare_read(&pipe_rejected.client, 4, 0)
                .err()
                .unwrap()
                .to_string()
                .contains("shutting down")
        );
        let (tx_rejected, rx_rejected) = channel();
        let rejected_err = prepared_before_shutdown
            .submit(32, tx_rejected)
            .unwrap_err();
        assert!(rejected_err.to_string().contains("shutting down"));
        assert!(matches!(
            rx_rejected.try_recv(),
            Err(TryRecvError::Disconnected)
        ));
        assert!(!pipe_rejected.client.has_async_leases());

        // Let the Submitting op proceed; shutdown drains both ops and joins all workers.
        resume_tx.send(()).unwrap();
        assert_eq!(submit_thread.join().unwrap().unwrap(), Submission::Pending);
        shutdown_thread.join().unwrap();
        assert_eq!(runtime.core.port.load(Ordering::Acquire), 0);
        assert!(runtime.workers.lock().unwrap().is_empty());

        let completed_pending = receive(&rx_pending);
        assert_eq!(
            completed_pending.result().unwrap_err().code(),
            Some(ERROR_OPERATION_ABORTED)
        );
        let completed_submitting = receive(&rx_submitting);
        assert_eq!(
            completed_submitting.result().unwrap_err().code(),
            Some(ERROR_OPERATION_ABORTED)
        );
        assert!(matches!(
            rx_pending.recv_timeout(TIMEOUT),
            Err(RecvTimeoutError::Disconnected)
        ));
        assert!(matches!(
            rx_submitting.recv_timeout(TIMEOUT),
            Err(RecvTimeoutError::Disconnected)
        ));
        drop(completed_pending);
        drop(completed_submitting);
        assert_idle(&runtime, &pipe_pending.client);
        assert_idle(&runtime, &pipe_submitting.client);
        assert_idle(&runtime, &pipe_rejected.client);
    }

    // Part 2: Dropping the last Arc<IocpRuntime> while an op is Pending cancels,
    // drains, joins workers, and closes the IOCP handle cleanly.
    {
        let runtime = IocpRuntime::new().unwrap();
        let pipe = Pipe::new(0);
        let task = runtime.prepare_read(&pipe.client, 4, 0).unwrap();
        let (tx, rx) = channel();
        assert_eq!(task.submit(40, tx).unwrap(), Submission::Pending);
        let weak = Arc::downgrade(&runtime);
        drop(runtime);
        assert!(weak.upgrade().is_none());

        let completed = receive(&rx);
        assert_eq!(completed.token(), 40);
        assert_eq!(
            completed.result().unwrap_err().code(),
            Some(ERROR_OPERATION_ABORTED)
        );
        assert!(matches!(
            rx.recv_timeout(TIMEOUT),
            Err(RecvTimeoutError::Disconnected)
        ));
        drop(completed);
        assert!(!pipe.client.has_async_leases());
        assert!(!pipe.client.has_active_async_io());
        pipe.client.close().unwrap();
    }
}

#[test]
fn concurrent_submissions_completions_and_cancellations_retire_cleanly() {
    use std::sync::Barrier;

    const THREADS: usize = 4;
    const ROUNDS: usize = 24;

    let runtime = IocpRuntime::new().unwrap();
    let barrier = Arc::new(Barrier::new(THREADS));
    let mut workers = Vec::with_capacity(THREADS);
    for worker_index in 0..THREADS {
        let runtime = Arc::clone(&runtime);
        let barrier = Arc::clone(&barrier);
        workers.push(std::thread::spawn(move || {
            let modes = (worker_index % 4) as u8;
            let pipe = Pipe::new(modes);
            barrier.wait();
            for round in 0..ROUNDS {
                let token = ((worker_index as u64) << 32) | (round as u64);
                let payload = [
                    b'a' + (worker_index as u8),
                    b'0' + ((round % 10) as u8),
                    b'x',
                    b'!',
                ];
                let task = runtime.prepare_read(&pipe.client, 4, 0).unwrap();
                let cancel = task.cancellation();
                let (tx, rx) = channel();
                match round % 3 {
                    0 => {
                        // Ready read (exercises immediate inline / immediate completion packet).
                        pipe.write(&payload);
                        let submission = task.submit(token, tx).unwrap();
                        assert_eq!(
                            submission,
                            if modes & 1 == 0 {
                                Submission::CompletionPacket
                            } else {
                                Submission::Inline
                            }
                        );
                        let completed = receive(&rx);
                        assert_eq!(completed.token(), token);
                        assert_eq!(completed.result().unwrap(), 4);
                        assert_eq!(completed.buffer(), &payload);
                        drop(completed);
                    }
                    1 => {
                        // Pending read completed concurrently by peer write.
                        let submission = task.submit(token, tx).unwrap();
                        assert_eq!(submission, Submission::Pending);
                        pipe.write(&payload);
                        let completed = receive(&rx);
                        assert_eq!(completed.token(), token);
                        assert_eq!(completed.result().unwrap(), 4);
                        assert_eq!(completed.buffer(), &payload);
                        drop(completed);
                    }
                    _ => {
                        // Pending read cancelled while other threads submit/complete.
                        let submission = task.submit(token, tx).unwrap();
                        assert_eq!(submission, Submission::Pending);
                        cancel.cancel();
                        let completed = receive(&rx);
                        assert_eq!(completed.token(), token);
                        assert_eq!(
                            completed.result().unwrap_err().code(),
                            Some(ERROR_OPERATION_ABORTED)
                        );
                        drop(completed);
                    }
                }
                assert!(matches!(
                    rx.recv_timeout(TIMEOUT),
                    Err(RecvTimeoutError::Disconnected)
                ));
            }
            assert!(!pipe.client.has_async_leases());
            assert!(!pipe.client.has_active_async_io());
            pipe.client.close().unwrap();
        }));
    }
    for worker in workers {
        worker.join().unwrap();
    }
    assert_eq!(runtime.capacity_usage(), CapacityUsage::default());
    let registry = runtime.core.lock_registry();
    assert!(registry.entries.is_empty());
    assert_eq!(registry.active_submits, 0);
}

#[test]
fn runtime_shutdown_exits_workers_when_wake_post_fails() {
    for (fail_after, via_drop) in [(0, false), (1, true)] {
        let runtime = IocpRuntime::new().unwrap();
        // Exercise one real completion-packet read so workers are active and waiting
        // in `GetQueuedCompletionStatus` before shutdown.
        let pipe = Pipe::new(0);
        pipe.write(b"wake");
        let task = runtime.prepare_read(&pipe.client, 4, 0).unwrap();
        let (tx, rx) = channel();
        assert_eq!(task.submit(50, tx).unwrap(), Submission::CompletionPacket);
        let completed = receive(&rx);
        assert_eq!(completed.buffer(), b"wake");
        drop(completed);
        assert_idle(&runtime, &pipe.client);

        *runtime.core.fail_wake_after.lock().unwrap() = Some(fail_after);
        let (done_tx, done_rx) = channel();
        let shutdown_thread = if via_drop {
            let weak = Arc::downgrade(&runtime);
            std::thread::spawn(move || {
                drop(runtime);
                done_tx.send(weak.upgrade().is_none()).unwrap();
            })
        } else {
            std::thread::spawn(move || {
                runtime.shutdown();
                assert_eq!(runtime.core.port.load(Ordering::Acquire), 0);
                assert!(runtime.workers.lock().unwrap().is_empty());
                done_tx.send(true).unwrap();
            })
        };
        let finished = done_rx
            .recv_timeout(TIMEOUT)
            .expect("shutdown hung after PostQueuedCompletionStatus failure");
        assert!(finished);
        shutdown_thread.join().unwrap();
        pipe.client.close().unwrap();
    }
}

#[test]
fn submitting_panic_cleans_up_entry_so_shutdown_never_hangs() {
    // Case 1: Panic before ReadFile/WriteFile runs.
    {
        let runtime = IocpRuntime::new().unwrap();
        let pipe = Pipe::new(0);
        install_submit_hooks(
            &runtime,
            60,
            Some(Box::new(|| panic!("injected before_io panic"))),
            None,
        );
        let task = runtime.prepare_read(&pipe.client, 4, 0).unwrap();
        let (tx, rx) = channel();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = task.submit(60, tx);
        }));
        assert!(panicked.is_err());
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Disconnected)));
        assert_idle(&runtime, &pipe.client);
        runtime.shutdown();
        pipe.client.close().unwrap();
    }

    // Case 2: Panic after ReadFile returned ERROR_IO_PENDING.
    {
        let runtime = IocpRuntime::new().unwrap();
        let pipe = Pipe::new(0);
        install_submit_hooks(
            &runtime,
            61,
            None,
            Some(Box::new(|_| panic!("injected after_io panic"))),
        );
        let task = runtime.prepare_read(&pipe.client, 4, 0).unwrap();
        let (tx, rx) = channel();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = task.submit(61, tx);
        }));
        assert!(panicked.is_err());
        let completed = receive(&rx);
        assert_eq!(completed.token(), 61);
        assert_eq!(
            completed.result().unwrap_err().code(),
            Some(ERROR_OPERATION_ABORTED)
        );
        assert!(matches!(
            rx.recv_timeout(TIMEOUT),
            Err(RecvTimeoutError::Disconnected)
        ));
        drop(completed);
        assert_idle(&runtime, &pipe.client);
        runtime.shutdown();
        pipe.client.close().unwrap();
    }
}

fn create_overlapped_pipe_server(modes: u8) -> (HSTRING, Arc<OwnedResource>) {
    let name = HSTRING::from(format!(
        "\\\\.\\pipe\\dynwinrt-connect-iocp-{}-{}",
        std::process::id(),
        NEXT_NAME.fetch_add(1, Ordering::Relaxed),
    ));
    let server = unsafe {
        CreateNamedPipeW(
            &name,
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            4096,
            0,
            None,
        )
    };
    assert!(!server.is_invalid(), "CreateNamedPipeW failed");
    if modes != 0 {
        unsafe { SetFileCompletionNotificationModes(server, modes) }.unwrap();
    }
    let server = unsafe { OwnedResource::adopt(server.0 as usize, Cleanup::CloseHandle) }.unwrap();
    (name, server)
}

fn open_pipe_client(name: &HSTRING) -> Arc<OwnedResource> {
    let client = unsafe {
        CreateFileW(
            name,
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            None,
        )
    }
    .unwrap();
    unsafe { OwnedResource::adopt(client.0 as usize, Cleanup::CloseHandle) }.unwrap()
}

#[test]
fn overlapped_connect_named_pipe_supports_pending_immediate_connected_and_cancellation() {
    let runtime = IocpRuntime::new().unwrap();

    for modes in [0, FILE_SKIP_COMPLETION_PORT_ON_SUCCESS as u8] {
        // Case 1: Pending ConnectNamedPipe completed when client connects later.
        {
            let (name, server) = create_overlapped_pipe_server(modes);
            let (tx, rx) = channel();
            let (submission, cancel) = runtime.submit_connect_named_pipe(&server, 101, tx).unwrap();
            let _cancel = CancelOnDrop(cancel);
            assert_eq!(submission, Submission::Pending);
            assert!(server.has_active_async_io());
            assert!(server.has_async_leases());

            let client = open_pipe_client(&name);
            let completed = receive(&rx);
            assert_eq!(completed.token(), 101);
            assert_eq!(completed.kind(), IoKind::ConnectNamedPipe);
            assert_eq!(completed.result().unwrap(), 0);
            assert!(completed.buffer().is_empty());
            assert_eq!(completed.event_mask(), None);
            assert!(!server.has_active_async_io());
            assert!(server.has_async_leases());
            drop(completed);
            assert_idle(&runtime, &server);

            // Prove the pipe is live by exchanging bytes across the connected endpoints.
            let (r_tx, r_rx) = channel();
            let (w_tx, w_rx) = channel();
            let _ = runtime
                .prepare_read(&server, 4, 0)
                .unwrap()
                .submit(102, r_tx)
                .unwrap();
            let _ = runtime
                .prepare_write(&client, b"ping", 0)
                .unwrap()
                .submit(103, w_tx)
                .unwrap();
            let wrote = receive(&w_rx);
            assert_eq!(wrote.result().unwrap(), 4);
            let read = receive(&r_rx);
            assert_eq!(read.result().unwrap(), 4);
            assert_eq!(read.buffer(), b"ping");
            drop((wrote, read));
            assert_idle(&runtime, &server);
            assert_idle(&runtime, &client);
            client.close().unwrap();
            server.close().unwrap();
        }

        // Case 2: Client connects BEFORE ConnectNamedPipe -> ERROR_PIPE_CONNECTED
        // completes synchronously inline without an IOCP completion packet.
        {
            let (name, server) = create_overlapped_pipe_server(modes);
            let client = open_pipe_client(&name);
            let (tx, rx) = channel();
            let (submission, _cancel) =
                runtime.submit_connect_named_pipe(&server, 104, tx).unwrap();
            assert_eq!(submission, Submission::Inline);
            let completed = receive(&rx);
            assert_eq!(completed.token(), 104);
            assert_eq!(completed.kind(), IoKind::ConnectNamedPipe);
            assert_eq!(completed.result().unwrap(), 0);
            assert!(matches!(
                rx.recv_timeout(TIMEOUT),
                Err(RecvTimeoutError::Disconnected)
            ));
            assert!(!server.has_active_async_io());
            assert!(server.has_async_leases());
            drop(completed);
            assert_idle(&runtime, &server);
            client.close().unwrap();
            server.close().unwrap();
        }

        // Case 3: Pending ConnectNamedPipe cancelled via CancelIoEx.
        {
            let (_name, server) = create_overlapped_pipe_server(modes);
            let (tx, rx) = channel();
            let (submission, cancel) = runtime.submit_connect_named_pipe(&server, 105, tx).unwrap();
            assert_eq!(submission, Submission::Pending);
            cancel.cancel();
            let completed = receive(&rx);
            assert_eq!(completed.token(), 105);
            assert_eq!(completed.kind(), IoKind::ConnectNamedPipe);
            assert_eq!(
                completed.result().unwrap_err().code(),
                Some(ERROR_OPERATION_ABORTED)
            );
            assert!(matches!(
                rx.recv_timeout(TIMEOUT),
                Err(RecvTimeoutError::Disconnected)
            ));
            drop(completed);
            assert_idle(&runtime, &server);
            server.close().unwrap();
        }
    }
}

struct TempDirWatch {
    path: PathBuf,
}

impl TempDirWatch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "dynwinrt-iocp-dirwatch-{}-{}",
            std::process::id(),
            NEXT_NAME.fetch_add(1, Ordering::Relaxed),
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn open_handle(&self, modes: u8) -> Arc<OwnedResource> {
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE,
        };
        let wide = HSTRING::from(self.path.as_os_str());
        let handle = unsafe {
            CreateFileW(
                &wide,
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .unwrap();
        if modes != 0 {
            unsafe { SetFileCompletionNotificationModes(handle, modes) }.unwrap();
        }
        unsafe { OwnedResource::adopt(handle.0 as usize, Cleanup::CloseHandle) }.unwrap()
    }
}

impl Drop for TempDirWatch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn overlapped_read_directory_changes_delivers_file_creation_cancels_and_rejects_skip_mode() {
    use windows::Win32::Storage::FileSystem::FILE_NOTIFY_CHANGE_FILE_NAME;

    let runtime = IocpRuntime::new().unwrap();
    let dir = TempDirWatch::new();
    let handle = dir.open_handle(0);

    // Zero-length buffer fails closed before submission.
    assert!(
        runtime
            .prepare_read_directory_changes(&handle, 0, false, FILE_NOTIFY_CHANGE_FILE_NAME.0)
            .is_err()
    );
    assert_idle(&runtime, &handle);

    // Case 1: Live directory watch receives file creation notification with aligned buffer.
    {
        let (tx, rx) = channel();
        let (submission, cancel) = runtime
            .submit_read_directory_changes(
                &handle,
                4096,
                false,
                FILE_NOTIFY_CHANGE_FILE_NAME.0,
                201,
                tx,
            )
            .unwrap();
        let _cancel = CancelOnDrop(cancel);
        assert_eq!(submission, Submission::Pending);
        assert!(handle.has_active_async_io());
        assert_eq!(runtime.capacity_usage().buffer_bytes, 4096);

        let filename = "created-watch-test.txt";
        std::fs::write(dir.path.join(filename), b"hello").unwrap();

        let completed = receive(&rx);
        assert_eq!(completed.token(), 201);
        assert_eq!(completed.kind(), IoKind::ReadDirectoryChanges);
        let bytes = completed.result().unwrap() as usize;
        assert!(
            bytes >= 12,
            "expected non-zero FILE_NOTIFY_INFORMATION bytes, got {bytes}"
        );
        let buf = completed.buffer();
        assert_eq!(buf.len(), 4096);
        assert_eq!(
            (buf.as_ptr() as usize) % 4,
            0,
            "buffer must be DWORD-aligned"
        );
        // Parse first FILE_NOTIFY_INFORMATION record:
        // offset 0: NextEntryOffset (u32), offset 4: Action (u32),
        // offset 8: FileNameLength in bytes (u32), offset 12..: UTF-16LE FileName.
        let name_byte_len = u32::from_le_bytes(buf[8..12].try_into().unwrap()) as usize;
        assert!(name_byte_len > 0 && 12 + name_byte_len <= bytes);
        let units = buf[12..12 + name_byte_len]
            .chunks_exact(2)
            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
            .collect::<Vec<_>>();
        let observed = String::from_utf16(&units).unwrap();
        assert_eq!(observed, filename);
        assert!(matches!(
            rx.recv_timeout(TIMEOUT),
            Err(RecvTimeoutError::Disconnected)
        ));
        drop(completed);
        assert_idle(&runtime, &handle);
    }

    // Case 2: Pending ReadDirectoryChangesW cancelled cleanly via CancelIoEx.
    {
        let (tx, rx) = channel();
        let (submission, cancel) = runtime
            .submit_read_directory_changes(
                &handle,
                1024,
                true,
                FILE_NOTIFY_CHANGE_FILE_NAME.0,
                202,
                tx,
            )
            .unwrap();
        assert_eq!(submission, Submission::Pending);
        cancel.cancel();
        let completed = receive(&rx);
        assert_eq!(completed.token(), 202);
        assert_eq!(completed.kind(), IoKind::ReadDirectoryChanges);
        assert_eq!(
            completed.result().unwrap_err().code(),
            Some(ERROR_OPERATION_ABORTED)
        );
        assert!(matches!(
            rx.recv_timeout(TIMEOUT),
            Err(RecvTimeoutError::Disconnected)
        ));
        drop(completed);
        assert_idle(&runtime, &handle);
    }

    handle.close().unwrap();

    // Case 3: Handle with FILE_SKIP_COMPLETION_PORT_ON_SUCCESS fails closed before dispatch.
    {
        let skip_handle = dir.open_handle(FILE_SKIP_COMPLETION_PORT_ON_SUCCESS as u8);
        let (tx, rx) = channel();
        let err = runtime
            .submit_read_directory_changes(
                &skip_handle,
                1024,
                false,
                FILE_NOTIFY_CHANGE_FILE_NAME.0,
                203,
                tx,
            )
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("FILE_SKIP_COMPLETION_PORT_ON_SUCCESS"),
            "{err}"
        );
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Disconnected)));
        assert_idle(&runtime, &skip_handle);
        skip_handle.close().unwrap();
    }
}

#[test]
fn overlapped_device_io_control_and_wait_comm_event_pin_storage_and_retire_cleanly() {
    // FSCTL_GET_COMPRESSION: CTL_CODE(FILE_DEVICE_FILE_SYSTEM=9, 15, METHOD_BUFFERED=0, FILE_ANY_ACCESS=0)
    const FSCTL_GET_COMPRESSION: u32 = 0x0009_003C;

    let runtime = IocpRuntime::new().unwrap();

    // DeviceIoControl live query on overlapped temp file (with and without skip-on-success).
    for modes in [0, FILE_SKIP_COMPLETION_PORT_ON_SUCCESS as u8] {
        let file = LocalFile::new(false);
        if modes != 0 {
            unsafe {
                SetFileCompletionNotificationModes(
                    HANDLE(file.resource.raw() as *mut c_void),
                    modes,
                )
            }
            .unwrap();
        }
        let (tx, rx) = channel();
        // SAFETY: FSCTL_GET_COMPRESSION takes no input buffer and writes a plain u16 compression state.
        let (submission, _cancel) = unsafe {
            runtime.submit_device_io_control(&file.resource, FSCTL_GET_COMPRESSION, &[], 2, 301, tx)
        }
        .unwrap();
        assert_eq!(
            submission,
            if modes & 1 == 0 {
                Submission::CompletionPacket
            } else {
                Submission::Inline
            }
        );
        let completed = receive(&rx);
        assert_eq!(completed.token(), 301);
        assert_eq!(completed.kind(), IoKind::DeviceIoControl);
        assert_eq!(completed.result().unwrap(), 2);
        assert_eq!(completed.buffer().len(), 2);
        assert_eq!(completed.event_mask(), None);
        drop(completed);
        assert_idle(&runtime, &file.resource);
    }

    // DeviceIoControl accounts for combined input + output buffer bytes and retires cleanly on error.
    {
        let file = LocalFile::new(false);
        let mut input = vec![0xAAu8; 32];
        // SAFETY: IOCTL code 0 is rejected synchronously by the OS; input contains plain bytes with no pointers.
        let prepared =
            unsafe { runtime.prepare_device_io_control(&file.resource, 0, &input, 64) }.unwrap();
        input.fill(0);
        assert_eq!(
            runtime.capacity_usage(),
            CapacityUsage {
                operations: 1,
                buffer_bytes: 96,
            }
        );
        let (tx, rx) = channel();
        let err = prepared.submit(302, tx).unwrap_err();
        assert!(err.to_string().contains("DeviceIoControl"), "{err}");
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Disconnected)));
        assert_idle(&runtime, &file.resource);
    }

    // WaitCommEvent creates a real manual-reset OVERLAPPED.hEvent (low bit 0), pins u32 mask
    // storage, attaches hEvent to OVERLAPPED before dispatch, and closes hEvent cleanly on drop.
    {
        use windows::Win32::Foundation::{GetHandleInformation, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{ResetEvent, SetEvent, WaitForSingleObject};

        let file = LocalFile::new(false);
        let prepared = runtime.prepare_wait_comm_event(&file.resource).unwrap();
        assert_eq!(
            runtime.capacity_usage(),
            CapacityUsage {
                operations: 1,
                buffer_bytes: 0,
            }
        );
        assert!(file.resource.has_async_leases());

        // Inspect the allocated manual-reset event and verify manual-reset semantics.
        let prepared_event = match &prepared.storage.params {
            IoParams::WaitCommEvent { event } => event.handle(),
            _ => unreachable!("WaitCommEvent prepared params"),
        };
        assert!(!prepared_event.is_invalid());
        assert_eq!((prepared_event.0 as usize) & 1, 0);
        unsafe { SetEvent(prepared_event) }.unwrap();
        // Two consecutive zero-timeout waits both observe WAIT_OBJECT_0 only on a manual-reset event.
        assert_eq!(
            unsafe { WaitForSingleObject(prepared_event, 0) },
            WAIT_OBJECT_0
        );
        assert_eq!(
            unsafe { WaitForSingleObject(prepared_event, 0) },
            WAIT_OBJECT_0
        );
        unsafe { ResetEvent(prepared_event) }.unwrap();

        drop(prepared);
        assert_idle(&runtime, &file.resource);
        // Dropping PreparedIo closed the manual-reset hEvent handle.
        let mut flags = 0u32;
        assert!(unsafe { GetHandleInformation(prepared_event, &mut flags) }.is_err());

        // Submit WaitCommEvent and verify OVERLAPPED.hEvent is populated before kernel call
        // and closed cleanly after synchronous failure retirement.
        let observed_event = Arc::new(AtomicUsize::new(0));
        let observed_for_hook = Arc::clone(&observed_event);
        install_submit_hooks(
            &runtime,
            303,
            None,
            Some(Box::new(move |entry| {
                let h_event = unsafe { (*entry.raw).overlapped.hEvent.0 as usize };
                observed_for_hook.store(h_event, Ordering::SeqCst);
            })),
        );
        let (tx, rx) = channel();
        let err = runtime
            .submit_wait_comm_event(&file.resource, 303, tx)
            .unwrap_err();
        assert!(err.to_string().contains("WaitCommEvent"), "{err}");
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Disconnected)));
        let h_event = observed_event.load(Ordering::SeqCst);
        assert_ne!(
            h_event, 0,
            "WaitCommEvent must attach a non-null OVERLAPPED.hEvent"
        );
        assert_eq!(
            h_event & 1,
            0,
            "OVERLAPPED.hEvent low bit must be 0 for IOCP delivery"
        );
        let mut flags = 0u32;
        assert!(
            unsafe { GetHandleInformation(HANDLE(h_event as *mut c_void), &mut flags) }.is_err(),
            "OVERLAPPED.hEvent must be closed on operation retirement"
        );
        assert_idle(&runtime, &file.resource);
    }
}
