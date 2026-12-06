// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dynwinrt::{ArrayData, RawArrayLease, TypeHandle, TypeKind};
use pyo3::exceptions::{PyBufferError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::pybacked::PyBackedBytes;
use pyo3::types::PyBytes;

use crate::errors::map_dynwinrt_error;
use crate::runtime::{DynWinRTArray, PyBytesBacking};

const GUID_PEP3118_FORMAT: &str = "T{<I:data1:<H:data2:<H:data3:(8)<B:data4:}";

/// Build the PEP 3118 format string for a strictly-blittable WinRT element type.
///
/// Top-level primitives use native single-character codes (`b`, `B`, `h`, `H`,
/// `i`, `I`, `q`, `Q`, `f`, `d`, `?`) so CPython `memoryview[i]` / `tolist()`
/// work directly. `Guid` and blittable structs use little-endian structured
/// `T{...}` format strings with explicit `x`/`Nx` padding matching CPython's
/// `ctypes` and NumPy's PEP 3118 layout conventions.
pub(crate) fn pep3118_format_for_type(ty: &TypeHandle) -> PyResult<CString> {
    let fmt = match ty.kind() {
        TypeKind::Bool => "?".to_string(),
        TypeKind::I8 => "b".to_string(),
        TypeKind::U8 => "B".to_string(),
        TypeKind::I16 => "h".to_string(),
        TypeKind::U16 | TypeKind::Char16 => "H".to_string(),
        TypeKind::I32 | TypeKind::HResult => "i".to_string(),
        TypeKind::U32 => "I".to_string(),
        TypeKind::Enum(_) => match ty.underlying_kind() {
            TypeKind::U32 => "I".to_string(),
            _ => "i".to_string(),
        },
        TypeKind::I64 => "q".to_string(),
        TypeKind::U64 => "Q".to_string(),
        TypeKind::F32 => "f".to_string(),
        TypeKind::F64 => "d".to_string(),
        TypeKind::Guid => GUID_PEP3118_FORMAT.to_string(),
        TypeKind::Struct(_) => {
            let mut out = String::new();
            append_struct_format(ty, &mut out)?;
            out
        }
        other => {
            return Err(PyBufferError::new_err(format!(
                "DynWinRTArray with non-blittable element type {other:?} does not support the buffer protocol"
            )));
        }
    };
    CString::new(fmt).map_err(|_| {
        PyBufferError::new_err("internal error: PEP 3118 format contains embedded NUL")
    })
}

fn append_padding(bytes: usize, out: &mut String) {
    match bytes {
        0 => {}
        1 => out.push('x'),
        n => {
            let _ = write!(out, "{n}x");
        }
    }
}

fn append_struct_field_format(ty: &TypeHandle, out: &mut String) -> PyResult<()> {
    match ty.kind() {
        TypeKind::Bool => out.push_str("<?"),
        TypeKind::I8 => out.push_str("<b"),
        TypeKind::U8 => out.push_str("<B"),
        TypeKind::I16 => out.push_str("<h"),
        TypeKind::U16 | TypeKind::Char16 => out.push_str("<H"),
        TypeKind::I32 | TypeKind::HResult => out.push_str("<i"),
        TypeKind::U32 => out.push_str("<I"),
        TypeKind::Enum(_) => match ty.underlying_kind() {
            TypeKind::U32 => out.push_str("<I"),
            _ => out.push_str("<i"),
        },
        TypeKind::I64 => out.push_str("<q"),
        TypeKind::U64 => out.push_str("<Q"),
        TypeKind::F32 => out.push_str("<f"),
        TypeKind::F64 => out.push_str("<d"),
        TypeKind::Guid => out.push_str(GUID_PEP3118_FORMAT),
        TypeKind::Struct(_) => append_struct_format(ty, out)?,
        other => {
            return Err(PyBufferError::new_err(format!(
                "DynWinRTArray struct field type {other:?} is not strictly blittable"
            )));
        }
    }
    Ok(())
}

fn append_struct_format(ty: &TypeHandle, out: &mut String) -> PyResult<()> {
    let total_size = ty.size_of();
    if total_size == 0 {
        return Err(PyBufferError::new_err(
            "DynWinRTArray cannot export zero-sized struct elements via the buffer protocol",
        ));
    }
    out.push_str("T{");
    let mut cursor = 0usize;
    for index in 0..ty.field_count() {
        let offset = ty.field_offset(index);
        let field_ty = ty.field_type(index);
        let field_size = field_ty.size_of();
        if offset < cursor {
            return Err(PyBufferError::new_err(
                "struct field offsets are not monotonically non-decreasing",
            ));
        }
        append_padding(offset - cursor, out);
        append_struct_field_format(&field_ty, out)?;
        let _ = write!(out, ":f{index}:");
        cursor = offset
            .checked_add(field_size)
            .ok_or_else(|| PyBufferError::new_err("struct field offset overflow"))?;
    }
    if total_size < cursor {
        return Err(PyBufferError::new_err(
            "struct size is smaller than the end of its last field",
        ));
    }
    append_padding(total_size - cursor, out);
    out.push('}');
    Ok(())
}

// ======================================================================
// PEP 3118 format parser & strict validator for DynWinRTArray.from_buffer
// ======================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedFormat {
    Bool,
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
    ByteArray(usize),
    Struct {
        size: usize,
        align: usize,
        fields: Vec<(usize, ParsedFormat)>,
    },
}

impl ParsedFormat {
    fn size_and_align(&self) -> (usize, usize) {
        match self {
            Self::Bool | Self::I8 | Self::U8 => (1, 1),
            Self::I16 | Self::U16 => (2, 2),
            Self::I32 | Self::U32 | Self::F32 => (4, 4),
            Self::I64 | Self::U64 | Self::F64 => (8, 8),
            Self::ByteArray(n) => (*n, 1),
            Self::Struct { size, align, .. } => (*size, *align),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OrderMode {
    NativeAligned,
    StandardLittleEndian,
}

struct FormatParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> FormatParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn parse_order_modifiers(&mut self, mode: &mut OrderMode) -> Result<(), String> {
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'@') => {
                    self.pos += 1;
                    *mode = OrderMode::NativeAligned;
                }
                Some(b'=') | Some(b'<') => {
                    self.pos += 1;
                    *mode = OrderMode::StandardLittleEndian;
                }
                Some(b'>') | Some(b'!') => {
                    return Err(
                        "big-endian PEP 3118 buffer format is not supported for native little-endian WinRT arrays"
                            .to_string(),
                    );
                }
                Some(b'^') => {
                    return Err("unsupported PEP 3118 modifier '^'".to_string());
                }
                _ => return Ok(()),
            }
        }
    }

    fn parse_digits(&mut self) -> Result<Option<usize>, String> {
        let start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos == start {
            return Ok(None);
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid UTF-8 in repeat count".to_string())?;
        let count = s
            .parse::<usize>()
            .map_err(|_| format!("repeat count '{s}' overflows usize"))?;
        Ok(Some(count))
    }

    fn parse_shape_prefix(&mut self) -> Result<Option<usize>, String> {
        self.skip_ws();
        if self.peek() != Some(b'(') {
            return Ok(None);
        }
        self.pos += 1;
        self.skip_ws();
        let count = self
            .parse_digits()?
            .ok_or_else(|| "expected positive integer inside PEP 3118 shape '(...)'".to_string())?;
        self.skip_ws();
        if self.peek() != Some(b')') {
            return Err(
                "only 1D fixed-length sub-array shapes '(N)' are supported in PEP 3118 formats"
                    .to_string(),
            );
        }
        self.pos += 1;
        if count == 0 {
            return Err("zero-length sub-array shape '(0)' is not supported".to_string());
        }
        Ok(Some(count))
    }

    fn skip_optional_field_name(&mut self) -> Result<(), String> {
        self.skip_ws();
        if self.peek() != Some(b':') {
            return Ok(());
        }
        self.pos += 1;
        while let Some(b) = self.bump() {
            if b == b':' {
                return Ok(());
            }
        }
        Err("unterminated PEP 3118 ':field_name:' specifier".to_string())
    }

    fn parse_scalar(code: u8, mode: OrderMode) -> Result<ParsedFormat, String> {
        match code {
            b'?' => Ok(ParsedFormat::Bool),
            b'b' => Ok(ParsedFormat::I8),
            b'B' => Ok(ParsedFormat::U8),
            b'h' => Ok(ParsedFormat::I16),
            b'H' => Ok(ParsedFormat::U16),
            // On Windows (LLP64 / ILP32) both `int` and `long` are 32-bit;
            // Python `ctypes.c_int32` / `array('l')` emit `l` and `L`.
            b'i' | b'l' => Ok(ParsedFormat::I32),
            b'I' | b'L' => Ok(ParsedFormat::U32),
            b'q' => Ok(ParsedFormat::I64),
            b'Q' => Ok(ParsedFormat::U64),
            b'f' => Ok(ParsedFormat::F32),
            b'd' => Ok(ParsedFormat::F64),
            b'n' if mode == OrderMode::NativeAligned => {
                #[cfg(target_pointer_width = "64")]
                {
                    Ok(ParsedFormat::I64)
                }
                #[cfg(target_pointer_width = "32")]
                {
                    Ok(ParsedFormat::I32)
                }
            }
            b'N' if mode == OrderMode::NativeAligned => {
                #[cfg(target_pointer_width = "64")]
                {
                    Ok(ParsedFormat::U64)
                }
                #[cfg(target_pointer_width = "32")]
                {
                    Ok(ParsedFormat::U32)
                }
            }
            other => Err(format!(
                "unsupported PEP 3118 format code '{}'",
                other as char
            )),
        }
    }

    fn parse_struct(&mut self, initial_mode: OrderMode) -> Result<ParsedFormat, String> {
        if self.bump() != Some(b'T') || self.bump() != Some(b'{') {
            return Err("expected 'T{' to start structured PEP 3118 format".to_string());
        }
        let mut mode = initial_mode;
        let mut cursor = 0usize;
        let mut max_align = 1usize;
        let mut fields = Vec::new();

        loop {
            self.parse_order_modifiers(&mut mode)?;
            self.skip_ws();
            match self.peek() {
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                None => {
                    return Err("unterminated 'T{...}' structured PEP 3118 format".to_string());
                }
                _ => {}
            }

            let shape_count = self.parse_shape_prefix()?;
            if shape_count.is_some() {
                self.parse_order_modifiers(&mut mode)?;
                self.skip_ws();
            }
            let repeat_count = if shape_count.is_none() {
                self.parse_digits()?
            } else {
                None
            };
            self.skip_ws();

            if self.peek() == Some(b'x') {
                if shape_count.is_some() {
                    return Err("padding 'x' cannot carry a shape prefix".to_string());
                }
                self.pos += 1;
                let pad = repeat_count.unwrap_or(1);
                cursor = cursor
                    .checked_add(pad)
                    .ok_or_else(|| "PEP 3118 struct padding overflow".to_string())?;
                continue;
            }

            let field_fmt = if self.peek() == Some(b'T') {
                if shape_count.is_some() || repeat_count.is_some_and(|n| n != 1) {
                    return Err(
                        "repeated nested struct fields are not supported in WinRT ABI layouts"
                            .to_string(),
                    );
                }
                self.parse_struct(mode)?
            } else {
                let code = self
                    .bump()
                    .ok_or_else(|| "unexpected end of PEP 3118 format".to_string())?;
                if let Some(count) = shape_count {
                    match code {
                        b'B' | b's' => ParsedFormat::ByteArray(count),
                        other => {
                            return Err(format!(
                                "unsupported shaped sub-array element '{}' in PEP 3118 struct",
                                other as char
                            ));
                        }
                    }
                } else if let Some(count) = repeat_count {
                    match code {
                        b'B' if count == 1 => ParsedFormat::U8,
                        b'B' | b's' if count > 0 => ParsedFormat::ByteArray(count),
                        _ if count == 1 => Self::parse_scalar(code, mode)?,
                        other => {
                            return Err(format!(
                                "unsupported repeated field '{count}{}' in PEP 3118 struct",
                                other as char
                            ));
                        }
                    }
                } else if code == b's' {
                    ParsedFormat::ByteArray(1)
                } else {
                    Self::parse_scalar(code, mode)?
                }
            };

            self.skip_optional_field_name()?;
            let (field_size, field_align) = field_fmt.size_and_align();
            if mode == OrderMode::NativeAligned {
                let rem = cursor % field_align;
                if rem != 0 {
                    cursor = cursor
                        .checked_add(field_align - rem)
                        .ok_or_else(|| "PEP 3118 struct offset overflow".to_string())?;
                }
                max_align = max_align.max(field_align);
            }
            fields.push((cursor, field_fmt));
            cursor = cursor
                .checked_add(field_size)
                .ok_or_else(|| "PEP 3118 struct size overflow".to_string())?;
        }

        if mode == OrderMode::NativeAligned {
            let rem = cursor % max_align;
            if rem != 0 {
                cursor = cursor
                    .checked_add(max_align - rem)
                    .ok_or_else(|| "PEP 3118 struct trailing padding overflow".to_string())?;
            }
        }
        Ok(ParsedFormat::Struct {
            size: cursor,
            align: max_align,
            fields,
        })
    }

    fn parse_top_level(&mut self) -> Result<ParsedFormat, String> {
        let mut mode = OrderMode::NativeAligned;
        self.parse_order_modifiers(&mut mode)?;
        self.skip_ws();
        let shape_count = self.parse_shape_prefix()?;
        if shape_count.is_some() {
            self.parse_order_modifiers(&mut mode)?;
            self.skip_ws();
        }
        let repeat_count = if shape_count.is_none() {
            self.parse_digits()?
        } else {
            None
        };
        self.skip_ws();

        let parsed = if self.peek() == Some(b'T') {
            if shape_count.is_some() || repeat_count.is_some_and(|n| n != 1) {
                return Err("top-level repeated struct format is not supported".to_string());
            }
            self.parse_struct(mode)?
        } else {
            let code = self
                .bump()
                .ok_or_else(|| "empty PEP 3118 buffer format string".to_string())?;
            if let Some(count) = shape_count {
                match code {
                    b'B' | b's' => ParsedFormat::ByteArray(count),
                    other => {
                        return Err(format!(
                            "unsupported top-level shaped format '({count}){}'",
                            other as char
                        ));
                    }
                }
            } else if let Some(count) = repeat_count {
                match code {
                    b'B' if count == 1 => ParsedFormat::U8,
                    b'B' | b's' if count > 0 => ParsedFormat::ByteArray(count),
                    _ if count == 1 => Self::parse_scalar(code, mode)?,
                    other => {
                        return Err(format!(
                            "unsupported top-level repeated format '{count}{}'",
                            other as char
                        ));
                    }
                }
            } else if code == b's' {
                ParsedFormat::ByteArray(1)
            } else {
                Self::parse_scalar(code, mode)?
            }
        };

        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(format!(
                "unexpected trailing characters '{}' in PEP 3118 format",
                String::from_utf8_lossy(&self.bytes[self.pos..])
            ));
        }
        Ok(parsed)
    }
}

fn parsed_matches_type(parsed: &ParsedFormat, expected: &TypeHandle) -> bool {
    match expected.kind() {
        TypeKind::Bool => matches!(parsed, ParsedFormat::Bool),
        TypeKind::I8 => matches!(parsed, ParsedFormat::I8),
        TypeKind::U8 => matches!(parsed, ParsedFormat::U8),
        TypeKind::I16 => matches!(parsed, ParsedFormat::I16),
        TypeKind::U16 | TypeKind::Char16 => matches!(parsed, ParsedFormat::U16),
        TypeKind::I32 | TypeKind::HResult => matches!(parsed, ParsedFormat::I32),
        TypeKind::U32 => matches!(parsed, ParsedFormat::U32),
        TypeKind::Enum(_) => match expected.underlying_kind() {
            TypeKind::U32 => matches!(parsed, ParsedFormat::U32),
            _ => matches!(parsed, ParsedFormat::I32),
        },
        TypeKind::I64 => matches!(parsed, ParsedFormat::I64),
        TypeKind::U64 => matches!(parsed, ParsedFormat::U64),
        TypeKind::F32 => matches!(parsed, ParsedFormat::F32),
        TypeKind::F64 => matches!(parsed, ParsedFormat::F64),
        TypeKind::Guid => match parsed {
            ParsedFormat::ByteArray(16) => true,
            ParsedFormat::Struct {
                size: 16, fields, ..
            } => {
                fields.len() == 4
                    && fields[0] == (0, ParsedFormat::U32)
                    && fields[1] == (4, ParsedFormat::U16)
                    && fields[2] == (6, ParsedFormat::U16)
                    && fields[3] == (8, ParsedFormat::ByteArray(8))
            }
            _ => false,
        },
        TypeKind::Struct(_) => match parsed {
            ParsedFormat::Struct { size, fields, .. } => {
                *size == expected.size_of()
                    && fields.len() == expected.field_count()
                    && fields
                        .iter()
                        .enumerate()
                        .all(|(index, (offset, field_fmt))| {
                            *offset == expected.field_offset(index)
                                && parsed_matches_type(field_fmt, &expected.field_type(index))
                        })
            }
            _ => false,
        },
        _ => false,
    }
}

pub(crate) fn validate_buffer_format_for_type(
    format: &str,
    itemsize: usize,
    expected: &TypeHandle,
) -> Result<(), String> {
    let elem_size = expected.element_size();
    if itemsize != elem_size {
        let hint = if format == "B" && elem_size > 1 {
            "; for a raw byte buffer, cast it first with memoryview(buf).cast(...)"
        } else {
            ""
        };
        return Err(format!(
            "buffer itemsize {itemsize} (format '{format}') does not match element type {:?} (expected {elem_size} bytes){hint}",
            expected.kind()
        ));
    }
    let parsed = FormatParser::new(format).parse_top_level()?;
    let (parsed_size, _) = parsed.size_and_align();
    if parsed_size != elem_size {
        return Err(format!(
            "buffer format '{format}' computes to {parsed_size} bytes, but element type {:?} requires {elem_size} bytes",
            expected.kind()
        ));
    }
    if !parsed_matches_type(&parsed, expected) {
        return Err(format!(
            "buffer format '{format}' does not match WinRT element type {:?}",
            expected.kind()
        ));
    }
    Ok(())
}

// ======================================================================
// DynWinRTArray PEP 3118 export & from_buffer
// ======================================================================

struct ExportedArrayBuffer {
    _lease: RawArrayLease,
    exports: Arc<AtomicUsize>,
    format: CString,
    shape: pyo3::ffi::Py_ssize_t,
    stride: pyo3::ffi::Py_ssize_t,
}

struct ExportReserveGuard(Option<Arc<AtomicUsize>>);

impl Drop for ExportReserveGuard {
    fn drop(&mut self) {
        if let Some(exports) = self.0.take() {
            exports.fetch_sub(1, Ordering::Release);
        }
    }
}

pub(crate) unsafe fn export_array_to_py_buffer(
    slf: &Bound<'_, DynWinRTArray>,
    view: *mut pyo3::ffi::Py_buffer,
    flags: c_int,
) -> PyResult<()> {
    if view.is_null() {
        return Err(PyBufferError::new_err("null Py_buffer pointer"));
    }
    unsafe {
        (*view).obj = std::ptr::null_mut();
        (*view).internal = std::ptr::null_mut();
    }
    if (flags & pyo3::ffi::PyBUF_WRITABLE) != 0 {
        return Err(PyBufferError::new_err(
            "DynWinRTArray buffer is read-only; writable views are not supported",
        ));
    }

    let (lease, format, mut reserve) = {
        let borrowed = slf.try_borrow()?;
        let data = borrowed.data()?;
        if !data.is_strictly_blittable() {
            return Err(PyBufferError::new_err(format!(
                "DynWinRTArray with non-blittable element type {:?} does not support the buffer protocol",
                data.element_type.kind()
            )));
        }
        let format = pep3118_format_for_type(&data.element_type)?;
        let lease = data.acquire_raw_lease().map_err(map_dynwinrt_error)?;
        let exports = borrowed.increment_buffer_exports();
        (lease, format, ExportReserveGuard(Some(exports)))
    };

    let itemsize = pyo3::ffi::Py_ssize_t::try_from(lease.element_size()).map_err(|_| {
        PyBufferError::new_err(format!(
            "DynWinRTArray element size {} exceeds platform Py_ssize_t maximum",
            lease.element_size()
        ))
    })?;
    let shape = pyo3::ffi::Py_ssize_t::try_from(lease.len()).map_err(|_| {
        PyBufferError::new_err(format!(
            "DynWinRTArray length {} exceeds platform Py_ssize_t maximum",
            lease.len()
        ))
    })?;
    let byte_len = shape.checked_mul(itemsize).ok_or_else(|| {
        PyBufferError::new_err("DynWinRTArray byte length exceeds platform Py_ssize_t maximum")
    })?;

    let buf_ptr = lease.as_ptr().cast_mut().cast::<c_void>();
    let exports = reserve.0.take().expect("array buffer export reserved");
    let exported = Box::new(ExportedArrayBuffer {
        _lease: lease,
        exports,
        format,
        shape,
        stride: itemsize,
    });
    let raw = Box::into_raw(exported);

    let shape_ptr = if (flags & pyo3::ffi::PyBUF_ND) == pyo3::ffi::PyBUF_ND {
        unsafe { std::ptr::addr_of_mut!((*raw).shape) }
    } else {
        std::ptr::null_mut()
    };
    let strides_ptr = if (flags & pyo3::ffi::PyBUF_STRIDES) == pyo3::ffi::PyBUF_STRIDES {
        unsafe { std::ptr::addr_of_mut!((*raw).stride) }
    } else {
        std::ptr::null_mut()
    };
    let format_ptr = if (flags & pyo3::ffi::PyBUF_FORMAT) == pyo3::ffi::PyBUF_FORMAT {
        unsafe { (*raw).format.as_ptr().cast_mut() }
    } else {
        std::ptr::null_mut()
    };

    unsafe {
        let exporter = slf.as_ptr();
        pyo3::ffi::Py_INCREF(exporter);
        (*view).buf = buf_ptr;
        (*view).obj = exporter;
        (*view).len = byte_len;
        (*view).itemsize = itemsize;
        (*view).readonly = 1;
        (*view).ndim = 1;
        (*view).format = format_ptr;
        (*view).shape = shape_ptr;
        (*view).strides = strides_ptr;
        (*view).suboffsets = std::ptr::null_mut();
        (*view).internal = raw.cast::<c_void>();
    }
    Ok(())
}

pub(crate) unsafe fn release_exported_array_buffer(view: *mut pyo3::ffi::Py_buffer) {
    if view.is_null() {
        return;
    }
    let internal = unsafe { (*view).internal };
    if internal.is_null() {
        return;
    }
    unsafe {
        (*view).internal = std::ptr::null_mut();
        (*view).shape = std::ptr::null_mut();
        (*view).strides = std::ptr::null_mut();
        (*view).format = std::ptr::null_mut();
    }
    let exported = unsafe { Box::from_raw(internal.cast::<ExportedArrayBuffer>()) };
    exported.exports.fetch_sub(1, Ordering::Release);
    drop(exported);
}

struct PyBufferGuard {
    view: pyo3::ffi::Py_buffer,
}

impl Drop for PyBufferGuard {
    fn drop(&mut self) {
        unsafe {
            pyo3::ffi::PyBuffer_Release(&mut self.view);
        }
    }
}

pub(crate) fn array_from_buffer(
    py: Python<'_>,
    obj: &Bound<'_, PyAny>,
    element_type: &TypeHandle,
) -> PyResult<ArrayData> {
    if !dynwinrt::is_strictly_blittable_type(element_type) {
        return Err(PyTypeError::new_err(format!(
            "DynWinRTArray.from_buffer requires a strictly blittable element_type, got {:?}",
            element_type.kind()
        )));
    }

    // Zero-copy fast path only for exact `bytes` (not subclasses, which may
    // override PEP 688 `__buffer__`) when element_type is UInt8.
    if element_type.kind() == TypeKind::U8
        && let Ok(bytes) = obj.cast_exact::<PyBytes>()
    {
        if bytes.as_bytes().is_empty() {
            return Ok(ArrayData::empty(element_type.clone()));
        }
        let backed = PyBackedBytes::from(bytes.to_owned());
        return ArrayData::from_raw_backing(element_type.clone(), Arc::new(PyBytesBacking(backed)))
            .map_err(map_dynwinrt_error);
    }

    let mut raw_view: pyo3::ffi::Py_buffer = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        pyo3::ffi::PyObject_GetBuffer(obj.as_ptr(), &mut raw_view, pyo3::ffi::PyBUF_FULL_RO)
    };
    if rc != 0 {
        return Err(PyErr::fetch(py));
    }
    let mut guard = PyBufferGuard { view: raw_view };

    if !guard.view.suboffsets.is_null()
        || unsafe { pyo3::ffi::PyBuffer_IsContiguous(&guard.view, b'C' as c_char) } == 0
    {
        return Err(PyBufferError::new_err(
            "DynWinRTArray.from_buffer requires a C-contiguous buffer",
        ));
    }
    if guard.view.ndim != 1 {
        return Err(PyValueError::new_err(format!(
            "DynWinRTArray.from_buffer requires a 1D buffer, got {}D",
            guard.view.ndim
        )));
    }
    let byte_len = usize::try_from(guard.view.len)
        .map_err(|_| PyBufferError::new_err("buffer reported a negative byte length"))?;
    let itemsize = usize::try_from(guard.view.itemsize)
        .map_err(|_| PyBufferError::new_err("buffer reported a non-positive itemsize"))?;
    if itemsize == 0 {
        return Err(PyBufferError::new_err("buffer reported a zero itemsize"));
    }

    let format_str = if guard.view.format.is_null() {
        "B"
    } else {
        unsafe { CStr::from_ptr(guard.view.format) }
            .to_str()
            .map_err(|_| PyValueError::new_err("buffer format string is not valid UTF-8"))?
    };

    validate_buffer_format_for_type(format_str, itemsize, element_type)
        .map_err(PyValueError::new_err)?;

    let elem_size = element_type.element_size();
    if !byte_len.is_multiple_of(elem_size) {
        return Err(PyValueError::new_err(format!(
            "buffer byte length {byte_len} is not a multiple of element size {elem_size}"
        )));
    }
    let len = byte_len / elem_size;
    if len == 0 {
        return Ok(ArrayData::empty(element_type.clone()));
    }
    if guard.view.buf.is_null() {
        return Err(PyBufferError::new_err(
            "non-empty Python buffer has a null data pointer",
        ));
    }

    // Identify the underlying mutable buffer owner (e.g. `bytearray` inside a
    // `memoryview`) so free-threaded CPython (3.13t–3.15t) critical sections
    // serialize our `PyBuffer_ToContiguous` snapshot against concurrent Python
    // writers on the same exporter.
    let lock_target: Option<Bound<'_, PyAny>> = if !guard.view.obj.is_null() {
        let view_obj = unsafe { pyo3::Borrowed::from_ptr(py, guard.view.obj) }.to_owned();
        if view_obj.is_instance_of::<pyo3::types::PyMemoryView>() {
            view_obj
                .getattr("obj")
                .ok()
                .filter(|inner| !inner.is_none())
        } else {
            Some(view_obj)
        }
    } else {
        None
    };

    // SAFETY: `PyBuffer_ToContiguous` initializes all `count` bytes in `dst`
    // whenever it returns 0.
    unsafe {
        ArrayData::from_aligned_bytes_with(
            element_type.clone(),
            len,
            |dst, count| -> PyResult<()> {
                let copy = || {
                    let copy_rc = pyo3::ffi::PyBuffer_ToContiguous(
                        dst.cast::<c_void>(),
                        &mut guard.view,
                        count as pyo3::ffi::Py_ssize_t,
                        b'C' as c_char,
                    );
                    if copy_rc != 0 {
                        return Err(PyErr::fetch(py));
                    }
                    Ok(())
                };
                match lock_target.as_ref() {
                    Some(target) if !target.is(obj) => {
                        pyo3::sync::critical_section::with_critical_section2(obj, target, copy)
                    }
                    _ => pyo3::sync::critical_section::with_critical_section(obj, copy),
                }
            },
        )?
    }
    .map_err(map_dynwinrt_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dynwinrt::MetadataTable;

    #[test]
    fn format_generation_and_roundtrip_validation() {
        let table = MetadataTable::new();
        let primitives = [
            (table.bool_type(), "?", 1),
            (table.i8_type(), "b", 1),
            (table.u8_type(), "B", 1),
            (table.i16_type(), "h", 2),
            (table.u16_type(), "H", 2),
            (table.char16_type(), "H", 2),
            (table.i32_type(), "i", 4),
            (table.hresult(), "i", 4),
            (table.u32_type(), "I", 4),
            (table.i64_type(), "q", 8),
            (table.u64_type(), "Q", 8),
            (table.f32_type(), "f", 4),
            (table.f64_type(), "d", 8),
            (table.guid_type(), GUID_PEP3118_FORMAT, 16),
        ];
        for (ty, expected_fmt, size) in &primitives {
            let generated = pep3118_format_for_type(ty).unwrap();
            assert_eq!(generated.to_str().unwrap(), *expected_fmt);
            assert!(validate_buffer_format_for_type(expected_fmt, *size, ty).is_ok());
        }

        // Signed/unsigned enums
        let signed_enum = table.enum_type("Tests.SignedEnum", vec![("A".into(), 1)]);
        let unsigned_enum = table
            .enum_type_with_underlying("Tests.UnsignedEnum", vec![("B".into(), 1)], TypeKind::U32)
            .unwrap();
        assert_eq!(
            pep3118_format_for_type(&signed_enum)
                .unwrap()
                .to_str()
                .unwrap(),
            "i"
        );
        assert_eq!(
            pep3118_format_for_type(&unsigned_enum)
                .unwrap()
                .to_str()
                .unwrap(),
            "I"
        );
        assert!(validate_buffer_format_for_type("l", 4, &signed_enum).is_ok());
        assert!(validate_buffer_format_for_type("<L", 4, &unsigned_enum).is_ok());
        assert!(validate_buffer_format_for_type("I", 4, &signed_enum).is_err());
        assert!(validate_buffer_format_for_type("i", 4, &unsigned_enum).is_err());

        // Big-endian and cross-type mismatches rejected
        assert!(validate_buffer_format_for_type(">i", 4, &table.i32_type()).is_err());
        assert!(validate_buffer_format_for_type("!f", 4, &table.f32_type()).is_err());
        assert!(validate_buffer_format_for_type("i", 4, &table.f32_type()).is_err());
        assert!(validate_buffer_format_for_type("b", 1, &table.u8_type()).is_err());
        assert!(validate_buffer_format_for_type("B", 1, &table.i32_type()).is_err());

        // GUID accepts both structured ctypes/NumPy format and flat 16B/16s/(16)B
        for fmt in [
            GUID_PEP3118_FORMAT,
            "T{<L:Data1:<H:Data2:<H:Data3:(8)<B:Data4:}",
            "16B",
            "16s",
            "(16)<B",
        ] {
            assert!(
                validate_buffer_format_for_type(fmt, 16, &table.guid_type()).is_ok(),
                "GUID should accept {fmt}"
            );
        }
        assert!(
            validate_buffer_format_for_type(
                "T{>I:d1:<H:d2:<H:d3:(8)<B:d4:}",
                16,
                &table.guid_type()
            )
            .is_err()
        );

        // Padded, tail-padded, and nested structs match CPython ctypes formats
        let inner = table.struct_type("Tests.InnerPt", &[table.f32_type(), table.f32_type()]);
        assert_eq!(
            pep3118_format_for_type(&inner).unwrap().to_str().unwrap(),
            "T{<f:f0:<f:f1:}"
        );
        let padded = table.struct_type("Tests.Padded", &[table.u8_type(), table.u32_type()]);
        assert_eq!(
            pep3118_format_for_type(&padded).unwrap().to_str().unwrap(),
            "T{<B:f0:3x<I:f1:}"
        );
        assert!(validate_buffer_format_for_type("T{<B:a:3x<L:b:}", 8, &padded).is_ok());
        assert!(validate_buffer_format_for_type("T{@B:a:I:b:}", 8, &padded).is_ok());
        assert!(validate_buffer_format_for_type("T{<B:a:<I:b:3x}", 8, &padded).is_err());

        let outer = table.struct_type(
            "Tests.Outer",
            &[inner.clone(), table.bool_type(), table.u8_type()],
        );
        assert_eq!(
            pep3118_format_for_type(&outer).unwrap().to_str().unwrap(),
            "T{T{<f:f0:<f:f1:}:f0:<?:f1:<B:f2:2x}"
        );
        assert!(
            validate_buffer_format_for_type("T{T{<f:x:<f:y:}:p:<?:flag:<B:tag:2x}", 12, &outer)
                .is_ok()
        );

        // OrderMode inheritance and standard-mode alignment rules inside T{...}:
        // 1. `n`/`N` are only valid under `@`, never inherited `<` (top-level or nested).
        assert!(FormatParser::new("<T{n:a:}").parse_top_level().is_err());
        assert!(
            FormatParser::new("T{<B:a:T{n:x:}:inner:}")
                .parse_top_level()
                .is_err()
        );

        // 2. `<T{B:a:I:b:}` inherits standard mode: unpadded offsets (a@0, b@1), size 5, align 1.
        assert_eq!(
            FormatParser::new("<T{B:a:I:b:}").parse_top_level().unwrap(),
            ParsedFormat::Struct {
                size: 5,
                align: 1,
                fields: vec![(0, ParsedFormat::U8), (1, ParsedFormat::U32)],
            }
        );

        // 3. Standard `<` nested struct has align 1, so under outer `@` it lands at
        //    offset 1 instead of offset 2 and must be rejected against WinRT's padded layout.
        let inner_u16 = table.struct_type("Tests.InnerU16", &[table.u16_type(), table.u16_type()]);
        let outer_u16 = table.struct_type(
            "Tests.OuterU16",
            &[table.u8_type(), inner_u16, table.u16_type()],
        );
        assert_eq!(outer_u16.size_of(), 8);
        assert_eq!(outer_u16.field_offset(0), 0);
        assert_eq!(outer_u16.field_offset(1), 2);
        assert_eq!(outer_u16.field_offset(2), 6);
        assert!(
            validate_buffer_format_for_type("T{@B:tag:T{<H:x:<H:y:}:inner:H:tail:}", 8, &outer_u16)
                .is_err()
        );
        // With explicit padding (or native `@` inner), the same WinRT layout is accepted.
        assert!(
            validate_buffer_format_for_type("T{@B:tag:T{@H:x:H:y:}:inner:H:tail:}", 8, &outer_u16)
                .is_ok()
        );
        assert!(
            validate_buffer_format_for_type(
                "T{<B:tag:xT{<H:x:<H:y:}:inner:<H:tail:}",
                8,
                &outer_u16
            )
            .is_ok()
        );
    }
}
