// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{
    process::{Command, Stdio},
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use super::*;

#[test]
fn mf_constants_match_windows_sdk_metadata() {
    assert_eq!(
        MF_VERSION,
        windows::Win32::Media::MediaFoundation::MF_VERSION
    );
    assert_eq!(
        MFSTARTUP_FULL,
        windows::Win32::Media::MediaFoundation::MFSTARTUP_FULL
    );
}

#[test]
fn subsystem_types_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SubsystemKind>();
    assert_send_sync::<SubsystemContext>();
    assert_send_sync::<Arc<SubsystemContext>>();
}

#[test]
fn failed_table_initialization_is_not_cached_and_complete_tables_are_reused() {
    let cache = SuccessCache::new();
    let failed = cache.get_or_try_init(|| Err::<usize, _>(invalid_argument("missing export")));
    assert!(failed.is_err());
    assert!(cache.value.lock().unwrap().is_none());
    let complete = cache.get_or_try_init(|| Ok(42)).unwrap();
    let cached = cache
        .get_or_try_init(|| panic!("completed table rebuilt"))
        .unwrap();
    assert!(Arc::ptr_eq(&complete, &cached));
    assert_eq!(*cached, 42);
}

#[test]
fn incomplete_or_null_lifecycle_exports_never_publish_a_table() {
    unsafe extern "system" fn startup(_: u32, _: u32) -> HRESULT {
        panic!("startup must not run while resolving a table");
    }
    let mut names = Vec::new();
    let missing = MediaFoundationFunctions::resolve(&mut |name| {
        names.push(name.to_owned());
        if name == c"MFStartup" {
            Ok(startup as *const () as *mut c_void)
        } else {
            Err(invalid_argument("MFShutdown missing"))
        }
    });
    assert!(missing.is_err());
    assert_eq!(names, [c"MFStartup".to_owned(), c"MFShutdown".to_owned()]);
    assert!(WinsockFunctions::resolve(&mut |_| Ok(std::ptr::null_mut())).is_err());
    assert!(GdiPlusFunctions::resolve(&mut |_| Ok(std::ptr::null_mut())).is_err());
    assert!(MapiUtilityFunctions::resolve(&mut |_| Ok(std::ptr::null_mut())).is_err());
}

#[test]
fn concurrent_table_publication_keeps_one_complete_owner() {
    struct Table(Arc<AtomicUsize>);
    impl Drop for Table {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let cache = Arc::new(SuccessCache::new());
    let barrier = Arc::new(Barrier::new(8));
    let dropped = Arc::new(AtomicUsize::new(0));
    let threads = (0..8)
        .map(|_| {
            let cache = Arc::clone(&cache);
            let barrier = Arc::clone(&barrier);
            let dropped = Arc::clone(&dropped);
            std::thread::spawn(move || {
                cache
                    .get_or_try_init(|| {
                        barrier.wait();
                        Ok(Table(dropped))
                    })
                    .unwrap()
            })
        })
        .collect::<Vec<_>>();
    let tables = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect::<Vec<_>>();
    assert!(tables.iter().all(|table| Arc::ptr_eq(table, &tables[0])));
    assert_eq!(dropped.load(Ordering::SeqCst), 7);
    drop(tables);
    drop(cache);
    assert_eq!(dropped.load(Ordering::SeqCst), 8);
}

// ---------------------------------------------------------------------------
// Deterministic mock fixtures for isolated SubsystemRegistry tests
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
    Startup(u32, u32),
    Shutdown(usize),
    LastError,
}

struct MockState {
    kind: SubsystemKind,
    load_failed: bool,
    startup_status: i32,
    shutdown_status: i32,
    winsock_last_error: i32,
    version: u16,
    token: usize,
    events: Vec<Event>,
}

static MOCK_SERIAL: Mutex<()> = Mutex::new(());
static MOCKS: Mutex<Vec<MockState>> = Mutex::new(Vec::new());

struct MockFixture(SubsystemKind);

impl MockFixture {
    fn new(kind: SubsystemKind) -> Self {
        let mut mocks = MOCKS.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!mocks.iter().any(|state| state.kind == kind));
        mocks.push(MockState {
            kind,
            load_failed: false,
            startup_status: 0,
            shutdown_status: 0,
            winsock_last_error: WSANOTINITIALISED,
            version: WINSOCK_VERSION_2_2,
            token: 17,
            events: Vec::new(),
        });
        Self(kind)
    }

    fn update(&self, update: impl FnOnce(&mut MockState)) {
        let mut mocks = MOCKS.lock().unwrap_or_else(|e| e.into_inner());
        update(mocks.iter_mut().find(|state| state.kind == self.0).unwrap());
    }

    fn events(&self) -> Vec<Event> {
        let mocks = MOCKS.lock().unwrap_or_else(|e| e.into_inner());
        mocks
            .iter()
            .find(|state| state.kind == self.0)
            .unwrap()
            .events
            .clone()
    }
}

impl Drop for MockFixture {
    fn drop(&mut self) {
        MOCKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|state| state.kind != self.0);
    }
}

fn mock_available(kind: SubsystemKind) -> Result<()> {
    let mocks = MOCKS.lock().unwrap_or_else(|e| e.into_inner());
    let state = mocks.iter().find(|state| state.kind == kind).unwrap();
    if state.load_failed {
        Err(Error::WindowsError(windows_core::Error::new(
            HRESULT(0x8007007Eu32 as i32),
            "System DLL `mfplat.dll` could not be loaded from System32: fixture unavailable",
        )))
    } else {
        Ok(())
    }
}

fn mock_native(kind: SubsystemKind, action: impl FnOnce(&mut MockState) -> i32) -> i32 {
    let mut mocks = MOCKS.lock().unwrap_or_else(|e| e.into_inner());
    action(mocks.iter_mut().find(|state| state.kind == kind).unwrap())
}

unsafe extern "system" fn mock_winsock_startup(version: u16, data: *mut WSADATA) -> i32 {
    mock_native(SubsystemKind::Winsock, |state| {
        state.events.push(Event::Startup(u32::from(version), 0));
        if state.startup_status == 0 {
            unsafe {
                data.write(WSADATA::default());
                (*data).wVersion = state.version;
            }
        }
        state.startup_status
    })
}

unsafe extern "system" fn mock_winsock_cleanup() -> i32 {
    mock_native(SubsystemKind::Winsock, |state| {
        state.events.push(Event::Shutdown(0));
        state.shutdown_status
    })
}

unsafe extern "system" fn mock_winsock_last_error() -> i32 {
    mock_native(SubsystemKind::Winsock, |state| {
        state.events.push(Event::LastError);
        state.winsock_last_error
    })
}

unsafe extern "system" fn mock_gdi_startup(
    token: *mut usize,
    input: *const GdiplusStartupInput,
    _output: *mut GdiplusStartupOutput,
) -> Status {
    Status(mock_native(SubsystemKind::GdiPlus, |state| {
        state
            .events
            .push(Event::Startup(unsafe { (*input).GdiplusVersion }, 0));
        if state.startup_status == 0 {
            unsafe { token.write(state.token) };
        }
        state.startup_status
    }))
}

unsafe extern "system" fn mock_gdi_shutdown(token: usize) {
    mock_native(SubsystemKind::GdiPlus, |state| {
        state.events.push(Event::Shutdown(token));
        0
    });
}

unsafe extern "system" fn mock_media_startup(version: u32, flags: u32) -> HRESULT {
    HRESULT(mock_native(SubsystemKind::MediaFoundation, |state| {
        state.events.push(Event::Startup(version, flags));
        state.startup_status
    }))
}

unsafe extern "system" fn mock_media_shutdown() -> HRESULT {
    HRESULT(mock_native(SubsystemKind::MediaFoundation, |state| {
        state.events.push(Event::Shutdown(0));
        state.shutdown_status
    }))
}

unsafe extern "system" fn mock_mapi_init(flags: u32) -> i32 {
    mock_native(SubsystemKind::MapiUtilities, |state| {
        state.events.push(Event::Startup(flags, 0));
        state.startup_status
    })
}

unsafe extern "system" fn mock_mapi_deinit() {
    mock_native(SubsystemKind::MapiUtilities, |state| {
        state.events.push(Event::Shutdown(0));
        0
    });
}

fn mock_registry() -> Arc<SubsystemRegistry> {
    let mut registry = SubsystemRegistry::new();
    registry.loaders = TestLoaders {
        winsock: Some(Arc::new(|| {
            mock_available(SubsystemKind::Winsock)?;
            Ok(WinsockFunctions {
                startup: mock_winsock_startup,
                cleanup: mock_winsock_cleanup,
                last_error: mock_winsock_last_error,
            })
        })),
        gdiplus: Some(Arc::new(|| {
            mock_available(SubsystemKind::GdiPlus)?;
            Ok(GdiPlusFunctions {
                startup: mock_gdi_startup,
                shutdown: mock_gdi_shutdown,
            })
        })),
        media_foundation: Some(Arc::new(|| {
            mock_available(SubsystemKind::MediaFoundation)?;
            Ok(MediaFoundationFunctions {
                startup: mock_media_startup,
                shutdown: mock_media_shutdown,
            })
        })),
        mapi_utilities: Some(Arc::new(|| {
            mock_available(SubsystemKind::MapiUtilities)?;
            Ok(MapiUtilityFunctions {
                initialize: mock_mapi_init,
                deinitialize: mock_mapi_deinit,
            })
        })),
    };
    Arc::new(registry)
}

#[test]
fn unavailable_lifecycle_tables_publish_no_context_and_allow_retry() {
    let _serial = MOCK_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let registry = mock_registry();
    for kind in [
        SubsystemKind::Winsock,
        SubsystemKind::GdiPlus,
        SubsystemKind::MediaFoundation,
        SubsystemKind::MapiUtilities,
    ] {
        let fixture = MockFixture::new(kind);
        fixture.update(|state| state.load_failed = true);
        let error = SubsystemContext::initialize_in(Arc::clone(&registry), kind)
            .err()
            .unwrap();
        assert!(error.message().contains("unavailable"));
        assert_eq!(registry.lease_count(kind), 0);
        assert!(fixture.events().is_empty());

        fixture.update(|state| state.load_failed = false);
        let context = SubsystemContext::initialize_in(Arc::clone(&registry), kind).unwrap();
        assert_eq!(registry.lease_count(kind), 1);
        context.close().unwrap();
        assert_eq!(registry.lease_count(kind), 0);
        assert_eq!(fixture.events().len(), 2);
    }
}

#[test]
fn startup_failure_is_retryable_and_refcounts_balance_across_contexts() {
    let _serial = MOCK_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let registry = mock_registry();
    for kind in [
        SubsystemKind::Winsock,
        SubsystemKind::GdiPlus,
        SubsystemKind::MediaFoundation,
        SubsystemKind::MapiUtilities,
    ] {
        let fixture = MockFixture::new(kind);
        fixture.update(|state| {
            state.startup_status = if matches!(
                kind,
                SubsystemKind::MediaFoundation | SubsystemKind::MapiUtilities
            ) {
                0x8000_4005_u32 as i32
            } else {
                1
            };
        });
        assert!(SubsystemContext::initialize_in(Arc::clone(&registry), kind).is_err());
        assert_eq!(registry.lease_count(kind), 0);
        assert_eq!(fixture.events().len(), 1);

        fixture.update(|state| state.startup_status = 0);
        let first = SubsystemContext::initialize_in(Arc::clone(&registry), kind).unwrap();
        let second = SubsystemContext::initialize_in(Arc::clone(&registry), kind).unwrap();
        assert_eq!(registry.lease_count(kind), 2);
        first.close().unwrap();
        first.close().unwrap();
        assert_eq!(registry.lease_count(kind), 1);
        second.require(kind).unwrap();
        assert_eq!(fixture.events().len(), 2);
        drop(second);
        assert_eq!(registry.lease_count(kind), 0);
        assert_eq!(fixture.events().len(), 3);

        let restarted = SubsystemContext::initialize_in(Arc::clone(&registry), kind).unwrap();
        restarted.close().unwrap();
        assert_eq!(registry.lease_count(kind), 0);
        assert_eq!(fixture.events().len(), 5);
    }
}

#[test]
fn final_shutdown_failure_keeps_context_active_and_retryable() {
    let _serial = MOCK_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let registry = mock_registry();
    for kind in [SubsystemKind::Winsock, SubsystemKind::MediaFoundation] {
        let fixture = MockFixture::new(kind);
        let context = SubsystemContext::initialize_in(Arc::clone(&registry), kind).unwrap();
        fixture.update(|state| state.shutdown_status = 0x8000_4005_u32 as i32);
        let failed = context.close().is_err();
        let still_active = !context.closed() && registry.lease_count(kind) == 1;
        let usable = context.require(kind).is_ok();
        fixture.update(|state| state.shutdown_status = 0);
        context.close().unwrap();
        assert!(failed && still_active && usable);
        assert!(context.closed());
        assert_eq!(registry.lease_count(kind), 0);
        if kind == SubsystemKind::Winsock {
            assert!(fixture.events().contains(&Event::LastError));
        }
    }
}

#[test]
fn winsock_version_rollback_is_reported_and_retried_before_startup() {
    let _serial = MOCK_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let registry = mock_registry();
    let fixture = MockFixture::new(SubsystemKind::Winsock);
    fixture.update(|state| {
        state.version = 0x0101;
        state.shutdown_status = -1;
    });
    let failed = SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::Winsock)
        .err()
        .unwrap();
    assert!(failed.message().contains("rollback failed"));
    assert_eq!(registry.lease_count(SubsystemKind::Winsock), 0);
    assert!(registry.winsock.lock_state().inner.rollback_pending);

    let pending = SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::Winsock)
        .err()
        .unwrap();
    assert!(pending.message().contains("still pending"));
    assert_eq!(
        fixture.events(),
        [
            Event::Startup(0x0202, 0),
            Event::Shutdown(0),
            Event::LastError,
            Event::Shutdown(0),
            Event::LastError,
        ]
    );

    fixture.update(|state| {
        state.version = WINSOCK_VERSION_2_2;
        state.shutdown_status = 0;
    });
    let context =
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::Winsock).unwrap();
    assert!(!registry.winsock.lock_state().inner.rollback_pending);
    context.close().unwrap();
    assert_eq!(
        &fixture.events()[5..],
        [
            Event::Shutdown(0),
            Event::Startup(0x0202, 0),
            Event::Shutdown(0),
        ]
    );
}

#[test]
fn invalid_gdiplus_token_is_not_published_or_guessed_for_shutdown() {
    let _serial = MOCK_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let registry = mock_registry();
    let fixture = MockFixture::new(SubsystemKind::GdiPlus);
    fixture.update(|state| state.token = 0);
    let error = SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::GdiPlus)
        .err()
        .unwrap();
    assert!(error.message().contains("invalid token"));
    assert_eq!(registry.lease_count(SubsystemKind::GdiPlus), 0);
    assert_eq!(fixture.events(), [Event::Startup(1, 0)]);

    fixture.update(|state| state.token = 17);
    SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::GdiPlus)
        .unwrap()
        .close()
        .unwrap();
    assert_eq!(
        fixture.events(),
        [
            Event::Startup(1, 0),
            Event::Startup(1, 0),
            Event::Shutdown(17),
        ]
    );
}

#[test]
fn blocking_startup_in_one_subsystem_never_blocks_other_subsystems_or_queries() {
    // Proves per-subsystem SubsystemSlot serialization: while GdiPlus is parked
    // inside its OS startup syscall, lock-free queries on GdiPlus and full
    // startup/shutdown cycles on Winsock and Media Foundation complete without
    // blocking.
    static BLOCK_SERIAL: Mutex<()> = Mutex::new(());
    static ENTERED: Mutex<Option<mpsc::Sender<()>>> = Mutex::new(None);
    static RELEASE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
    static GDI_STARTS: AtomicUsize = AtomicUsize::new(0);
    static GDI_STOPS: AtomicUsize = AtomicUsize::new(0);
    static WS_STARTS: AtomicUsize = AtomicUsize::new(0);
    static WS_STOPS: AtomicUsize = AtomicUsize::new(0);
    static MF_STARTS: AtomicUsize = AtomicUsize::new(0);
    static MF_STOPS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn blocking_gdi_startup(
        token: *mut usize,
        _input: *const GdiplusStartupInput,
        _output: *mut GdiplusStartupOutput,
    ) -> Status {
        GDI_STARTS.fetch_add(1, Ordering::SeqCst);
        if let Some(tx) = ENTERED.lock().unwrap().take() {
            let _ = tx.send(());
        }
        if let Some(rx) = RELEASE.lock().unwrap().take() {
            rx.recv_timeout(Duration::from_secs(5))
                .expect("main thread unblocks GdiplusStartup");
        }
        unsafe { token.write(99) };
        GDIPLUS_OK
    }
    unsafe extern "system" fn blocking_gdi_shutdown(token: usize) {
        assert_eq!(token, 99);
        GDI_STOPS.fetch_add(1, Ordering::SeqCst);
    }
    unsafe extern "system" fn fast_ws_startup(version: u16, data: *mut WSADATA) -> i32 {
        WS_STARTS.fetch_add(1, Ordering::SeqCst);
        unsafe {
            data.write(WSADATA::default());
            (*data).wVersion = version;
        }
        0
    }
    unsafe extern "system" fn fast_ws_cleanup() -> i32 {
        WS_STOPS.fetch_add(1, Ordering::SeqCst);
        0
    }
    unsafe extern "system" fn fast_ws_last_error() -> i32 {
        0
    }
    unsafe extern "system" fn fast_mf_startup(_: u32, _: u32) -> HRESULT {
        MF_STARTS.fetch_add(1, Ordering::SeqCst);
        HRESULT(0)
    }
    unsafe extern "system" fn fast_mf_shutdown() -> HRESULT {
        MF_STOPS.fetch_add(1, Ordering::SeqCst);
        HRESULT(0)
    }

    let _serial = BLOCK_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    GDI_STARTS.store(0, Ordering::SeqCst);
    GDI_STOPS.store(0, Ordering::SeqCst);
    WS_STARTS.store(0, Ordering::SeqCst);
    WS_STOPS.store(0, Ordering::SeqCst);
    MF_STARTS.store(0, Ordering::SeqCst);
    MF_STOPS.store(0, Ordering::SeqCst);

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *ENTERED.lock().unwrap() = Some(entered_tx);
    *RELEASE.lock().unwrap() = Some(release_rx);

    let mut registry = SubsystemRegistry::new();
    registry.loaders = TestLoaders {
        winsock: Some(Arc::new(|| {
            Ok(WinsockFunctions {
                startup: fast_ws_startup,
                cleanup: fast_ws_cleanup,
                last_error: fast_ws_last_error,
            })
        })),
        gdiplus: Some(Arc::new(|| {
            Ok(GdiPlusFunctions {
                startup: blocking_gdi_startup,
                shutdown: blocking_gdi_shutdown,
            })
        })),
        media_foundation: Some(Arc::new(|| {
            Ok(MediaFoundationFunctions {
                startup: fast_mf_startup,
                shutdown: fast_mf_shutdown,
            })
        })),
        mapi_utilities: None,
    };
    let registry = Arc::new(registry);

    let reg_t1 = Arc::clone(&registry);
    let t1 = std::thread::spawn(move || {
        SubsystemContext::initialize_in(reg_t1, SubsystemKind::GdiPlus).unwrap()
    });
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("GdiPlus entered startup syscall");

    // Same-subsystem concurrent second initializer waits on GdiPlus slot without
    // invoking a second GdiplusStartup.
    let reg_t2 = Arc::clone(&registry);
    let (t2_started_tx, t2_started_rx) = mpsc::channel();
    let t2 = std::thread::spawn(move || {
        t2_started_tx.send(()).unwrap();
        SubsystemContext::initialize_in(reg_t2, SubsystemKind::GdiPlus).unwrap()
    });
    t2_started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    // Non-blocking status queries on GdiPlus while startup is still in flight.
    assert!(!registry.is_active(SubsystemKind::GdiPlus));
    assert_eq!(registry.lease_count(SubsystemKind::GdiPlus), 0);

    // Independent subsystems complete full startup -> require -> close cycles
    // while GdiPlus is still blocked inside GdiplusStartup.
    let ws =
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::Winsock).unwrap();
    ws.require(SubsystemKind::Winsock).unwrap();
    assert!(registry.is_active(SubsystemKind::Winsock));
    ws.close().unwrap();
    assert!(!registry.is_active(SubsystemKind::Winsock));

    let mf = SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::MediaFoundation)
        .unwrap();
    mf.require(SubsystemKind::MediaFoundation).unwrap();
    mf.close().unwrap();

    // Unblock GdiplusStartup and verify both waiters share the single activation.
    release_tx.send(()).unwrap();
    let gdi1 = t1.join().unwrap();
    let gdi2 = t2.join().unwrap();
    assert_eq!(GDI_STARTS.load(Ordering::SeqCst), 1);
    assert_eq!(registry.lease_count(SubsystemKind::GdiPlus), 2);
    gdi1.close().unwrap();
    assert_eq!(GDI_STOPS.load(Ordering::SeqCst), 0);
    assert_eq!(registry.lease_count(SubsystemKind::GdiPlus), 1);
    gdi2.close().unwrap();
    assert_eq!(GDI_STOPS.load(Ordering::SeqCst), 1);
    assert_eq!(registry.lease_count(SubsystemKind::GdiPlus), 0);
    assert_eq!(WS_STARTS.load(Ordering::SeqCst), 1);
    assert_eq!(WS_STOPS.load(Ordering::SeqCst), 1);
    assert_eq!(MF_STARTS.load(Ordering::SeqCst), 1);
    assert_eq!(MF_STOPS.load(Ordering::SeqCst), 1);
}

#[test]
fn same_thread_reentrant_transition_fails_closed_instead_of_deadlocking() {
    static REENTRANT_SERIAL: Mutex<()> = Mutex::new(());
    static ACTIVE_REG: Mutex<Option<Arc<SubsystemRegistry>>> = Mutex::new(None);
    static REENTRANT_FAILED: AtomicBool = AtomicBool::new(false);
    static CROSS_SUBSYSTEM_OK: AtomicBool = AtomicBool::new(false);

    unsafe extern "system" fn reentrant_gdi_startup(
        token: *mut usize,
        _input: *const GdiplusStartupInput,
        _output: *mut GdiplusStartupOutput,
    ) -> Status {
        let reg = ACTIVE_REG.lock().unwrap().as_ref().cloned().unwrap();
        let err = SubsystemContext::initialize_in(Arc::clone(&reg), SubsystemKind::GdiPlus)
            .err()
            .expect("reentrant same-subsystem init must fail closed");
        if err.message().contains("Reentrant gdiplus") {
            REENTRANT_FAILED.store(true, Ordering::SeqCst);
        }
        // Initializing an independent subsystem from the same thread succeeds.
        if let Ok(ws) = SubsystemContext::initialize_in(reg, SubsystemKind::Winsock) {
            if ws.close().is_ok() {
                CROSS_SUBSYSTEM_OK.store(true, Ordering::SeqCst);
            }
        }
        unsafe { token.write(55) };
        GDIPLUS_OK
    }
    unsafe extern "system" fn noop_gdi_shutdown(_: usize) {}
    unsafe extern "system" fn ok_ws_startup(version: u16, data: *mut WSADATA) -> i32 {
        unsafe {
            data.write(WSADATA::default());
            (*data).wVersion = version;
        }
        0
    }
    unsafe extern "system" fn ok_ws_cleanup() -> i32 {
        0
    }
    unsafe extern "system" fn ok_ws_last_error() -> i32 {
        0
    }

    let _serial = REENTRANT_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    REENTRANT_FAILED.store(false, Ordering::SeqCst);
    CROSS_SUBSYSTEM_OK.store(false, Ordering::SeqCst);

    let mut registry = SubsystemRegistry::new();
    registry.loaders = TestLoaders {
        winsock: Some(Arc::new(|| {
            Ok(WinsockFunctions {
                startup: ok_ws_startup,
                cleanup: ok_ws_cleanup,
                last_error: ok_ws_last_error,
            })
        })),
        gdiplus: Some(Arc::new(|| {
            Ok(GdiPlusFunctions {
                startup: reentrant_gdi_startup,
                shutdown: noop_gdi_shutdown,
            })
        })),
        media_foundation: None,
        mapi_utilities: None,
    };
    let registry = Arc::new(registry);
    *ACTIVE_REG.lock().unwrap() = Some(Arc::clone(&registry));

    let ctx =
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::GdiPlus).unwrap();
    *ACTIVE_REG.lock().unwrap() = None;
    assert!(REENTRANT_FAILED.load(Ordering::SeqCst));
    assert!(CROSS_SUBSYSTEM_OK.load(Ordering::SeqCst));
    ctx.close().unwrap();
}

#[test]
fn media_foundation_is_explicitly_isolated_from_other_subsystems() {
    let _serial = MOCK_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mf_loads = Arc::new(AtomicUsize::new(0));
    let mf_loads_clone = Arc::clone(&mf_loads);

    let _ws_fixture = MockFixture::new(SubsystemKind::Winsock);
    let _gdi_fixture = MockFixture::new(SubsystemKind::GdiPlus);

    let mut registry = SubsystemRegistry::new();
    registry.loaders = TestLoaders {
        winsock: Some(Arc::new(|| {
            Ok(WinsockFunctions {
                startup: mock_winsock_startup,
                cleanup: mock_winsock_cleanup,
                last_error: mock_winsock_last_error,
            })
        })),
        gdiplus: Some(Arc::new(|| {
            Ok(GdiPlusFunctions {
                startup: mock_gdi_startup,
                shutdown: mock_gdi_shutdown,
            })
        })),
        media_foundation: Some(Arc::new(move || {
            mf_loads_clone.fetch_add(1, Ordering::SeqCst);
            Err(Error::WindowsError(windows_core::Error::new(
                HRESULT(0x8007007Eu32 as i32),
                "System DLL `mfplat.dll` could not be loaded from System32: missing",
            )))
        })),
        mapi_utilities: None,
    };
    let registry = Arc::new(registry);

    // Winsock & GDI+ never trigger Media Foundation loading or activation.
    let ws =
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::Winsock).unwrap();
    let gdi =
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::GdiPlus).unwrap();
    assert_eq!(mf_loads.load(Ordering::SeqCst), 0);
    assert!(!registry.is_active(SubsystemKind::MediaFoundation));
    assert!(ws.require(SubsystemKind::MediaFoundation).is_err());
    ws.close().unwrap();
    gdi.close().unwrap();
    assert_eq!(mf_loads.load(Ordering::SeqCst), 0);

    // Explicit Media Foundation initialization surfaces actionable 0x8007007E diagnostic.
    let err =
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::MediaFoundation)
            .err()
            .unwrap();
    assert!(
        err.message()
            .starts_with("0x8007007E: System DLL `mfplat.dll`")
    );
    assert_eq!(mf_loads.load(Ordering::SeqCst), 1);
    assert!(!registry.is_active(SubsystemKind::MediaFoundation));
}

#[test]
fn call_guard_blocks_concurrent_close_and_rejects_mismatch_or_closed() {
    let _serial = MOCK_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let registry = mock_registry();
    let _ws = MockFixture::new(SubsystemKind::Winsock);

    let context = Arc::new(
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::Winsock).unwrap(),
    );
    let mismatch = context.require(SubsystemKind::GdiPlus).unwrap_err();
    assert!(mismatch.message().contains("received winsock"));

    let guard = context.call_guard(SubsystemKind::Winsock).unwrap();
    let closing = Arc::clone(&context);
    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        let result = closing.close();
        finished_tx.send(result).unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let wait_deadline = Instant::now() + Duration::from_secs(5);
    while context.state.lock().unwrap().closing_thread.is_none() {
        assert!(
            Instant::now() < wait_deadline,
            "concurrent close did not enter closing state"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(matches!(
        finished_rx.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    // Even while another thread is waiting to close, same-thread queries never
    // deadlock and same-thread self-close fails closed immediately.
    assert!(!context.closed());
    context.require(SubsystemKind::Winsock).unwrap();
    let self_close_err = context.close().unwrap_err();
    assert!(self_close_err.message().contains("active lease"));
    drop(guard);
    finished_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    thread.join().unwrap();

    assert!(context.closed());
    assert!(
        context
            .call_guard(SubsystemKind::Winsock)
            .err()
            .unwrap()
            .message()
            .contains("closed")
    );
    for invalid in ["", "winsock2", "mapi", "gdiplusSuffix", "ole"] {
        assert!(SubsystemKind::parse(invalid).is_err());
    }
}

#[test]
fn same_thread_queries_and_self_close_do_not_deadlock_while_lease_is_held() {
    let _serial = MOCK_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let registry = mock_registry();
    let _ws = MockFixture::new(SubsystemKind::Winsock);

    let context =
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::Winsock).unwrap();
    let outer = context.call_guard(SubsystemKind::Winsock).unwrap();
    assert!(!context.closed());
    context.require(SubsystemKind::Winsock).unwrap();

    let inner = context.call_guard(SubsystemKind::Winsock).unwrap();
    assert_eq!(context.state.lock().unwrap().active_leases, 2);
    let err = context.close().unwrap_err();
    assert!(err.message().contains("active lease"));
    assert!(!context.closed());
    drop(inner);

    // Still holding `outer`: self-close still fails closed, queries still succeed.
    assert_eq!(context.state.lock().unwrap().active_leases, 1);
    assert!(context.close().is_err());
    assert!(!context.closed());
    context.require(SubsystemKind::Winsock).unwrap();
    drop(outer);

    assert_eq!(context.state.lock().unwrap().active_leases, 0);
    context.close().unwrap();
    assert!(context.closed());
    assert_eq!(registry.lease_count(SubsystemKind::Winsock), 0);
}

#[test]
fn failed_final_retention_cleanup_releases_lease_and_retries_on_next_context() {
    let _serial = MOCK_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let registry = mock_registry();
    let fixture = MockFixture::new(SubsystemKind::Winsock);

    let first =
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::Winsock).unwrap();
    let retention =
        SubsystemRetention::acquire_active_in(Arc::clone(&registry), SubsystemKind::Winsock)
            .unwrap();
    assert_eq!(registry.lease_count(SubsystemKind::Winsock), 2);

    // Explicit context close drops to 1 (still retained by the open socket).
    first.close().unwrap();
    assert_eq!(registry.lease_count(SubsystemKind::Winsock), 1);
    assert_eq!(fixture.events(), [Event::Startup(0x0202, 0)]);

    // Simulate retryable WSACleanup failure (WSAEINPROGRESS = 10036) when the
    // last socket retention drops.
    fixture.update(|state| {
        state.shutdown_status = -1;
        state.winsock_last_error = 10036;
    });
    drop(retention);

    // No phantom lease remains; pending_teardown records that OS Winsock is still live.
    assert_eq!(registry.lease_count(SubsystemKind::Winsock), 0);
    assert!(!registry.is_active(SubsystemKind::Winsock));
    assert!(registry.winsock.lock_state().inner.pending_teardown);
    assert!(
        SubsystemRetention::acquire_active_in(Arc::clone(&registry), SubsystemKind::Winsock)
            .is_err()
    );
    assert_eq!(
        fixture.events(),
        [
            Event::Startup(0x0202, 0),
            Event::Shutdown(0),
            Event::LastError,
        ]
    );

    // Subsequent context initialization reuses the already-initialized OS subsystem
    // without calling WSAStartup a second time, and its close retries WSACleanup cleanly.
    fixture.update(|state| state.shutdown_status = 0);
    let second =
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::Winsock).unwrap();
    assert_eq!(registry.lease_count(SubsystemKind::Winsock), 1);
    assert!(!registry.winsock.lock_state().inner.pending_teardown);
    assert_eq!(
        fixture.events(),
        [
            Event::Startup(0x0202, 0),
            Event::Shutdown(0),
            Event::LastError,
        ]
    );

    second.close().unwrap();
    assert_eq!(registry.lease_count(SubsystemKind::Winsock), 0);
    assert!(!registry.is_active(SubsystemKind::Winsock));
    assert!(!registry.winsock.lock_state().inner.pending_teardown);
    assert_eq!(
        fixture.events(),
        [
            Event::Startup(0x0202, 0),
            Event::Shutdown(0),
            Event::LastError,
            Event::Shutdown(0),
        ]
    );

    // After clean teardown, the next initialization performs a fresh WSAStartup/WSACleanup cycle.
    let third =
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::Winsock).unwrap();
    third.close().unwrap();
    assert_eq!(
        &fixture.events()[4..],
        [Event::Startup(0x0202, 0), Event::Shutdown(0)]
    );

    // Dropping a SubsystemContext directly on retryable WSACleanup failure (WSAEINPROGRESS)
    // also avoids a phantom lease and reuses the live OS startup.
    let fourth =
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::Winsock).unwrap();
    fixture.update(|state| {
        state.shutdown_status = -1;
        state.winsock_last_error = 10036;
    });
    drop(fourth);
    assert_eq!(registry.lease_count(SubsystemKind::Winsock), 0);
    assert!(registry.winsock.lock_state().inner.pending_teardown);
    fixture.update(|state| state.shutdown_status = 0);
    let fifth =
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::Winsock).unwrap();
    fifth.close().unwrap();
    assert_eq!(registry.lease_count(SubsystemKind::Winsock), 0);
    assert!(!registry.winsock.lock_state().inner.pending_teardown);

    // When WSACleanup fails with WSANOTINITIALISED (10093), Winsock has no live
    // OS startup left; pending_teardown must stay false so the next initialize()
    // performs a fresh WSAStartup instead of adopting a nonexistent startup.
    let sixth =
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::Winsock).unwrap();
    let retention_not_init =
        SubsystemRetention::acquire_active_in(Arc::clone(&registry), SubsystemKind::Winsock)
            .unwrap();
    sixth.close().unwrap();
    fixture.update(|state| {
        state.shutdown_status = -1;
        state.winsock_last_error = WSANOTINITIALISED;
    });
    drop(retention_not_init);
    assert_eq!(registry.lease_count(SubsystemKind::Winsock), 0);
    assert!(!registry.is_active(SubsystemKind::Winsock));
    assert!(!registry.winsock.lock_state().inner.pending_teardown);

    let events_before_fresh = fixture.events().len();
    fixture.update(|state| state.shutdown_status = 0);
    let seventh =
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::Winsock).unwrap();
    assert_eq!(
        &fixture.events()[events_before_fresh..],
        [Event::Startup(0x0202, 0)]
    );
    seventh.close().unwrap();
    assert_eq!(
        &fixture.events()[events_before_fresh..],
        [Event::Startup(0x0202, 0), Event::Shutdown(0)]
    );
}

#[test]
fn synchronous_reentrant_close_during_shutdown_fails_closed_instead_of_deadlocking() {
    static REENTRANT_CLOSE_SERIAL: Mutex<()> = Mutex::new(());
    static CLOSING_CTX: Mutex<Option<Arc<SubsystemContext>>> = Mutex::new(None);
    static REENTRANT_CLOSE_REJECTED: AtomicBool = AtomicBool::new(false);

    unsafe extern "system" fn ok_gdi_startup(
        token: *mut usize,
        _input: *const GdiplusStartupInput,
        _output: *mut GdiplusStartupOutput,
    ) -> Status {
        unsafe { token.write(77) };
        GDIPLUS_OK
    }
    unsafe extern "system" fn reentrant_gdi_shutdown(_token: usize) {
        let ctx = CLOSING_CTX.lock().unwrap().as_ref().cloned().unwrap();
        let err = ctx
            .close()
            .expect_err("reentrant same-thread close during shutdown must fail closed");
        if err.message().contains("Reentrant close") {
            REENTRANT_CLOSE_REJECTED.store(true, Ordering::SeqCst);
        }
    }

    let _serial = REENTRANT_CLOSE_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    REENTRANT_CLOSE_REJECTED.store(false, Ordering::SeqCst);

    let mut registry = SubsystemRegistry::new();
    registry.loaders = TestLoaders {
        winsock: None,
        gdiplus: Some(Arc::new(|| {
            Ok(GdiPlusFunctions {
                startup: ok_gdi_startup,
                shutdown: reentrant_gdi_shutdown,
            })
        })),
        media_foundation: None,
        mapi_utilities: None,
    };
    let registry = Arc::new(registry);
    let ctx = Arc::new(
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::GdiPlus).unwrap(),
    );
    *CLOSING_CTX.lock().unwrap() = Some(Arc::clone(&ctx));
    let result = ctx.close();
    *CLOSING_CTX.lock().unwrap() = None;

    result.unwrap();
    assert!(REENTRANT_CLOSE_REJECTED.load(Ordering::SeqCst));
    assert!(ctx.closed());
    assert_eq!(registry.lease_count(SubsystemKind::GdiPlus), 0);
}

#[test]
fn mapi_utility_exports_resolve_for_the_process_architecture() {
    assert!(!MAPI_INIT_EXPORT.to_bytes().is_empty());
    assert!(!MAPI_DEINIT_EXPORT.to_bytes().is_empty());
    system_mapi().expect("resolve the exact system MAPI utility exports");
}

#[test]
fn installed_native_lifecycle_tables_initialize_and_reinitialize() {
    const CHILD: &str = "DYNWINRT_CORE_SUBSYSTEM_TEST_CHILD";
    let name =
        "win32::subsystem::tests::installed_native_lifecycle_tables_initialize_and_reinitialize";
    if std::env::var(CHILD).as_deref() != Ok(name) {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg(name)
            .args(["--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD, name)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start isolated native subsystem test");
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(status) = child.try_wait().expect("check subsystem test process") {
                assert!(status.success(), "{name}: child failed with {status}");
                return;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{name}: native subsystem lifecycle exceeded 60 seconds");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    for kind in [
        SubsystemKind::Winsock,
        SubsystemKind::GdiPlus,
        SubsystemKind::MediaFoundation,
    ] {
        let first = match initialize(kind.name()) {
            Ok(context) => context,
            Err(error)
                if kind != SubsystemKind::Winsock
                    && (error.message().starts_with("0x8007007E:")
                        || error.message().starts_with("0x8007007F:")) =>
            {
                assert_eq!(lease_count(kind), 0);
                continue;
            }
            Err(error) => panic!("{} initialization failed: {}", kind.name(), error.message()),
        };
        let second = initialize(kind.name()).unwrap();
        assert_eq!(lease_count(kind), 2);
        first.close().unwrap();
        assert_eq!(lease_count(kind), 1);
        require(&second, kind.name()).unwrap();
        second.close().unwrap();
        assert_eq!(lease_count(kind), 0);
        initialize(kind.name()).unwrap().close().unwrap();
        assert_eq!(lease_count(kind), 0);
    }
}

#[test]
fn subsystem_retention_rejects_uninitialized_and_defers_wsacleanup_until_release() {
    let _serial = MOCK_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let fixture = MockFixture::new(SubsystemKind::Winsock);
    let registry = mock_registry();

    // Retaining Winsock before initialization fails closed without calling WSAStartup.
    assert!(
        SubsystemRetention::acquire_active_in(Arc::clone(&registry), SubsystemKind::Winsock)
            .is_err()
    );
    assert!(fixture.events().is_empty());
    assert_eq!(registry.lease_count(SubsystemKind::Winsock), 0);

    let context =
        SubsystemContext::initialize_in(Arc::clone(&registry), SubsystemKind::Winsock).unwrap();
    assert_eq!(
        fixture.events(),
        vec![Event::Startup(u32::from(WINSOCK_VERSION_2_2), 0)]
    );
    assert_eq!(registry.lease_count(SubsystemKind::Winsock), 1);

    let retention =
        SubsystemRetention::acquire_active_in(Arc::clone(&registry), SubsystemKind::Winsock)
            .unwrap();
    assert_eq!(
        fixture.events(),
        vec![Event::Startup(u32::from(WINSOCK_VERSION_2_2), 0)]
    );
    assert_eq!(registry.lease_count(SubsystemKind::Winsock), 2);

    // Closing the user context while a socket retention is live must NOT run WSACleanup.
    context.close().unwrap();
    assert!(context.closed());
    assert_eq!(
        fixture.events(),
        vec![Event::Startup(u32::from(WINSOCK_VERSION_2_2), 0)]
    );
    assert!(registry.is_active(SubsystemKind::Winsock));
    assert_eq!(registry.lease_count(SubsystemKind::Winsock), 1);

    // Dropping the last retention runs WSACleanup exactly once.
    drop(retention);
    assert_eq!(
        fixture.events(),
        vec![
            Event::Startup(u32::from(WINSOCK_VERSION_2_2), 0),
            Event::Shutdown(0),
        ]
    );
    assert!(!registry.is_active(SubsystemKind::Winsock));
    assert_eq!(registry.lease_count(SubsystemKind::Winsock), 0);
}
