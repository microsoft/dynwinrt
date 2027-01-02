// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Direct CPython `PyUnicode` ↔ WinRT `HSTRING` UTF-16 conversion helpers.
//!
//! Full API builds read immutable PEP 393 buffers directly. Limited API builds
//! borrow CPython's cached UTF-8 and use the UTF-16 decoder for the reverse path.

use std::ffi::{CStr, c_char, c_int};
#[cfg(not(Py_LIMITED_API))]
use std::{ffi::c_void, mem::MaybeUninit, ptr};

use pyo3::exceptions::{PyOverflowError, PyUnicodeEncodeError};
use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::types::PyString;
use windows::core::HSTRING;

#[cfg(not(Py_LIMITED_API))]
const STACK_WIDE_CAP: usize = 256;

/// Convert a WinRT `HSTRING` (UTF-16LE) directly into a Python `str`.
///
/// - Empty strings return CPython's empty `str` singleton without allocation.
/// - On the full API, pure-BMP strings (no surrogates `0xD800..=0xDFFF`) call
///   `PyUnicode_FromKindAndData(PyUnicode_2BYTE_KIND, ...)` directly; CPython
///   scans and compacts ASCII / Latin-1 in C without any Rust UTF-8 allocation.
/// - Strings containing surrogates (astral characters or unpaired surrogates)
///   decode via `PyUnicode_DecodeUTF16` with explicit little-endian byte order
///   (`byteorder = -1`, preserving any leading `U+FEFF`) and `"replace"`,
///   matching `HSTRING::to_string()` (`String::from_utf16_lossy`) behavior.
pub(crate) fn hstring_to_py_str<'py>(
    py: Python<'py>,
    hs: &HSTRING,
) -> PyResult<Bound<'py, PyString>> {
    wide_to_py_str(py, hs)
}

pub(crate) fn wide_to_py_str<'py>(py: Python<'py>, wide: &[u16]) -> PyResult<Bound<'py, PyString>> {
    if wide.is_empty() {
        return Ok(PyString::new(py, ""));
    }

    #[cfg(not(Py_LIMITED_API))]
    if !wide.iter().any(|&u| (0xD800..=0xDFFF).contains(&u)) {
        return bmp_to_py_str(py, wide);
    }
    decode_utf16(py, wide, c"replace")
}

fn decode_utf16<'py>(
    py: Python<'py>,
    wide: &[u16],
    errors: &CStr,
) -> PyResult<Bound<'py, PyString>> {
    let raw = {
        let byte_len = wide
            .len()
            .checked_mul(size_of::<u16>())
            .and_then(|n| isize::try_from(n).ok())
            .ok_or_else(|| {
                PyOverflowError::new_err("HSTRING byte length exceeds CPython Py_ssize_t")
            })?;
        // Explicit little-endian (-1) preserves a leading U+FEFF rather than
        // consuming it as a BOM.
        let mut byteorder: c_int = -1;
        // Safety: `wide` is a valid buffer of `byte_len` bytes on little-endian
        // Windows and Python is attached.
        unsafe {
            ffi::PyUnicode_DecodeUTF16(
                wide.as_ptr().cast::<c_char>(),
                byte_len,
                errors.as_ptr(),
                &mut byteorder,
            )
        }
    };

    if raw.is_null() {
        return Err(PyErr::fetch(py));
    }
    // Safety: `raw` is a fresh non-null owned reference to a `PyUnicodeObject`.
    let obj = unsafe { Bound::from_owned_ptr(py, raw) };
    // Safety: PyUnicode_DecodeUTF16 always produces a str.
    Ok(unsafe { obj.cast_into_unchecked::<PyString>() })
}

/// Return the UTF-16 code-unit index of the first unpaired surrogate in `wide`,
/// or `None` when `wide` is well-formed UTF-16.
pub(crate) fn first_unpaired_surrogate(wide: &[u16]) -> Option<usize> {
    let mut i = 0;
    while i < wide.len() {
        let unit = wide[i];
        if (0xD800..=0xDBFF).contains(&unit) {
            if i + 1 < wide.len() && (0xDC00..=0xDFFF).contains(&wide[i + 1]) {
                i += 2;
                continue;
            }
            return Some(i);
        }
        if (0xDC00..=0xDFFF).contains(&unit) {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(not(Py_LIMITED_API))]
fn bmp_to_py_str<'py>(py: Python<'py>, wide: &[u16]) -> PyResult<Bound<'py, PyString>> {
    let len = isize::try_from(wide.len())
        .map_err(|_| PyOverflowError::new_err("HSTRING length exceeds CPython Py_ssize_t"))?;
    // Safety: CPython copies and compacts the non-surrogate BMP units while attached.
    let raw = unsafe {
        ffi::PyUnicode_FromKindAndData(
            ffi::PyUnicode_2BYTE_KIND as c_int,
            wide.as_ptr().cast::<c_void>(),
            len,
        )
    };
    unsafe { Bound::from_owned_ptr_or_err(py, raw) }?
        .cast_into()
        .map_err(Into::into)
}

#[cfg(Py_LIMITED_API)]
pub(crate) fn wide_to_py_str_preserving_surrogates<'py>(
    py: Python<'py>,
    wide: &[u16],
) -> PyResult<Bound<'py, PyString>> {
    decode_utf16(py, wide, c"surrogatepass")
}

#[cfg(not(Py_LIMITED_API))]
pub(crate) fn wide_to_py_str_preserving_surrogates<'py>(
    py: Python<'py>,
    wide: &[u16],
) -> PyResult<Bound<'py, PyString>> {
    if !wide.iter().any(|&u| (0xD800..=0xDFFF).contains(&u)) {
        return bmp_to_py_str(py, wide);
    }
    let mut codepoints = Vec::<u32>::with_capacity(wide.len());
    let mut i = 0;
    while i < wide.len() {
        let unit = wide[i];
        if (0xD800..=0xDBFF).contains(&unit)
            && i + 1 < wide.len()
            && (0xDC00..=0xDFFF).contains(&wide[i + 1])
        {
            let hi = u32::from(unit - 0xD800);
            let lo = u32::from(wide[i + 1] - 0xDC00);
            codepoints.push(0x10000 + ((hi << 10) | lo));
            i += 2;
        } else {
            codepoints.push(u32::from(unit));
            i += 1;
        }
    }
    let len = isize::try_from(codepoints.len())
        .map_err(|_| PyOverflowError::new_err("HSTRING length exceeds CPython Py_ssize_t"))?;
    let raw = unsafe {
        ffi::PyUnicode_FromKindAndData(
            ffi::PyUnicode_4BYTE_KIND as c_int,
            codepoints.as_ptr().cast::<c_void>(),
            len,
        )
    };
    if raw.is_null() {
        return Err(PyErr::fetch(py));
    }
    let obj = unsafe { Bound::from_owned_ptr(py, raw) };
    Ok(unsafe { obj.cast_into_unchecked::<PyString>() })
}

/// Convert a WinRT `HSTRING` into a Python `str`, failing closed with
/// `UnicodeEncodeError` if it contains any unpaired UTF-16 surrogate.
pub(crate) fn hstring_to_py_str_strict<'py>(
    py: Python<'py>,
    hs: &HSTRING,
) -> PyResult<Bound<'py, PyString>> {
    wide_to_py_str_strict(py, hs)
}

pub(crate) fn wide_to_py_str_strict<'py>(
    py: Python<'py>,
    wide: &[u16],
) -> PyResult<Bound<'py, PyString>> {
    if let Some(utf16_pos) = first_unpaired_surrogate(wide) {
        let mut cp_pos = 0usize;
        let mut i = 0;
        while i < utf16_pos {
            let unit = wide[i];
            if (0xD800..=0xDBFF).contains(&unit)
                && i + 1 < wide.len()
                && (0xDC00..=0xDFFF).contains(&wide[i + 1])
            {
                i += 2;
            } else {
                i += 1;
            }
            cp_pos += 1;
        }
        let unit = wide[utf16_pos];
        let py_obj = wide_to_py_str_preserving_surrogates(py, wide)
            .map(|s| s.unbind())
            .unwrap_or_else(|_| PyString::new(py, "").unbind());
        return Err(PyUnicodeEncodeError::new_err((
            "utf-16",
            py_obj,
            cp_pos,
            cp_pos + 1,
            format!(
                "unpaired UTF-16 surrogate 0x{unit:04X} cannot be losslessly converted across collection types"
            ),
        )));
    }
    wide_to_py_str(py, wide)
}

#[cfg(Py_LIMITED_API)]
pub(crate) fn py_str_to_hstring(s: &Bound<'_, PyString>) -> PyResult<HSTRING> {
    // PyO3 borrows PyUnicode_AsUTF8AndSize. HSTRING::from(&str) reserves
    // the UTF-8 byte length as a u32 upper bound on the UTF-16 unit count.
    match s.to_str() {
        Ok(text) if u32::try_from(text.len()).is_ok() => return Ok(HSTRING::from(text)),
        Ok(_) => {}
        Err(err) if err.is_instance_of::<PyUnicodeEncodeError>(s.py()) => {}
        Err(err) => return Err(err),
    }

    // Read Python code points, not Rust chars: lone surrogates are valid
    // HSTRING units and must not be replaced or merged on input.
    let len = unsafe { ffi::PyUnicode_GetLength(s.as_ptr()) };
    if len < 0 {
        return Err(PyErr::fetch(s.py()));
    }
    let overflow = || PyOverflowError::new_err("UTF-16 string length exceeds WinRT HSTRING limit");
    let count = u32::try_from(len).map_err(|_| overflow())?;
    let mut wide = Vec::new();
    let alloc_error = |_| PyOverflowError::new_err("failed to allocate UTF-16 string buffer");
    wide.try_reserve(count as usize).map_err(alloc_error)?;
    for i in 0..len {
        let cp = unsafe { ffi::PyUnicode_ReadChar(s.as_ptr(), i) };
        if cp <= 0xffff {
            wide.push(cp as u16);
        } else if let Some(ch) = char::from_u32(cp) {
            // Keep one unit reserved for each remaining code point, plus the extra surrogate.
            wide.try_reserve((len - i) as usize + 1)
                .map_err(alloc_error)?;
            wide.extend_from_slice(ch.encode_utf16(&mut [0; 2]));
        } else {
            return Err(PyErr::fetch(s.py()));
        }
    }
    u32::try_from(wide.len()).map_err(|_| overflow())?;
    Ok(HSTRING::from_wide(&wide))
}

/// Convert a Python `str` directly into a WinRT `HSTRING` (UTF-16LE).
///
/// Inspects CPython's PEP 393 representation:
/// - `PyUnicode_1BYTE_KIND` (ASCII / Latin-1): widens into a stack `[u16; 256]`
///   buffer (spilling to heap only for `len > 256`) + `HSTRING::from_wide`.
/// - `PyUnicode_2BYTE_KIND` (BMP UTF-16): passes the immutable CPython buffer
///   directly to `HSTRING::from_wide` with zero transcoding and zero Rust copy.
/// - `PyUnicode_4BYTE_KIND` (astral UCS-4): encodes directly into UTF-16
///   (stack buffer for `len <= 128`, heap spill otherwise) without UTF-8.
#[cfg(not(Py_LIMITED_API))]
pub(crate) fn py_str_to_hstring(s: &Bound<'_, PyString>) -> PyResult<HSTRING> {
    let ptr = s.as_ptr();
    // Safety: `s` is a valid attached `PyUnicodeObject`; `PyUnicode_KIND` is
    // read-only on immutable CPython `str` objects (safe on 3.11–3.15t).
    let kind = unsafe { ffi::PyUnicode_KIND(ptr) };

    if kind == ffi::PyUnicode_1BYTE_KIND {
        let len = unsafe { ffi::PyUnicode_GET_LENGTH(ptr) };
        if len <= 0 {
            return Ok(HSTRING::new());
        }
        let len = len as usize;
        if u32::try_from(len).is_err() {
            return Err(PyOverflowError::new_err(
                "string length exceeds WinRT HSTRING u32 limit",
            ));
        }
        let data = unsafe { ffi::PyUnicode_DATA(ptr) }.cast::<u8>();
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        if len <= STACK_WIDE_CAP {
            let mut stack = [MaybeUninit::<u16>::uninit(); STACK_WIDE_CAP];
            for (dst, &src) in stack[..len].iter_mut().zip(bytes) {
                dst.write(u16::from(src));
            }
            let wide = unsafe { std::slice::from_raw_parts(stack.as_ptr().cast::<u16>(), len) };
            return Ok(HSTRING::from_wide(wide));
        }
        let mut wide = Vec::<u16>::new();
        wide.try_reserve_exact(len)
            .map_err(|_| PyOverflowError::new_err("failed to allocate UTF-16 string buffer"))?;
        wide.extend(bytes.iter().map(|&b| u16::from(b)));
        return Ok(HSTRING::from_wide(&wide));
    }

    if kind == ffi::PyUnicode_2BYTE_KIND {
        let len = unsafe { ffi::PyUnicode_GET_LENGTH(ptr) };
        if len <= 0 {
            return Ok(HSTRING::new());
        }
        let len = len as usize;
        if u32::try_from(len).is_err()
            || len
                .checked_mul(size_of::<u16>())
                .is_none_or(|bytes| bytes > isize::MAX as usize)
        {
            return Err(PyOverflowError::new_err(
                "string length exceeds WinRT HSTRING limit",
            ));
        }
        let data = unsafe { ffi::PyUnicode_DATA(ptr) };
        if (data as usize).is_multiple_of(align_of::<u16>()) {
            let wide = unsafe { std::slice::from_raw_parts(data.cast::<u16>(), len) };
            return Ok(HSTRING::from_wide(wide));
        }
        let mut wide = Vec::<u16>::new();
        wide.try_reserve_exact(len)
            .map_err(|_| PyOverflowError::new_err("failed to allocate UTF-16 string buffer"))?;
        let raw_u16 = data.cast::<u16>();
        for i in 0..len {
            wide.push(unsafe { ptr::read_unaligned(raw_u16.add(i)) });
        }
        return Ok(HSTRING::from_wide(&wide));
    }

    if kind == ffi::PyUnicode_4BYTE_KIND {
        let len = unsafe { ffi::PyUnicode_GET_LENGTH(ptr) };
        if len <= 0 {
            return Ok(HSTRING::new());
        }
        let len = len as usize;
        let data = unsafe { ffi::PyUnicode_DATA(ptr) }.cast::<u32>();
        // Each UCS-4 code point encodes to at most 2 UTF-16 code units.
        if len <= STACK_WIDE_CAP / 2 {
            let mut stack = [MaybeUninit::<u16>::uninit(); STACK_WIDE_CAP];
            let mut out = 0usize;
            for i in 0..len {
                let cp = unsafe { ptr::read_unaligned(data.add(i)) };
                if cp <= 0xFFFF {
                    stack[out].write(cp as u16);
                    out += 1;
                } else {
                    let adj = cp - 0x10000;
                    stack[out].write((0xD800 | (adj >> 10)) as u16);
                    stack[out + 1].write((0xDC00 | (adj & 0x3FF)) as u16);
                    out += 2;
                }
            }
            let wide = unsafe { std::slice::from_raw_parts(stack.as_ptr().cast::<u16>(), out) };
            return Ok(HSTRING::from_wide(wide));
        }
        let max_wide = len
            .checked_mul(2)
            .ok_or_else(|| PyOverflowError::new_err("UTF-16 string length overflow"))?;
        let mut wide = Vec::<u16>::new();
        wide.try_reserve_exact(max_wide)
            .map_err(|_| PyOverflowError::new_err("failed to allocate UTF-16 string buffer"))?;
        for i in 0..len {
            let cp = unsafe { ptr::read_unaligned(data.add(i)) };
            if cp <= 0xFFFF {
                wide.push(cp as u16);
            } else {
                let adj = cp - 0x10000;
                wide.push((0xD800 | (adj >> 10)) as u16);
                wide.push((0xDC00 | (adj & 0x3FF)) as u16);
            }
        }
        if u32::try_from(wide.len()).is_err() {
            return Err(PyOverflowError::new_err(
                "UTF-16 string length exceeds WinRT HSTRING u32 limit",
            ));
        }
        return Ok(HSTRING::from_wide(&wide));
    }

    // Fallback (e.g., hypothetical unready legacy string on CPython 3.11).
    let text = s.to_str()?;
    let wide: Vec<u16> = text.encode_utf16().collect();
    if u32::try_from(wide.len()).is_err() {
        return Err(PyOverflowError::new_err(
            "UTF-16 string length exceeds WinRT HSTRING u32 limit",
        ));
    }
    Ok(HSTRING::from_wide(&wide))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_roundtrip_covers_all_python_unicode_kinds_and_edge_cases() {
        Python::initialize();
        Python::attach(|py| {
            let cases = [
                "",
                "a",
                "https://example.com:8080/path?q=1#frag",
                "caf\u{00e9} na\u{00ef}ve \u{00ff}", // Latin-1 (1BYTE_KIND)
                "a\0b\0\0c",                         // embedded NULs (1BYTE_KIND)
                "你好世界\0テスト\u{2603}",          // BMP CJK + NUL + symbol (2BYTE_KIND)
                "\u{feff}leading BOM BMP",           // leading U+FEFF (2BYTE_KIND)
                "hello 😀🚀🎉\0world",               // astral emoji + NUL (4BYTE_KIND)
                "\u{feff}😀 leading BOM astral",     // leading U+FEFF + astral (4BYTE_KIND)
            ];
            for case in cases {
                let py_in = PyString::new(py, case);
                let hs = py_str_to_hstring(&py_in).expect("py_str_to_hstring");
                assert_eq!(&*hs, case.encode_utf16().collect::<Vec<u16>>().as_slice());
                let py_out = hstring_to_py_str(py, &hs).expect("hstring_to_py_str");
                assert_eq!(py_out.to_str().unwrap(), case);
            }

            // Long strings (> 512 chars) across 1BYTE, 2BYTE, and 4BYTE kinds.
            let long_ascii = "x".repeat(600);
            let long_latin1 = "\u{00e9}".repeat(600);
            let long_bmp = "中".repeat(600);
            let long_astral = "😀".repeat(600);
            for long in [&long_ascii, &long_latin1, &long_bmp, &long_astral] {
                let py_in = PyString::new(py, long);
                let hs = py_str_to_hstring(&py_in).expect("long py_str_to_hstring");
                assert_eq!(&*hs, long.encode_utf16().collect::<Vec<u16>>().as_slice());
                let py_out = hstring_to_py_str(py, &hs).expect("long hstring_to_py_str");
                assert_eq!(py_out.to_str().unwrap(), long.as_str());
            }

            // Boundary lengths around the 256-code-unit stack scratch threshold
            // (255/256/257 for 1BYTE & 2BYTE; 127/128/129 for 4BYTE astral).
            for len in [127usize, 128, 129, 255, 256, 257] {
                for ch in ['a', '\u{00e9}', '中', '😀'] {
                    let s: String = std::iter::repeat_n(ch, len).collect();
                    let py_in = PyString::new(py, &s);
                    let hs = py_str_to_hstring(&py_in).expect("boundary py_str_to_hstring");
                    assert_eq!(&*hs, s.encode_utf16().collect::<Vec<u16>>().as_slice());
                    let py_out = hstring_to_py_str(py, &hs).expect("boundary hstring_to_py_str");
                    assert_eq!(py_out.to_str().unwrap(), s.as_str());
                }
            }

            // Unpaired surrogates in HSTRING decode with U+FFFD replacement,
            // matching HSTRING::to_string() (String::from_utf16_lossy).
            let raw_unpaired =
                HSTRING::from_wide(&[0x0061, 0xD800, 0x0062, 0xDC00, 0xD83D, 0xDE00]);
            let py_out = hstring_to_py_str(py, &raw_unpaired).expect("unpaired surrogate");
            assert_eq!(py_out.to_str().unwrap(), raw_unpaired.to_string());
            assert_eq!(py_out.to_str().unwrap(), "a\u{fffd}b\u{fffd}😀");

            // Python str containing a lone surrogate (2BYTE_KIND) encodes verbatim
            // into HSTRING WTF-16 and decodes lossily to U+FFFD.
            let py_lone = py
                .eval(c"'\\ud800'", None, None)
                .unwrap()
                .cast_into::<PyString>()
                .unwrap();
            let hs_lone = py_str_to_hstring(&py_lone).expect("lone surrogate input");
            assert_eq!(&*hs_lone, &[0xD800u16]);
            assert_eq!(
                hstring_to_py_str(py, &hs_lone).unwrap().to_str().unwrap(),
                "\u{fffd}"
            );

            // Strict decoding preserves well-formed astral surrogate pairs and
            // rejects unpaired high/low surrogates with UnicodeEncodeError.
            let valid_astral = HSTRING::from("a😀b");
            assert_eq!(
                hstring_to_py_str_strict(py, &valid_astral)
                    .unwrap()
                    .to_str()
                    .unwrap(),
                "a😀b"
            );
            let err_hi = hstring_to_py_str_strict(py, &raw_unpaired).unwrap_err();
            assert!(err_hi.is_instance_of::<PyUnicodeEncodeError>(py));
            let trailing_low = HSTRING::from_wide(&[0xD83D, 0xDE00, 0xDC00]);
            let err_lo = hstring_to_py_str_strict(py, &trailing_low).unwrap_err();
            assert!(err_lo.is_instance_of::<PyUnicodeEncodeError>(py));
            assert_eq!(
                err_lo
                    .value(py)
                    .getattr("start")
                    .unwrap()
                    .extract::<usize>()
                    .unwrap(),
                1
            );
        });
    }
}
