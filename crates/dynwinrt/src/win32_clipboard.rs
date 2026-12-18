// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Synchronous CF_UNICODETEXT copies. No global memory pointer escapes a lock.

use super::{SystemModule, invalid_argument, message_window::Win32MessageWindow, win32_failure};
use crate::result::Result;
use std::{ffi::c_void, sync::OnceLock, time::Duration};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, GetLastError, SetLastError};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT};

const CF_UNICODETEXT: u32 = 13;
const MAX_BYTES: usize = 64 * 1024 * 1024;
type Global = *mut c_void;

super::message_window::window_api! {
    user, kernel;
    open: user.c"OpenClipboard" => unsafe extern "system" fn(usize) -> i32,
    close: user.c"CloseClipboard" => unsafe extern "system" fn() -> i32,
    empty: user.c"EmptyClipboard" => unsafe extern "system" fn() -> i32,
    available: user.c"IsClipboardFormatAvailable" => unsafe extern "system" fn(u32) -> i32,
    get: user.c"GetClipboardData" => unsafe extern "system" fn(u32) -> Global,
    set: user.c"SetClipboardData" => unsafe extern "system" fn(u32, Global) -> Global,
    alloc: kernel.c"GlobalAlloc" => unsafe extern "system" fn(u32, usize) -> Global,
    free: kernel.c"GlobalFree" => unsafe extern "system" fn(Global) -> Global,
    lock: kernel.c"GlobalLock" => unsafe extern "system" fn(Global) -> *mut u16,
    unlock: kernel.c"GlobalUnlock" => unsafe extern "system" fn(Global) -> i32,
    size: kernel.c"GlobalSize" => unsafe extern "system" fn(Global) -> usize,
}

fn api(owner: Option<usize>) -> Result<&'static Api> {
    if owner == Some(0) {
        return Err(invalid_argument(
            "expected a nonzero clipboard HWND or None",
        ));
    }
    static API: OnceLock<Api> = OnceLock::new();
    if API.get().is_none() {
        let _ = API.set(Api::load()?);
    }
    Ok(API.get().expect("published clipboard API"))
}

struct ClipboardGuard(&'static Api);

impl ClipboardGuard {
    fn open(api: &'static Api, hwnd: usize) -> Result<Self> {
        let mut retries = 4;
        loop {
            unsafe { SetLastError(Default::default()) };
            if unsafe { (api.open)(hwnd) } != 0 {
                return Ok(Self(api));
            }
            if retries == 0 || unsafe { GetLastError() } != ERROR_ACCESS_DENIED {
                return Err(win32_failure("OpenClipboard failed").into());
            }
            retries -= 1;
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn empty(&self) -> Result<()> {
        unsafe { SetLastError(Default::default()) };
        if unsafe { (self.0.empty)() } == 0 {
            return Err(win32_failure("EmptyClipboard failed").into());
        }
        Ok(())
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe { (self.0.close)() };
    }
}

struct GlobalAllocGuard(&'static Api, Global);

impl Drop for GlobalAllocGuard {
    fn drop(&mut self) {
        unsafe { (self.0.free)(self.1) };
    }
}

struct GlobalLockGuard(&'static Api, Global, *mut u16);

impl GlobalLockGuard {
    fn new(api: &'static Api, handle: Global) -> Result<Self> {
        let ptr = unsafe {
            SetLastError(Default::default());
            (api.lock)(handle)
        };
        if ptr.is_null() {
            return Err(win32_failure("GlobalLock failed").into());
        }
        Ok(Self(api, handle, ptr))
    }
}

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        unsafe { (self.0.unlock)(self.1) };
    }
}

/// Copy text up to the first NUL, or return None when no Unicode text is available.
pub fn read_clipboard_text(owner_hwnd: Option<usize>) -> Result<Option<Vec<u16>>> {
    let api = api(owner_hwnd)?;
    let _clipboard = ClipboardGuard::open(api, owner_hwnd.unwrap_or_default())?;
    if unsafe { (api.available)(CF_UNICODETEXT) } == 0 {
        return Ok(None);
    }
    let handle = unsafe {
        SetLastError(Default::default());
        (api.get)(CF_UNICODETEXT)
    };
    if handle.is_null() {
        return Err(win32_failure("GetClipboardData failed").into());
    }
    // SAFETY: the clipboard remains open and the system owns this HGLOBAL.
    unsafe { copy_text(api, handle) }.map(Some)
}

unsafe fn copy_text(api: &'static Api, handle: Global) -> Result<Vec<u16>> {
    let bytes = unsafe {
        SetLastError(Default::default());
        (api.size)(handle)
    };
    if bytes == 0 {
        if unsafe { GetLastError() }.0 != 0 {
            return Err(win32_failure("GlobalSize failed").into());
        }
        return Ok(Vec::new());
    }
    if bytes > MAX_BYTES {
        return Err(invalid_argument("clipboard text exceeds 64 MiB"));
    }
    // GlobalSize includes potentially uninitialized padding after the NUL.
    // Inspect only complete units and never form a slice over the padding.
    let lock = GlobalLockGuard::new(api, handle)?;
    let mut units = Vec::new();
    for i in 0..bytes / 2 {
        let unit = unsafe { lock.2.add(i).read() };
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    Ok(units)
}

/// Replace all clipboard formats with a single NUL-terminated Unicode string.
pub fn write_clipboard_text(units: &[u16], owner_hwnd: Option<usize>) -> Result<()> {
    let bytes = units
        .len()
        .checked_add(1)
        .and_then(|n| n.checked_mul(2))
        .filter(|&n| n <= MAX_BYTES)
        .ok_or_else(|| invalid_argument("clipboard text exceeds 64 MiB"))?;
    if units.contains(&0) {
        return Err(invalid_argument("clipboard text cannot contain NUL"));
    }
    if char::decode_utf16(units.iter().copied()).any(|unit| unit.is_err()) {
        return Err(invalid_argument(
            "clipboard text contains ill-formed UTF-16",
        ));
    }
    let api = api(owner_hwnd)?;
    // Also zero any allocator padding before handing the block to another process.
    let handle = unsafe {
        SetLastError(Default::default());
        (api.alloc)((GMEM_MOVEABLE | GMEM_ZEROINIT).0, bytes)
    };
    if handle.is_null() {
        return Err(win32_failure("GlobalAlloc failed").into());
    }
    let allocation = GlobalAllocGuard(api, handle);
    {
        let lock = GlobalLockGuard::new(api, handle)?;
        unsafe {
            std::ptr::copy_nonoverlapping(units.as_ptr(), lock.2, units.len());
            lock.2.add(units.len()).write(0);
        }
    }
    // OpenClipboard(NULL) followed by EmptyClipboard leaves no owner, which
    // can make SetClipboardData fail. Keep a real HWND alive through close.
    let temporary;
    let hwnd = match owner_hwnd {
        Some(hwnd) => hwnd,
        None => {
            temporary = Win32MessageWindow::new()?.0;
            temporary.hwnd()?
        }
    };
    let clipboard = ClipboardGuard::open(api, hwnd)?;
    clipboard.empty()?;
    unsafe { SetLastError(Default::default()) };
    if unsafe { (api.set)(CF_UNICODETEXT, handle) }.is_null() {
        return Err(win32_failure("SetClipboardData failed").into());
    }
    std::mem::forget(allocation); // Ownership transferred to the system.
    Ok(())
}

/// Remove all formats from the clipboard.
pub fn clear_clipboard(owner_hwnd: Option<usize>) -> Result<()> {
    ClipboardGuard::open(api(owner_hwnd)?, owner_hwnd.unwrap_or_default())?.empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static CLIPBOARD: Mutex<()> = Mutex::new(());

    #[test]
    fn bounded_copy_accepts_unterminated_blocks_and_stops_at_first_nul() {
        let api = api(None).unwrap();
        let handle = unsafe { (api.alloc)((GMEM_MOVEABLE | GMEM_ZEROINIT).0, 16) };
        assert!(!handle.is_null());
        let _allocation = GlobalAllocGuard(api, handle);
        let len = unsafe { (api.size)(handle) } / 2;
        {
            let lock = GlobalLockGuard::new(api, handle).unwrap();
            unsafe { std::slice::from_raw_parts_mut(lock.2, len) }.fill(65);
        }
        assert_eq!(unsafe { copy_text(api, handle) }.unwrap(), vec![65; len]);
        {
            let lock = GlobalLockGuard::new(api, handle).unwrap();
            unsafe { lock.2.add(1).write(0) };
        }
        assert_eq!(unsafe { copy_text(api, handle) }.unwrap(), [65]);
    }

    #[test]
    fn rejects_embedded_nul_before_open() {
        assert!(
            write_clipboard_text(&[65, 0, 66], Some(0))
                .unwrap_err()
                .message()
                .contains("NUL")
        );
    }

    #[test]
    fn rejects_unpaired_surrogates_before_open() {
        for unit in [0xd800, 0xdc00] {
            let error = write_clipboard_text(&[unit], Some(0)).unwrap_err();
            assert!(error.message().contains("ill-formed UTF-16"));
        }
    }

    #[test]
    fn live_clipboard_round_trip() {
        if std::env::var("DYNWINRT_TEST_CLIPBOARD").as_deref() != Ok("1")
            && std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        {
            return;
        }
        let _serial = CLIPBOARD.lock().unwrap();
        let saved = read_clipboard_text(None).unwrap();
        let result = std::panic::catch_unwind(|| {
            for text in ["ASCII", "中文 🌍", ""] {
                let units: Vec<_> = text.encode_utf16().collect();
                write_clipboard_text(&units, None).unwrap();
                assert_eq!(read_clipboard_text(None).unwrap(), Some(units));
            }
            clear_clipboard(None).unwrap();
            assert_eq!(read_clipboard_text(None).unwrap(), None);
        });
        match saved {
            Some(units) => write_clipboard_text(&units, None).unwrap(),
            None => clear_clipboard(None).unwrap(),
        }
        if let Err(payload) = result {
            std::panic::resume_unwind(payload);
        }
    }
}
