// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Immutable call plans for flat Win32 exports.
//!
//! This module deliberately has its own ABI vocabulary. WinRT and Classic COM
//! types do not participate in flat export planning.

use core::ffi::c_void;
use std::ffi::CStr;
#[cfg(not(all(windows, target_pointer_width = "32")))]
use std::ffi::CString;
#[cfg(all(test, not(all(windows, target_pointer_width = "32"))))]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use libffi::middle::Type as FfiType;
use libffi::middle::{Arg, Cif, Ret, arg};
use windows::Win32::Foundation::{
    CloseHandle, FreeLibrary, GetLastError, HANDLE, HLOCAL, HMODULE, LocalFree, SetLastError,
};
use windows::Win32::Security::Credentials::CredFree;
use windows::Win32::Storage::FileSystem::FindClose;
use windows::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
use windows::Win32::System::Registry::{HKEY, RegCloseKey};
use windows::Win32::System::Services::{CloseServiceHandle, SC_HANDLE};
use windows_core::HRESULT;

use crate::abi::{AbiType, AbiValue};
#[cfg(not(all(windows, target_pointer_width = "32")))]
use crate::native_call::system_cif;
use crate::result::{Error, Result};

#[path = "win32_aggregate.rs"]
mod aggregate;
pub use aggregate::{
    AggregateResultField, NativeAggregateBuffer, NativeAggregateLease, NativeAggregatePointerLayout,
};

#[path = "win32_contract.rs"]
mod contract;
pub use contract::{
    CallContract, Condition, Delivery, InputPredicate, OutputAction, OutputRule, ResourceEffect,
    ResultContract, ResultOverride, ResultOwnership, ResultPolicy, ResultTarget,
};

#[path = "win32_resource.rs"]
mod resource;
pub use resource::{
    FileCapability, OwnedResource, OwnedResourceAsyncLease, OwnedResourceLease, ResourceAccess,
};

#[path = "win32_result_cleanup.rs"]
mod result_cleanup;
use result_cleanup::ResultOwners;
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub use result_cleanup::test_cleanup_failure_plan;
pub use result_cleanup::{CallError, CleanupFailure};

#[doc(hidden)]
#[path = "win32_module.rs"]
pub mod module;
use module::SystemModule;
#[path = "win32_clipboard.rs"]
mod clipboard;
#[path = "win32_dpapi.rs"]
mod dpapi;
pub use dpapi::{DpapiScope, DpapiUnprotectResult, protect_data, unprotect_data};
#[path = "win32_enum.rs"]
pub mod enumeration;
#[path = "win32_gdi.rs"]
mod gdi;
pub use gdi::{BitmapBgra, BitmapDc, SelectedBitmap, read_bitmap_bgra, select_bitmap};
#[path = "win32_message_window.rs"]
pub mod message_window;
pub use clipboard::{clear_clipboard, read_clipboard_text, write_clipboard_text};
#[cfg(not(all(windows, target_pointer_width = "32")))]
use module::is_bare_system_module_name;

#[path = "win32_io.rs"]
pub mod io;

#[path = "win32_subsystem.rs"]
pub mod subsystem;

#[path = "win32_descriptor.rs"]
pub mod descriptor;

const E_FAIL: HRESULT = HRESULT(0x80004005u32 as i32);
const E_INVALIDARG: HRESULT = HRESULT(0x80070057u32 as i32);
#[cfg(all(windows, target_pointer_width = "32"))]
const E_NOTIMPL: HRESULT = HRESULT(0x80004001u32 as i32);
pub const MAX_NATIVE_AGGREGATE_SIZE: usize = 16 * 1024 * 1024;

windows_link::link!("kernel32.dll" "system" "GlobalFree" fn global_free_raw(hmem: *mut c_void) -> *mut c_void);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Type {
    Bool32,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
    Pointer,
    FunctionPointer,
    Handle,
    OwnedWideString,
    OwnedAnsiString,
}

#[derive(Debug, Clone)]
pub struct NativeAggregateLayout {
    identity: String,
    size: usize,
    alignment: usize,
    ffi_type: FfiType,
}

// Safety: `NativeAggregateLayout` owns an immutable libffi `ffi_type` graph
// validated against a prepared probe CIF before publication. All operations
// (`PartialEq`, `Debug`, and `libffi_type()` deep-cloning via `ffi_type_clone`)
// treat the graph as strictly read-only.
unsafe impl Send for NativeAggregateLayout {}
unsafe impl Sync for NativeAggregateLayout {}

impl PartialEq for NativeAggregateLayout {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity
            && self.size == other.size
            && self.alignment == other.alignment
            && unsafe { same_ffi_type(self.ffi_type.as_raw_ptr(), other.ffi_type.as_raw_ptr()) }
    }
}

impl Eq for NativeAggregateLayout {}

unsafe fn same_ffi_type(
    left: *const libffi_sys::ffi_type,
    right: *const libffi_sys::ffi_type,
) -> bool {
    if left == right {
        return true;
    }
    let (left, right) = unsafe { (&*left, &*right) };
    if left.type_ != right.type_ {
        return false;
    }
    if left.type_ as u32 != libffi::low::type_tag::STRUCT as u32 {
        return left.size == right.size && left.alignment == right.alignment;
    }
    // Aggregate size/alignment can be uncached in a cloned type graph. The
    // complete element graph defines its ABI; the outer layout is validated
    // against a prepared CIF before publication.
    let (mut left, mut right) = (left.elements, right.elements);
    loop {
        let (left_child, right_child) = unsafe { (*left, *right) };
        if left_child.is_null() || right_child.is_null() {
            return left_child == right_child;
        }
        if !unsafe { same_ffi_type(left_child, right_child) } {
            return false;
        }
        (left, right) = unsafe { (left.add(1), right.add(1)) };
    }
}

impl NativeAggregateLayout {
    pub fn new(
        identity: impl Into<String>,
        size: usize,
        alignment: usize,
        ffi_type: FfiType,
    ) -> Result<Arc<Self>> {
        let identity = identity.into();
        if identity.trim().is_empty()
            || size == 0
            || alignment == 0
            || !alignment.is_power_of_two()
            || size % alignment != 0
            || alignment > 8
            || size > MAX_NATIVE_AGGREGATE_SIZE
        {
            return Err(invalid_argument("invalid native aggregate call layout"));
        }
        let raw = unsafe { &*ffi_type.as_raw_ptr() };
        if raw.type_ as u32 != libffi::low::type_tag::STRUCT as u32
            || raw.elements.is_null()
            || unsafe { (*raw.elements).is_null() }
        {
            return Err(invalid_argument(
                "native aggregate requires a nonempty libffi struct",
            ));
        }
        let probe = Cif::new(Vec::new(), ffi_type.clone());
        let actual = unsafe { &*(*probe.as_raw_ptr()).rtype };
        if actual.size != size || usize::from(actual.alignment) != alignment {
            return Err(invalid_argument(
                "native aggregate layout disagrees with the target ABI",
            ));
        }
        Ok(Arc::new(Self {
            identity,
            size,
            alignment,
            ffi_type,
        }))
    }

    pub fn identity(&self) -> &str {
        &self.identity
    }

    pub const fn size(&self) -> usize {
        self.size
    }

    #[cfg(not(all(windows, target_pointer_width = "32")))]
    fn libffi_type(&self) -> FfiType {
        self.ffi_type.clone()
    }
}

impl Type {
    fn abi_type(self) -> AbiType {
        match self {
            Self::Bool32 | Self::I32 => AbiType::I32,
            Self::I8 => AbiType::I8,
            Self::U8 => AbiType::U8,
            Self::I16 => AbiType::I16,
            Self::U16 => AbiType::U16,
            Self::U32 => AbiType::U32,
            Self::I64 => AbiType::I64,
            Self::U64 => AbiType::U64,
            Self::F32 => AbiType::F32,
            Self::F64 => AbiType::F64,
            Self::Pointer
            | Self::FunctionPointer
            | Self::Handle
            | Self::OwnedWideString
            | Self::OwnedAnsiString => AbiType::Ptr,
        }
    }

    pub const fn is_owned_string(self) -> bool {
        matches!(self, Self::OwnedWideString | Self::OwnedAnsiString)
    }

    #[cfg(not(all(windows, target_pointer_width = "32")))]
    fn is_pointer_like(self) -> bool {
        matches!(
            self,
            Self::Pointer
                | Self::FunctionPointer
                | Self::Handle
                | Self::OwnedWideString
                | Self::OwnedAnsiString
        )
    }

    fn default_abi_value(self) -> AbiValue {
        self.abi_type().default_value()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    In,
    Out,
    InOut,
}

impl Direction {
    #[cfg(not(all(windows, target_pointer_width = "32")))]
    fn is_input(self) -> bool {
        matches!(self, Self::In | Self::InOut)
    }

    fn is_output(self) -> bool {
        matches!(self, Self::Out | Self::InOut)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cleanup {
    None,
    CloseHandle,
    RegCloseKey,
    LocalFree,
    GlobalFree,
    FreeLibrary,
    CloseServiceHandle,
    CoTaskMemFree,
    CredFree,
    CloseSocket,
    FindClose,
    DestroyWindow,
    DestroyIcon,
    DestroyMenu,
    DeleteObject,
    DeleteDC,
    CertCloseStore,
    UnmapViewOfFile,
    NetApiBufferFree,
    GdipDeleteGraphics,
    GdipDisposeImage,
    GdipDeletePen,
    GdipDeleteBrush,
    GdipDeletePath,
    GdipDeletePathIter,
    GdipDeleteMatrix,
    GdipDeleteRegion,
    GdipDeleteFont,
    GdipDeleteFontFamily,
    GdipDeleteStringFormat,
    GdipDisposeImageAttributes,
    GdipDeleteCustomLineCap,
    GdipDeleteCachedBitmap,
    GdipDeleteEffect,
}

#[derive(Clone, Copy)]
struct WinsockCleanupApi {
    closesocket: unsafe extern "system" fn(usize) -> i32,
    wsa_get_last_error: unsafe extern "system" fn() -> i32,
}

type BoolHandleCleanupFn = unsafe extern "system" fn(*mut c_void) -> i32;
type CertCloseStoreFn = unsafe extern "system" fn(*mut c_void, u32) -> i32;
type NetApiBufferFreeFn = unsafe extern "system" fn(*mut c_void) -> u32;
type GdiPlusCleanupFn = unsafe extern "system" fn(*mut c_void) -> i32;

fn to_windows_error(error: Error) -> windows_core::Error {
    match error {
        Error::WindowsError(err) => err,
        other => windows_core::Error::new(E_FAIL, other.message()),
    }
}

fn win32_failure(fallback: &str) -> windows_core::Error {
    let code = unsafe { GetLastError().0 };
    if code != 0 {
        windows_core::Error::from_hresult(hresult_from_win32(code))
    } else {
        windows_core::Error::new(E_FAIL, fallback)
    }
}

fn resolve_cached<T: Copy>(
    cache: &OnceLock<T>,
    load: impl FnOnce() -> windows_core::Result<T>,
) -> windows_core::Result<T> {
    if let Some(value) = cache.get() {
        return Ok(*value);
    }
    let saved_last_error = unsafe { GetLastError() };
    let loaded = load()?;
    let published = *cache.get_or_init(|| loaded);
    unsafe { SetLastError(saved_last_error) };
    Ok(published)
}

fn resolve_single_export<T: Copy>(
    cache: &OnceLock<T>,
    dll: &str,
    export: &CStr,
    cast: unsafe fn(*mut c_void) -> T,
) -> windows_core::Result<T> {
    resolve_cached(cache, || {
        let module = unsafe { SystemModule::cached(dll) }.map_err(to_windows_error)?;
        let address = module.export(export).map_err(to_windows_error)?;
        Ok(unsafe { cast(address) })
    })
}

fn resolve_winsock_cleanup() -> windows_core::Result<WinsockCleanupApi> {
    static API: OnceLock<WinsockCleanupApi> = OnceLock::new();
    resolve_cached(&API, || {
        let module = unsafe { SystemModule::cached("ws2_32.dll") }.map_err(to_windows_error)?;
        let closesocket = module.export(c"closesocket").map_err(to_windows_error)?;
        let wsa_get_last_error = module
            .export(c"WSAGetLastError")
            .map_err(to_windows_error)?;
        Ok(WinsockCleanupApi {
            closesocket: unsafe { std::mem::transmute(closesocket) },
            wsa_get_last_error: unsafe { std::mem::transmute(wsa_get_last_error) },
        })
    })
}

fn resolve_destroy_window() -> windows_core::Result<BoolHandleCleanupFn> {
    static API: OnceLock<BoolHandleCleanupFn> = OnceLock::new();
    resolve_single_export(&API, "user32.dll", c"DestroyWindow", |ptr| unsafe {
        std::mem::transmute(ptr)
    })
}

fn resolve_destroy_icon() -> windows_core::Result<BoolHandleCleanupFn> {
    static API: OnceLock<BoolHandleCleanupFn> = OnceLock::new();
    resolve_single_export(&API, "user32.dll", c"DestroyIcon", |ptr| unsafe {
        std::mem::transmute(ptr)
    })
}

/// Load a private icon. The path is UTF-16 without a trailing terminator.
pub fn load_icon_from_file(path: &[u16], width: i32, height: i32) -> Result<Arc<OwnedResource>> {
    use windows::Win32::UI::WindowsAndMessaging::{IMAGE_ICON, LR_DEFAULTSIZE, LR_LOADFROMFILE};
    if path.is_empty() || path.contains(&0) || width < 0 || height < 0 {
        return Err(invalid_argument(
            "expected a nonempty NUL-free icon path and nonnegative dimensions",
        ));
    }
    type LoadImage =
        unsafe extern "system" fn(*mut c_void, *const u16, u32, i32, i32, u32) -> *mut c_void;
    static LOAD: OnceLock<LoadImage> = OnceLock::new();
    Cleanup::DestroyIcon
        .resolve()
        .map_err(Error::WindowsError)?;
    let load = resolve_single_export(&LOAD, "user32.dll", c"LoadImageW", |ptr| unsafe {
        std::mem::transmute(ptr)
    })
    .map_err(Error::WindowsError)?;
    let mut flags = LR_LOADFROMFILE;
    if width == 0 && height == 0 {
        flags |= LR_DEFAULTSIZE;
    }
    let path: Vec<_> = path.iter().copied().chain([0]).collect();
    let icon = unsafe {
        SetLastError(Default::default());
        load(
            std::ptr::null_mut(),
            path.as_ptr(),
            IMAGE_ICON.0,
            width,
            height,
            flags.0,
        )
    };
    if icon.is_null() {
        return Err(Error::WindowsError(win32_failure(
            "LoadImageW failed to load icon from file",
        )));
    }
    // LR_SHARED is deliberately absent: this call transfers one unique HICON.
    unsafe { OwnedResource::adopt(icon as usize, Cleanup::DestroyIcon) }
}

fn resolve_destroy_menu() -> windows_core::Result<BoolHandleCleanupFn> {
    static API: OnceLock<BoolHandleCleanupFn> = OnceLock::new();
    resolve_single_export(&API, "user32.dll", c"DestroyMenu", |ptr| unsafe {
        std::mem::transmute(ptr)
    })
}

fn resolve_delete_object() -> windows_core::Result<BoolHandleCleanupFn> {
    static API: OnceLock<BoolHandleCleanupFn> = OnceLock::new();
    resolve_single_export(&API, "gdi32.dll", c"DeleteObject", |ptr| unsafe {
        std::mem::transmute(ptr)
    })
}

fn resolve_delete_dc() -> windows_core::Result<BoolHandleCleanupFn> {
    static API: OnceLock<BoolHandleCleanupFn> = OnceLock::new();
    resolve_single_export(&API, "gdi32.dll", c"DeleteDC", |ptr| unsafe {
        std::mem::transmute(ptr)
    })
}

fn resolve_cert_close_store() -> windows_core::Result<CertCloseStoreFn> {
    static API: OnceLock<CertCloseStoreFn> = OnceLock::new();
    resolve_single_export(&API, "crypt32.dll", c"CertCloseStore", |ptr| unsafe {
        std::mem::transmute(ptr)
    })
}

fn resolve_net_api_buffer_free() -> windows_core::Result<NetApiBufferFreeFn> {
    static API: OnceLock<NetApiBufferFreeFn> = OnceLock::new();
    resolve_single_export(&API, "netapi32.dll", c"NetApiBufferFree", |ptr| unsafe {
        std::mem::transmute(ptr)
    })
}

fn resolve_gdiplus_cleanup(
    cleanup: Cleanup,
) -> windows_core::Result<(GdiPlusCleanupFn, &'static str)> {
    macro_rules! gdiplus_export {
        ($export:literal, $cstr:expr) => {{
            static API: OnceLock<GdiPlusCleanupFn> = OnceLock::new();
            resolve_single_export(&API, "gdiplus.dll", $cstr, |ptr| unsafe {
                std::mem::transmute(ptr)
            })
            .map(|func| (func, $export))
        }};
    }
    match cleanup {
        Cleanup::GdipDeleteGraphics => gdiplus_export!("GdipDeleteGraphics", c"GdipDeleteGraphics"),
        Cleanup::GdipDisposeImage => gdiplus_export!("GdipDisposeImage", c"GdipDisposeImage"),
        Cleanup::GdipDeletePen => gdiplus_export!("GdipDeletePen", c"GdipDeletePen"),
        Cleanup::GdipDeleteBrush => gdiplus_export!("GdipDeleteBrush", c"GdipDeleteBrush"),
        Cleanup::GdipDeletePath => gdiplus_export!("GdipDeletePath", c"GdipDeletePath"),
        Cleanup::GdipDeletePathIter => gdiplus_export!("GdipDeletePathIter", c"GdipDeletePathIter"),
        Cleanup::GdipDeleteMatrix => gdiplus_export!("GdipDeleteMatrix", c"GdipDeleteMatrix"),
        Cleanup::GdipDeleteRegion => gdiplus_export!("GdipDeleteRegion", c"GdipDeleteRegion"),
        Cleanup::GdipDeleteFont => gdiplus_export!("GdipDeleteFont", c"GdipDeleteFont"),
        Cleanup::GdipDeleteFontFamily => {
            gdiplus_export!("GdipDeleteFontFamily", c"GdipDeleteFontFamily")
        }
        Cleanup::GdipDeleteStringFormat => {
            gdiplus_export!("GdipDeleteStringFormat", c"GdipDeleteStringFormat")
        }
        Cleanup::GdipDisposeImageAttributes => {
            gdiplus_export!("GdipDisposeImageAttributes", c"GdipDisposeImageAttributes")
        }
        Cleanup::GdipDeleteCustomLineCap => {
            gdiplus_export!("GdipDeleteCustomLineCap", c"GdipDeleteCustomLineCap")
        }
        Cleanup::GdipDeleteCachedBitmap => {
            gdiplus_export!("GdipDeleteCachedBitmap", c"GdipDeleteCachedBitmap")
        }
        Cleanup::GdipDeleteEffect => gdiplus_export!("GdipDeleteEffect", c"GdipDeleteEffect"),
        _ => Err(windows_core::Error::new(
            E_INVALIDARG,
            "cleanup is not a GDI+ object destructor",
        )),
    }
}

impl Cleanup {
    pub const fn owns_resource(self) -> bool {
        !matches!(self, Self::None)
    }

    pub const fn requires_gdiplus_subsystem(self) -> bool {
        matches!(
            self,
            Self::GdipDeleteGraphics
                | Self::GdipDisposeImage
                | Self::GdipDeletePen
                | Self::GdipDeleteBrush
                | Self::GdipDeletePath
                | Self::GdipDeletePathIter
                | Self::GdipDeleteMatrix
                | Self::GdipDeleteRegion
                | Self::GdipDeleteFont
                | Self::GdipDeleteFontFamily
                | Self::GdipDeleteStringFormat
                | Self::GdipDisposeImageAttributes
                | Self::GdipDeleteCustomLineCap
                | Self::GdipDeleteCachedBitmap
                | Self::GdipDeleteEffect
        )
    }

    /// Returns whether `value` is a documented invalid handle/sentinel for this
    /// cleanup kind (`INVALID_SOCKET` = `usize::MAX` only for `CloseSocket`,
    /// where descriptor `0` is valid per Winsock docs; `0` and `usize::MAX`
    /// for `CloseHandle` and `FindClose`; `0` for all other cleanups).
    pub const fn is_invalid_sentinel(self, value: usize) -> bool {
        match self {
            Self::CloseSocket => value == usize::MAX,
            Self::CloseHandle | Self::FindClose => value == 0 || value == usize::MAX,
            _ => value == 0,
        }
    }

    /// Returns whether this cleanup requires execution on the OS thread that
    /// created or adopted the resource.
    pub const fn is_thread_affine(self) -> bool {
        matches!(self, Self::DestroyWindow)
    }

    /// Lazily resolves any optional System32 DLL export required by this
    /// cleanup contract via [`SystemModule`].
    pub fn resolve(self) -> windows_core::Result<()> {
        match self {
            Self::CloseSocket => resolve_winsock_cleanup().map(|_| ()),
            Self::DestroyWindow => resolve_destroy_window().map(|_| ()),
            Self::DestroyIcon => resolve_destroy_icon().map(|_| ()),
            Self::DestroyMenu => resolve_destroy_menu().map(|_| ()),
            Self::DeleteObject => resolve_delete_object().map(|_| ()),
            Self::DeleteDC => resolve_delete_dc().map(|_| ()),
            Self::CertCloseStore => resolve_cert_close_store().map(|_| ()),
            Self::NetApiBufferFree => resolve_net_api_buffer_free().map(|_| ()),
            c if c.requires_gdiplus_subsystem() => resolve_gdiplus_cleanup(c).map(|_| ()),
            Self::None
            | Self::CloseHandle
            | Self::RegCloseKey
            | Self::LocalFree
            | Self::GlobalFree
            | Self::FreeLibrary
            | Self::CloseServiceHandle
            | Self::CoTaskMemFree
            | Self::CredFree
            | Self::FindClose
            | Self::UnmapViewOfFile => Ok(()),
            _ => unreachable!("handled by requires_gdiplus_subsystem"),
        }
    }

    unsafe fn run(self, value: usize) -> windows_core::Result<()> {
        if self == Self::None || self.is_invalid_sentinel(value) {
            return Ok(());
        }
        let result = match self {
            Self::None => Ok(()),
            Self::CloseHandle => unsafe { CloseHandle(HANDLE(value as *mut c_void)) },
            Self::RegCloseKey => {
                let status = unsafe { RegCloseKey(HKEY(value as *mut c_void)) };
                if status.0 == 0 {
                    Ok(())
                } else {
                    Err(windows_core::Error::from_hresult(hresult_from_win32(
                        status.0 as u32,
                    )))
                }
            }
            Self::LocalFree => {
                let remaining = unsafe { LocalFree(Some(HLOCAL(value as *mut c_void))) };
                if remaining.is_invalid() {
                    Ok(())
                } else {
                    Err(win32_failure("LocalFree failed for an owned HLOCAL"))
                }
            }
            Self::GlobalFree => {
                let remaining = unsafe { global_free_raw(value as *mut c_void) };
                if remaining.is_null() {
                    Ok(())
                } else {
                    Err(win32_failure("GlobalFree failed for an owned HGLOBAL"))
                }
            }
            Self::FreeLibrary => unsafe { FreeLibrary(HMODULE(value as *mut c_void)) },
            Self::CloseServiceHandle => unsafe {
                CloseServiceHandle(SC_HANDLE(value as *mut c_void))
            },
            Self::CoTaskMemFree => {
                unsafe {
                    windows::Win32::System::Com::CoTaskMemFree(Some(value as *const c_void));
                }
                Ok(())
            }
            Self::CredFree => {
                unsafe { CredFree(value as *const c_void) };
                Ok(())
            }
            Self::CloseSocket => resolve_winsock_cleanup().and_then(|api| {
                if unsafe { (api.closesocket)(value) } == 0 {
                    Ok(())
                } else {
                    let code = unsafe { (api.wsa_get_last_error)() };
                    if code != 0 {
                        Err(windows_core::Error::from_hresult(hresult_from_win32(
                            code as u32,
                        )))
                    } else {
                        Err(windows_core::Error::new(
                            E_FAIL,
                            "closesocket failed for an owned SOCKET",
                        ))
                    }
                }
            }),
            Self::FindClose => unsafe { FindClose(HANDLE(value as *mut c_void)) }.map_err(|err| {
                if err.code().0 == 0 {
                    windows_core::Error::new(E_FAIL, "FindClose failed for an owned search HANDLE")
                } else {
                    err
                }
            }),
            Self::DestroyWindow => resolve_destroy_window().and_then(|destroy| {
                if unsafe { destroy(value as *mut c_void) } != 0 {
                    Ok(())
                } else {
                    Err(win32_failure("DestroyWindow failed for an owned HWND"))
                }
            }),
            Self::DestroyIcon => resolve_destroy_icon().and_then(|destroy| {
                if unsafe { destroy(value as *mut c_void) } != 0 {
                    Ok(())
                } else {
                    Err(win32_failure("DestroyIcon failed for an owned HICON"))
                }
            }),
            Self::DestroyMenu => resolve_destroy_menu().and_then(|destroy| {
                if unsafe { destroy(value as *mut c_void) } != 0 {
                    Ok(())
                } else {
                    Err(win32_failure("DestroyMenu failed for an owned HMENU"))
                }
            }),
            Self::DeleteObject => resolve_delete_object().and_then(|delete| {
                if unsafe { delete(value as *mut c_void) } != 0 {
                    Ok(())
                } else {
                    Err(win32_failure("DeleteObject failed for an owned GDI object"))
                }
            }),
            Self::DeleteDC => resolve_delete_dc().and_then(|delete| {
                if unsafe { delete(value as *mut c_void) } != 0 {
                    Ok(())
                } else {
                    Err(win32_failure("DeleteDC failed for an owned HDC"))
                }
            }),
            Self::CertCloseStore => resolve_cert_close_store().and_then(|close| {
                if unsafe { close(value as *mut c_void, 0) } != 0 {
                    Ok(())
                } else {
                    Err(win32_failure(
                        "CertCloseStore failed for an owned HCERTSTORE",
                    ))
                }
            }),
            Self::UnmapViewOfFile => unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: value as *mut c_void,
                })
            }
            .map_err(|err| {
                if err.code().0 == 0 {
                    windows_core::Error::new(
                        E_FAIL,
                        "UnmapViewOfFile failed for an owned mapped view",
                    )
                } else {
                    err
                }
            }),
            Self::NetApiBufferFree => resolve_net_api_buffer_free().and_then(|free| {
                let status = unsafe { free(value as *mut c_void) };
                if status == 0 {
                    Ok(())
                } else if status <= u32::from(u16::MAX) {
                    Err(windows_core::Error::from_hresult(hresult_from_win32(
                        status,
                    )))
                } else {
                    Err(windows_core::Error::new(
                        E_FAIL,
                        format!("NetApiBufferFree failed with status {status}"),
                    ))
                }
            }),
            gdiplus if gdiplus.requires_gdiplus_subsystem() => resolve_gdiplus_cleanup(gdiplus)
                .and_then(|(delete, label)| {
                    let status = unsafe { delete(value as *mut c_void) };
                    if status == 0 {
                        Ok(())
                    } else {
                        Err(windows_core::Error::new(
                            E_FAIL,
                            format!("{label} failed with GDI+ status {status}"),
                        ))
                    }
                }),
            _ => unreachable!("handled by requires_gdiplus_subsystem"),
        };
        #[cfg(test)]
        outcome_tests::record_cleanup(self, value, result.is_ok());
        result
    }
}

/// Releases a native resource whose cleanup contract was validated by a
/// semantic projection and whose ownership has not been adopted elsewhere.
pub unsafe fn cleanup_owned_resource(value: usize, cleanup: Cleanup) -> windows_core::Result<()> {
    unsafe { cleanup.run(value) }
}

fn hresult_from_win32(code: u32) -> HRESULT {
    if code == 0 {
        HRESULT(0)
    } else {
        HRESULT((0x80070000u32 | (code & 0xffff)) as i32)
    }
}

#[derive(Debug, Clone)]
pub enum Value {
    Bool(bool),
    I8(i8),
    U8(u8),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    F32(f32),
    F64(f64),
    Pointer(*mut c_void),
    FunctionPointer(usize),
    Handle(usize),
    Resource(Arc<OwnedResource>),
    /// Apartment-local owner is moved separately via `CallResult::take_com_object`.
    ComObject,
    AggregatePointer(Arc<NativeAggregateBuffer>),
    Aggregate {
        layout: Arc<NativeAggregateLayout>,
        pointer: *mut c_void,
    },
    OwnedAggregate {
        layout: Arc<NativeAggregateLayout>,
        bytes: Vec<u8>,
    },
    String(String),
    Null,
    Unavailable,
    Discarded,
}

// Values contain immutable layouts and opaque pointer bits. Calling through a
// pointer is unsafe and requires the caller to preserve its validity and
// synchronization; publishing a Value never dereferences it.
unsafe impl Send for Value {}
unsafe impl Sync for Value {}

impl Value {
    pub fn resource(&self) -> Option<&Arc<OwnedResource>> {
        match self {
            Self::Resource(value) => Some(value),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parameter {
    pub typ: Type,
    pub direction: Direction,
    pub nullable: bool,
    pub cleanup: Cleanup,
    pub consumes_resource: bool,
    pub resource_cleanup: Cleanup,
}

impl Parameter {
    pub const fn input(typ: Type, nullable: bool) -> Self {
        Self {
            typ,
            direction: Direction::In,
            nullable,
            cleanup: Cleanup::None,
            consumes_resource: false,
            resource_cleanup: Cleanup::None,
        }
    }

    pub const fn output(typ: Type, cleanup: Cleanup) -> Self {
        Self {
            typ,
            direction: Direction::Out,
            nullable: false,
            cleanup,
            consumes_resource: false,
            resource_cleanup: Cleanup::None,
        }
    }

    pub const fn input_output(typ: Type, nullable: bool, cleanup: Cleanup) -> Self {
        Self {
            typ,
            direction: Direction::InOut,
            nullable,
            cleanup,
            consumes_resource: false,
            resource_cleanup: Cleanup::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuccessRule {
    Always,
    ReturnZero,
    ReturnNonZero,
    ReturnNonNull,
    HResultSucceeded,
    SignedNonNegative,
    ReturnValidHandle,
    ReturnValidSocket,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallingConvention {
    System,
    Cdecl,
}

#[derive(Debug, Clone)]
pub struct CallPlanSpec {
    pub dll: String,
    pub entry_point: String,
    pub parameters: Vec<Parameter>,
    pub return_type: Option<Type>,
    pub return_cleanup: Cleanup,
    pub success_rule: SuccessRule,
    pub capture_last_error: bool,
    pub calling_convention: CallingConvention,
    pub parameter_aggregates: Vec<Option<Arc<NativeAggregateLayout>>>,
    pub return_aggregate: Option<Arc<NativeAggregateLayout>>,
}

const INLINE_WIN32_PARAMS: usize = 8;
const INLINE_WIN32_OUTPUTS: usize = 4;

/// Fixed-capacity stack buffer that spills to `Vec` only when `len > N`.
enum InlineSlice<T, const N: usize> {
    Inline { data: [T; N], len: usize },
    Heap(Vec<T>),
}

impl<T, const N: usize> InlineSlice<T, N> {
    #[inline]
    fn filled_with(len: usize, mut f: impl FnMut() -> T) -> Self {
        if len <= N {
            Self::Inline {
                data: std::array::from_fn(|_| f()),
                len,
            }
        } else {
            let mut vec = Vec::with_capacity(len);
            vec.resize_with(len, f);
            Self::Heap(vec)
        }
    }

    #[inline]
    fn as_slice(&self) -> &[T] {
        match self {
            Self::Inline { data, len } => &data[..*len],
            Self::Heap(vec) => vec.as_slice(),
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [T] {
        match self {
            Self::Inline { data, len } => &mut data[..*len],
            Self::Heap(vec) => vec.as_mut_slice(),
        }
    }
}

enum InlineWin32FfiArgs<'a> {
    Inline {
        data: [std::mem::MaybeUninit<Arg<'a>>; INLINE_WIN32_PARAMS],
        len: usize,
    },
    Heap(Vec<Arg<'a>>),
}

impl<'a> InlineWin32FfiArgs<'a> {
    #[inline]
    fn with_capacity(cap: usize) -> Self {
        if cap <= INLINE_WIN32_PARAMS {
            Self::Inline {
                data: [const { std::mem::MaybeUninit::uninit() }; INLINE_WIN32_PARAMS],
                len: 0,
            }
        } else {
            Self::Heap(Vec::with_capacity(cap))
        }
    }

    #[inline]
    fn push(&mut self, value: Arg<'a>) {
        match self {
            Self::Inline { data, len } => {
                data[*len].write(value);
                *len += 1;
            }
            Self::Heap(vec) => vec.push(value),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[Arg<'a>] {
        match self {
            Self::Inline { data, len } => unsafe {
                std::slice::from_raw_parts(data.as_ptr().cast::<Arg<'a>>(), *len)
            },
            Self::Heap(vec) => vec.as_slice(),
        }
    }
}

#[cfg(not(all(windows, target_pointer_width = "32")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectWin32Arity {
    Words(u8),
    OneF32,
    OneF64,
}

#[cfg(not(all(windows, target_pointer_width = "32")))]
#[derive(Debug, Clone, Copy)]
struct DirectWin32Output {
    #[cfg(test)]
    parameter_index: usize,
    typ: Type,
    on_success: ResultPolicy,
    on_failure: ResultPolicy,
    legacy_null_on_failure: bool,
}

#[cfg(not(all(windows, target_pointer_width = "32")))]
#[derive(Debug, Clone, Copy)]
struct DirectWin32Plan {
    arity: DirectWin32Arity,
    return_policies: Option<(ResultPolicy, ResultPolicy)>,
    legacy_null_return_on_failure: bool,
    output: Option<DirectWin32Output>,
}

#[derive(Debug)]
struct PlannedParameter {
    spec: Parameter,
    input_index: Option<usize>,
    output_index: Option<usize>,
}

#[derive(Debug)]
pub struct CallPlan {
    dll: String,
    entry_point: String,
    function: usize,
    parameters: Vec<PlannedParameter>,
    input_count: usize,
    output_count: usize,
    return_type: Option<Type>,
    success_rule: SuccessRule,
    capture_last_error: bool,
    calling_convention: CallingConvention,
    parameter_aggregates: Vec<Option<Arc<NativeAggregateLayout>>>,
    parameter_pointees: Vec<Option<Arc<NativeAggregatePointerLayout>>>,
    return_aggregate: Option<Arc<NativeAggregateLayout>>,
    contract: CallContract,
    factory_refiid: Option<(usize, windows_core::GUID)>,
    legacy_surface: contract::LegacySurface,
    has_resources: bool,
    has_aggregates: bool,
    has_overrides: bool,
    has_return_value_override: bool,
    owned_result_capacity: usize,
    #[cfg(not(all(windows, target_pointer_width = "32")))]
    direct_plan: Option<DirectWin32Plan>,
    cif: Cif,
}

// Safety: plans are completely built before publication and immutable
// afterwards. libffi reads the prepared CIF and type graph during ffi_call.
unsafe impl Send for CallPlan {}
unsafe impl Sync for CallPlan {}

#[derive(Debug)]
pub struct CallResult {
    pub return_value: Option<Value>,
    pub outputs: Vec<Value>,
    com_objects: Vec<Option<crate::ComObject>>,
    pub last_error: Option<u32>,
    pub succeeded: bool,
}

impl CallResult {
    /// Transfer a successful fixed-IID output exactly once. Keeping the owners
    /// here rather than in `Value` prevents sending them across apartments.
    pub fn take_com_object(&mut self, output_index: usize) -> Option<crate::ComObject> {
        self.com_objects.get_mut(output_index)?.take()
    }
}

struct NativeOutputs<'a> {
    values: InlineSlice<AbiValue, INLINE_WIN32_OUTPUTS>,
    parameters: &'a [PlannedParameter],
    initialized: bool,
    cleanup: InlineSlice<Cleanup, INLINE_WIN32_OUTPUTS>,
}

struct NativeReturn {
    value: Option<AbiValue>,
    cleanup: Cleanup,
}

impl Drop for NativeReturn {
    fn drop(&mut self) {
        if self.cleanup.owns_resource()
            && let Some(AbiValue::Pointer(pointer)) = self.value.take()
        {
            if let Err(error) = unsafe { self.cleanup.run(pointer as usize) } {
                crate::diagnostics::stderr_ln!("[dynwinrt] native return cleanup failed: {error}");
            }
        }
    }
}

impl Drop for NativeOutputs<'_> {
    fn drop(&mut self) {
        if !self.initialized {
            return;
        }
        let values = self.values.as_mut_slice();
        let cleanup = self.cleanup.as_slice();
        for parameter in self.parameters {
            if let Some(index) = parameter.output_index
                && cleanup[index].owns_resource()
                && let AbiValue::Pointer(pointer) = &mut values[index]
            {
                let value = std::mem::replace(pointer, std::ptr::null_mut());
                if let Err(error) = unsafe { cleanup[index].run(value as usize) } {
                    crate::diagnostics::stderr_ln!(
                        "[dynwinrt] native output cleanup failed: {error}"
                    );
                }
            }
        }
    }
}

impl CallPlan {
    /// # Safety
    ///
    /// The specification must exactly match the target export's native ABI.
    pub unsafe fn new(spec: CallPlanSpec) -> Result<Arc<Self>> {
        unsafe { Self::new_with_contract(spec, CallContract::default()) }
    }

    /// # Safety
    ///
    /// The ABI and versioned semantic descriptor must describe the native export exactly.
    pub unsafe fn new_with_descriptor(
        spec: CallPlanSpec,
        descriptor: Option<&str>,
    ) -> Result<Arc<Self>> {
        let contract = descriptor
            .map(CallContract::decode)
            .transpose()
            .map_err(|error| invalid_argument(&error.to_string()))?
            .unwrap_or_default();
        unsafe { Self::new_with_contract(spec, contract) }
    }

    /// # Safety
    ///
    /// Pointee layouts and result fields must match the native parameter contracts.
    pub unsafe fn new_with_described_pointees(
        spec: CallPlanSpec,
        descriptor: Option<&str>,
        pointees: Vec<Option<Arc<NativeAggregatePointerLayout>>>,
    ) -> Result<Arc<Self>> {
        let contract = descriptor
            .map(CallContract::decode)
            .transpose()
            .map_err(|error| invalid_argument(&error.to_string()))?
            .unwrap_or_default();
        unsafe { Self::new_with_contract_and_pointees(spec, contract, pointees) }
    }

    /// # Safety
    ///
    /// The ABI and semantic contract must both describe the native export exactly.
    pub unsafe fn new_with_contract(
        spec: CallPlanSpec,
        contract: CallContract,
    ) -> Result<Arc<Self>> {
        let pointees = vec![None; spec.parameters.len()];
        unsafe { Self::new_with_contract_and_pointees(spec, contract, pointees) }
    }

    /// # Safety
    ///
    /// The aggregate field layouts, validity and ownership must match the export.
    pub unsafe fn new_with_contract_and_pointees(
        spec: CallPlanSpec,
        contract: CallContract,
        pointees: Vec<Option<Arc<NativeAggregatePointerLayout>>>,
    ) -> Result<Arc<Self>> {
        #[cfg(all(windows, target_pointer_width = "32"))]
        {
            let _ = (spec, contract, pointees);
            return Err(not_implemented(
                "flat Win32 plans currently reject 32-bit targets because metadata calling conventions are not yet projected",
            ));
        }

        #[cfg(not(all(windows, target_pointer_width = "32")))]
        {
            validate_spec(&spec)?;
            if pointees.len() != spec.parameters.len()
                || pointees.iter().enumerate().any(|(index, layout)| {
                    layout.is_some()
                        && (spec.parameters[index].typ != Type::Pointer
                            || spec.parameters[index].direction != Direction::In
                            || spec.parameter_aggregates[index].is_some())
                })
            {
                return Err(invalid_argument(
                    "Aggregate pointee contracts require matching physical pointer inputs",
                ));
            }
            for result in &contract.results {
                if matches!(result.target, ResultTarget::AggregateField { .. })
                    && result
                        .policies()
                        .any(|policy| result_cleanup(*policy).is_thread_affine())
                {
                    return Err(invalid_argument(
                        "thread-affine callback-capable cleanups are not supported as owned native aggregate output fields",
                    ));
                }
            }
            let legacy_surface = contract::LegacySurface::new(&spec, &contract);
            let contract = contract::resolve_with_pointees(&spec, &contract, &pointees)?;
            let factory_refiid = contract::validate_com_factory(&spec, &contract, &pointees)?;
            spec.return_cleanup.resolve()?;
            for parameter in &spec.parameters {
                parameter.cleanup.resolve()?;
            }
            for layout in pointees.iter().flatten() {
                for field in layout.fields() {
                    if field.cleanup.is_thread_affine() {
                        return Err(invalid_argument(
                            "thread-affine callback-capable cleanups are not supported as owned native aggregate output fields",
                        ));
                    }
                    field.cleanup.resolve()?;
                }
            }
            for result in &contract.results {
                if matches!(result.target, ResultTarget::AggregateField { .. })
                    && result
                        .policies()
                        .any(|policy| result_cleanup(*policy).is_thread_affine())
                {
                    return Err(invalid_argument(
                        "thread-affine callback-capable cleanups are not supported as owned native aggregate output fields",
                    ));
                }
                for policy in result.policies() {
                    result_cleanup(*policy).resolve()?;
                }
                if let ResultTarget::Parameter { index } = result.target
                    && spec.parameters[index].typ.is_owned_string()
                {
                    let expected = spec.parameters[index].cleanup;
                    for policy in result.policies() {
                        if let ResultPolicy::Defined { ownership, .. } = policy {
                            match ownership {
                                ResultOwnership::Owned { cleanup }
                                    if Cleanup::from(*cleanup) == expected => {}
                                _ => {
                                    return Err(invalid_argument(
                                        "Owned Win32 string outputs require matching owned cleanup policies",
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            let module = unsafe { SystemModule::cached(&spec.dll) }?;
            let entry = CString::new(spec.entry_point.as_str())
                .map_err(|_| invalid_argument("invalid export name"))?;
            let function = module.export(&entry)? as usize;

            let mut input_count = 0;
            let mut output_count = 0;
            let parameters = spec
                .parameters
                .iter()
                .copied()
                .map(|parameter| {
                    let input_index = parameter.direction.is_input().then(|| {
                        let index = input_count;
                        input_count += 1;
                        index
                    });
                    let output_index = parameter.direction.is_output().then(|| {
                        let index = output_count;
                        output_count += 1;
                        index
                    });
                    PlannedParameter {
                        spec: parameter,
                        input_index,
                        output_index,
                    }
                })
                .collect::<Vec<_>>();
            if spec.parameter_aggregates.len() != parameters.len() {
                return Err(invalid_argument(
                    "flat Win32 aggregate descriptor count must match native parameters",
                ));
            }
            let argument_types = parameters
                .iter()
                .enumerate()
                .map(|(index, parameter)| {
                    if parameter.spec.direction.is_output() {
                        FfiType::pointer()
                    } else if let Some(layout) = &spec.parameter_aggregates[index] {
                        layout.libffi_type()
                    } else {
                        parameter.spec.typ.abi_type().libffi_type()
                    }
                })
                .collect::<Vec<_>>();
            let return_ffi_type = spec.return_aggregate.as_ref().map_or_else(
                || {
                    spec.return_type
                        .map_or_else(FfiType::void, |typ| typ.abi_type().libffi_type())
                },
                |layout| layout.libffi_type(),
            );
            let cif = match spec.calling_convention {
                CallingConvention::System => system_cif(argument_types, return_ffi_type),
                CallingConvention::Cdecl => Cif::new(argument_types, return_ffi_type),
            };
            let has_resources = parameters.iter().any(|parameter| {
                parameter.spec.consumes_resource || parameter.spec.resource_cleanup != Cleanup::None
            }) || !contract.resource_effects.is_empty();
            let has_aggregates = spec.parameter_aggregates.iter().any(Option::is_some)
                || pointees.iter().any(Option::is_some)
                || spec.return_aggregate.is_some();
            let has_overrides = contract
                .results
                .iter()
                .any(|result| !result.overrides.is_empty());
            let has_return_value_override = contract.results.iter().any(|result| {
                result
                    .overrides
                    .iter()
                    .any(|rule| rule.when.return_value.is_some())
            });
            let owned_result_capacity = contract
                .results
                .iter()
                .filter(|result| {
                    !matches!(result.target, ResultTarget::AggregateField { .. })
                        && result
                            .policies()
                            .any(|policy| result_cleanup(*policy).owns_resource())
                })
                .count();
            let direct_plan = build_direct_win32_plan(
                &parameters,
                output_count,
                spec.return_type,
                &contract,
                &legacy_surface,
                has_resources,
                has_aggregates,
                has_overrides,
                owned_result_capacity,
            );

            Ok(Arc::new(Self {
                dll: spec.dll,
                entry_point: spec.entry_point,
                function,
                parameters,
                input_count,
                output_count,
                return_type: spec.return_type,
                success_rule: spec.success_rule,
                capture_last_error: spec.capture_last_error,
                calling_convention: spec.calling_convention,
                parameter_aggregates: spec.parameter_aggregates,
                parameter_pointees: pointees,
                return_aggregate: spec.return_aggregate,
                contract,
                factory_refiid,
                legacy_surface,
                has_resources,
                has_aggregates,
                has_overrides,
                has_return_value_override,
                owned_result_capacity,
                direct_plan,
                cif,
            }))
        }
    }

    pub fn dll(&self) -> &str {
        &self.dll
    }

    pub fn entry_point(&self) -> &str {
        &self.entry_point
    }

    /// Recheck call-scoped borrows at dispatch: an input carrier can be reused
    /// with a different plan than the one that requested it.
    pub fn allows_subsystem_com_input(&self, index: usize) -> bool {
        index == 0
            && self.dll.eq_ignore_ascii_case("ole32.dll")
            && self.entry_point == "CoIsHandlerConnected"
            && self.input_count == 1
    }

    pub fn input_count(&self) -> usize {
        self.input_count
    }

    pub fn output_count(&self) -> usize {
        self.output_count
    }

    pub fn has_com_outputs(&self) -> bool {
        self.contract.results.iter().any(|result| {
            matches!(
                result.on_success,
                ResultPolicy::Defined {
                    ownership: ResultOwnership::OwnedCom { .. },
                    ..
                }
            )
        })
    }

    pub fn calling_convention(&self) -> CallingConvention {
        self.calling_convention
    }

    /// Whether any direct return or native out slot can own a cleanup resource.
    pub fn has_owned_result_cleanup(&self) -> bool {
        self.owned_result_capacity != 0
    }

    #[cfg(all(test, not(all(windows, target_pointer_width = "32"))))]
    pub(crate) fn recompute_fast_flags(&mut self) {
        self.has_resources = self.parameters.iter().any(|parameter| {
            parameter.spec.consumes_resource || parameter.spec.resource_cleanup != Cleanup::None
        }) || !self.contract.resource_effects.is_empty();
        self.has_aggregates = self.parameter_aggregates.iter().any(Option::is_some)
            || self.parameter_pointees.iter().any(Option::is_some)
            || self.return_aggregate.is_some();
        self.has_overrides = self
            .contract
            .results
            .iter()
            .any(|result| !result.overrides.is_empty());
        self.has_return_value_override = self.contract.results.iter().any(|result| {
            result
                .overrides
                .iter()
                .any(|rule| rule.when.return_value.is_some())
        });
        self.owned_result_capacity = self
            .contract
            .results
            .iter()
            .filter(|result| {
                !matches!(result.target, ResultTarget::AggregateField { .. })
                    && result
                        .policies()
                        .any(|policy| result_cleanup(*policy).owns_resource())
            })
            .count();
        self.direct_plan = build_direct_win32_plan(
            &self.parameters,
            self.output_count,
            self.return_type,
            &self.contract,
            &self.legacy_surface,
            self.has_resources,
            self.has_aggregates,
            self.has_overrides,
            self.owned_result_capacity,
        );
    }

    #[cfg(all(test, target_pointer_width = "64"))]
    pub(crate) fn uses_direct_fast_path(&self) -> bool {
        self.direct_plan.is_some()
    }

    /// Invokes the native function, retaining failed result cleanups in the
    /// returned `CallError` so callers can retry without adopting raw handles.
    ///
    /// # Safety
    ///
    /// Every pointer and aggregate argument must remain valid for the complete
    /// native call and satisfy the contract used to construct this plan.
    pub unsafe fn invoke(&self, args: &[Value]) -> std::result::Result<CallResult, CallError> {
        #[cfg(not(all(windows, target_pointer_width = "32")))]
        if let Some(direct) = self.direct_plan
            && args.len() == self.input_count
        {
            if args.is_empty()
                || !args
                    .iter()
                    .any(|value| matches!(value, Value::Resource(_) | Value::AggregatePointer(_)))
            {
                return unsafe { self.invoke_direct(direct, args) };
            }
        }
        let mut result_owners = ResultOwners::default();
        unsafe { self.invoke_inner(args, &mut result_owners) }
            .map_err(|error| result_owners.into_error(error))
    }

    #[cfg(not(all(windows, target_pointer_width = "32")))]
    #[inline]
    unsafe fn invoke_direct(
        &self,
        direct: DirectWin32Plan,
        args: &[Value],
    ) -> std::result::Result<CallResult, CallError> {
        #[cold]
        #[inline(never)]
        fn err(error: Error) -> CallError {
            ResultOwners::default().into_error(error)
        }

        let mut out_abi = AbiValue::Pointer(std::ptr::null_mut());
        let mut words = [std::ptr::null_mut::<c_void>(); 4];
        let mut f32_arg = 0.0f32;
        let mut f64_arg = 0.0f64;

        if !self.parameters.is_empty() {
            if let Some(output) = direct.output {
                out_abi = output.typ.default_abi_value();
            }
            for (index, parameter) in self.parameters.iter().enumerate() {
                if parameter.output_index.is_some() {
                    if parameter.spec.direction == Direction::InOut {
                        out_abi = value_to_abi(
                            parameter.spec.typ,
                            &args[parameter.input_index.expect("in/out input")],
                            parameter.spec.nullable,
                            Cleanup::None,
                            None,
                            None,
                        )
                        .map_err(err)?;
                    }
                    words[index] = out_abi.as_mut_out_ptr();
                } else {
                    let abi = value_to_abi(
                        parameter.spec.typ,
                        &args[parameter.input_index.expect("input parameter")],
                        parameter.spec.nullable,
                        Cleanup::None,
                        None,
                        None,
                    )
                    .map_err(err)?;
                    match direct.arity {
                        DirectWin32Arity::OneF32 => {
                            let AbiValue::F32(v) = abi else {
                                unreachable!("validated f32 direct Win32 input");
                            };
                            f32_arg = v;
                        }
                        DirectWin32Arity::OneF64 => {
                            let AbiValue::F64(v) = abi else {
                                unreachable!("validated f64 direct Win32 input");
                            };
                            f64_arg = v;
                        }
                        DirectWin32Arity::Words(_) => {
                            words[index] = abi_value_to_word(&abi);
                        }
                    }
                }
            }
        }

        let raw_return = unsafe {
            call_direct_win32_function(
                self.function,
                direct.arity,
                &words,
                f32_arg,
                f64_arg,
                self.return_type.map(Type::abi_type),
            )
        };
        let last_error = self.capture_last_error.then(|| unsafe { GetLastError().0 });
        let succeeded = if self.success_rule == SuccessRule::Always {
            true
        } else {
            success_matches(self.success_rule, raw_return.as_ref()).map_err(err)?
        };

        let mut return_value = match (self.return_type, direct.return_policies) {
            (Some(typ), Some((on_success, on_failure))) => {
                let policy = if succeeded { on_success } else { on_failure };
                match policy {
                    ResultPolicy::Undefined {} => Some(Value::Unavailable),
                    ResultPolicy::Defined { delivery, .. } => {
                        #[cfg(test)]
                        outcome_tests::check_result_decode(ResultTarget::Return {}).map_err(err)?;
                        let value = raw_return.ok_or_else(|| {
                            err(invalid_argument("Missing native return storage"))
                        })?;
                        if delivery == Delivery::Discard {
                            Some(Value::Discarded)
                        } else {
                            Some(decode_plain_value(typ, value).map_err(err)?)
                        }
                    }
                }
            }
            (None, None) => None,
            _ => {
                return Err(err(invalid_argument(
                    "flat Win32 call plan produced an inconsistent return value",
                )));
            }
        };
        if !succeeded && direct.legacy_null_return_on_failure {
            return_value = Some(Value::Handle(0));
        }

        let outputs = if let Some(out) = direct.output {
            let policy = if succeeded {
                out.on_success
            } else {
                out.on_failure
            };
            let decoded = match policy {
                ResultPolicy::Undefined {} => {
                    if !succeeded && out.legacy_null_on_failure {
                        Value::Handle(0)
                    } else {
                        Value::Unavailable
                    }
                }
                ResultPolicy::Defined { delivery, .. } => {
                    #[cfg(test)]
                    outcome_tests::check_result_decode(ResultTarget::Parameter {
                        index: out.parameter_index,
                    })
                    .map_err(err)?;
                    #[cfg(test)]
                    outcome_tests::record_output_decode(0);
                    let value = if delivery == Delivery::Discard {
                        Value::Discarded
                    } else {
                        decode_plain_value(out.typ, out_abi).map_err(err)?
                    };
                    if !succeeded && out.legacy_null_on_failure {
                        Value::Handle(0)
                    } else {
                        value
                    }
                }
            };
            vec![decoded]
        } else {
            Vec::new()
        };

        Ok(CallResult {
            return_value,
            outputs,
            com_objects: Vec::new(),
            last_error,
            succeeded,
        })
    }

    #[inline(never)]
    unsafe fn invoke_inner(
        &self,
        args: &[Value],
        result_owners: &mut ResultOwners,
    ) -> Result<CallResult> {
        if args.len() != self.input_count {
            return Err(invalid_argument(&format!(
                "{}!{} expects {} inputs, received {}",
                self.dll,
                self.entry_point,
                self.input_count,
                args.len()
            )));
        }
        let factory_refiid = self.factory_refiid;
        if let Some((index, _)) = factory_refiid
            && !matches!(args[index], Value::Pointer(pointer) if !pointer.is_null())
        {
            return Err(invalid_argument(
                "Factory REFIID requires a non-null pointer input",
            ));
        }
        let any_arg_resource = args.iter().any(|value| matches!(value, Value::Resource(_)));
        let any_arg_aggregate_ptr = args
            .iter()
            .any(|value| matches!(value, Value::AggregatePointer(_)));

        if self.has_resources {
            for effect in &self.contract.resource_effects {
                if let ResourceEffect::RetainParent {
                    parent_parameter, ..
                } = *effect
                {
                    let parent = &self.parameters[parent_parameter];
                    let index = parent.input_index.expect("validated parent input");
                    if !matches!(&args[index], Value::Resource(owner) if owner.cleanup() == parent.spec.resource_cleanup && !owner.is_closed())
                    {
                        return Err(invalid_argument(
                            "parent requires a matching managed Win32 resource that is not closed",
                        ));
                    }
                }
            }
            for parameter in &self.parameters {
                if !parameter.spec.consumes_resource {
                    continue;
                }
                let input_index = parameter
                    .input_index
                    .expect("consuming parameter is an input");
                let Value::Resource(resource) = &args[input_index] else {
                    return Err(invalid_argument(
                        "consuming Win32 parameters require a managed resource object",
                    ));
                };
                if resource.cleanup() != parameter.spec.resource_cleanup {
                    return Err(invalid_argument(
                        "managed Win32 resource cleanup kind does not match the consuming parameter",
                    ));
                }
            }
        }

        let mut input_resources = Vec::new();
        if any_arg_resource {
            input_resources = args
                .iter()
                .enumerate()
                .filter_map(|(index, value)| match value {
                    Value::Resource(resource) => Some((index, resource)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            input_resources.sort_by_key(|(_, resource)| Arc::as_ptr(resource) as usize);
            if input_resources
                .windows(2)
                .any(|pair| Arc::ptr_eq(pair[0].1, pair[1].1))
            {
                return Err(invalid_argument(
                    "the same managed Win32 resource cannot occupy multiple parameters in one call",
                ));
            }
        }

        // Declared before `aggregate_guards` so any retired retained/owned
        // resources drop strictly after every aggregate mutex is released.
        let mut retired_aggregate_resources: Vec<Arc<OwnedResource>> = Vec::new();
        let mut aggregate_by_arg = Vec::new();
        let mut aggregate_guards = Vec::new();
        if any_arg_aggregate_ptr || self.has_aggregates {
            let mut aggregate_inputs = args
                .iter()
                .enumerate()
                .filter_map(|(index, value)| {
                    if let Value::AggregatePointer(buffer) = value {
                        Some((index, buffer))
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>();
            aggregate_inputs.sort_by_key(|(_, buffer)| Arc::as_ptr(buffer) as usize);
            if aggregate_inputs
                .windows(2)
                .any(|pair| Arc::ptr_eq(pair[0].1, pair[1].1))
            {
                return Err(invalid_argument(
                    "the same native aggregate cannot occupy multiple parameters in one call",
                ));
            }
            aggregate_by_arg = vec![None; args.len()];
            aggregate_guards = Vec::with_capacity(aggregate_inputs.len());
            for (index, buffer) in aggregate_inputs {
                aggregate_by_arg[index] = Some(aggregate_guards.len());
                aggregate_guards.push(buffer.lock());
            }
            for (index, layout) in self.parameter_pointees.iter().enumerate() {
                let Some(layout) = layout else {
                    continue;
                };
                let input = self.parameters[index]
                    .input_index
                    .expect("validated pointee input");
                match &args[input] {
                    Value::AggregatePointer(buffer)
                        if buffer.layout().as_ref() == layout.as_ref() => {}
                    Value::Null if self.parameters[index].spec.nullable => {}
                    _ => {
                        return Err(invalid_argument(
                            "Native aggregate output requires matching managed caller storage",
                        ));
                    }
                }
            }
        }

        // Lock aggregate storage first, then one identity-ordered set of input,
        // aggregate-borrowed, and retiring owners so concurrent closes cannot
        // race native calls and duplicate borrows (e.g. stdout + stderr pipe)
        // share a single Borrow lease cleanly.
        struct PlannedResourceLock {
            arg_index: Option<usize>,
            resource: Arc<OwnedResource>,
            access: ResourceAccess,
        }
        let mut resources: Vec<PlannedResourceLock> = Vec::new();
        let mut resource_guard_by_arg = Vec::new();
        let mut resource_guards = Vec::new();
        if !input_resources.is_empty() || !aggregate_guards.is_empty() {
            for &(arg_index, resource) in &input_resources {
                let consumes_resource = self.parameters.iter().any(|parameter| {
                    parameter.input_index == Some(arg_index) && parameter.spec.consumes_resource
                });
                let changes_completion_modes =
                    self.parameters
                        .iter()
                        .enumerate()
                        .any(|(index, parameter)| {
                            parameter.input_index == Some(arg_index)
                                && self.contract.changes_resource(index)
                        });
                let access = if consumes_resource {
                    ResourceAccess::Consume
                } else if changes_completion_modes {
                    ResourceAccess::MutateState("file completion modes")
                } else if arg_index == 0
                    && resource.cleanup() == Cleanup::DeleteDC
                    && matches!(self.entry_point.as_str(), "SaveDC" | "RestoreDC")
                    && self.dll.eq_ignore_ascii_case("gdi32.dll")
                {
                    // Even older descriptors describe the DC as borrowed. Its
                    // state stack can capture or replace the scoped bitmap.
                    ResourceAccess::MutateState("GDI device context stack")
                } else {
                    ResourceAccess::Borrow
                };
                resources.push(PlannedResourceLock {
                    arg_index: Some(arg_index),
                    resource: Arc::clone(resource),
                    access,
                });
            }
            if !aggregate_guards.is_empty() {
                let mut pointee_guard_flags = vec![false; aggregate_guards.len()];
                if self.has_aggregates {
                    for (index, layout) in self.parameter_pointees.iter().enumerate() {
                        if layout.is_none() {
                            continue;
                        }
                        let input = self.parameters[index]
                            .input_index
                            .expect("validated aggregate input");
                        if let Some(guard) = aggregate_by_arg[input] {
                            pointee_guard_flags[guard] = true;
                        }
                    }
                }
                for (guard_index, guard) in aggregate_guards.iter().enumerate() {
                    for (_, resource) in guard.retained_resources() {
                        resources.push(PlannedResourceLock {
                            arg_index: None,
                            resource: Arc::clone(resource),
                            access: ResourceAccess::Borrow,
                        });
                    }
                    let owned_access = if pointee_guard_flags[guard_index] {
                        ResourceAccess::Consume
                    } else {
                        ResourceAccess::Borrow
                    };
                    for resource in guard.owned_resources() {
                        if owned_access == ResourceAccess::Consume {
                            let identity = Arc::as_ptr(resource) as usize;
                            if input_resources
                                .binary_search_by_key(&identity, |(_, owner)| {
                                    Arc::as_ptr(owner) as usize
                                })
                                .is_ok()
                            {
                                return Err(invalid_argument(
                                    "Cannot retire an aggregate output owner used as an input in the same call; take the field before reusing the output buffer",
                                ));
                            }
                        }
                        resources.push(PlannedResourceLock {
                            arg_index: None,
                            resource: Arc::clone(resource),
                            access: owned_access,
                        });
                    }
                }
            }
            if !resources.is_empty() {
                resources.sort_by_key(|entry| Arc::as_ptr(&entry.resource) as usize);
                let mut merged: Vec<PlannedResourceLock> = Vec::with_capacity(resources.len());
                for entry in resources {
                    if let Some(last) = merged.last_mut()
                        && Arc::ptr_eq(&last.resource, &entry.resource)
                    {
                        if last.access == ResourceAccess::Borrow
                            && entry.access == ResourceAccess::Borrow
                        {
                            last.arg_index = last.arg_index.or(entry.arg_index);
                            continue;
                        }
                        if last.access == ResourceAccess::Consume
                            && entry.access == ResourceAccess::Consume
                            && last.arg_index.is_none()
                            && entry.arg_index.is_none()
                        {
                            continue;
                        }
                        return Err(invalid_argument(
                            "Cannot retire or exclusively access a managed Win32 resource that is also borrowed in the same call",
                        ));
                    }
                    merged.push(entry);
                }
                resources = merged;
                resource_guard_by_arg = vec![None; args.len()];
                resource_guards = Vec::with_capacity(resources.len());
                for entry in &resources {
                    let guard = entry.resource.lock_for_call(entry.access)?;
                    #[cfg(test)]
                    outcome_tests::record_call_lock(Arc::as_ptr(&entry.resource) as usize);
                    if let Some(arg_index) = entry.arg_index {
                        resource_guard_by_arg[arg_index] = Some(resource_guards.len());
                    }
                    resource_guards.push(guard);
                }
                for effect in &self.contract.resource_effects {
                    if let ResourceEffect::RetainParent {
                        parent_parameter,
                        output_parameter,
                    } = *effect
                        && self.parameters[parent_parameter].spec.resource_cleanup
                            == Cleanup::DeleteObject
                        && self.parameters[output_parameter].spec.cleanup
                            == Cleanup::GdipDisposeImage
                    {
                        let index = self.parameters[parent_parameter]
                            .input_index
                            .expect("validated parent input");
                        let Value::Resource(owner) = &args[index] else {
                            unreachable!("validated parent resource")
                        };
                        gdi::validate_image_parent(owner)?;
                    }
                }
                for guard in &aggregate_guards {
                    for (offset, resource) in guard.retained_resources() {
                        let identity = Arc::as_ptr(resource) as usize;
                        let idx = resources
                            .binary_search_by_key(&identity, |entry| {
                                Arc::as_ptr(&entry.resource) as usize
                            })
                            .expect("registered retained aggregate resource");
                        let live = resource_guards[idx].raw_value().ok_or_else(|| {
                            invalid_argument(
                                "cannot pass a closed flat Win32 resource handle in a native aggregate field",
                            )
                        })?;
                        if guard.read_usize_at(offset) != live {
                            return Err(invalid_argument(
                                "native aggregate retained handle bytes disagree with managed Win32 resource",
                            ));
                        }
                    }
                }
            }
        }

        let mut input_storage = InlineSlice::<Option<AbiValue>, INLINE_WIN32_PARAMS>::filled_with(
            self.parameters.len(),
            || None,
        );
        {
            let slots = input_storage.as_mut_slice();
            for (parameter_index, parameter) in self.parameters.iter().enumerate() {
                if self.has_aggregates && self.parameter_aggregates[parameter_index].is_some() {
                    continue;
                }
                if let Some(index) = parameter.input_index {
                    let resource_bits = resource_guard_by_arg
                        .get(index)
                        .and_then(|slot| *slot)
                        .map(|guard_index| resource_guards[guard_index].raw_value());
                    let aggregate_pointer = aggregate_by_arg
                        .get(index)
                        .and_then(|slot| *slot)
                        .map(|guard_index| aggregate_guards[guard_index].as_ptr().cast_mut());
                    slots[parameter_index] = Some(value_to_abi(
                        parameter.spec.typ,
                        &args[index],
                        parameter.spec.nullable,
                        parameter.spec.resource_cleanup,
                        resource_bits,
                        aggregate_pointer,
                    )?);
                }
            }
        }
        let input_storage_slice = input_storage.as_slice();
        let conditions = if self.has_overrides {
            self.contract
                .results
                .iter()
                .map(|result| {
                    result
                        .overrides
                        .iter()
                        .map(|rule| unsafe {
                            contract::matches_inputs(&rule.when, input_storage_slice)
                        })
                        .collect::<Result<Vec<_>>>()
                })
                .collect::<Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        let mut output_policies = InlineSlice::<ResultPolicy, INLINE_WIN32_OUTPUTS>::filled_with(
            self.output_count,
            || ResultPolicy::Undefined {},
        );
        let mut legacy_null_outputs =
            InlineSlice::<bool, INLINE_WIN32_OUTPUTS>::filled_with(self.output_count, || false);
        let mut legacy_null_return = false;
        let mut return_policy = None;
        let mut output_values =
            InlineSlice::<AbiValue, INLINE_WIN32_OUTPUTS>::filled_with(self.output_count, || {
                AbiValue::Pointer(std::ptr::null_mut())
            });
        {
            let out_slots = output_values.as_mut_slice();
            for parameter in self
                .parameters
                .iter()
                .filter(|parameter| parameter.spec.direction.is_output())
            {
                let output_index = parameter.output_index.expect("output parameter index");
                out_slots[output_index] = if parameter.spec.direction == Direction::InOut {
                    let input_index = parameter.input_index.expect("in/out input");
                    let resource_bits = resource_guard_by_arg
                        .get(input_index)
                        .and_then(|slot| *slot)
                        .map(|guard_index| resource_guards[guard_index].raw_value());
                    let aggregate_pointer = aggregate_by_arg
                        .get(input_index)
                        .and_then(|slot| *slot)
                        .map(|guard_index| aggregate_guards[guard_index].as_ptr().cast_mut());
                    value_to_abi(
                        parameter.spec.typ,
                        &args[input_index],
                        parameter.spec.nullable,
                        parameter.spec.resource_cleanup,
                        resource_bits,
                        aggregate_pointer,
                    )?
                } else {
                    parameter.spec.typ.default_abi_value()
                };
            }
        }
        let mut output_storage = NativeOutputs {
            values: output_values,
            parameters: &self.parameters,
            initialized: false,
            cleanup: InlineSlice::filled_with(self.output_count, || Cleanup::None),
        };
        debug_assert_eq!(output_storage.values.as_slice().len(), self.output_count);
        if self.has_aggregates {
            for (index, parameter) in self.parameters.iter().enumerate() {
                if parameter.output_index.is_none()
                    && let Some(expected) = &self.parameter_aggregates[index]
                {
                    let input_index = parameter.input_index.expect("aggregate input index");
                    let Value::Aggregate { layout, pointer } = &args[input_index] else {
                        return Err(invalid_argument(
                            "flat Win32 argument does not match native aggregate",
                        ));
                    };
                    if layout != expected || pointer.is_null() {
                        return Err(invalid_argument(
                            "flat Win32 native aggregate identity mismatch",
                        ));
                    }
                }
            }
        }

        let mut aggregate_return_words = if self.has_aggregates {
            self.return_aggregate
                .as_ref()
                .map(|layout| try_zeroed_words(layout.size()))
                .transpose()?
        } else {
            None
        };
        if self.owned_result_capacity != 0 {
            result_owners.reserve(self.owned_result_capacity)?;
        }
        if self.has_com_outputs() {
            result_owners.prepare_com(self)?;
        }
        // Fail closed before retiring any typed output buffer if an untyped
        // aggregate pointer argument still holds pending raw cleanup targets.
        if !aggregate_guards.is_empty() {
            for (parameter_index, parameter) in self.parameters.iter().enumerate() {
                if self.parameter_pointees[parameter_index].is_some() {
                    continue;
                }
                if let Some(input_index) = parameter.input_index
                    && let Some(guard_index) = aggregate_by_arg[input_index]
                    && aggregate_guards[guard_index].has_pending_raw_cleanup()
                {
                    return Err(invalid_argument(
                        "Cannot obtain writable pointer to aggregate storage while an owned result awaits cleanup",
                    ));
                }
            }
        }
        if self.has_aggregates {
            for (index, layout) in self.parameter_pointees.iter().enumerate() {
                let Some(layout) = layout else {
                    continue;
                };
                let input = self.parameters[index]
                    .input_index
                    .expect("validated aggregate input");
                if let Some(guard) = aggregate_by_arg[input] {
                    let mut prepared_any = false;
                    let prep = aggregate_guards[guard].prepare_with_owned_cleanup(
                        layout,
                        &mut retired_aggregate_resources,
                        &mut prepared_any,
                        |resource| {
                            let identity = Arc::as_ptr(resource) as usize;
                            let index = resources
                                .binary_search_by_key(&identity, |entry| {
                                    Arc::as_ptr(&entry.resource) as usize
                                })
                                .expect("registered aggregate result owner");
                            resource_guards[index].close()
                        },
                    );
                    if (prepared_any || prep.is_ok())
                        && let Value::AggregatePointer(buffer) = &args[input]
                    {
                        buffer.bump_prepare_epoch();
                    }
                    prep?;
                }
            }
        }

        // Refresh AggregatePointer ABI slots from the held guards after any
        // `prepare_with_owned_cleanup` mutations complete so pointer provenance
        // remains strictly valid across the native call and every pointer
        // parameter enforces the pending raw-cleanup guard.
        if !aggregate_guards.is_empty() {
            let slots = input_storage.as_mut_slice();
            let out_slots = output_storage.values.as_mut_slice();
            for (parameter_index, parameter) in self.parameters.iter().enumerate() {
                if let Some(input_index) = parameter.input_index
                    && let Some(guard_index) = aggregate_by_arg[input_index]
                {
                    let pointer = aggregate_guards[guard_index].as_mut_ptr()?;
                    if let Some(slot) = slots[parameter_index].as_mut() {
                        *slot = AbiValue::Pointer(pointer);
                    }
                    if parameter.spec.direction == Direction::InOut
                        && let Some(output_index) = parameter.output_index
                    {
                        out_slots[output_index] = AbiValue::Pointer(pointer);
                    }
                }
            }
        }
        // Never read or dispatch caller-controlled REFIID bytes. Use a native,
        // aligned GUID that remains private to this invocation through ffi_call.
        if let Some((index, guid)) = &factory_refiid {
            input_storage.as_mut_slice()[*index] = Some(AbiValue::Pointer(
                std::ptr::from_ref(guid).cast_mut().cast(),
            ));
        }
        let input_storage_slice = input_storage.as_slice();
        let mut output_pointers = InlineSlice::<*mut c_void, INLINE_WIN32_OUTPUTS>::filled_with(
            self.output_count,
            std::ptr::null_mut,
        );
        for (dst, value) in output_pointers
            .as_mut_slice()
            .iter_mut()
            .zip(output_storage.values.as_mut_slice().iter_mut())
        {
            *dst = value.as_mut_out_ptr();
        }
        let output_pointers_slice = output_pointers.as_slice();

        let mut ffi_args = InlineWin32FfiArgs::with_capacity(self.parameters.len());
        for (index, parameter) in self.parameters.iter().enumerate() {
            if let Some(output_index) = parameter.output_index {
                ffi_args.push(arg(&output_pointers_slice[output_index]));
            } else if self.has_aggregates && self.parameter_aggregates[index].is_some() {
                let input_index = parameter.input_index.expect("aggregate input index");
                let Value::Aggregate { pointer, .. } = &args[input_index] else {
                    unreachable!("validated native aggregate");
                };
                ffi_args.push(Arg::new(unsafe { &*pointer.cast::<u8>() }));
            } else {
                ffi_args.push(abi_arg(
                    input_storage_slice[index]
                        .as_ref()
                        .expect("input parameter has ABI storage"),
                ));
            }
        }
        let ffi_args_slice = ffi_args.as_slice();
        let raw_return = if let (Some(layout), Some(words)) =
            (&self.return_aggregate, aggregate_return_words.as_mut())
        {
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), layout.size())
            };
            unsafe {
                self.cif.call_return_into(
                    libffi::middle::CodePtr(self.function as *mut c_void),
                    ffi_args_slice,
                    Ret::new(bytes),
                )
            };
            None
        } else {
            unsafe {
                crate::call::call_native_function(
                    &self.cif,
                    self.function as *mut c_void,
                    ffi_args_slice,
                    self.return_type.map(Type::abi_type),
                )
            }
        };
        let last_error = self.capture_last_error.then(|| unsafe { GetLastError().0 });
        let succeeded = success_matches(self.success_rule, raw_return.as_ref())?;
        let return_bits = if self.has_return_value_override {
            raw_return.as_ref().and_then(contract::abi_bits)
        } else {
            None
        };
        let mut return_storage = NativeReturn {
            value: raw_return,
            cleanup: Cleanup::None,
        };
        let output_policies_mut = output_policies.as_mut_slice();
        let legacy_null_outputs_mut = legacy_null_outputs.as_mut_slice();
        let output_cleanup_mut = output_storage.cleanup.as_mut_slice();
        for (result_index, result) in self.contract.results.iter().enumerate() {
            let mut policy = if succeeded {
                result.on_success
            } else {
                result.on_failure
            };
            let mut overridden = false;
            if self.has_overrides {
                for (rule, &inputs_match) in
                    result.overrides.iter().zip(conditions[result_index].iter())
                {
                    if inputs_match
                        && rule
                            .when
                            .succeeded
                            .is_none_or(|expected| expected == succeeded)
                        && rule
                            .when
                            .return_value
                            .is_none_or(|expected| return_bits == Some(expected))
                    {
                        policy = rule.policy;
                        overridden = true;
                        break;
                    }
                }
            }
            match result.target {
                ResultTarget::Return {} => {
                    legacy_null_return =
                        self.legacy_surface
                            .null_on_failure(result.target, succeeded, overridden);
                    return_policy = Some(policy);
                    return_storage.cleanup = result_cleanup(policy);
                }
                ResultTarget::Parameter { index } => {
                    let output = self.parameters[index]
                        .output_index
                        .expect("validated result target");
                    output_policies_mut[output] = policy;
                    legacy_null_outputs_mut[output] =
                        self.legacy_surface
                            .null_on_failure(result.target, succeeded, overridden);
                    output_cleanup_mut[output] = result_cleanup(policy);
                    if let ResultPolicy::Defined {
                        ownership: ResultOwnership::OwnedCom { .. },
                        ..
                    } = policy
                    {
                        // Safety: only a defined, successful +1 slot is read.
                        unsafe {
                            result_owners
                                .capture_com(output, &output_storage.values.as_slice()[output])
                        };
                    }
                }
                ResultTarget::AggregateField { parameter, field } => {
                    let input = self.parameters[parameter]
                        .input_index
                        .expect("validated aggregate input");
                    if let Some(guard) = aggregate_by_arg[input] {
                        aggregate_guards[guard].policies[field] = policy;
                        aggregate_guards[guard].raw_cleanup[field] = result_cleanup(policy);
                    }
                }
            }
        }
        output_storage.initialized = true;
        // Publish every described aggregate's state before any field conversion or cleanup.
        if self.has_aggregates {
            for (index, layout) in self.parameter_pointees.iter().enumerate() {
                if layout.is_none() {
                    continue;
                }
                let input = self.parameters[index]
                    .input_index
                    .expect("validated aggregate input");
                if let Some(guard_index) = aggregate_by_arg[input] {
                    let state = &mut aggregate_guards[guard_index];
                    state.succeeded = Some(succeeded);
                    state.native_recorded = true;
                }
            }
        }
        // Commit native side effects before any fallible result processing.
        if succeeded && self.has_resources {
            for effect in &self.contract.resource_effects {
                let ResourceEffect::AddFileCompletionModes {
                    handle_parameter,
                    flags_parameter,
                } = *effect
                else {
                    continue;
                };
                let input = self.parameters[handle_parameter]
                    .input_index
                    .expect("validated resource state input");
                if let Value::Resource(resource) = &args[input] {
                    let Some(AbiValue::U8(flags)) = &input_storage_slice[flags_parameter] else {
                        unreachable!("validated file completion mode flags");
                    };
                    resource
                        .file_capability()
                        .record_completion_modes(u32::from(*flags));
                }
            }
            for parameter in &self.parameters {
                if !parameter.spec.consumes_resource {
                    continue;
                }
                let input_index = parameter
                    .input_index
                    .expect("consuming parameter is an input");
                if let Some(guard_index) = resource_guard_by_arg[input_index] {
                    resource_guards[guard_index].mark_consumed();
                }
            }
        }
        if let Some(value) = &return_storage.value {
            unsafe {
                result_owners.capture(
                    ResultTarget::Return {},
                    value,
                    &mut return_storage.cleanup,
                    None,
                )?;
            }
        }
        if self.output_count != 0 {
            let values = output_storage.values.as_slice();
            let cleanup = output_storage.cleanup.as_mut_slice();
            for (index, parameter) in self.parameters.iter().enumerate() {
                if let Some(output) = parameter.output_index {
                    let parent = self.contract.retained_parent(index).map(|parent| {
                        let input = self.parameters[parent]
                            .input_index
                            .expect("validated parent input");
                        let Value::Resource(owner) = &args[input] else {
                            unreachable!("validated parent resource")
                        };
                        owner
                    });
                    unsafe {
                        result_owners.capture(
                            ResultTarget::Parameter { index },
                            &values[output],
                            &mut cleanup[output],
                            parent,
                        )?;
                    }
                }
            }
        }
        if self.has_aggregates {
            for (index, layout) in self.parameter_pointees.iter().enumerate() {
                let Some(layout) = layout else {
                    continue;
                };
                let input = self.parameters[index]
                    .input_index
                    .expect("validated aggregate input");
                let Some(guard_index) = aggregate_by_arg[input] else {
                    continue;
                };
                let state = &mut aggregate_guards[guard_index];
                for (field_index, field) in layout.fields().iter().enumerate() {
                    let policy = state.policies[field_index];
                    if matches!(policy, ResultPolicy::Undefined {}) {
                        state.results[field_index] = Some(Value::Unavailable);
                        continue;
                    }
                    #[cfg(test)]
                    outcome_tests::check_result_decode(ResultTarget::AggregateField {
                        parameter: index,
                        field: field_index,
                    })?;
                    let raw = state.read_abi(field);
                    let value =
                        self.decode_result(field.typ, raw, policy, args, input_storage_slice)?;
                    state.raw_cleanup[field_index] = Cleanup::None;
                    state.results[field_index] = Some(value);
                }
            }
        }

        let mut return_value = if let (Some(layout), Some(words)) =
            (&self.return_aggregate, aggregate_return_words)
        {
            match return_policy.expect("validated aggregate return policy") {
                ResultPolicy::Undefined {} => Some(Value::Unavailable),
                ResultPolicy::Defined {
                    delivery: Delivery::Discard,
                    ..
                } => Some(Value::Discarded),
                ResultPolicy::Defined {
                    ownership: ResultOwnership::Value {},
                    delivery: Delivery::Deliver,
                } => {
                    let source = unsafe {
                        std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), layout.size())
                    };
                    let mut bytes = Vec::new();
                    #[cfg(test)]
                    outcome_tests::check_aggregate_return_allocation()?;
                    bytes
                        .try_reserve_exact(source.len())
                        .map_err(|_| out_of_memory("native aggregate return"))?;
                    bytes.extend_from_slice(source);
                    Some(Value::OwnedAggregate {
                        layout: Arc::clone(layout),
                        bytes,
                    })
                }
                _ => {
                    return Err(invalid_argument(
                        "Aggregate return has unsupported ownership",
                    ));
                }
            }
        } else {
            match (self.return_type, return_policy) {
                (Some(_), Some(ResultPolicy::Undefined {})) => Some(Value::Unavailable),
                (Some(typ), Some(policy)) => {
                    #[cfg(test)]
                    outcome_tests::check_result_decode(ResultTarget::Return {})?;
                    let value = return_storage
                        .value
                        .take()
                        .ok_or_else(|| invalid_argument("Missing native return storage"))?;
                    Some(
                        match result_owners.decode(ResultTarget::Return {}, policy) {
                            Some(result) => result?,
                            None => {
                                self.decode_result(typ, value, policy, args, input_storage_slice)?
                            }
                        },
                    )
                }
                (None, None) => None,
                _ => {
                    return Err(invalid_argument(
                        "flat Win32 call plan produced an inconsistent return value",
                    ));
                }
            }
        };
        if legacy_null_return {
            return_value = Some(Value::Handle(0));
        }

        let mut outputs = Vec::with_capacity(self.output_count);
        let output_policies_slice = output_policies.as_slice();
        let legacy_null_outputs_slice = legacy_null_outputs.as_slice();
        let output_values_mut = output_storage.values.as_mut_slice();
        for (_parameter_index, parameter) in self.parameters.iter().enumerate() {
            let Some(output_index) = parameter.output_index else {
                continue;
            };
            if parameter.spec.typ.is_owned_string() {
                #[cfg(test)]
                outcome_tests::check_result_decode(ResultTarget::Parameter {
                    index: _parameter_index,
                })?;
                #[cfg(test)]
                outcome_tests::record_output_decode(output_index);
                let _ = std::mem::replace(
                    &mut output_values_mut[output_index],
                    parameter.spec.typ.default_abi_value(),
                );
                let decoded = result_owners.decode_owned_string(
                    ResultTarget::Parameter {
                        index: _parameter_index,
                    },
                    parameter.spec.typ,
                    parameter.spec.nullable,
                    output_policies_slice[output_index],
                )?;
                outputs.push(decoded);
                continue;
            }
            if matches!(
                output_policies_slice[output_index],
                ResultPolicy::Undefined {}
            ) {
                outputs.push(if legacy_null_outputs_slice[output_index] {
                    Value::Handle(0)
                } else {
                    Value::Unavailable
                });
                continue;
            }
            #[cfg(test)]
            outcome_tests::check_result_decode(ResultTarget::Parameter {
                index: _parameter_index,
            })?;
            #[cfg(test)]
            outcome_tests::record_output_decode(output_index);
            let raw = std::mem::replace(
                &mut output_values_mut[output_index],
                parameter.spec.typ.default_abi_value(),
            );
            let decoded = match result_owners.decode(
                ResultTarget::Parameter {
                    index: _parameter_index,
                },
                output_policies_slice[output_index],
            ) {
                Some(result) => result?,
                None => self.decode_result(
                    parameter.spec.typ,
                    raw,
                    output_policies_slice[output_index],
                    args,
                    input_storage_slice,
                )?,
            };
            outputs.push(if legacy_null_outputs_slice[output_index] {
                Value::Handle(0)
            } else {
                decoded
            });
        }

        Ok(CallResult {
            return_value,
            outputs,
            com_objects: std::mem::take(&mut result_owners.com_objects),
            last_error,
            succeeded,
        })
    }

    fn decode_result(
        &self,
        typ: Type,
        value: AbiValue,
        policy: ResultPolicy,
        args: &[Value],
        input_storage: &[Option<AbiValue>],
    ) -> Result<Value> {
        let ResultPolicy::Defined {
            ownership,
            delivery,
        } = policy
        else {
            return Err(invalid_argument(
                "Undefined native output cannot be decoded",
            ));
        };
        let result = match ownership {
            ResultOwnership::OwnedCom { .. } => match value {
                AbiValue::Pointer(pointer) if pointer.is_null() => Value::Null,
                AbiValue::Pointer(_) => Value::ComObject,
                _ => unreachable!("validated COM output is pointer-shaped"),
            },
            ResultOwnership::Owned { cleanup } => {
                let AbiValue::Pointer(pointer) = value else {
                    return Err(invalid_argument(
                        "Owned native result is not pointer-shaped",
                    ));
                };
                let bits = pointer as usize;
                let cleanup = Cleanup::from(cleanup);
                if delivery == Delivery::Discard {
                    unsafe { cleanup.run(bits) }.map_err(Error::WindowsError)?;
                    return Ok(Value::Discarded);
                }
                if bits == 0 && cleanup.is_invalid_sentinel(0) {
                    Value::Handle(0)
                } else {
                    Value::Resource(unsafe { OwnedResource::adopt(bits, cleanup) }?)
                }
            }
            ResultOwnership::AliasInput { parameter } => {
                let expected = input_storage[parameter]
                    .as_ref()
                    .and_then(contract::abi_bits)
                    .expect("validated alias input storage");
                if contract::abi_bits(&value) != Some(expected) {
                    return Err(invalid_argument(
                        "Win32 alias output does not equal its contracted input handle",
                    ));
                }
                if delivery == Delivery::Discard {
                    return Ok(Value::Discarded);
                }
                match &args[self.parameters[parameter]
                    .input_index
                    .expect("validated alias input")]
                {
                    Value::Resource(resource) => Value::Resource(Arc::clone(resource)),
                    _ => Value::Handle(expected as usize),
                }
            }
            ResultOwnership::Value {} | ResultOwnership::Borrowed {} => {
                if delivery == Delivery::Discard {
                    return Ok(Value::Discarded);
                }
                decode_plain_value(typ, value)?
            }
        };
        Ok(result)
    }
}

#[cfg(not(all(windows, target_pointer_width = "32")))]
#[allow(clippy::too_many_arguments)]
fn build_direct_win32_plan(
    parameters: &[PlannedParameter],
    output_count: usize,
    return_type: Option<Type>,
    contract: &CallContract,
    legacy_surface: &contract::LegacySurface,
    has_resources: bool,
    has_aggregates: bool,
    has_overrides: bool,
    owned_result_capacity: usize,
) -> Option<DirectWin32Plan> {
    if cfg!(target_pointer_width = "32")
        || has_resources
        || has_aggregates
        || has_overrides
        || owned_result_capacity != 0
        || parameters.len() > 4
        || output_count > 1
    {
        return None;
    }
    let policy_is_plain = |policy: ResultPolicy| match policy {
        ResultPolicy::Undefined {} => true,
        ResultPolicy::Defined {
            ownership: ResultOwnership::Value {} | ResultOwnership::Borrowed {},
            ..
        } => true,
        ResultPolicy::Defined {
            ownership:
                ResultOwnership::Owned { .. }
                | ResultOwnership::OwnedCom { .. }
                | ResultOwnership::AliasInput { .. },
            ..
        } => false,
    };

    let arity = if parameters.len() == 1
        && output_count == 0
        && matches!(parameters[0].spec.typ, Type::F32 | Type::F64)
    {
        match parameters[0].spec.typ {
            Type::F32 => DirectWin32Arity::OneF32,
            Type::F64 => DirectWin32Arity::OneF64,
            _ => unreachable!(),
        }
    } else if parameters
        .iter()
        .all(|p| p.output_index.is_some() || !matches!(p.spec.typ, Type::F32 | Type::F64))
    {
        DirectWin32Arity::Words(parameters.len() as u8)
    } else {
        return None;
    };

    let mut return_policies = None;
    let mut legacy_null_return_on_failure = false;
    let mut output = None;

    for result in &contract.results {
        if !policy_is_plain(result.on_success) || !policy_is_plain(result.on_failure) {
            return None;
        }
        match result.target {
            ResultTarget::Return {} => {
                return_policies = Some((result.on_success, result.on_failure));
                legacy_null_return_on_failure =
                    legacy_surface.null_on_failure(result.target, false, false);
            }
            ResultTarget::Parameter { index } => {
                let param = &parameters[index];
                output = Some(DirectWin32Output {
                    #[cfg(test)]
                    parameter_index: index,
                    typ: param.spec.typ,
                    on_success: result.on_success,
                    on_failure: result.on_failure,
                    legacy_null_on_failure: legacy_surface.null_on_failure(
                        result.target,
                        false,
                        false,
                    ),
                });
            }
            ResultTarget::AggregateField { .. } => return None,
        }
    }

    if return_type.is_some() != return_policies.is_some() {
        return None;
    }
    if output_count != usize::from(output.is_some()) {
        return None;
    }

    Some(DirectWin32Plan {
        arity,
        return_policies,
        legacy_null_return_on_failure,
        output,
    })
}

#[cfg(not(all(windows, target_pointer_width = "32")))]
#[inline]
fn abi_value_to_word(value: &AbiValue) -> *mut c_void {
    match value {
        AbiValue::Bool(v) => std::ptr::without_provenance_mut(usize::from(*v)),
        AbiValue::I8(v) => std::ptr::without_provenance_mut(*v as isize as usize),
        AbiValue::U8(v) => std::ptr::without_provenance_mut(usize::from(*v)),
        AbiValue::I16(v) => std::ptr::without_provenance_mut(*v as isize as usize),
        AbiValue::U16(v) => std::ptr::without_provenance_mut(usize::from(*v)),
        AbiValue::I32(v) => std::ptr::without_provenance_mut(*v as isize as usize),
        AbiValue::U32(v) => std::ptr::without_provenance_mut(*v as usize),
        #[cfg(target_pointer_width = "64")]
        AbiValue::I64(v) => std::ptr::without_provenance_mut(*v as usize),
        #[cfg(target_pointer_width = "64")]
        AbiValue::U64(v) => std::ptr::without_provenance_mut(*v as usize),
        AbiValue::Pointer(p) => *p,
        _ => unreachable!("non-word AbiValue reached direct Win32 word path"),
    }
}

// On 64-bit Windows (`x86_64` and `aarch64`), `extern "system"` and `extern "C"` share
// the exact same ABI; 32-bit targets reject `CallPlan::new` and never build `DirectWin32Plan`.
#[cfg(not(all(windows, target_pointer_width = "32")))]
#[inline(always)]
unsafe fn invoke_direct_win32_typed<R>(
    function: usize,
    arity: DirectWin32Arity,
    words: &[*mut c_void; 4],
    f32_arg: f32,
    f64_arg: f64,
) -> R {
    let fptr = std::ptr::with_exposed_provenance::<c_void>(function);
    match arity {
        DirectWin32Arity::Words(0) => {
            let f: unsafe extern "system" fn() -> R = unsafe { std::mem::transmute(fptr) };
            unsafe { f() }
        }
        DirectWin32Arity::Words(1) => {
            let f: unsafe extern "system" fn(*mut c_void) -> R =
                unsafe { std::mem::transmute(fptr) };
            unsafe { f(words[0]) }
        }
        DirectWin32Arity::Words(2) => {
            let f: unsafe extern "system" fn(*mut c_void, *mut c_void) -> R =
                unsafe { std::mem::transmute(fptr) };
            unsafe { f(words[0], words[1]) }
        }
        DirectWin32Arity::Words(3) => {
            let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> R =
                unsafe { std::mem::transmute(fptr) };
            unsafe { f(words[0], words[1], words[2]) }
        }
        DirectWin32Arity::Words(4) => {
            let f: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *mut c_void,
                *mut c_void,
            ) -> R = unsafe { std::mem::transmute(fptr) };
            unsafe { f(words[0], words[1], words[2], words[3]) }
        }
        DirectWin32Arity::OneF32 => {
            let f: unsafe extern "system" fn(f32) -> R = unsafe { std::mem::transmute(fptr) };
            unsafe { f(f32_arg) }
        }
        DirectWin32Arity::OneF64 => {
            let f: unsafe extern "system" fn(f64) -> R = unsafe { std::mem::transmute(fptr) };
            unsafe { f(f64_arg) }
        }
        DirectWin32Arity::Words(_) => unreachable!("direct Win32 supports 0..=4 args"),
    }
}

#[cfg(not(all(windows, target_pointer_width = "32")))]
#[inline]
unsafe fn call_direct_win32_function(
    function: usize,
    arity: DirectWin32Arity,
    words: &[*mut c_void; 4],
    f32_arg: f32,
    f64_arg: f64,
    return_type: Option<AbiType>,
) -> Option<AbiValue> {
    macro_rules! go {
        ($r:ty) => {
            unsafe { invoke_direct_win32_typed::<$r>(function, arity, words, f32_arg, f64_arg) }
        };
    }
    match return_type {
        None => {
            go!(());
            None
        }
        Some(AbiType::Bool) => Some(AbiValue::Bool(go!(u8))),
        Some(AbiType::I8) => Some(AbiValue::I8(go!(i8))),
        Some(AbiType::U8) => Some(AbiValue::U8(go!(u8))),
        Some(AbiType::I16) => Some(AbiValue::I16(go!(i16))),
        Some(AbiType::U16) => Some(AbiValue::U16(go!(u16))),
        Some(AbiType::I32) => Some(AbiValue::I32(go!(i32))),
        Some(AbiType::U32) => Some(AbiValue::U32(go!(u32))),
        Some(AbiType::I64) => Some(AbiValue::I64(go!(i64))),
        Some(AbiType::U64) => Some(AbiValue::U64(go!(u64))),
        Some(AbiType::F32) => Some(AbiValue::F32(go!(f32))),
        Some(AbiType::F64) => Some(AbiValue::F64(go!(f64))),
        Some(AbiType::Ptr) => Some(AbiValue::Pointer(go!(*mut c_void))),
        Some(AbiType::Guid) => unreachable!("flat Win32 scalar Type has no Guid variant"),
    }
}

fn result_cleanup(policy: ResultPolicy) -> Cleanup {
    match policy {
        ResultPolicy::Defined {
            ownership: ResultOwnership::Owned { cleanup },
            ..
        } => cleanup.into(),
        _ => Cleanup::None,
    }
}

fn try_zeroed_words(byte_length: usize) -> Result<Vec<u64>> {
    let word_length = byte_length.div_ceil(std::mem::size_of::<u64>());
    let mut words = Vec::new();
    words
        .try_reserve_exact(word_length)
        .map_err(|_| out_of_memory("native aggregate storage"))?;
    words.resize(word_length, 0);
    Ok(words)
}

#[cfg(not(all(windows, target_pointer_width = "32")))]
fn validate_spec(spec: &CallPlanSpec) -> Result<()> {
    if spec.parameters.len() > 1024 || spec.parameter_aggregates.len() != spec.parameters.len() {
        return Err(invalid_argument(
            "flat Win32 parameter/aggregate count is invalid or exceeds 1024",
        ));
    }
    if !is_bare_system_module_name(&spec.dll) {
        return Err(invalid_argument(
            "flat Win32 DLL names must be bare .dll or .drv names loaded from System32",
        ));
    }
    if spec.entry_point.is_empty() || spec.entry_point.as_bytes().contains(&0) {
        return Err(invalid_argument(
            "flat Win32 entry point must be a non-empty NUL-free export name",
        ));
    }
    if spec.return_type.is_some_and(Type::is_owned_string) {
        return Err(invalid_argument(
            "owned string types are supported only on Out parameters",
        ));
    }
    if spec.return_cleanup.owns_resource() && !spec.return_type.is_some_and(Type::is_pointer_like) {
        return Err(invalid_argument(
            "owned flat Win32 returns must be pointer or handle values",
        ));
    }
    if spec.return_type.is_some() && spec.return_aggregate.is_some() {
        return Err(invalid_argument(
            "flat Win32 return cannot be both scalar and aggregate",
        ));
    }
    if spec.return_aggregate.is_some() && spec.return_cleanup != Cleanup::None {
        return Err(invalid_argument(
            "native aggregate returns cannot use pointer cleanup",
        ));
    }
    if spec.success_rule != SuccessRule::Always && spec.return_type.is_none() {
        return Err(invalid_argument(
            "flat Win32 success rules require a direct return value",
        ));
    }
    if matches!(
        spec.success_rule,
        SuccessRule::HResultSucceeded | SuccessRule::SignedNonNegative
    ) && spec.return_type != Some(Type::I32)
    {
        return Err(invalid_argument(
            "signed success rules require an i32 return type",
        ));
    }
    if matches!(
        spec.success_rule,
        SuccessRule::ReturnValidHandle
            | SuccessRule::ReturnValidSocket
            | SuccessRule::ReturnNonNull
    ) && !spec.return_type.is_some_and(Type::is_pointer_like)
    {
        return Err(invalid_argument(
            "pointer success rules require a pointer or handle return",
        ));
    }
    if matches!(
        spec.success_rule,
        SuccessRule::ReturnZero | SuccessRule::ReturnNonZero
    ) && matches!(spec.return_type, Some(Type::F32 | Type::F64))
    {
        return Err(invalid_argument(
            "integer success rules cannot classify floating-point returns",
        ));
    }
    for (index, parameter) in spec.parameters.iter().enumerate() {
        if spec
            .parameter_aggregates
            .get(index)
            .is_some_and(Option::is_some)
            && (parameter.direction != Direction::In || parameter.typ != Type::Pointer)
        {
            return Err(invalid_argument(
                "by-value native aggregates require direct pointer-typed input plans",
            ));
        }
        if parameter.typ.is_owned_string() {
            if parameter.direction != Direction::Out
                || !matches!(
                    parameter.cleanup,
                    Cleanup::CoTaskMemFree | Cleanup::LocalFree
                )
                || parameter.consumes_resource
                || parameter.resource_cleanup != Cleanup::None
            {
                return Err(invalid_argument(
                    "owned Win32 string parameters must be Out parameters with CoTaskMemFree or LocalFree cleanup",
                ));
            }
        }
        if parameter.nullable && !parameter.typ.is_pointer_like() {
            return Err(invalid_argument(
                "only pointer and handle inputs may be nullable",
            ));
        }
        if parameter.cleanup.owns_resource()
            && (!parameter.direction.is_output() || !parameter.typ.is_pointer_like())
        {
            return Err(invalid_argument(
                "flat Win32 cleanup applies only to pointer or handle outputs",
            ));
        }
        if parameter.consumes_resource
            && (parameter.direction != Direction::In
                || parameter.typ != Type::Handle
                || !parameter.resource_cleanup.owns_resource())
        {
            return Err(invalid_argument(
                "consuming Win32 parameters must be direct managed handle inputs with exact cleanup",
            ));
        }
        if parameter.resource_cleanup != Cleanup::None
            && (parameter.direction == Direction::Out || parameter.typ != Type::Handle)
        {
            return Err(invalid_argument(
                "managed resource compatibility applies only to handle inputs",
            ));
        }
    }
    Ok(())
}

fn value_to_abi(
    typ: Type,
    value: &Value,
    nullable: bool,
    resource_cleanup: Cleanup,
    resource_bits: Option<Option<usize>>,
    aggregate_pointer: Option<*mut c_void>,
) -> Result<AbiValue> {
    let mismatch = || invalid_argument(&format!("flat Win32 argument does not match {typ:?}"));
    Ok(match (typ, value) {
        (Type::Bool32, Value::Bool(value)) => AbiValue::I32(i32::from(*value)),
        (Type::I8, Value::I8(value)) => AbiValue::I8(*value),
        (Type::U8, Value::U8(value)) => AbiValue::U8(*value),
        (Type::I16, Value::I16(value)) => AbiValue::I16(*value),
        (Type::U16, Value::U16(value)) => AbiValue::U16(*value),
        (Type::I32, Value::I32(value)) => AbiValue::I32(*value),
        (Type::U32, Value::U32(value)) => AbiValue::U32(*value),
        (Type::I64, Value::I64(value)) => AbiValue::I64(*value),
        (Type::U64, Value::U64(value)) => AbiValue::U64(*value),
        (Type::F32, Value::F32(value)) => AbiValue::F32(*value),
        (Type::F64, Value::F64(value)) => AbiValue::F64(*value),
        (Type::Pointer, Value::Pointer(value)) if nullable || !value.is_null() => {
            AbiValue::Pointer(*value)
        }
        (Type::Pointer, Value::AggregatePointer(_)) => {
            let pointer = aggregate_pointer.ok_or_else(|| {
                invalid_argument("native aggregate buffer has no active storage lock")
            })?;
            AbiValue::Pointer(pointer)
        }
        (Type::FunctionPointer, Value::FunctionPointer(value)) if nullable || *value != 0 => {
            AbiValue::Pointer(*value as *mut c_void)
        }
        (Type::Handle, Value::Handle(value)) => AbiValue::Pointer(*value as *mut c_void),
        (Type::Handle, Value::Resource(resource)) => {
            if resource_cleanup == Cleanup::None || resource.cleanup() != resource_cleanup {
                return Err(invalid_argument(
                    "managed Win32 resource cleanup kind does not match the handle parameter",
                ));
            }
            let raw = resource_bits
                .ok_or_else(|| invalid_argument("managed Win32 resource has no active call lease"))?
                .ok_or_else(|| {
                    invalid_argument("cannot pass a closed flat Win32 resource handle")
                })?;
            AbiValue::Pointer(raw as *mut c_void)
        }
        (Type::Pointer | Type::FunctionPointer | Type::Handle, Value::Null) if nullable => {
            AbiValue::Pointer(std::ptr::null_mut())
        }
        _ => return Err(mismatch()),
    })
}

fn abi_arg(value: &AbiValue) -> Arg<'_> {
    match value {
        AbiValue::Bool(value) => arg(value),
        AbiValue::I8(value) => arg(value),
        AbiValue::U8(value) => arg(value),
        AbiValue::I16(value) => arg(value),
        AbiValue::U16(value) => arg(value),
        AbiValue::I32(value) => arg(value),
        AbiValue::U32(value) => arg(value),
        AbiValue::I64(value) => arg(value),
        AbiValue::U64(value) => arg(value),
        AbiValue::F32(value) => arg(value),
        AbiValue::F64(value) => arg(value),
        AbiValue::Guid(value) => arg(value),
        AbiValue::Pointer(value) => arg(value),
    }
}

fn decode_plain_value(typ: Type, value: AbiValue) -> Result<Value> {
    Ok(match (typ, value) {
        (Type::Bool32, AbiValue::I32(value)) => Value::Bool(value != 0),
        (Type::I8, AbiValue::I8(value)) => Value::I8(value),
        (Type::U8, AbiValue::U8(value)) => Value::U8(value),
        (Type::I16, AbiValue::I16(value)) => Value::I16(value),
        (Type::U16, AbiValue::U16(value)) => Value::U16(value),
        (Type::I32, AbiValue::I32(value)) => Value::I32(value),
        (Type::U32, AbiValue::U32(value)) => Value::U32(value),
        (Type::I64, AbiValue::I64(value)) => Value::I64(value),
        (Type::U64, AbiValue::U64(value)) => Value::U64(value),
        (Type::F32, AbiValue::F32(value)) => Value::F32(value),
        (Type::F64, AbiValue::F64(value)) => Value::F64(value),
        (Type::Pointer, AbiValue::Pointer(value)) => Value::Pointer(value),
        (Type::FunctionPointer, AbiValue::Pointer(value)) => Value::FunctionPointer(value as usize),
        (Type::Handle, AbiValue::Pointer(value)) => Value::Handle(value as usize),
        _ => {
            return Err(invalid_argument(
                "flat Win32 native result did not match its immutable call plan",
            ));
        }
    })
}

fn success_matches(rule: SuccessRule, value: Option<&AbiValue>) -> Result<bool> {
    let scalar = |value: &AbiValue| -> Option<i128> {
        match value {
            AbiValue::Bool(value) => Some(*value as i128),
            AbiValue::I8(value) => Some(*value as i128),
            AbiValue::U8(value) => Some(*value as i128),
            AbiValue::I16(value) => Some(*value as i128),
            AbiValue::U16(value) => Some(*value as i128),
            AbiValue::I32(value) => Some(*value as i128),
            AbiValue::U32(value) => Some(*value as i128),
            AbiValue::I64(value) => Some(*value as i128),
            AbiValue::U64(value) => Some(*value as i128),
            AbiValue::Pointer(value) => Some(*value as usize as i128),
            AbiValue::F32(_) | AbiValue::F64(_) | AbiValue::Guid(_) => None,
        }
    };
    match rule {
        SuccessRule::Always => Ok(true),
        SuccessRule::ReturnZero => value
            .and_then(scalar)
            .map(|value| value == 0)
            .ok_or_else(|| invalid_argument("ReturnZero requires an integer or pointer return")),
        SuccessRule::ReturnNonZero | SuccessRule::ReturnNonNull => value
            .and_then(scalar)
            .map(|value| value != 0)
            .ok_or_else(|| invalid_argument("nonzero success rule requires a scalar return")),
        SuccessRule::HResultSucceeded => match value {
            Some(AbiValue::I32(value)) => Ok(*value >= 0),
            _ => Err(invalid_argument(
                "HRESULT success rule requires a signed 32-bit return",
            )),
        },
        SuccessRule::SignedNonNegative => match value {
            Some(AbiValue::I32(value)) => Ok(*value >= 0),
            _ => Err(invalid_argument(
                "signed-nonnegative success rule requires a signed 32-bit return",
            )),
        },
        SuccessRule::ReturnValidHandle => match value {
            Some(AbiValue::Pointer(value)) => {
                let bits = *value as usize;
                Ok(bits != 0 && bits != usize::MAX)
            }
            _ => Err(invalid_argument(
                "valid-handle success rule requires a pointer return",
            )),
        },
        SuccessRule::ReturnValidSocket => match value {
            Some(AbiValue::Pointer(value)) => Ok((*value as usize) != usize::MAX),
            _ => Err(invalid_argument(
                "valid-socket success rule requires a pointer return",
            )),
        },
    }
}

fn invalid_argument(message: &str) -> Error {
    Error::WindowsError(windows_core::Error::new(E_INVALIDARG, message))
}

fn out_of_memory(context: &str) -> Error {
    Error::WindowsError(windows_core::Error::new(
        HRESULT(0x8007000Eu32 as i32),
        format!("Unable to allocate {context}"),
    ))
}

#[cfg(all(windows, target_pointer_width = "32"))]
fn not_implemented(message: &str) -> Error {
    Error::WindowsError(windows_core::Error::new(E_NOTIMPL, message))
}

#[cfg(all(test, target_pointer_width = "64"))]
#[path = "win32_aggregate_tests.rs"]
mod aggregate_tests;
#[cfg(all(test, target_pointer_width = "64"))]
#[path = "win32_contract_tests.rs"]
mod contract_tests;
#[cfg(test)]
#[path = "win32_outcome_tests.rs"]
mod outcome_tests;
#[cfg(all(test, target_pointer_width = "64"))]
#[path = "win32_result_tests.rs"]
mod result_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_icons_require_valid_paths_and_are_independently_owned() {
        use std::os::windows::ffi::OsStrExt;
        let path = std::env::temp_dir().join(format!("dynwinrt-{}.ico", std::process::id()));
        let wide: Vec<_> = path.as_os_str().encode_wide().collect();
        assert!(load_icon_from_file(&[], 0, 0).is_err());
        assert!(load_icon_from_file(&[65, 0, 66], 0, 0).is_err());
        std::fs::write(&path, b"not an icon").unwrap();
        let Err(Error::WindowsError(error)) = load_icon_from_file(&wide, 0, 0) else {
            panic!("expected a native error for corrupt icon data")
        };
        assert!(error.code().is_err());
        assert!(
            !error
                .message()
                .to_lowercase()
                .contains("completed successfully")
        );
        // ICO directory, one 32-bit pixel, and a DWORD-aligned AND mask.
        let mut image = [0u8; 70];
        image[..22].copy_from_slice(&[
            0, 0, 1, 0, 1, 0, 1, 1, 0, 0, 1, 0, 32, 0, 48, 0, 0, 0, 22, 0, 0, 0,
        ]);
        image[22..38].copy_from_slice(&[40, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 1, 0, 32, 0]);
        image[62..66].fill(255);
        std::fs::write(&path, image).unwrap();
        assert!(load_icon_from_file(&wide, -1, 0).is_err());
        assert!(load_icon_from_file(&wide, 0, -1).is_err());
        let first = load_icon_from_file(&wide, 0, 0).unwrap();
        let second = load_icon_from_file(&wide, 1, 1).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(load_icon_from_file(&wide, 0, 0).is_err());
        assert_ne!(first.raw(), second.raw());
        assert_eq!(first.cleanup(), Cleanup::DestroyIcon);
        first.close().unwrap();
        second.close().unwrap();
    }

    #[cfg(target_pointer_width = "64")]
    pub(super) fn fake_plan(
        function: usize,
        parameters: Vec<Parameter>,
        return_type: Option<Type>,
        parameter_aggregates: Vec<Option<Arc<NativeAggregateLayout>>>,
        return_aggregate: Option<Arc<NativeAggregateLayout>>,
    ) -> Arc<CallPlan> {
        let mut plan = Arc::try_unwrap(
            unsafe {
                CallPlan::new(CallPlanSpec {
                    dll: "kernel32.dll".into(),
                    entry_point: "GetLastError".into(),
                    parameters,
                    return_type,
                    return_cleanup: Cleanup::None,
                    success_rule: SuccessRule::Always,
                    capture_last_error: false,
                    calling_convention: CallingConvention::System,
                    parameter_aggregates,
                    return_aggregate,
                })
            }
            .unwrap(),
        )
        .unwrap();
        plan.function = function;
        Arc::new(plan)
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn flat_abi_round_trips_every_scalar_width() {
        macro_rules! check {
            ($native:ty, $typ:ident, $variant:ident, $value:expr) => {{
                extern "system" fn echo(value: $native) -> $native {
                    value
                }
                let plan = fake_plan(
                    echo as *const () as usize,
                    vec![Parameter::input(Type::$typ, false)],
                    Some(Type::$typ),
                    vec![None],
                    None,
                );
                let output = unsafe { plan.invoke(&[Value::$variant($value)]) }.unwrap();
                let Some(Value::$variant(value)) = output.return_value else {
                    panic!("native ABI returned the wrong scalar kind");
                };
                assert_eq!(value, $value);
            }};
        }
        check!(i32, Bool32, Bool, true);
        check!(i8, I8, I8, -123);
        check!(u8, U8, U8, 250);
        check!(i16, I16, I16, -30_000);
        check!(u16, U16, U16, 60_000);
        check!(i32, I32, I32, -2_000_000_000);
        check!(u32, U32, U32, 4_000_000_000);
        check!(i64, I64, I64, i64::MIN + 1);
        check!(u64, U64, U64, u64::MAX - 1);
        check!(f32, F32, F32, 12.5);
        check!(f64, F64, F64, -123.25);
        let mut byte = 7u8;
        check!(*mut c_void, Pointer, Pointer, (&mut byte as *mut u8).cast());
        check!(usize, Handle, Handle, usize::MAX - 1);
        check!(usize, FunctionPointer, FunctionPointer, usize::MAX - 2);
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn flat_guid_values_and_returns_preserve_full_aggregate_abi() {
        extern "system" fn echo(value: windows_core::GUID) -> windows_core::GUID {
            value
        }
        let layout =
            NativeAggregateLayout::new("Tests.GUID", 16, 4, crate::abi::guid_libffi_type())
                .unwrap();
        let plan = fake_plan(
            echo as *const () as usize,
            vec![Parameter::input(Type::Pointer, false)],
            None,
            vec![Some(Arc::clone(&layout))],
            Some(Arc::clone(&layout)),
        );
        let input = windows_core::GUID::from_u128(0x00112233_4455_6677_8899_aabbccddeeff);
        let result = unsafe {
            plan.invoke(&[Value::Aggregate {
                layout,
                pointer: (&input as *const windows_core::GUID).cast_mut().cast(),
            }])
        }
        .unwrap();
        let Some(Value::OwnedAggregate { bytes, .. }) = result.return_value else {
            panic!("GUID aggregate return was lost");
        };
        assert_eq!(bytes.len(), 16);
        assert_eq!(
            unsafe { bytes.as_ptr().cast::<windows_core::GUID>().read_unaligned() },
            input
        );
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn flat_mixed_aggregate_return_and_identity_are_validated() {
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct Pair {
            integer: u32,
            floating: f64,
        }
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn echo(value: Pair) -> Pair {
            CALLS.fetch_add(1, Ordering::SeqCst);
            value
        }
        let layout = NativeAggregateLayout::new(
            "Tests.Pair",
            16,
            8,
            FfiType::structure([FfiType::u32(), FfiType::f64()]),
        )
        .unwrap();
        let wrong = NativeAggregateLayout::new(
            "Tests.Other",
            16,
            8,
            FfiType::structure([FfiType::u32(), FfiType::f64()]),
        )
        .unwrap();
        let wrong_abi = NativeAggregateLayout::new(
            "Tests.Pair",
            16,
            8,
            FfiType::structure([FfiType::u32(), FfiType::u64()]),
        )
        .unwrap();
        let plan = fake_plan(
            echo as *const () as usize,
            vec![Parameter::input(Type::Pointer, false)],
            None,
            vec![Some(Arc::clone(&layout))],
            Some(Arc::clone(&layout)),
        );
        let input = Pair {
            integer: 42,
            floating: 12.5,
        };
        CALLS.store(0, Ordering::SeqCst);
        assert!(
            unsafe {
                plan.invoke(&[Value::Aggregate {
                    layout: wrong,
                    pointer: (&input as *const Pair).cast_mut().cast(),
                }])
            }
            .is_err()
        );
        assert_eq!(CALLS.load(Ordering::SeqCst), 0);
        assert!(
            unsafe {
                plan.invoke(&[Value::Aggregate {
                    layout: wrong_abi,
                    pointer: (&input as *const Pair).cast_mut().cast(),
                }])
            }
            .is_err()
        );
        assert_eq!(CALLS.load(Ordering::SeqCst), 0);
        let result = unsafe {
            plan.invoke(&[Value::Aggregate {
                layout,
                pointer: (&input as *const Pair).cast_mut().cast(),
            }])
        }
        .unwrap();
        let Some(Value::OwnedAggregate { bytes, .. }) = result.return_value else {
            panic!("mixed aggregate return was lost");
        };
        let output = unsafe { bytes.as_ptr().cast::<Pair>().read_unaligned() };
        assert_eq!((output.integer, output.floating), (42, 12.5));
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn aggregate_libffi_size_and_alignment_must_match_native_layout() {
        assert!(
            NativeAggregateLayout::new(
                "Tests.WrongSize",
                16,
                8,
                FfiType::structure([FfiType::u64()]),
            )
            .is_err()
        );
        assert!(
            NativeAggregateLayout::new(
                "Tests.WrongAlignment",
                8,
                4,
                FfiType::structure([FfiType::u64()]),
            )
            .is_err()
        );
        assert!(NativeAggregateLayout::new("Tests.NotAggregate", 8, 8, FfiType::u64()).is_err());
    }

    #[test]
    fn failed_resource_close_retains_exact_value_for_retry() {
        // RegCloseKey validates invalid HKEY bits without dereferencing them.
        let resource = OwnedResource::try_new(0x1234_567b, Cleanup::RegCloseKey).unwrap();
        for _ in 0..2 {
            let error = resource.close().unwrap_err();
            assert_eq!(error.code(), hresult_from_win32(6));
            assert_eq!(resource.raw(), 0x1234_567b);
            assert_eq!(resource.cleanup(), Cleanup::RegCloseKey);
        }
    }

    #[cfg(not(all(windows, target_pointer_width = "32")))]
    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[cfg(not(all(windows, target_pointer_width = "32")))]
    fn mul_div_plan() -> Arc<CallPlan> {
        unsafe {
            CallPlan::new(CallPlanSpec {
                dll: "kernel32.dll".into(),
                entry_point: "MulDiv".into(),
                parameters: vec![
                    Parameter::input(Type::I32, false),
                    Parameter::input(Type::I32, false),
                    Parameter::input(Type::I32, false),
                ],
                return_type: Some(Type::I32),
                return_cleanup: Cleanup::None,
                success_rule: SuccessRule::Always,
                capture_last_error: false,
                calling_convention: CallingConvention::System,
                parameter_aggregates: vec![None; 3],
                return_aggregate: None,
            })
        }
        .unwrap()
    }

    #[test]
    fn immutable_plan_invokes_exact_scalar_signature() {
        #[cfg(target_pointer_width = "64")]
        {
            let plan = mul_div_plan();
            let result =
                unsafe { plan.invoke(&[Value::I32(100), Value::I32(3), Value::I32(2)]) }.unwrap();
            assert!(matches!(result.return_value, Some(Value::I32(150))));
            assert!(result.outputs.is_empty());
        }
    }

    #[test]
    fn immutable_plan_rejects_wrong_argument_kind_before_dispatch() {
        #[cfg(target_pointer_width = "64")]
        {
            let plan = mul_div_plan();
            let error = unsafe { plan.invoke(&[Value::U32(100), Value::I32(3), Value::I32(2)]) }
                .unwrap_err();
            assert!(error.message().contains("does not match I32"));
        }
    }

    #[test]
    fn cdecl_plan_invokes_ldap_scalar_export() {
        #[cfg(target_pointer_width = "64")]
        {
            let plan = unsafe {
                CallPlan::new(CallPlanSpec {
                    dll: "wldap32.dll".into(),
                    entry_point: "LdapGetLastError".into(),
                    parameters: vec![],
                    return_type: Some(Type::U32),
                    return_cleanup: Cleanup::None,
                    success_rule: SuccessRule::Always,
                    capture_last_error: false,
                    calling_convention: CallingConvention::Cdecl,
                    parameter_aggregates: vec![],
                    return_aggregate: None,
                })
            }
            .unwrap();
            assert_eq!(plan.calling_convention(), CallingConvention::Cdecl);
            let result = unsafe { plan.invoke(&[]) }.unwrap();
            assert!(matches!(result.return_value, Some(Value::U32(_))));
        }
    }

    #[cfg(not(all(windows, target_pointer_width = "32")))]
    #[test]
    fn system32_policy_rejects_paths() {
        assert!(!is_bare_system_module_name(
            r"C:\Windows\System32\kernel32.dll"
        ));
        assert!(is_bare_system_module_name("kernel32.dll"));
    }

    #[cfg(all(windows, target_pointer_width = "32"))]
    #[test]
    fn x86_plan_binding_fails_before_loading_or_dispatch() {
        let error = unsafe {
            CallPlan::new(CallPlanSpec {
                dll: "kernel32.dll".into(),
                entry_point: "MulDiv".into(),
                parameters: vec![
                    Parameter::input(Type::I32, false),
                    Parameter::input(Type::I32, false),
                    Parameter::input(Type::I32, false),
                ],
                return_type: Some(Type::I32),
                return_cleanup: Cleanup::None,
                success_rule: SuccessRule::Always,
                capture_last_error: false,
                calling_convention: CallingConvention::System,
                parameter_aggregates: vec![None; 3],
                return_aggregate: None,
            })
        }
        .unwrap_err();
        assert!(error.message().contains("reject 32-bit targets"));
    }

    #[test]
    fn call_plan_is_publishable_across_threads() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<CallPlan>();
    }

    #[test]
    fn hresult_success_rule_accepts_s_false_and_rejects_failures() {
        assert!(success_matches(SuccessRule::HResultSucceeded, Some(&AbiValue::I32(1))).unwrap());
        assert!(!success_matches(SuccessRule::HResultSucceeded, Some(&AbiValue::I32(-1))).unwrap());
    }

    #[test]
    fn failed_direct_handle_sentinel_is_never_cleaned() {
        outcome_tests::reset();
        let result = NativeReturn {
            value: Some(AbiValue::Pointer(usize::MAX as *mut c_void)),
            cleanup: result_cleanup(ResultPolicy::Undefined {}),
        };
        drop(result);
        assert_eq!(outcome_tests::cleanup_count_for(usize::MAX), 0);
    }

    #[test]
    fn registry_handle_output_is_adopted_only_on_success() {
        #[cfg(target_pointer_width = "64")]
        {
            let plan = unsafe {
                CallPlan::new(CallPlanSpec {
                    dll: "advapi32.dll".into(),
                    entry_point: "RegOpenKeyExW".into(),
                    parameters: vec![
                        Parameter::input(Type::Handle, false),
                        Parameter::input(Type::Pointer, false),
                        Parameter::input(Type::U32, false),
                        Parameter::input(Type::U32, false),
                        Parameter::output(Type::Handle, Cleanup::RegCloseKey),
                    ],
                    return_type: Some(Type::I32),
                    return_cleanup: Cleanup::None,
                    success_rule: SuccessRule::ReturnZero,
                    capture_last_error: false,
                    calling_convention: CallingConvention::System,
                    parameter_aggregates: vec![None; 5],
                    return_aggregate: None,
                })
            }
            .unwrap();
            let existing = wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
            let opened = unsafe {
                plan.invoke(&[
                    Value::Handle(0x80000002),
                    Value::Pointer(existing.as_ptr() as *mut c_void),
                    Value::U32(0),
                    Value::U32(0x20019),
                ])
            }
            .unwrap();
            assert!(opened.succeeded);
            let resource = opened.outputs[0].resource().unwrap();
            assert_ne!(resource.raw(), 0);
            let wrong_cleanup = unsafe {
                CallPlan::new(CallPlanSpec {
                    dll: "kernel32.dll".into(),
                    entry_point: "CloseHandle".into(),
                    parameters: vec![Parameter {
                        typ: Type::Handle,
                        direction: Direction::In,
                        nullable: false,
                        cleanup: Cleanup::None,
                        consumes_resource: true,
                        resource_cleanup: Cleanup::CloseHandle,
                    }],
                    return_type: Some(Type::Bool32),
                    return_cleanup: Cleanup::None,
                    success_rule: SuccessRule::ReturnNonZero,
                    capture_last_error: true,
                    calling_convention: CallingConvention::System,
                    parameter_aggregates: vec![None],
                    return_aggregate: None,
                })
            }
            .unwrap();
            let error = unsafe { wrong_cleanup.invoke(&[Value::Resource(Arc::clone(resource))]) }
                .unwrap_err();
            assert!(error.message().contains("cleanup kind does not match"));
            assert!(!resource.is_closed());
            let close = unsafe {
                CallPlan::new(CallPlanSpec {
                    dll: "advapi32.dll".into(),
                    entry_point: "RegCloseKey".into(),
                    parameters: vec![Parameter {
                        typ: Type::Handle,
                        direction: Direction::In,
                        nullable: false,
                        cleanup: Cleanup::None,
                        consumes_resource: true,
                        resource_cleanup: Cleanup::RegCloseKey,
                    }],
                    return_type: Some(Type::I32),
                    return_cleanup: Cleanup::None,
                    success_rule: SuccessRule::ReturnZero,
                    capture_last_error: false,
                    calling_convention: CallingConvention::System,
                    parameter_aggregates: vec![None],
                    return_aggregate: None,
                })
            }
            .unwrap();
            let raw_error = unsafe { close.invoke(&[Value::Handle(resource.raw())]) }.unwrap_err();
            assert!(
                raw_error
                    .message()
                    .contains("require a managed resource object")
            );
            assert!(!resource.is_closed());
            let closed = unsafe { close.invoke(&[Value::Resource(Arc::clone(resource))]) }.unwrap();
            assert!(closed.succeeded);
            assert!(resource.is_closed());
            resource.close().unwrap();

            let missing = wide(r"SOFTWARE\DynWinRT\DefinitelyMissing");
            let failed = unsafe {
                plan.invoke(&[
                    Value::Handle(0x80000002),
                    Value::Pointer(missing.as_ptr() as *mut c_void),
                    Value::U32(0),
                    Value::U32(0x20019),
                ])
            }
            .unwrap();
            assert!(!failed.succeeded);
            assert!(matches!(failed.outputs[0], Value::Handle(0)));
        }
    }

    #[test]
    fn native_aggregate_layout_rejects_excessive_sizes() {
        let error = NativeAggregateLayout::new(
            "Tests.Huge",
            MAX_NATIVE_AGGREGATE_SIZE + 8,
            8,
            FfiType::structure(vec![FfiType::u64()]),
        )
        .unwrap_err();
        assert!(error.message().contains("invalid native aggregate"));
    }

    #[test]
    fn global_alloc_resource_uses_global_free_once() {
        use windows::Win32::System::Memory::{GMEM_FIXED, GlobalAlloc};

        let allocation = unsafe { GlobalAlloc(GMEM_FIXED, 32) }.unwrap();
        let resource = OwnedResource::try_new(allocation.0 as usize, Cleanup::GlobalFree).unwrap();
        assert!(!resource.is_closed());
        resource.close().unwrap();
        assert!(resource.is_closed());
        resource.close().unwrap();
    }

    #[test]
    fn consuming_call_lock_rejects_an_async_lease() {
        use windows::Win32::System::Memory::{GMEM_FIXED, GlobalAlloc};

        let allocation = unsafe { GlobalAlloc(GMEM_FIXED, 32) }.unwrap();
        let resource =
            unsafe { OwnedResource::adopt(allocation.0 as usize, Cleanup::GlobalFree) }.unwrap();
        let lease = resource.async_lease(Cleanup::GlobalFree).unwrap();
        let error = resource.lock_for_call(ResourceAccess::Consume).unwrap_err();
        assert!(error.message().contains("asynchronous I/O is pending"));
        drop(lease);

        let guard = resource.lock_for_call(ResourceAccess::Consume).unwrap();
        assert_eq!(guard.raw(), allocation.0 as usize);
        drop(guard);
        resource.close().unwrap();
    }

    #[test]
    fn async_lease_creation_is_atomic_with_consumption() {
        use windows::Win32::System::Memory::{GMEM_FIXED, GlobalAlloc};
        let allocation = unsafe { GlobalAlloc(GMEM_FIXED, 16) }.unwrap();
        let resource =
            unsafe { OwnedResource::adopt(allocation.0 as usize, Cleanup::GlobalFree) }.unwrap();
        let mut consuming = resource.lock_for_call(ResourceAccess::Consume).unwrap();
        let other = Arc::clone(&resource);
        let (started, ready) = std::sync::mpsc::channel();
        let acquiring = std::thread::spawn(move || {
            started.send(()).unwrap();
            other.async_lease(Cleanup::GlobalFree)
        });
        ready.recv().unwrap();
        assert!(!resource.has_async_leases());
        unsafe { Cleanup::GlobalFree.run(consuming.raw()) }.unwrap();
        consuming.mark_consumed();
        drop(consuming);
        let result = acquiring.join().unwrap();
        assert!(result.is_err());
        assert!(resource.is_closed());
        assert!(!resource.has_async_leases());
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn void_exports_capture_last_error_without_a_synthetic_return() {
        let plan = unsafe {
            CallPlan::new(CallPlanSpec {
                dll: "kernel32.dll".into(),
                entry_point: "SetLastError".into(),
                parameters: vec![Parameter::input(Type::U32, false)],
                return_type: None,
                return_cleanup: Cleanup::None,
                success_rule: SuccessRule::Always,
                capture_last_error: true,
                calling_convention: CallingConvention::System,
                parameter_aggregates: vec![None],
                return_aggregate: None,
            })
        }
        .unwrap();
        let result = unsafe { plan.invoke(&[Value::U32(1234)]) }.unwrap();
        assert!(result.succeeded);
        assert!(result.return_value.is_none());
        assert!(result.outputs.is_empty());
        assert_eq!(result.last_error, Some(1234));
    }

    #[test]
    fn last_error_is_captured_with_the_native_result() {
        #[cfg(target_pointer_width = "64")]
        {
            let plan = unsafe {
                CallPlan::new(CallPlanSpec {
                    dll: "kernel32.dll".into(),
                    entry_point: "GetModuleHandleW".into(),
                    parameters: vec![Parameter::input(Type::Pointer, false)],
                    return_type: Some(Type::Handle),
                    return_cleanup: Cleanup::None,
                    success_rule: SuccessRule::Always,
                    capture_last_error: true,
                    calling_convention: CallingConvention::System,
                    parameter_aggregates: vec![None],
                    return_aggregate: None,
                })
            }
            .unwrap();
            let missing = wide("dynwinrt-module-that-is-not-loaded.dll");
            let result =
                unsafe { plan.invoke(&[Value::Pointer(missing.as_ptr() as *mut c_void)]) }.unwrap();
            assert!(matches!(result.return_value, Some(Value::Handle(0))));
            assert_eq!(result.last_error, Some(126));
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn direct_fast_path_classification_and_execution_cover_0_to_4_args_and_fallback() {
        // 0-arg GetCurrentProcessId uses direct fast path and matches real PID.
        let pid_plan = unsafe {
            CallPlan::new(CallPlanSpec {
                dll: "kernel32.dll".into(),
                entry_point: "GetCurrentProcessId".into(),
                parameters: vec![],
                return_type: Some(Type::U32),
                return_cleanup: Cleanup::None,
                success_rule: SuccessRule::Always,
                capture_last_error: false,
                calling_convention: CallingConvention::System,
                parameter_aggregates: vec![],
                return_aggregate: None,
            })
        }
        .unwrap();
        assert!(pid_plan.uses_direct_fast_path());
        let expected_pid = unsafe { windows::Win32::System::Threading::GetCurrentProcessId() };
        let pid_res = unsafe { pid_plan.invoke(&[]) }.unwrap();
        assert!(pid_res.succeeded);
        assert!(matches!(pid_res.return_value, Some(Value::U32(v)) if v == expected_pid));
        assert!(pid_res.outputs.is_empty());

        // 4-arg direct plan with In, In, InOut, In -> return + 1 output.
        extern "system" fn combine4(a: i32, b: u32, inout_c: *mut i64, d: i8) -> i64 {
            let prev = unsafe { *inout_c };
            let updated = prev + i64::from(a) + i64::from(b);
            unsafe { *inout_c = updated };
            updated + i64::from(d)
        }
        let plan4 = fake_plan(
            combine4 as *const () as usize,
            vec![
                Parameter::input(Type::I32, false),
                Parameter::input(Type::U32, false),
                Parameter::input_output(Type::I64, false, Cleanup::None),
                Parameter::input(Type::I8, false),
            ],
            Some(Type::I64),
            vec![None; 4],
            None,
        );
        assert!(plan4.uses_direct_fast_path());
        let res4 = unsafe {
            plan4.invoke(&[
                Value::I32(-10),
                Value::U32(25),
                Value::I64(100),
                Value::I8(-5),
            ])
        }
        .unwrap();
        assert!(matches!(res4.return_value, Some(Value::I64(110))));
        assert_eq!(res4.outputs.len(), 1);
        assert!(matches!(res4.outputs[0], Value::I64(115)));

        // > 4 args falls back to general inline-buffer libffi path and executes accurately.
        extern "system" fn sum5(a: i32, b: i32, c: i32, d: i32, e: i32) -> i32 {
            a + b + c + d + e
        }
        let plan5 = fake_plan(
            sum5 as *const () as usize,
            vec![Parameter::input(Type::I32, false); 5],
            Some(Type::I32),
            vec![None; 5],
            None,
        );
        assert!(!plan5.uses_direct_fast_path());
        let res5 = unsafe {
            plan5.invoke(&[
                Value::I32(1),
                Value::I32(2),
                Value::I32(3),
                Value::I32(4),
                Value::I32(5),
            ])
        }
        .unwrap();
        assert!(matches!(res5.return_value, Some(Value::I32(15))));

        // Owned return cleanup must bypass direct fast path.
        let owned_plan = unsafe {
            CallPlan::new(CallPlanSpec {
                dll: "kernel32.dll".into(),
                entry_point: "GetCurrentProcessId".into(),
                parameters: vec![],
                return_type: Some(Type::Handle),
                return_cleanup: Cleanup::CloseHandle,
                success_rule: SuccessRule::ReturnValidHandle,
                capture_last_error: true,
                calling_convention: CallingConvention::System,
                parameter_aggregates: vec![],
                return_aggregate: None,
            })
        }
        .unwrap();
        assert!(!owned_plan.uses_direct_fast_path());
    }
}
