// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Desktop and WinUI interop primitives:
//! - [`initialize_with_window`] (`IInitializeWithWindow::Initialize`)
//! - `Microsoft.UI.Interop` handle ↔ ID conversions (`WindowId`, `DisplayId`, `IconId`)
//!   resolved dynamically from `Microsoft.Internal.FrameworkUdk.dll` (matching official
//!   `Microsoft.UI.Interop.h` and `Microsoft.UI.Win32Interop`).

use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use crate::WinRTValue;
use windows::Win32::Foundation::{E_INVALIDARG, E_POINTER};
use windows::Win32::Foundation::{ERROR_MOD_NOT_FOUND, FreeLibrary, HMODULE, HWND};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::LibraryLoader::{GetModuleHandleExW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;
use windows::Win32::UI::Shell::{IDataTransferManagerInterop, IInitializeWithWindow};
use windows::Win32::UI::WindowsAndMessaging::HICON;
use windows_core::{Error, GUID, HRESULT, IUnknown, Interface, PCSTR, Result, s, w};

/// `IID_IInitializeWithWindow` (`{3E68D4BD-7135-4D10-8018-9FB6D9F33FA1}`).
pub const IID_IINITIALIZE_WITH_WINDOW: GUID = IInitializeWithWindow::IID;

/// Bind a WinRT desktop UI object (such as `FileOpenPicker`, `FolderPicker`, or
/// `MessageDialog`) to an owner `HWND` via `IInitializeWithWindow::Initialize`.
///
/// Forwards `hwnd` (including `0` / `NULL`) directly to `IInitializeWithWindow::Initialize`,
/// returning `E_NOINTERFACE` when `object` does not implement `IInitializeWithWindow` or any
/// `HRESULT` error returned by `Initialize`.
pub fn initialize_with_window(object: &IUnknown, hwnd: usize) -> Result<()> {
    let initializer: IInitializeWithWindow = object.cast()?;
    unsafe { initializer.Initialize(HWND(hwnd as *mut c_void)) }
}

const CAPTURE: &str = "Windows.Graphics.Capture.GraphicsCaptureItem";
const TRANSFER: &str = "Windows.ApplicationModel.DataTransfer.DataTransferManager";
const MEDIA: &str = "Windows.Media.SystemMediaTransportControls";
const CAPTURE_ITEM: GUID = GUID::from_u128(0x79c3f95b_31f7_4ec2_a464_632ef5d30760);
const TRANSFER_MANAGER: GUID = GUID::from_u128(0xa5caee9b_8708_49d1_8d36_67d25a8da00c);
const MEDIA_CONTROLS: GUID = GUID::from_u128(0x99fa3ff4_1742_42a6_902e_087d41f965ec);

fn factory<T: Interface>(class_name: &str, handle: usize) -> crate::Result<T> {
    if handle == 0 || class_name.is_empty() || class_name.contains('\0') {
        return Err(Error::from_hresult(E_INVALIDARG).into());
    }
    // ro_get_activation_factory_2 ensures the apartment before activation.
    let value = crate::ro_get_activation_factory_2(&class_name.into())?;
    let object = value
        .as_object()
        .ok_or_else(|| Error::from_hresult(E_POINTER))?;
    Ok(object.cast()?)
}

fn receive_object(call: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Result<WinRTValue> {
    let mut out = std::ptr::null_mut();
    let hr = call(&mut out);
    // Capture thread error info before releasing even a stray failure output.
    let status = hr.ok();
    let owned = (!out.is_null()).then(|| unsafe { IUnknown::from_raw(out) });
    status?;
    owned
        .map(WinRTValue::object)
        .ok_or_else(|| Error::from_hresult(E_POINTER))
}

/// Request an owned interface from a desktop activation factory. Only known
/// (IID, absolute slot) pairs with the HWND/REFIID/out ABI are accepted.
pub fn get_for_window(
    class_name: &str,
    interop_iid: GUID,
    hwnd: usize,
    target_iid: GUID,
    vtable_slot: usize,
) -> crate::Result<WinRTValue> {
    let hwnd_arg = HWND(hwnd as *mut c_void);
    // Never index a caller-selected vtable: even slot 3 can be GetIids.
    if interop_iid == IGraphicsCaptureItemInterop::IID && vtable_slot == 3 {
        let api = factory::<IGraphicsCaptureItemInterop>(class_name, hwnd)?;
        Ok(receive_object(|out| unsafe {
            (api.vtable().CreateForWindow)(api.as_raw(), hwnd_arg, &target_iid, out)
        })?)
    } else if interop_iid == IDataTransferManagerInterop::IID && vtable_slot == 3 {
        let api = factory::<IDataTransferManagerInterop>(class_name, hwnd)?;
        Ok(receive_object(|out| unsafe {
            (api.vtable().GetForWindow)(api.as_raw(), hwnd_arg, &target_iid, out)
        })?)
    } else if interop_iid == ISystemMediaTransportControlsInterop::IID && vtable_slot == 6 {
        let api = factory::<ISystemMediaTransportControlsInterop>(class_name, hwnd)?;
        Ok(receive_object(|out| unsafe {
            (api.vtable().GetForWindow)(api.as_raw(), hwnd_arg, &target_iid, out)
        })?)
    } else {
        Err(Error::new(E_INVALIDARG, "Unsupported window interop IID and slot").into())
    }
}

/// Create a GraphicsCaptureItem for a borrowed HWND.
pub fn create_graphics_capture_item_for_window(hwnd: usize) -> crate::Result<WinRTValue> {
    get_for_window(
        CAPTURE,
        IGraphicsCaptureItemInterop::IID,
        hwnd,
        CAPTURE_ITEM,
        3,
    )
}

/// Create a GraphicsCaptureItem for a borrowed HMONITOR.
pub fn create_graphics_capture_item_for_monitor(hmonitor: usize) -> crate::Result<WinRTValue> {
    let api = factory::<IGraphicsCaptureItemInterop>(CAPTURE, hmonitor)?;
    Ok(receive_object(|out| unsafe {
        (api.vtable().CreateForMonitor)(
            api.as_raw(),
            HMONITOR(hmonitor as *mut c_void),
            &CAPTURE_ITEM,
            out,
        )
    })?)
}

/// Get the DataTransferManager associated with a desktop window.
pub fn get_data_transfer_manager_for_window(hwnd: usize) -> crate::Result<WinRTValue> {
    get_for_window(
        TRANSFER,
        IDataTransferManagerInterop::IID,
        hwnd,
        TRANSFER_MANAGER,
        3,
    )
}

/// Display the share UI for a desktop window.
pub fn show_share_ui_for_window(hwnd: usize) -> crate::Result<()> {
    let api = factory::<IDataTransferManagerInterop>(TRANSFER, hwnd)?;
    Ok(unsafe { api.ShowShareUIForWindow(HWND(hwnd as *mut c_void)) }?)
}

/// Get the SystemMediaTransportControls associated with a desktop window.
pub fn get_system_media_transport_controls_for_window(hwnd: usize) -> crate::Result<WinRTValue> {
    get_for_window(
        MEDIA,
        ISystemMediaTransportControlsInterop::IID,
        hwnd,
        MEDIA_CONTROLS,
        6,
    )
}

// Windows App SDK microsoft.ui.xaml.window.h: IUnknown + get_WindowHandle.
windows_core::imp::define_interface!(
    IWindowNative,
    WindowNativeVtbl,
    0xeecdbf0e_bae9_4cb6_a68e_9598e1cb57bb
);
#[repr(C)]
pub struct WindowNativeVtbl {
    base: windows_core::IUnknown_Vtbl,
    get_window_handle: unsafe extern "system" fn(*mut c_void, *mut HWND) -> HRESULT,
}

/// Return the borrowed HWND of a WinUI Window. The window retains ownership.
pub fn get_window_native_handle(window: &WinRTValue) -> Result<usize> {
    let object = window
        .as_object()
        .ok_or_else(|| Error::from_hresult(E_INVALIDARG))?;
    let native = object.cast::<IWindowNative>()?;
    let mut hwnd = HWND::default();
    unsafe { (native.vtable().get_window_handle)(native.as_raw(), &mut hwnd).ok()? };
    if hwnd.0.is_null() {
        return Err(Error::from_hresult(E_POINTER));
    }
    Ok(hwnd.0 as usize)
}

/// ABI layout shared by `Microsoft.UI.WindowId`, `Microsoft.UI.DisplayId`, and
/// `Microsoft.UI.IconId` (`struct { UINT64 Value; }`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AbiInteropId {
    value: u64,
}

type ExportFn = unsafe extern "system" fn() -> isize;
type GetWindowIdFromWindowFn = unsafe extern "system" fn(HWND, *mut AbiInteropId) -> HRESULT;
type GetWindowFromWindowIdFn = unsafe extern "system" fn(AbiInteropId, *mut HWND) -> HRESULT;
type GetDisplayIdFromMonitorFn = unsafe extern "system" fn(HMONITOR, *mut AbiInteropId) -> HRESULT;
type GetMonitorFromDisplayIdFn = unsafe extern "system" fn(AbiInteropId, *mut HMONITOR) -> HRESULT;
type GetIconIdFromIconFn = unsafe extern "system" fn(HICON, *mut AbiInteropId) -> HRESULT;
type GetIconFromIconIdFn = unsafe extern "system" fn(AbiInteropId, *mut HICON) -> HRESULT;

#[derive(Clone, Copy)]
struct FrameworkUdkTable {
    get_window_id_from_window: GetWindowIdFromWindowFn,
    get_window_from_window_id: GetWindowFromWindowIdFn,
    get_display_id_from_monitor: GetDisplayIdFromMonitorFn,
    get_monitor_from_display_id: GetMonitorFromDisplayIdFn,
    get_icon_id_from_icon: GetIconIdFromIconFn,
    get_icon_from_icon_id: GetIconFromIconIdFn,
}

// Function pointers are immutable process addresses backed by `OwnedModule`.
unsafe impl Send for FrameworkUdkTable {}
unsafe impl Sync for FrameworkUdkTable {}

struct OwnedModule(HMODULE);

// `HMODULE` is an opaque process-wide Win32 loader handle safe to share across
// threads and release via `FreeLibrary` when the last `Arc` drops.
unsafe impl Send for OwnedModule {}
unsafe impl Sync for OwnedModule {}

impl Drop for OwnedModule {
    fn drop(&mut self) {
        let _ = unsafe { FreeLibrary(self.0) };
    }
}

struct FrameworkUdkInterop {
    _module: Option<OwnedModule>,
    table: FrameworkUdkTable,
}

struct FrameworkUdkCacheState {
    generation: u64,
    active_shutdowns: usize,
    cached: Option<Arc<FrameworkUdkInterop>>,
}

impl FrameworkUdkCacheState {
    const fn new() -> Self {
        Self {
            generation: 0,
            active_shutdowns: 0,
            cached: None,
        }
    }
}

static FRAMEWORK_UDK_CACHE: Mutex<FrameworkUdkCacheState> =
    Mutex::new(FrameworkUdkCacheState::new());

fn resolve_export(module: HMODULE, name: PCSTR, label: &str) -> Result<ExportFn> {
    unsafe { GetProcAddress(module, name) }
        .ok_or_else(Error::from_thread)
        .map_err(|error| {
            Error::new(
                error.code(),
                format!(
                    "Failed to resolve Microsoft.Internal.FrameworkUdk.dll!{label}: {}",
                    error.message()
                ),
            )
        })
}

macro_rules! load_udk_export {
    ($module:expr, $name:literal, $typ:ty) => {
        unsafe { std::mem::transmute::<ExportFn, $typ>(resolve_export($module, s!($name), $name)?) }
    };
}

fn load_framework_udk() -> Result<Arc<FrameworkUdkInterop>> {
    // Prefer an already-loaded module (incrementing its refcount atomically via
    // GetModuleHandleExW) before probing the dynamic package graph with LoadLibraryW.
    let mut handle = HMODULE::default();
    let module = if unsafe {
        GetModuleHandleExW(0, w!("Microsoft.Internal.FrameworkUdk.dll"), &mut handle)
    }
    .is_ok()
    {
        OwnedModule(handle)
    } else {
        let loaded = unsafe { LoadLibraryW(w!("Microsoft.Internal.FrameworkUdk.dll")) }.map_err(
            |error| {
                if error.code() == HRESULT::from_win32(ERROR_MOD_NOT_FOUND.0) {
                    Error::new(
                        error.code(),
                        "Microsoft.Internal.FrameworkUdk.dll was not found; initialize the Windows App SDK runtime (via init_winappsdk() or package identity) before calling Microsoft.UI.Interop handle conversions",
                    )
                } else {
                    Error::new(
                        error.code(),
                        format!(
                            "Failed to load Microsoft.Internal.FrameworkUdk.dll: {}",
                            error.message()
                        ),
                    )
                }
            },
        )?;
        OwnedModule(loaded)
    };

    let raw = module.0;
    let table = FrameworkUdkTable {
        get_window_id_from_window: load_udk_export!(
            raw,
            "Windowing_GetWindowIdFromWindow",
            GetWindowIdFromWindowFn
        ),
        get_window_from_window_id: load_udk_export!(
            raw,
            "Windowing_GetWindowFromWindowId",
            GetWindowFromWindowIdFn
        ),
        get_display_id_from_monitor: load_udk_export!(
            raw,
            "Windowing_GetDisplayIdFromMonitor",
            GetDisplayIdFromMonitorFn
        ),
        get_monitor_from_display_id: load_udk_export!(
            raw,
            "Windowing_GetMonitorFromDisplayId",
            GetMonitorFromDisplayIdFn
        ),
        get_icon_id_from_icon: load_udk_export!(
            raw,
            "Windowing_GetIconIdFromIcon",
            GetIconIdFromIconFn
        ),
        get_icon_from_icon_id: load_udk_export!(
            raw,
            "Windowing_GetIconFromIconId",
            GetIconFromIconIdFn
        ),
    };

    Ok(Arc::new(FrameworkUdkInterop {
        _module: Some(module),
        table,
    }))
}

fn acquire_framework_udk() -> Result<Arc<FrameworkUdkInterop>> {
    acquire_framework_udk_in(&FRAMEWORK_UDK_CACHE, load_framework_udk)
}

fn acquire_framework_udk_in(
    cache: &Mutex<FrameworkUdkCacheState>,
    loader: impl FnOnce() -> Result<Arc<FrameworkUdkInterop>>,
) -> Result<Arc<FrameworkUdkInterop>> {
    let observed_generation = {
        let guard = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.active_shutdowns == 0
            && let Some(cached) = guard.cached.as_ref()
        {
            return Ok(Arc::clone(cached));
        }
        guard.generation
    };

    // Never hold our mutex across LoadLibraryW / GetProcAddress.
    // Failed loads are never cached so retrying after init_winappsdk() succeeds.
    let loaded = loader()?;
    let (winner, unused) = {
        let mut guard = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.active_shutdowns > 0 || guard.generation != observed_generation {
            // A final bootstrap teardown is active or completed while loading:
            // refuse to publish a stale entry into the cache so subsequent calls re-probe.
            (loaded, None)
        } else if let Some(existing) = guard.cached.as_ref() {
            (Arc::clone(existing), Some(loaded))
        } else {
            guard.cached = Some(Arc::clone(&loaded));
            (loaded, None)
        }
    };
    // Drop the losing ref outside the lock so FreeLibrary never runs under the mutex.
    drop(unused);
    Ok(winner)
}

/// RAII guard that invalidates the `FrameworkUdk` cache and suppresses new cache
/// publication across the entire final `MddBootstrapShutdown()` teardown window.
pub(crate) struct FrameworkUdkTeardownGuard<'a> {
    cache: &'a Mutex<FrameworkUdkCacheState>,
}

impl Drop for FrameworkUdkTeardownGuard<'_> {
    fn drop(&mut self) {
        let old = {
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.active_shutdowns = guard.active_shutdowns.saturating_sub(1);
            guard.generation = guard.generation.wrapping_add(1);
            guard.cached.take()
        };
        drop(old);
    }
}

fn begin_framework_udk_teardown_in(
    cache: &Mutex<FrameworkUdkCacheState>,
) -> FrameworkUdkTeardownGuard<'_> {
    let old = {
        let mut guard = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.active_shutdowns = guard.active_shutdowns.saturating_add(1);
        guard.generation = guard.generation.wrapping_add(1);
        guard.cached.take()
    };
    // Drop any evicted module handle outside the mutex before returning the guard.
    drop(old);
    FrameworkUdkTeardownGuard { cache }
}

/// Release the cached `Microsoft.Internal.FrameworkUdk.dll` reference and suppress
/// cache publication until the returned guard drops after `MddBootstrapShutdown()`.
pub(crate) fn begin_framework_udk_teardown() -> FrameworkUdkTeardownGuard<'static> {
    begin_framework_udk_teardown_in(&FRAMEWORK_UDK_CACHE)
}

fn get_window_id_from_window_with(table: &FrameworkUdkTable, hwnd: usize) -> Result<u64> {
    let mut id = AbiInteropId::default();
    unsafe { (table.get_window_id_from_window)(HWND(hwnd as *mut c_void), &mut id) }.ok()?;
    Ok(id.value)
}

fn get_window_from_window_id_with(table: &FrameworkUdkTable, window_id: u64) -> Result<usize> {
    let mut hwnd = HWND::default();
    unsafe { (table.get_window_from_window_id)(AbiInteropId { value: window_id }, &mut hwnd) }
        .ok()?;
    Ok(hwnd.0 as usize)
}

fn get_display_id_from_monitor_with(table: &FrameworkUdkTable, hmonitor: usize) -> Result<u64> {
    let mut id = AbiInteropId::default();
    unsafe { (table.get_display_id_from_monitor)(HMONITOR(hmonitor as *mut c_void), &mut id) }
        .ok()?;
    Ok(id.value)
}

fn get_monitor_from_display_id_with(table: &FrameworkUdkTable, display_id: u64) -> Result<usize> {
    let mut hmonitor = HMONITOR::default();
    unsafe {
        (table.get_monitor_from_display_id)(AbiInteropId { value: display_id }, &mut hmonitor)
    }
    .ok()?;
    Ok(hmonitor.0 as usize)
}

fn get_icon_id_from_icon_with(table: &FrameworkUdkTable, hicon: usize) -> Result<u64> {
    let mut id = AbiInteropId::default();
    unsafe { (table.get_icon_id_from_icon)(HICON(hicon as *mut c_void), &mut id) }.ok()?;
    Ok(id.value)
}

fn get_icon_from_icon_id_with(table: &FrameworkUdkTable, icon_id: u64) -> Result<usize> {
    let mut hicon = HICON::default();
    unsafe { (table.get_icon_from_icon_id)(AbiInteropId { value: icon_id }, &mut hicon) }.ok()?;
    Ok(hicon.0 as usize)
}

/// Convert a Win32 `HWND` to a `Microsoft.UI.WindowId` value via
/// `Microsoft.Internal.FrameworkUdk.dll!Windowing_GetWindowIdFromWindow`.
pub fn get_window_id_from_window(hwnd: usize) -> Result<u64> {
    let udk = acquire_framework_udk()?;
    get_window_id_from_window_with(&udk.table, hwnd)
}

/// Convert a `Microsoft.UI.WindowId` value to a Win32 `HWND` via
/// `Microsoft.Internal.FrameworkUdk.dll!Windowing_GetWindowFromWindowId`.
pub fn get_window_from_window_id(window_id: u64) -> Result<usize> {
    let udk = acquire_framework_udk()?;
    get_window_from_window_id_with(&udk.table, window_id)
}

/// Convert a Win32 `HMONITOR` to a `Microsoft.UI.DisplayId` value via
/// `Microsoft.Internal.FrameworkUdk.dll!Windowing_GetDisplayIdFromMonitor`.
pub fn get_display_id_from_monitor(hmonitor: usize) -> Result<u64> {
    let udk = acquire_framework_udk()?;
    get_display_id_from_monitor_with(&udk.table, hmonitor)
}

/// Convert a `Microsoft.UI.DisplayId` value to a Win32 `HMONITOR` via
/// `Microsoft.Internal.FrameworkUdk.dll!Windowing_GetMonitorFromDisplayId`.
pub fn get_monitor_from_display_id(display_id: u64) -> Result<usize> {
    let udk = acquire_framework_udk()?;
    get_monitor_from_display_id_with(&udk.table, display_id)
}

/// Convert a Win32 `HICON` to a `Microsoft.UI.IconId` value via
/// `Microsoft.Internal.FrameworkUdk.dll!Windowing_GetIconIdFromIcon`.
pub fn get_icon_id_from_icon(hicon: usize) -> Result<u64> {
    let udk = acquire_framework_udk()?;
    get_icon_id_from_icon_with(&udk.table, hicon)
}

/// Convert a `Microsoft.UI.IconId` value to a Win32 `HICON` via
/// `Microsoft.Internal.FrameworkUdk.dll!Windowing_GetIconFromIconId`.
pub fn get_icon_from_icon_id(icon_id: u64) -> Result<usize> {
    let udk = acquire_framework_udk()?;
    get_icon_from_icon_id_with(&udk.table, icon_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use windows::Foundation::Uri;
    use windows::Win32::Foundation::{E_HANDLE, E_INVALIDARG, E_NOINTERFACE, S_OK};
    use windows::Win32::UI::Shell::IInitializeWithWindow_Vtbl;
    use windows_core::{IUnknown_Vtbl, h};

    #[test]
    fn window_interop_rejects_unverified_slots_and_invalid_inputs() {
        for (name, iid, handle, slot) in [
            ("", IDataTransferManagerInterop::IID, 1, 3),
            ("bad\0class", IDataTransferManagerInterop::IID, 1, 3),
            (TRANSFER, IDataTransferManagerInterop::IID, 0, 3),
            (TRANSFER, IDataTransferManagerInterop::IID, 1, 4),
            (MEDIA, ISystemMediaTransportControlsInterop::IID, 1, 3),
            (CAPTURE, IUnknown::IID, 1, 3),
            (CAPTURE, IGraphicsCaptureItemInterop::IID, 1, usize::MAX),
        ] {
            assert!(
                matches!(get_for_window(name, iid, handle, IUnknown::IID, slot),
                Err(crate::Error::WindowsError(e)) if e.code() == E_INVALIDARG)
            );
        }
    }

    #[test]
    fn interop_adopts_outputs_once_and_rejects_null_success() {
        let (mock, _) = create_mock_init_with_window(S_OK);
        let refs = unsafe { &(*mock.as_raw().cast::<MockInitWithWindow>()).refs };
        let call = |out: *mut *mut c_void| unsafe { *out = mock.clone().into_raw() };
        let value = receive_object(|out| {
            call(out);
            S_OK
        })
        .unwrap();
        assert_eq!(refs.load(Ordering::Relaxed), 2);
        drop(value);
        assert!(
            matches!(receive_object(|out| { call(out); E_HANDLE }), Err(e) if e.code() == E_HANDLE)
        );
        assert_eq!(refs.load(Ordering::Relaxed), 1);
        assert!(matches!(receive_object(|_| S_OK), Err(e) if e.code() == E_POINTER));
    }

    // =========================================================================
    // F02: IInitializeWithWindow tests
    // =========================================================================

    #[repr(C)]
    struct MockInitWithWindow {
        vtable: *const IInitializeWithWindow_Vtbl,
        refs: AtomicU32,
        last_hwnd: AtomicUsize,
        next_hr: i32,
    }

    static MOCK_IIWW_VTABLE: IInitializeWithWindow_Vtbl = IInitializeWithWindow_Vtbl {
        base__: IUnknown_Vtbl {
            QueryInterface: mock_qi,
            AddRef: mock_add_ref,
            Release: mock_release,
        },
        Initialize: mock_initialize,
    };

    unsafe extern "system" fn mock_qi(
        this: *mut c_void,
        iid: *const GUID,
        interface: *mut *mut c_void,
    ) -> HRESULT {
        if interface.is_null() || iid.is_null() {
            return E_INVALIDARG;
        }
        unsafe {
            *interface = std::ptr::null_mut();
            let iid = *iid;
            if iid == IUnknown::IID || iid == IInitializeWithWindow::IID {
                mock_add_ref(this);
                *interface = this;
                S_OK
            } else {
                E_NOINTERFACE
            }
        }
    }

    unsafe extern "system" fn mock_add_ref(this: *mut c_void) -> u32 {
        let obj = unsafe { &*(this as *const MockInitWithWindow) };
        obj.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn mock_release(this: *mut c_void) -> u32 {
        let obj = unsafe { &*(this as *const MockInitWithWindow) };
        let prev = obj.refs.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            unsafe {
                drop(Box::from_raw(this as *mut MockInitWithWindow));
            }
        }
        prev - 1
    }

    unsafe extern "system" fn mock_initialize(this: *mut c_void, hwnd: HWND) -> HRESULT {
        let obj = unsafe { &*(this as *const MockInitWithWindow) };
        obj.last_hwnd.store(hwnd.0 as usize, Ordering::SeqCst);
        HRESULT(obj.next_hr)
    }

    fn create_mock_init_with_window(next_hr: HRESULT) -> (IUnknown, *const AtomicUsize) {
        let boxed = Box::new(MockInitWithWindow {
            vtable: &MOCK_IIWW_VTABLE,
            refs: AtomicU32::new(1),
            last_hwnd: AtomicUsize::new(usize::MAX),
            next_hr: next_hr.0,
        });
        let raw = Box::into_raw(boxed);
        let last_hwnd_ptr = unsafe { std::ptr::addr_of!((*raw).last_hwnd) };
        let unknown = unsafe { IUnknown::from_raw(raw.cast()) };
        (unknown, last_hwnd_ptr)
    }

    #[test]
    fn initialize_with_window_forwards_exact_hwnd_bits_and_propagates_hresult() {
        let (mock, last_hwnd_ptr) = create_mock_init_with_window(S_OK);
        #[cfg(target_pointer_width = "64")]
        let sample_hwnd: usize = 0x0000_0001_0001_2345;
        #[cfg(target_pointer_width = "32")]
        let sample_hwnd: usize = 0x8001_2345;
        initialize_with_window(&mock, sample_hwnd).expect("mock Initialize should succeed");
        assert_eq!(
            unsafe { (*last_hwnd_ptr).load(Ordering::SeqCst) },
            sample_hwnd
        );

        initialize_with_window(&mock, 0).expect("mock Initialize(0) should forward NULL");
        assert_eq!(unsafe { (*last_hwnd_ptr).load(Ordering::SeqCst) }, 0);

        let (failing, _) = create_mock_init_with_window(E_HANDLE);
        let err = initialize_with_window(&failing, 0x1234).unwrap_err();
        assert_eq!(err.code(), E_HANDLE);
    }

    #[test]
    fn initialize_with_window_works_on_stock_windows_file_open_picker_and_rejects_uri() {
        crate::ensure_winrt_apartment().expect("implicit MTA");

        // Windows.Foundation.Uri does not implement IInitializeWithWindow -> E_NOINTERFACE.
        let uri = Uri::CreateUri(h!("https://example.com")).expect("create Uri");
        let uri_unk: IUnknown = uri.cast().expect("cast Uri to IUnknown");
        let err = initialize_with_window(&uri_unk, 0x10000).unwrap_err();
        assert_eq!(err.code(), E_NOINTERFACE);

        // Windows.Storage.Pickers.FileOpenPicker implements IInitializeWithWindow on stock Windows.
        let factory =
            crate::ro_get_activation_factory_2(h!("Windows.Storage.Pickers.FileOpenPicker"))
                .expect("activate FileOpenPicker factory");
        let af: windows::Win32::System::WinRT::IActivationFactory = factory
            .as_object()
            .expect("factory object")
            .cast()
            .expect("cast to IActivationFactory");
        let picker = unsafe { af.ActivateInstance() }.expect("activate FileOpenPicker");
        let picker_unk: IUnknown = picker.cast().expect("FileOpenPicker IUnknown");
        initialize_with_window(&picker_unk, 0).expect("FileOpenPicker Initialize(NULL)");
        initialize_with_window(&picker_unk, 0x0001_0000).expect("FileOpenPicker Initialize(hwnd)");
    }

    // =========================================================================
    // F10: Microsoft.UI.Interop tests (injectable ABI table + live uninitialized)
    // =========================================================================

    unsafe extern "system" fn mock_handle_to_id(
        handle: *mut c_void,
        out_id: *mut AbiInteropId,
    ) -> HRESULT {
        if out_id.is_null() {
            return E_INVALIDARG;
        }
        // Matches observed FrameworkUdk 32-bit sign-extension (HandleToLong).
        let value = (handle as isize as i32 as i64) as u64;
        unsafe { *out_id = AbiInteropId { value } };
        S_OK
    }

    unsafe extern "system" fn mock_id_to_handle(
        id: AbiInteropId,
        out_handle: *mut *mut c_void,
    ) -> HRESULT {
        if out_handle.is_null() {
            return E_INVALIDARG;
        }
        // Matches observed FrameworkUdk 32-bit truncation + sign-extension (LongToHandle).
        let handle = (id.value as i32 as isize) as *mut c_void;
        unsafe { *out_handle = handle };
        S_OK
    }

    unsafe extern "system" fn mock_hwnd_to_id(hwnd: HWND, out_id: *mut AbiInteropId) -> HRESULT {
        unsafe { mock_handle_to_id(hwnd.0, out_id) }
    }

    unsafe extern "system" fn mock_id_to_hwnd(id: AbiInteropId, out_hwnd: *mut HWND) -> HRESULT {
        unsafe { mock_id_to_handle(id, out_hwnd.cast()) }
    }

    unsafe extern "system" fn mock_hmon_to_id(
        hmon: HMONITOR,
        out_id: *mut AbiInteropId,
    ) -> HRESULT {
        unsafe { mock_handle_to_id(hmon.0, out_id) }
    }

    unsafe extern "system" fn mock_id_to_hmon(
        id: AbiInteropId,
        out_hmon: *mut HMONITOR,
    ) -> HRESULT {
        unsafe { mock_id_to_handle(id, out_hmon.cast()) }
    }

    unsafe extern "system" fn mock_hicon_to_id(hicon: HICON, out_id: *mut AbiInteropId) -> HRESULT {
        unsafe { mock_handle_to_id(hicon.0, out_id) }
    }

    unsafe extern "system" fn mock_id_to_hicon(id: AbiInteropId, out_hicon: *mut HICON) -> HRESULT {
        unsafe { mock_id_to_handle(id, out_hicon.cast()) }
    }

    unsafe extern "system" fn mock_fail_to_id(_: HWND, _: *mut AbiInteropId) -> HRESULT {
        E_HANDLE
    }

    unsafe extern "system" fn mock_fail_from_id(_: AbiInteropId, _: *mut HWND) -> HRESULT {
        E_INVALIDARG
    }

    fn mock_udk_table() -> FrameworkUdkTable {
        FrameworkUdkTable {
            get_window_id_from_window: mock_hwnd_to_id,
            get_window_from_window_id: mock_id_to_hwnd,
            get_display_id_from_monitor: mock_hmon_to_id,
            get_monitor_from_display_id: mock_id_to_hmon,
            get_icon_id_from_icon: mock_hicon_to_id,
            get_icon_from_icon_id: mock_id_to_hicon,
        }
    }

    #[test]
    fn framework_udk_table_converts_all_six_handle_and_id_pairs() {
        let table = mock_udk_table();

        // Standard positive handle round-trip
        assert_eq!(
            get_window_id_from_window_with(&table, 0x1000c).unwrap(),
            0x1000c
        );
        assert_eq!(
            get_window_from_window_id_with(&table, 0x1000c).unwrap(),
            0x1000c
        );
        assert_eq!(
            get_display_id_from_monitor_with(&table, 0x10001).unwrap(),
            0x10001
        );
        assert_eq!(
            get_monitor_from_display_id_with(&table, 0x10001).unwrap(),
            0x10001
        );
        assert_eq!(
            get_icon_id_from_icon_with(&table, 0x1002b).unwrap(),
            0x1002b
        );
        assert_eq!(
            get_icon_from_icon_id_with(&table, 0x1002b).unwrap(),
            0x1002b
        );

        // Null / zero handles
        assert_eq!(get_window_id_from_window_with(&table, 0).unwrap(), 0);
        assert_eq!(get_window_from_window_id_with(&table, 0).unwrap(), 0);
        assert_eq!(get_display_id_from_monitor_with(&table, 0).unwrap(), 0);
        assert_eq!(get_monitor_from_display_id_with(&table, 0).unwrap(), 0);
        assert_eq!(get_icon_id_from_icon_with(&table, 0).unwrap(), 0);
        assert_eq!(get_icon_from_icon_id_with(&table, 0).unwrap(), 0);

        // Sign-extension behavior for bit-31 set handles
        assert_eq!(
            get_window_id_from_window_with(&table, 0x8000_0000).unwrap(),
            0xFFFF_FFFF_8000_0000
        );
        let expected_neg_handle = (0x8000_0000_u32 as i32 as isize) as usize;
        assert_eq!(
            get_window_from_window_id_with(&table, 0xFFFF_FFFF_8000_0000).unwrap(),
            expected_neg_handle
        );
        assert_eq!(
            get_monitor_from_display_id_with(&table, 0x0001_0000_0001_0001).unwrap(),
            0x10001
        );
        assert_eq!(
            get_icon_from_icon_id_with(&table, 0x0001_0000_0001_002b).unwrap(),
            0x1002b
        );
    }

    #[test]
    fn framework_udk_table_propagates_hresult_failures() {
        let mut table = mock_udk_table();
        table.get_window_id_from_window = mock_fail_to_id;
        table.get_window_from_window_id = mock_fail_from_id;

        assert_eq!(
            get_window_id_from_window_with(&table, 0x1234)
                .unwrap_err()
                .code(),
            E_HANDLE
        );
        assert_eq!(
            get_window_from_window_id_with(&table, 0x1234)
                .unwrap_err()
                .code(),
            E_INVALIDARG
        );
    }

    #[test]
    fn framework_udk_cache_refuses_stale_publication_during_and_across_teardown() {
        // Isolated cache instance avoids racing with parallel live tests on global state.
        let cache = Mutex::new(FrameworkUdkCacheState::new());
        let load_count = AtomicUsize::new(0);

        // Case 1: Teardown begins and completes while a cold load is in flight.
        let first = acquire_framework_udk_in(&cache, || {
            load_count.fetch_add(1, Ordering::SeqCst);
            let teardown = begin_framework_udk_teardown_in(&cache);
            drop(teardown);
            Ok(Arc::new(FrameworkUdkInterop {
                _module: None,
                table: mock_udk_table(),
            }))
        })
        .expect("in-flight cold load still returns its own Arc");
        assert_eq!(
            get_window_id_from_window_with(&first.table, 0x1000c).unwrap(),
            0x1000c
        );
        assert!(cache.lock().unwrap().cached.is_none());

        // Case 2: Cold load starts AND finishes while the teardown guard is held
        // (simulating a load between pre-shutdown invalidation and MddBootstrapShutdown return).
        {
            let _teardown = begin_framework_udk_teardown_in(&cache);
            let during = acquire_framework_udk_in(&cache, || {
                load_count.fetch_add(1, Ordering::SeqCst);
                Ok(Arc::new(FrameworkUdkInterop {
                    _module: None,
                    table: mock_udk_table(),
                }))
            })
            .expect("load during teardown still returns its own Arc");
            assert_eq!(
                get_window_id_from_window_with(&during.table, 0x1000c).unwrap(),
                0x1000c
            );
            assert!(cache.lock().unwrap().cached.is_none());
        }
        assert!(cache.lock().unwrap().cached.is_none());
        assert_eq!(cache.lock().unwrap().active_shutdowns, 0);

        // Case 3: Once teardown completes, a fresh load populates the cache and is reused.
        let second = acquire_framework_udk_in(&cache, || {
            load_count.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(FrameworkUdkInterop {
                _module: None,
                table: mock_udk_table(),
            }))
        })
        .expect("fresh load succeeds and populates cache");
        assert_eq!(load_count.load(Ordering::SeqCst), 3);
        assert!(cache.lock().unwrap().cached.is_some());

        let third = acquire_framework_udk_in(&cache, || {
            load_count.fetch_add(1, Ordering::SeqCst);
            unreachable!("should hit cache");
        })
        .expect("cached lookup succeeds");
        assert!(Arc::ptr_eq(&second, &third));
        assert_eq!(load_count.load(Ordering::SeqCst), 3);

        // Teardown evicts the cached entry cleanly.
        drop(begin_framework_udk_teardown_in(&cache));
        assert!(cache.lock().unwrap().cached.is_none());
    }

    #[test]
    fn live_interop_fails_closed_with_mod_not_found_when_winappsdk_uninitialized() {
        let err = get_window_id_from_window(0x1000c).unwrap_err();
        assert_eq!(err.code(), HRESULT::from_win32(ERROR_MOD_NOT_FOUND.0));
        assert!(
            err.message()
                .contains("Microsoft.Internal.FrameworkUdk.dll"),
            "unexpected error message: {}",
            err.message()
        );
        // Failed load must not poison retry attempts.
        let err2 = get_icon_from_icon_id(0x1002b).unwrap_err();
        assert_eq!(err2.code(), HRESULT::from_win32(ERROR_MOD_NOT_FOUND.0));
    }
}
