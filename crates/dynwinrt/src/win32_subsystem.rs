// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Language-neutral lifecycle management for optional flat Win32 subsystems.
//!
//! Optional subsystem DLLs (`ws2_32.dll`, `gdiplus.dll`, `mfplat.dll`,
//! `mapi32.dll`) are loaded lazily from System32 via [`SystemModule`] only when
//! explicitly initialized—never via static PE imports or wrapper import time.
//!
//! Each subsystem owns an independent [`SubsystemSlot`] so blocking OS startup
//! or shutdown syscalls (`WSAStartup`, `GdiplusStartup`, `MFStartup`,
//! `ScInitMapiUtil`) never block unrelated subsystems or lock-free state
//! queries.

use std::{
    ffi::{CStr, c_void},
    marker::PhantomData,
    mem::MaybeUninit,
    sync::{
        Arc, Condvar, LazyLock, Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
    },
    thread::ThreadId,
};

use windows::Win32::{
    Graphics::GdiPlus::{GdiplusStartupInput, GdiplusStartupOutput, Ok as GDIPLUS_OK, Status},
    Networking::WinSock::WSADATA,
};
use windows_core::HRESULT;

use super::{invalid_argument, module::SystemModule};
use crate::result::{Error, Result};

const E_FAIL: HRESULT = HRESULT(0x80004005u32 as i32);
const WINSOCK_VERSION_2_2: u16 = 0x0202;
const WSANOTINITIALISED: i32 = 10093;
const MF_SDK_VERSION: u32 = 0x0002;
const MF_API_VERSION: u32 = 0x0070;
const MF_VERSION: u32 = (MF_SDK_VERSION << 16) | MF_API_VERSION;
const MFSTARTUP_FULL: u32 = 0;

#[cfg(target_arch = "x86")]
const MAPI_INIT_EXPORT: &CStr = c"ScInitMapiUtil@4";
#[cfg(target_arch = "x86")]
const MAPI_DEINIT_EXPORT: &CStr = c"DeinitMapiUtil@0";
#[cfg(not(target_arch = "x86"))]
const MAPI_INIT_EXPORT: &CStr = c"ScInitMapiUtil";
#[cfg(not(target_arch = "x86"))]
const MAPI_DEINIT_EXPORT: &CStr = c"DeinitMapiUtil";

fn subsystem_failure(code: HRESULT, message: impl Into<String>) -> Error {
    Error::WindowsError(windows_core::Error::new(code, message.into()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubsystemKind {
    Winsock,
    GdiPlus,
    MediaFoundation,
    MapiUtilities,
}

impl SubsystemKind {
    pub fn parse(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "winsock" => Ok(Self::Winsock),
            "gdiplus" | "gdi+" => Ok(Self::GdiPlus),
            "mediafoundation" | "media_foundation" => Ok(Self::MediaFoundation),
            "mapiutilities" | "mapi_utilities" => Ok(Self::MapiUtilities),
            _ => Err(invalid_argument(&format!(
                "Unknown flat Win32 subsystem `{value}`"
            ))),
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Winsock => "winsock",
            Self::GdiPlus => "gdiplus",
            Self::MediaFoundation => "mediaFoundation",
            Self::MapiUtilities => "mapiUtilities",
        }
    }
}

struct SuccessCache<T> {
    value: Mutex<Option<Arc<T>>>,
}

impl<T> SuccessCache<T> {
    const fn new() -> Self {
        Self {
            value: Mutex::new(None),
        }
    }

    fn get_or_try_init(&self, initialize: impl FnOnce() -> Result<T>) -> Result<Arc<T>> {
        if let Some(value) = self
            .value
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .cloned()
        {
            return Ok(value);
        }
        let complete = Arc::new(initialize()?);
        let published = {
            let mut value = self.value.lock().unwrap_or_else(|error| error.into_inner());
            Arc::clone(value.get_or_insert_with(|| Arc::clone(&complete)))
        };
        Ok(published)
    }
}

struct LoadedApi<F> {
    functions: F,
    _module: Arc<SystemModule>,
}

fn load_api<F>(
    dll: &str,
    resolve: impl FnOnce(&mut dyn FnMut(&CStr) -> Result<*mut c_void>) -> Result<F>,
) -> Result<LoadedApi<F>> {
    // Fixed system DLLs are resolved lazily and every lifecycle export is
    // validated before any startup function can execute.
    let module = unsafe { SystemModule::cached(dll) }?;
    let functions = resolve(&mut |name| module.export(name))?;
    Ok(LoadedApi {
        functions,
        _module: module,
    })
}

fn resolve_exports<const N: usize>(
    names: [&CStr; N],
    resolve: &mut dyn FnMut(&CStr) -> Result<*mut c_void>,
) -> Result<[*mut c_void; N]> {
    let mut addresses = [std::ptr::null_mut(); N];
    for (index, name) in names.into_iter().enumerate() {
        let address = resolve(name)?;
        if address.is_null() {
            return Err(subsystem_failure(
                E_FAIL,
                format!(
                    "Lifecycle export `{}` has a null address",
                    name.to_string_lossy()
                ),
            ));
        }
        addresses[index] = address;
    }
    Ok(addresses)
}

#[derive(Clone, Copy)]
struct WinsockFunctions {
    startup: unsafe extern "system" fn(u16, *mut WSADATA) -> i32,
    cleanup: unsafe extern "system" fn() -> i32,
    last_error: unsafe extern "system" fn() -> i32,
}

impl WinsockFunctions {
    fn resolve(resolver: &mut dyn FnMut(&CStr) -> Result<*mut c_void>) -> Result<Self> {
        let [startup, cleanup, last_error] =
            resolve_exports([c"WSAStartup", c"WSACleanup", c"WSAGetLastError"], resolver)?;
        // Exact WINAPI signatures from winsock2.h.
        Ok(Self {
            startup: unsafe {
                std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "system" fn(u16, *mut WSADATA) -> i32,
                >(startup)
            },
            cleanup: unsafe {
                std::mem::transmute::<*mut c_void, unsafe extern "system" fn() -> i32>(cleanup)
            },
            last_error: unsafe {
                std::mem::transmute::<*mut c_void, unsafe extern "system" fn() -> i32>(last_error)
            },
        })
    }
}

#[derive(Clone, Copy)]
struct GdiPlusFunctions {
    startup: unsafe extern "system" fn(
        *mut usize,
        *const GdiplusStartupInput,
        *mut GdiplusStartupOutput,
    ) -> Status,
    shutdown: unsafe extern "system" fn(usize),
}

impl GdiPlusFunctions {
    fn resolve(resolver: &mut dyn FnMut(&CStr) -> Result<*mut c_void>) -> Result<Self> {
        let [startup, shutdown] =
            resolve_exports([c"GdiplusStartup", c"GdiplusShutdown"], resolver)?;
        Ok(Self {
            startup: unsafe {
                std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "system" fn(
                        *mut usize,
                        *const GdiplusStartupInput,
                        *mut GdiplusStartupOutput,
                    ) -> Status,
                >(startup)
            },
            shutdown: unsafe {
                std::mem::transmute::<*mut c_void, unsafe extern "system" fn(usize)>(shutdown)
            },
        })
    }
}

#[derive(Clone, Copy)]
struct MediaFoundationFunctions {
    startup: unsafe extern "system" fn(u32, u32) -> HRESULT,
    shutdown: unsafe extern "system" fn() -> HRESULT,
}

impl MediaFoundationFunctions {
    fn resolve(resolver: &mut dyn FnMut(&CStr) -> Result<*mut c_void>) -> Result<Self> {
        let [startup, shutdown] = resolve_exports([c"MFStartup", c"MFShutdown"], resolver)?;
        Ok(Self {
            startup: unsafe {
                std::mem::transmute::<*mut c_void, unsafe extern "system" fn(u32, u32) -> HRESULT>(
                    startup,
                )
            },
            shutdown: unsafe {
                std::mem::transmute::<*mut c_void, unsafe extern "system" fn() -> HRESULT>(shutdown)
            },
        })
    }
}

#[derive(Clone, Copy)]
struct MapiUtilityFunctions {
    initialize: unsafe extern "system" fn(u32) -> i32,
    deinitialize: unsafe extern "system" fn(),
}

impl MapiUtilityFunctions {
    fn resolve(resolver: &mut dyn FnMut(&CStr) -> Result<*mut c_void>) -> Result<Self> {
        let [initialize, deinitialize] =
            resolve_exports([MAPI_INIT_EXPORT, MAPI_DEINIT_EXPORT], resolver)?;
        Ok(Self {
            initialize: unsafe {
                std::mem::transmute::<*mut c_void, unsafe extern "system" fn(u32) -> i32>(
                    initialize,
                )
            },
            deinitialize: unsafe {
                std::mem::transmute::<*mut c_void, unsafe extern "system" fn()>(deinitialize)
            },
        })
    }
}

fn system_winsock() -> Result<Arc<LoadedApi<WinsockFunctions>>> {
    static API: SuccessCache<LoadedApi<WinsockFunctions>> = SuccessCache::new();
    API.get_or_try_init(|| load_api("ws2_32.dll", WinsockFunctions::resolve))
}

fn system_gdiplus() -> Result<Arc<LoadedApi<GdiPlusFunctions>>> {
    static API: SuccessCache<LoadedApi<GdiPlusFunctions>> = SuccessCache::new();
    API.get_or_try_init(|| load_api("gdiplus.dll", GdiPlusFunctions::resolve))
}

fn system_media_foundation() -> Result<Arc<LoadedApi<MediaFoundationFunctions>>> {
    static API: SuccessCache<LoadedApi<MediaFoundationFunctions>> = SuccessCache::new();
    API.get_or_try_init(|| load_api("mfplat.dll", MediaFoundationFunctions::resolve))
}

fn system_mapi() -> Result<Arc<LoadedApi<MapiUtilityFunctions>>> {
    static API: SuccessCache<LoadedApi<MapiUtilityFunctions>> = SuccessCache::new();
    API.get_or_try_init(|| load_api("mapi32.dll", MapiUtilityFunctions::resolve))
}

#[derive(Default)]
struct CountedState {
    leases: usize,
    pending_teardown: bool,
}

#[derive(Default)]
struct WinsockState {
    leases: usize,
    rollback_pending: bool,
    pending_teardown: bool,
}

#[derive(Default)]
struct GdiPlusState {
    leases: usize,
    token: usize,
    pending_teardown: bool,
}

struct SlotState<S> {
    transitioning_thread: Option<ThreadId>,
    inner: S,
}

impl<S: Default> Default for SlotState<S> {
    fn default() -> Self {
        Self {
            transitioning_thread: None,
            inner: S::default(),
        }
    }
}

/// Independent per-subsystem synchronization slot.
///
/// Lock hierarchy: `SubsystemContext::closed` -> `transition` -> `state`.
/// `state` is never held across OS startup/shutdown syscalls or DLL loads;
/// `active_leases` serves lock-free status queries.
struct SubsystemSlot<S> {
    transition: Mutex<()>,
    state: Mutex<SlotState<S>>,
    active_leases: AtomicUsize,
}

impl<S: Default> Default for SubsystemSlot<S> {
    fn default() -> Self {
        Self {
            transition: Mutex::new(()),
            state: Mutex::new(SlotState::default()),
            active_leases: AtomicUsize::new(0),
        }
    }
}

struct TransitionGuard<'a, S> {
    // Field declaration order matters: `state` owner flag clears before
    // `_transition` is unlocked so a woken waiter never observes stale ownership.
    slot: &'a SubsystemSlot<S>,
    _transition: MutexGuard<'a, ()>,
}

impl<S> Drop for TransitionGuard<'_, S> {
    fn drop(&mut self) {
        let mut state = self
            .slot
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.transitioning_thread = None;
    }
}

impl<S> SubsystemSlot<S> {
    fn begin_transition(&self, kind: SubsystemKind) -> Result<TransitionGuard<'_, S>> {
        let current = std::thread::current().id();
        let reentrant = {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.transitioning_thread == Some(current)
        };
        if reentrant {
            return Err(invalid_argument(&format!(
                "Reentrant {} subsystem lifecycle transition is not allowed",
                kind.name()
            )));
        }
        let transition = self
            .transition
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.transitioning_thread = Some(current);
        }
        Ok(TransitionGuard {
            slot: self,
            _transition: transition,
        })
    }

    fn lock_state(&self) -> MutexGuard<'_, SlotState<S>> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn publish_leases(&self, count: usize) {
        self.active_leases.store(count, Ordering::Release);
    }

    fn lease_count(&self) -> usize {
        self.active_leases.load(Ordering::Acquire)
    }

    fn is_active(&self) -> bool {
        self.lease_count() != 0
    }
}

#[cfg(test)]
type Loader<F> = Arc<dyn Fn() -> Result<F> + Send + Sync>;

#[cfg(test)]
struct TestLoaders {
    winsock: Option<Loader<WinsockFunctions>>,
    gdiplus: Option<Loader<GdiPlusFunctions>>,
    media_foundation: Option<Loader<MediaFoundationFunctions>>,
    mapi_utilities: Option<Loader<MapiUtilityFunctions>>,
}

#[cfg(test)]
impl Default for TestLoaders {
    fn default() -> Self {
        Self {
            winsock: None,
            gdiplus: None,
            media_foundation: None,
            mapi_utilities: None,
        }
    }
}

struct SubsystemRegistry {
    winsock: SubsystemSlot<WinsockState>,
    gdiplus: SubsystemSlot<GdiPlusState>,
    media_foundation: SubsystemSlot<CountedState>,
    mapi_utilities: SubsystemSlot<CountedState>,
    #[cfg(test)]
    loaders: TestLoaders,
}

impl SubsystemRegistry {
    fn new() -> Self {
        Self {
            winsock: SubsystemSlot::default(),
            gdiplus: SubsystemSlot::default(),
            media_foundation: SubsystemSlot::default(),
            mapi_utilities: SubsystemSlot::default(),
            #[cfg(test)]
            loaders: TestLoaders::default(),
        }
    }

    fn winsock_functions(&self) -> Result<WinsockFunctions> {
        #[cfg(test)]
        if let Some(loader) = &self.loaders.winsock {
            return loader();
        }
        Ok(system_winsock()?.functions)
    }

    fn gdiplus_functions(&self) -> Result<GdiPlusFunctions> {
        #[cfg(test)]
        if let Some(loader) = &self.loaders.gdiplus {
            return loader();
        }
        Ok(system_gdiplus()?.functions)
    }

    fn media_foundation_functions(&self) -> Result<MediaFoundationFunctions> {
        #[cfg(test)]
        if let Some(loader) = &self.loaders.media_foundation {
            return loader();
        }
        Ok(system_media_foundation()?.functions)
    }

    fn mapi_functions(&self) -> Result<MapiUtilityFunctions> {
        #[cfg(test)]
        if let Some(loader) = &self.loaders.mapi_utilities {
            return loader();
        }
        Ok(system_mapi()?.functions)
    }

    fn is_active(&self, kind: SubsystemKind) -> bool {
        match kind {
            SubsystemKind::Winsock => self.winsock.is_active(),
            SubsystemKind::GdiPlus => self.gdiplus.is_active(),
            SubsystemKind::MediaFoundation => self.media_foundation.is_active(),
            SubsystemKind::MapiUtilities => self.mapi_utilities.is_active(),
        }
    }

    fn lease_count(&self, kind: SubsystemKind) -> usize {
        match kind {
            SubsystemKind::Winsock => self.winsock.lease_count(),
            SubsystemKind::GdiPlus => self.gdiplus.lease_count(),
            SubsystemKind::MediaFoundation => self.media_foundation.lease_count(),
            SubsystemKind::MapiUtilities => self.mapi_utilities.lease_count(),
        }
    }

    fn retain_active(&self, kind: SubsystemKind) -> Result<()> {
        match kind {
            SubsystemKind::Winsock => {
                let _guard = self.winsock.begin_transition(SubsystemKind::Winsock)?;
                let mut state = self.winsock.lock_state();
                if state.inner.leases == 0 {
                    drop(state);
                    return Err(invalid_argument(
                        "Winsock subsystem must be initialized before adopting an owned SOCKET",
                    ));
                }
                let Some(next) = state.inner.leases.checked_add(1) else {
                    drop(state);
                    return Err(invalid_argument("Winsock context count overflow"));
                };
                state.inner.leases = next;
                self.winsock.publish_leases(next);
                Ok(())
            }
            SubsystemKind::GdiPlus => {
                let _guard = self.gdiplus.begin_transition(SubsystemKind::GdiPlus)?;
                let mut state = self.gdiplus.lock_state();
                if state.inner.leases == 0 {
                    drop(state);
                    return Err(invalid_argument("GDI+ subsystem is not initialized"));
                }
                let Some(next) = state.inner.leases.checked_add(1) else {
                    drop(state);
                    return Err(invalid_argument("GDI+ context count overflow"));
                };
                state.inner.leases = next;
                self.gdiplus.publish_leases(next);
                Ok(())
            }
            SubsystemKind::MediaFoundation => {
                let _guard = self
                    .media_foundation
                    .begin_transition(SubsystemKind::MediaFoundation)?;
                let mut state = self.media_foundation.lock_state();
                if state.inner.leases == 0 {
                    drop(state);
                    return Err(invalid_argument(
                        "Media Foundation subsystem is not initialized",
                    ));
                }
                let Some(next) = state.inner.leases.checked_add(1) else {
                    drop(state);
                    return Err(invalid_argument("Media Foundation context count overflow"));
                };
                state.inner.leases = next;
                self.media_foundation.publish_leases(next);
                Ok(())
            }
            SubsystemKind::MapiUtilities => {
                let _guard = self
                    .mapi_utilities
                    .begin_transition(SubsystemKind::MapiUtilities)?;
                let mut state = self.mapi_utilities.lock_state();
                if state.inner.leases == 0 {
                    drop(state);
                    return Err(invalid_argument(
                        "MAPI utility subsystem is not initialized",
                    ));
                }
                let Some(next) = state.inner.leases.checked_add(1) else {
                    drop(state);
                    return Err(invalid_argument("MAPI utility context count overflow"));
                };
                state.inner.leases = next;
                self.mapi_utilities.publish_leases(next);
                Ok(())
            }
        }
    }

    fn acquire(&self, kind: SubsystemKind) -> Result<()> {
        match kind {
            SubsystemKind::Winsock => self.acquire_winsock(),
            SubsystemKind::GdiPlus => self.acquire_gdiplus(),
            SubsystemKind::MediaFoundation => self.acquire_media_foundation(),
            SubsystemKind::MapiUtilities => self.acquire_mapi_utilities(),
        }
    }

    fn release(&self, kind: SubsystemKind) -> Result<()> {
        self.release_with_mode(kind, false)
    }

    fn release_on_drop(&self, kind: SubsystemKind) -> Result<()> {
        self.release_with_mode(kind, true)
    }

    fn release_with_mode(&self, kind: SubsystemKind, drop_on_failure: bool) -> Result<()> {
        match kind {
            SubsystemKind::Winsock => self.release_winsock(drop_on_failure),
            SubsystemKind::GdiPlus => self.release_gdiplus(drop_on_failure),
            SubsystemKind::MediaFoundation => self.release_media_foundation(drop_on_failure),
            SubsystemKind::MapiUtilities => self.release_mapi_utilities(drop_on_failure),
        }
    }

    fn acquire_winsock(&self) -> Result<()> {
        let _guard = self.winsock.begin_transition(SubsystemKind::Winsock)?;
        let rollback_pending = {
            let mut state = self.winsock.lock_state();
            if state.inner.leases > 0 {
                let Some(next) = state.inner.leases.checked_add(1) else {
                    drop(state);
                    return Err(invalid_argument("Winsock context count overflow"));
                };
                state.inner.leases = next;
                self.winsock.publish_leases(next);
                return Ok(());
            }
            if state.inner.pending_teardown {
                // OS Winsock 2.2 remained initialized after a failed drop-time
                // teardown; adopt it without calling WSAStartup a second time so
                // closing the new context retries WSACleanup cleanly.
                state.inner.pending_teardown = false;
                state.inner.leases = 1;
                self.winsock.publish_leases(1);
                return Ok(());
            }
            state.inner.rollback_pending
        };
        let functions = self.winsock_functions()?;
        if rollback_pending {
            let status = unsafe { (functions.cleanup)() };
            if status != 0 {
                return Err(subsystem_failure(
                    E_FAIL,
                    format!(
                        "Winsock initialization rollback is still pending; WSACleanup failed with Winsock error {}",
                        unsafe { (functions.last_error)() }
                    ),
                ));
            }
            self.winsock.lock_state().inner.rollback_pending = false;
        }
        let mut data = MaybeUninit::<WSADATA>::uninit();
        let status = unsafe { (functions.startup)(WINSOCK_VERSION_2_2, data.as_mut_ptr()) };
        if status != 0 {
            return Err(subsystem_failure(
                E_FAIL,
                format!("WSAStartup(2.2) failed with Winsock error {status}"),
            ));
        }
        let data = unsafe { data.assume_init() };
        if data.wVersion != WINSOCK_VERSION_2_2 {
            if unsafe { (functions.cleanup)() } != 0 {
                self.winsock.lock_state().inner.rollback_pending = true;
                return Err(subsystem_failure(
                    E_FAIL,
                    format!(
                        "Winsock 2.2 is unavailable; negotiated version 0x{:04x}; WSACleanup rollback failed with Winsock error {}",
                        data.wVersion,
                        unsafe { (functions.last_error)() }
                    ),
                ));
            }
            return Err(subsystem_failure(
                E_FAIL,
                format!(
                    "Winsock 2.2 is unavailable; negotiated version 0x{:04x}",
                    data.wVersion
                ),
            ));
        }
        let mut state = self.winsock.lock_state();
        state.inner.leases = 1;
        state.inner.pending_teardown = false;
        self.winsock.publish_leases(1);
        Ok(())
    }

    fn release_winsock(&self, drop_on_failure: bool) -> Result<()> {
        let _guard = self.winsock.begin_transition(SubsystemKind::Winsock)?;
        {
            let mut state = self.winsock.lock_state();
            if state.inner.leases == 0 {
                drop(state);
                return Err(invalid_argument("Winsock subsystem context is not active"));
            }
            if state.inner.leases > 1 {
                state.inner.leases -= 1;
                self.winsock.publish_leases(state.inner.leases);
                return Ok(());
            }
        }
        let (result, still_initialized) = match self.winsock_functions() {
            Ok(functions) => {
                let status = unsafe { (functions.cleanup)() };
                if status == 0 {
                    (Ok(()), false)
                } else {
                    let wsa_error = unsafe { (functions.last_error)() };
                    let error = subsystem_failure(
                        E_FAIL,
                        format!("WSACleanup failed with Winsock error {wsa_error}"),
                    );
                    // WSANOTINITIALISED (10093) means Winsock has no live OS startup
                    // left, so the next initialize() must call WSAStartup fresh.
                    (Err(error), wsa_error != WSANOTINITIALISED)
                }
            }
            Err(error) => (Err(error), true),
        };
        let mut state = self.winsock.lock_state();
        match result {
            Ok(()) => {
                state.inner.leases = 0;
                state.inner.pending_teardown = false;
                self.winsock.publish_leases(0);
                Ok(())
            }
            Err(error) => {
                if drop_on_failure {
                    state.inner.leases = 0;
                    state.inner.pending_teardown = still_initialized;
                    self.winsock.publish_leases(0);
                }
                Err(error)
            }
        }
    }

    fn acquire_gdiplus(&self) -> Result<()> {
        let _guard = self.gdiplus.begin_transition(SubsystemKind::GdiPlus)?;
        {
            let mut state = self.gdiplus.lock_state();
            if state.inner.leases > 0 {
                let Some(next) = state.inner.leases.checked_add(1) else {
                    drop(state);
                    return Err(invalid_argument("GDI+ context count overflow"));
                };
                state.inner.leases = next;
                self.gdiplus.publish_leases(next);
                return Ok(());
            }
            if state.inner.pending_teardown {
                state.inner.pending_teardown = false;
                state.inner.leases = 1;
                self.gdiplus.publish_leases(1);
                return Ok(());
            }
        }
        let functions = self.gdiplus_functions()?;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: false.into(),
            SuppressExternalCodecs: false.into(),
        };
        let mut token = 0usize;
        let status = unsafe { (functions.startup)(&mut token, &input, std::ptr::null_mut()) };
        if status != GDIPLUS_OK {
            return Err(subsystem_failure(
                E_FAIL,
                format!("GdiplusStartup failed with status {}", status.0),
            ));
        }
        if token == 0 {
            return Err(subsystem_failure(
                E_FAIL,
                "GdiplusStartup returned an invalid token",
            ));
        }
        let mut state = self.gdiplus.lock_state();
        state.inner.token = token;
        state.inner.leases = 1;
        state.inner.pending_teardown = false;
        self.gdiplus.publish_leases(1);
        Ok(())
    }

    fn release_gdiplus(&self, drop_on_failure: bool) -> Result<()> {
        let _guard = self.gdiplus.begin_transition(SubsystemKind::GdiPlus)?;
        let token = {
            let mut state = self.gdiplus.lock_state();
            if state.inner.leases == 0 {
                drop(state);
                return Err(invalid_argument("GDI+ subsystem context is not active"));
            }
            if state.inner.leases > 1 {
                state.inner.leases -= 1;
                self.gdiplus.publish_leases(state.inner.leases);
                return Ok(());
            }
            state.inner.token
        };
        let result = self.gdiplus_functions().map(|functions| unsafe {
            (functions.shutdown)(token);
        });
        let mut state = self.gdiplus.lock_state();
        match result {
            Ok(()) => {
                state.inner.token = 0;
                state.inner.leases = 0;
                state.inner.pending_teardown = false;
                self.gdiplus.publish_leases(0);
                Ok(())
            }
            Err(error) => {
                if drop_on_failure {
                    state.inner.leases = 0;
                    state.inner.pending_teardown = true;
                    self.gdiplus.publish_leases(0);
                }
                Err(error)
            }
        }
    }

    fn acquire_media_foundation(&self) -> Result<()> {
        let _guard = self
            .media_foundation
            .begin_transition(SubsystemKind::MediaFoundation)?;
        {
            let mut state = self.media_foundation.lock_state();
            if state.inner.leases > 0 {
                let Some(next) = state.inner.leases.checked_add(1) else {
                    drop(state);
                    return Err(invalid_argument("Media Foundation context count overflow"));
                };
                state.inner.leases = next;
                self.media_foundation.publish_leases(next);
                return Ok(());
            }
            if state.inner.pending_teardown {
                state.inner.pending_teardown = false;
                state.inner.leases = 1;
                self.media_foundation.publish_leases(1);
                return Ok(());
            }
        }
        let functions = self.media_foundation_functions()?;
        unsafe { (functions.startup)(MF_VERSION, MFSTARTUP_FULL) }
            .ok()
            .map_err(|error| {
                subsystem_failure(error.code(), format!("MFStartup failed: {error}"))
            })?;
        let mut state = self.media_foundation.lock_state();
        state.inner.leases = 1;
        state.inner.pending_teardown = false;
        self.media_foundation.publish_leases(1);
        Ok(())
    }

    fn release_media_foundation(&self, drop_on_failure: bool) -> Result<()> {
        let _guard = self
            .media_foundation
            .begin_transition(SubsystemKind::MediaFoundation)?;
        {
            let mut state = self.media_foundation.lock_state();
            if state.inner.leases == 0 {
                drop(state);
                return Err(invalid_argument(
                    "Media Foundation subsystem context is not active",
                ));
            }
            if state.inner.leases > 1 {
                state.inner.leases -= 1;
                self.media_foundation.publish_leases(state.inner.leases);
                return Ok(());
            }
        }
        let result = self.media_foundation_functions().and_then(|functions| {
            unsafe { (functions.shutdown)() }.ok().map_err(|error| {
                subsystem_failure(error.code(), format!("MFShutdown failed: {error}"))
            })
        });
        let mut state = self.media_foundation.lock_state();
        match result {
            Ok(()) => {
                state.inner.leases = 0;
                state.inner.pending_teardown = false;
                self.media_foundation.publish_leases(0);
                Ok(())
            }
            Err(error) => {
                if drop_on_failure {
                    state.inner.leases = 0;
                    state.inner.pending_teardown = true;
                    self.media_foundation.publish_leases(0);
                }
                Err(error)
            }
        }
    }

    fn acquire_mapi_utilities(&self) -> Result<()> {
        let _guard = self
            .mapi_utilities
            .begin_transition(SubsystemKind::MapiUtilities)?;
        {
            let mut state = self.mapi_utilities.lock_state();
            if state.inner.leases > 0 {
                let Some(next) = state.inner.leases.checked_add(1) else {
                    drop(state);
                    return Err(invalid_argument("MAPI utility context count overflow"));
                };
                state.inner.leases = next;
                self.mapi_utilities.publish_leases(next);
                return Ok(());
            }
            if state.inner.pending_teardown {
                state.inner.pending_teardown = false;
                state.inner.leases = 1;
                self.mapi_utilities.publish_leases(1);
                return Ok(());
            }
        }
        let functions = self.mapi_functions()?;
        let status = unsafe { (functions.initialize)(0) };
        if status != 0 {
            return Err(subsystem_failure(
                HRESULT(status),
                format!(
                    "ScInitMapiUtil(0) failed with SCODE 0x{:08x}",
                    status as u32
                ),
            ));
        }
        let mut state = self.mapi_utilities.lock_state();
        state.inner.leases = 1;
        state.inner.pending_teardown = false;
        self.mapi_utilities.publish_leases(1);
        Ok(())
    }

    fn release_mapi_utilities(&self, drop_on_failure: bool) -> Result<()> {
        let _guard = self
            .mapi_utilities
            .begin_transition(SubsystemKind::MapiUtilities)?;
        {
            let mut state = self.mapi_utilities.lock_state();
            if state.inner.leases == 0 {
                drop(state);
                return Err(invalid_argument(
                    "MAPI utility subsystem context is not active",
                ));
            }
            if state.inner.leases > 1 {
                state.inner.leases -= 1;
                self.mapi_utilities.publish_leases(state.inner.leases);
                return Ok(());
            }
        }
        let result = self.mapi_functions().map(|functions| unsafe {
            (functions.deinitialize)();
        });
        let mut state = self.mapi_utilities.lock_state();
        match result {
            Ok(()) => {
                state.inner.leases = 0;
                state.inner.pending_teardown = false;
                self.mapi_utilities.publish_leases(0);
                Ok(())
            }
            Err(error) => {
                if drop_on_failure {
                    state.inner.leases = 0;
                    state.inner.pending_teardown = true;
                    self.mapi_utilities.publish_leases(0);
                }
                Err(error)
            }
        }
    }
}

static GLOBAL_REGISTRY: LazyLock<Arc<SubsystemRegistry>> =
    LazyLock::new(|| Arc::new(SubsystemRegistry::new()));

#[derive(Default)]
struct ContextState {
    closed: bool,
    closing_thread: Option<ThreadId>,
    active_leases: usize,
    active_threads: Vec<ThreadId>,
}

struct CloseTransitionGuard<'a> {
    context: &'a SubsystemContext,
    completed: bool,
}

impl Drop for CloseTransitionGuard<'_> {
    fn drop(&mut self) {
        if !self.completed {
            let mut state = self
                .context
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            state.closing_thread = None;
            self.context.lease_released.notify_all();
        }
    }
}

/// RAII call guard keeping a [`SubsystemContext`] open for the duration of a
/// native Win32 invocation that depends on that subsystem without holding a
/// mutex across the lease lifetime.
pub struct SubsystemLease<'a> {
    context: &'a SubsystemContext,
    owner_thread: ThreadId,
    // Keep leases thread-confined so same-thread self-close detection matches
    // the exact thread responsible for dropping this lease.
    _not_send: PhantomData<MutexGuard<'a, ()>>,
}

impl Drop for SubsystemLease<'_> {
    fn drop(&mut self) {
        let mut state = self
            .context
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.active_leases = state.active_leases.saturating_sub(1);
        if let Some(pos) = state
            .active_threads
            .iter()
            .position(|thread| *thread == self.owner_thread)
        {
            state.active_threads.swap_remove(pos);
        }
        self.context.lease_released.notify_all();
    }
}

/// Alias matching call-site terminology when guarding a single native dispatch.
pub type SubsystemCallGuard<'a> = SubsystemLease<'a>;

/// RAII context owning one reference-counted activation of a Win32 subsystem.
pub struct SubsystemContext {
    registry: Arc<SubsystemRegistry>,
    kind: SubsystemKind,
    state: Mutex<ContextState>,
    lease_released: Condvar,
}

impl SubsystemContext {
    /// Initializes (or increments the active lease count of) `kind` in the
    /// process-wide subsystem registry.
    pub fn initialize(kind: SubsystemKind) -> Result<Self> {
        Self::initialize_in(Arc::clone(&GLOBAL_REGISTRY), kind)
    }

    /// Parses a subsystem name/alias and initializes it in the process-wide
    /// subsystem registry.
    pub fn initialize_by_name(subsystem: &str) -> Result<Self> {
        Self::initialize(SubsystemKind::parse(subsystem)?)
    }

    fn initialize_in(registry: Arc<SubsystemRegistry>, kind: SubsystemKind) -> Result<Self> {
        registry.acquire(kind)?;
        Ok(Self {
            registry,
            kind,
            state: Mutex::new(ContextState::default()),
            lease_released: Condvar::new(),
        })
    }

    pub const fn kind(&self) -> SubsystemKind {
        self.kind
    }

    pub const fn subsystem(&self) -> &'static str {
        self.kind.name()
    }

    pub fn closed(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .closed
    }

    /// Explicitly releases this context's activation lease. Waits for leases
    /// held by other threads to drain, rejects same-thread self-close while an
    /// active [`SubsystemLease`] is held on the calling thread, and leaves the
    /// context open for retry if final native shutdown fails.
    pub fn close(&self) -> Result<()> {
        let current = std::thread::current().id();
        {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            loop {
                if state.closed {
                    return Ok(());
                }
                if state.active_threads.contains(&current) {
                    drop(state);
                    return Err(invalid_argument(&format!(
                        "Cannot close {} subsystem context while an active lease is held on the current thread",
                        self.kind.name()
                    )));
                }
                if state.closing_thread == Some(current) {
                    drop(state);
                    return Err(invalid_argument(&format!(
                        "Reentrant close of {} subsystem context is not allowed",
                        self.kind.name()
                    )));
                }
                if state.closing_thread.is_some() {
                    state = self
                        .lease_released
                        .wait(state)
                        .unwrap_or_else(|error| error.into_inner());
                    continue;
                }
                state.closing_thread = Some(current);
                break;
            }
            while state.active_leases > 0 {
                state = self
                    .lease_released
                    .wait(state)
                    .unwrap_or_else(|error| error.into_inner());
            }
        }

        let mut close_guard = CloseTransitionGuard {
            context: self,
            completed: false,
        };
        let result = self.registry.release(self.kind);
        {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if result.is_ok() {
                state.closed = true;
            }
            state.closing_thread = None;
            close_guard.completed = true;
            self.lease_released.notify_all();
        }
        result
    }

    /// Verifies that this context matches `expected`, is still open, and its
    /// subsystem is active.
    pub fn require(&self, expected: SubsystemKind) -> Result<()> {
        drop(self.call_guard(expected)?);
        Ok(())
    }

    /// Parses `subsystem` and verifies this context matches and is active.
    pub fn require_by_name(&self, subsystem: &str) -> Result<()> {
        self.require(SubsystemKind::parse(subsystem)?)
    }

    /// Acquires an RAII [`SubsystemLease`] that delays cross-thread `close()`
    /// until dropped without holding a mutex across the call lifetime.
    pub fn call_guard(&self, expected: SubsystemKind) -> Result<SubsystemLease<'_>> {
        if self.kind != expected {
            return Err(invalid_argument(&format!(
                "{} APIs require a {} context, received {}",
                expected.name(),
                expected.name(),
                self.kind.name()
            )));
        }
        let current = std::thread::current().id();
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.closed {
            drop(state);
            return Err(invalid_argument(&format!(
                "{} subsystem context is closed",
                expected.name()
            )));
        }
        if state.closing_thread.is_some() && !state.active_threads.contains(&current) {
            drop(state);
            return Err(invalid_argument(&format!(
                "{} subsystem context is closing",
                expected.name()
            )));
        }
        if !self.registry.is_active(expected) {
            drop(state);
            return Err(invalid_argument(&format!(
                "{} subsystem is not initialized",
                expected.name()
            )));
        }
        let Some(next) = state.active_leases.checked_add(1) else {
            drop(state);
            return Err(invalid_argument(&format!(
                "{} subsystem context lease count overflow",
                expected.name()
            )));
        };
        if state.active_threads.try_reserve(1).is_err() {
            drop(state);
            return Err(super::out_of_memory("subsystem context lease tracking"));
        }
        state.active_leases = next;
        state.active_threads.push(current);
        drop(state);
        Ok(SubsystemLease {
            context: self,
            owner_thread: current,
            _not_send: PhantomData,
        })
    }

    /// Parses `subsystem` and acquires an RAII [`SubsystemLease`].
    pub fn call_guard_by_name(&self, subsystem: &str) -> Result<SubsystemLease<'_>> {
        self.call_guard(SubsystemKind::parse(subsystem)?)
    }
}

impl Drop for SubsystemContext {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        if !state.closed {
            if let Err(error) = self.registry.release_on_drop(self.kind) {
                crate::diagnostics::stderr_ln!(
                    "[dynwinrt] {} subsystem cleanup failed: {}",
                    self.kind.name(),
                    error.message()
                );
            }
            state.closed = true;
        }
    }
}

/// Owned reference-counted retention of an already-active Win32 subsystem.
/// Keeps the subsystem initialized (preventing final `WSACleanup`, etc.) while
/// an owned resource depending on that subsystem remains open.
pub(crate) struct SubsystemRetention {
    registry: Arc<SubsystemRegistry>,
    kind: SubsystemKind,
}

impl std::fmt::Debug for SubsystemRetention {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SubsystemRetention")
            .field("kind", &self.kind)
            .finish()
    }
}

impl SubsystemRetention {
    pub(crate) fn acquire_active(kind: SubsystemKind) -> Result<Self> {
        Self::acquire_active_in(Arc::clone(&GLOBAL_REGISTRY), kind)
    }

    fn acquire_active_in(registry: Arc<SubsystemRegistry>, kind: SubsystemKind) -> Result<Self> {
        registry.retain_active(kind)?;
        Ok(Self { registry, kind })
    }
}

impl Drop for SubsystemRetention {
    fn drop(&mut self) {
        if let Err(error) = self.registry.release_on_drop(self.kind) {
            crate::diagnostics::stderr_ln!(
                "[dynwinrt] {} subsystem retention release failed: {}",
                self.kind.name(),
                error.message()
            );
        }
    }
}

pub fn initialize(subsystem: &str) -> Result<SubsystemContext> {
    SubsystemContext::initialize_by_name(subsystem)
}

pub fn require(context: &SubsystemContext, subsystem: &str) -> Result<()> {
    context.require_by_name(subsystem)
}

pub fn call_guard<'a>(
    context: &'a SubsystemContext,
    subsystem: &str,
) -> Result<SubsystemLease<'a>> {
    context.call_guard_by_name(subsystem)
}

pub fn is_active(kind: SubsystemKind) -> bool {
    GLOBAL_REGISTRY.is_active(kind)
}

pub fn lease_count(kind: SubsystemKind) -> usize {
    GLOBAL_REGISTRY.lease_count(kind)
}

#[cfg(test)]
#[path = "win32_subsystem_tests.rs"]
mod tests;
