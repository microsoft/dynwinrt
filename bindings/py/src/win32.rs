// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python Flat Win32 runtime (`dynwinrt.dynwinrt._win32` private submodule).
//!
//! Exposed strictly through the Option A 3-layer Python package architecture:
//! - `dynwinrt.win32` (safe user surface)
//! - `dynwinrt.win32.abi` (safe generated codegen ABI plumbing)
//! - `dynwinrt.win32.unsafe` (manual unsafe escape hatch)
//!
//! Zero symbols leak onto the root `dynwinrt` WinRT surface or `dynwinrt.com`.
//! All `#[pyclass]` types are `frozen` and safe under free-threaded CPython
//! (`gil_used = false`), and all native Win32 calls, handle cleanups, and
//! subsystem transitions run under `py.detach(...)` (releasing the GIL).
//!
//! ## Buffer concurrency semantics
//!
//! Safe byte-buffer inputs require exact built-in `bytes`, `bytearray`, or
//! nested `memoryview` chains backed by exact `bytes`/`bytearray` (rejecting
//! subclasses and third-party PEP 3118 exporters). Writable outputs are staged
//! into owned 8-byte-aligned native buffers during `py.detach(...)` so native
//! Win32 code never writes directly into Python memory, and copies to/from
//! mutable Python buffers run inside the root `bytearray` critical section via
//! `AtomicU8` (`Ordering::Relaxed`). Concurrent Python mutations through
//! sibling `memoryview` aliases on the same `bytearray` during an active Win32
//! call are unsynchronized in CPython itself (matching standard CPython
//! `bytearray`/`memoryview` and `file.readinto` semantics); callers must not
//! mutate aliased views while a Win32 call on that buffer is in flight.

use std::collections::{BTreeMap, HashMap};
use std::ffi::{CString, OsString, c_char, c_int, c_void};
use std::marker::PhantomData;
use std::mem::{ManuallyDrop, MaybeUninit, size_of};
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use dynwinrt::win32::descriptor::{
    self, AggregateDescriptor, AggregateKind, FieldDescriptor, FieldKind, FieldValue, FunctionSpec,
    MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH, MAX_WIN32_NAME_LENGTH, MAX_WIN32_PARAMETERS,
    NestedAggregateLayout, ParameterSpec,
};
use dynwinrt::win32::subsystem::SubsystemKind;
use dynwinrt::win32::{CallPlan, Cleanup, NativeAggregateBuffer, OwnedResource};
use pyo3::exceptions::{
    PyBufferError, PyIndexError, PyKeyError, PyMemoryError, PyOverflowError, PyRuntimeError,
    PyTypeError, PyValueError,
};
use pyo3::ffi;
use pyo3::gc::{PyTraverseError, PyVisit};
use pyo3::prelude::*;
use pyo3::types::{
    PyBool, PyByteArray, PyBytes, PyDict, PyFloat, PyInt, PyMapping, PyMemoryView, PySequence,
    PyString, PyTuple,
};
use windows::core::{GUID, IUnknown, Interface as _};

use crate::com::map_com_error;
use crate::com_automation::{NativeSend, drop_detached_if_attached};
use crate::com_borrowed::OwnedContextSlot;
use crate::com_input::{
    extract_index, parse_bool_strict, parse_f32_strict, parse_f64_strict, parse_guid, parse_i8,
    parse_i16, parse_i32, parse_i64, parse_isize, parse_u8, parse_u16, parse_u32, parse_u64,
    parse_usize,
};
use crate::com_value::{ComInvocationPin, ComOwner, DynComValue, RawComPtr};
use crate::runtime::{DynWinRTValue, WinGUID, detach_native};
use crate::win32_error::{
    map_win32_error, map_win32_windows_error, raise_call_error, register_error_types,
};
use crate::win32_io::{DynWin32OverlappedOperation, register_io_types};
use crate::win32_subsystem::{
    DynWin32SubsystemContext, init_gdi_plus, init_media_foundation, init_winsock, require_subsystem,
};

#[path = "win32_bitmap.rs"]
mod bitmap;
use bitmap::{DynWin32BitmapBgra, DynWin32SelectedBitmap};

pub(crate) const MAX_BUFFER_BYTES: usize = 64 * 1024 * 1024;
const MAX_DESCRIPTOR_JSON_DEPTH: usize = 128;
const MAX_MEMORYVIEW_NESTING: usize = 32;

// ======================================================================
// 8-byte aligned owned buffer snapshots & synchronized Py_buffer staging
// ======================================================================

pub(crate) struct AlignedSnapshot {
    words: Vec<u64>,
    byte_len: usize,
}

impl AlignedSnapshot {
    fn zeroed(byte_len: usize) -> PyResult<Self> {
        let word_len = byte_len.div_ceil(size_of::<u64>()).max(1);
        let mut words = Vec::new();
        words
            .try_reserve_exact(word_len)
            .map_err(|_| PyMemoryError::new_err("Unable to allocate Win32 buffer snapshot"))?;
        words.resize(word_len, 0u64);
        Ok(Self { words, byte_len })
    }

    fn from_slice(src: &[u8]) -> PyResult<Self> {
        let mut out = Self::zeroed(src.len())?;
        if !src.is_empty() {
            unsafe {
                ptr::copy_nonoverlapping(src.as_ptr(), out.as_mut_byte_ptr(), src.len());
            }
        }
        Ok(out)
    }

    pub(crate) fn len(&self) -> usize {
        self.byte_len
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.words.as_ptr().cast::<u8>(), self.byte_len) }
    }

    pub(crate) fn as_ptr(&self) -> *mut c_void {
        self.words.as_ptr() as *mut c_void
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut c_void {
        self.words.as_mut_ptr().cast::<c_void>()
    }

    fn as_mut_byte_ptr(&mut self) -> *mut u8 {
        self.words.as_mut_ptr().cast::<u8>()
    }
}

/// Copies `len` bytes from a pinned Python buffer into an owned 8-byte-aligned
/// `AlignedSnapshot` using relaxed `AtomicU8` loads so Rust never constructs a
/// `&[u8]` slice over potentially aliased mutable Python memory (e.g. sibling
/// `memoryview` aliases on free-threaded CPython).
///
/// # Safety
///
/// `src` must point to at least `len` readable bytes kept pinned by an active
/// `PyBufferGuard` for the duration of this call.
unsafe fn copy_from_python_buffer_atomic(src: *const u8, len: usize) -> PyResult<AlignedSnapshot> {
    let mut dst = AlignedSnapshot::zeroed(len)?;
    if len > 0 {
        let dst_ptr = dst.as_mut_byte_ptr();
        for i in 0..len {
            let byte = unsafe { (&*src.add(i).cast::<AtomicU8>()).load(Ordering::Relaxed) };
            unsafe { dst_ptr.add(i).write(byte) };
        }
    }
    Ok(dst)
}

/// Copies `src` into a pinned writable Python buffer using relaxed `AtomicU8`
/// stores so Rust never constructs a `&mut [u8]` slice over potentially aliased
/// mutable Python memory.
///
/// # Safety
///
/// `dst` must point to at least `src.len()` writable bytes kept pinned by an
/// active `PyBufferGuard` for the duration of this call.
unsafe fn copy_into_python_buffer_atomic(dst: *mut u8, src: &[u8]) {
    for (i, &byte) in src.iter().enumerate() {
        unsafe {
            (&*dst.add(i).cast::<AtomicU8>()).store(byte, Ordering::Relaxed);
        }
    }
}

/// RAII wrapper over a CPython PEP 3118 `Py_buffer`, pinned to the attached
/// `Python<'py>` scope so `PyBuffer_Release` always runs on-GIL.
pub(crate) struct PyBufferGuard<'py> {
    view: ffi::Py_buffer,
    _py: PhantomData<Python<'py>>,
}

impl<'py> PyBufferGuard<'py> {
    fn acquire(obj: &Bound<'py, PyAny>, flags: c_int, name: &str) -> PyResult<Self> {
        let mut view = MaybeUninit::<ffi::Py_buffer>::zeroed();
        let rc = unsafe { ffi::PyObject_GetBuffer(obj.as_ptr(), view.as_mut_ptr(), flags) };
        if rc != 0 {
            let py = obj.py();
            let err = PyErr::fetch(py);
            if (flags & ffi::PyBUF_WRITABLE) != 0 && err.is_instance_of::<PyTypeError>(py) {
                return Err(PyTypeError::new_err(format!(
                    "{name}: expected a writable 1D contiguous byte buffer (bytearray or writable memoryview backed by bytearray), not {}",
                    obj.get_type().name()?
                )));
            }
            return Err(err);
        }
        Ok(Self {
            view: unsafe { view.assume_init() },
            _py: PhantomData,
        })
    }

    fn validate_1d_contiguous_bytes(
        &self,
        name: &str,
        max_bytes: usize,
        require_writable: bool,
    ) -> PyResult<usize> {
        if require_writable && self.view.readonly != 0 {
            return Err(PyBufferError::new_err(format!(
                "{name}: expected a writable buffer, got a read-only buffer"
            )));
        }
        if self.view.ndim != 1 {
            return Err(PyBufferError::new_err(format!(
                "{name}: expected a 1-dimensional byte buffer, got {} dimensions",
                self.view.ndim
            )));
        }
        if self.view.itemsize != 1 {
            return Err(PyBufferError::new_err(format!(
                "{name}: expected 1-byte itemsize, got {} bytes",
                self.view.itemsize
            )));
        }
        let contiguous = unsafe { ffi::PyBuffer_IsContiguous(&self.view, b'C' as c_char) };
        if contiguous == 0 {
            return Err(PyBufferError::new_err(format!(
                "{name}: expected a C-contiguous buffer (non-contiguous/strided views are unsupported)"
            )));
        }
        if self.view.len < 0 {
            return Err(PyBufferError::new_err(format!(
                "{name}: buffer length cannot be negative"
            )));
        }
        let len = self.view.len as usize;
        if len > max_bytes {
            return Err(PyValueError::new_err(format!(
                "{name}: buffer exceeds the {max_bytes} byte safety limit (got {len} bytes)"
            )));
        }
        if len > 0 && self.view.buf.is_null() {
            return Err(PyBufferError::new_err(format!(
                "{name}: non-empty buffer has a null backing pointer"
            )));
        }
        Ok(len)
    }

    fn buf_ptr(&self) -> *mut c_void {
        self.view.buf
    }

    fn len(&self) -> usize {
        self.view.len.max(0) as usize
    }
}

impl Drop for PyBufferGuard<'_> {
    fn drop(&mut self) {
        unsafe { ffi::PyBuffer_Release(&mut self.view) };
    }
}

/// Peels nested exact `memoryview` chains all the way down to the root backing
/// object and requires an exact built-in backing (`bytes` or `bytearray`;
/// strictly exact `bytearray` when `require_writable_backing` is true).
/// Rejects subclasses (which may override `__buffer__`) and arbitrary
/// third-party PEP 3118 exporters with `TypeError` on safe buffer paths.
fn resolve_safe_buffer_root<'py>(
    obj: &Bound<'py, PyAny>,
    name: &str,
    require_writable_backing: bool,
) -> PyResult<Bound<'py, PyAny>> {
    let mut current = obj.clone();
    let mut depth = 0usize;
    while current.is_exact_instance_of::<PyMemoryView>() {
        depth += 1;
        if depth > MAX_MEMORYVIEW_NESTING {
            return Err(PyValueError::new_err(format!(
                "{name}: memoryview nesting exceeds maximum depth ({MAX_MEMORYVIEW_NESTING})"
            )));
        }
        let inner = current.getattr("obj")?;
        if inner.is_none() || inner.is(&current) {
            return Err(PyTypeError::new_err(format!(
                "{name}: memoryview has no built-in bytes or bytearray backing"
            )));
        }
        current = inner;
    }

    if require_writable_backing {
        if current.is_exact_instance_of::<PyByteArray>() {
            return Ok(current);
        }
        return Err(PyTypeError::new_err(format!(
            "{name}: expected exact bytearray or a writable memoryview backed by exact bytearray (subclasses and third-party exporters are unsupported on safe Win32 paths), not {}",
            current.get_type().name()?
        )));
    }

    if current.is_exact_instance_of::<PyBytes>() || current.is_exact_instance_of::<PyByteArray>() {
        return Ok(current);
    }

    Err(PyTypeError::new_err(format!(
        "{name}: expected exact bytes, bytearray, or a memoryview backed by exact bytes/bytearray (subclasses and third-party exporters are unsupported on safe Win32 paths), not {}",
        current.get_type().name()?
    )))
}

fn with_buffer_root_critical_section<R>(
    obj: &Bound<'_, PyAny>,
    root: &Bound<'_, PyAny>,
    f: impl FnOnce() -> R,
) -> R {
    if !root.is(obj) {
        pyo3::sync::critical_section::with_critical_section2(obj, root, f)
    } else {
        pyo3::sync::critical_section::with_critical_section(obj, f)
    }
}

/// Snapshots a strictly immutable 1D contiguous exact `bytes` buffer (`bytes`
/// or a nested read-only `memoryview` chain whose peeled root is exact
/// `bytes`) into an 8-byte-aligned owned Rust buffer.
///
/// Rejects mutable `bytearray`, writable `memoryview`, read-only views backed
/// by mutable `bytearray` (e.g. `memoryview(bytearray(...)).toreadonly()`),
/// `bytes` subclasses, and third-party PEP 3118 exporters with `TypeError` so
/// free-threaded CPython (3.14t/3.15t) cannot race against sibling mutable
/// views during snapshotting.
fn snapshot_immutable_bytes_buffer(
    obj: &Bound<'_, PyAny>,
    name: &str,
    max_bytes: usize,
) -> PyResult<AlignedSnapshot> {
    if let Ok(bytes) = obj.cast_exact::<PyBytes>() {
        let slice = bytes.as_bytes();
        if slice.len() > max_bytes {
            return Err(PyValueError::new_err(format!(
                "{name}: buffer exceeds the {max_bytes} byte safety limit (got {} bytes)",
                slice.len()
            )));
        }
        return AlignedSnapshot::from_slice(slice);
    }
    let mut current = obj.clone();
    let mut depth = 0usize;
    while current.is_exact_instance_of::<PyMemoryView>() {
        depth += 1;
        if depth > MAX_MEMORYVIEW_NESTING {
            return Err(PyValueError::new_err(format!(
                "{name}: memoryview nesting exceeds maximum depth ({MAX_MEMORYVIEW_NESTING})"
            )));
        }
        let inner = current.getattr("obj")?;
        if inner.is_none() || inner.is(&current) {
            return Err(PyTypeError::new_err(format!(
                "{name}: memoryview has no built-in bytes backing"
            )));
        }
        current = inner;
    }
    if !current.is_exact_instance_of::<PyBytes>() {
        return Err(PyTypeError::new_err(format!(
            "{name}: expected exact bytes or a read-only memoryview backed by exact bytes (mutable bytearray, writable memoryview, subclasses, and third-party exporters are unsupported), not {}",
            current.get_type().name()?
        )));
    }
    let guard = PyBufferGuard::acquire(obj, ffi::PyBUF_ND | ffi::PyBUF_STRIDES, name)?;
    if guard.view.readonly == 0 {
        return Err(PyTypeError::new_err(format!(
            "{name}: expected an immutable read-only bytes buffer, got a writable view"
        )));
    }
    let len = guard.validate_1d_contiguous_bytes(name, max_bytes, false)?;
    let slice = if len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(guard.buf_ptr().cast::<u8>(), len) }
    };
    AlignedSnapshot::from_slice(slice)
}

/// Safely snapshots a read-only 1D contiguous exact built-in byte buffer
/// (`bytes`, `bytearray`, or nested `memoryview` backed by `bytes`/`bytearray`)
/// inside a free-threaded critical section on the root backing object into an
/// 8-byte-aligned owned Rust buffer.
pub(crate) fn snapshot_readonly_buffer(
    _py: Python<'_>,
    obj: &Bound<'_, PyAny>,
    name: &str,
    max_bytes: usize,
) -> PyResult<AlignedSnapshot> {
    if let Ok(bytes) = obj.cast_exact::<PyBytes>() {
        let slice = bytes.as_bytes();
        if slice.len() > max_bytes {
            return Err(PyValueError::new_err(format!(
                "{name}: buffer exceeds the {max_bytes} byte safety limit (got {} bytes)",
                slice.len()
            )));
        }
        return AlignedSnapshot::from_slice(slice);
    }
    let root = resolve_safe_buffer_root(obj, name, false)?;
    let guard = PyBufferGuard::acquire(obj, ffi::PyBUF_ND | ffi::PyBUF_STRIDES, name)?;
    let len = guard.validate_1d_contiguous_bytes(name, max_bytes, false)?;
    with_buffer_root_critical_section(obj, &root, || unsafe {
        copy_from_python_buffer_atomic(guard.buf_ptr().cast::<u8>(), len)
    })
}

/// Validates a writable 1D contiguous byte buffer (exact `bytearray` or nested
/// writable `memoryview` backed by exact `bytearray`) eagerly at value
/// construction time and returns its measured byte length.
pub(crate) fn validate_writable_buffer(
    obj: &Bound<'_, PyAny>,
    name: &str,
    _alignment: usize,
    reject_null_if_non_nullable: bool,
) -> PyResult<usize> {
    let _root = resolve_safe_buffer_root(obj, name, true)?;
    let guard = PyBufferGuard::acquire(
        obj,
        ffi::PyBUF_WRITABLE | ffi::PyBUF_ND | ffi::PyBUF_STRIDES,
        name,
    )?;
    let len = guard.validate_1d_contiguous_bytes(name, MAX_BUFFER_BYTES, true)?;
    if reject_null_if_non_nullable && len > 0 && guard.buf_ptr().is_null() {
        return Err(PyValueError::new_err(format!(
            "{name}: non-nullable writable buffer requires non-empty backing storage"
        )));
    }
    Ok(len)
}

/// On-GIL commit record for a writable buffer staged into an owned native
/// `AlignedSnapshot` across a detached Win32 call. Holding `guard` pins
/// `ob_exports > 0` on the root `bytearray` so Python cannot resize it while
/// native code executes, while Win32 writes strictly into the owned staging
/// buffer (eliminating all off-GIL data races against Python aliases).
struct StagedWritableCommit<'py> {
    target: Bound<'py, PyAny>,
    root: Bound<'py, PyAny>,
    guard: PyBufferGuard<'py>,
    staged_len: usize,
}

impl StagedWritableCommit<'_> {
    fn physical_range(&self) -> PyResult<Option<(usize, usize)>> {
        if self.staged_len == 0 {
            return Ok(None);
        }
        let start = self.guard.buf_ptr() as usize;
        let end = start.checked_add(self.staged_len).ok_or_else(|| {
            PyBufferError::new_err("writable_data_pointer(): buffer address range overflow")
        })?;
        Ok(Some((start, end)))
    }

    fn commit_from(&self, snapshot: &AlignedSnapshot) -> PyResult<()> {
        with_buffer_root_critical_section(&self.target, &self.root, || {
            let current_len = self.guard.len();
            if current_len != self.staged_len || snapshot.len() != self.staged_len {
                return Err(PyBufferError::new_err(format!(
                    "writable_data_pointer(): target buffer length changed during Win32 call (expected {} bytes, observed {} bytes)",
                    self.staged_len, current_len
                )));
            }
            if self.staged_len > 0 {
                unsafe {
                    copy_into_python_buffer_atomic(
                        self.guard.buf_ptr().cast::<u8>(),
                        snapshot.as_bytes(),
                    );
                }
            }
            Ok(())
        })
    }
}

/// Acquires ONE locked `PyBuffer` export on a synchronized exact-`bytearray`
/// writable buffer, checks that it did not shrink below `expected_len`, and
/// snapshots its bytes inside the root `bytearray` critical section into an
/// 8-byte-aligned owned native staging buffer using relaxed `AtomicU8` loads.
fn stage_writable_buffer<'py>(
    obj: &Bound<'py, PyAny>,
    name: &str,
    expected_len: usize,
) -> PyResult<(AlignedSnapshot, StagedWritableCommit<'py>)> {
    let root = resolve_safe_buffer_root(obj, name, true)?;
    let guard = PyBufferGuard::acquire(
        obj,
        ffi::PyBUF_WRITABLE | ffi::PyBUF_ND | ffi::PyBUF_STRIDES,
        name,
    )?;
    let staged_len = guard.validate_1d_contiguous_bytes(name, MAX_BUFFER_BYTES, true)?;
    if staged_len < expected_len {
        return Err(PyValueError::new_err(format!(
            "{name}: writable buffer shrank from {expected_len} bytes to {staged_len} bytes before Win32 dispatch"
        )));
    }
    let snapshot = with_buffer_root_critical_section(obj, &root, || {
        let current_len = guard.len();
        if current_len != staged_len {
            return Err(PyBufferError::new_err(format!(
                "{name}: writable buffer length changed concurrently during staging"
            )));
        }
        unsafe { copy_from_python_buffer_atomic(guard.buf_ptr().cast::<u8>(), staged_len) }
    })?;
    Ok((
        snapshot,
        StagedWritableCommit {
            target: obj.clone(),
            root,
            guard,
            staged_len,
        },
    ))
}

fn pin_any_buffer<'py>(
    obj: &Bound<'py, PyAny>,
    name: &str,
) -> PyResult<(*mut c_void, usize, PyBufferGuard<'py>)> {
    let guard = PyBufferGuard::acquire(obj, ffi::PyBUF_ND | ffi::PyBUF_STRIDES, name)?;
    let len = guard.validate_1d_contiguous_bytes(name, MAX_BUFFER_BYTES, false)?;
    Ok((guard.buf_ptr(), len, guard))
}

fn ranges_overlap(a: (usize, usize), b: (usize, usize)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// Copies completed OVERLAPPED read bytes into a caller-provided writable
/// Python buffer (exact `bytearray` or nested writable `memoryview` backed by
/// exact `bytearray`) inside a free-threaded critical section on the root
/// backing using relaxed `AtomicU8` stores.
pub(crate) fn copy_into_writable_buffer(
    _py: Python<'_>,
    target: &Bound<'_, PyAny>,
    src: &[u8],
    name: &str,
) -> PyResult<()> {
    let root = resolve_safe_buffer_root(target, name, true)?;
    let guard = PyBufferGuard::acquire(
        target,
        ffi::PyBUF_WRITABLE | ffi::PyBUF_ND | ffi::PyBUF_STRIDES,
        name,
    )?;
    let len = guard.validate_1d_contiguous_bytes(name, MAX_BUFFER_BYTES, true)?;
    if src.len() > len {
        return Err(PyBufferError::new_err(format!(
            "{name}: transferred {} bytes exceeds current buffer capacity ({len} bytes)",
            src.len()
        )));
    }
    with_buffer_root_critical_section(target, &root, || {
        if guard.len() < src.len() {
            return Err(PyBufferError::new_err(format!(
                "{name}: target buffer shrank below transferred byte count ({} bytes)",
                src.len()
            )));
        }
        if !src.is_empty() {
            unsafe {
                copy_into_python_buffer_atomic(guard.buf_ptr().cast::<u8>(), src);
            }
        }
        Ok(())
    })
}

// ======================================================================
// Owned byte/string retention & string encoding
// ======================================================================

pub(crate) enum Win32OwnedBytes {
    Snapshot(AlignedSnapshot),
    Wide(Box<[u16]>),
    Ansi(Box<[u8]>),
}

impl Win32OwnedBytes {
    fn as_ptr(&self) -> *mut c_void {
        match self {
            Self::Snapshot(snap) => snap.as_ptr(),
            Self::Wide(units) => units.as_ptr() as *mut c_void,
            Self::Ansi(bytes) => bytes.as_ptr() as *mut c_void,
        }
    }

    fn byte_len(&self) -> usize {
        match self {
            Self::Snapshot(snap) => snap.len(),
            Self::Wide(units) => units.len() * size_of::<u16>(),
            Self::Ansi(bytes) => bytes.len(),
        }
    }
}

// Safety: `Win32OwnedBytes` holds immutable owned Rust buffers only.
unsafe impl Send for Win32OwnedBytes {}
unsafe impl Sync for Win32OwnedBytes {}

fn check_utf16_text(text: &str, name: &str) -> PyResult<Vec<u16>> {
    if text.contains('\0') {
        return Err(PyValueError::new_err(format!(
            "{name}: Win32 string input must not contain embedded NUL characters"
        )));
    }
    // UTF-8 byte length bounds the UTF-16 unit count, but can overestimate it.
    if text.len() >= MAX_BUFFER_BYTES / 2 && text.encode_utf16().count() >= MAX_BUFFER_BYTES / 2 {
        return Err(PyValueError::new_err(format!(
            "{name}: Win32 UTF-16 string exceeds the 64 MiB limit"
        )));
    }
    Ok(text.encode_utf16().collect())
}

fn push_utf16_units(storage: &mut Vec<u16>, units: &[u16], name: &str) -> PyResult<()> {
    let additional = units
        .len()
        .checked_add(1)
        .ok_or_else(|| PyValueError::new_err(format!("{name}: string length overflow")))?;
    let total = storage
        .len()
        .checked_add(additional)
        .filter(|len| *len < MAX_BUFFER_BYTES / 2)
        .ok_or_else(|| {
            PyValueError::new_err(format!("{name}: Win32 string exceeds the 64 MiB limit"))
        })?;
    storage
        .try_reserve_exact(additional)
        .map_err(|_| PyMemoryError::new_err("Unable to allocate Win32 string storage"))?;
    storage.extend_from_slice(units);
    storage.resize(total, 0);
    Ok(())
}

fn validate_terminated_string_bytes(
    bytes: &[u8],
    wide: bool,
    multi: bool,
    name: &str,
) -> PyResult<()> {
    let terminator = if wide { 2 } else { 1 } * if multi { 2 } else { 1 };
    if bytes.len() < terminator
        || (wide && !bytes.len().is_multiple_of(2))
        || bytes[bytes.len() - terminator..].iter().any(|b| *b != 0)
    {
        return Err(PyValueError::new_err(if multi && wide {
            format!(
                "{name}: Win32 wide multi-string buffer must have even byte length and end in two UTF-16 NUL code units"
            )
        } else if multi {
            format!("{name}: Win32 ANSI multi-string buffer must end in two NUL bytes")
        } else if wide {
            format!(
                "{name}: Win32 UTF-16 string buffer must have even byte length and end in a UTF-16 NUL code unit"
            )
        } else {
            format!("{name}: Win32 ANSI string buffer must end in a NUL byte")
        }));
    }
    Ok(())
}

fn encode_string_storage(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    nullable: bool,
    wide: bool,
    multi: bool,
    name: &str,
) -> PyResult<(dynwinrt::win32::Value, Option<Win32ValueOwner>)> {
    if value.is_none() {
        return if nullable {
            Ok((dynwinrt::win32::Value::Null, None))
        } else {
            Err(PyValueError::new_err(format!(
                "{name}: None requires an explicitly nullable string parameter"
            )))
        };
    }

    let is_str = value.is_instance_of::<PyString>();
    let is_multi_seq = multi
        && !is_str
        && !value.is_instance_of::<PyBytes>()
        && !value.is_instance_of::<pyo3::types::PyByteArray>()
        && !value.is_instance_of::<PyMemoryView>()
        && value.cast::<PySequence>().is_ok();

    if is_str || is_multi_seq {
        let mut units = Vec::new();
        if is_multi_seq {
            let seq = value.cast::<PySequence>()?;
            let len = seq.len()?;
            if len > MAX_BUFFER_BYTES / 2 - 2 {
                return Err(PyValueError::new_err(format!(
                    "{name}: Win32 multi-string sequence exceeds the storage limit"
                )));
            }
            for index in 0..len {
                let item = seq.get_item(index)?;
                let item_str = item.cast::<PyString>().map_err(|_| {
                    PyTypeError::new_err(format!(
                        "{name}: multi-string sequence elements must be str, not {}",
                        item.get_type()
                            .name()
                            .map_or_else(|_| "unknown".to_string(), |n| n.to_string())
                    ))
                })?;
                let item_units = check_utf16_text(item_str.to_str()?, name)?;
                if item_units.is_empty() && len > 1 {
                    return Err(PyValueError::new_err(format!(
                        "{name}: empty multi-string entries would truncate the list"
                    )));
                }
                push_utf16_units(&mut units, &item_units, name)?;
            }
            if len == 0 {
                push_utf16_units(&mut units, &[], name)?;
            }
        } else {
            let text = value.cast::<PyString>()?.to_str()?;
            let text_units = check_utf16_text(text, name)?;
            push_utf16_units(&mut units, &text_units, name)?;
        }
        if multi {
            push_utf16_units(&mut units, &[], name)?;
        }

        let owned = if wide {
            Arc::new(Win32OwnedBytes::Wide(units.into_boxed_slice()))
        } else {
            if units.iter().any(|u| *u > 0x7f) {
                return Err(PyValueError::new_err(format!(
                    "{name}: ANSI strings must be ASCII; pass explicitly encoded NUL-terminated bytes for another code page"
                )));
            }
            let bytes: Box<[u8]> = units.into_iter().map(|u| u as u8).collect();
            Arc::new(Win32OwnedBytes::Ansi(bytes))
        };
        let ptr = owned.as_ptr();
        return Ok((
            dynwinrt::win32::Value::Pointer(ptr),
            Some(Win32ValueOwner::OwnedBytes(owned)),
        ));
    }

    let snapshot = snapshot_readonly_buffer(py, value, name, MAX_BUFFER_BYTES)?;
    validate_terminated_string_bytes(snapshot.as_bytes(), wide, multi, name)?;
    let owned = Arc::new(Win32OwnedBytes::Snapshot(snapshot));
    let ptr = owned.as_ptr();
    Ok((
        dynwinrt::win32::Value::Pointer(ptr),
        Some(Win32ValueOwner::OwnedBytes(owned)),
    ))
}

fn encode_string_pointer_pointer(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    nullable: bool,
    wide: bool,
    name: &str,
) -> PyResult<DynWin32Value> {
    if value.is_none() {
        return if nullable {
            Ok(DynWin32Value::plain(dynwinrt::win32::Value::Null))
        } else {
            Err(PyValueError::new_err(format!(
                "{name}: None requires an explicitly nullable string pointer-slot parameter"
            )))
        };
    }
    let (inner_val, inner_owner) = encode_string_storage(py, value, false, wide, false, name)?;
    let (dynwinrt::win32::Value::Pointer(inner_ptr), Some(Win32ValueOwner::OwnedBytes(inner))) =
        (inner_val, inner_owner)
    else {
        return Err(PyRuntimeError::new_err(
            "Internal error: string storage did not produce an owned pointer",
        ));
    };
    let slot = Arc::new(inner_ptr as usize);
    let slot_ptr = Arc::as_ptr(&slot) as *mut c_void;
    Ok(DynWin32Value::with_owner(
        dynwinrt::win32::Value::Pointer(slot_ptr),
        Some(Win32ValueOwner::PointerSlot { inner, slot }),
    ))
}

// ======================================================================
// Descriptor JSON & strict closed-key FunctionSpec parsing
// ======================================================================

fn py_any_to_json(value: &Bound<'_, PyAny>, depth: usize) -> PyResult<serde_json::Value> {
    if depth > MAX_DESCRIPTOR_JSON_DEPTH {
        return Err(PyValueError::new_err(
            "Win32 native descriptor exceeds maximum nesting depth",
        ));
    }
    if value.is_none() {
        return Ok(serde_json::Value::Null);
    }
    if let Ok(b) = value.cast::<PyBool>() {
        return Ok(serde_json::Value::Bool(b.is_true()));
    }
    if let Ok(i) = value.cast::<PyInt>() {
        if let Ok(u) = i.extract::<u64>() {
            return Ok(serde_json::Value::Number(u.into()));
        }
        if let Ok(s) = i.extract::<i64>() {
            return Ok(serde_json::Value::Number(s.into()));
        }
        return Err(PyOverflowError::new_err(
            "Integer in Win32 native descriptor overflows 64 bits",
        ));
    }
    if let Ok(f) = value.cast::<PyFloat>() {
        let num = f.value();
        let Some(n) = serde_json::Number::from_f64(num) else {
            return Err(PyValueError::new_err(
                "Non-finite float in Win32 native descriptor",
            ));
        };
        return Ok(serde_json::Value::Number(n));
    }
    if let Ok(s) = value.cast::<PyString>() {
        return Ok(serde_json::Value::String(s.to_str()?.to_owned()));
    }
    if let Ok(dict) = value.cast::<PyDict>() {
        let mut map = serde_json::Map::with_capacity(dict.len());
        for (k, v) in dict.iter() {
            let key = k
                .cast::<PyString>()
                .map_err(|_| {
                    PyTypeError::new_err("Win32 native descriptor mapping keys must be str")
                })?
                .to_str()?
                .to_owned();
            map.insert(key, py_any_to_json(&v, depth + 1)?);
        }
        return Ok(serde_json::Value::Object(map));
    }
    if let Ok(mapping) = value.cast::<PyMapping>() {
        let items = mapping.items()?;
        let mut map = serde_json::Map::with_capacity(items.len());
        for pair in items.iter() {
            let tuple = pair.cast::<PyTuple>()?;
            let k = tuple.get_item(0)?;
            let v = tuple.get_item(1)?;
            let key = k
                .cast::<PyString>()
                .map_err(|_| {
                    PyTypeError::new_err("Win32 native descriptor mapping keys must be str")
                })?
                .to_str()?
                .to_owned();
            map.insert(key, py_any_to_json(&v, depth + 1)?);
        }
        return Ok(serde_json::Value::Object(map));
    }
    if let Ok(seq) = value.cast::<PySequence>() {
        let len = seq.len()?;
        let mut items = Vec::with_capacity(len);
        for index in 0..len {
            items.push(py_any_to_json(&seq.get_item(index)?, depth + 1)?);
        }
        return Ok(serde_json::Value::Array(items));
    }
    Err(PyTypeError::new_err(format!(
        "Unsupported value type {} inside Win32 native descriptor",
        value.get_type().name()?
    )))
}

fn descriptor_to_json_str(descriptor: &Bound<'_, PyAny>) -> PyResult<String> {
    if let Ok(text) = descriptor.cast::<PyString>() {
        let raw = text.to_str()?;
        if raw.len() > MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH {
            return Err(PyValueError::new_err(format!(
                "Win32 native descriptor exceeds the {MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH} byte safety limit"
            )));
        }
        return Ok(raw.to_owned());
    }
    if descriptor.cast::<PyMapping>().is_ok() {
        let root = py_any_to_json(descriptor, 0)?;
        let serialized = serde_json::to_string(&root).map_err(|err| {
            PyValueError::new_err(format!(
                "Failed to serialize Win32 native descriptor: {err}"
            ))
        })?;
        if serialized.len() > MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH {
            return Err(PyValueError::new_err(format!(
                "Win32 native descriptor exceeds the {MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH} byte safety limit"
            )));
        }
        return Ok(serialized);
    }
    Err(PyTypeError::new_err(format!(
        "Win32 native descriptor must be a JSON str or Mapping, not {}",
        descriptor.get_type().name()?
    )))
}

fn extract_mapping_entries<'py>(
    obj: &Bound<'py, PyAny>,
    context: &str,
) -> PyResult<Vec<(String, Bound<'py, PyAny>)>> {
    if let Ok(dict) = obj.cast::<PyDict>() {
        let mut entries = Vec::with_capacity(dict.len());
        for (k, v) in dict.iter() {
            let key = k
                .cast::<PyString>()
                .map_err(|_| PyTypeError::new_err(format!("{context} keys must be str")))?
                .to_str()?
                .to_owned();
            entries.push((key, v));
        }
        return Ok(entries);
    }
    let mapping = obj
        .cast::<PyMapping>()
        .map_err(|_| PyTypeError::new_err(format!("{context} must be a Mapping")))?;
    let items = mapping.items()?;
    let mut entries = Vec::with_capacity(items.len());
    for pair in items.iter() {
        let tuple = pair.cast::<PyTuple>()?;
        let k = tuple.get_item(0)?;
        let v = tuple.get_item(1)?;
        let key = k
            .cast::<PyString>()
            .map_err(|_| PyTypeError::new_err(format!("{context} keys must be str")))?
            .to_str()?
            .to_owned();
        entries.push((key, v));
    }
    Ok(entries)
}

fn extract_spec_str(val: &Bound<'_, PyAny>, field: &str, limit: usize) -> PyResult<String> {
    let text = val
        .cast::<PyString>()
        .map_err(|_| PyTypeError::new_err(format!("Win32 spec field `{field}` must be str")))?
        .to_str()?;
    if text.len() > limit {
        return Err(PyValueError::new_err(format!(
            "Win32 spec field `{field}` exceeds the {limit} byte safety limit"
        )));
    }
    Ok(text.to_owned())
}

fn extract_spec_opt_str(
    val: &Bound<'_, PyAny>,
    field: &str,
    limit: usize,
) -> PyResult<Option<String>> {
    if val.is_none() {
        Ok(None)
    } else {
        Ok(Some(extract_spec_str(val, field, limit)?))
    }
}

fn extract_spec_opt_descriptor(val: &Bound<'_, PyAny>, field: &str) -> PyResult<Option<String>> {
    if val.is_none() {
        Ok(None)
    } else {
        descriptor_to_json_str(val).map(Some).map_err(|err| {
            PyValueError::new_err(format!("Invalid Win32 spec field `{field}`: {err}"))
        })
    }
}

fn extract_spec_opt_bool(val: &Bound<'_, PyAny>, field: &str) -> PyResult<Option<bool>> {
    if val.is_none() {
        Ok(None)
    } else {
        Ok(Some(parse_bool_strict(val, field)?))
    }
}

fn set_once<T>(slot: &mut Option<T>, value: T, field: &str) -> PyResult<()> {
    if slot.is_some() {
        return Err(PyValueError::new_err(format!(
            "Duplicate Win32 specification field `{field}`"
        )));
    }
    *slot = Some(value);
    Ok(())
}

fn parse_py_parameter_spec(obj: &Bound<'_, PyAny>) -> PyResult<ParameterSpec> {
    let entries = extract_mapping_entries(obj, "Win32 parameter specification")?;
    let mut typ: Option<String> = None;
    let mut direction: Option<String> = None;
    let mut nullable: Option<Option<bool>> = None;
    let mut cleanup: Option<Option<String>> = None;
    let mut consumes_resource: Option<Option<bool>> = None;
    let mut resource_cleanup: Option<Option<String>> = None;
    let mut aggregate_descriptor: Option<Option<String>> = None;
    let mut pointee_descriptor: Option<Option<String>> = None;

    for (key, value) in entries {
        match key.as_str() {
            "type" => set_once(
                &mut typ,
                extract_spec_str(&value, "type", MAX_WIN32_NAME_LENGTH)?,
                "type",
            )?,
            "direction" => set_once(
                &mut direction,
                extract_spec_str(&value, "direction", MAX_WIN32_NAME_LENGTH)?,
                "direction",
            )?,
            "nullable" => set_once(
                &mut nullable,
                extract_spec_opt_bool(&value, "nullable")?,
                "nullable",
            )?,
            "cleanup" => set_once(
                &mut cleanup,
                extract_spec_opt_str(&value, "cleanup", MAX_WIN32_NAME_LENGTH)?,
                "cleanup",
            )?,
            "consumesResource" | "consumes_resource" => set_once(
                &mut consumes_resource,
                extract_spec_opt_bool(&value, &key)?,
                "consumes_resource",
            )?,
            "resourceCleanup" | "resource_cleanup" => set_once(
                &mut resource_cleanup,
                extract_spec_opt_str(&value, &key, MAX_WIN32_NAME_LENGTH)?,
                "resource_cleanup",
            )?,
            "aggregateDescriptor" | "aggregate_descriptor" => set_once(
                &mut aggregate_descriptor,
                extract_spec_opt_descriptor(&value, &key)?,
                "aggregate_descriptor",
            )?,
            "pointeeDescriptor" | "pointee_descriptor" => set_once(
                &mut pointee_descriptor,
                extract_spec_opt_descriptor(&value, &key)?,
                "pointee_descriptor",
            )?,
            unknown => {
                return Err(PyValueError::new_err(format!(
                    "Unknown Win32 parameter specification field `{unknown}`"
                )));
            }
        }
    }

    Ok(ParameterSpec {
        typ: typ.ok_or_else(|| {
            PyValueError::new_err("Win32 parameter specification is missing required field `type`")
        })?,
        direction: direction.ok_or_else(|| {
            PyValueError::new_err(
                "Win32 parameter specification is missing required field `direction`",
            )
        })?,
        nullable: nullable.flatten(),
        cleanup: cleanup.flatten(),
        consumes_resource: consumes_resource.flatten(),
        resource_cleanup: resource_cleanup.flatten(),
        aggregate_descriptor: aggregate_descriptor.flatten(),
        pointee_descriptor: pointee_descriptor.flatten(),
    })
}

fn parse_py_function_spec(obj: &Bound<'_, PyAny>) -> PyResult<FunctionSpec> {
    let entries = extract_mapping_entries(obj, "Win32 function specification")?;
    let mut dll: Option<String> = None;
    let mut entry_point: Option<String> = None;
    let mut parameters: Option<Vec<ParameterSpec>> = None;
    let mut return_type: Option<Option<String>> = None;
    let mut return_cleanup: Option<Option<String>> = None;
    let mut success_rule: Option<Option<String>> = None;
    let mut capture_last_error: Option<Option<bool>> = None;
    let mut calling_convention: Option<Option<String>> = None;
    let mut return_aggregate_descriptor: Option<Option<String>> = None;
    let mut call_contract_descriptor: Option<Option<String>> = None;

    for (key, value) in entries {
        match key.as_str() {
            "dll" => set_once(
                &mut dll,
                extract_spec_str(&value, "dll", MAX_WIN32_NAME_LENGTH)?,
                "dll",
            )?,
            "entryPoint" | "entry_point" => set_once(
                &mut entry_point,
                extract_spec_str(&value, &key, MAX_WIN32_NAME_LENGTH)?,
                "entry_point",
            )?,
            "parameters" => {
                if value.is_instance_of::<PyString>()
                    || value.is_instance_of::<PyBytes>()
                    || value.is_instance_of::<pyo3::types::PyByteArray>()
                {
                    return Err(PyTypeError::new_err(
                        "Win32 spec field `parameters` must be a sequence of parameter specs",
                    ));
                }
                let seq = value.cast::<PySequence>().map_err(|_| {
                    PyTypeError::new_err(
                        "Win32 spec field `parameters` must be a sequence of parameter specs",
                    )
                })?;
                let len = seq.len()?;
                if len > MAX_WIN32_PARAMETERS {
                    return Err(PyValueError::new_err(format!(
                        "Win32 parameter count exceeds the {MAX_WIN32_PARAMETERS} limit"
                    )));
                }
                let mut parsed = Vec::new();
                parsed
                    .try_reserve_exact(len)
                    .map_err(|_| PyMemoryError::new_err("Unable to allocate Win32 parameters"))?;
                for index in 0..len {
                    parsed.push(parse_py_parameter_spec(&seq.get_item(index)?)?);
                }
                set_once(&mut parameters, parsed, "parameters")?;
            }
            "returnType" | "return_type" => set_once(
                &mut return_type,
                extract_spec_opt_str(&value, &key, MAX_WIN32_NAME_LENGTH)?,
                "return_type",
            )?,
            "returnCleanup" | "return_cleanup" => set_once(
                &mut return_cleanup,
                extract_spec_opt_str(&value, &key, MAX_WIN32_NAME_LENGTH)?,
                "return_cleanup",
            )?,
            "successRule" | "success_rule" => set_once(
                &mut success_rule,
                extract_spec_opt_str(&value, &key, MAX_WIN32_NAME_LENGTH)?,
                "success_rule",
            )?,
            "captureLastError" | "capture_last_error" => set_once(
                &mut capture_last_error,
                extract_spec_opt_bool(&value, &key)?,
                "capture_last_error",
            )?,
            "callingConvention" | "calling_convention" => set_once(
                &mut calling_convention,
                extract_spec_opt_str(&value, &key, MAX_WIN32_NAME_LENGTH)?,
                "calling_convention",
            )?,
            "returnAggregateDescriptor" | "return_aggregate_descriptor" => set_once(
                &mut return_aggregate_descriptor,
                extract_spec_opt_descriptor(&value, &key)?,
                "return_aggregate_descriptor",
            )?,
            "callContractDescriptor" | "call_contract_descriptor" => set_once(
                &mut call_contract_descriptor,
                extract_spec_opt_descriptor(&value, &key)?,
                "call_contract_descriptor",
            )?,
            unknown => {
                return Err(PyValueError::new_err(format!(
                    "Unknown Win32 function specification field `{unknown}`"
                )));
            }
        }
    }

    Ok(FunctionSpec {
        dll: dll.ok_or_else(|| {
            PyValueError::new_err("Win32 function specification is missing required field `dll`")
        })?,
        entry_point: entry_point.ok_or_else(|| {
            PyValueError::new_err(
                "Win32 function specification is missing required field `entry_point`",
            )
        })?,
        parameters: parameters.unwrap_or_default(),
        return_type: return_type.flatten(),
        return_cleanup: return_cleanup.flatten(),
        success_rule: success_rule.flatten(),
        capture_last_error: capture_last_error.flatten(),
        calling_convention: calling_convention.flatten(),
        return_aggregate_descriptor: return_aggregate_descriptor.flatten(),
        call_contract_descriptor: call_contract_descriptor.flatten(),
    })
}

fn cleanup_name(cleanup: Cleanup) -> &'static str {
    match cleanup {
        Cleanup::None => "none",
        Cleanup::CloseHandle => "closeHandle",
        Cleanup::RegCloseKey => "regCloseKey",
        Cleanup::LocalFree => "localFree",
        Cleanup::GlobalFree => "globalFree",
        Cleanup::FreeLibrary => "freeLibrary",
        Cleanup::CloseServiceHandle => "closeServiceHandle",
        Cleanup::CoTaskMemFree => "coTaskMemFree",
        Cleanup::CredFree => "credFree",
        Cleanup::CloseSocket => "closeSocket",
        Cleanup::FindClose => "findClose",
        Cleanup::DestroyWindow => "destroyWindow",
        Cleanup::DestroyIcon => "destroyIcon",
        Cleanup::DestroyMenu => "destroyMenu",
        Cleanup::DeleteObject => "deleteObject",
        Cleanup::DeleteDC => "deleteDC",
        Cleanup::CertCloseStore => "certCloseStore",
        Cleanup::UnmapViewOfFile => "unmapViewOfFile",
        Cleanup::NetApiBufferFree => "netApiBufferFree",
        Cleanup::GdipDeleteGraphics => "gdipDeleteGraphics",
        Cleanup::GdipDisposeImage => "gdipDisposeImage",
        Cleanup::GdipDeletePen => "gdipDeletePen",
        Cleanup::GdipDeleteBrush => "gdipDeleteBrush",
        Cleanup::GdipDeletePath => "gdipDeletePath",
        Cleanup::GdipDeletePathIter => "gdipDeletePathIter",
        Cleanup::GdipDeleteMatrix => "gdipDeleteMatrix",
        Cleanup::GdipDeleteRegion => "gdipDeleteRegion",
        Cleanup::GdipDeleteFont => "gdipDeleteFont",
        Cleanup::GdipDeleteFontFamily => "gdipDeleteFontFamily",
        Cleanup::GdipDeleteStringFormat => "gdipDeleteStringFormat",
        Cleanup::GdipDisposeImageAttributes => "gdipDisposeImageAttributes",
        Cleanup::GdipDeleteCustomLineCap => "gdipDeleteCustomLineCap",
        Cleanup::GdipDeleteCachedBitmap => "gdipDeleteCachedBitmap",
        Cleanup::GdipDeleteEffect => "gdipDeleteEffect",
    }
}

fn parse_win32_handle_int(value: &Bound<'_, PyAny>, name: &str) -> PyResult<usize> {
    let idx = extract_index(value, name)?;
    if let Ok(unsigned) = idx.extract::<usize>() {
        return Ok(unsigned);
    }
    if let Ok(signed) = idx.extract::<isize>() {
        return Ok(signed as usize);
    }
    Err(PyOverflowError::new_err(format!(
        "{name}: handle integer does not fit this process pointer width"
    )))
}

// ======================================================================
// DynWin32Resource
// ======================================================================

/// Owned native Win32 resource handle with deterministic `close()` and `with`
/// context-manager support. Preserves handle ownership on fallible `close()`
/// failure so callers can resolve the failure and retry.
#[pyclass(frozen, module = "dynwinrt.win32")]
pub(crate) struct DynWin32Resource {
    inner: ManuallyDrop<Arc<OwnedResource>>,
}

struct DpapiInput(AlignedSnapshot);

impl Drop for DpapiInput {
    fn drop(&mut self) {
        for word in &mut self.0.words {
            unsafe { ptr::write_volatile(word, 0) };
        }
    }
}

fn with_dpapi_inputs<T: Send>(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    entropy: Option<&Bound<'_, PyAny>>,
    call: impl FnOnce(&[u8], Option<&[u8]>) -> dynwinrt::Result<T> + Send,
) -> PyResult<T> {
    let data = DpapiInput(snapshot_readonly_buffer(
        py,
        data,
        "data",
        u32::MAX as usize,
    )?);
    let entropy = entropy
        .map(|v| snapshot_readonly_buffer(py, v, "entropy", u32::MAX as usize).map(DpapiInput))
        .transpose()?;
    py.detach(move || call(data.0.as_bytes(), entropy.as_ref().map(|v| v.0.as_bytes())))
        .map_err(map_win32_error)
}

#[pyfunction(signature = (data, machine, entropy=None, description=None))]
fn protect_data<'py>(
    py: Python<'py>,
    data: &Bound<'py, PyAny>,
    machine: bool,
    entropy: Option<&Bound<'py, PyAny>>,
    description: Option<String>,
) -> PyResult<Bound<'py, PyBytes>> {
    use dynwinrt::win32::DpapiScope;
    let scope = if machine {
        DpapiScope::LocalMachine
    } else {
        DpapiScope::CurrentUser
    };
    let blob = with_dpapi_inputs(py, data, entropy, |bytes, salt| {
        dynwinrt::win32::protect_data(bytes, salt, description.as_deref(), scope)
    })?;
    Ok(PyBytes::new(py, &blob))
}

#[pyfunction(signature = (data, entropy=None))]
fn unprotect_data<'py>(
    py: Python<'py>,
    data: &Bound<'py, PyAny>,
    entropy: Option<&Bound<'py, PyAny>>,
) -> PyResult<(Bound<'py, PyBytes>, Option<String>)> {
    let mut result = with_dpapi_inputs(py, data, entropy, dynwinrt::win32::unprotect_data)?;
    let bytes = PyBytes::new_with(py, result.data.len(), |dst| {
        dst.copy_from_slice(&result.data);
        Ok(())
    });
    for byte in &mut result.data {
        unsafe { ptr::write_volatile(byte, 0) };
    }
    Ok((bytes?, result.description))
}

fn with_clipboard_owner<T: Send>(
    py: Python<'_>,
    owner: Option<&Bound<'_, PyAny>>,
    call: impl FnOnce(Option<usize>) -> dynwinrt::Result<T> + Send,
) -> PyResult<T> {
    let lease;
    let hwnd = match owner {
        None => None,
        Some(value) => match value.cast::<DynWin32Resource>() {
            Ok(resource) => {
                lease = resource
                    .get()
                    .inner()
                    .lease(Cleanup::DestroyWindow)
                    .map_err(map_win32_error)?;
                Some(lease.raw())
            }
            Err(_) => Some(parse_win32_handle_int(value, "owner_hwnd")?),
        },
    };
    py.detach(move || call(hwnd)).map_err(map_win32_error)
}

#[pyfunction(signature = (owner_hwnd=None))]
fn read_clipboard_text(
    py: Python<'_>,
    owner_hwnd: Option<&Bound<'_, PyAny>>,
) -> PyResult<Option<String>> {
    with_clipboard_owner(py, owner_hwnd, dynwinrt::win32::read_clipboard_text)?
        .map(|units| {
            String::from_utf16(&units)
                .map_err(|_| PyValueError::new_err("Invalid clipboard UTF-16"))
        })
        .transpose()
}

#[pyfunction(signature = (text, owner_hwnd=None))]
fn write_clipboard_text(
    py: Python<'_>,
    text: &str,
    owner_hwnd: Option<&Bound<'_, PyAny>>,
) -> PyResult<()> {
    let units = check_utf16_text(text, "write_clipboard_text")?;
    with_clipboard_owner(py, owner_hwnd, |hwnd| {
        dynwinrt::win32::write_clipboard_text(&units, hwnd)
    })
}

#[pyfunction(signature = (owner_hwnd=None))]
fn clear_clipboard(py: Python<'_>, owner_hwnd: Option<&Bound<'_, PyAny>>) -> PyResult<()> {
    with_clipboard_owner(py, owner_hwnd, dynwinrt::win32::clear_clipboard)
}

#[pyfunction]
fn load_icon_from_file(
    py: Python<'_>,
    path: OsString,
    width: &Bound<'_, PyAny>,
    height: &Bound<'_, PyAny>,
) -> PyResult<DynWin32Resource> {
    let width = parse_i32(width, "width")?;
    let height = parse_i32(height, "height")?;
    let path: Vec<u16> = path.encode_wide().collect();
    py.detach(|| dynwinrt::win32::load_icon_from_file(&path, width, height))
        .map(DynWin32Resource::from_arc)
        .map_err(map_win32_error)
}

impl Drop for DynWin32Resource {
    fn drop(&mut self) {
        let inner = unsafe { ManuallyDrop::take(&mut self.inner) };
        drop_detached_if_attached(NativeSend(inner));
    }
}

impl DynWin32Resource {
    pub(crate) fn from_arc(inner: Arc<OwnedResource>) -> Self {
        Self {
            inner: ManuallyDrop::new(inner),
        }
    }

    pub(crate) fn inner(&self) -> &Arc<OwnedResource> {
        &self.inner
    }

    fn close_detached(&self, py: Python<'_>) -> PyResult<()> {
        let inner = Arc::clone(&*self.inner);
        py.detach(move || inner.close())
            .map_err(map_win32_windows_error)
    }
}

#[pymethods]
impl DynWin32Resource {
    #[getter]
    fn value(&self) -> usize {
        self.inner.raw()
    }

    #[getter]
    fn closed(&self) -> bool {
        self.inner.is_closed()
    }

    #[getter]
    fn busy(&self) -> bool {
        self.inner.has_async_leases()
    }

    #[getter]
    fn active(&self) -> bool {
        self.inner.has_active_async_io()
    }

    #[getter]
    fn cleanup(&self) -> &'static str {
        cleanup_name(self.inner.cleanup())
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        self.close_detached(py)
    }

    fn __bool__(&self) -> bool {
        !self.inner.is_closed()
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        if slf.borrow(py).inner.is_closed() {
            return Err(PyRuntimeError::new_err(
                "This DynWin32Resource has already been closed",
            ));
        }
        Ok(slf)
    }

    fn __exit__(
        &self,
        py: Python<'_>,
        _exc_type: &Bound<'_, PyAny>,
        exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        finish_cleanup(py, exc_value, self.close_detached(py))
    }

    fn __repr__(&self) -> String {
        format!(
            "DynWin32Resource(value={:#x}, cleanup={:?}, closed={})",
            self.inner.raw(),
            self.cleanup(),
            self.inner.is_closed(),
        )
    }
}

fn finish_cleanup(
    py: Python<'_>,
    exc_value: &Bound<'_, PyAny>,
    result: PyResult<()>,
) -> PyResult<bool> {
    match result {
        Ok(()) => Ok(false),
        Err(cleanup_error) if !exc_value.is_none() => {
            if let Ok(module) = py.import("dynwinrt.dynwinrt")
                && let Ok(append) = module.getattr("_dynwinrt_append_exception_cause")
            {
                let _ = append.call1((exc_value, cleanup_error.value(py)));
            }
            Ok(false)
        }
        Err(cleanup_error) => Err(cleanup_error),
    }
}

// ======================================================================
// DynWin32NativeStruct & PEP 3118 read-only buffer export
// ======================================================================

struct AggregateAccessState {
    /// 0 = idle, > 0 = shared read / by-value call leases, -1 = exclusive write / pointer call lease.
    in_flight_calls: isize,
    /// Number of active PEP 3118 read-only memoryview exports.
    buffer_exports: usize,
}

pub(crate) struct NativeAggregateStorage {
    backing: Arc<NativeAggregateBuffer>,
    byte_length: usize,
    contains_pointers: bool,
    /// Map from pointer field byte offset -> `(written_clear_epoch, retained_bytes)`.
    owners: Mutex<BTreeMap<usize, (u64, Arc<Win32OwnedBytes>)>>,
    /// Single short-lived mutex linearizing `in_flight_calls` and
    /// `buffer_exports` (never held across native syscalls or Python calls).
    access: Mutex<AggregateAccessState>,
}

impl NativeAggregateStorage {
    fn from_descriptor(
        descriptor: &AggregateDescriptor,
        bytes: Option<&[u8]>,
    ) -> PyResult<Arc<Self>> {
        let backing = descriptor.create_buffer(bytes).map_err(map_win32_error)?;
        Ok(Arc::new(Self {
            backing,
            byte_length: descriptor.size(),
            contains_pointers: descriptor.contains_pointers(),
            owners: Mutex::new(BTreeMap::new()),
            access: Mutex::new(AggregateAccessState {
                in_flight_calls: 0,
                buffer_exports: 0,
            }),
        }))
    }

    fn from_nested(
        name: Option<&str>,
        layout: &NestedAggregateLayout,
        bytes: &[u8],
    ) -> PyResult<Arc<Self>> {
        let identity = name.unwrap_or("<anonymous>").to_owned();
        let pointer_layout = dynwinrt::win32::NativeAggregatePointerLayout::new(
            identity,
            layout.size,
            layout.alignment,
            Vec::new(),
        )
        .map_err(map_win32_error)?;
        let backing = dynwinrt::win32::NativeAggregateBuffer::new(pointer_layout, Some(bytes))
            .map_err(map_win32_error)?;
        Ok(Arc::new(Self {
            backing,
            byte_length: layout.size,
            contains_pointers: false,
            owners: Mutex::new(BTreeMap::new()),
            access: Mutex::new(AggregateAccessState {
                in_flight_calls: 0,
                buffer_exports: 0,
            }),
        }))
    }

    /// Retires ONLY retained input-buffer owners whose pointer slot overlaps a
    /// declared output field that core actually zeroed strictly after the
    /// owner was written (via `prepare_with_owned_cleanup`, `prepare`, or
    /// output extraction). Never retires owners on read-only input aggregates
    /// or on output fields skipped during partial-prepare cleanup errors.
    fn prune_cleared_owners(&self) {
        let mut owners = self
            .owners
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if owners.is_empty() {
            return;
        }
        owners.retain(|&offset, (written_epoch, _)| {
            !self
                .backing
                .is_range_cleared_since(offset, size_of::<usize>(), *written_epoch)
        });
    }

    fn active_buffer_exports(&self) -> usize {
        self.access
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .buffer_exports
    }

    fn acquire_shared_guard(
        self: &Arc<Self>,
        name: &str,
        action: &str,
    ) -> PyResult<AggregateCallLease> {
        let mut state = self
            .access
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if state.in_flight_calls < 0 {
            return Err(PyRuntimeError::new_err(format!(
                "Cannot {action} DynWin32NativeStruct `{name}` while an exclusive operation or native Win32 invocation is in flight"
            )));
        }
        state.in_flight_calls = state.in_flight_calls.checked_add(1).ok_or_else(|| {
            PyRuntimeError::new_err("DynWin32NativeStruct invocation lease count overflow")
        })?;
        drop(state);
        Ok(AggregateCallLease {
            storage: Arc::clone(self),
            exclusive: false,
        })
    }

    fn acquire_exclusive_guard(
        self: &Arc<Self>,
        name: &str,
        action: &str,
    ) -> PyResult<AggregateCallLease> {
        let mut state = self
            .access
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if state.buffer_exports > 0 {
            return Err(PyBufferError::new_err(format!(
                "Cannot {action} DynWin32NativeStruct `{name}` while {} exported memoryview(s) are still active; release all memoryviews and retry",
                state.buffer_exports
            )));
        }
        if state.in_flight_calls != 0 {
            return Err(PyRuntimeError::new_err(format!(
                "Cannot {action} DynWin32NativeStruct `{name}` while another operation or native Win32 invocation is in flight"
            )));
        }
        state.in_flight_calls = -1;
        drop(state);
        Ok(AggregateCallLease {
            storage: Arc::clone(self),
            exclusive: true,
        })
    }

    fn acquire_call_lease(self: &Arc<Self>, exclusive: bool) -> PyResult<AggregateCallLease> {
        if exclusive {
            self.acquire_exclusive_guard("aggregate", "pass by pointer")
        } else {
            self.acquire_shared_guard("aggregate", "pass by value")
        }
    }

    fn reserve_buffer_export(
        self: &Arc<Self>,
        view: &StructView,
        base_offset: usize,
    ) -> PyResult<(*mut c_void, usize)> {
        if self.contains_pointers || view.contains_pointers() {
            return Err(PyBufferError::new_err(
                "raw buffer views are unavailable for pointer-bearing native aggregates",
            ));
        }
        let size = view.size();
        let end = base_offset.checked_add(size).ok_or_else(|| {
            PyBufferError::new_err("native aggregate buffer view offset overflow")
        })?;
        if end > self.byte_length {
            return Err(PyBufferError::new_err(
                "native aggregate buffer view exceeds backing storage",
            ));
        }
        {
            let mut state = self
                .access
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if state.in_flight_calls < 0 {
                return Err(PyBufferError::new_err(format!(
                    "Cannot export memoryview of DynWin32NativeStruct `{}` while an exclusive native Win32 invocation is in flight",
                    view.name()
                )));
            }
            state.buffer_exports = state.buffer_exports.checked_add(1).ok_or_else(|| {
                PyBufferError::new_err("DynWin32NativeStruct buffer export count overflow")
            })?;
        }
        let base_ptr = self.backing.lease().as_ptr().cast::<u8>();
        let ptr = unsafe { base_ptr.add(base_offset) }
            .cast_mut()
            .cast::<c_void>();
        Ok((ptr, size))
    }

    fn release_buffer_export(&self) {
        let mut state = self
            .access
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.buffer_exports = state.buffer_exports.saturating_sub(1);
    }
}

struct AggregateCallLease {
    storage: Arc<NativeAggregateStorage>,
    exclusive: bool,
}

impl Drop for AggregateCallLease {
    fn drop(&mut self) {
        let mut state = self
            .storage
            .access
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if self.exclusive {
            state.in_flight_calls = 0;
        } else {
            state.in_flight_calls -= 1;
        }
    }
}

struct ExportedWin32StructBuffer {
    storage: Arc<NativeAggregateStorage>,
    format: CString,
    shape: ffi::Py_ssize_t,
    stride: ffi::Py_ssize_t,
}

struct ExportReserveGuard(Option<Arc<NativeAggregateStorage>>);

impl Drop for ExportReserveGuard {
    fn drop(&mut self) {
        if let Some(storage) = self.0.take() {
            storage.release_buffer_export();
        }
    }
}

fn serialize_nested_layout_json(layout: &NestedAggregateLayout) -> String {
    let fields = layout
        .fields
        .iter()
        .map(|field| {
            let typ = match &field.kind {
                FieldKind::I8 => r#"{"kind":"i8"}"#.to_owned(),
                FieldKind::U8 => r#"{"kind":"u8"}"#.to_owned(),
                FieldKind::I16 => r#"{"kind":"i16"}"#.to_owned(),
                FieldKind::U16 => r#"{"kind":"u16"}"#.to_owned(),
                FieldKind::I32 => r#"{"kind":"i32"}"#.to_owned(),
                FieldKind::U32 => r#"{"kind":"u32"}"#.to_owned(),
                FieldKind::I64 => r#"{"kind":"i64"}"#.to_owned(),
                FieldKind::U64 => r#"{"kind":"u64"}"#.to_owned(),
                FieldKind::Isize => r#"{"kind":"isize"}"#.to_owned(),
                FieldKind::Usize => r#"{"kind":"usize"}"#.to_owned(),
                FieldKind::F32 => r#"{"kind":"f32"}"#.to_owned(),
                FieldKind::F64 => r#"{"kind":"f64"}"#.to_owned(),
                FieldKind::Guid => r#"{"kind":"guid"}"#.to_owned(),
                FieldKind::Pointer { cleanup } if *cleanup == Cleanup::None => {
                    r#"{"kind":"pointer"}"#.to_owned()
                }
                FieldKind::Pointer { cleanup } => format!(
                    r#"{{"kind":"pointer","cleanup":"{}"}}"#,
                    cleanup_name(*cleanup)
                ),
                FieldKind::Handle { cleanup } => format!(
                    r#"{{"kind":"handle","cleanup":"{}"}}"#,
                    cleanup_name(*cleanup)
                ),
                FieldKind::Struct { name, layout } => format!(
                    r#"{{"kind":"struct","name":{},"layout":{}}}"#,
                    serde_json::to_string(name.as_deref().unwrap_or("<anonymous>"))
                        .unwrap_or_else(|_| "\"<anonymous>\"".to_owned()),
                    serialize_nested_layout_json(layout)
                ),
                FieldKind::Union { name, layout } => format!(
                    r#"{{"kind":"union","name":{},"layout":{}}}"#,
                    serde_json::to_string(name.as_deref().unwrap_or("<anonymous>"))
                        .unwrap_or_else(|_| "\"<anonymous>\"".to_owned()),
                    serialize_nested_layout_json(layout)
                ),
            };
            format!(
                r#"{{"name":{},"offset":{},"count":{},"type":{}}}"#,
                serde_json::to_string(&field.name).unwrap_or_else(|_| "\"\"".to_owned()),
                field.offset,
                field.count,
                typ
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"size":{},"alignment":{},"fields":[{}]}}"#,
        layout.size, layout.alignment, fields
    )
}

enum StructView {
    Root(Arc<AggregateDescriptor>),
    Nested {
        name: Option<String>,
        layout: Arc<NestedAggregateLayout>,
        field_indices: Arc<HashMap<String, usize>>,
        canonical_descriptor: OnceLock<String>,
    },
}

impl StructView {
    fn nested(name: Option<String>, layout: Arc<NestedAggregateLayout>) -> Self {
        let field_indices = layout
            .fields
            .iter()
            .enumerate()
            .map(|(index, field)| (field.name.clone(), index))
            .collect::<HashMap<_, _>>();
        Self::Nested {
            name,
            layout,
            field_indices: Arc::new(field_indices),
            canonical_descriptor: OnceLock::new(),
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::Root(descriptor) => descriptor.name(),
            Self::Nested { name, .. } => name.as_deref().unwrap_or("<anonymous>"),
        }
    }

    fn opt_name(&self) -> Option<&str> {
        match self {
            Self::Root(descriptor) => Some(descriptor.name()),
            Self::Nested { name, .. } => name.as_deref(),
        }
    }

    fn raw_descriptor(&self) -> &str {
        match self {
            Self::Root(descriptor) => descriptor.raw_descriptor(),
            Self::Nested {
                name,
                layout,
                canonical_descriptor,
                ..
            } => canonical_descriptor.get_or_init(|| {
                let kind = match layout.kind {
                    AggregateKind::Struct => "struct",
                    AggregateKind::Union => "union",
                };
                let arch = serialize_nested_layout_json(layout);
                let escaped_name = serde_json::to_string(name.as_deref().unwrap_or("<anonymous>"))
                    .unwrap_or_else(|_| "\"<anonymous>\"".to_owned());
                format!(
                    r#"{{"name":{escaped_name},"kind":"{kind}","outputFields":[],"x86":{arch},"x64":{arch},"arm64":{arch}}}"#
                )
            }),
        }
    }

    fn kind(&self) -> AggregateKind {
        match self {
            Self::Root(descriptor) => descriptor.kind(),
            Self::Nested { layout, .. } => layout.kind,
        }
    }

    fn size(&self) -> usize {
        match self {
            Self::Root(descriptor) => descriptor.size(),
            Self::Nested { layout, .. } => layout.size,
        }
    }

    fn alignment(&self) -> usize {
        match self {
            Self::Root(descriptor) => descriptor.alignment(),
            Self::Nested { layout, .. } => layout.alignment,
        }
    }

    fn contains_pointers(&self) -> bool {
        match self {
            Self::Root(descriptor) => descriptor.contains_pointers(),
            Self::Nested { layout, .. } => layout.contains_pointers,
        }
    }

    fn contains_union(&self) -> bool {
        match self {
            Self::Root(descriptor) => descriptor.contains_union(),
            Self::Nested { layout, .. } => layout.contains_union,
        }
    }

    fn fields(&self) -> &[FieldDescriptor] {
        match self {
            Self::Root(descriptor) => descriptor.fields(),
            Self::Nested { layout, .. } => &layout.fields,
        }
    }

    fn field_index(&self, name: &str) -> Option<usize> {
        match self {
            Self::Root(descriptor) => descriptor.field_index(name),
            Self::Nested { field_indices, .. } => field_indices.get(name).copied(),
        }
    }

    fn is_subview(&self) -> bool {
        matches!(self, Self::Nested { .. })
    }

    fn root_descriptor(&self) -> Option<&Arc<AggregateDescriptor>> {
        match self {
            Self::Root(descriptor) => Some(descriptor),
            Self::Nested { .. } => None,
        }
    }

    fn matches_descriptor(&self, expected_raw: &str) -> PyResult<Arc<AggregateDescriptor>> {
        match self {
            Self::Root(descriptor) => {
                if descriptor.raw_descriptor() == expected_raw {
                    Ok(Arc::clone(descriptor))
                } else {
                    Err(PyTypeError::new_err("native aggregate type mismatch"))
                }
            }
            Self::Nested { name, layout, .. } => {
                let expected =
                    AggregateDescriptor::cached(expected_raw).map_err(map_win32_error)?;
                if name.as_deref() == Some(expected.name())
                    && layout.kind == expected.kind()
                    && layout.size == expected.size()
                    && layout.alignment == expected.alignment()
                    && layout.contains_pointers == expected.contains_pointers()
                    && layout.contains_union == expected.contains_union()
                    && layout.fields.as_slice() == expected.fields()
                    && expected.pointer_layout().fields().is_empty()
                {
                    Ok(expected)
                } else {
                    Err(PyTypeError::new_err("native aggregate type mismatch"))
                }
            }
        }
    }

    fn matches_nested_layout(
        &self,
        expected_name: Option<&str>,
        expected_layout: &NestedAggregateLayout,
    ) -> bool {
        if let Some(expected_name) = expected_name
            && self.opt_name() != Some(expected_name)
        {
            return false;
        }
        self.kind() == expected_layout.kind
            && self.size() == expected_layout.size
            && self.alignment() == expected_layout.alignment
            && self.contains_pointers() == expected_layout.contains_pointers
            && self.contains_union() == expected_layout.contains_union
            && self.fields() == expected_layout.fields.as_slice()
    }
}

fn resolve_field_index(view: &StructView, field: &Bound<'_, PyAny>) -> PyResult<usize> {
    if let Ok(name) = field.cast::<PyString>() {
        let name_str = name.to_str()?;
        return view.field_index(name_str).ok_or_else(|| {
            PyKeyError::new_err(format!(
                "Native struct `{}` has no field `{name_str}`",
                view.name()
            ))
        });
    }
    let idx = extract_index(field, "field")?.extract::<isize>()?;
    let len = view.fields().len() as isize;
    let normalized = if idx < 0 { idx + len } else { idx };
    if normalized < 0 || normalized >= len {
        return Err(PyIndexError::new_err(format!(
            "Native struct `{}` field index {idx} out of range (len {len})",
            view.name()
        )));
    }
    Ok(normalized as usize)
}

fn read_field_element(
    py: Python<'_>,
    storage: &Arc<NativeAggregateStorage>,
    kind: &FieldKind,
    abs_offset: usize,
    field_name: &str,
) -> PyResult<Py<PyAny>> {
    let backing = &storage.backing;
    let val: Py<PyAny> = match kind {
        FieldKind::I8 => i8::from_le_bytes(backing.read(abs_offset).map_err(map_win32_error)?)
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        FieldKind::U8 => u8::from_le_bytes(backing.read(abs_offset).map_err(map_win32_error)?)
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        FieldKind::I16 => i16::from_le_bytes(backing.read(abs_offset).map_err(map_win32_error)?)
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        FieldKind::U16 => u16::from_le_bytes(backing.read(abs_offset).map_err(map_win32_error)?)
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        FieldKind::I32 => i32::from_le_bytes(backing.read(abs_offset).map_err(map_win32_error)?)
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        FieldKind::U32 => u32::from_le_bytes(backing.read(abs_offset).map_err(map_win32_error)?)
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        FieldKind::I64 => i64::from_le_bytes(backing.read(abs_offset).map_err(map_win32_error)?)
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        FieldKind::U64 => u64::from_le_bytes(backing.read(abs_offset).map_err(map_win32_error)?)
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        FieldKind::Isize => {
            isize::from_le_bytes(backing.read(abs_offset).map_err(map_win32_error)?)
                .into_pyobject(py)?
                .into_any()
                .unbind()
        }
        FieldKind::Usize => {
            usize::from_le_bytes(backing.read(abs_offset).map_err(map_win32_error)?)
                .into_pyobject(py)?
                .into_any()
                .unbind()
        }
        FieldKind::F32 => f32::from_le_bytes(backing.read(abs_offset).map_err(map_win32_error)?)
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        FieldKind::F64 => f64::from_le_bytes(backing.read(abs_offset).map_err(map_win32_error)?)
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        FieldKind::Guid => {
            let raw: [u8; 16] = backing.read(abs_offset).map_err(map_win32_error)?;
            Py::new(py, WinGUID(guid_from_le_bytes(raw)))?.into_any()
        }
        FieldKind::Handle {
            cleanup: Cleanup::None,
        } => usize::from_le_bytes(backing.read(abs_offset).map_err(map_win32_error)?)
            .into_pyobject(py)?
            .into_any()
            .unbind(),
        FieldKind::Handle { .. } => {
            return Err(PyTypeError::new_err(format!(
                "Owned handle field `{field_name}` must be retrieved with take_result_resource()"
            )));
        }
        FieldKind::Pointer { .. } => {
            return Err(PyTypeError::new_err(format!(
                "Pointer field `{field_name}` cannot be read as a raw address through safe get_field()"
            )));
        }
        FieldKind::Struct { name, layout } | FieldKind::Union { name, layout } => {
            if layout.contains_pointers {
                return Err(PyTypeError::new_err(format!(
                    "Nested aggregate field `{field_name}` contains pointers and cannot be exposed as a POD sub-view"
                )));
            }
            let sub = DynWin32NativeStruct::subview(
                Arc::clone(storage),
                name.clone(),
                Arc::clone(layout),
                abs_offset,
            )?;
            Py::new(py, sub)?.into_any()
        }
    };
    Ok(val)
}

fn guid_from_le_bytes(raw: [u8; 16]) -> GUID {
    let data1 = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let data2 = u16::from_le_bytes([raw[4], raw[5]]);
    let data3 = u16::from_le_bytes([raw[6], raw[7]]);
    let mut data4 = [0u8; 8];
    data4.copy_from_slice(&raw[8..16]);
    GUID::from_values(data1, data2, data3, data4)
}

fn guid_to_le_bytes(guid: GUID) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&guid.data1.to_le_bytes());
    out[4..6].copy_from_slice(&guid.data2.to_le_bytes());
    out[6..8].copy_from_slice(&guid.data3.to_le_bytes());
    out[8..16].copy_from_slice(&guid.data4);
    out
}

fn stage_field_element(
    kind: &FieldKind,
    value: &Bound<'_, PyAny>,
    field_name: &str,
) -> PyResult<Vec<u8>> {
    Ok(match kind {
        FieldKind::I8 => parse_i8(value, field_name)?.to_le_bytes().to_vec(),
        FieldKind::U8 => parse_u8(value, field_name)?.to_le_bytes().to_vec(),
        FieldKind::I16 => parse_i16(value, field_name)?.to_le_bytes().to_vec(),
        FieldKind::U16 => parse_u16(value, field_name)?.to_le_bytes().to_vec(),
        FieldKind::I32 => parse_i32(value, field_name)?.to_le_bytes().to_vec(),
        FieldKind::U32 => parse_u32(value, field_name)?.to_le_bytes().to_vec(),
        FieldKind::I64 => parse_i64(value, field_name)?.to_le_bytes().to_vec(),
        FieldKind::U64 => parse_u64(value, field_name)?.to_le_bytes().to_vec(),
        FieldKind::Isize => parse_isize(value, field_name)?.to_le_bytes().to_vec(),
        FieldKind::Usize => parse_usize(value, field_name)?.to_le_bytes().to_vec(),
        FieldKind::F32 => parse_f32_strict(value, field_name)?.to_le_bytes().to_vec(),
        FieldKind::F64 => parse_f64_strict(value, field_name)?.to_le_bytes().to_vec(),
        FieldKind::Guid => guid_to_le_bytes(parse_guid(value, field_name)?).to_vec(),
        FieldKind::Handle {
            cleanup: Cleanup::None,
        } => {
            if let Ok(res) = value.cast::<DynWin32Resource>() {
                if res.get().inner.is_closed() {
                    return Err(PyValueError::new_err(format!(
                        "{field_name}: cannot write a closed DynWin32Resource into a handle field"
                    )));
                }
                res.get().inner.raw().to_le_bytes().to_vec()
            } else {
                parse_win32_handle_int(value, field_name)?
                    .to_le_bytes()
                    .to_vec()
            }
        }
        FieldKind::Handle { .. } => {
            return Err(PyTypeError::new_err(format!(
                "Owned handle field `{field_name}` cannot be overwritten via set_field()"
            )));
        }
        FieldKind::Pointer { .. } => {
            return Err(PyTypeError::new_err(format!(
                "Pointer field `{field_name}` must be set via set_pointer_field()"
            )));
        }
        FieldKind::Struct { name, layout } | FieldKind::Union { name, layout } => {
            if layout.contains_pointers {
                return Err(PyTypeError::new_err(format!(
                    "Nested aggregate field `{field_name}` contains pointers and cannot be written via safe POD set_field()"
                )));
            }
            let src = value.cast::<DynWin32NativeStruct>().map_err(|_| {
                PyTypeError::new_err(format!(
                    "Nested aggregate field `{field_name}` expects a DynWin32NativeStruct, not {}",
                    value
                        .get_type()
                        .name()
                        .map(|n| n.to_string())
                        .unwrap_or_else(|_| "<unknown>".to_owned())
                ))
            })?;
            let src_ref = src.get();
            if !src_ref.view.matches_nested_layout(name.as_deref(), layout) {
                return Err(PyTypeError::new_err(format!(
                    "Nested aggregate layout mismatch for `{field_name}`: expected `{}`, received `{}`",
                    name.as_deref().unwrap_or("<anonymous>"),
                    src_ref.view.name()
                )));
            }
            src_ref.snapshot_bytes_guarded()?
        }
    })
}

fn field_value_to_py(py: Python<'_>, value: FieldValue) -> PyResult<Py<PyAny>> {
    Ok(match value {
        FieldValue::I8(v) => v.into_pyobject(py)?.into_any().unbind(),
        FieldValue::U8(v) => v.into_pyobject(py)?.into_any().unbind(),
        FieldValue::I16(v) => v.into_pyobject(py)?.into_any().unbind(),
        FieldValue::U16(v) => v.into_pyobject(py)?.into_any().unbind(),
        FieldValue::I32(v) => v.into_pyobject(py)?.into_any().unbind(),
        FieldValue::U32(v) => v.into_pyobject(py)?.into_any().unbind(),
        FieldValue::I64(v) => v.into_pyobject(py)?.into_any().unbind(),
        FieldValue::U64(v) => v.into_pyobject(py)?.into_any().unbind(),
        FieldValue::Isize(v) => v.into_pyobject(py)?.into_any().unbind(),
        FieldValue::Usize(v) => v.into_pyobject(py)?.into_any().unbind(),
        FieldValue::F32(v) => v.into_pyobject(py)?.into_any().unbind(),
        FieldValue::F64(v) => v.into_pyobject(py)?.into_any().unbind(),
        FieldValue::Guid(raw) => Py::new(py, WinGUID(guid_from_le_bytes(raw)))?.into_any(),
    })
}

/// Caller-owned native Win32 struct or union storage validated against an
/// immutable [`AggregateDescriptor`] with O(1) indexed and cached named field
/// codecs, live nested POD sub-views, inline UTF-16/ANSI helpers, struct
/// builder primitives, and read-only PEP 3118 buffer export.
#[pyclass(frozen, module = "dynwinrt.win32")]
pub(crate) struct DynWin32NativeStruct {
    view: StructView,
    storage: ManuallyDrop<Arc<NativeAggregateStorage>>,
    base_offset: usize,
}

impl Drop for DynWin32NativeStruct {
    fn drop(&mut self) {
        let storage = unsafe { ManuallyDrop::take(&mut self.storage) };
        drop_detached_if_attached(NativeSend(storage));
    }
}

impl DynWin32NativeStruct {
    fn from_root(
        descriptor: Arc<AggregateDescriptor>,
        storage: Arc<NativeAggregateStorage>,
    ) -> Self {
        Self {
            view: StructView::Root(descriptor),
            storage: ManuallyDrop::new(storage),
            base_offset: 0,
        }
    }

    fn subview(
        storage: Arc<NativeAggregateStorage>,
        name: Option<String>,
        layout: Arc<NestedAggregateLayout>,
        base_offset: usize,
    ) -> PyResult<Self> {
        let end = base_offset
            .checked_add(layout.size)
            .ok_or_else(|| PyOverflowError::new_err("native aggregate sub-view offset overflow"))?;
        if end > storage.byte_length {
            return Err(PyValueError::new_err(
                "native aggregate sub-view exceeds backing storage",
            ));
        }
        Ok(Self {
            view: StructView::nested(name, layout),
            storage: ManuallyDrop::new(storage),
            base_offset,
        })
    }

    fn storage_arc(&self) -> &Arc<NativeAggregateStorage> {
        &self.storage
    }

    fn require_root(&self, action: &str) -> PyResult<&Arc<AggregateDescriptor>> {
        self.view.root_descriptor().ok_or_else(|| {
            PyTypeError::new_err(format!(
                "{action}() is only supported on root DynWin32NativeStruct instances, not nested sub-views"
            ))
        })
    }

    fn ensure_no_untaken_result(&self, meta: &FieldDescriptor) -> PyResult<()> {
        if let Some(result_index) = meta.result_field_index
            && matches!(
                self.storage.backing.field_value(result_index),
                Ok(dynwinrt::win32::Value::Resource(_))
            )
        {
            return Err(PyRuntimeError::new_err(format!(
                "Cannot overwrite native output field `{}` while its owned result has not been taken or prepared",
                meta.name
            )));
        }
        Ok(())
    }

    fn field_at_checked(&self, field: &Bound<'_, PyAny>) -> PyResult<(usize, &FieldDescriptor)> {
        let index = resolve_field_index(&self.view, field)?;
        let meta =
            self.view.fields().get(index).ok_or_else(|| {
                PyIndexError::new_err("native aggregate field index out of range")
            })?;
        Ok((index, meta))
    }

    fn abs_field_offset(&self, field_offset: usize, byte_len: usize) -> PyResult<usize> {
        let local_end = field_offset
            .checked_add(byte_len)
            .ok_or_else(|| PyOverflowError::new_err("native struct field offset overflow"))?;
        if local_end > self.view.size() {
            return Err(PyValueError::new_err(
                "native struct field exceeds aggregate storage",
            ));
        }
        let abs_offset = self
            .base_offset
            .checked_add(field_offset)
            .ok_or_else(|| PyOverflowError::new_err("native struct field offset overflow"))?;
        let abs_end = abs_offset
            .checked_add(byte_len)
            .ok_or_else(|| PyOverflowError::new_err("native struct field end overflow"))?;
        if abs_end > self.storage.byte_length {
            return Err(PyValueError::new_err(
                "native struct field exceeds backing storage",
            ));
        }
        Ok(abs_offset)
    }

    fn read_raw_bytes_unlocked(&self, abs_offset: usize, byte_len: usize) -> PyResult<Vec<u8>> {
        let abs_end = abs_offset
            .checked_add(byte_len)
            .ok_or_else(|| PyOverflowError::new_err("native struct byte range overflow"))?;
        if abs_end > self.storage.byte_length {
            return Err(PyValueError::new_err(
                "native struct read exceeds backing storage",
            ));
        }
        let lease = self.storage.backing.lease();
        let mut out = Vec::new();
        out.try_reserve_exact(byte_len)
            .map_err(|_| PyMemoryError::new_err("Unable to allocate native struct bytes"))?;
        let slice = unsafe {
            std::slice::from_raw_parts(lease.as_ptr().cast::<u8>().add(abs_offset), byte_len)
        };
        out.extend_from_slice(slice);
        Ok(out)
    }

    fn snapshot_bytes_guarded(&self) -> PyResult<Vec<u8>> {
        if self.storage.contains_pointers || self.view.contains_pointers() {
            return Err(PyValueError::new_err(
                "raw bytes are unavailable for pointer-bearing native aggregates",
            ));
        }
        let _guard = self
            .storage_arc()
            .acquire_shared_guard(self.view.name(), "read")?;
        self.read_raw_bytes_unlocked(self.base_offset, self.view.size())
    }
}

#[pymethods]
impl DynWin32NativeStruct {
    #[new]
    #[pyo3(signature = (descriptor, data = None))]
    fn py_new(
        py: Python<'_>,
        descriptor: &Bound<'_, PyAny>,
        data: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let raw_descriptor = descriptor_to_json_str(descriptor)?;
        let parsed = AggregateDescriptor::cached(&raw_descriptor).map_err(map_win32_error)?;
        let snapshot = data
            .map(|buf| {
                snapshot_readonly_buffer(
                    py,
                    buf,
                    "DynWin32NativeStruct data",
                    dynwinrt::win32::MAX_NATIVE_AGGREGATE_SIZE,
                )
            })
            .transpose()?;
        let storage = NativeAggregateStorage::from_descriptor(
            &parsed,
            snapshot.as_ref().map(AlignedSnapshot::as_bytes),
        )?;
        Ok(Self::from_root(parsed, storage))
    }

    #[getter]
    fn name(&self) -> &str {
        self.view.name()
    }

    #[getter]
    fn descriptor(&self) -> &str {
        self.view.raw_descriptor()
    }

    #[getter]
    fn byte_size(&self) -> usize {
        self.view.size()
    }

    #[getter]
    fn alignment(&self) -> usize {
        self.view.alignment()
    }

    #[getter]
    fn contains_pointers(&self) -> bool {
        self.view.contains_pointers()
    }

    #[getter]
    fn active_buffer_exports(&self) -> usize {
        self.storage.active_buffer_exports()
    }

    #[getter]
    fn field_names<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.view.fields().iter().map(|f| f.name.as_str()))
    }

    fn field_index(&self, name: &str) -> PyResult<usize> {
        self.view.field_index(name).ok_or_else(|| {
            PyKeyError::new_err(format!(
                "Native struct `{}` has no field `{name}`",
                self.view.name()
            ))
        })
    }

    fn get_field(&self, py: Python<'_>, field: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let (index, meta) = self.field_at_checked(field)?;
        if let Some(result_index) = meta.result_field_index {
            if meta.kind == FieldKind::U32 && meta.count == 1 {
                let _guard = self
                    .storage_arc()
                    .acquire_shared_guard(self.view.name(), "read")?;
                return match self
                    .storage
                    .backing
                    .field_value(result_index)
                    .map_err(map_win32_error)?
                {
                    dynwinrt::win32::Value::U32(value) => {
                        Ok(value.into_pyobject(py)?.into_any().unbind())
                    }
                    _ => Err(PyTypeError::new_err(
                        "Native aggregate result field is not u32",
                    )),
                };
            }
            return Err(PyTypeError::new_err(format!(
                "Native output field `{}` cannot be read via generic get_field()",
                meta.name
            )));
        }
        let total_bytes = meta
            .element_size
            .checked_mul(meta.count)
            .ok_or_else(|| PyOverflowError::new_err("native field size overflow"))?;
        let abs_offset = self.abs_field_offset(meta.offset, total_bytes)?;
        let _guard = self
            .storage_arc()
            .acquire_shared_guard(self.view.name(), "read")?;
        if meta.count == 1 {
            if let Some(root) = self.view.root_descriptor()
                && matches!(
                    meta.kind,
                    FieldKind::I8
                        | FieldKind::U8
                        | FieldKind::I16
                        | FieldKind::U16
                        | FieldKind::I32
                        | FieldKind::U32
                        | FieldKind::I64
                        | FieldKind::U64
                        | FieldKind::Isize
                        | FieldKind::Usize
                        | FieldKind::F32
                        | FieldKind::F64
                        | FieldKind::Guid
                )
            {
                let value = root
                    .read_scalar_at(&self.storage.backing, index)
                    .map_err(map_win32_error)?;
                return field_value_to_py(py, value);
            }
            return read_field_element(py, self.storage_arc(), &meta.kind, abs_offset, &meta.name);
        }
        let mut items = Vec::with_capacity(meta.count);
        for i in 0..meta.count {
            let elem_offset = abs_offset
                .checked_add(i * meta.element_size)
                .ok_or_else(|| PyOverflowError::new_err("native field offset overflow"))?;
            items.push(read_field_element(
                py,
                self.storage_arc(),
                &meta.kind,
                elem_offset,
                &meta.name,
            )?);
        }
        Ok(PyTuple::new(py, items)?.into_any().unbind())
    }

    fn get_nested_view(&self, field: &Bound<'_, PyAny>) -> PyResult<DynWin32NativeStruct> {
        let (_index, meta) = self.field_at_checked(field)?;
        if meta.count != 1 {
            return Err(PyTypeError::new_err(format!(
                "get_nested_view() requires a single nested struct/union field, got `{}`[{}]",
                meta.name, meta.count
            )));
        }
        let (nested_name, nested_layout) = match &meta.kind {
            FieldKind::Struct { name, layout } | FieldKind::Union { name, layout } => {
                (name.clone(), Arc::clone(layout))
            }
            _ => {
                return Err(PyTypeError::new_err(format!(
                    "get_nested_view() requires a nested struct/union field, got `{}`",
                    meta.name
                )));
            }
        };
        if nested_layout.contains_pointers {
            return Err(PyTypeError::new_err(format!(
                "Nested native aggregate `{}` contains pointers and cannot be exposed as a POD sub-view",
                meta.name
            )));
        }
        let abs_offset = self.abs_field_offset(meta.offset, nested_layout.size)?;
        Self::subview(
            Arc::clone(self.storage_arc()),
            nested_name,
            nested_layout,
            abs_offset,
        )
    }

    fn set_field(
        &self,
        py: Python<'_>,
        field: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let (_index, meta) = self.field_at_checked(field)?;
        if meta.result_field_index.is_some() {
            return Err(PyTypeError::new_err(format!(
                "Native output field `{}` cannot be overwritten via safe POD set_field()",
                meta.name
            )));
        }
        let total_bytes = meta
            .element_size
            .checked_mul(meta.count)
            .ok_or_else(|| PyOverflowError::new_err("native field size overflow"))?;
        let abs_offset = self.abs_field_offset(meta.offset, total_bytes)?;
        // Stage and validate all Python conversions outside storage locks so
        // self-copies (outer.set_field("inner", outer.get_nested_view("inner")))
        // never deadlock.
        let staged = if meta.count == 1 {
            stage_field_element(&meta.kind, value, &meta.name)?
        } else if meta.kind == FieldKind::U8
            && (value.is_exact_instance_of::<PyBytes>()
                || value.is_exact_instance_of::<PyByteArray>()
                || value.is_exact_instance_of::<PyMemoryView>())
        {
            let snap = snapshot_readonly_buffer(py, value, &meta.name, MAX_BUFFER_BYTES)?;
            if snap.len() != meta.count {
                return Err(PyValueError::new_err(format!(
                    "Array field `{}` expects {} elements, got {}",
                    meta.name,
                    meta.count,
                    snap.len()
                )));
            }
            snap.as_bytes().to_vec()
        } else {
            if value.is_instance_of::<PyString>() {
                return Err(PyTypeError::new_err(format!(
                    "Array field `{}` requires a sequence of {} elements (use write_utf16_field/write_ansi_field for strings)",
                    meta.name, meta.count
                )));
            }
            let seq = value.cast::<PySequence>().map_err(|_| {
                PyTypeError::new_err(format!(
                    "Array field `{}` requires a sequence of {} elements",
                    meta.name, meta.count
                ))
            })?;
            let len = seq.len()?;
            if len != meta.count {
                return Err(PyValueError::new_err(format!(
                    "Array field `{}` expects {} elements, got {len}",
                    meta.name, meta.count
                )));
            }
            let mut bytes = Vec::with_capacity(total_bytes);
            for i in 0..meta.count {
                let item = seq.get_item(i)?;
                bytes.extend_from_slice(&stage_field_element(&meta.kind, &item, &meta.name)?);
            }
            bytes
        };
        let _guard = self
            .storage_arc()
            .acquire_exclusive_guard(self.view.name(), "mutate")?;
        self.storage
            .backing
            .write(abs_offset, &staged)
            .map_err(map_win32_error)
    }

    fn set_bool32_field(&self, field: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let root = self.require_root("set_bool32_field")?;
        let (index, meta) = self.field_at_checked(field)?;
        if meta.result_field_index.is_some() {
            return Err(PyTypeError::new_err(format!(
                "Native output field `{}` cannot be overwritten",
                meta.name
            )));
        }
        let flag = parse_bool_strict(value, &meta.name)?;
        let _guard = self
            .storage_arc()
            .acquire_exclusive_guard(self.view.name(), "mutate")?;
        root.write_bool32_at(&self.storage.backing, index, flag)
            .map_err(map_win32_error)
    }

    fn set_pointer_field(
        &self,
        field: &Bound<'_, PyAny>,
        pointer: Option<&DynWin32Value>,
    ) -> PyResult<()> {
        let root = self.require_root("set_pointer_field")?;
        let (index, meta) = self.field_at_checked(field)?;
        let _ = root.pointer_field_at(index).map_err(map_win32_error)?;
        let offset = meta.offset;
        let (bits, retained): (usize, Option<Arc<Win32OwnedBytes>>) = match pointer {
            None => (0, None),
            Some(val) => {
                val.ensure_live()?;
                let owner_guard = val.owner.lock().unwrap_or_else(|error| error.into_inner());
                match (&*val.value, owner_guard.as_ref()) {
                    (dynwinrt::win32::Value::Null, _) => (0, None),
                    (dynwinrt::win32::Value::Pointer(ptr), _) if ptr.is_null() => (0, None),
                    (
                        dynwinrt::win32::Value::Pointer(ptr),
                        Some(Win32ValueOwner::OwnedBytes(owned)),
                    ) => (*ptr as usize, Some(Arc::clone(owned))),
                    (dynwinrt::win32::Value::Pointer(_), _) => {
                        return Err(PyValueError::new_err(
                            "native struct pointer fields require retained read-only buffer or string storage (or None)",
                        ));
                    }
                    _ => {
                        return Err(PyTypeError::new_err(
                            "native struct pointer field value is not a data pointer",
                        ));
                    }
                }
            }
        };
        let _guard = self
            .storage_arc()
            .acquire_exclusive_guard(self.view.name(), "mutate")?;
        self.ensure_no_untaken_result(meta)?;
        let mut owners = self
            .storage
            .owners
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        root.write_pointer_bits_at(&self.storage.backing, index, bits)
            .map_err(map_win32_error)?;
        let written_epoch = self.storage.backing.current_clear_epoch();
        owners.remove(&offset);
        if let Some(retained) = retained {
            owners.insert(offset, (written_epoch, retained));
        }
        Ok(())
    }

    #[pyo3(signature = (field, value, cleanup = None, nullable = false))]
    fn set_handle_field(
        &self,
        field: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
        cleanup: Option<&str>,
        nullable: bool,
    ) -> PyResult<()> {
        let root = self.require_root("set_handle_field")?;
        let (_index, meta) = self.field_at_checked(field)?;
        let expected_cleanup = match cleanup {
            Some(name) => descriptor::parse_cleanup(name).map_err(map_win32_error)?,
            None => Cleanup::None,
        };
        let (bits, owner): (usize, Option<Arc<OwnedResource>>) = if value.is_none() {
            if !nullable {
                return Err(PyValueError::new_err(format!(
                    "set_handle_field(`{}`): None requires an explicitly nullable handle field",
                    meta.name
                )));
            }
            (0, None)
        } else if let Ok(res) = value.cast::<DynWin32Resource>() {
            let inner = res.get().inner();
            if expected_cleanup != Cleanup::None && inner.cleanup() != expected_cleanup {
                return Err(PyValueError::new_err(
                    "Managed Win32 resource cleanup does not match native struct handle field",
                ));
            }
            let Some(live) = inner.raw_value() else {
                return Err(PyValueError::new_err(
                    "Cannot store a closed flat Win32 resource in a native struct handle field",
                ));
            };
            (live, Some(Arc::clone(inner)))
        } else {
            (parse_win32_handle_int(value, &meta.name)?, None)
        };
        let displaced = {
            let _guard = self
                .storage_arc()
                .acquire_exclusive_guard(self.view.name(), "mutate")?;
            self.ensure_no_untaken_result(meta)?;
            root.write_borrowed_handle(&self.storage.backing, &meta.name, bits, owner)
                .map_err(map_win32_error)?
        };
        // Drop any displaced resource strictly outside aggregate locks and detached.
        if let Some(prev) = displaced {
            drop_detached_if_attached(NativeSend(prev));
        }
        Ok(())
    }

    #[pyo3(signature = (pointer_field, length_field, data, nullable = false))]
    fn set_counted_buffer_field(
        &self,
        pointer_field: &Bound<'_, PyAny>,
        length_field: &Bound<'_, PyAny>,
        data: &Bound<'_, PyAny>,
        nullable: bool,
    ) -> PyResult<()> {
        let root = self.require_root("set_counted_buffer_field")?;
        let (_ptr_idx, ptr_meta) = self.field_at_checked(pointer_field)?;
        let (_len_idx, len_meta) = self.field_at_checked(length_field)?;
        if data.is_instance_of::<PyInt>() {
            return Err(PyTypeError::new_err(
                "arbitrary numeric addresses require dynwinrt.win32.unsafe",
            ));
        }
        let (bits, length_u32, retained): (usize, u32, Option<Arc<Win32OwnedBytes>>) = if data
            .is_none()
        {
            if !nullable {
                return Err(PyValueError::new_err(format!(
                    "set_counted_buffer_field(`{}`): None requires an explicitly nullable buffer field",
                    ptr_meta.name
                )));
            }
            (0, 0, None)
        } else {
            let snapshot = snapshot_immutable_bytes_buffer(
                data,
                "set_counted_buffer_field()",
                MAX_BUFFER_BYTES,
            )?;
            let length_u32 = u32::try_from(snapshot.len()).map_err(|_| {
                PyOverflowError::new_err("native struct counted buffer length exceeds u32::MAX")
            })?;
            let owned = Arc::new(Win32OwnedBytes::Snapshot(snapshot));
            let ptr_bits = owned.as_ptr() as usize;
            (ptr_bits, length_u32, Some(owned))
        };
        let _guard = self
            .storage_arc()
            .acquire_exclusive_guard(self.view.name(), "mutate")?;
        self.ensure_no_untaken_result(ptr_meta)?;
        self.ensure_no_untaken_result(len_meta)?;
        let mut owners = self
            .storage
            .owners
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (_, offset) = root
            .write_counted_buffer_bits(
                &self.storage.backing,
                &ptr_meta.name,
                &len_meta.name,
                bits,
                length_u32,
            )
            .map_err(map_win32_error)?;
        let written_epoch = self.storage.backing.current_clear_epoch();
        owners.remove(&offset);
        if let Some(retained) = retained {
            owners.insert(offset, (written_epoch, retained));
        }
        Ok(())
    }

    fn get_result_u32(&self, field: &Bound<'_, PyAny>) -> PyResult<u32> {
        let root = self.require_root("get_result_u32")?;
        let (index, _) = self.field_at_checked(field)?;
        let _guard = self
            .storage_arc()
            .acquire_shared_guard(self.view.name(), "read")?;
        root.read_result_u32_at(&self.storage.backing, index)
            .map_err(map_win32_error)
    }

    fn take_result_resource(
        &self,
        field: &Bound<'_, PyAny>,
        cleanup: &str,
    ) -> PyResult<Option<DynWin32Resource>> {
        let root = self.require_root("take_result_resource")?;
        let (index, meta) = self.field_at_checked(field)?;
        let parsed_cleanup = descriptor::parse_cleanup(cleanup).map_err(|_| {
            PyValueError::new_err(format!(
                "native field `{}` does not have cleanup `{cleanup}`",
                meta.name
            ))
        })?;
        let _guard = self
            .storage_arc()
            .acquire_exclusive_guard(self.view.name(), "take resource from")?;
        root.take_result_resource_at(&self.storage.backing, index, parsed_cleanup, cleanup)
            .map(|res| res.map(DynWin32Resource::from_arc))
            .map_err(map_win32_error)
    }

    fn take_result_bytes<'py>(
        &self,
        py: Python<'py>,
        pointer_field: &Bound<'_, PyAny>,
        length_field: &Bound<'_, PyAny>,
        cleanup: &str,
    ) -> PyResult<Option<Bound<'py, PyBytes>>> {
        let root = Arc::clone(self.require_root("take_result_bytes")?);
        let (_ptr_idx, ptr_meta) = self.field_at_checked(pointer_field)?;
        let (_len_idx, len_meta) = self.field_at_checked(length_field)?;
        let ptr_name = ptr_meta.name.clone();
        let len_name = len_meta.name.clone();
        let cleanup_owned = cleanup.to_owned();
        let _guard = self
            .storage_arc()
            .acquire_exclusive_guard(self.view.name(), "take bytes from")?;
        let backing = Arc::clone(&self.storage.backing);
        let bytes = py
            .detach(move || {
                root.take_result_owned_bytes(&backing, &ptr_name, &len_name, &cleanup_owned)
            })
            .map_err(map_win32_error)?;
        self.storage.prune_cleared_owners();
        Ok(bytes.map(|buf| PyBytes::new(py, &buf)))
    }

    fn prepare_call(&self, py: Python<'_>) -> PyResult<()> {
        let _ = self.require_root("prepare_call")?;
        let _guard = self
            .storage_arc()
            .acquire_exclusive_guard(self.view.name(), "prepare")?;
        let backing = Arc::clone(&self.storage.backing);
        let result = py
            .detach(move || backing.prepare())
            .map_err(map_win32_error);
        self.storage.prune_cleared_owners();
        result
    }

    fn read_utf16_field(&self, field: &Bound<'_, PyAny>) -> PyResult<String> {
        let (_index, meta) = self.field_at_checked(field)?;
        if meta.kind != FieldKind::U16 || meta.count == 0 {
            return Err(PyTypeError::new_err(format!(
                "read_utf16_field() requires a u16 field, got `{}`",
                meta.name
            )));
        }
        let byte_len = meta
            .count
            .checked_mul(2)
            .ok_or_else(|| PyOverflowError::new_err("UTF-16 field size overflow"))?;
        let abs_offset = self.abs_field_offset(meta.offset, byte_len)?;
        let _guard = self
            .storage_arc()
            .acquire_shared_guard(self.view.name(), "read")?;
        let raw = self.read_raw_bytes_unlocked(abs_offset, byte_len)?;
        let mut units = Vec::with_capacity(meta.count);
        for chunk in raw.chunks_exact(2) {
            let code_unit = u16::from_le_bytes([chunk[0], chunk[1]]);
            if code_unit == 0 {
                break;
            }
            units.push(code_unit);
        }
        String::from_utf16(&units).map_err(|_| {
            PyValueError::new_err(format!(
                "Field `{}` contains ill-formed UTF-16 data",
                meta.name
            ))
        })
    }

    fn write_utf16_field(&self, field: &Bound<'_, PyAny>, text: &str) -> PyResult<()> {
        let (_index, meta) = self.field_at_checked(field)?;
        if meta.result_field_index.is_some() {
            return Err(PyTypeError::new_err(format!(
                "Native output field `{}` cannot be overwritten",
                meta.name
            )));
        }
        if meta.kind != FieldKind::U16 || meta.count == 0 {
            return Err(PyTypeError::new_err(format!(
                "write_utf16_field() requires a u16 field, got `{}`",
                meta.name
            )));
        }
        if text.contains('\0') {
            return Err(PyValueError::new_err(format!(
                "write_utf16_field(`{}`): string must not contain embedded NUL characters",
                meta.name
            )));
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        if units.len() >= meta.count {
            return Err(PyValueError::new_err(format!(
                "write_utf16_field(`{}`): {} UTF-16 code units exceed capacity {} (1 unit reserved for NUL terminator)",
                meta.name,
                units.len(),
                meta.count - 1
            )));
        }
        let byte_len = meta
            .count
            .checked_mul(2)
            .ok_or_else(|| PyOverflowError::new_err("UTF-16 field size overflow"))?;
        let abs_offset = self.abs_field_offset(meta.offset, byte_len)?;
        let mut bytes = vec![0u8; byte_len];
        for (i, unit) in units.into_iter().enumerate() {
            bytes[i * 2..i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
        }
        let _guard = self
            .storage_arc()
            .acquire_exclusive_guard(self.view.name(), "mutate")?;
        self.storage
            .backing
            .write(abs_offset, &bytes)
            .map_err(map_win32_error)
    }

    fn read_ansi_field(&self, field: &Bound<'_, PyAny>) -> PyResult<String> {
        let (_index, meta) = self.field_at_checked(field)?;
        if !matches!(meta.kind, FieldKind::U8 | FieldKind::I8) || meta.count == 0 {
            return Err(PyTypeError::new_err(format!(
                "read_ansi_field() requires a u8/i8 field, got `{}`",
                meta.name
            )));
        }
        let abs_offset = self.abs_field_offset(meta.offset, meta.count)?;
        let _guard = self
            .storage_arc()
            .acquire_shared_guard(self.view.name(), "read")?;
        let bytes = self.read_raw_bytes_unlocked(abs_offset, meta.count)?;
        let end = bytes
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(bytes.len());
        std::str::from_utf8(&bytes[..end])
            .map(str::to_owned)
            .map_err(|_| {
                PyValueError::new_err(format!(
                    "Field `{}` does not contain valid UTF-8/ASCII data",
                    meta.name
                ))
            })
    }

    fn write_ansi_field(&self, field: &Bound<'_, PyAny>, text: &str) -> PyResult<()> {
        let (_index, meta) = self.field_at_checked(field)?;
        if meta.result_field_index.is_some() {
            return Err(PyTypeError::new_err(format!(
                "Native output field `{}` cannot be overwritten",
                meta.name
            )));
        }
        if !matches!(meta.kind, FieldKind::U8 | FieldKind::I8) || meta.count == 0 {
            return Err(PyTypeError::new_err(format!(
                "write_ansi_field() requires a u8/i8 field, got `{}`",
                meta.name
            )));
        }
        if text.contains('\0') {
            return Err(PyValueError::new_err(format!(
                "write_ansi_field(`{}`): string must not contain embedded NUL characters",
                meta.name
            )));
        }
        if !text.is_ascii() {
            return Err(PyValueError::new_err(format!(
                "write_ansi_field(`{}`): accepts ASCII text only",
                meta.name
            )));
        }
        if text.len() >= meta.count {
            return Err(PyValueError::new_err(format!(
                "write_ansi_field(`{}`): {} bytes exceed capacity {} (1 byte reserved for NUL terminator)",
                meta.name,
                text.len(),
                meta.count - 1
            )));
        }
        let abs_offset = self.abs_field_offset(meta.offset, meta.count)?;
        let mut bytes = vec![0u8; meta.count];
        bytes[..text.len()].copy_from_slice(text.as_bytes());
        let _guard = self
            .storage_arc()
            .acquire_exclusive_guard(self.view.name(), "mutate")?;
        self.storage
            .backing
            .write(abs_offset, &bytes)
            .map_err(map_win32_error)
    }

    fn to_bytes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let bytes = self.snapshot_bytes_guarded()?;
        Ok(PyBytes::new(py, &bytes))
    }

    fn clone(&self) -> PyResult<Self> {
        if self.storage.contains_pointers
            || self.view.contains_pointers()
            || !self.storage.backing.layout().fields().is_empty()
        {
            return Err(PyValueError::new_err(
                "pointer-bearing or owned-output native aggregates cannot be cloned",
            ));
        }
        let bytes = self.snapshot_bytes_guarded()?;
        match &self.view {
            StructView::Root(descriptor) => {
                let storage = NativeAggregateStorage::from_descriptor(descriptor, Some(&bytes))?;
                Ok(Self::from_root(Arc::clone(descriptor), storage))
            }
            StructView::Nested {
                name,
                layout,
                field_indices,
                ..
            } => {
                let storage = NativeAggregateStorage::from_nested(name.as_deref(), layout, &bytes)?;
                Ok(Self {
                    view: StructView::Nested {
                        name: name.clone(),
                        layout: Arc::clone(layout),
                        field_indices: Arc::clone(field_indices),
                        canonical_descriptor: OnceLock::new(),
                    },
                    storage: ManuallyDrop::new(storage),
                    base_offset: 0,
                })
            }
        }
    }

    fn __getitem__(&self, py: Python<'_>, field: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.get_field(py, field)
    }

    fn __setitem__(
        &self,
        py: Python<'_>,
        field: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.set_field(py, field, value)
    }

    fn __len__(&self) -> usize {
        self.view.size()
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __exit__(
        &self,
        py: Python<'_>,
        _exc_type: &Bound<'_, PyAny>,
        exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let Some(root) = self.view.root_descriptor() else {
            return Ok(false);
        };
        if root.pointer_layout().fields().is_empty() {
            return Ok(false);
        }
        match self.prepare_call(py) {
            Ok(()) => Ok(false),
            Err(cleanup_error) if !exc_value.is_none() => {
                if let Ok(module) = py.import("dynwinrt.dynwinrt")
                    && let Ok(append) = module.getattr("_dynwinrt_append_exception_cause")
                {
                    let _ = append.call1((exc_value, cleanup_error.value(py)));
                }
                Ok(false)
            }
            Err(cleanup_error) => Err(cleanup_error),
        }
    }

    unsafe fn __getbuffer__(
        slf: Bound<'_, Self>,
        view: *mut ffi::Py_buffer,
        flags: c_int,
    ) -> PyResult<()> {
        if view.is_null() {
            return Err(PyBufferError::new_err("null Py_buffer pointer"));
        }
        unsafe {
            (*view).obj = ptr::null_mut();
            (*view).internal = ptr::null_mut();
        }
        if (flags & ffi::PyBUF_WRITABLE) != 0 {
            return Err(PyBufferError::new_err(
                "DynWin32NativeStruct buffer is read-only; writable views are not supported",
            ));
        }

        let this = slf.get();
        let (buf_ptr, total_bytes) = this
            .storage_arc()
            .reserve_buffer_export(&this.view, this.base_offset)?;
        let mut reserve = ExportReserveGuard(Some(Arc::clone(this.storage_arc())));

        let byte_len = ffi::Py_ssize_t::try_from(total_bytes)
            .map_err(|_| PyBufferError::new_err("DynWin32NativeStruct size exceeds Py_ssize_t"))?;
        let format = CString::new("B").expect("valid format");
        let storage = reserve.0.take().expect("buffer export reserved");
        let exported = Box::new(ExportedWin32StructBuffer {
            storage,
            format,
            shape: byte_len,
            stride: 1,
        });
        let raw = Box::into_raw(exported);

        let shape_ptr = if (flags & ffi::PyBUF_ND) == ffi::PyBUF_ND {
            unsafe { ptr::addr_of_mut!((*raw).shape) }
        } else {
            ptr::null_mut()
        };
        let strides_ptr = if (flags & ffi::PyBUF_STRIDES) == ffi::PyBUF_STRIDES {
            unsafe { ptr::addr_of_mut!((*raw).stride) }
        } else {
            ptr::null_mut()
        };
        let format_ptr = if (flags & ffi::PyBUF_FORMAT) == ffi::PyBUF_FORMAT {
            unsafe { (*raw).format.as_ptr().cast_mut() }
        } else {
            ptr::null_mut()
        };

        unsafe {
            let exporter = slf.as_ptr();
            ffi::Py_INCREF(exporter);
            (*view).buf = buf_ptr;
            (*view).obj = exporter;
            (*view).len = byte_len;
            (*view).itemsize = 1;
            (*view).readonly = 1;
            (*view).ndim = 1;
            (*view).format = format_ptr;
            (*view).shape = shape_ptr;
            (*view).strides = strides_ptr;
            (*view).suboffsets = ptr::null_mut();
            (*view).internal = raw.cast::<c_void>();
        }
        Ok(())
    }

    unsafe fn __releasebuffer__(&self, view: *mut ffi::Py_buffer) {
        if view.is_null() {
            return;
        }
        let internal = unsafe { (*view).internal };
        if internal.is_null() {
            return;
        }
        unsafe {
            (*view).internal = ptr::null_mut();
            (*view).shape = ptr::null_mut();
            (*view).strides = ptr::null_mut();
            (*view).format = ptr::null_mut();
            let exported = Box::from_raw(internal.cast::<ExportedWin32StructBuffer>());
            exported.storage.release_buffer_export();
            drop(exported);
        }
    }

    fn __repr__(&self) -> String {
        format!(
            "DynWin32NativeStruct(name={:?}, byte_size={}, alignment={})",
            self.view.name(),
            self.view.size(),
            self.view.alignment(),
        )
    }
}

// ======================================================================
// DynWin32Value
// ======================================================================

pub(crate) enum Win32ValueOwner {
    OwnedBytes(Arc<Win32OwnedBytes>),
    PointerSlot {
        inner: Arc<Win32OwnedBytes>,
        slot: Arc<usize>,
    },
    WritableBuffer {
        buffer: Py<PyAny>,
        expected_len: usize,
    },
    UnsafeBuffer {
        buffer: Py<PyAny>,
    },
    Aggregate(Arc<NativeAggregateStorage>),
    AggregateSubView {
        storage: Arc<NativeAggregateStorage>,
        base_offset: usize,
    },
    Com(Py<DynComValue>),
}

/// Typed flat Win32 ABI value carrier retaining any backing storage, buffer
/// reference, aggregate storage, or managed COM reference needed across
/// native dispatch. Implements cyclic GC `__traverse__`/`__clear__`.
#[pyclass(frozen, module = "dynwinrt.win32")]
pub(crate) struct DynWin32Value {
    pub(crate) value: ManuallyDrop<dynwinrt::win32::Value>,
    pub(crate) owner: Mutex<Option<Win32ValueOwner>>,
    cleared: AtomicBool,
}

impl Drop for DynWin32Value {
    fn drop(&mut self) {
        let owner = self
            .owner
            .get_mut()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        match owner {
            Some(Win32ValueOwner::Aggregate(storage))
            | Some(Win32ValueOwner::AggregateSubView { storage, .. }) => {
                drop_detached_if_attached(NativeSend(storage));
            }
            other => drop(other),
        }
        let value = unsafe { ManuallyDrop::take(&mut self.value) };
        if matches!(
            value,
            dynwinrt::win32::Value::Resource(_) | dynwinrt::win32::Value::AggregatePointer(_)
        ) {
            drop_detached_if_attached(NativeSend(value));
        }
    }
}

impl DynWin32Value {
    fn plain(value: dynwinrt::win32::Value) -> Self {
        Self {
            value: ManuallyDrop::new(value),
            owner: Mutex::new(None),
            cleared: AtomicBool::new(false),
        }
    }

    fn with_owner(value: dynwinrt::win32::Value, owner: Option<Win32ValueOwner>) -> Self {
        Self {
            value: ManuallyDrop::new(value),
            owner: Mutex::new(owner),
            cleared: AtomicBool::new(false),
        }
    }

    fn ensure_live(&self) -> PyResult<()> {
        if self.cleared.load(Ordering::Acquire) {
            return Err(PyRuntimeError::new_err(
                "DynWin32Value has been cleared by garbage collection",
            ));
        }
        Ok(())
    }

    fn has_owner(&self) -> bool {
        self.owner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
    }
}

#[pymethods]
impl DynWin32Value {
    #[getter]
    fn byte_length(&self) -> PyResult<Option<usize>> {
        self.ensure_live()?;
        let guard = self.owner.lock().unwrap_or_else(|error| error.into_inner());
        Ok(match guard.as_ref() {
            Some(Win32ValueOwner::OwnedBytes(owned)) => Some(owned.byte_len()),
            Some(Win32ValueOwner::WritableBuffer { expected_len, .. }) => Some(*expected_len),
            _ => None,
        })
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        if let Ok(guard) = self.owner.try_lock() {
            match guard.as_ref() {
                Some(Win32ValueOwner::WritableBuffer { buffer, .. })
                | Some(Win32ValueOwner::UnsafeBuffer { buffer }) => {
                    visit.call(buffer)?;
                }
                Some(Win32ValueOwner::Com(com_obj)) => {
                    visit.call(com_obj)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn __clear__(&self) {
        self.cleared.store(true, Ordering::Release);
        let dropped = self
            .owner
            .try_lock()
            .ok()
            .and_then(|mut guard| guard.take());
        match dropped {
            Some(Win32ValueOwner::Aggregate(storage))
            | Some(Win32ValueOwner::AggregateSubView { storage, .. }) => {
                drop_detached_if_attached(NativeSend(storage));
            }
            other => drop(other),
        }
    }

    fn __repr__(&self) -> String {
        if self.cleared.load(Ordering::Acquire) {
            "DynWin32Value(<cleared>)".to_owned()
        } else {
            format!("DynWin32Value({:?})", &*self.value)
        }
    }
}

// ======================================================================
// DynWin32CallResult & DynWin32Function
// ======================================================================

/// Structured result returned by `DynWin32Function.invoke()` and
/// `invoke_with_subsystem()`.
#[pyclass(frozen, module = "dynwinrt.win32.abi")]
pub(crate) struct DynWin32CallResult {
    return_value: ManuallyDrop<Option<dynwinrt::win32::Value>>,
    outputs: ManuallyDrop<Vec<dynwinrt::win32::Value>>,
    com_outputs: Vec<(usize, Py<DynComValue>)>,
    last_error: Option<u32>,
    succeeded: bool,
}

impl Drop for DynWin32CallResult {
    fn drop(&mut self) {
        let return_value = unsafe { ManuallyDrop::take(&mut self.return_value) };
        let outputs = unsafe { ManuallyDrop::take(&mut self.outputs) };
        let has_native_owner = matches!(
            &return_value,
            Some(dynwinrt::win32::Value::Resource(_) | dynwinrt::win32::Value::AggregatePointer(_))
        ) || outputs.iter().any(|v| {
            matches!(
                v,
                dynwinrt::win32::Value::Resource(_) | dynwinrt::win32::Value::AggregatePointer(_)
            )
        });
        if has_native_owner {
            drop_detached_if_attached(NativeSend((return_value, outputs)));
        }
    }
}

impl DynWin32CallResult {
    fn from_core(py: Python<'_>, mut result: dynwinrt::win32::CallResult) -> PyResult<Self> {
        // Only the apartment-aware Python carrier may survive this synchronous call.
        let mut com_outputs = Vec::new();
        for index in 0..result.outputs.len() {
            if matches!(result.outputs[index], dynwinrt::win32::Value::ComObject) {
                let managed = result
                    .take_com_object(index)
                    .ok_or_else(|| {
                        PyRuntimeError::new_err("Missing owned COM reference for Win32 output")
                    })
                    .and_then(DynComValue::from_com_object)
                    .and_then(|value| Py::new(py, value));
                match managed {
                    Ok(value) => com_outputs.push((index, value)),
                    Err(err) => {
                        drop_detached_if_attached(NativeSend(result));
                        return Err(err);
                    }
                }
            }
        }
        Ok(Self {
            return_value: ManuallyDrop::new(result.return_value),
            outputs: ManuallyDrop::new(result.outputs),
            com_outputs,
            last_error: result.last_error,
            succeeded: result.succeeded,
        })
    }
}

#[pymethods]
impl DynWin32CallResult {
    #[getter]
    fn return_value(&self) -> Option<DynWin32Value> {
        (*self.return_value).clone().map(DynWin32Value::plain)
    }

    #[getter]
    fn outputs<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let mut items = Vec::with_capacity(self.outputs.len());
        for (index, value) in self.outputs.iter().enumerate() {
            let owner = self
                .com_outputs
                .iter()
                .find(|(i, _)| *i == index)
                .map(|(_, object)| Win32ValueOwner::Com(object.clone_ref(py)));
            items.push(Py::new(
                py,
                DynWin32Value::with_owner(value.clone(), owner),
            )?);
        }
        PyTuple::new(py, items)
    }

    #[getter]
    fn last_error(&self) -> Option<u32> {
        self.last_error
    }

    #[getter]
    fn succeeded(&self) -> bool {
        self.succeeded
    }

    fn __repr__(&self) -> String {
        format!(
            "DynWin32CallResult(succeeded={}, outputs={}, last_error={:?})",
            self.succeeded,
            self.outputs.len(),
            self.last_error,
        )
    }
}

/// Immutable compiled flat Win32 native call plan (`dynwinrt.win32.abi`).
///
/// All `invoke*` methods release the Python GIL (`py.detach(...)`) while
/// executing native Win32 syscalls and pin writable Python buffers via
/// `PyBuffer` across the detached call boundary.
#[pyclass(frozen, module = "dynwinrt.win32.abi")]
pub(crate) struct DynWin32Function {
    plan: Arc<CallPlan>,
    return_type: Option<dynwinrt::win32::Type>,
    has_return_aggregate: bool,
    capture_last_error: bool,
    return_delivery_guaranteed: bool,
}

impl DynWin32Function {
    pub(crate) fn bind_from_py(py: Python<'_>, spec: &Bound<'_, PyAny>) -> PyResult<Self> {
        let core_spec = parse_py_function_spec(spec)?;
        let parsed = descriptor::parse_function_spec(core_spec).map_err(map_win32_error)?;
        let return_type = parsed.plan_spec.return_type;
        let has_return_aggregate = parsed.plan_spec.return_aggregate.is_some();
        let capture_last_error = parsed.plan_spec.capture_last_error;
        let return_delivery_guaranteed = parsed.return_delivery_guaranteed;
        let plan = py
            .detach(move || unsafe { parsed.bind() })
            .map_err(map_win32_error)?;
        Ok(Self {
            plan,
            return_type,
            has_return_aggregate,
            capture_last_error,
            return_delivery_guaranteed,
        })
    }

    fn context_prefix(&self) -> String {
        format!(
            "DynWin32Function {}!{}: ",
            self.plan.dll(),
            self.plan.entry_point()
        )
    }

    fn validate_direct_scalar_plan(
        &self,
        method: &str,
        expected_returns: &[Option<dynwinrt::win32::Type>],
        expected_label: &str,
    ) -> PyResult<()> {
        if self.plan.output_count() != 0 {
            return Err(PyValueError::new_err(format!(
                "{}{method} requires a zero-output Win32 function plan (found {} outputs)",
                self.context_prefix(),
                self.plan.output_count(),
            )));
        }
        if self.capture_last_error {
            return Err(PyValueError::new_err(format!(
                "{}{method} cannot be used when capture_last_error is enabled; use invoke() to inspect last_error",
                self.context_prefix(),
            )));
        }
        if self.has_return_aggregate || !expected_returns.contains(&self.return_type) {
            return Err(PyValueError::new_err(format!(
                "{}{method} requires a {expected_label} return type",
                self.context_prefix(),
            )));
        }
        if !self.return_delivery_guaranteed {
            return Err(PyValueError::new_err(format!(
                "{}{method} requires a call contract that guarantees direct scalar return delivery; use invoke() instead",
                self.context_prefix(),
            )));
        }
        Ok(())
    }

    fn extract_args<'py>(
        args: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Vec<PyRef<'py, DynWin32Value>>> {
        let Some(args) = args else {
            return Ok(Vec::new());
        };
        if args.is_instance_of::<PyString>()
            || args.is_instance_of::<PyBytes>()
            || args.is_instance_of::<pyo3::types::PyByteArray>()
        {
            return Err(PyTypeError::new_err(
                "Win32 invocation arguments must be a sequence of DynWin32Value",
            ));
        }
        let seq = args.cast::<PySequence>().map_err(|_| {
            PyTypeError::new_err("Win32 invocation arguments must be a sequence of DynWin32Value")
        })?;
        let len = seq.len()?;
        if len > MAX_WIN32_PARAMETERS {
            return Err(PyValueError::new_err(format!(
                "Win32 argument count exceeds the {MAX_WIN32_PARAMETERS} limit"
            )));
        }
        let mut extracted = Vec::with_capacity(len);
        for index in 0..len {
            let item = seq.get_item(index)?;
            let borrowed = item.extract::<PyRef<'py, DynWin32Value>>().map_err(|_| {
                PyTypeError::new_err(format!(
                    "Win32 argument {index} must be DynWin32Value, not {}",
                    item.get_type()
                        .name()
                        .map_or_else(|_| "unknown".to_string(), |n| n.to_string())
                ))
            })?;
            extracted.push(borrowed);
        }
        Ok(extracted)
    }

    fn invoke_core(
        &self,
        py: Python<'_>,
        args: Option<&Bound<'_, PyAny>>,
        subsystem: Option<(
            Arc<dynwinrt::win32::subsystem::SubsystemContext>,
            SubsystemKind,
        )>,
    ) -> PyResult<dynwinrt::win32::CallResult> {
        let arg_refs = Self::extract_args(args)?;
        for arg in &arg_refs {
            arg.ensure_live()?;
            if matches!(&*arg.value, dynwinrt::win32::Value::ComObject) {
                return Err(PyTypeError::new_err(
                    "Use DynWin32.com_object() to query a Win32 COM input",
                ));
            }
        }
        if self.plan.has_com_outputs() {
            ComOwner::require_initialized()?;
        }

        // Fast path: pure scalar/handle/resource arguments with zero owners.
        if !arg_refs.iter().any(|v| v.has_owner()) {
            let values: Vec<dynwinrt::win32::Value> =
                arg_refs.iter().map(|v| (*v.value).clone()).collect();
            drop(arg_refs);
            let plan = Arc::clone(&self.plan);
            let outcome = py.detach(move || {
                let _sub_guard = match &subsystem {
                    Some((ctx, kind)) => match ctx.call_guard(*kind) {
                        Ok(guard) => Some(guard),
                        Err(err) => return Err(Err(err)),
                    },
                    None => None,
                };
                unsafe { plan.invoke(&values) }.map(NativeSend).map_err(Ok)
            });
            return match outcome {
                Ok(NativeSend(result)) => Ok(result),
                Err(Ok(call_err)) => Err(raise_call_error(py, &self.context_prefix(), call_err)),
                Err(Err(sub_err)) => Err(map_win32_error(sub_err)),
            };
        }

        // General path: stage writable buffers into owned 8-byte-aligned native
        // buffers under a single locked PyBuffer export, pin unsafe buffers,
        // pin COM inputs, retain owned byte/string Arcs, and acquire aggregate
        // call leases BEFORE dropping all PyRef borrows and detaching.
        let mut staged_outputs: Vec<(usize, AlignedSnapshot)> = Vec::new();
        let mut staged_commits: Vec<StagedWritableCommit<'_>> = Vec::new();
        let mut writable_ranges: Vec<(usize, usize)> = Vec::new();
        let mut unsafe_ranges: Vec<(usize, usize)> = Vec::new();
        let mut pinned_unsafe_buffers: Vec<PyBufferGuard<'_>> = Vec::new();
        let mut retained_bytes: Vec<Arc<Win32OwnedBytes>> = Vec::new();
        let mut retained_slots: Vec<Arc<usize>> = Vec::new();
        let mut aggregate_leases: Vec<AggregateCallLease> = Vec::new();
        let mut seen_aggregates: Vec<usize> = Vec::new();
        let mut leased_aggregates: Vec<(usize, Arc<NativeAggregateBuffer>, usize, bool)> =
            Vec::new();
        let mut mutated_root_aggregates: Vec<Arc<NativeAggregateStorage>> = Vec::new();
        let mut com_pins: Vec<(RawComPtr, ComInvocationPin, OwnedContextSlot)> = Vec::new();
        let mut values: Vec<dynwinrt::win32::Value> = Vec::with_capacity(arg_refs.len());

        for (index, arg) in arg_refs.iter().enumerate() {
            // Clone any Python/Arc owner out of the short-lived mutex before
            // invoking Python C-API buffer/COM helpers.
            enum ExtractedOwner {
                None,
                OwnedBytes(Arc<Win32OwnedBytes>),
                PointerSlot(Arc<Win32OwnedBytes>, Arc<usize>),
                WritableBuffer(Py<PyAny>, usize),
                UnsafeBuffer(Py<PyAny>),
                Aggregate(Arc<NativeAggregateStorage>),
                AggregateSubView(Arc<NativeAggregateStorage>, usize),
                Com(Py<DynComValue>),
            }

            let extracted = {
                let guard = arg.owner.lock().unwrap_or_else(|error| error.into_inner());
                match guard.as_ref() {
                    None => ExtractedOwner::None,
                    Some(Win32ValueOwner::OwnedBytes(owned)) => {
                        ExtractedOwner::OwnedBytes(Arc::clone(owned))
                    }
                    Some(Win32ValueOwner::PointerSlot { inner, slot }) => {
                        ExtractedOwner::PointerSlot(Arc::clone(inner), Arc::clone(slot))
                    }
                    Some(Win32ValueOwner::WritableBuffer {
                        buffer,
                        expected_len,
                    }) => ExtractedOwner::WritableBuffer(buffer.clone_ref(py), *expected_len),
                    Some(Win32ValueOwner::UnsafeBuffer { buffer }) => {
                        ExtractedOwner::UnsafeBuffer(buffer.clone_ref(py))
                    }
                    Some(Win32ValueOwner::Aggregate(storage)) => {
                        ExtractedOwner::Aggregate(Arc::clone(storage))
                    }
                    Some(Win32ValueOwner::AggregateSubView {
                        storage,
                        base_offset,
                        ..
                    }) => ExtractedOwner::AggregateSubView(Arc::clone(storage), *base_offset),
                    Some(Win32ValueOwner::Com(com_obj)) => {
                        ExtractedOwner::Com(com_obj.clone_ref(py))
                    }
                }
            };

            match extracted {
                ExtractedOwner::None => {
                    values.push((*arg.value).clone());
                }
                ExtractedOwner::OwnedBytes(owned) => {
                    retained_bytes.push(owned);
                    values.push((*arg.value).clone());
                }
                ExtractedOwner::PointerSlot(inner, slot) => {
                    retained_bytes.push(inner);
                    retained_slots.push(slot);
                    values.push((*arg.value).clone());
                }
                ExtractedOwner::WritableBuffer(buffer, expected_len) => {
                    let (snapshot, commit) = stage_writable_buffer(
                        buffer.bind(py),
                        "writable_data_pointer()",
                        expected_len,
                    )?;
                    if let Some(range) = commit.physical_range()? {
                        if writable_ranges
                            .iter()
                            .any(|&other| ranges_overlap(range, other))
                            || unsafe_ranges
                                .iter()
                                .any(|&other| ranges_overlap(range, other))
                        {
                            return Err(PyValueError::new_err(
                                "overlapping writable buffers are not allowed in a single Win32 call",
                            ));
                        }
                        writable_ranges.push(range);
                    }
                    staged_outputs.push((index, snapshot));
                    staged_commits.push(commit);
                    // Pointer is populated inside `py.detach` after the staging
                    // Vec reaches its final call-scoped location.
                    values.push(dynwinrt::win32::Value::Pointer(ptr::null_mut()));
                }
                ExtractedOwner::UnsafeBuffer(buffer) => {
                    let (ptr, len, guard) = pin_any_buffer(buffer.bind(py), "raw_pointer()")?;
                    if len > 0 {
                        let start = ptr as usize;
                        let end = start.checked_add(len).ok_or_else(|| {
                            PyBufferError::new_err("raw_pointer(): buffer address range overflow")
                        })?;
                        let range = (start, end);
                        if writable_ranges
                            .iter()
                            .any(|&other| ranges_overlap(range, other))
                        {
                            return Err(PyValueError::new_err(
                                "overlapping writable buffers are not allowed in a single Win32 call",
                            ));
                        }
                        unsafe_ranges.push(range);
                    }
                    pinned_unsafe_buffers.push(guard);
                    values.push(dynwinrt::win32::Value::Pointer(ptr));
                }
                ExtractedOwner::Aggregate(storage) => {
                    let identity = Arc::as_ptr(&storage) as usize;
                    if seen_aggregates.contains(&identity) {
                        return Err(PyValueError::new_err(
                            "the same native aggregate cannot occupy multiple parameters in one call",
                        ));
                    }
                    seen_aggregates.push(identity);
                    let exclusive =
                        matches!(&*arg.value, dynwinrt::win32::Value::AggregatePointer(_));
                    aggregate_leases.push(storage.acquire_call_lease(exclusive)?);
                    if exclusive {
                        mutated_root_aggregates.push(Arc::clone(&storage));
                    }
                    if matches!(&*arg.value, dynwinrt::win32::Value::Aggregate { .. }) {
                        leased_aggregates.push((index, Arc::clone(&storage.backing), 0, false));
                    }
                    values.push((*arg.value).clone());
                }
                ExtractedOwner::AggregateSubView(storage, base_offset) => {
                    let identity = Arc::as_ptr(&storage) as usize;
                    if seen_aggregates.contains(&identity) {
                        return Err(PyValueError::new_err(
                            "the same native aggregate cannot occupy multiple parameters in one call",
                        ));
                    }
                    seen_aggregates.push(identity);
                    let writable = matches!(&*arg.value, dynwinrt::win32::Value::Pointer(_));
                    aggregate_leases.push(storage.acquire_call_lease(writable)?);
                    leased_aggregates.push((
                        index,
                        Arc::clone(&storage.backing),
                        base_offset,
                        writable,
                    ));
                    values.push((*arg.value).clone());
                }
                ExtractedOwner::Com(com_obj) => {
                    let (raw_ptr, pin, slot) = com_obj
                        .bind(py)
                        .get()
                        .pin_receiver_with_context("DynWin32Function.invoke()")?;
                    if slot.subsystem.is_some() && !self.plan.allows_subsystem_com_input(index) {
                        return Err(PyValueError::new_err(
                            "Cannot pass a subsystem-dependent COM input to this Win32 export",
                        ));
                    }
                    com_pins.push((RawComPtr(raw_ptr), pin, slot));
                    values.push(dynwinrt::win32::Value::Pointer(raw_ptr));
                }
            }
        }

        // Drop all PyRef borrows before detaching from Python; backing storage
        // remains alive via `retained_bytes`, `retained_slots`, `staged_outputs`,
        // `staged_commits`, `pinned_unsafe_buffers`, `aggregate_leases`, and `com_pins`.
        drop(arg_refs);
        leased_aggregates.sort_by_key(|(_, backing, _, _)| Arc::as_ptr(backing) as usize);

        let plan = Arc::clone(&self.plan);
        let (outcome, staged_outputs) = if com_pins.is_empty() {
            py.detach(move || {
                let _retained = (retained_bytes, retained_slots);
                let _sub_guard = match &subsystem {
                    Some((ctx, kind)) => match ctx.call_guard(*kind) {
                        Ok(guard) => Some(guard),
                        Err(err) => return NativeSend((Err(Err(err)), staged_outputs)),
                    },
                    None => None,
                };
                for (index, snapshot) in &mut staged_outputs {
                    values[*index] = dynwinrt::win32::Value::Pointer(snapshot.as_mut_ptr());
                }
                let mut agg_guards = Vec::with_capacity(leased_aggregates.len());
                for (index, backing, base_offset, writable) in &leased_aggregates {
                    let mut lease = backing.lease();
                    let base_ptr = if *writable {
                        match lease.as_mut_ptr() {
                            Ok(ptr) => ptr,
                            Err(err) => {
                                drop(agg_guards);
                                return NativeSend((Err(Err(err)), staged_outputs));
                            }
                        }
                    } else {
                        lease.as_ptr().cast_mut()
                    };
                    let offset_ptr = unsafe { base_ptr.cast::<u8>().add(*base_offset) }.cast();
                    match &mut values[*index] {
                        dynwinrt::win32::Value::Aggregate { pointer, .. }
                        | dynwinrt::win32::Value::Pointer(pointer) => {
                            *pointer = offset_ptr;
                        }
                        _ => {}
                    }
                    agg_guards.push(lease);
                }
                let res = unsafe { plan.invoke(&values) }.map_err(Ok);
                drop(agg_guards);
                NativeSend((res, staged_outputs))
            })
            .0
        } else {
            detach_native(
                py,
                NativeSend((
                    plan,
                    values,
                    staged_outputs,
                    leased_aggregates,
                    com_pins,
                    subsystem,
                    retained_bytes,
                    retained_slots,
                )),
                |NativeSend((
                    plan,
                    mut values,
                    mut staged_outputs,
                    leased_aggregates,
                    com_pins,
                    subsystem,
                    _retained_bytes,
                    _retained_slots,
                ))| {
                    let _sub_guard = match &subsystem {
                        Some((ctx, kind)) => match ctx.call_guard(*kind) {
                            Ok(guard) => Some(guard),
                            Err(err) => {
                                drop(com_pins);
                                return NativeSend((Err(Err(err)), staged_outputs));
                            }
                        },
                        None => None,
                    };
                    for (raw_ptr, _pin, slot) in &com_pins {
                        let borrowed = unsafe { IUnknown::from_raw_borrowed(&raw_ptr.0) };
                        let Some(borrowed) = borrowed else {
                            drop(com_pins);
                            return NativeSend((
                                Err(Err(dynwinrt::Error::WindowsError(
                                    windows::core::Error::from_hresult(
                                        windows::Win32::Foundation::E_POINTER,
                                    ),
                                ))),
                                staged_outputs,
                            ));
                        };
                        if let Err(err) = slot.ensure_tracked_idle_off_gil(borrowed) {
                            drop(com_pins);
                            return NativeSend((Err(Err(err)), staged_outputs));
                        }
                    }
                    for (index, snapshot) in &mut staged_outputs {
                        values[*index] = dynwinrt::win32::Value::Pointer(snapshot.as_mut_ptr());
                    }
                    let mut agg_guards = Vec::with_capacity(leased_aggregates.len());
                    for (index, backing, base_offset, writable) in &leased_aggregates {
                        let mut lease = backing.lease();
                        let base_ptr = if *writable {
                            match lease.as_mut_ptr() {
                                Ok(ptr) => ptr,
                                Err(err) => {
                                    drop(agg_guards);
                                    drop(com_pins);
                                    return NativeSend((Err(Err(err)), staged_outputs));
                                }
                            }
                        } else {
                            lease.as_ptr().cast_mut()
                        };
                        let offset_ptr = unsafe { base_ptr.cast::<u8>().add(*base_offset) }.cast();
                        match &mut values[*index] {
                            dynwinrt::win32::Value::Aggregate { pointer, .. }
                            | dynwinrt::win32::Value::Pointer(pointer) => {
                                *pointer = offset_ptr;
                            }
                            _ => {}
                        }
                        agg_guards.push(lease);
                    }
                    let res = unsafe { plan.invoke(&values) }.map_err(Ok);
                    drop(agg_guards);
                    drop(com_pins);
                    NativeSend((res, staged_outputs))
                },
            )
            .0
        };

        for storage in &mutated_root_aggregates {
            storage.prune_cleared_owners();
        }

        // On completion, copy staged native bytes back into target Python
        // buffers inside the root bytearray critical section before releasing
        // PyBuffer exports and aggregate leases.
        let commit_result: PyResult<()> = if outcome.is_ok() {
            let mut result = Ok(());
            for (commit, (_, snapshot)) in staged_commits.iter().zip(&staged_outputs) {
                if let Err(err) = commit.commit_from(snapshot) {
                    result = Err(err);
                    break;
                }
            }
            result
        } else {
            Ok(())
        };

        drop(staged_commits);
        drop(staged_outputs);
        drop(pinned_unsafe_buffers);
        drop(aggregate_leases);

        match outcome {
            Ok(result) => {
                if let Err(err) = commit_result {
                    drop_detached_if_attached(NativeSend(result));
                    return Err(err);
                }
                Ok(result)
            }
            Err(Ok(call_err)) => Err(raise_call_error(py, &self.context_prefix(), call_err)),
            Err(Err(err)) => Err(map_win32_error(err)),
        }
    }
}

#[pymethods]
impl DynWin32Function {
    #[staticmethod]
    fn bind(py: Python<'_>, spec: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::bind_from_py(py, spec)
    }

    #[getter]
    fn dll(&self) -> &str {
        self.plan.dll()
    }

    #[getter]
    fn entry_point(&self) -> &str {
        self.plan.entry_point()
    }

    #[pyo3(signature = (args = None))]
    fn invoke(
        &self,
        py: Python<'_>,
        args: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<DynWin32CallResult> {
        let result = self.invoke_core(py, args, None)?;
        DynWin32CallResult::from_core(py, result)
    }

    #[pyo3(signature = (args = None))]
    fn invoke_u32(&self, py: Python<'_>, args: Option<&Bound<'_, PyAny>>) -> PyResult<u32> {
        self.validate_direct_scalar_plan("invoke_u32", &[Some(dynwinrt::win32::Type::U32)], "u32")?;
        let result = self.invoke_core(py, args, None)?;
        match result.return_value {
            Some(dynwinrt::win32::Value::U32(v)) => Ok(v),
            other => Err(PyRuntimeError::new_err(format!(
                "{}invoke_u32 expected a u32 return value, got {other:?}",
                self.context_prefix()
            ))),
        }
    }

    #[pyo3(signature = (args = None))]
    fn invoke_i32(&self, py: Python<'_>, args: Option<&Bound<'_, PyAny>>) -> PyResult<i32> {
        self.validate_direct_scalar_plan("invoke_i32", &[Some(dynwinrt::win32::Type::I32)], "i32")?;
        let result = self.invoke_core(py, args, None)?;
        match result.return_value {
            Some(dynwinrt::win32::Value::I32(v)) => Ok(v),
            other => Err(PyRuntimeError::new_err(format!(
                "{}invoke_i32 expected an i32 return value, got {other:?}",
                self.context_prefix()
            ))),
        }
    }

    #[pyo3(signature = (args = None))]
    fn invoke_wide_int(
        &self,
        py: Python<'_>,
        args: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        use dynwinrt::win32::{Type, Value};
        self.validate_direct_scalar_plan(
            "invoke_wide_int",
            &[Some(Type::I64), Some(Type::U64), Some(Type::Handle)],
            "i64, u64 or borrowed handle",
        )?;
        match self.invoke_core(py, args, None)?.return_value {
            Some(Value::I64(v)) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            Some(Value::U64(v)) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            Some(Value::Handle(v)) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            other => Err(PyRuntimeError::new_err(format!(
                "{}invoke_wide_int expected an integer or borrowed handle, got {other:?}",
                self.context_prefix()
            ))),
        }
    }

    #[pyo3(signature = (args = None))]
    fn invoke_bool32(&self, py: Python<'_>, args: Option<&Bound<'_, PyAny>>) -> PyResult<bool> {
        self.validate_direct_scalar_plan(
            "invoke_bool32",
            &[Some(dynwinrt::win32::Type::Bool32)],
            "bool32",
        )?;
        let result = self.invoke_core(py, args, None)?;
        match result.return_value {
            Some(dynwinrt::win32::Value::Bool(v)) => Ok(v),
            other => Err(PyRuntimeError::new_err(format!(
                "{}invoke_bool32 expected a bool32 return value, got {other:?}",
                self.context_prefix()
            ))),
        }
    }

    #[pyo3(signature = (args = None))]
    fn invoke_void(&self, py: Python<'_>, args: Option<&Bound<'_, PyAny>>) -> PyResult<()> {
        self.validate_direct_scalar_plan("invoke_void", &[None], "void")?;
        let result = self.invoke_core(py, args, None)?;
        match result.return_value {
            None => Ok(()),
            Some(other) => Err(PyRuntimeError::new_err(format!(
                "{}invoke_void expected no return value, got {other:?}",
                self.context_prefix()
            ))),
        }
    }

    #[pyo3(signature = (context, subsystem, args = None))]
    fn invoke_with_subsystem(
        &self,
        py: Python<'_>,
        context: &DynWin32SubsystemContext,
        subsystem: &str,
        args: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<DynWin32CallResult> {
        let kind = SubsystemKind::parse(subsystem).map_err(map_win32_error)?;
        let result = self.invoke_core(py, args, Some((context.clone_inner(), kind)))?;
        DynWin32CallResult::from_core(py, result)
    }

    fn __repr__(&self) -> String {
        format!(
            "DynWin32Function({:?}, {:?})",
            self.plan.dll(),
            self.plan.entry_point(),
        )
    }
}

// ======================================================================
// DynWin32 (safe static user facade — ZERO unsafe methods!)
// ======================================================================

/// Safe flat Win32 value, buffer, string, subsystem, and OVERLAPPED I/O
/// runtime helpers (`dynwinrt.win32`).
///
/// Strictly excludes `bind_unsafe`, `raw_pointer`, `pointer_address`,
/// `mark_legacy`, and `initialize_mapi_utilities`.
#[pyclass(frozen, module = "dynwinrt.win32")]
pub(crate) struct DynWin32;

fn with_enum_handle<T>(
    input: &Bound<'_, PyAny>,
    name: &str,
    cleanup: Cleanup,
    call: impl FnOnce(usize) -> dynwinrt::Result<T>,
) -> PyResult<T> {
    if let Ok(resource) = input.cast::<DynWin32Resource>() {
        let lease = resource
            .get()
            .inner()
            .lease(cleanup)
            .map_err(map_win32_error)?;
        call(lease.raw())
    } else if input.is_none() {
        call(0)
    } else {
        call(parse_win32_handle_int(input, name)?)
    }
    .map_err(map_win32_error)
}

#[pymethods]
impl DynWin32 {
    /// Select a managed bitmap into a memory DC until restore() or context exit.
    #[staticmethod]
    fn select_bitmap(
        py: Python<'_>,
        dc: &DynWin32Resource,
        bitmap: &DynWin32Resource,
    ) -> PyResult<DynWin32SelectedBitmap> {
        bitmap::select_bitmap(py, dc, bitmap)
    }

    /// Copy a deselected bitmap into top-down 32-bit BGRA bytes.
    #[staticmethod]
    fn read_bitmap_bgra(
        py: Python<'_>,
        dc: &Bound<'_, PyAny>,
        bitmap: &DynWin32Resource,
    ) -> PyResult<DynWin32BitmapBgra> {
        bitmap::read_bitmap_bgra(py, dc, bitmap)
    }

    #[staticmethod]
    fn enum_windows(py: Python<'_>) -> PyResult<Vec<usize>> {
        py.detach(dynwinrt::win32::enumeration::windows)
            .map_err(map_win32_error)
    }

    #[staticmethod]
    fn enum_child_windows(py: Python<'_>, parent: &Bound<'_, PyAny>) -> PyResult<Vec<usize>> {
        with_enum_handle(parent, "parent", Cleanup::DestroyWindow, |bits| {
            py.detach(|| dynwinrt::win32::enumeration::child_windows(bits))
        })
    }

    #[staticmethod]
    fn enum_thread_windows(py: Python<'_>, thread_id: &Bound<'_, PyAny>) -> PyResult<Vec<usize>> {
        let id = parse_u32(thread_id, "thread_id")?;
        py.detach(|| dynwinrt::win32::enumeration::thread_windows(id))
            .map_err(map_win32_error)
    }

    #[staticmethod]
    #[pyo3(signature = (hdc, clip))]
    fn enum_display_monitors(
        py: Python<'_>,
        hdc: &Bound<'_, PyAny>,
        clip: Option<(i32, i32, i32, i32)>,
    ) -> PyResult<Vec<(usize, (i32, i32, i32, i32))>> {
        let clip = clip.map(
            |(left, top, right, bottom)| windows::Win32::Foundation::RECT {
                left,
                top,
                right,
                bottom,
            },
        );
        Ok(with_enum_handle(hdc, "hdc", Cleanup::DeleteDC, |bits| {
            py.detach(|| dynwinrt::win32::enumeration::display_monitors(bits, clip))
        })?
        .into_iter()
        .map(|(handle, rect)| (handle, (rect.left, rect.top, rect.right, rect.bottom)))
        .collect())
    }

    #[staticmethod]
    fn initialize_winsock(py: Python<'_>) -> PyResult<DynWin32SubsystemContext> {
        init_winsock(py)
    }

    #[staticmethod]
    fn initialize_gdi_plus(py: Python<'_>) -> PyResult<DynWin32SubsystemContext> {
        init_gdi_plus(py)
    }

    #[staticmethod]
    fn initialize_media_foundation(py: Python<'_>) -> PyResult<DynWin32SubsystemContext> {
        init_media_foundation(py)
    }

    #[staticmethod]
    fn require_subsystem(context: &DynWin32SubsystemContext, subsystem: &str) -> PyResult<()> {
        require_subsystem(context, subsystem)
    }

    #[staticmethod]
    fn bool8(value: &Bound<'_, PyAny>) -> PyResult<DynWin32Value> {
        Ok(DynWin32Value::plain(dynwinrt::win32::Value::U8(u8::from(
            parse_bool_strict(value, "bool8")?,
        ))))
    }

    #[staticmethod]
    fn bool32(value: &Bound<'_, PyAny>) -> PyResult<DynWin32Value> {
        Ok(DynWin32Value::plain(dynwinrt::win32::Value::Bool(
            parse_bool_strict(value, "bool32")?,
        )))
    }

    #[staticmethod]
    fn i8(value: &Bound<'_, PyAny>) -> PyResult<DynWin32Value> {
        Ok(DynWin32Value::plain(dynwinrt::win32::Value::I8(parse_i8(
            value, "i8",
        )?)))
    }

    #[staticmethod]
    fn u8(value: &Bound<'_, PyAny>) -> PyResult<DynWin32Value> {
        Ok(DynWin32Value::plain(dynwinrt::win32::Value::U8(parse_u8(
            value, "u8",
        )?)))
    }

    #[staticmethod]
    fn i16(value: &Bound<'_, PyAny>) -> PyResult<DynWin32Value> {
        Ok(DynWin32Value::plain(dynwinrt::win32::Value::I16(
            parse_i16(value, "i16")?,
        )))
    }

    #[staticmethod]
    fn u16(value: &Bound<'_, PyAny>) -> PyResult<DynWin32Value> {
        Ok(DynWin32Value::plain(dynwinrt::win32::Value::U16(
            parse_u16(value, "u16")?,
        )))
    }

    #[staticmethod]
    fn i32(value: &Bound<'_, PyAny>) -> PyResult<DynWin32Value> {
        Ok(DynWin32Value::plain(dynwinrt::win32::Value::I32(
            parse_i32(value, "i32")?,
        )))
    }

    #[staticmethod]
    fn u32(value: &Bound<'_, PyAny>) -> PyResult<DynWin32Value> {
        Ok(DynWin32Value::plain(dynwinrt::win32::Value::U32(
            parse_u32(value, "u32")?,
        )))
    }

    #[staticmethod]
    fn i64(value: &Bound<'_, PyAny>) -> PyResult<DynWin32Value> {
        Ok(DynWin32Value::plain(dynwinrt::win32::Value::I64(
            parse_i64(value, "i64")?,
        )))
    }

    #[staticmethod]
    fn u64(value: &Bound<'_, PyAny>) -> PyResult<DynWin32Value> {
        Ok(DynWin32Value::plain(dynwinrt::win32::Value::U64(
            parse_u64(value, "u64")?,
        )))
    }

    #[staticmethod]
    fn isize(value: &Bound<'_, PyAny>) -> PyResult<DynWin32Value> {
        let v = parse_isize(value, "isize")?;
        #[cfg(target_pointer_width = "64")]
        let core_val = dynwinrt::win32::Value::I64(v as i64);
        #[cfg(target_pointer_width = "32")]
        let core_val = dynwinrt::win32::Value::I32(v as i32);
        Ok(DynWin32Value::plain(core_val))
    }

    #[staticmethod]
    fn usize(value: &Bound<'_, PyAny>) -> PyResult<DynWin32Value> {
        let v = parse_usize(value, "usize")?;
        #[cfg(target_pointer_width = "64")]
        let core_val = dynwinrt::win32::Value::U64(v as u64);
        #[cfg(target_pointer_width = "32")]
        let core_val = dynwinrt::win32::Value::U32(v as u32);
        Ok(DynWin32Value::plain(core_val))
    }

    #[staticmethod]
    fn f32(value: &Bound<'_, PyAny>) -> PyResult<DynWin32Value> {
        Ok(DynWin32Value::plain(dynwinrt::win32::Value::F32(
            parse_f32_strict(value, "f32")?,
        )))
    }

    #[staticmethod]
    fn f64(value: &Bound<'_, PyAny>) -> PyResult<DynWin32Value> {
        Ok(DynWin32Value::plain(dynwinrt::win32::Value::F64(
            parse_f64_strict(value, "f64")?,
        )))
    }

    #[staticmethod]
    #[pyo3(signature = (value, nullable = false))]
    fn handle(value: &Bound<'_, PyAny>, nullable: bool) -> PyResult<DynWin32Value> {
        if let Ok(resource) = value.cast::<DynWin32Resource>() {
            if resource.get().inner.is_closed() {
                return Err(PyValueError::new_err(
                    "Cannot use a closed flat Win32 resource",
                ));
            }
            return Ok(DynWin32Value::plain(dynwinrt::win32::Value::Resource(
                Arc::clone(&resource.get().inner),
            )));
        }
        if value.is_none() {
            return if nullable {
                Ok(DynWin32Value::plain(dynwinrt::win32::Value::Null))
            } else {
                Err(PyValueError::new_err(
                    "DynWin32.handle(): None requires an explicitly nullable handle parameter",
                ))
            };
        }
        let bits = parse_win32_handle_int(value, "DynWin32.handle()")?;
        Ok(DynWin32Value::plain(dynwinrt::win32::Value::Handle(bits)))
    }

    #[staticmethod]
    fn resource(value: &DynWin32Resource, cleanup: &str) -> PyResult<DynWin32Value> {
        let parsed = descriptor::parse_cleanup(cleanup).map_err(map_win32_error)?;
        if parsed == Cleanup::None || value.inner.cleanup() != parsed {
            return Err(PyValueError::new_err(
                "Managed Win32 resource cleanup does not match the consuming API",
            ));
        }
        if value.inner.is_closed() {
            return Err(PyValueError::new_err(
                "Cannot consume a closed flat Win32 resource",
            ));
        }
        Ok(DynWin32Value::plain(dynwinrt::win32::Value::Resource(
            Arc::clone(&value.inner),
        )))
    }

    #[staticmethod]
    #[pyo3(signature = (value, iid, nullable = false, allow_subsystem = false))]
    fn com_object(
        py: Python<'_>,
        value: &Bound<'_, PyAny>,
        iid: &Bound<'_, PyAny>,
        nullable: bool,
        allow_subsystem: bool,
    ) -> PyResult<DynWin32Value> {
        if value.is_none() {
            return if nullable {
                Ok(DynWin32Value::plain(dynwinrt::win32::Value::Null))
            } else {
                Err(PyValueError::new_err(
                    "DynWin32.com_object(): None requires an explicitly nullable interface",
                ))
            };
        }
        if value.is_instance_of::<DynWin32Resource>()
            || value.is_instance_of::<DynWin32NativeStruct>()
            || value.is_instance_of::<DynWin32Value>()
        {
            return Err(PyTypeError::new_err(
                "Win32 handles, values, and structs are not managed COM references",
            ));
        }
        let target_iid = parse_guid(iid, "iid")?;

        let base_com: Py<DynComValue> = if let Ok(com_val) = value.cast::<DynComValue>() {
            com_val.clone().unbind()
        } else if let Ok(winrt_val) = value.cast::<DynWinRTValue>() {
            let (unk, slot) = winrt_val
                .get()
                .extract_com_iunknown_with_context(py, "DynWin32.com_object()")?;
            let wrapped = match slot {
                Some(slot) => DynComValue::from_com_object_with_slot(unk, slot)?,
                None => DynComValue::from_com_object(unk)?,
            };
            Py::new(py, wrapped)?
        } else if let Some(inner) = value.getattr_opt("_obj")? {
            if let Ok(com_val) = inner.cast::<DynComValue>() {
                com_val.clone().unbind()
            } else if let Ok(winrt_val) = inner.cast::<DynWinRTValue>() {
                let (unk, slot) = winrt_val
                    .get()
                    .extract_com_iunknown_with_context(py, "DynWin32.com_object()")?;
                let wrapped = match slot {
                    Some(slot) => DynComValue::from_com_object_with_slot(unk, slot)?,
                    None => DynComValue::from_com_object(unk)?,
                };
                Py::new(py, wrapped)?
            } else {
                return Err(PyTypeError::new_err(format!(
                    "DynWin32.com_object() requires a managed COM or WinRT object, not {}",
                    value.get_type().name()?
                )));
            }
        } else {
            return Err(PyTypeError::new_err(format!(
                "DynWin32.com_object() requires a managed COM or WinRT object, not {}",
                value.get_type().name()?
            )));
        };

        let (raw_obj, pin, slot) = base_com
            .bind(py)
            .get()
            .pin_receiver_with_context("DynWin32.com_object()")?;
        if !allow_subsystem && slot.subsystem.is_some() {
            return Err(PyValueError::new_err(
                "A subsystem-dependent COM input requires a call-scoped Win32 borrow",
            ));
        }
        let (queried, slot) = detach_native(
            py,
            (RawComPtr(raw_obj), pin, slot),
            move |(ptr, pin, slot)| {
                let res = (|| {
                    let object =
                        unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.ok_or_else(|| {
                            dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                windows::Win32::Foundation::E_POINTER,
                            ))
                        })?;
                    slot.ensure_tracked_idle_off_gil(object)?;
                    let queried = dynwinrt::com::query_interface(object, &target_iid)?;
                    Ok::<NativeSend<(dynwinrt::ComObject, OwnedContextSlot)>, dynwinrt::Error>(
                        NativeSend((queried, slot)),
                    )
                })();
                drop(pin);
                res
            },
        )
        .map_err(map_com_error)?
        .0;

        let raw_ptr = queried.as_raw();
        let owner = Py::new(py, DynComValue::from_com_object_with_slot(queried, slot)?)?;
        Ok(DynWin32Value::with_owner(
            dynwinrt::win32::Value::Pointer(raw_ptr),
            Some(Win32ValueOwner::Com(owner)),
        ))
    }

    #[staticmethod]
    fn null_pointer() -> DynWin32Value {
        DynWin32Value::plain(dynwinrt::win32::Value::Null)
    }

    /// Read-only buffer pointer input (`bytes`, `bytearray`, or nested 1D
    /// contiguous `memoryview` backed by `bytes`/`bytearray`). Safely snapshots
    /// into an 8-byte-aligned owned buffer inside a root critical section.
    #[staticmethod]
    #[pyo3(signature = (value, nullable = false, expected_length = None))]
    fn data_pointer(
        py: Python<'_>,
        value: &Bound<'_, PyAny>,
        nullable: bool,
        expected_length: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<DynWin32Value> {
        let min_len = expected_length
            .map(|v| parse_usize(v, "expected_length"))
            .transpose()?;
        if value.is_instance_of::<PyInt>() {
            return Err(PyTypeError::new_err(
                "arbitrary numeric addresses require dynwinrt.win32.unsafe",
            ));
        }
        if value.is_none() {
            return if nullable {
                Ok(DynWin32Value::plain(dynwinrt::win32::Value::Null))
            } else {
                Err(PyValueError::new_err(
                    "DynWin32.data_pointer(): None requires an explicitly nullable parameter",
                ))
            };
        }
        let snapshot =
            snapshot_readonly_buffer(py, value, "DynWin32.data_pointer()", MAX_BUFFER_BYTES)?;
        if let Some(required) = min_len
            && snapshot.len() < required
        {
            return Err(PyValueError::new_err(format!(
                "DynWin32.data_pointer(): buffer length {} is smaller than expected_length {}",
                snapshot.len(),
                required
            )));
        }
        let owned = Arc::new(Win32OwnedBytes::Snapshot(snapshot));
        let ptr = owned.as_ptr();
        Ok(DynWin32Value::with_owner(
            dynwinrt::win32::Value::Pointer(ptr),
            Some(Win32ValueOwner::OwnedBytes(owned)),
        ))
    }

    /// Writable output buffer pointer input (`bytearray` or nested 1D contiguous
    /// writable `memoryview` backed by `bytearray`). Staged through an owned
    /// 8-byte-aligned native buffer during detached Win32 calls and copied back
    /// inside a root critical section while pinning `ob_exports`.
    #[staticmethod]
    #[pyo3(signature = (value, nullable = false, expected_length = None))]
    fn writable_data_pointer(
        value: &Bound<'_, PyAny>,
        nullable: bool,
        expected_length: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<DynWin32Value> {
        let min_len = expected_length
            .map(|v| parse_usize(v, "expected_length"))
            .transpose()?;
        if value.is_instance_of::<PyInt>() {
            return Err(PyTypeError::new_err(
                "arbitrary numeric addresses require dynwinrt.win32.unsafe",
            ));
        }
        if value.is_none() {
            return if nullable {
                Ok(DynWin32Value::plain(dynwinrt::win32::Value::Null))
            } else {
                Err(PyValueError::new_err(
                    "DynWin32.writable_data_pointer(): None requires an explicitly nullable parameter",
                ))
            };
        }
        let measured =
            validate_writable_buffer(value, "DynWin32.writable_data_pointer()", 1, !nullable)?;
        if let Some(required) = min_len
            && measured < required
        {
            return Err(PyValueError::new_err(format!(
                "DynWin32.writable_data_pointer(): buffer length {measured} is smaller than expected_length {required}"
            )));
        }
        Ok(DynWin32Value::with_owner(
            dynwinrt::win32::Value::Pointer(ptr::null_mut()),
            Some(Win32ValueOwner::WritableBuffer {
                buffer: value.clone().unbind(),
                expected_len: min_len.unwrap_or(measured),
            }),
        ))
    }

    #[staticmethod]
    #[pyo3(signature = (value, alignment, nullable = false, expected_length = None))]
    fn aligned_data_pointer(
        py: Python<'_>,
        value: &Bound<'_, PyAny>,
        alignment: &Bound<'_, PyAny>,
        nullable: bool,
        expected_length: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<DynWin32Value> {
        let align = parse_usize(alignment, "alignment")?;
        if !matches!(align, 1 | 2 | 4 | 8) {
            return Err(PyValueError::new_err(
                "DynWin32.aligned_data_pointer(): alignment must be 1, 2, 4, or 8",
            ));
        }
        Self::data_pointer(py, value, nullable, expected_length)
    }

    #[staticmethod]
    #[pyo3(signature = (value, alignment, nullable = false, expected_length = None))]
    fn aligned_writable_data_pointer(
        value: &Bound<'_, PyAny>,
        alignment: &Bound<'_, PyAny>,
        nullable: bool,
        expected_length: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<DynWin32Value> {
        let align = parse_usize(alignment, "alignment")?;
        if !matches!(align, 1 | 2 | 4 | 8) {
            return Err(PyValueError::new_err(
                "DynWin32.aligned_writable_data_pointer(): alignment must be 1, 2, 4, or 8",
            ));
        }
        let min_len = expected_length
            .map(|v| parse_usize(v, "expected_length"))
            .transpose()?;
        if value.is_instance_of::<PyInt>() {
            return Err(PyTypeError::new_err(
                "arbitrary numeric addresses require dynwinrt.win32.unsafe",
            ));
        }
        if value.is_none() {
            return if nullable {
                Ok(DynWin32Value::plain(dynwinrt::win32::Value::Null))
            } else {
                Err(PyValueError::new_err(
                    "DynWin32.aligned_writable_data_pointer(): None requires an explicitly nullable parameter",
                ))
            };
        }
        let measured = validate_writable_buffer(
            value,
            "DynWin32.aligned_writable_data_pointer()",
            align,
            !nullable,
        )?;
        if let Some(required) = min_len
            && measured < required
        {
            return Err(PyValueError::new_err(format!(
                "DynWin32.aligned_writable_data_pointer(): buffer length {measured} is smaller than expected_length {required}"
            )));
        }
        Ok(DynWin32Value::with_owner(
            dynwinrt::win32::Value::Pointer(ptr::null_mut()),
            Some(Win32ValueOwner::WritableBuffer {
                buffer: value.clone().unbind(),
                expected_len: min_len.unwrap_or(measured),
            }),
        ))
    }

    #[staticmethod]
    fn buffer_length(value: &Bound<'_, PyAny>) -> PyResult<usize> {
        let _root = resolve_safe_buffer_root(value, "DynWin32.buffer_length()", false)?;
        let guard = PyBufferGuard::acquire(
            value,
            ffi::PyBUF_ND | ffi::PyBUF_STRIDES,
            "DynWin32.buffer_length()",
        )?;
        guard.validate_1d_contiguous_bytes("DynWin32.buffer_length()", MAX_BUFFER_BYTES, false)
    }

    #[staticmethod]
    fn allocate_buffer<'py>(
        py: Python<'py>,
        length: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, pyo3::types::PyByteArray>> {
        let len = parse_usize(length, "length")?;
        if len > MAX_BUFFER_BYTES {
            return Err(PyValueError::new_err(format!(
                "Win32 buffer length exceeds the {MAX_BUFFER_BYTES} byte safety limit"
            )));
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|_| PyMemoryError::new_err("Unable to allocate Win32 native buffer"))?;
        bytes.resize(len, 0);
        Ok(pyo3::types::PyByteArray::new(py, &bytes))
    }

    #[staticmethod]
    #[pyo3(signature = (value, actual_length = None))]
    fn copy_buffer<'py>(
        py: Python<'py>,
        value: &Bound<'_, PyAny>,
        actual_length: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let snapshot =
            snapshot_readonly_buffer(py, value, "DynWin32.copy_buffer()", MAX_BUFFER_BYTES)?;
        let len = match actual_length {
            Some(actual) => {
                let requested = parse_usize(actual, "actual_length")?;
                if requested > snapshot.len() {
                    return Err(PyValueError::new_err(
                        "Successful Win32 output length exceeds native buffer capacity",
                    ));
                }
                requested
            }
            None => snapshot.len(),
        };
        Ok(PyBytes::new(py, &snapshot.as_bytes()[..len]))
    }

    #[staticmethod]
    #[pyo3(signature = (value, nullable = false))]
    fn wide_string(
        py: Python<'_>,
        value: &Bound<'_, PyAny>,
        nullable: bool,
    ) -> PyResult<DynWin32Value> {
        let (val, owner) =
            encode_string_storage(py, value, nullable, true, false, "DynWin32.wide_string()")?;
        Ok(DynWin32Value::with_owner(val, owner))
    }

    #[staticmethod]
    #[pyo3(signature = (value, nullable = false))]
    fn ansi_string(
        py: Python<'_>,
        value: &Bound<'_, PyAny>,
        nullable: bool,
    ) -> PyResult<DynWin32Value> {
        let (val, owner) =
            encode_string_storage(py, value, nullable, false, false, "DynWin32.ansi_string()")?;
        Ok(DynWin32Value::with_owner(val, owner))
    }

    #[staticmethod]
    #[pyo3(signature = (value, nullable = false))]
    fn wide_multi_string(
        py: Python<'_>,
        value: &Bound<'_, PyAny>,
        nullable: bool,
    ) -> PyResult<DynWin32Value> {
        let (val, owner) = encode_string_storage(
            py,
            value,
            nullable,
            true,
            true,
            "DynWin32.wide_multi_string()",
        )?;
        Ok(DynWin32Value::with_owner(val, owner))
    }

    #[staticmethod]
    #[pyo3(signature = (value, nullable = false))]
    fn ansi_multi_string(
        py: Python<'_>,
        value: &Bound<'_, PyAny>,
        nullable: bool,
    ) -> PyResult<DynWin32Value> {
        let (val, owner) = encode_string_storage(
            py,
            value,
            nullable,
            false,
            true,
            "DynWin32.ansi_multi_string()",
        )?;
        Ok(DynWin32Value::with_owner(val, owner))
    }

    #[staticmethod]
    #[pyo3(signature = (value, nullable = false))]
    fn wide_string_pointer_pointer(
        py: Python<'_>,
        value: &Bound<'_, PyAny>,
        nullable: bool,
    ) -> PyResult<DynWin32Value> {
        encode_string_pointer_pointer(
            py,
            value,
            nullable,
            true,
            "DynWin32.wide_string_pointer_pointer()",
        )
    }

    #[staticmethod]
    #[pyo3(signature = (value, nullable = false))]
    fn ansi_string_pointer_pointer(
        py: Python<'_>,
        value: &Bound<'_, PyAny>,
        nullable: bool,
    ) -> PyResult<DynWin32Value> {
        encode_string_pointer_pointer(
            py,
            value,
            nullable,
            false,
            "DynWin32.ansi_string_pointer_pointer()",
        )
    }

    #[staticmethod]
    fn begin_connect_named_pipe(pipe: &DynWin32Resource) -> PyResult<DynWin32OverlappedOperation> {
        DynWin32OverlappedOperation::prepare_connect_named_pipe(pipe)
    }

    #[staticmethod]
    fn begin_read_directory_changes(
        directory: &DynWin32Resource,
        buffer: &Bound<'_, PyAny>,
        watch_subtree: &Bound<'_, PyAny>,
        notify_filter: &Bound<'_, PyAny>,
    ) -> PyResult<DynWin32OverlappedOperation> {
        DynWin32OverlappedOperation::prepare_read_directory_changes(
            directory,
            buffer,
            parse_bool_strict(watch_subtree, "watch_subtree")?,
            parse_u32(notify_filter, "notify_filter")?,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (file, buffer, offset = None))]
    fn begin_read_file(
        py: Python<'_>,
        file: &DynWin32Resource,
        buffer: &Bound<'_, PyAny>,
        offset: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<DynWin32OverlappedOperation> {
        let offset = offset
            .map(|v| parse_u64(v, "offset"))
            .transpose()?
            .unwrap_or(0);
        DynWin32OverlappedOperation::prepare(
            py,
            dynwinrt::win32::io::IoKind::Read,
            file,
            buffer,
            offset,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (file, buffer, offset = None))]
    fn begin_write_file(
        py: Python<'_>,
        file: &DynWin32Resource,
        buffer: &Bound<'_, PyAny>,
        offset: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<DynWin32OverlappedOperation> {
        let offset = offset
            .map(|v| parse_u64(v, "offset"))
            .transpose()?
            .unwrap_or(0);
        DynWin32OverlappedOperation::prepare(
            py,
            dynwinrt::win32::io::IoKind::Write,
            file,
            buffer,
            offset,
        )
    }

    #[staticmethod]
    fn to_int(py: Python<'_>, value: &DynWin32Value) -> PyResult<Py<PyAny>> {
        value.ensure_live()?;
        let obj: Py<PyAny> = match &*value.value {
            dynwinrt::win32::Value::Bool(v) => i32::from(*v).into_pyobject(py)?.into_any().unbind(),
            dynwinrt::win32::Value::I8(v) => (*v).into_pyobject(py)?.into_any().unbind(),
            dynwinrt::win32::Value::U8(v) => (*v).into_pyobject(py)?.into_any().unbind(),
            dynwinrt::win32::Value::I16(v) => (*v).into_pyobject(py)?.into_any().unbind(),
            dynwinrt::win32::Value::U16(v) => (*v).into_pyobject(py)?.into_any().unbind(),
            dynwinrt::win32::Value::I32(v) => (*v).into_pyobject(py)?.into_any().unbind(),
            dynwinrt::win32::Value::U32(v) => (*v).into_pyobject(py)?.into_any().unbind(),
            dynwinrt::win32::Value::I64(v) => (*v).into_pyobject(py)?.into_any().unbind(),
            dynwinrt::win32::Value::U64(v) => (*v).into_pyobject(py)?.into_any().unbind(),
            dynwinrt::win32::Value::FunctionPointer(v) => {
                (*v).into_pyobject(py)?.into_any().unbind()
            }
            dynwinrt::win32::Value::Handle(v) => (*v).into_pyobject(py)?.into_any().unbind(),
            dynwinrt::win32::Value::Resource(v) => v.raw().into_pyobject(py)?.into_any().unbind(),
            dynwinrt::win32::Value::Null => 0usize.into_pyobject(py)?.into_any().unbind(),
            _ => {
                return Err(PyTypeError::new_err(
                    "Win32 value is not an integer or handle",
                ));
            }
        };
        Ok(obj)
    }

    #[staticmethod]
    fn to_float(value: &DynWin32Value) -> PyResult<f64> {
        value.ensure_live()?;
        match &*value.value {
            dynwinrt::win32::Value::F32(v) => Ok(f64::from(*v)),
            dynwinrt::win32::Value::F64(v) => Ok(*v),
            _ => Err(PyTypeError::new_err(
                "Win32 value is not a floating-point number",
            )),
        }
    }

    #[staticmethod]
    fn to_bool(value: &DynWin32Value) -> PyResult<bool> {
        value.ensure_live()?;
        match &*value.value {
            dynwinrt::win32::Value::Bool(v) => Ok(*v),
            dynwinrt::win32::Value::U8(v) => Ok(*v != 0),
            _ => Err(PyTypeError::new_err("Win32 value is not a BOOL")),
        }
    }

    #[staticmethod]
    fn to_string_value(value: &DynWin32Value) -> PyResult<Option<String>> {
        value.ensure_live()?;
        match &*value.value {
            dynwinrt::win32::Value::String(text) => Ok(Some(text.clone())),
            dynwinrt::win32::Value::Null
            | dynwinrt::win32::Value::Discarded
            | dynwinrt::win32::Value::Unavailable => Ok(None),
            _ => Err(PyTypeError::new_err("Win32 value is not a string")),
        }
    }

    #[staticmethod]
    fn to_com_object(py: Python<'_>, value: &DynWin32Value) -> PyResult<Option<Py<DynComValue>>> {
        value.ensure_live()?;
        if matches!(&*value.value, dynwinrt::win32::Value::Null) {
            return Ok(None);
        }
        let owner = value
            .owner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match (&*value.value, owner.as_ref()) {
            (dynwinrt::win32::Value::ComObject, Some(Win32ValueOwner::Com(object))) => {
                Ok(Some(object.clone_ref(py)))
            }
            _ => Err(PyTypeError::new_err(
                "Win32 value is not an owned COM output",
            )),
        }
    }

    #[staticmethod]
    fn to_resource(value: &DynWin32Value) -> PyResult<Option<DynWin32Resource>> {
        value.ensure_live()?;
        if matches!(
            &*value.value,
            dynwinrt::win32::Value::Handle(0)
                | dynwinrt::win32::Value::Null
                | dynwinrt::win32::Value::Discarded
        ) {
            return Ok(None);
        }
        value
            .value
            .resource()
            .cloned()
            .map(DynWin32Resource::from_arc)
            .map(Some)
            .ok_or_else(|| PyTypeError::new_err("Win32 value is not an owned resource"))
    }

    #[staticmethod]
    fn to_resource_or_handle(py: Python<'_>, value: &DynWin32Value) -> PyResult<Py<PyAny>> {
        value.ensure_live()?;
        match &*value.value {
            dynwinrt::win32::Value::Resource(resource) => {
                Ok(Py::new(py, DynWin32Resource::from_arc(Arc::clone(resource)))?.into_any())
            }
            dynwinrt::win32::Value::Handle(0)
            | dynwinrt::win32::Value::Null
            | dynwinrt::win32::Value::Discarded => Ok(py.None()),
            dynwinrt::win32::Value::Handle(bits) => {
                Ok((*bits).into_pyobject(py)?.into_any().unbind())
            }
            _ => Err(PyTypeError::new_err(
                "Win32 value is not a resource or borrowed handle",
            )),
        }
    }

    #[staticmethod]
    fn is_unavailable(value: &DynWin32Value) -> bool {
        if value.cleared.load(Ordering::Acquire) {
            return true;
        }
        matches!(
            &*value.value,
            dynwinrt::win32::Value::Unavailable | dynwinrt::win32::Value::Discarded
        )
    }
}

// ======================================================================
// dynwinrt.win32.abi helpers (safe generated codegen plumbing)
// ======================================================================

#[pyfunction]
fn bind(py: Python<'_>, spec: &Bound<'_, PyAny>) -> PyResult<DynWin32Function> {
    DynWin32Function::bind_from_py(py, spec)
}

#[pyfunction]
fn assert_native_struct_layout(
    value: &Bound<'_, PyAny>,
    descriptor: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let raw_descriptor = descriptor_to_json_str(descriptor)?;
    let expected = AggregateDescriptor::cached(&raw_descriptor).map_err(map_win32_error)?;
    let actual = value.cast::<DynWin32NativeStruct>().map_err(|_| {
        PyTypeError::new_err(format!(
            "Expected a DynWin32NativeStruct for layout `{}`, got {}",
            expected.name(),
            value
                .get_type()
                .name()
                .map(|n| n.to_string())
                .unwrap_or_else(|_| "<unknown>".to_owned())
        ))
    })?;
    actual
        .get()
        .view
        .matches_descriptor(&raw_descriptor)
        .map_err(|_| {
            PyTypeError::new_err(format!(
                "Native struct layout mismatch: expected `{}`, received `{}`",
                expected.name(),
                actual.get().view.name()
            ))
        })?;
    Ok(())
}

#[pyfunction]
#[pyo3(signature = (value, descriptor, nullable = false))]
fn native_struct(
    value: Option<&DynWin32NativeStruct>,
    descriptor: &Bound<'_, PyAny>,
    nullable: bool,
) -> PyResult<DynWin32Value> {
    let raw_descriptor = descriptor_to_json_str(descriptor)?;
    let Some(value) = value else {
        return if nullable {
            Ok(DynWin32Value::plain(dynwinrt::win32::Value::Null))
        } else {
            Err(PyValueError::new_err(
                "native_struct(): None requires an explicitly nullable aggregate pointer",
            ))
        };
    };
    let matched = value.view.matches_descriptor(&raw_descriptor)?;
    if !value.view.is_subview() {
        return Ok(DynWin32Value::with_owner(
            dynwinrt::win32::Value::AggregatePointer(Arc::clone(&value.storage.backing)),
            Some(Win32ValueOwner::Aggregate(Arc::clone(value.storage_arc()))),
        ));
    }
    if value.storage.contains_pointers
        || value.view.contains_pointers()
        || !matched.pointer_layout().fields().is_empty()
    {
        return Err(PyTypeError::new_err(
            "native_struct(): pointer-bearing or owned-output sub-views are not supported",
        ));
    }
    Ok(DynWin32Value::with_owner(
        // Resolved from an active writable `NativeAggregateLease` inside `invoke_core`.
        dynwinrt::win32::Value::Pointer(ptr::null_mut()),
        Some(Win32ValueOwner::AggregateSubView {
            storage: Arc::clone(value.storage_arc()),
            base_offset: value.base_offset,
        }),
    ))
}

#[pyfunction]
fn native_struct_value(
    value: &DynWin32NativeStruct,
    descriptor: &Bound<'_, PyAny>,
) -> PyResult<DynWin32Value> {
    let raw_descriptor = descriptor_to_json_str(descriptor)?;
    let matched = value.view.matches_descriptor(&raw_descriptor)?;
    let layout = matched.by_value_layout().map_err(map_win32_error)?;
    let owner = if value.view.is_subview() {
        Win32ValueOwner::AggregateSubView {
            storage: Arc::clone(value.storage_arc()),
            base_offset: value.base_offset,
        }
    } else {
        Win32ValueOwner::Aggregate(Arc::clone(value.storage_arc()))
    };
    Ok(DynWin32Value::with_owner(
        dynwinrt::win32::Value::Aggregate {
            layout,
            // Populated from a locked `NativeAggregateLease` inside `invoke_core`.
            pointer: ptr::null_mut(),
        },
        Some(owner),
    ))
}

#[pyfunction]
fn to_native_struct(
    value: &DynWin32Value,
    descriptor: &Bound<'_, PyAny>,
) -> PyResult<DynWin32NativeStruct> {
    value.ensure_live()?;
    let raw_descriptor = descriptor_to_json_str(descriptor)?;
    let dynwinrt::win32::Value::OwnedAggregate { layout, bytes } = &*value.value else {
        return Err(PyTypeError::new_err(
            "Win32 value is not an owned native aggregate",
        ));
    };
    if layout.identity() != raw_descriptor {
        return Err(PyTypeError::new_err(
            "native aggregate return identity mismatch",
        ));
    }
    let parsed = AggregateDescriptor::cached(&raw_descriptor).map_err(map_win32_error)?;
    let storage = NativeAggregateStorage::from_descriptor(&parsed, Some(bytes))?;
    Ok(DynWin32NativeStruct::from_root(parsed, storage))
}

#[pyfunction]
fn validate_aggregate_descriptor(descriptor: &Bound<'_, PyAny>) -> PyResult<String> {
    let raw = descriptor_to_json_str(descriptor)?;
    let parsed = AggregateDescriptor::cached(&raw).map_err(map_win32_error)?;
    Ok(parsed.raw_descriptor().to_owned())
}

#[pyfunction]
fn host_architecture() -> PyResult<&'static str> {
    descriptor::host_architecture().map_err(map_win32_error)
}

// ======================================================================
// DynWin32Unsafe (manual unsafe escape hatch — dynwinrt.win32.unsafe ONLY!)
// ======================================================================

/// Strictly manual unsafe flat Win32 escape hatch (`dynwinrt.win32.unsafe`).
///
/// Safe generated Win32 bindings and `dynwinrt.win32` NEVER import this class.
#[pyclass(frozen, module = "dynwinrt.win32.unsafe")]
pub(crate) struct DynWin32Unsafe;

#[pymethods]
impl DynWin32Unsafe {
    #[staticmethod]
    fn bind_unsafe(py: Python<'_>, spec: &Bound<'_, PyAny>) -> PyResult<DynWin32Function> {
        DynWin32Function::bind_from_py(py, spec)
    }

    #[staticmethod]
    fn raw_pointer(value: &Bound<'_, PyAny>) -> PyResult<DynWin32Value> {
        if value.is_none() {
            return Ok(DynWin32Value::plain(dynwinrt::win32::Value::Null));
        }
        if value.is_instance_of::<PyBool>() {
            return Err(PyTypeError::new_err(
                "DynWin32Unsafe.raw_pointer(): expected int, buffer, or None (not bool)",
            ));
        }
        if unsafe { ffi::PyIndex_Check(value.as_ptr()) } != 0 {
            let bits = parse_usize(value, "DynWin32Unsafe.raw_pointer()")?;
            return Ok(DynWin32Value::plain(dynwinrt::win32::Value::Pointer(
                bits as *mut c_void,
            )));
        }
        let guard = PyBufferGuard::acquire(
            value,
            ffi::PyBUF_ND | ffi::PyBUF_STRIDES,
            "DynWin32Unsafe.raw_pointer()",
        )?;
        let _len = guard.validate_1d_contiguous_bytes(
            "DynWin32Unsafe.raw_pointer()",
            MAX_BUFFER_BYTES,
            false,
        )?;
        Ok(DynWin32Value::with_owner(
            dynwinrt::win32::Value::Pointer(ptr::null_mut()),
            Some(Win32ValueOwner::UnsafeBuffer {
                buffer: value.clone().unbind(),
            }),
        ))
    }

    #[staticmethod]
    fn pointer_address(py: Python<'_>, value: &DynWin32Value) -> PyResult<usize> {
        value.ensure_live()?;
        enum AddrSource {
            Buffer(Py<PyAny>, bool),
            SubView(Arc<NativeAggregateStorage>, usize),
            None,
        }
        let source = {
            let guard = value
                .owner
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match guard.as_ref() {
                Some(Win32ValueOwner::WritableBuffer { buffer, .. }) => {
                    AddrSource::Buffer(buffer.clone_ref(py), true)
                }
                Some(Win32ValueOwner::UnsafeBuffer { buffer }) => {
                    AddrSource::Buffer(buffer.clone_ref(py), false)
                }
                Some(Win32ValueOwner::AggregateSubView {
                    storage,
                    base_offset,
                    ..
                }) if matches!(&*value.value, dynwinrt::win32::Value::Pointer(_)) => {
                    AddrSource::SubView(Arc::clone(storage), *base_offset)
                }
                _ => AddrSource::None,
            }
        };
        if let AddrSource::SubView(storage, base_offset) = source {
            let lease = storage.backing.lease();
            return Ok(unsafe { lease.as_ptr().cast::<u8>().add(base_offset) } as usize);
        }
        if let AddrSource::Buffer(buffer, writable) = source {
            let bound = buffer.bind(py);
            if writable {
                let _root =
                    resolve_safe_buffer_root(bound, "DynWin32Unsafe.pointer_address()", true)?;
                let guard = PyBufferGuard::acquire(
                    bound,
                    ffi::PyBUF_WRITABLE | ffi::PyBUF_ND | ffi::PyBUF_STRIDES,
                    "DynWin32Unsafe.pointer_address()",
                )?;
                let _ = guard.validate_1d_contiguous_bytes(
                    "DynWin32Unsafe.pointer_address()",
                    MAX_BUFFER_BYTES,
                    true,
                )?;
                return Ok(guard.buf_ptr() as usize);
            }
            let (ptr, _len, _guard) = pin_any_buffer(bound, "DynWin32Unsafe.pointer_address()")?;
            return Ok(ptr as usize);
        }
        match &*value.value {
            dynwinrt::win32::Value::Pointer(pointer) => Ok(*pointer as usize),
            dynwinrt::win32::Value::AggregatePointer(buffer) => {
                Ok(buffer.lease().as_ptr() as usize)
            }
            dynwinrt::win32::Value::Null => Ok(0),
            _ => Err(PyTypeError::new_err(
                "DynWin32Unsafe.pointer_address(): value is not a data pointer",
            )),
        }
    }

    /// Manually adopts legacy raw aggregate result fields after an external
    /// native call. Caller must prove native writes completed and every owned
    /// handle field transfers exclusive ownership with its declared cleanup.
    #[staticmethod]
    fn mark_legacy(
        value: &DynWin32NativeStruct,
        descriptor: &Bound<'_, PyAny>,
        succeeded: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let raw_descriptor = descriptor_to_json_str(descriptor)?;
        let succeeded = parse_bool_strict(succeeded, "succeeded")?;
        let _ = value.require_root("mark_legacy")?;
        let _ = value.view.matches_descriptor(&raw_descriptor)?;
        let _guard = value
            .storage_arc()
            .acquire_exclusive_guard(value.view.name(), "mark_legacy on")?;
        unsafe { value.storage.backing.mark_legacy(succeeded) }.map_err(map_win32_error)
    }

    /// Initializes the optional Extended MAPI utility subsystem (`mapi32.dll`).
    /// Requires a configured MAPI provider matching the process architecture.
    #[staticmethod]
    fn initialize_mapi_utilities(py: Python<'_>) -> PyResult<DynWin32SubsystemContext> {
        DynWin32SubsystemContext::initialize_kind(py, SubsystemKind::MapiUtilities)
    }
}

// ======================================================================
// Private submodule registration (`dynwinrt.dynwinrt._win32`)
// ======================================================================

pub(crate) fn register_win32_submodule(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let m = PyModule::new(py, "_win32")?;

    m.add_class::<DynWin32>()?;
    m.add_class::<DynWin32Unsafe>()?;
    crate::win32_callback::register(&m)?;
    m.add_class::<DynWin32Resource>()?;
    m.add_class::<DynWin32SelectedBitmap>()?;
    m.add_class::<DynWin32BitmapBgra>()?;
    m.add_class::<DynWin32NativeStruct>()?;
    m.add_class::<DynWin32Value>()?;
    m.add_class::<DynWin32Function>()?;
    m.add_class::<DynWin32CallResult>()?;
    m.add_class::<DynWin32SubsystemContext>()?;
    m.add_class::<crate::win32_message_window::MessageWindow>()?;

    m.add_function(wrap_pyfunction!(load_icon_from_file, &m)?)?;
    m.add_function(wrap_pyfunction!(read_clipboard_text, &m)?)?;
    m.add_function(wrap_pyfunction!(protect_data, &m)?)?;
    m.add_function(wrap_pyfunction!(unprotect_data, &m)?)?;
    m.add_function(wrap_pyfunction!(write_clipboard_text, &m)?)?;
    m.add_function(wrap_pyfunction!(clear_clipboard, &m)?)?;
    m.add_function(wrap_pyfunction!(init_winsock, &m)?)?;
    m.add_function(wrap_pyfunction!(init_gdi_plus, &m)?)?;
    m.add_function(wrap_pyfunction!(init_media_foundation, &m)?)?;
    m.add_function(wrap_pyfunction!(require_subsystem, &m)?)?;
    m.add_function(wrap_pyfunction!(bind, &m)?)?;
    m.add_function(wrap_pyfunction!(assert_native_struct_layout, &m)?)?;
    m.add_function(wrap_pyfunction!(native_struct, &m)?)?;
    m.add_function(wrap_pyfunction!(native_struct_value, &m)?)?;
    m.add_function(wrap_pyfunction!(to_native_struct, &m)?)?;
    m.add_function(wrap_pyfunction!(validate_aggregate_descriptor, &m)?)?;
    m.add_function(wrap_pyfunction!(host_architecture, &m)?)?;

    register_error_types(&m)?;
    register_io_types(&m)?;

    parent.add_submodule(&m)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discarded_and_unavailable_value_conversions_fail_closed() {
        Python::initialize();
        Python::attach(|py| {
            let null = DynWin32Value::plain(dynwinrt::win32::Value::Null);
            assert!(DynWin32::to_com_object(py, &null).unwrap().is_none());
            let orphan = DynWin32Value::plain(dynwinrt::win32::Value::ComObject);
            assert!(DynWin32::to_com_object(py, &orphan).is_err());
            assert!(DynWin32::to_int(py, &orphan).is_err());
            let discarded = DynWin32Value::plain(dynwinrt::win32::Value::Discarded);
            assert!(DynWin32::is_unavailable(&discarded));
            assert!(DynWin32::to_resource(&discarded).unwrap().is_none());
            assert!(
                DynWin32::to_resource_or_handle(py, &discarded)
                    .unwrap()
                    .is_none(py)
            );

            let unavailable = DynWin32Value::plain(dynwinrt::win32::Value::Unavailable);
            assert!(DynWin32::is_unavailable(&unavailable));
            assert!(DynWin32::to_resource(&unavailable).is_err());
            assert!(DynWin32::to_resource_or_handle(py, &unavailable).is_err());

            let integer = DynWin32Value::plain(dynwinrt::win32::Value::I32(42));
            assert!(!DynWin32::is_unavailable(&integer));
            assert_eq!(
                DynWin32::to_int(py, &integer)
                    .unwrap()
                    .extract::<i32>(py)
                    .unwrap(),
                42
            );
            assert!(DynWin32::to_resource(&integer).is_err());
            assert!(DynWin32::to_bool(&integer).is_err());
            assert!(DynWin32::to_float(&integer).is_err());
        });
    }

    #[test]
    fn closed_spec_parser_rejects_unknown_keys_and_duplicate_aliases() {
        Python::initialize();
        Python::attach(|py| {
            let bad_unknown = PyDict::new(py);
            bad_unknown.set_item("dll", "kernel32.dll").unwrap();
            bad_unknown
                .set_item("entry_point", "GetCurrentProcessId")
                .unwrap();
            bad_unknown.set_item("bogusKey", true).unwrap();
            let err = parse_py_function_spec(bad_unknown.as_any()).unwrap_err();
            assert!(err.is_instance_of::<PyValueError>(py));
            assert!(err.to_string().contains("bogusKey"));

            let bad_dup = PyDict::new(py);
            bad_dup.set_item("dll", "kernel32.dll").unwrap();
            bad_dup
                .set_item("entryPoint", "GetCurrentProcessId")
                .unwrap();
            bad_dup
                .set_item("entry_point", "GetCurrentProcessId")
                .unwrap();
            let err = parse_py_function_spec(bad_dup.as_any()).unwrap_err();
            assert!(err.is_instance_of::<PyValueError>(py));
            assert!(err.to_string().contains("Duplicate"));
        });
    }

    #[test]
    fn aggregate_owner_pruning_preserves_readonly_inputs_and_handles_partial_prepare() {
        let ptr_size = size_of::<usize>();
        let blob_desc = format!(
            r#"{{"name":"Test.CountedBlob","kind":"struct","outputFields":["cbData","pbData"],"x86":{{"size":8,"alignment":4,"fields":[{{"name":"cbData","offset":0,"count":1,"type":{{"kind":"u32"}}}},{{"name":"pbData","offset":4,"count":1,"type":{{"kind":"pointer","cleanup":"localFree"}}}}]}},"x64":{{"size":16,"alignment":8,"fields":[{{"name":"cbData","offset":0,"count":1,"type":{{"kind":"u32"}}}},{{"name":"pbData","offset":8,"count":1,"type":{{"kind":"pointer","cleanup":"localFree"}}}}]}},"arm64":{{"size":16,"alignment":8,"fields":[{{"name":"cbData","offset":0,"count":1,"type":{{"kind":"u32"}}}},{{"name":"pbData","offset":8,"count":1,"type":{{"kind":"pointer","cleanup":"localFree"}}}}]}}}}"#
        );
        let parsed = AggregateDescriptor::cached(&blob_desc).unwrap();
        let pb_offset = parsed.field("pbData").unwrap().offset;

        // 1. Read-only input blob retains its owner when core does not prepare it,
        //    whereas an output blob prepared by core retires its stale input owner.
        let input_storage = NativeAggregateStorage::from_descriptor(&parsed, None).unwrap();
        let owned_in = Arc::new(Win32OwnedBytes::Snapshot(
            AlignedSnapshot::from_slice(b"keep-me-alive").unwrap(),
        ));
        let in_bits = owned_in.as_ptr() as usize;
        parsed
            .write_counted_buffer_bits(&input_storage.backing, "pbData", "cbData", in_bits, 13)
            .unwrap();
        let in_epoch = input_storage.backing.current_clear_epoch();
        input_storage
            .owners
            .lock()
            .unwrap()
            .insert(pb_offset, (in_epoch, Arc::clone(&owned_in)));

        // Pruning without core prepare keeps input owner intact.
        input_storage.prune_cleared_owners();
        assert_eq!(input_storage.owners.lock().unwrap().len(), 1);
        assert_eq!(Arc::strong_count(&owned_in), 2);

        // Core prepare() zeroes output fields, advancing clear epoch -> prunes owner.
        input_storage.backing.prepare().unwrap();
        input_storage.prune_cleared_owners();
        assert!(input_storage.owners.lock().unwrap().is_empty());
        assert_eq!(Arc::strong_count(&owned_in), 1);

        // Re-writing after prepare records the new epoch so later prune is a no-op.
        let owned_reused = Arc::new(Win32OwnedBytes::Snapshot(
            AlignedSnapshot::from_slice(b"reused").unwrap(),
        ));
        parsed
            .write_counted_buffer_bits(
                &input_storage.backing,
                "pbData",
                "cbData",
                owned_reused.as_ptr() as usize,
                6,
            )
            .unwrap();
        let post_epoch = input_storage.backing.current_clear_epoch();
        assert!(post_epoch > in_epoch);
        input_storage
            .owners
            .lock()
            .unwrap()
            .insert(pb_offset, (post_epoch, Arc::clone(&owned_reused)));
        input_storage.prune_cleared_owners();
        assert_eq!(input_storage.owners.lock().unwrap().len(), 1);

        // 2. Partial-prepare failure retires ONLY fields actually zeroed by core.
        let partial_arch = format!(
            r#"{{"size":{},"alignment":{ptr_size},"fields":[{{"name":"badHandle","offset":0,"count":1,"type":{{"kind":"handle","cleanup":"closeHandle"}}}},{{"name":"outPtr","offset":{ptr_size},"count":1,"type":{{"kind":"pointer"}}}},{{"name":"inPtr","offset":{},"count":1,"type":{{"kind":"pointer"}}}}]}}"#,
            ptr_size * 3,
            ptr_size * 2
        );
        let partial_desc = format!(
            r#"{{"name":"Test.PartialFail","kind":"struct","outputFields":["badHandle","outPtr"],"x86":{partial_arch},"x64":{partial_arch},"arm64":{partial_arch}}}"#
        );
        let partial_parsed = AggregateDescriptor::cached(&partial_desc).unwrap();
        let partial_storage =
            NativeAggregateStorage::from_descriptor(&partial_parsed, None).unwrap();
        // Write an invalid non-zero handle at offset 0 and adopt via mark_legacy so
        // prepare()'s CloseHandle fails on field 0 while field 1 (outPtr) IS zeroed.
        let bogus_handle: usize = 0xDEAD_BEE0;
        partial_storage
            .backing
            .write(0, &bogus_handle.to_le_bytes())
            .unwrap();
        unsafe { partial_storage.backing.mark_legacy(true) }.unwrap();

        let out_owner = Arc::new(Win32OwnedBytes::Snapshot(
            AlignedSnapshot::from_slice(b"out-stale").unwrap(),
        ));
        let in_owner = Arc::new(Win32OwnedBytes::Snapshot(
            AlignedSnapshot::from_slice(b"in-retained").unwrap(),
        ));
        let ep = partial_storage.backing.current_clear_epoch();
        {
            let mut map = partial_storage.owners.lock().unwrap();
            map.insert(ptr_size, (ep, Arc::clone(&out_owner)));
            map.insert(ptr_size * 2, (ep, Arc::clone(&in_owner)));
        }
        assert!(partial_storage.backing.prepare().is_err());
        partial_storage.prune_cleared_owners();
        let remaining = partial_storage.owners.lock().unwrap();
        assert!(
            !remaining.contains_key(&ptr_size),
            "zeroed output field owner must be retired even on partial-prepare error"
        );
        assert!(
            remaining.contains_key(&(ptr_size * 2)),
            "non-output input pointer owner must remain retained"
        );
    }
}
