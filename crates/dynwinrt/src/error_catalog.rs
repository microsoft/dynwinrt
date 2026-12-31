// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Stable diagnostics independent of localized Windows descriptions and host exception types.

use crate::{Error, win32::CallError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorLanguage {
    JavaScript,
    Python,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorSurface {
    WinRt,
    Com,
    Win32,
    Unknown,
}

impl ErrorSurface {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WinRt => "winrt",
            Self::Com => "com",
            Self::Win32 => "win32",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ErrorClassification {
    pub code: &'static str,
    pub remediation: Option<&'static str>,
    pub retryable: bool,
}

impl ErrorClassification {
    pub fn for_surface(mut self, surface: ErrorSurface) -> Self {
        if surface == ErrorSurface::Com && self.code == "ERR_CLASS_NOT_REGISTERED" {
            self.remediation = Some(
                r"Check the CLSID spelling and COM server registration under HKCR\CLSID. For an in-process server, match the process architecture (x64, ARM64 or x86).",
            );
        }
        self
    }

    /// Only these five HRESULTs historically appended guidance to the message.
    pub fn desktop_hint(self, hresult: i32) -> Option<&'static str> {
        match hresult as u32 {
            0x800401F0 | 0x80010106 | 0x8001010E | 0x80073D54 | 0x80040154 => self.remediation,
            _ => None,
        }
    }
}

const fn fallback(code: &'static str) -> ErrorClassification {
    ErrorClassification {
        code,
        remediation: None,
        retryable: false,
    }
}

struct Entry {
    hresults: &'static [u32],
    code: &'static str,
    guidance: &'static str,
    python: Option<&'static str>,
    retryable: bool,
}

impl Entry {
    const fn new(hresults: &'static [u32], code: &'static str, guidance: &'static str) -> Self {
        Self {
            hresults,
            code,
            guidance,
            python: None,
            retryable: false,
        }
    }

    const fn python(self, text: &'static str) -> Self {
        Self {
            python: Some(text),
            ..self
        }
    }

    const fn retryable(self) -> Self {
        Self {
            retryable: true,
            ..self
        }
    }

    fn classify(&self, lang: ErrorLanguage) -> ErrorClassification {
        ErrorClassification {
            code: self.code,
            remediation: Some(match lang {
                ErrorLanguage::JavaScript => self.guidance,
                ErrorLanguage::Python => self.python.unwrap_or(self.guidance),
            }),
            retryable: self.retryable,
        }
    }
}

const CATALOG: &[Entry] = &[
    Entry::new(&[0x800401F0], "ERR_COM_NOT_INITIALIZED",
        "Initialize COM/WinRT on this thread with enterRoApartment() (use RO_INIT_SINGLETHREADED for UI threads).")
        .python("COM/WinRT is not initialized on this thread; ordinary WinRT APIs initialize \
            an implicit MTA automatically, or use `with dynwinrt.RoApartment():` \
            (`RO_INIT_SINGLETHREADED` for STA/UI threads) when explicit apartment control is needed."),
    Entry::new(&[0x80010106], "ERR_COM_CHANGED_MODE",
        "Do not mix STA and MTA on one thread; use a dedicated worker thread for a different apartment model."),
    Entry::new(&[0x8001010E], "ERR_COM_WRONG_THREAD",
        "Dispatch the call back to the object's owning UI/STA thread."),
    Entry::new(&[0x80073D54], "ERR_APPMODEL_NO_PACKAGE",
        "Provide package identity with MSIX or sparse package registration, or use an unpackaged alternative such as GetForWindow where supported."),
    Entry::new(&[0x80040154, 0x80040111], "ERR_CLASS_NOT_REGISTERED",
        "For an unregistered class, initialize the Windows App SDK with initWinappsdk() or register the component directory with addComponentDllDirectory().")
        .python("For an unregistered class, initialize the Windows App SDK with init_winappsdk() or register the component directory with add_component_dll_directory()."),
    Entry::new(&[0x80004002], "ERR_NO_INTERFACE", "Check that the object implements the requested interface."),
    Entry::new(&[0x80070005], "ERR_ACCESS_DENIED", "Check the caller's permissions and required capabilities."),
    Entry::new(&[0x80070578], "ERR_INVALID_WINDOW_HANDLE", "Pass a valid HWND for a window that is still open."),
    Entry::new(&[0x80000013], "ERR_WINRT_CLOSED", "Acquire a new instance instead of using a closed object."),
    Entry::new(&[0x8000000E, 0x8000000D], "ERR_WINRT_ILLEGAL_METHOD_CALL", "Check the object's state and the required call order."),
    Entry::new(&[0x8001010A, 0x800700AA, 0x800401D0], "ERR_TRANSIENT_BUSY", "Wait for the resource to become available before retrying.").retryable(),
    Entry::new(&[0x80070057], "ERR_INVALID_ARGUMENT", "Check argument types, ranges and nullability."),
    Entry::new(&[0x8007000E], "ERR_OUT_OF_MEMORY", "Release unused memory or reduce the allocation size."),
    Entry::new(&[0x80004001], "ERR_NOT_IMPLEMENTED", "Check whether the implementation supports this operation."),
    Entry::new(&[], "ERR_WINRT_CANCELED", "Check the cancellation request before starting another operation."),
    Entry::new(&[], "ERR_WINRT_MEMORY_BUFFER_IN_USE", "Release all exported memory views before closing the buffer."),
    Entry::new(&[], "ERR_WIN32_CLEANUP_FAILED", "Retry cleanup on the retained resources, not the original call.").retryable(),
];

pub fn format_hresult_hex(hresult: i32) -> String {
    format!("0x{hresult:08X}")
}

pub const fn extract_win32_error(hresult: i32) -> Option<u32> {
    if hresult as u32 >> 16 == 0x8007 {
        Some(hresult as u32 & 0xffff)
    } else {
        None
    }
}

/// Matches HRESULT_FROM_WIN32, including zero and already negative values.
pub const fn hresult_from_win32(code: u32) -> i32 {
    if code as i32 <= 0 {
        code as i32
    } else {
        (0x80070000 | (code & 0xffff)) as i32
    }
}

fn lookup_hresult(hresult: i32, lang: ErrorLanguage) -> Option<ErrorClassification> {
    CATALOG
        .iter()
        .find(|row| row.hresults.contains(&(hresult as u32)))
        .map(|row| row.classify(lang))
}

pub fn classify_hresult(hresult: i32, lang: ErrorLanguage) -> ErrorClassification {
    lookup_hresult(hresult, lang).unwrap_or(fallback("ERR_WINDOWS_HRESULT"))
}

pub fn classify_win32_error(code: u32, lang: ErrorLanguage) -> ErrorClassification {
    // Do not let truncation in HRESULT_FROM_WIN32 alias a larger LastError to a known code.
    u16::try_from(code)
        .ok()
        .and_then(|value| lookup_hresult(hresult_from_win32(value.into()), lang))
        .unwrap_or(fallback("ERR_WIN32_LAST_ERROR"))
}

pub fn desktop_hint(hresult: i32, lang: ErrorLanguage) -> Option<&'static str> {
    classify_hresult(hresult, lang).desktop_hint(hresult)
}

pub fn classify_code(code: &str, lang: ErrorLanguage) -> ErrorClassification {
    match code {
        "ERR_WINDOWS_HRESULT" => return fallback("ERR_WINDOWS_HRESULT"),
        "ERR_WIN32_LAST_ERROR" => return fallback("ERR_WIN32_LAST_ERROR"),
        _ => {}
    }
    // The v1 JS support module uses DYNWINRT_SCOPE_*; preserve the caller's spelling.
    const SCOPES: &[(&str, &str, &str)] = &[
        (
            "DYNWINRT_SCOPE_DISPOSED",
            "ERR_SCOPE_DISPOSED",
            "Create a new lifetime scope before using projected values.",
        ),
        (
            "DYNWINRT_SCOPE_LIFO_VIOLATION",
            "ERR_SCOPE_LIFO_VIOLATION",
            "Dispose nested scopes in reverse creation order.",
        ),
        (
            "DYNWINRT_SCOPE_PENDING_ASYNC",
            "ERR_SCOPE_PENDING_ASYNC",
            "Await pending operations before disposing the scope.",
        ),
        (
            "DYNWINRT_SCOPE_ASYNC_TIMEOUT",
            "ERR_SCOPE_ASYNC_TIMEOUT",
            "Check pending operations and the scope timeout.",
        ),
    ];
    for &(legacy, alias, guidance) in SCOPES {
        if code == legacy || code == alias {
            return Entry::new(&[], if code == legacy { legacy } else { alias }, guidance)
                .classify(lang);
        }
    }
    CATALOG
        .iter()
        .find(|row| row.code == code)
        .map_or(fallback("ERR_UNKNOWN"), |row| row.classify(lang))
}

pub fn classify_dynwinrt_error(error: &Error, lang: ErrorLanguage) -> ErrorClassification {
    match error {
        Error::WindowsError(err) => classify_hresult(err.code().0, lang),
        Error::Canceled => classify_code("ERR_WINRT_CANCELED", lang),
        Error::MemoryBufferInUse { .. } => classify_code("ERR_WINRT_MEMORY_BUFFER_IN_USE", lang),
        _ => fallback("ERR_UNKNOWN"),
    }
}

pub fn classify_call_error(error: &CallError, lang: ErrorLanguage) -> ErrorClassification {
    if error.cleanup_failures().is_empty() {
        classify_dynwinrt_error(error.source_error(), lang)
    } else {
        classify_code("ERR_WIN32_CLEANUP_FAILED", lang)
    }
}

#[cfg(test)]
mod tests {
    use super::ErrorLanguage::{JavaScript, Python};
    use super::*;

    #[test]
    fn known_hresult_aliases_and_retry_policy() {
        for (hr, code) in [
            (0x800401F0u32, "ERR_COM_NOT_INITIALIZED"),
            (0x80010106, "ERR_COM_CHANGED_MODE"),
            (0x8001010E, "ERR_COM_WRONG_THREAD"),
            (0x80073D54, "ERR_APPMODEL_NO_PACKAGE"),
            (0x80040154, "ERR_CLASS_NOT_REGISTERED"),
            (0x80040111, "ERR_CLASS_NOT_REGISTERED"),
            (0x80004002, "ERR_NO_INTERFACE"),
            (0x80070005, "ERR_ACCESS_DENIED"),
            (0x80070578, "ERR_INVALID_WINDOW_HANDLE"),
            (0x80000013, "ERR_WINRT_CLOSED"),
            (0x8000000E, "ERR_WINRT_ILLEGAL_METHOD_CALL"),
            (0x8000000D, "ERR_WINRT_ILLEGAL_METHOD_CALL"),
            (0x8001010A, "ERR_TRANSIENT_BUSY"),
            (0x800700AA, "ERR_TRANSIENT_BUSY"),
            (0x800401D0, "ERR_TRANSIENT_BUSY"),
            (0x80070057, "ERR_INVALID_ARGUMENT"),
            (0x8007000E, "ERR_OUT_OF_MEMORY"),
            (0x80004001, "ERR_NOT_IMPLEMENTED"),
        ] {
            for lang in [JavaScript, Python] {
                let info = classify_hresult(hr as i32, lang);
                assert_eq!(info.code, code);
                assert_eq!(info.retryable, code == "ERR_TRANSIENT_BUSY");
                assert_eq!(info, classify_code(code, lang));
                assert!(info.remediation.is_some());
            }
        }
    }

    #[test]
    fn win32_round_trip_retains_source_specific_fallback() {
        for code in [5, 14, 87, 170, 1400, 15700] {
            let hr = hresult_from_win32(code);
            assert_eq!(extract_win32_error(hr), Some(code));
            assert_eq!(
                classify_win32_error(code, Python),
                classify_hresult(hr, Python)
            );
        }
        assert_eq!(hresult_from_win32(0), 0);
        assert_eq!(hresult_from_win32(0x800401F0), 0x800401F0u32 as i32);
        assert_eq!(extract_win32_error(0x800401F0u32 as i32), None);
        assert_eq!(format_hresult_hex(0x800401F0u32 as i32), "0x800401F0");
        assert_eq!(format_hresult_hex(1), "0x00000001");
        for code in [2, 0x10005, u32::MAX] {
            assert_eq!(
                classify_win32_error(code, Python),
                fallback("ERR_WIN32_LAST_ERROR")
            );
        }
        assert_eq!(
            classify_hresult(hresult_from_win32(2), Python),
            fallback("ERR_WINDOWS_HRESULT")
        );
    }

    #[test]
    fn desktop_messages_keep_language_specific_hints_and_original_boundary() {
        for (hr, js, py) in [
            (
                0x800401F0u32,
                "enterRoApartment()",
                "dynwinrt.RoApartment()",
            ),
            (
                0x80040154,
                "addComponentDllDirectory()",
                "add_component_dll_directory()",
            ),
        ] {
            assert!(desktop_hint(hr as i32, JavaScript).unwrap().contains(js));
            assert!(desktop_hint(hr as i32, Python).unwrap().contains(py));
        }
        assert_eq!(desktop_hint(0x80040111u32 as i32, Python), None);
    }

    #[test]
    fn internal_errors_and_scope_codes() {
        for (err, code) in [
            (Error::Canceled, "ERR_WINRT_CANCELED"),
            (
                Error::MemoryBufferInUse { count: 1 },
                "ERR_WINRT_MEMORY_BUFFER_IN_USE",
            ),
            (Error::TypeNotFound("Example".into()), "ERR_UNKNOWN"),
        ] {
            let info = classify_dynwinrt_error(&err, Python);
            assert_eq!(info.code, code);
            assert!(!info.retryable);
            assert_eq!(classify_call_error(&err.into(), Python), info);
        }
        assert!(classify_code("ERR_WIN32_CLEANUP_FAILED", Python).retryable);
        for code in [
            "DYNWINRT_SCOPE_DISPOSED",
            "ERR_SCOPE_PENDING_ASYNC",
            "ERR_SCOPE_ASYNC_TIMEOUT",
            "DYNWINRT_SCOPE_LIFO_VIOLATION",
        ] {
            let info = classify_code(code, JavaScript);
            assert_eq!(info.code, code);
            assert!(info.remediation.is_some());
            assert!(!info.retryable);
        }
        assert_eq!(
            classify_code("ERR_SCOPE_OTHER", JavaScript),
            fallback("ERR_UNKNOWN")
        );
    }
}
