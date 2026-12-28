// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Live runtime counters, infallible stderr diagnostics and FFI unwind guards
//! shared with the native language bindings.
//!
//! On Windows, Rust's `std::io::stderr()` silently discards writes when
//! `GetStdHandle(STD_ERROR_HANDLE)` is `NULL` or `INVALID_HANDLE_VALUE`, but
//! writing to a broken pipe or a closed/invalidated OS handle (`EBADF` /
//! `ERROR_BROKEN_PIPE` / `ERROR_INVALID_HANDLE`) returns an `io::Error` that
//! causes `eprintln!` (`std::io::stdio::_eprint`) to panic with
//! `failed printing to stderr`. Across an `extern "system"` / `extern "C"`
//! boundary (or inside a `catch_unwind` recovery arm or `Drop`), that panic
//! hits `panic_cannot_unwind` and aborts the host process with `0xc0000409`.

use std::any::Any;
use std::fmt::Arguments;
use std::io::Write;
use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

pub(crate) static DELEGATES: AtomicUsize = AtomicUsize::new(0);
pub(crate) static ASYNC_OPERATIONS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static ASYNC_PENDING_WAITS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static MEMORY_BUFFER_PINS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static WIN32_HANDLES: AtomicUsize = AtomicUsize::new(0);
pub(crate) static WIN32_ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static WIN32_PENDING_IO: AtomicUsize = AtomicUsize::new(0);
pub(crate) static WIN32_MESSAGE_WINDOWS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static WIN32_CALLBACKS: AtomicUsize = AtomicUsize::new(0);

/// Live owners in this copy of the runtime, across all threads. Individual
/// counts are independent observations, not a synchronization barrier.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CoreRuntimeDiagnostics {
    /// Native delegates, independent of the number of COM references.
    pub delegates: usize,
    /// Rust WinRT futures, including those not yet polled.
    pub async_operations: usize,
    /// Native completion registrations still awaiting notification.
    pub async_pending_waits: usize,
    /// MemoryBuffer leases, not the number of identities protected by them.
    pub memory_buffer_pins: usize,
    /// Open managed resources, counting shared handles only once.
    pub win32_resources: usize,
    /// Subset of `win32_resources` owned through a native memory allocator.
    pub win32_allocations: usize,
    /// Active overlapped I/O, excluding prepared and delivered buffers.
    pub win32_pending_io: usize,
    pub win32_message_windows: usize,
    /// Allocated callback thunks, including those awaiting safe retirement.
    pub win32_callbacks: usize,
}

impl CoreRuntimeDiagnostics {
    pub fn snapshot() -> Self {
        let win32_allocations = WIN32_ALLOCATIONS.load(Relaxed);
        Self {
            delegates: DELEGATES.load(Relaxed),
            async_operations: ASYNC_OPERATIONS.load(Relaxed),
            async_pending_waits: ASYNC_PENDING_WAITS.load(Relaxed),
            memory_buffer_pins: MEMORY_BUFFER_PINS.load(Relaxed),
            win32_resources: WIN32_HANDLES.load(Relaxed) + win32_allocations,
            win32_allocations,
            win32_pending_io: WIN32_PENDING_IO.load(Relaxed),
            win32_message_windows: WIN32_MESSAGE_WINDOWS.load(Relaxed),
            win32_callbacks: WIN32_CALLBACKS.load(Relaxed),
        }
    }
}

/// Move with the owned payload. For an explicitly releasable slot, take its
/// guard only when ownership actually ends (not on a failed close).
#[must_use]
#[derive(Debug)]
pub struct LiveGuard(&'static AtomicUsize);

impl LiveGuard {
    pub fn new(counter: &'static AtomicUsize) -> Self {
        counter.fetch_add(1, Relaxed);
        Self(counter)
    }
}

impl Drop for LiveGuard {
    fn drop(&mut self) {
        let previous = self.0.fetch_sub(1, Relaxed);
        debug_assert_ne!(previous, 0);
    }
}

fn discard_panic_payload(payload: Box<dyn Any + Send>) {
    if let Err(nested) = catch_unwind(AssertUnwindSafe(move || drop(payload))) {
        std::mem::forget(nested);
    }
}

/// Run `f` inside `catch_unwind` and safely consume any panic payload.
///
/// Raw `catch_unwind(...).is_err()` or `Err(_)` drops the caught
/// `Box<dyn Any + Send>` payload *outside* the `catch_unwind` frame; if a
/// custom `panic_any` payload panics during `Drop`, unwinding crosses the
/// `extern` boundary and aborts with `0xc0000409`. This helper catches
/// ordinary Rust unwinds, drops the caught payload inside a nested
/// `catch_unwind`, and forgets any nested drop panic payload (non-unwinding
/// aborts such as `panic = "abort"`, double panics inside `f`, or a panicking
/// panic hook still abort as usual).
pub fn catch_ffi_unwind<T, F: FnOnce() -> T>(f: F) -> Option<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(value) => Some(value),
        Err(payload) => {
            discard_panic_payload(payload);
            None
        }
    }
}

/// Drop `value` inside [`catch_ffi_unwind`], logging `diagnostic` to `stderr`
/// via [`write_stderr_line`] if `T::drop` unwinds.
pub fn drop_ffi_unwind<T>(value: T, diagnostic: &str) {
    if catch_ffi_unwind(move || drop(value)).is_none() {
        write_stderr_line(format_args!("{diagnostic}"));
    }
}

/// Wrapper whose `Drop` implementation runs inside [`catch_ffi_unwind`] so
/// foreign `extern "system"` / `extern "C"` release thunks (such as
/// `windows-rs`-generated COM delegate `Release` stubs) never unwind if a
/// captured closure or resource panics on drop.
pub struct GuardedDrop<T> {
    value: ManuallyDrop<T>,
    diagnostic: &'static str,
}

impl<T> GuardedDrop<T> {
    pub const fn new(value: T, diagnostic: &'static str) -> Self {
        Self {
            value: ManuallyDrop::new(value),
            diagnostic,
        }
    }
}

impl<T> Deref for GuardedDrop<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.value
    }
}

impl<T> DerefMut for GuardedDrop<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.value
    }
}

impl<T> Drop for GuardedDrop<T> {
    fn drop(&mut self) {
        // Safety: `Drop::drop` runs at most once; `self.value` is never read again.
        let value = unsafe { ManuallyDrop::take(&mut self.value) };
        drop_ffi_unwind(value, self.diagnostic);
    }
}

/// Write one diagnostic line to `stderr`, ignoring all I/O errors and catching
/// ordinary Rust formatting or write unwinds (including panicking custom panic
/// payloads) via [`catch_ffi_unwind`].
pub fn write_stderr_line(args: Arguments<'_>) {
    let _ = catch_ffi_unwind(|| {
        let mut stderr = std::io::stderr().lock();
        let _ = writeln!(stderr, "{args}");
    });
}

#[doc(hidden)]
#[macro_export]
macro_rules! __write_stderr_line {
    () => {
        $crate::diagnostics::write_stderr_line(::core::format_args!(""))
    };
    ($($arg:tt)+) => {
        $crate::diagnostics::write_stderr_line(::core::format_args!($($arg)+))
    };
}

/// Write a formatted diagnostic line to `stderr` without ever panicking.
pub use crate::__write_stderr_line as stderr_ln;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::fmt;
    use std::fs;
    use std::io::{Read, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[test]
    fn live_guard_balances_early_release_and_unwind() {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let mut slot = Some(LiveGuard::new(&COUNT));
        assert_eq!(COUNT.load(Relaxed), 1);
        assert!(
            catch_ffi_unwind(|| {
                let _second = LiveGuard::new(&COUNT);
                panic!("construction failed");
            })
            .is_none()
        );
        assert_eq!(COUNT.load(Relaxed), 1);
        drop(slot.take());
        assert_eq!(COUNT.load(Relaxed), 0);
        drop(slot);
        assert_eq!(COUNT.load(Relaxed), 0);
    }

    struct PanickingDisplay;

    impl fmt::Display for PanickingDisplay {
        fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
            panic!("Display implementation panicked");
        }
    }

    struct PanickingDrop;

    impl Drop for PanickingDrop {
        fn drop(&mut self) {
            panic!("Drop implementation panicked");
        }
    }

    /// Custom panic payload whose `Drop` panics with another instance of itself.
    struct RecursivePanickingPayload;

    impl Drop for RecursivePanickingPayload {
        fn drop(&mut self) {
            std::panic::panic_any(RecursivePanickingPayload);
        }
    }

    struct PanickingPayloadDisplay;

    impl fmt::Display for PanickingPayloadDisplay {
        fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
            std::panic::panic_any(RecursivePanickingPayload);
        }
    }

    struct SignaledPanickingDrop {
        dropped: Arc<AtomicBool>,
    }

    impl Drop for SignaledPanickingDrop {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
            std::panic::panic_any(RecursivePanickingPayload);
        }
    }

    struct SendUnknown(#[allow(dead_code)] windows_core::IUnknown);
    // Safety: test-only holder for our agile DynCompletedHandler / DynamicElementFactory
    // instances, accessed only on the single test thread.
    unsafe impl Send for SendUnknown {}

    #[test]
    fn write_stderr_line_catches_panicking_display() {
        write_stderr_line(format_args!("before {}", PanickingDisplay));
        stderr_ln!("macro {}", PanickingDisplay);
    }

    #[test]
    fn catch_ffi_unwind_and_write_stderr_line_survive_panicking_payload_drop() {
        assert!(
            catch_ffi_unwind(|| -> () { std::panic::panic_any(RecursivePanickingPayload) })
                .is_none()
        );
        write_stderr_line(format_args!("payload {}", PanickingPayloadDisplay));
        stderr_ln!("macro payload {}", PanickingPayloadDisplay);
        drop_ffi_unwind(
            RecursivePanickingPayload,
            "[dynwinrt] test panicking drop payload",
        );
        drop(GuardedDrop::new(
            RecursivePanickingPayload,
            "[dynwinrt] test guarded panicking drop payload",
        ));
    }

    #[test]
    fn broken_stderr_ffi_callbacks_do_not_abort() {
        const CHILD_ENV: &str = "DYNWINRT_BROKEN_STDERR_CHILD";
        if std::env::var(CHILD_ENV).as_deref() != Ok("1") {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "diagnostics::tests::broken_stderr_ffi_callbacks_do_not_abort",
                    "--nocapture",
                ])
                .env(CHILD_ENV, "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn broken-stderr child");

            // Close the read end of the child's stderr pipe before signaling
            // the child to proceed so stderr writes deterministically fail.
            drop(child.stderr.take());

            {
                let mut stdin = child.stdin.take().expect("child stdin");
                stdin.write_all(b"go\n").expect("signal child");
            }

            let mut stdout = String::new();
            child
                .stdout
                .take()
                .expect("child stdout")
                .read_to_string(&mut stdout)
                .expect("read child stdout");

            let status = child.wait().expect("wait broken-stderr child");
            assert!(
                status.success(),
                "child exited abnormally: {status:?} (code={:?}), stdout={stdout:?}",
                status.code()
            );
            assert_eq!(status.code(), Some(0));
            assert!(
                stdout.contains("broken-stderr-ok"),
                "missing completion marker in child stdout: {stdout:?}"
            );
            return;
        }

        // Wait for the parent to close the read end of our stderr pipe.
        let mut signal = String::new();
        std::io::stdin()
            .read_to_string(&mut signal)
            .expect("read go signal");
        assert!(signal.contains("go"), "unexpected stdin signal: {signal:?}");

        // Confirm stderr is genuinely broken so raw `eprintln!` would panic.
        assert!(
            std::io::stderr().write_all(b"probe\n").is_err(),
            "expected stderr write to fail on broken pipe"
        );

        // 1. Direct diagnostic helper and macro survive broken stderr (including panicking payloads).
        write_stderr_line(format_args!("broken stderr line {}", 1));
        stderr_ln!("broken stderr macro {}", 2);
        stderr_ln!("broken stderr panicking display {}", PanickingDisplay);
        stderr_ln!(
            "broken stderr panicking payload display {}",
            PanickingPayloadDisplay
        );

        use core::ffi::c_void;
        use windows::Foundation::Uri;
        use windows::System::Threading::{ThreadPool, WorkItemHandler};
        use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize};
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
        };
        use windows_core::{GUID, HRESULT, IUnknown, Interface, h};
        use windows_future::{AsyncStatus, IAsyncInfo};

        const E_FAIL: HRESULT = HRESULT(0x80004005u32 as i32);

        // 2. DynamicDelegate invoke panic (with panicking payload) and panicking Drop survive broken stderr.
        {
            let iid = GUID::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888);
            let delegate = crate::delegate::create_delegate(
                iid,
                vec![],
                Box::new(|_| std::panic::panic_any(RecursivePanickingPayload)),
            );
            #[repr(C)]
            struct Delegate0Vtbl {
                base: windows_core::IUnknown_Vtbl,
                invoke: unsafe extern "system" fn(*mut c_void) -> HRESULT,
            }
            let raw = delegate.as_raw();
            let vtbl = unsafe { *(raw as *const *const Delegate0Vtbl) };
            let hr = unsafe { ((*vtbl).invoke)(raw) };
            assert_eq!(hr, E_FAIL);
            drop(delegate);

            let drop_guard = PanickingDrop;
            let release_delegate = crate::delegate::create_delegate(
                iid,
                vec![],
                Box::new(move |_| {
                    let _ = &drop_guard;
                    HRESULT(0)
                }),
            );
            drop(release_delegate);
        }

        // 3. SignatureDelegate invoke panic (with panicking payload) and panicking Drop survive broken stderr.
        {
            let table = crate::MetadataTable::new();
            let iid = GUID::from_u128(0x2222_3333_4444_5555_6666_7777_8888_9999);
            let sig = crate::MethodSignature::new(&table);
            let delegate = crate::delegate::try_create_delegate_with_signature(
                iid,
                sig.clone(),
                crate::delegate::DelegateThreadingPolicy::Agile,
                Box::new(|_| std::panic::panic_any(RecursivePanickingPayload)),
            )
            .expect("create SignatureDelegate");
            #[repr(C)]
            struct Delegate0Vtbl {
                base: windows_core::IUnknown_Vtbl,
                invoke: unsafe extern "system" fn(*mut c_void) -> HRESULT,
            }
            let raw = delegate.as_raw();
            let vtbl = unsafe { *(raw as *const *const Delegate0Vtbl) };
            let hr = unsafe { ((*vtbl).invoke)(raw) };
            assert_eq!(hr, E_FAIL);
            drop(delegate);

            let drop_guard = PanickingDrop;
            let release_delegate = crate::delegate::try_create_delegate_with_signature(
                iid,
                sig,
                crate::delegate::DelegateThreadingPolicy::Agile,
                Box::new(move |_| {
                    let _ = &drop_guard;
                    Ok(Vec::new())
                }),
            )
            .expect("create SignatureDelegate with panicking drop");
            drop(release_delegate);
        }

        // 4. DynCompletedHandler invoke panic, self-pinning, and panicking Drop.
        {
            #[repr(C)]
            struct CompletedVtbl {
                base: windows_core::IUnknown_Vtbl,
                invoke: unsafe extern "system" fn(*mut c_void, *mut c_void, AsyncStatus) -> HRESULT,
            }
            let iid = GUID::from_u128(0x3333_4444_5555_6666_7777_8888_9999_aaaa);
            let holder: Arc<Mutex<Option<SendUnknown>>> = Arc::new(Mutex::new(None));
            let holder_cb = holder.clone();
            let handler = crate::dasync::create_dyn_completed_handler_for_test(
                Arc::new(move |_status| {
                    // Drop the last external reference while inside invoke to verify self-pinning.
                    drop(holder_cb.lock().unwrap().take());
                    std::panic::panic_any(RecursivePanickingPayload);
                }),
                iid,
            );
            let raw = handler.as_raw();
            *holder.lock().unwrap() = Some(SendUnknown(handler));
            let vtbl = unsafe { *(raw as *const *const CompletedVtbl) };
            let hr = unsafe { ((*vtbl).invoke)(raw, std::ptr::null_mut(), AsyncStatus::Completed) };
            assert_eq!(hr, E_FAIL);
            assert!(holder.lock().unwrap().is_none());

            let drop_guard = PanickingDrop;
            let release_handler = crate::dasync::create_dyn_completed_handler_for_test(
                Arc::new(move |_| {
                    let _ = &drop_guard;
                }),
                iid,
            );
            drop(release_handler);
        }

        // 5. AsyncActionCompletedHandler invoke panic AND final Release drop of a panicking closure.
        {
            let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
            let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
            let action_handler_dropped = Arc::new(AtomicBool::new(false));
            let drop_guard = SignaledPanickingDrop {
                dropped: action_handler_dropped.clone(),
            };
            let work = WorkItemHandler::new(move |_| {
                let _ = gate_rx.recv();
                Ok(())
            });
            let action = ThreadPool::RunAsync(&work).expect("ThreadPool::RunAsync");
            let info: IAsyncInfo = action.cast().expect("cast IAsyncInfo");
            let table = crate::MetadataTable::new();
            let async_info = crate::AsyncInfo {
                info,
                async_type: table.async_action(),
            };
            let done_tx = Mutex::new(Some(done_tx));
            crate::dasync::register_completed_handler_for_test(&async_info, move |_status| {
                let _ = &drop_guard;
                if let Some(tx) = done_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                std::panic::panic_any(RecursivePanickingPayload);
            })
            .expect("register completed handler");
            let _ = gate_tx.send(());
            done_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("AsyncActionCompletedHandler should have fired");
            drop(async_info);
            drop(action);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !action_handler_dropped.load(Ordering::SeqCst) {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for AsyncActionCompletedHandler final Release"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        // 6. DynamicElementFactory get_element/recycle_element panics, self-pinning, and Drop.
        {
            #[repr(C)]
            struct ElementFactoryVtbl {
                base: crate::com_helpers::IInspectableVtbl,
                get_element: unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    *mut *mut c_void,
                ) -> HRESULT,
                recycle_element: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
            }
            let arg_uri = Uri::CreateUri(h!("https://example.com")).expect("create Uri");
            let arg_unk: IUnknown = arg_uri.cast().expect("cast IUnknown");

            let get_holder: Arc<Mutex<Option<SendUnknown>>> = Arc::new(Mutex::new(None));
            let get_holder_cb = get_holder.clone();
            let factory = crate::element_factory::create_element_factory(
                Box::new(move |_| {
                    drop(get_holder_cb.lock().unwrap().take());
                    std::panic::panic_any(RecursivePanickingPayload);
                }),
                Box::new(|_| HRESULT(0)),
            );
            let raw = factory.as_raw();
            *get_holder.lock().unwrap() = Some(SendUnknown(factory));
            let vtbl = unsafe { *(raw as *const *const ElementFactoryVtbl) };
            let mut out = std::ptr::null_mut();
            let hr = unsafe { ((*vtbl).get_element)(raw, arg_unk.as_raw(), &mut out) };
            assert_eq!(hr, E_FAIL);
            assert!(out.is_null());
            assert!(get_holder.lock().unwrap().is_none());

            let recycle_holder: Arc<Mutex<Option<SendUnknown>>> = Arc::new(Mutex::new(None));
            let recycle_holder_cb = recycle_holder.clone();
            let factory = crate::element_factory::create_element_factory(
                Box::new(|_| Err(E_FAIL)),
                Box::new(move |_| {
                    drop(recycle_holder_cb.lock().unwrap().take());
                    std::panic::panic_any(RecursivePanickingPayload);
                }),
            );
            let raw = factory.as_raw();
            *recycle_holder.lock().unwrap() = Some(SendUnknown(factory));
            let vtbl = unsafe { *(raw as *const *const ElementFactoryVtbl) };
            let hr = unsafe { ((*vtbl).recycle_element)(raw, arg_unk.as_raw()) };
            assert_eq!(hr, E_FAIL);
            assert!(recycle_holder.lock().unwrap().is_none());

            let get_dropped = Arc::new(AtomicBool::new(false));
            let recycle_dropped = Arc::new(AtomicBool::new(false));
            let get_drop_guard = SignaledPanickingDrop {
                dropped: get_dropped.clone(),
            };
            let recycle_drop_guard = SignaledPanickingDrop {
                dropped: recycle_dropped.clone(),
            };
            let release_factory = crate::element_factory::create_element_factory(
                Box::new(move |_| {
                    let _ = &get_drop_guard;
                    Err(E_FAIL)
                }),
                Box::new(move |_| {
                    let _ = &recycle_drop_guard;
                    HRESULT(0)
                }),
            );
            drop(release_factory);
            assert!(
                get_dropped.load(Ordering::SeqCst),
                "expected get_element capture drop to run"
            );
            assert!(
                recycle_dropped.load(Ordering::SeqCst),
                "expected recycle_element capture drop to run even after get_element drop panicked"
            );
        }

        // 7. DispatcherQueueHandler and shutdown TypedEventHandler invoke panics + final Release drops.
        {
            struct StaApartment;
            impl Drop for StaApartment {
                fn drop(&mut self) {
                    unsafe { RoUninitialize() };
                }
            }

            let pump_until = |mut done: Box<dyn FnMut() -> bool>| {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !done() {
                    assert!(
                        Instant::now() < deadline,
                        "timed out pumping DispatcherQueue messages"
                    );
                    let mut msg = MSG::default();
                    for _ in 0..64 {
                        if !unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                            break;
                        }
                        unsafe {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            };

            std::thread::spawn(move || {
                unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.expect("RoInitialize STA");
                let _apartment = StaApartment;
                let mut queue = crate::SystemDispatcherQueue::ensure_for_current_thread()
                    .expect("create SystemDispatcherQueue");

                let starting_invoked = Arc::new(AtomicBool::new(false));
                let completed_invoked = Arc::new(AtomicBool::new(false));
                let starting_dropped = Arc::new(AtomicBool::new(false));
                let completed_dropped = Arc::new(AtomicBool::new(false));
                let starting_invoked_cb = starting_invoked.clone();
                let completed_invoked_cb = completed_invoked.clone();
                let starting_guard = SignaledPanickingDrop {
                    dropped: starting_dropped.clone(),
                };
                let completed_guard = SignaledPanickingDrop {
                    dropped: completed_dropped.clone(),
                };
                queue
                    .observe_shutdown(
                        move || {
                            let _ = &starting_guard;
                            starting_invoked_cb.store(true, Ordering::SeqCst);
                            std::panic::panic_any(RecursivePanickingPayload);
                        },
                        move || {
                            let _ = &completed_guard;
                            completed_invoked_cb.store(true, Ordering::SeqCst);
                            std::panic::panic_any(RecursivePanickingPayload);
                        },
                    )
                    .expect("observe_shutdown");

                let enqueued_invoked = Arc::new(AtomicBool::new(false));
                let enqueued_dropped = Arc::new(AtomicBool::new(false));
                let enqueued_invoked_cb = enqueued_invoked.clone();
                let enqueued_guard = SignaledPanickingDrop {
                    dropped: enqueued_dropped.clone(),
                };
                assert!(
                    queue
                        .handle()
                        .try_enqueue(move || {
                            let _ = &enqueued_guard;
                            enqueued_invoked_cb.store(true, Ordering::SeqCst);
                            std::panic::panic_any(RecursivePanickingPayload);
                        })
                        .expect("try_enqueue")
                );

                pump_until(Box::new({
                    let invoked = enqueued_invoked.clone();
                    let dropped = enqueued_dropped.clone();
                    move || invoked.load(Ordering::SeqCst) && dropped.load(Ordering::SeqCst)
                }));

                assert!(queue.request_shutdown().expect("request_shutdown"));
                pump_until(Box::new({
                    let starting = starting_invoked.clone();
                    let completed = completed_invoked.clone();
                    move || starting.load(Ordering::SeqCst) && completed.load(Ordering::SeqCst)
                }));
                drop(queue);
                pump_until(Box::new({
                    let starting = starting_dropped.clone();
                    let completed = completed_dropped.clone();
                    move || starting.load(Ordering::SeqCst) && completed.load(Ordering::SeqCst)
                }));
            })
            .join()
            .expect("DispatcherQueue broken-stderr STA thread panicked");
        }

        // Write completion marker to stdout (not stderr).
        let _ = writeln!(std::io::stdout(), "broken-stderr-ok");
    }

    // -----------------------------------------------------------------------
    // Lightweight supplementary structural guard: walks each runtime crate's
    // production module graph from `src/lib.rs` to catch raw stdout/stderr
    // print macros (`print!`, `println!`, `eprint!`, `eprintln!`) during
    // ordinary `cargo test`. This complements—rather than replaces—the
    // compiler-enforced `#![cfg_attr(not(test), deny(clippy::print_stderr,
    // clippy::print_stdout))]` lint on `dynwinrt`, `jswinrt_rs`, and
    // `dynwinrt-py`, and is intentionally not a full Rust parser.
    // -----------------------------------------------------------------------

    #[derive(Debug, PartialEq, Eq)]
    enum TokenKind {
        Ident(String),
        StringLit(String),
        Punct(char),
    }

    #[derive(Debug)]
    struct Token {
        kind: TokenKind,
        line: usize,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct ChildMod {
        name: String,
        explicit_path: Option<String>,
    }

    fn tokenize_rust(source: &str) -> Vec<Token> {
        let bytes = source.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        let mut line = 1usize;
        let mut tokens = Vec::new();

        while i < len {
            let b = bytes[i];
            if b == b'\n' {
                line += 1;
                i += 1;
                continue;
            }
            if b.is_ascii_whitespace() {
                i += 1;
                continue;
            }
            // Line comment
            if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            // Nested block comment
            if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                i += 2;
                let mut depth = 1usize;
                while i < len && depth > 0 {
                    if bytes[i] == b'\n' {
                        line += 1;
                        i += 1;
                    } else if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                        depth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                continue;
            }
            // Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
            if let Some((next_i, added_lines)) = try_skip_raw_string(bytes, i) {
                line += added_lines;
                i = next_i;
                continue;
            }
            // Regular / byte / c string literal: "...", b"...", c"..."
            let string_start = if b == b'"' {
                Some((i, true))
            } else if (b == b'b' || b == b'c') && i + 1 < len && bytes[i + 1] == b'"' {
                Some((i + 1, false))
            } else {
                None
            };
            if let Some((quote, record_plain)) = string_start {
                let start_line = line;
                let mut literal = String::new();
                i = quote + 1;
                while i < len {
                    match bytes[i] {
                        b'\\' => {
                            if i + 1 < len {
                                if bytes[i + 1] == b'\n' {
                                    line += 1;
                                } else if record_plain {
                                    literal.push(bytes[i + 1] as char);
                                }
                            }
                            i += 2;
                        }
                        b'"' => {
                            i += 1;
                            break;
                        }
                        b'\n' => {
                            line += 1;
                            if record_plain {
                                literal.push('\n');
                            }
                            i += 1;
                        }
                        byte => {
                            if record_plain && byte.is_ascii() {
                                literal.push(byte as char);
                            }
                            i += 1;
                        }
                    }
                }
                if record_plain {
                    tokens.push(Token {
                        kind: TokenKind::StringLit(literal),
                        line: start_line,
                    });
                }
                continue;
            }
            // Char or byte-char literal (distinguish from lifetimes like 'a / 'static)
            let char_quote = if b == b'\'' {
                Some(i)
            } else if b == b'b' && i + 1 < len && bytes[i + 1] == b'\'' {
                Some(i + 1)
            } else {
                None
            };
            if let Some(quote) = char_quote {
                if let Some(end) = try_skip_char_literal(bytes, quote) {
                    i = end;
                    continue;
                }
                // Lifetime token: skip `'` and any immediately following identifier.
                i = quote + 1;
                while i < len && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                continue;
            }
            // Raw identifier `r#ident`
            if b == b'r' && i + 2 < len && bytes[i + 1] == b'#' && is_ident_start(bytes[i + 2]) {
                let start = i + 2;
                i = start + 1;
                while i < len && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                tokens.push(Token {
                    kind: TokenKind::Ident(source[start..i].to_string()),
                    line,
                });
                continue;
            }
            // Identifier
            if is_ident_start(b) {
                let start = i;
                i += 1;
                while i < len && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                tokens.push(Token {
                    kind: TokenKind::Ident(source[start..i].to_string()),
                    line,
                });
                continue;
            }
            // Punctuation
            tokens.push(Token {
                kind: TokenKind::Punct(b as char),
                line,
            });
            i += 1;
        }
        tokens
    }

    fn try_skip_raw_string(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
        let len = bytes.len();
        let mut i = start;
        if bytes[i] == b'b' || bytes[i] == b'c' {
            i += 1;
            if i >= len {
                return None;
            }
        }
        if bytes[i] != b'r' {
            return None;
        }
        i += 1;
        let mut hashes = 0usize;
        while i < len && bytes[i] == b'#' {
            hashes += 1;
            i += 1;
        }
        if i >= len || bytes[i] != b'"' {
            return None;
        }
        i += 1;
        let mut added_lines = 0usize;
        while i < len {
            if bytes[i] == b'\n' {
                added_lines += 1;
                i += 1;
            } else if bytes[i] == b'"' {
                i += 1;
                let mut matched = 0usize;
                while matched < hashes && i < len && bytes[i] == b'#' {
                    matched += 1;
                    i += 1;
                }
                if matched == hashes {
                    return Some((i, added_lines));
                }
            } else {
                i += 1;
            }
        }
        Some((len, added_lines))
    }

    fn try_skip_char_literal(bytes: &[u8], quote: usize) -> Option<usize> {
        let len = bytes.len();
        let mut i = quote + 1;
        if i >= len {
            return None;
        }
        if bytes[i] == b'\\' {
            i += 1;
            if i >= len {
                return None;
            }
            while i < len && bytes[i] != b'\'' && bytes[i] != b'\n' {
                i += 1;
            }
            if i < len && bytes[i] == b'\'' {
                return Some(i + 1);
            }
            return None;
        }
        // Single UTF-8 scalar followed immediately by closing quote
        let rest = std::str::from_utf8(&bytes[i..]).ok()?;
        let ch = rest.chars().next()?;
        let next = i + ch.len_utf8();
        if next < len && bytes[next] == b'\'' {
            Some(next + 1)
        } else {
            None
        }
    }

    fn is_ident_start(b: u8) -> bool {
        b.is_ascii_alphabetic() || b == b'_'
    }

    fn is_ident_continue(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_'
    }

    /// Returns `Some(end_index)` if tokens starting at `i` are an outer
    /// `#[cfg(test)]` or `#[cfg(all(test, ...))]` attribute (never `any(test, ...)`
    /// or `not(test)`).
    fn match_cfg_test_attr(tokens: &[Token], i: usize) -> Option<usize> {
        if tokens.get(i)?.kind != TokenKind::Punct('#') {
            return None;
        }
        if tokens.get(i + 1)?.kind != TokenKind::Punct('[') {
            return None;
        }
        let close = find_matching(tokens, i + 1, '[', ']')?;
        let inner = &tokens[i + 2..close];
        if inner.len() < 4 {
            return None;
        }
        if inner[0].kind != TokenKind::Ident("cfg".into())
            || inner[1].kind != TokenKind::Punct('(')
            || inner[inner.len() - 1].kind != TokenKind::Punct(')')
        {
            return None;
        }
        let pred = &inner[2..inner.len() - 1];
        if is_test_only_cfg_predicate(pred) {
            Some(close + 1)
        } else {
            None
        }
    }

    fn is_test_only_cfg_predicate(pred: &[Token]) -> bool {
        if pred.len() == 1 && pred[0].kind == TokenKind::Ident("test".into()) {
            return true;
        }
        // Handle `all(..., test, ...)` by checking top-level comma-separated args.
        if pred.len() >= 4
            && pred[0].kind == TokenKind::Ident("all".into())
            && pred[1].kind == TokenKind::Punct('(')
            && pred[pred.len() - 1].kind == TokenKind::Punct(')')
        {
            let args = &pred[2..pred.len() - 1];
            let mut depth = 0usize;
            let mut start = 0usize;
            for (idx, tok) in args.iter().enumerate() {
                match tok.kind {
                    TokenKind::Punct('(') => depth += 1,
                    TokenKind::Punct(')') => depth = depth.saturating_sub(1),
                    TokenKind::Punct(',') if depth == 0 => {
                        if is_test_only_cfg_predicate(&args[start..idx]) {
                            return true;
                        }
                        start = idx + 1;
                    }
                    _ => {}
                }
            }
            if start < args.len() && is_test_only_cfg_predicate(&args[start..]) {
                return true;
            }
        }
        false
    }

    fn find_matching(tokens: &[Token], open_idx: usize, open: char, close: char) -> Option<usize> {
        let mut depth = 0usize;
        for (idx, tok) in tokens.iter().enumerate().skip(open_idx) {
            if tok.kind == TokenKind::Punct(open) {
                depth += 1;
            } else if tok.kind == TokenKind::Punct(close) {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
        }
        None
    }

    /// Parse `#[path = "..."]` attribute if present at `i`, returning
    /// `(next_index, path_string)`.
    fn match_path_attr(tokens: &[Token], i: usize) -> Option<(usize, String)> {
        if tokens.get(i)?.kind != TokenKind::Punct('#')
            || tokens.get(i + 1)?.kind != TokenKind::Punct('[')
        {
            return None;
        }
        let close = find_matching(tokens, i + 1, '[', ']')?;
        let inner = &tokens[i + 2..close];
        if inner.len() == 3
            && inner[0].kind == TokenKind::Ident("path".into())
            && inner[1].kind == TokenKind::Punct('=')
        {
            if let TokenKind::StringLit(path) = &inner[2].kind {
                return Some((close + 1, path.clone()));
            }
        }
        None
    }

    /// Skip the Rust item or statement following a `#[cfg(test)]` attribute.
    fn skip_cfg_test_item(tokens: &[Token], mut i: usize) -> usize {
        // Skip any additional outer attributes on the same item.
        while i + 1 < tokens.len()
            && tokens[i].kind == TokenKind::Punct('#')
            && tokens[i + 1].kind == TokenKind::Punct('[')
        {
            match find_matching(tokens, i + 1, '[', ']') {
                Some(close) => i = close + 1,
                None => return tokens.len(),
            }
        }

        let item_start = i;
        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        while i < tokens.len() {
            match &tokens[i].kind {
                TokenKind::Punct('(') => {
                    paren_depth += 1;
                    i += 1;
                }
                TokenKind::Punct(')') => {
                    paren_depth = paren_depth.saturating_sub(1);
                    i += 1;
                }
                TokenKind::Punct('[') => {
                    bracket_depth += 1;
                    i += 1;
                }
                TokenKind::Punct(']') => {
                    bracket_depth = bracket_depth.saturating_sub(1);
                    i += 1;
                }
                TokenKind::Punct('{') if paren_depth == 0 && bracket_depth == 0 => {
                    let next = match find_matching(tokens, i, '{', '}') {
                        Some(close) => close + 1,
                        None => return tokens.len(),
                    };
                    i = next;
                    // Handle `#[cfg(test)] if cond { ... } else { ... }`
                    if matches!(tokens.get(i), Some(Token { kind: TokenKind::Ident(s), .. }) if s == "else")
                    {
                        i += 1;
                        continue;
                    }
                    // Handle `let ... = ... { ... };` or trailing semicolon after macro/block
                    if item_start < tokens.len()
                        && matches!(
                            &tokens[item_start].kind,
                            TokenKind::Ident(s) if s == "let" || s == "const" || s == "static"
                        )
                        && matches!(
                            tokens.get(i),
                            Some(Token {
                                kind: TokenKind::Punct(';'),
                                ..
                            })
                        )
                    {
                        i += 1;
                    }
                    return i;
                }
                TokenKind::Punct(';') if paren_depth == 0 && bracket_depth == 0 => {
                    return i + 1;
                }
                _ => i += 1,
            }
        }
        tokens.len()
    }

    /// Returns `Some(end_index)` if tokens starting at `i` are an inner
    /// `#![cfg(test)]` or `#![cfg(all(test, ...))]` attribute.
    fn match_inner_cfg_test_attr(tokens: &[Token], i: usize) -> Option<usize> {
        if tokens.get(i)?.kind != TokenKind::Punct('#')
            || tokens.get(i + 1)?.kind != TokenKind::Punct('!')
            || tokens.get(i + 2)?.kind != TokenKind::Punct('[')
        {
            return None;
        }
        let close = find_matching(tokens, i + 2, '[', ']')?;
        let inner = &tokens[i + 3..close];
        if inner.len() < 4 {
            return None;
        }
        if inner[0].kind != TokenKind::Ident("cfg".into())
            || inner[1].kind != TokenKind::Punct('(')
            || inner[inner.len() - 1].kind != TokenKind::Punct(')')
        {
            return None;
        }
        let pred = &inner[2..inner.len() - 1];
        if is_test_only_cfg_predicate(pred) {
            Some(close + 1)
        } else {
            None
        }
    }

    fn scan_production_source(source: &str) -> (Vec<(usize, String)>, Vec<ChildMod>) {
        let tokens = tokenize_rust(source);
        let mut violations = Vec::new();
        let mut child_mods = Vec::new();
        let mut pending_path: Option<String> = None;
        let mut brace_depth = 0usize;
        let mut i = 0;

        while i < tokens.len() {
            if brace_depth == 0 && match_inner_cfg_test_attr(&tokens, i).is_some() {
                return (Vec::new(), Vec::new());
            }
            if let Some(after_attr) = match_cfg_test_attr(&tokens, i) {
                pending_path = None;
                i = skip_cfg_test_item(&tokens, after_attr);
                continue;
            }
            if let Some((after_attr, path)) = match_path_attr(&tokens, i) {
                if brace_depth == 0 {
                    pending_path = Some(path);
                }
                i = after_attr;
                continue;
            }
            // Keep pending_path across sibling outer attributes on the same item (e.g. `#[doc(hidden)]`).
            if tokens[i].kind == TokenKind::Punct('#')
                && tokens.get(i + 1).map(|t| &t.kind) == Some(&TokenKind::Punct('['))
            {
                if let Some(close) = find_matching(&tokens, i + 1, '[', ']') {
                    i = close + 1;
                    continue;
                }
            }

            match &tokens[i].kind {
                TokenKind::Punct('{') => {
                    pending_path = None;
                    brace_depth += 1;
                }
                TokenKind::Punct('}') => {
                    pending_path = None;
                    brace_depth = brace_depth.saturating_sub(1);
                }
                TokenKind::Punct(';') => {
                    pending_path = None;
                }
                TokenKind::Ident(ident) if ident == "mod" && brace_depth == 0 => {
                    if let (
                        Some(Token {
                            kind: TokenKind::Ident(name),
                            ..
                        }),
                        Some(Token {
                            kind: TokenKind::Punct(';'),
                            ..
                        }),
                    ) = (tokens.get(i + 1), tokens.get(i + 2))
                    {
                        child_mods.push(ChildMod {
                            name: name.clone(),
                            explicit_path: pending_path.take(),
                        });
                    } else {
                        pending_path = None;
                    }
                }
                TokenKind::Ident(ident) => {
                    if matches!(ident.as_str(), "eprintln" | "eprint" | "println" | "print")
                        && matches!(
                            tokens.get(i + 1),
                            Some(Token {
                                kind: TokenKind::Punct('!'),
                                ..
                            })
                        )
                    {
                        violations.push((tokens[i].line, format!("{ident}!")));
                    }
                    // Clear pending_path on non-visibility tokens that cannot precede `mod`.
                    if !matches!(
                        ident.as_str(),
                        "pub" | "crate" | "super" | "in" | "self" | "unsafe"
                    ) {
                        pending_path = None;
                    }
                }
                _ => {}
            }
            i += 1;
        }

        (violations, child_mods)
    }

    fn resolve_child_mod_file(parent_file: &Path, child: &ChildMod) -> Option<PathBuf> {
        let parent_dir = parent_file.parent()?;
        let file_stem = parent_file.file_stem()?.to_str()?;
        let is_dir_root = matches!(file_stem, "lib" | "main" | "mod");

        if let Some(explicit) = &child.explicit_path {
            let direct = parent_dir.join(explicit);
            if direct.is_file() {
                return Some(direct);
            }
            if !is_dir_root {
                let nested = parent_dir.join(file_stem).join(explicit);
                if nested.is_file() {
                    return Some(nested);
                }
            }
            return None;
        }

        let candidates = if is_dir_root {
            vec![
                parent_dir.join(format!("{}.rs", child.name)),
                parent_dir.join(&child.name).join("mod.rs"),
            ]
        } else {
            vec![
                parent_dir
                    .join(file_stem)
                    .join(format!("{}.rs", child.name)),
                parent_dir.join(file_stem).join(&child.name).join("mod.rs"),
            ]
        };
        candidates.into_iter().find(|p| p.is_file())
    }

    #[test]
    fn scanner_catches_raw_print_macros_and_ignores_tests_comments_and_strings() {
        let sample = r##"
            // eprintln!("ignored line comment");
            /* println!("ignored /* nested eprint!("x") */ block comment"); */
            const A: &str = "eprintln!(\"in string\")";
            const B: &str = r#"println!("in raw string")"#;
            #[path = "custom_mod.rs"]
            #[doc(hidden)]
            pub mod custom;
            fn prod<'a>(x: &'a str) {
                let c = '"';
                let _ = (x, c);
                eprintln!("bad1");
                std::println!("bad2");
                eprint!("bad3");
                print!("bad4");
            }
            #[cfg(test)]
            mod tests {
                fn helper() {
                    eprintln!("allowed in test");
                    println!("allowed in test");
                }
            }
            #[cfg(test)]
            #[path = "external_tests.rs"]
            mod external_tests;
            #[cfg(any(test, feature = "test-hooks"))]
            fn test_hook_is_also_production() {
                eprintln!("bad5");
            }
        "##;
        let (violations, child_mods) = scan_production_source(sample);
        let names: Vec<&str> = violations.iter().map(|(_, m)| m.as_str()).collect();
        assert_eq!(
            names,
            vec!["eprintln!", "println!", "eprint!", "print!", "eprintln!"]
        );
        assert_eq!(
            child_mods,
            vec![ChildMod {
                name: "custom".into(),
                explicit_path: Some("custom_mod.rs".into()),
            }]
        );

        let inner_cfg_test = r##"
            #![cfg(test)]
            fn helper() {
                eprintln!("allowed in inner cfg(test) module");
            }
        "##;
        let (inner_violations, inner_mods) = scan_production_source(inner_cfg_test);
        assert!(inner_violations.is_empty());
        assert!(inner_mods.is_empty());
    }

    #[test]
    fn runtime_production_code_has_no_raw_stdout_or_stderr_print_macros() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates dir")
            .parent()
            .expect("repo root");

        let entrypoints = [
            repo_root
                .join("crates")
                .join("dynwinrt")
                .join("src")
                .join("lib.rs"),
            repo_root
                .join("bindings")
                .join("js")
                .join("src")
                .join("lib.rs"),
            repo_root
                .join("bindings")
                .join("py")
                .join("src")
                .join("lib.rs"),
        ];

        let mut visited: HashSet<PathBuf> = HashSet::new();
        let mut queue: Vec<PathBuf> = entrypoints.into_iter().collect();
        let mut violations = Vec::new();

        while let Some(path) = queue.pop() {
            let canonical = fs::canonicalize(&path)
                .unwrap_or_else(|e| panic!("canonicalize {}: {e}", path.display()));
            if !visited.insert(canonical) {
                continue;
            }
            let source = fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            let (file_violations, child_mods) = scan_production_source(&source);
            for (line, mac) in file_violations {
                let rel = path.strip_prefix(repo_root).unwrap_or(&path);
                violations.push(format!("{}:{}: forbidden raw `{mac}`", rel.display(), line));
            }
            for child in child_mods {
                if let Some(child_path) = resolve_child_mod_file(&path, &child) {
                    queue.push(child_path);
                }
            }
        }

        // Sanity-check that the module walk actually traversed production files across all 3 crates.
        for must_visit in [
            repo_root.join("crates/dynwinrt/src/delegate.rs"),
            repo_root.join("crates/dynwinrt/src/dasync.rs"),
            repo_root.join("crates/dynwinrt/src/win32_io.rs"),
            repo_root.join("bindings/js/src/async_promise.rs"),
            repo_root.join("bindings/js/src/winrt_delegate.rs"),
            repo_root.join("bindings/js/src/win32_io.rs"),
            repo_root.join("bindings/py/src/runtime.rs"),
        ] {
            let canonical = fs::canonicalize(&must_visit).expect("canonicalize expected file");
            assert!(
                visited.contains(&canonical),
                "module graph walk missed expected production file: {}",
                must_visit.display()
            );
        }

        assert!(
            violations.is_empty(),
            "Found raw print macros in runtime production code (use dynwinrt::diagnostics::stderr_ln! instead):\n{}",
            violations.join("\n")
        );
    }
}
