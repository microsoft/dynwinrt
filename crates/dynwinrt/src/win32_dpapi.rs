// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Synchronous, non-interactive Windows Data Protection API.

use super::{SystemModule, invalid_argument};
use crate::result::Result;
use std::{ffi::c_void, ptr, sync::OnceLock};
use windows::Win32::Foundation::{E_FAIL, GetLastError, SetLastError};
use windows_core::{Error, HRESULT, PWSTR};

const UI_FORBIDDEN: u32 = 1;
const LOCAL_MACHINE: u32 = 4;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DpapiScope {
    #[default]
    CurrentUser,
    /// Any user on this computer can unprotect the data given the same entropy.
    LocalMachine,
}

#[derive(Debug, Eq, PartialEq)]
pub struct DpapiUnprotectResult {
    pub data: Vec<u8>,
    /// DPAPI returns an empty string for an omitted description.
    pub description: Option<String>,
}

#[repr(C)]
#[derive(Default)]
struct Blob {
    len: u32,
    data: *mut u8,
}

fn checked_len(len: usize) -> Result<u32> {
    u32::try_from(len).map_err(|_| invalid_argument("DPAPI input exceeds DWORD length"))
}

// Both functions only read input blobs during the call, despite the mutable SDK pointers.
fn input(bytes: &[u8]) -> Result<Blob> {
    // CryptProtectData requires a valid pbData even when cbData is zero.
    static EMPTY: u8 = 0;
    Ok(Blob {
        len: checked_len(bytes.len())?,
        data: if bytes.is_empty() {
            ptr::from_ref(&EMPTY)
        } else {
            bytes.as_ptr()
        }
        .cast_mut(),
    })
}

struct Api {
    protect: unsafe extern "system" fn(
        *const Blob,
        *const u16,
        *const Blob,
        *mut c_void,
        *mut c_void,
        u32,
        *mut Blob,
    ) -> i32,
    unprotect: unsafe extern "system" fn(
        *const Blob,
        *mut *mut u16,
        *const Blob,
        *mut c_void,
        *mut c_void,
        u32,
        *mut Blob,
    ) -> i32,
    free: unsafe extern "system" fn(*mut c_void) -> *mut c_void,
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<Api> = OnceLock::new();
    if API.get().is_none() {
        // Cached System32 modules outlive the function table and all output guards.
        unsafe {
            let crypt = SystemModule::cached("crypt32.dll")?;
            let kernel = SystemModule::cached("kernel32.dll")?;
            let _ = API.set(Api {
                protect: std::mem::transmute(crypt.export(c"CryptProtectData")?),
                unprotect: std::mem::transmute(crypt.export(c"CryptUnprotectData")?),
                free: std::mem::transmute(kernel.export(c"LocalFree")?),
            });
        }
    }
    Ok(API.get().expect("published DPAPI"))
}

struct Output {
    api: &'static Api,
    blob: Blob,
    description: *mut u16,
}

impl Output {
    fn new() -> Result<Self> {
        Ok(Self {
            api: api()?,
            blob: Blob::default(),
            description: ptr::null_mut(),
        })
    }

    fn copy(&self) -> Result<Vec<u8>> {
        let len = self.blob.len as usize;
        if len == 0 {
            return Ok(Vec::new());
        }
        if self.blob.data.is_null() || len > isize::MAX as usize {
            return Err(Error::new(E_FAIL, "Invalid DPAPI output blob").into());
        }
        // Successful DPAPI output remains owned by this guard throughout the copy.
        Ok(unsafe { std::slice::from_raw_parts(self.blob.data, len) }.to_vec())
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        unsafe {
            if !self.blob.data.is_null() {
                for i in 0..self.blob.len as usize {
                    self.blob.data.add(i).write_volatile(0);
                }
                (self.api.free)(self.blob.data.cast());
            }
            if !self.description.is_null() {
                (self.api.free)(self.description.cast());
            }
        }
    }
}

fn failure(context: &str) -> crate::result::Error {
    // Preserve errors already in HRESULT form (e.g. NTE_*).
    let code = unsafe { GetLastError().0 };
    if code == 0 {
        Error::new(E_FAIL, context).into()
    } else {
        Error::from_hresult(HRESULT::from_win32(code)).into()
    }
}

/// Protect borrowed bytes without prompting. The description is not secret.
pub fn protect_data(
    plaintext: &[u8],
    entropy: Option<&[u8]>,
    description: Option<&str>,
    scope: DpapiScope,
) -> Result<Vec<u8>> {
    let data = input(plaintext)?;
    let entropy = entropy.map(input).transpose()?;
    if description.is_some_and(|s| s.contains('\0')) {
        return Err(invalid_argument("DPAPI description contains NUL"));
    }
    let description = description.map(|s| s.encode_utf16().chain([0]).collect::<Vec<_>>());
    let flags = match scope {
        DpapiScope::CurrentUser => UI_FORBIDDEN,
        DpapiScope::LocalMachine => UI_FORBIDDEN | LOCAL_MACHINE,
    };
    let mut out = Output::new()?;
    unsafe {
        SetLastError(Default::default());
        if (out.api.protect)(
            &data,
            description.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            entropy.as_ref().map_or(ptr::null(), ptr::from_ref),
            ptr::null_mut(),
            ptr::null_mut(),
            flags,
            &mut out.blob,
        ) == 0
        {
            return Err(failure("CryptProtectData failed"));
        }
    }
    out.copy()
}

/// Recover bytes using the same optional entropy, without prompting.
pub fn unprotect_data(ciphertext: &[u8], entropy: Option<&[u8]>) -> Result<DpapiUnprotectResult> {
    let data = input(ciphertext)?;
    let entropy = entropy.map(input).transpose()?;
    let mut out = Output::new()?;
    unsafe {
        SetLastError(Default::default());
        if (out.api.unprotect)(
            &data,
            &mut out.description,
            entropy.as_ref().map_or(ptr::null(), ptr::from_ref),
            ptr::null_mut(),
            ptr::null_mut(),
            UI_FORBIDDEN,
            &mut out.blob,
        ) == 0
        {
            return Err(failure("CryptUnprotectData failed"));
        }
    }
    let description = if out.description.is_null() {
        None
    } else {
        // DPAPI supplies a LocalFree-owned, NUL-terminated wide string.
        let s = unsafe { PWSTR(out.description).to_string() }
            .map_err(|_| Error::new(E_FAIL, "Invalid UTF-16 DPAPI description"))?;
        (!s.is_empty()).then_some(s)
    };
    Ok(DpapiUnprotectResult {
        data: out.copy()?,
        description,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::result::Error::WindowsError;
    use windows::Win32::Foundation::E_INVALIDARG;

    #[test]
    fn win32_dpapi_round_trip() {
        for (data, entropy, description, scope) in [
            (b"abc\0".as_slice(), None, None, DpapiScope::default()),
            (b"", None, None, DpapiScope::CurrentUser),
            (b"", Some(b"".as_slice()), None, DpapiScope::CurrentUser),
            (
                b"\xff",
                Some(b"salt"),
                Some("文 🔒"),
                DpapiScope::LocalMachine,
            ),
        ] {
            let blob = protect_data(data, entropy, description, scope).unwrap();
            assert!(!blob.is_empty());
            let result = unprotect_data(&blob, entropy).unwrap();
            assert_eq!(result.data, data);
            assert_eq!(result.description.as_deref(), description);
        }
    }

    #[test]
    fn win32_dpapi_native_failures() {
        let mut blob = protect_data(b"test", Some(b"salt"), None, DpapiScope::default()).unwrap();
        let wrong = unprotect_data(&blob, Some(b"other"));
        blob[0] ^= 1;
        for result in [wrong, unprotect_data(&blob, Some(b"salt"))] {
            assert!(
                matches!(result, Err(WindowsError(e)) if e.code().is_err() && e.code() != E_FAIL)
            );
        }
    }

    #[test]
    fn win32_dpapi_invalid_input() {
        assert!(
            matches!(protect_data(b"", None, Some("a\0b"), DpapiScope::default()), Err(WindowsError(e)) if e.code() == E_INVALIDARG)
        );
        #[cfg(target_pointer_width = "64")]
        assert!(
            matches!(checked_len(u32::MAX as usize + 1), Err(WindowsError(e)) if e.code() == E_INVALIDARG)
        );
    }
}
