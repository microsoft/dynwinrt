// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::ffi::c_void;
use libffi::middle::{Arg, arg};
use windows_core::{HRESULT, Interface};

use crate::{
    abi::{AbiType, AbiValue},
    native_call::{MethodReturn, NativeCallValue, Parameter, output_error},
    value::WinRTValue,
};

struct NativeStructStorage {
    ptr: std::ptr::NonNull<u8>,
    allocation_ptr: std::ptr::NonNull<u8>,
    allocation: std::alloc::Layout,
    size: usize,
}

struct NativeUnionStorage {
    ptr: std::ptr::NonNull<u8>,
    allocation_ptr: std::ptr::NonNull<u8>,
    allocation: std::alloc::Layout,
    size: usize,
}

#[cfg(test)]
const NATIVE_AGGREGATE_GUARD_SIZE: usize = 16;
#[cfg(not(test))]
const NATIVE_AGGREGATE_GUARD_SIZE: usize = 0;
#[cfg(test)]
const NATIVE_AGGREGATE_PREFIX_CANARY: u8 = 0xA5;
#[cfg(test)]
const NATIVE_AGGREGATE_SUFFIX_CANARY: u8 = 0x5A;

struct BstrCallValue {
    raw: *const u16,
}

impl BstrCallValue {
    fn new(value: Option<&str>) -> windows_core::Result<Self> {
        let Some(value) = value else {
            return Ok(Self {
                raw: std::ptr::null_mut(),
            });
        };
        const STACK_UTF16_CAP: usize = 256;
        let mut stack_buf = [0u16; STACK_UTF16_CAP];
        let mut heap_buf = Vec::new();
        let utf16: &[u16] = if value.len() <= STACK_UTF16_CAP {
            let mut len = 0usize;
            for unit in value.encode_utf16() {
                stack_buf[len] = unit;
                len += 1;
            }
            &stack_buf[..len]
        } else {
            let mut len = 0usize;
            let mut iter = value.encode_utf16();
            while len < STACK_UTF16_CAP {
                match iter.next() {
                    Some(unit) => {
                        stack_buf[len] = unit;
                        len += 1;
                    }
                    None => break,
                }
            }
            if let Some(next_unit) = iter.next() {
                heap_buf.reserve(len + 1 + iter.size_hint().0);
                heap_buf.extend_from_slice(&stack_buf[..len]);
                heap_buf.push(next_unit);
                heap_buf.extend(iter);
                heap_buf.as_slice()
            } else {
                &stack_buf[..len]
            }
        };
        let value = unsafe { windows::Win32::Foundation::SysAllocStringLen(Some(utf16)) };
        let raw = value.into_raw();
        if raw.is_null() {
            return Err(windows_core::Error::from_hresult(windows_core::HRESULT(
                0x8007000Eu32 as i32,
            )));
        }
        #[cfg(test)]
        if !raw.is_null() {
            BSTR_TEST_ALLOCS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(Self { raw })
    }

    fn as_raw(&self) -> *const u16 {
        self.raw
    }

    fn as_mut_ptr(&mut self) -> *mut *const u16 {
        &mut self.raw
    }

    fn take(&mut self) -> *const u16 {
        std::mem::replace(&mut self.raw, std::ptr::null())
    }
}

impl Drop for BstrCallValue {
    fn drop(&mut self) {
        if self.raw.is_null() {
            return;
        }
        #[cfg(test)]
        BSTR_TEST_FREES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        drop(unsafe { windows_core::BSTR::from_raw(self.take()) });
    }
}

#[cfg(test)]
static BSTR_TEST_ALLOCS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
static BSTR_TEST_FREES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
static BSTR_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn bstr_test_lock() -> std::sync::MutexGuard<'static, ()> {
    BSTR_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

#[cfg(test)]
pub(crate) fn reset_bstr_test_counts() {
    BSTR_TEST_ALLOCS.store(0, std::sync::atomic::Ordering::Relaxed);
    BSTR_TEST_FREES.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn bstr_test_counts() -> (usize, usize) {
    (
        BSTR_TEST_ALLOCS.load(std::sync::atomic::Ordering::Relaxed),
        BSTR_TEST_FREES.load(std::sync::atomic::Ordering::Relaxed),
    )
}

impl NativeUnionStorage {
    fn zeroed(layout: &crate::com::NativeUnionLayout) -> windows_core::Result<Self> {
        #[cfg(target_arch = "x86_64")]
        let alignment = layout.alignment().max(16);
        #[cfg(not(target_arch = "x86_64"))]
        let alignment = layout.alignment();
        let allocation_size = layout
            .size()
            .checked_add(NATIVE_AGGREGATE_GUARD_SIZE.saturating_mul(2))
            .ok_or_else(|| {
                windows_core::Error::new(
                    windows_core::HRESULT(0x80070057u32 as i32),
                    "invalid native union allocation size",
                )
            })?;
        let allocation =
            std::alloc::Layout::from_size_align(allocation_size, alignment).map_err(|_| {
                windows_core::Error::new(
                    windows_core::HRESULT(0x80070057u32 as i32),
                    "invalid native union allocation layout",
                )
            })?;
        let allocation_ptr = unsafe { std::alloc::alloc_zeroed(allocation) };
        let allocation_ptr = std::ptr::NonNull::new(allocation_ptr).ok_or_else(|| {
            windows_core::Error::new(
                windows_core::HRESULT(0x8007000Eu32 as i32),
                "native union allocation failed",
            )
        })?;
        let ptr = unsafe {
            std::ptr::NonNull::new_unchecked(
                allocation_ptr.as_ptr().add(NATIVE_AGGREGATE_GUARD_SIZE),
            )
        };
        let storage = Self {
            ptr,
            allocation_ptr,
            allocation,
            size: layout.size(),
        };
        storage.initialize_canaries();
        Ok(storage)
    }

    fn from_value(value: &crate::com::NativeUnionValue) -> windows_core::Result<Self> {
        let layout = value.layout();
        let storage = Self::zeroed(layout)?;
        unsafe {
            std::ptr::copy_nonoverlapping(
                value.bytes().as_ptr(),
                storage.ptr.as_ptr(),
                value.bytes().len(),
            );
        }
        Ok(storage)
    }

    fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }

    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.size) }
    }

    fn as_ret(&mut self) -> libffi::middle::Ret<'_> {
        let bytes = unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.size) };
        libffi::middle::Ret::new(bytes)
    }

    fn to_vec(&self) -> Vec<u8> {
        self.as_slice().to_vec()
    }

    fn initialize_canaries(&self) {
        #[cfg(test)]
        unsafe {
            std::ptr::write_bytes(
                self.allocation_ptr.as_ptr(),
                NATIVE_AGGREGATE_PREFIX_CANARY,
                NATIVE_AGGREGATE_GUARD_SIZE,
            );
            std::ptr::write_bytes(
                self.ptr.as_ptr().add(self.size),
                NATIVE_AGGREGATE_SUFFIX_CANARY,
                NATIVE_AGGREGATE_GUARD_SIZE,
            );
        }
    }

    fn validate_canaries(&self) -> windows_core::Result<()> {
        #[cfg(test)]
        {
            let prefix = unsafe {
                std::slice::from_raw_parts(
                    self.allocation_ptr.as_ptr(),
                    NATIVE_AGGREGATE_GUARD_SIZE,
                )
            };
            let suffix = unsafe {
                std::slice::from_raw_parts(
                    self.ptr.as_ptr().add(self.size),
                    NATIVE_AGGREGATE_GUARD_SIZE,
                )
            };
            if prefix
                .iter()
                .any(|byte| *byte != NATIVE_AGGREGATE_PREFIX_CANARY)
                || suffix
                    .iter()
                    .any(|byte| *byte != NATIVE_AGGREGATE_SUFFIX_CANARY)
            {
                return Err(windows_core::Error::new(
                    windows_core::HRESULT(0x80004005u32 as i32),
                    "native union return storage canary was modified",
                ));
            }
        }
        Ok(())
    }
}

impl Drop for NativeUnionStorage {
    fn drop(&mut self) {
        unsafe { std::alloc::dealloc(self.allocation_ptr.as_ptr(), self.allocation) };
    }
}

impl NativeStructStorage {
    fn zeroed(layout: &crate::com::NativeStructLayout) -> windows_core::Result<Self> {
        #[cfg(target_arch = "x86_64")]
        let alignment = layout.alignment().max(16);
        #[cfg(not(target_arch = "x86_64"))]
        let alignment = layout.alignment();
        let allocation_size = layout
            .size()
            .checked_add(NATIVE_AGGREGATE_GUARD_SIZE.saturating_mul(2))
            .ok_or_else(|| {
                windows_core::Error::new(
                    windows_core::HRESULT(0x80070057u32 as i32),
                    "invalid native struct allocation size",
                )
            })?;
        let allocation =
            std::alloc::Layout::from_size_align(allocation_size, alignment).map_err(|_| {
                windows_core::Error::new(
                    windows_core::HRESULT(0x80070057u32 as i32),
                    "invalid native struct allocation layout",
                )
            })?;
        let allocation_ptr = unsafe { std::alloc::alloc_zeroed(allocation) };
        let allocation_ptr = std::ptr::NonNull::new(allocation_ptr).ok_or_else(|| {
            windows_core::Error::new(
                windows_core::HRESULT(0x8007000Eu32 as i32),
                "native struct allocation failed",
            )
        })?;
        let ptr = unsafe {
            std::ptr::NonNull::new_unchecked(
                allocation_ptr.as_ptr().add(NATIVE_AGGREGATE_GUARD_SIZE),
            )
        };
        let storage = Self {
            ptr,
            allocation_ptr,
            allocation,
            size: layout.size(),
        };
        storage.initialize_canaries();
        Ok(storage)
    }

    fn from_bytes(
        layout: &crate::com::NativeStructLayout,
        bytes: &[u8],
    ) -> windows_core::Result<Self> {
        if bytes.len() != layout.size() {
            return Err(windows_core::Error::new(
                windows_core::HRESULT(0x80070057u32 as i32),
                "native struct byte length does not match its layout",
            ));
        }
        let storage = Self::zeroed(layout)?;
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), storage.ptr.as_ptr(), bytes.len());
        }
        Ok(storage)
    }

    fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }

    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    fn as_slice(&self) -> &[u8] {
        // Safety: this storage uniquely owns an initialized allocation of
        // exactly `allocation.size()` bytes.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.size) }
    }

    fn as_ret(&mut self) -> libffi::middle::Ret<'_> {
        // Safety: this storage uniquely owns an allocation of exactly
        // `allocation.size()` initialized bytes for the duration of the call.
        let bytes = unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.size) };
        libffi::middle::Ret::new(bytes)
    }

    fn to_vec(&self) -> Vec<u8> {
        self.as_slice().to_vec()
    }

    fn initialize_canaries(&self) {
        #[cfg(test)]
        unsafe {
            std::ptr::write_bytes(
                self.allocation_ptr.as_ptr(),
                NATIVE_AGGREGATE_PREFIX_CANARY,
                NATIVE_AGGREGATE_GUARD_SIZE,
            );
            std::ptr::write_bytes(
                self.ptr.as_ptr().add(self.size),
                NATIVE_AGGREGATE_SUFFIX_CANARY,
                NATIVE_AGGREGATE_GUARD_SIZE,
            );
        }
    }

    fn validate_canaries(&self) -> windows_core::Result<()> {
        #[cfg(test)]
        {
            let prefix = unsafe {
                std::slice::from_raw_parts(
                    self.allocation_ptr.as_ptr(),
                    NATIVE_AGGREGATE_GUARD_SIZE,
                )
            };
            let suffix = unsafe {
                std::slice::from_raw_parts(
                    self.ptr.as_ptr().add(self.size),
                    NATIVE_AGGREGATE_GUARD_SIZE,
                )
            };
            if prefix
                .iter()
                .any(|byte| *byte != NATIVE_AGGREGATE_PREFIX_CANARY)
                || suffix
                    .iter()
                    .any(|byte| *byte != NATIVE_AGGREGATE_SUFFIX_CANARY)
            {
                return Err(windows_core::Error::new(
                    windows_core::HRESULT(0x80004005u32 as i32),
                    "native struct return storage canary was modified",
                ));
            }
        }
        Ok(())
    }
}

impl Drop for NativeStructStorage {
    fn drop(&mut self) {
        unsafe { std::alloc::dealloc(self.allocation_ptr.as_ptr(), self.allocation) };
    }
}

pub(crate) trait ArgumentList {
    fn get_value(&self, index: usize) -> &WinRTValue;

    fn get_bstr(&self, _index: usize) -> Option<&crate::com::BstrValue> {
        None
    }

    fn get_native_struct(&self, _index: usize) -> Option<&crate::com::NativeStructValue> {
        None
    }

    fn get_native_union(&self, _index: usize) -> Option<&crate::com::NativeUnionValue> {
        None
    }

    fn get_variant(&self, _index: usize) -> Option<&crate::com::VariantValue> {
        None
    }

    fn get_safe_array(&self, _index: usize) -> Option<&crate::com::SafeArrayValue> {
        None
    }

    fn get_prop_variant(&self, _index: usize) -> Option<&crate::com::PropVariantValue> {
        None
    }

    fn get_dispatch_params(&self, _index: usize) -> Option<&crate::com::DispatchParamsValue> {
        None
    }

    fn get_format_etc(&self, _index: usize) -> Option<&crate::com::FormatEtcValue> {
        None
    }

    fn get_stg_medium(&self, _index: usize) -> Option<&crate::com::StgMediumValue> {
        None
    }

    fn get_audio_format(&self, _index: usize) -> Option<&crate::com::AudioFormatValue> {
        None
    }
}

impl ArgumentList for [WinRTValue] {
    fn get_value(&self, index: usize) -> &WinRTValue {
        &self[index]
    }
}

pub fn get_vtable_function_ptr(obj: *mut c_void, method_index: usize) -> *mut c_void {
    unsafe {
        let vtable_ptr = *(obj as *const *const *mut c_void);
        *vtable_ptr.add(method_index)
    }
}

/// Execute an already prepared flat native ABI without a COM receiver.
pub(crate) unsafe fn call_native_function(
    cif: &libffi::middle::Cif,
    function: *mut c_void,
    args: &[Arg<'_>],
    return_type: Option<AbiType>,
) -> Option<AbiValue> {
    use libffi::middle::CodePtr;

    match return_type {
        None => {
            unsafe { cif.call::<()>(CodePtr(function), args) };
            None
        }
        Some(AbiType::Bool) => Some(AbiValue::Bool(unsafe { cif.call(CodePtr(function), args) })),
        Some(AbiType::I8) => Some(AbiValue::I8(unsafe { cif.call(CodePtr(function), args) })),
        Some(AbiType::U8) => Some(AbiValue::U8(unsafe { cif.call(CodePtr(function), args) })),
        Some(AbiType::I16) => Some(AbiValue::I16(unsafe { cif.call(CodePtr(function), args) })),
        Some(AbiType::U16) => Some(AbiValue::U16(unsafe { cif.call(CodePtr(function), args) })),
        Some(AbiType::I32) => Some(AbiValue::I32(unsafe { cif.call(CodePtr(function), args) })),
        Some(AbiType::U32) => Some(AbiValue::U32(unsafe { cif.call(CodePtr(function), args) })),
        Some(AbiType::I64) => Some(AbiValue::I64(unsafe { cif.call(CodePtr(function), args) })),
        Some(AbiType::U64) => Some(AbiValue::U64(unsafe { cif.call(CodePtr(function), args) })),
        Some(AbiType::F32) => Some(AbiValue::F32(unsafe { cif.call(CodePtr(function), args) })),
        Some(AbiType::F64) => Some(AbiValue::F64(unsafe { cif.call(CodePtr(function), args) })),
        Some(AbiType::Guid) => Some(AbiValue::Guid(unsafe { cif.call(CodePtr(function), args) })),
        Some(AbiType::Ptr) => Some(AbiValue::Pointer(unsafe {
            cif.call(CodePtr(function), args)
        })),
    }
}

#[inline]
unsafe fn call_vtable_0<R>(vtable_index: usize, obj: *mut c_void) -> R {
    let method_ptr = get_vtable_function_ptr(obj, vtable_index);
    let method: unsafe extern "system" fn(*mut c_void) -> R =
        unsafe { std::mem::transmute(method_ptr) };
    unsafe { method(obj) }
}

#[inline]
unsafe fn call_vtable_1<T1, R>(vtable_index: usize, obj: *mut c_void, x1: T1) -> R {
    let method_ptr = get_vtable_function_ptr(obj, vtable_index);
    let method: unsafe extern "system" fn(*mut c_void, T1) -> R =
        unsafe { std::mem::transmute(method_ptr) };
    unsafe { method(obj, x1) }
}

#[inline]
unsafe fn call_vtable_2<T1, T2, R>(vtable_index: usize, obj: *mut c_void, x1: T1, x2: T2) -> R {
    let method_ptr = get_vtable_function_ptr(obj, vtable_index);
    let method: unsafe extern "system" fn(*mut c_void, T1, T2) -> R =
        unsafe { std::mem::transmute(method_ptr) };
    unsafe { method(obj, x1, x2) }
}

#[inline]
unsafe fn call_vtable_3<T1, T2, T3, R>(
    vtable_index: usize,
    obj: *mut c_void,
    x1: T1,
    x2: T2,
    x3: T3,
) -> R {
    let method_ptr = get_vtable_function_ptr(obj, vtable_index);
    let method: unsafe extern "system" fn(*mut c_void, T1, T2, T3) -> R =
        unsafe { std::mem::transmute(method_ptr) };
    unsafe { method(obj, x1, x2, x3) }
}

#[inline]
unsafe fn call_vtable_4<T1, T2, T3, T4, R>(
    vtable_index: usize,
    obj: *mut c_void,
    x1: T1,
    x2: T2,
    x3: T3,
    x4: T4,
) -> R {
    let method_ptr = get_vtable_function_ptr(obj, vtable_index);
    let method: unsafe extern "system" fn(*mut c_void, T1, T2, T3, T4) -> R =
        unsafe { std::mem::transmute(method_ptr) };
    unsafe { method(obj, x1, x2, x3, x4) }
}

pub fn call_winrt_method_0(vtable_index: usize, obj: *mut c_void) -> HRESULT {
    unsafe { call_vtable_0(vtable_index, obj) }
}

pub fn call_winrt_method_1<T1>(vtable_index: usize, obj: *mut c_void, x1: T1) -> HRESULT {
    unsafe { call_vtable_1(vtable_index, obj, x1) }
}

pub fn call_winrt_method_2<T1, T2>(
    vtable_index: usize,
    obj: *mut c_void,
    x1: T1,
    x2: T2,
) -> HRESULT {
    unsafe { call_vtable_2(vtable_index, obj, x1, x2) }
}

/// Dispatch a scalar/pointer/HSTRING WinRTValue through a closure that receives the raw ABI value.
/// Used by direct 1-in call helpers to avoid repeating the same match arms.
macro_rules! dispatch_scalar {
    ($in_val:expr, $call:expr) => {
        match $in_val {
            WinRTValue::Bool(v) => $call(u8::from(*v)),
            WinRTValue::I8(v) => $call(*v),
            WinRTValue::U8(v) => $call(*v),
            WinRTValue::I16(v) => $call(*v),
            WinRTValue::U16(v) => $call(*v),
            WinRTValue::I32(v) => $call(*v),
            WinRTValue::HResult(v) => $call(v.0),
            WinRTValue::Enum {
                value: v,
                type_handle,
            } => {
                if type_handle.underlying_kind() == crate::TypeKind::U32 {
                    $call(*v as u32)
                } else {
                    $call(*v)
                }
            }
            WinRTValue::U32(v) => $call(*v),
            WinRTValue::I64(v) => $call(*v),
            WinRTValue::U64(v) => $call(*v),
            WinRTValue::F32(v) => $call(*v),
            WinRTValue::F64(v) => $call(*v),
            WinRTValue::HString(s) => {
                $call(unsafe { std::mem::transmute_copy::<windows_core::HSTRING, *mut c_void>(s) })
            }
            WinRTValue::Object(o) => $call(o.as_raw()),
            WinRTValue::Null => $call(std::ptr::null_mut::<c_void>()),
            WinRTValue::RawPtr(p) => $call(*p),
            WinRTValue::Guid(g) => $call(*g),
            _ => panic!("dispatch_scalar: unsupported type {:?}", $in_val),
        }
    };
}

/// Compact ABI class for multi-argument direct calls (avoids N-way monomorphization blowup
/// while keeping exact register/stack passing on x64, ARM64, and x86 stdcall).
#[derive(Clone, Copy)]
enum DirectArg {
    Word(*mut c_void),
    F32(f32),
    F64(f64),
}

#[inline]
fn direct_arg(val: &WinRTValue) -> DirectArg {
    match val {
        WinRTValue::Bool(v) => DirectArg::Word(std::ptr::without_provenance_mut(usize::from(*v))),
        WinRTValue::I8(v) => {
            DirectArg::Word(std::ptr::without_provenance_mut(*v as isize as usize))
        }
        WinRTValue::U8(v) => DirectArg::Word(std::ptr::without_provenance_mut(usize::from(*v))),
        WinRTValue::I16(v) => {
            DirectArg::Word(std::ptr::without_provenance_mut(*v as isize as usize))
        }
        WinRTValue::U16(v) => DirectArg::Word(std::ptr::without_provenance_mut(usize::from(*v))),
        WinRTValue::I32(v) => {
            DirectArg::Word(std::ptr::without_provenance_mut(*v as isize as usize))
        }
        WinRTValue::U32(v) => DirectArg::Word(std::ptr::without_provenance_mut(*v as usize)),
        WinRTValue::HResult(v) => {
            DirectArg::Word(std::ptr::without_provenance_mut(v.0 as isize as usize))
        }
        WinRTValue::Enum { value, type_handle } => {
            let bits = if type_handle.underlying_kind() == crate::TypeKind::U32 {
                (*value as u32) as usize
            } else {
                *value as isize as usize
            };
            DirectArg::Word(std::ptr::without_provenance_mut(bits))
        }
        #[cfg(target_pointer_width = "64")]
        WinRTValue::I64(v) => DirectArg::Word(std::ptr::without_provenance_mut(*v as usize)),
        #[cfg(target_pointer_width = "64")]
        WinRTValue::U64(v) => DirectArg::Word(std::ptr::without_provenance_mut(*v as usize)),
        WinRTValue::F32(v) => DirectArg::F32(*v),
        WinRTValue::F64(v) => DirectArg::F64(*v),
        WinRTValue::HString(s) => DirectArg::Word(unsafe {
            std::mem::transmute_copy::<windows_core::HSTRING, *mut c_void>(s)
        }),
        WinRTValue::Object(o) => DirectArg::Word(o.as_raw()),
        WinRTValue::Null => DirectArg::Word(std::ptr::null_mut()),
        WinRTValue::RawPtr(p) => DirectArg::Word(*p),
        _ => panic!("direct_arg: unsupported type {:?}", val),
    }
}

#[inline]
fn direct_word(val: &WinRTValue) -> *mut c_void {
    match direct_arg(val) {
        DirectArg::Word(w) => w,
        _ => panic!("direct_word: expected word-class argument, got {:?}", val),
    }
}

#[inline]
unsafe fn call_2in_r<R>(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    a2: &WinRTValue,
) -> R {
    match (direct_arg(a1), direct_arg(a2)) {
        (DirectArg::Word(x1), DirectArg::Word(x2)) => unsafe {
            call_vtable_2(vtable_index, obj, x1, x2)
        },
        (DirectArg::Word(x1), DirectArg::F32(x2)) => unsafe {
            call_vtable_2(vtable_index, obj, x1, x2)
        },
        (DirectArg::Word(x1), DirectArg::F64(x2)) => unsafe {
            call_vtable_2(vtable_index, obj, x1, x2)
        },
        (DirectArg::F32(x1), DirectArg::Word(x2)) => unsafe {
            call_vtable_2(vtable_index, obj, x1, x2)
        },
        (DirectArg::F32(x1), DirectArg::F32(x2)) => unsafe {
            call_vtable_2(vtable_index, obj, x1, x2)
        },
        (DirectArg::F32(x1), DirectArg::F64(x2)) => unsafe {
            call_vtable_2(vtable_index, obj, x1, x2)
        },
        (DirectArg::F64(x1), DirectArg::Word(x2)) => unsafe {
            call_vtable_2(vtable_index, obj, x1, x2)
        },
        (DirectArg::F64(x1), DirectArg::F32(x2)) => unsafe {
            call_vtable_2(vtable_index, obj, x1, x2)
        },
        (DirectArg::F64(x1), DirectArg::F64(x2)) => unsafe {
            call_vtable_2(vtable_index, obj, x1, x2)
        },
    }
}

#[inline]
unsafe fn call_2in_1out_r<R>(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    a2: &WinRTValue,
    out_ptr: *mut c_void,
) -> R {
    match (direct_arg(a1), direct_arg(a2)) {
        (DirectArg::Word(x1), DirectArg::Word(x2)) => unsafe {
            call_vtable_3(vtable_index, obj, x1, x2, out_ptr)
        },
        (DirectArg::Word(x1), DirectArg::F32(x2)) => unsafe {
            call_vtable_3(vtable_index, obj, x1, x2, out_ptr)
        },
        (DirectArg::Word(x1), DirectArg::F64(x2)) => unsafe {
            call_vtable_3(vtable_index, obj, x1, x2, out_ptr)
        },
        (DirectArg::F32(x1), DirectArg::Word(x2)) => unsafe {
            call_vtable_3(vtable_index, obj, x1, x2, out_ptr)
        },
        (DirectArg::F32(x1), DirectArg::F32(x2)) => unsafe {
            call_vtable_3(vtable_index, obj, x1, x2, out_ptr)
        },
        (DirectArg::F32(x1), DirectArg::F64(x2)) => unsafe {
            call_vtable_3(vtable_index, obj, x1, x2, out_ptr)
        },
        (DirectArg::F64(x1), DirectArg::Word(x2)) => unsafe {
            call_vtable_3(vtable_index, obj, x1, x2, out_ptr)
        },
        (DirectArg::F64(x1), DirectArg::F32(x2)) => unsafe {
            call_vtable_3(vtable_index, obj, x1, x2, out_ptr)
        },
        (DirectArg::F64(x1), DirectArg::F64(x2)) => unsafe {
            call_vtable_3(vtable_index, obj, x1, x2, out_ptr)
        },
    }
}

macro_rules! dispatch_direct_arg {
    ($arg:expr, $call:expr) => {
        match $arg {
            DirectArg::Word(v) => $call(v),
            DirectArg::F32(v) => $call(v),
            DirectArg::F64(v) => $call(v),
        }
    };
}

#[inline]
unsafe fn call_3in_r<R>(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    a2: &WinRTValue,
    a3: &WinRTValue,
) -> R {
    dispatch_direct_arg!(direct_arg(a1), |x1| {
        dispatch_direct_arg!(direct_arg(a2), |x2| {
            dispatch_direct_arg!(direct_arg(a3), |x3| unsafe {
                call_vtable_3(vtable_index, obj, x1, x2, x3)
            })
        })
    })
}

#[inline]
unsafe fn call_3in_1out_r<R>(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    a2: &WinRTValue,
    a3: &WinRTValue,
    out_ptr: *mut c_void,
) -> R {
    dispatch_direct_arg!(direct_arg(a1), |x1| {
        dispatch_direct_arg!(direct_arg(a2), |x2| {
            dispatch_direct_arg!(direct_arg(a3), |x3| unsafe {
                call_vtable_4(vtable_index, obj, x1, x2, x3, out_ptr)
            })
        })
    })
}

/// Direct call for 1-in + 0-out (setter).
pub fn call_1in(vtable_index: usize, obj: *mut c_void, in_val: &WinRTValue) -> HRESULT {
    dispatch_scalar!(in_val, |v| call_winrt_method_1(vtable_index, obj, v))
}

/// Direct call for 1-in + 1-out.
pub fn call_1in_1out(
    vtable_index: usize,
    obj: *mut c_void,
    in_val: &WinRTValue,
    out_ptr: *mut c_void,
) -> HRESULT {
    dispatch_scalar!(in_val, |v| call_winrt_method_2(
        vtable_index,
        obj,
        v,
        out_ptr
    ))
}

/// Direct call for 2-in + 0-out returning HRESULT.
#[inline]
pub(crate) fn call_2in(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    a2: &WinRTValue,
) -> HRESULT {
    unsafe { call_2in_r(vtable_index, obj, a1, a2) }
}

/// Direct call for 2-in + 1-out returning HRESULT.
#[inline]
pub(crate) fn call_2in_1out(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    a2: &WinRTValue,
    out_ptr: *mut c_void,
) -> HRESULT {
    unsafe { call_2in_1out_r(vtable_index, obj, a1, a2, out_ptr) }
}

/// Direct call for 3-in + 0-out returning HRESULT.
#[inline]
pub(crate) fn call_3in(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    a2: &WinRTValue,
    a3: &WinRTValue,
) -> HRESULT {
    unsafe { call_3in_r(vtable_index, obj, a1, a2, a3) }
}

/// Direct call for 3-in + 1-out returning HRESULT.
#[inline]
pub(crate) fn call_3in_1out(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    a2: &WinRTValue,
    a3: &WinRTValue,
    out_ptr: *mut c_void,
) -> HRESULT {
    unsafe { call_3in_1out_r(vtable_index, obj, a1, a2, a3, out_ptr) }
}

#[inline]
pub(crate) fn call_0in_void(vtable_index: usize, obj: *mut c_void) {
    unsafe { call_vtable_0::<()>(vtable_index, obj) }
}

#[inline]
pub(crate) fn call_0in_1out_void(vtable_index: usize, obj: *mut c_void, out_ptr: *mut c_void) {
    unsafe { call_vtable_1::<*mut c_void, ()>(vtable_index, obj, out_ptr) }
}

#[inline]
pub(crate) fn call_1in_void(vtable_index: usize, obj: *mut c_void, a1: &WinRTValue) {
    dispatch_scalar!(a1, |v| unsafe {
        call_vtable_1::<_, ()>(vtable_index, obj, v)
    })
}

#[inline]
pub(crate) fn call_1in_1out_void(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    out_ptr: *mut c_void,
) {
    dispatch_scalar!(a1, |v| unsafe {
        call_vtable_2::<_, *mut c_void, ()>(vtable_index, obj, v, out_ptr)
    })
}

#[inline]
pub(crate) fn call_2in_void(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    a2: &WinRTValue,
) {
    unsafe { call_2in_r::<()>(vtable_index, obj, a1, a2) }
}

#[inline]
pub(crate) fn call_2in_1out_void(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    a2: &WinRTValue,
    out_ptr: *mut c_void,
) {
    unsafe { call_2in_1out_r::<()>(vtable_index, obj, a1, a2, out_ptr) }
}

#[inline]
pub(crate) fn call_3in_void(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    a2: &WinRTValue,
    a3: &WinRTValue,
) {
    unsafe { call_3in_r::<()>(vtable_index, obj, a1, a2, a3) }
}

#[inline]
pub(crate) fn call_3in_1out_void(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    a2: &WinRTValue,
    a3: &WinRTValue,
    out_ptr: *mut c_void,
) {
    unsafe { call_3in_1out_r::<()>(vtable_index, obj, a1, a2, a3, out_ptr) }
}

#[inline]
pub(crate) fn call_0in_value(
    vtable_index: usize,
    obj: *mut c_void,
    return_type: AbiType,
) -> AbiValue {
    macro_rules! go {
        ($r:ty) => {
            unsafe { call_vtable_0::<$r>(vtable_index, obj) }
        };
    }
    match return_type {
        AbiType::Bool => AbiValue::Bool(go!(u8)),
        AbiType::I8 => AbiValue::I8(go!(i8)),
        AbiType::U8 => AbiValue::U8(go!(u8)),
        AbiType::I16 => AbiValue::I16(go!(i16)),
        AbiType::U16 => AbiValue::U16(go!(u16)),
        AbiType::I32 => AbiValue::I32(go!(i32)),
        AbiType::U32 => AbiValue::U32(go!(u32)),
        AbiType::I64 => AbiValue::I64(go!(i64)),
        AbiType::U64 => AbiValue::U64(go!(u64)),
        AbiType::F32 => AbiValue::F32(go!(f32)),
        AbiType::F64 => AbiValue::F64(go!(f64)),
        AbiType::Ptr => AbiValue::Pointer(go!(*mut c_void)),
        AbiType::Guid => panic!("call_0in_value: GUID return must use libffi"),
    }
}

#[inline]
pub(crate) fn call_0in_1out_value(
    vtable_index: usize,
    obj: *mut c_void,
    out_ptr: *mut c_void,
    return_type: AbiType,
) -> AbiValue {
    macro_rules! go {
        ($r:ty) => {
            unsafe { call_vtable_1::<*mut c_void, $r>(vtable_index, obj, out_ptr) }
        };
    }
    match return_type {
        AbiType::Bool => AbiValue::Bool(go!(u8)),
        AbiType::I8 => AbiValue::I8(go!(i8)),
        AbiType::U8 => AbiValue::U8(go!(u8)),
        AbiType::I16 => AbiValue::I16(go!(i16)),
        AbiType::U16 => AbiValue::U16(go!(u16)),
        AbiType::I32 => AbiValue::I32(go!(i32)),
        AbiType::U32 => AbiValue::U32(go!(u32)),
        AbiType::I64 => AbiValue::I64(go!(i64)),
        AbiType::U64 => AbiValue::U64(go!(u64)),
        AbiType::F32 => AbiValue::F32(go!(f32)),
        AbiType::F64 => AbiValue::F64(go!(f64)),
        AbiType::Ptr => AbiValue::Pointer(go!(*mut c_void)),
        AbiType::Guid => panic!("call_0in_1out_value: GUID return must use libffi"),
    }
}

#[inline]
pub(crate) fn call_1in_value(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    return_type: AbiType,
) -> AbiValue {
    dispatch_direct_arg!(direct_arg(a1), |x1| {
        macro_rules! go {
            ($r:ty) => {
                unsafe { call_vtable_1::<_, $r>(vtable_index, obj, x1) }
            };
        }
        match return_type {
            AbiType::Bool => AbiValue::Bool(go!(u8)),
            AbiType::I8 => AbiValue::I8(go!(i8)),
            AbiType::U8 => AbiValue::U8(go!(u8)),
            AbiType::I16 => AbiValue::I16(go!(i16)),
            AbiType::U16 => AbiValue::U16(go!(u16)),
            AbiType::I32 => AbiValue::I32(go!(i32)),
            AbiType::U32 => AbiValue::U32(go!(u32)),
            AbiType::I64 => AbiValue::I64(go!(i64)),
            AbiType::U64 => AbiValue::U64(go!(u64)),
            AbiType::F32 => AbiValue::F32(go!(f32)),
            AbiType::F64 => AbiValue::F64(go!(f64)),
            AbiType::Ptr => AbiValue::Pointer(go!(*mut c_void)),
            AbiType::Guid => panic!("call_1in_value: GUID return must use libffi"),
        }
    })
}

#[inline]
pub(crate) fn call_1in_1out_value(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    out_ptr: *mut c_void,
    return_type: AbiType,
) -> AbiValue {
    dispatch_direct_arg!(direct_arg(a1), |x1| {
        macro_rules! go {
            ($r:ty) => {
                unsafe { call_vtable_2::<_, *mut c_void, $r>(vtable_index, obj, x1, out_ptr) }
            };
        }
        match return_type {
            AbiType::Bool => AbiValue::Bool(go!(u8)),
            AbiType::I8 => AbiValue::I8(go!(i8)),
            AbiType::U8 => AbiValue::U8(go!(u8)),
            AbiType::I16 => AbiValue::I16(go!(i16)),
            AbiType::U16 => AbiValue::U16(go!(u16)),
            AbiType::I32 => AbiValue::I32(go!(i32)),
            AbiType::U32 => AbiValue::U32(go!(u32)),
            AbiType::I64 => AbiValue::I64(go!(i64)),
            AbiType::U64 => AbiValue::U64(go!(u64)),
            AbiType::F32 => AbiValue::F32(go!(f32)),
            AbiType::F64 => AbiValue::F64(go!(f64)),
            AbiType::Ptr => AbiValue::Pointer(go!(*mut c_void)),
            AbiType::Guid => panic!("call_1in_1out_value: GUID return must use libffi"),
        }
    })
}

#[inline]
pub(crate) fn call_2in_word_value(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    a2: &WinRTValue,
    return_type: AbiType,
) -> AbiValue {
    let x1 = direct_word(a1);
    let x2 = direct_word(a2);
    macro_rules! go {
        ($r:ty) => {
            unsafe { call_vtable_2::<*mut c_void, *mut c_void, $r>(vtable_index, obj, x1, x2) }
        };
    }
    match return_type {
        AbiType::Bool => AbiValue::Bool(go!(u8)),
        AbiType::I8 => AbiValue::I8(go!(i8)),
        AbiType::U8 => AbiValue::U8(go!(u8)),
        AbiType::I16 => AbiValue::I16(go!(i16)),
        AbiType::U16 => AbiValue::U16(go!(u16)),
        AbiType::I32 => AbiValue::I32(go!(i32)),
        AbiType::U32 => AbiValue::U32(go!(u32)),
        AbiType::I64 => AbiValue::I64(go!(i64)),
        AbiType::U64 => AbiValue::U64(go!(u64)),
        AbiType::F32 => AbiValue::F32(go!(f32)),
        AbiType::F64 => AbiValue::F64(go!(f64)),
        AbiType::Ptr => AbiValue::Pointer(go!(*mut c_void)),
        AbiType::Guid => panic!("call_2in_word_value: GUID return must use libffi"),
    }
}

#[inline]
pub(crate) fn call_2in_word_1out_value(
    vtable_index: usize,
    obj: *mut c_void,
    a1: &WinRTValue,
    a2: &WinRTValue,
    out_ptr: *mut c_void,
    return_type: AbiType,
) -> AbiValue {
    let x1 = direct_word(a1);
    let x2 = direct_word(a2);
    macro_rules! go {
        ($r:ty) => {
            unsafe {
                call_vtable_3::<*mut c_void, *mut c_void, *mut c_void, $r>(
                    vtable_index,
                    obj,
                    x1,
                    x2,
                    out_ptr,
                )
            }
        };
    }
    match return_type {
        AbiType::Bool => AbiValue::Bool(go!(u8)),
        AbiType::I8 => AbiValue::I8(go!(i8)),
        AbiType::U8 => AbiValue::U8(go!(u8)),
        AbiType::I16 => AbiValue::I16(go!(i16)),
        AbiType::U16 => AbiValue::U16(go!(u16)),
        AbiType::I32 => AbiValue::I32(go!(i32)),
        AbiType::U32 => AbiValue::U32(go!(u32)),
        AbiType::I64 => AbiValue::I64(go!(i64)),
        AbiType::U64 => AbiValue::U64(go!(u64)),
        AbiType::F32 => AbiValue::F32(go!(f32)),
        AbiType::F64 => AbiValue::F64(go!(f64)),
        AbiType::Ptr => AbiValue::Pointer(go!(*mut c_void)),
        AbiType::Guid => panic!("call_2in_word_1out_value: GUID return must use libffi"),
    }
}

/// Direct call for 1 scalar in + FillArray out.
/// fn(this, val, u32 capacity, *mut u8 items) -> HRESULT
pub fn call_fill_array_1in(
    fptr: *mut c_void,
    obj: *mut c_void,
    in_val: &WinRTValue,
    capacity: u32,
    buffer: *mut u8,
) -> HRESULT {
    dispatch_scalar!(in_val, |v| unsafe {
        let method: unsafe extern "system" fn(*mut c_void, _, u32, *mut u8) -> HRESULT =
            std::mem::transmute(fptr);
        method(obj, v, capacity, buffer)
    })
}

use crate::metadata_table::TypeHandle;

/// Stable heap storage for array in-param data.
/// Borrows contiguous ABI bytes directly or owns a serialized fallback buffer for the FFI call.
struct ArrayInSlot<'a> {
    length: u32,
    data_ptr: *const u8,
    _buffer: std::borrow::Cow<'a, [u8]>,
}

/// Stable heap storage for array out-param data (callee writes into these fields).
struct ArrayOutSlot {
    length: u32,
    data_ptr: *mut c_void,
    element_type: TypeHandle,
}

impl Drop for ArrayOutSlot {
    fn drop(&mut self) {
        // Release elements + free callee-allocated buffer if ownership was not
        // transferred to ArrayData, without reading/normalizing blittable bytes.
        if !self.data_ptr.is_null() {
            unsafe {
                crate::array::free_cotaskmem_buffer(
                    &self.element_type,
                    self.data_ptr,
                    self.length as usize,
                );
            }
            self.data_ptr = std::ptr::null_mut();
        }
    }
}

/// Stable heap storage for FillArray out-param data (caller-allocated via CoTaskMemAlloc).
struct FillArraySlot {
    capacity: u32,
    buffer_ptr: *mut u8, // CoTaskMemAlloc'd
    element_type: TypeHandle,
}

impl Drop for FillArraySlot {
    fn drop(&mut self) {
        // Release elements + free buffer if ownership was not transferred to ArrayData.
        // Buffer was zero-initialized before the call, so null slots are safe to release,
        // and strictly-blittable buffers are freed directly without reading/normalizing.
        if !self.buffer_ptr.is_null() {
            unsafe {
                crate::array::free_cotaskmem_buffer(
                    &self.element_type,
                    self.buffer_ptr as *mut c_void,
                    self.capacity as usize,
                );
            }
            self.buffer_ptr = std::ptr::null_mut();
        }
    }
}

fn input_abi_value(value: &WinRTValue) -> windows_core::Result<AbiValue> {
    let value = match value {
        WinRTValue::Bool(value) => AbiValue::Bool(u8::from(*value)),
        WinRTValue::I8(value) => AbiValue::I8(*value),
        WinRTValue::U8(value) => AbiValue::U8(*value),
        WinRTValue::I16(value) => AbiValue::I16(*value),
        WinRTValue::U16(value) => AbiValue::U16(*value),
        WinRTValue::I32(value) => AbiValue::I32(*value),
        WinRTValue::U32(value) => AbiValue::U32(*value),
        WinRTValue::I64(value) => AbiValue::I64(*value),
        WinRTValue::U64(value) => AbiValue::U64(*value),
        WinRTValue::F32(value) => AbiValue::F32(*value),
        WinRTValue::F64(value) => AbiValue::F64(*value),
        WinRTValue::HResult(value) => AbiValue::I32(value.0),
        WinRTValue::Enum { value, type_handle } => {
            if type_handle.underlying_kind() == crate::TypeKind::U32 {
                AbiValue::U32(*value as u32)
            } else {
                AbiValue::I32(*value)
            }
        }
        WinRTValue::RawPtr(value) => AbiValue::Pointer(*value),
        WinRTValue::Null => AbiValue::Pointer(std::ptr::null_mut()),
        _ => {
            return Err(windows_core::Error::new(
                windows_core::HRESULT(0x80070057u32 as i32),
                "unsupported in/out argument value",
            ));
        }
    };
    Ok(value)
}

const INLINE_OUT_SLOTS: usize = 4;
const INLINE_FFI_ARGS: usize = 8;

/// Unified storage for a single dynamic `[out]` / `[in, out]` / `FillArray` / `ReceiveArray` slot.
///
/// All hot WinRT/COM outputs (scalars, inline `ValueTypeData`, `GUID`, arrays, `BSTR`, `Variant`,
/// `PropVariant`, `SafeArray`) live directly inside `OutSlot` without extra heap indirection.
/// Rare large COM automation structs are boxed to keep `size_of::<OutSlot>()` compact.
enum OutSlot {
    Empty,
    OptionalSkipped,
    Scalar(AbiValue),
    Struct(crate::metadata_table::ValueTypeData),
    Guid(windows_core::GUID),
    FillArray(FillArraySlot),
    ReceiveArray(ArrayOutSlot),
    Bstr(BstrCallValue),
    NativeStruct(NativeStructStorage),
    NativeStructPointer(Option<NativeStructStorage>),
    NativeUnion(NativeUnionStorage),
    Variant(crate::com::VariantValue),
    SafeArray(crate::com::automation::SafeArrayOutput),
    PropVariant(crate::com::PropVariantValue),
    ExcepInfo(Box<crate::com::automation::ExcepInfoOutput>),
    ExcepInfoReady(crate::com::ExcepInfoValue),
    StatStg(Box<crate::com::StatStgOutput>),
    FormatEtc(Box<crate::com::FormatEtcOutput>),
    StgMedium(Box<crate::com::StgMediumStorage>),
    AudioFormat(Box<crate::com::AudioFormatOutput>),
}

/// Move-stable storage for all output slots of a dynamic call.
///
/// Inline on the stack for `out_count <= 4`, pre-allocated `Box<[OutSlot]>` for `out_count > 4`.
/// Never resized or moved after Phase 1a populates all slots, so raw pointers derived from
/// `as_mut_slice()` in Phase 1a-ptrs remain valid across `cif.call(...)` even for inline
/// `ValueTypeData` structs!
enum OutStorage {
    Inline {
        slots: [OutSlot; INLINE_OUT_SLOTS],
        len: usize,
    },
    Heap(Box<[OutSlot]>),
}

impl OutStorage {
    #[inline]
    fn with_len(len: usize) -> Self {
        if len <= INLINE_OUT_SLOTS {
            Self::Inline {
                slots: [const { OutSlot::Empty }; INLINE_OUT_SLOTS],
                len,
            }
        } else {
            let mut vec = Vec::with_capacity(len);
            vec.resize_with(len, || OutSlot::Empty);
            Self::Heap(vec.into_boxed_slice())
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [OutSlot] {
        match self {
            Self::Inline { slots, len } => &mut slots[..*len],
            Self::Heap(slots) => slots,
        }
    }
}

/// Stable lvalues passed to `libffi::middle::arg(...)` in Phase 2.
///
/// Keeping FFI pointer lvalues in a separate array from `OutStorage` guarantees that Phase 2
/// never creates shared `&OutSlot` references over storage that `cif.call` will mutate through
/// raw pointers (strictly sound under Stacked Borrows / Tree Borrows).
#[derive(Clone, Copy)]
enum OutArgPtr {
    Single(*mut c_void),
    ReceiveArray {
        len_ptr: *mut u32,
        data_ptr: *mut *mut c_void,
    },
    FillArray {
        capacity: u32,
        buffer_ptr: *mut u8,
    },
}

enum OutArgStorage {
    Inline {
        slots: [OutArgPtr; INLINE_OUT_SLOTS],
        len: usize,
    },
    Heap(Box<[OutArgPtr]>),
}

impl OutArgStorage {
    #[inline]
    fn with_len(len: usize) -> Self {
        if len <= INLINE_OUT_SLOTS {
            Self::Inline {
                slots: [OutArgPtr::Single(std::ptr::null_mut()); INLINE_OUT_SLOTS],
                len,
            }
        } else {
            Self::Heap(vec![OutArgPtr::Single(std::ptr::null_mut()); len].into_boxed_slice())
        }
    }

    #[inline]
    fn as_slice(&self) -> &[OutArgPtr] {
        match self {
            Self::Inline { slots, len } => &slots[..*len],
            Self::Heap(slots) => slots,
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [OutArgPtr] {
        match self {
            Self::Inline { slots, len } => &mut slots[..*len],
            Self::Heap(slots) => slots,
        }
    }
}

/// Inline stack storage for up to 8 libffi arguments, spilling to `Vec` only for larger signatures.
enum InlineFfiArgs<'a> {
    Inline {
        data: [std::mem::MaybeUninit<Arg<'a>>; INLINE_FFI_ARGS],
        len: usize,
    },
    Heap(Vec<Arg<'a>>),
}

impl<'a> InlineFfiArgs<'a> {
    #[inline]
    fn with_capacity(cap: usize) -> Self {
        if cap <= INLINE_FFI_ARGS {
            Self::Inline {
                data: [const { std::mem::MaybeUninit::uninit() }; INLINE_FFI_ARGS],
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
                if *len < INLINE_FFI_ARGS {
                    data[*len].write(value);
                    *len += 1;
                } else {
                    let mut heap = Vec::with_capacity(INLINE_FFI_ARGS * 2);
                    for slot in &data[..*len] {
                        // Safety: `data[..*len]` were initialized and `Arg` is a raw pointer wrapper (`!Drop`).
                        heap.push(unsafe { slot.as_ptr().read() });
                    }
                    heap.push(value);
                    *self = Self::Heap(heap);
                }
            }
            Self::Heap(vec) => vec.push(value),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[Arg<'a>] {
        match self {
            Self::Inline { data, len } => {
                // Safety: `data[..*len]` are initialized `Arg<'a>` values.
                unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<Arg<'a>>(), *len) }
            }
            Self::Heap(vec) => vec.as_slice(),
        }
    }
}

fn cleanup_failed_outputs(parameters: &[Parameter], out_slots: &mut [OutSlot]) {
    for parameter in parameters.iter().filter(|parameter| parameter.is_out()) {
        let Some(OutSlot::Scalar(AbiValue::Pointer(ptr))) =
            out_slots.get_mut(parameter.value_index)
        else {
            continue;
        };
        unsafe { parameter.cleanup_failed_pointer(*ptr) };
        *ptr = std::ptr::null_mut();
    }
}

pub(crate) struct CapturedHResultCall {
    pub(crate) hresult: HRESULT,
    pub(crate) outputs: Vec<Option<NativeCallValue>>,
    pub(crate) finalization_error: Option<windows_core::Error>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputMode {
    Many,
    Single,
}

enum DynamicCallOutcome {
    Values(Vec<NativeCallValue>),
    Single(Option<NativeCallValue>),
    Captured(CapturedHResultCall),
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn call_method_dynamic<A, F>(
    vtable_index: usize,
    obj: *mut c_void,
    parameters: &[Parameter],
    args: &A,
    out_count: usize,
    return_kind: &MethodReturn,
    cif: &libffi::middle::Cif,
    com_error_info: bool,
    mark_dispatched: F,
) -> windows_core::Result<Vec<NativeCallValue>>
where
    A: ArgumentList + ?Sized,
    F: FnOnce() -> windows_core::Result<()>,
{
    match call_method_dynamic_impl(
        vtable_index,
        obj,
        parameters,
        args,
        out_count,
        return_kind,
        cif,
        com_error_info,
        OutputMode::Many,
        mark_dispatched,
    )? {
        DynamicCallOutcome::Values(values) => Ok(values),
        DynamicCallOutcome::Single(_) | DynamicCallOutcome::Captured(_) => {
            Err(windows_core::Error::new(
                windows_core::HRESULT(0x80070057u32 as i32),
                "captured HRESULT calls require the dedicated COM invocation path",
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn call_method_dynamic_single<A, F>(
    vtable_index: usize,
    obj: *mut c_void,
    parameters: &[Parameter],
    args: &A,
    out_count: usize,
    return_kind: &MethodReturn,
    cif: &libffi::middle::Cif,
    com_error_info: bool,
    mark_dispatched: F,
) -> windows_core::Result<Option<NativeCallValue>>
where
    A: ArgumentList + ?Sized,
    F: FnOnce() -> windows_core::Result<()>,
{
    match call_method_dynamic_impl(
        vtable_index,
        obj,
        parameters,
        args,
        out_count,
        return_kind,
        cif,
        com_error_info,
        OutputMode::Single,
        mark_dispatched,
    )? {
        DynamicCallOutcome::Single(value) => Ok(value),
        DynamicCallOutcome::Values(_) | DynamicCallOutcome::Captured(_) => {
            Err(windows_core::Error::new(
                windows_core::HRESULT(0x80070057u32 as i32),
                "single-output call reached incompatible outcome",
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn call_method_dynamic_captured<A: ArgumentList + ?Sized, F>(
    vtable_index: usize,
    obj: *mut c_void,
    parameters: &[Parameter],
    args: &A,
    out_count: usize,
    return_kind: &MethodReturn,
    cif: &libffi::middle::Cif,
    before_dispatch: F,
) -> windows_core::Result<CapturedHResultCall>
where
    F: FnOnce() -> windows_core::Result<()>,
{
    match call_method_dynamic_impl(
        vtable_index,
        obj,
        parameters,
        args,
        out_count,
        return_kind,
        cif,
        true,
        OutputMode::Many,
        before_dispatch,
    )? {
        DynamicCallOutcome::Captured(call) => Ok(call),
        DynamicCallOutcome::Values(_) | DynamicCallOutcome::Single(_) => {
            Err(windows_core::Error::new(
                windows_core::HRESULT(0x80070057u32 as i32),
                "method does not use the captured HRESULT convention",
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn call_method_dynamic_impl<A, F>(
    vtable_index: usize,
    obj: *mut c_void,
    parameters: &[Parameter],
    args: &A,
    out_count: usize,
    return_kind: &MethodReturn,
    cif: &libffi::middle::Cif,
    com_error_info: bool,
    output_mode: OutputMode,
    mark_dispatched: F,
) -> windows_core::Result<DynamicCallOutcome>
where
    A: ArgumentList + ?Sized,
    F: FnOnce() -> windows_core::Result<()>,
{
    use libffi::middle::CodePtr;

    let fptr = get_vtable_function_ptr(obj, vtable_index);
    let mut out_slots = OutStorage::with_len(out_count);
    let mut out_args = OutArgStorage::with_len(out_count);

    let mut has_excep_info_out = false;
    let mut extra_ffi_slots = 0usize;

    // Phase 1a: Construct and store every output slot in its final non-moving location
    // BEFORE taking any raw pointer to slot storage.
    {
        let slots = out_slots.as_mut_slice();
        for p in parameters {
            if !p.is_out() {
                if p.typ.is_array() {
                    extra_ffi_slots += 1;
                }
                continue;
            }
            let requested = if p.is_nullable_in_out() && !p.typ.is_native_struct_pointer() {
                !matches!(
                    args.get_value(p.input_index.expect("in/out input index")),
                    WinRTValue::Null
                )
            } else if p.is_optional_out() {
                match args.get_value(p.input_index.expect("optional output request index")) {
                    WinRTValue::Bool(requested) => *requested,
                    _ => {
                        return Err(windows_core::Error::new(
                            windows_core::HRESULT(0x80070057u32 as i32),
                            "optional COM output request must be Boolean",
                        ));
                    }
                }
            } else {
                true
            };
            if !requested {
                slots[p.value_index] = OutSlot::OptionalSkipped;
                continue;
            }
            slots[p.value_index] = if p.is_fill_array() {
                extra_ffi_slots += 1;
                if !p.typ.is_array() {
                    return Err(windows_core::Error::new(
                        windows_core::HRESULT(0x80070057u32 as i32),
                        "FillArray parameter requires a WinRT array type",
                    ));
                }
                let input_index = p.input_index.ok_or_else(|| {
                    windows_core::Error::new(
                        windows_core::HRESULT(0x80070057u32 as i32),
                        "FillArray parameter is missing an input index",
                    )
                })?;
                let array_data = args.get_value(input_index).as_array().ok_or_else(|| {
                    windows_core::Error::new(
                        windows_core::HRESULT(0x80070057u32 as i32),
                        "Expected WinRTValue::Array with capacity for FillArray parameter",
                    )
                })?;
                let elem_type = p.typ.array_element_type();
                let elem_size =
                    crate::native_call::validate_array_element_type(&elem_type, "FillArray")?;
                crate::native_call::validate_array_element_type(
                    &array_data.element_type,
                    "FillArray",
                )?;
                let capacity = u32::try_from(array_data.len()).map_err(|_| {
                    windows_core::Error::new(
                        windows_core::HRESULT(0x80070057u32 as i32),
                        "FillArray length exceeds UINT32_MAX",
                    )
                })?;
                let total_bytes = (capacity as usize).checked_mul(elem_size).ok_or_else(|| {
                    windows_core::Error::new(
                        windows_core::HRESULT(0x80070057u32 as i32),
                        "FillArray byte length overflows usize",
                    )
                })?;
                if total_bytes > isize::MAX as usize {
                    return Err(windows_core::Error::from_hresult(
                        crate::com_helpers::E_OUTOFMEMORY,
                    ));
                }
                let buffer_ptr =
                    unsafe { windows::Win32::System::Com::CoTaskMemAlloc(total_bytes) as *mut u8 };
                if total_bytes > 0 {
                    if buffer_ptr.is_null() {
                        return Err(windows_core::Error::from_hresult(
                            crate::com_helpers::E_OUTOFMEMORY,
                        ));
                    }
                    unsafe { std::ptr::write_bytes(buffer_ptr, 0, total_bytes) };
                }
                OutSlot::FillArray(FillArraySlot {
                    capacity,
                    buffer_ptr,
                    element_type: elem_type,
                })
            } else if p.typ.is_array() {
                extra_ffi_slots += 1;
                let elem_type = p.typ.array_element_type();
                crate::native_call::validate_array_element_type(&elem_type, "ReceiveArray")?;
                OutSlot::ReceiveArray(ArrayOutSlot {
                    length: 0u32,
                    data_ptr: std::ptr::null_mut(),
                    element_type: elem_type,
                })
            } else if p.typ.is_bstr() {
                OutSlot::Bstr(BstrCallValue::new(
                    p.is_in_out()
                        .then(|| {
                            args.get_bstr(p.input_index.expect("BSTR in/out input index"))
                                .expect("validated BSTR in/out value")
                                .as_deref()
                        })
                        .flatten(),
                )?)
            } else if p.typ.is_guid() {
                let guid = if p.is_in_out() {
                    let WinRTValue::Guid(guid) =
                        args.get_value(p.input_index.expect("GUID in/out input index"))
                    else {
                        return Err(windows_core::Error::new(
                            windows_core::HRESULT(0x80070057u32 as i32),
                            "expected GUID in/out value",
                        ));
                    };
                    *guid
                } else {
                    windows_core::GUID::zeroed()
                };
                OutSlot::Guid(guid)
            } else if p.typ.is_native_union() {
                let layout = p
                    .typ
                    .native_union_layout()
                    .expect("native union parameter has a layout");
                let value = if p.is_in_out() {
                    NativeUnionStorage::from_value(
                        args.get_native_union(p.input_index.expect("native union input index"))
                            .expect("validated native union in/out value"),
                    )?
                } else {
                    NativeUnionStorage::zeroed(layout)?
                };
                OutSlot::NativeUnion(value)
            } else if p.typ.is_native_struct_pointer() {
                if !p.is_in_out() {
                    return Err(windows_core::Error::new(
                        windows_core::HRESULT(0x80070057u32 as i32),
                        "native struct pointer outputs require an in/out contract",
                    ));
                }
                let layout = p
                    .typ
                    .native_struct_layout()
                    .expect("native struct pointer parameter has a layout");
                let value = match args.get_native_struct(p.input_index.expect("in/out input index"))
                {
                    Some(value) => Some(NativeStructStorage::from_bytes(layout, value.bytes())?),
                    None if p.typ.is_nullable_native_struct_pointer() => None,
                    None => {
                        return Err(windows_core::Error::new(
                            windows_core::HRESULT(0x80070057u32 as i32),
                            "expected native struct value for in/out parameter",
                        ));
                    }
                };
                OutSlot::NativeStructPointer(value)
            } else if p.typ.is_native_struct() {
                let layout = p
                    .typ
                    .native_struct_layout()
                    .expect("native struct parameter has a layout");
                let value = if p.is_in_out() {
                    NativeStructStorage::from_bytes(
                        layout,
                        args.get_native_struct(p.input_index.expect("in/out input index"))
                            .expect("validated native struct in/out value")
                            .bytes(),
                    )?
                } else {
                    NativeStructStorage::zeroed(layout)?
                };
                OutSlot::NativeStruct(value)
            } else if p.typ.is_variant() {
                OutSlot::Variant(crate::com::VariantValue::empty())
            } else if p.typ.is_safe_array() {
                OutSlot::SafeArray(crate::com::automation::SafeArrayOutput::new())
            } else if p.typ.is_prop_variant() {
                OutSlot::PropVariant(crate::com::PropVariantValue::empty())
            } else if p.typ.is_excep_info() {
                has_excep_info_out = true;
                OutSlot::ExcepInfo(Box::new(crate::com::automation::ExcepInfoOutput::new()))
            } else if p.typ.is_stat_stg() {
                OutSlot::StatStg(Box::new(crate::com::StatStgOutput::new()))
            } else if p.typ.is_format_etc() {
                if p.is_in_out() {
                    return Err(windows_core::Error::new(
                        windows_core::HRESULT(0x80070057u32 as i32),
                        "FORMATETC in/out is not supported",
                    ));
                }
                OutSlot::FormatEtc(Box::new(crate::com::FormatEtcOutput::new()))
            } else if p.typ.is_stg_medium() {
                let value = if p.is_in_out() {
                    crate::com::StgMediumStorage::from_value(
                        args.get_stg_medium(p.input_index.expect("STGMEDIUM input index"))
                            .expect("validated STGMEDIUM in/out value"),
                    )
                    .map_err(|error| {
                        windows_core::Error::new(
                            windows_core::HRESULT(0x80070057u32 as i32),
                            &error.message(),
                        )
                    })?
                } else {
                    crate::com::StgMediumStorage::output()
                };
                OutSlot::StgMedium(Box::new(value))
            } else if p.typ.is_audio_format() {
                if p.is_in_out() {
                    return Err(windows_core::Error::new(
                        windows_core::HRESULT(0x80070057u32 as i32),
                        "WAVEFORMATEX in/out is not supported",
                    ));
                }
                OutSlot::AudioFormat(Box::new(crate::com::AudioFormatOutput::new()))
            } else if p.typ.is_struct() {
                let val = if p.is_in_out() {
                    args.get_value(p.input_index.expect("in/out input index"))
                        .as_struct()
                        .ok_or_else(|| {
                            windows_core::Error::new(
                                windows_core::HRESULT(0x80070057u32 as i32),
                                "expected struct value for in/out parameter",
                            )
                        })?
                        .clone()
                } else {
                    p.typ.default_struct_value()
                };
                OutSlot::Struct(val)
            } else {
                let value = if p.is_in_out() {
                    input_abi_value(args.get_value(p.input_index.expect("in/out input index")))?
                } else {
                    p.typ.abi_type().default_value()
                };
                OutSlot::Scalar(value)
            };
        }

        // Phase 1a-ptrs: Capture mutable raw pointers into the now-stationary `out_slots`.
        // `out_slots` is never touched again until after `cif.call` returns.
        let arg_ptrs = out_args.as_mut_slice();
        for (slot, dst) in slots.iter_mut().zip(arg_ptrs.iter_mut()) {
            *dst = match slot {
                OutSlot::Empty | OutSlot::OptionalSkipped | OutSlot::ExcepInfoReady(_) => {
                    OutArgPtr::Single(std::ptr::null_mut())
                }
                OutSlot::Scalar(value) => OutArgPtr::Single(value.as_mut_out_ptr()),
                OutSlot::Struct(value) => OutArgPtr::Single(value.as_mut_ptr().cast()),
                OutSlot::Guid(value) => OutArgPtr::Single(std::ptr::from_mut(value).cast()),
                OutSlot::FillArray(slot) => OutArgPtr::FillArray {
                    capacity: slot.capacity,
                    buffer_ptr: slot.buffer_ptr,
                },
                OutSlot::ReceiveArray(slot) => OutArgPtr::ReceiveArray {
                    len_ptr: std::ptr::from_mut(&mut slot.length),
                    data_ptr: std::ptr::from_mut(&mut slot.data_ptr),
                },
                OutSlot::Bstr(value) => OutArgPtr::Single(value.as_mut_ptr().cast()),
                OutSlot::NativeStruct(value) => OutArgPtr::Single(value.as_mut_ptr().cast()),
                OutSlot::NativeStructPointer(value) => OutArgPtr::Single(
                    value
                        .as_mut()
                        .map_or(std::ptr::null_mut(), |s| s.as_mut_ptr().cast()),
                ),
                OutSlot::NativeUnion(value) => OutArgPtr::Single(value.as_mut_ptr().cast()),
                OutSlot::Variant(value) => OutArgPtr::Single(value.raw_mut().cast()),
                OutSlot::SafeArray(value) => OutArgPtr::Single(value.as_mut_ptr().cast()),
                OutSlot::PropVariant(value) => OutArgPtr::Single(value.raw_mut().cast()),
                OutSlot::ExcepInfo(value) => OutArgPtr::Single(value.as_mut_ptr().cast()),
                OutSlot::StatStg(value) => OutArgPtr::Single(value.as_mut_ptr().cast()),
                OutSlot::FormatEtc(value) => OutArgPtr::Single(value.as_mut_ptr().cast()),
                OutSlot::StgMedium(value) => OutArgPtr::Single(value.as_mut_ptr().cast()),
                OutSlot::AudioFormat(value) => OutArgPtr::Single(value.as_mut_ptr()),
            };
        }
    }

    // Phase 1b: Pre-compute complex in-param staging (empty `Vec::new()` never allocates).
    let mut array_in_slots: Vec<Box<ArrayInSlot<'_>>> = Vec::new();
    let mut native_struct_in_slots: Vec<Option<NativeStructStorage>> = Vec::new();
    let mut bstr_in_slots: Vec<BstrCallValue> = Vec::new();
    let mut native_union_in_slots: Vec<Option<NativeUnionStorage>> = Vec::new();
    let mut variant_by_value_in_slots: Vec<crate::com::automation::VariantCopyValue> = Vec::new();
    let mut format_etc_in_slots: Vec<Box<windows::Win32::System::Com::FORMATETC>> = Vec::new();
    let mut stg_medium_in_slots: Vec<crate::com::StgMediumStorage> = Vec::new();
    let mut audio_format_in_ptrs: Vec<*const c_void> = Vec::new();
    let mut variant_inputs: Vec<Option<&crate::com::VariantValue>> = Vec::new();
    let mut safe_array_inputs: Vec<&crate::com::SafeArrayValue> = Vec::new();
    let mut prop_variant_in_ptrs: Vec<*const c_void> = Vec::new();
    let mut dispatch_params_inputs: Vec<&crate::com::DispatchParamsValue> = Vec::new();

    for p in parameters {
        if !p.is_input() || p.is_out() {
            continue;
        }
        if p.typ.is_array() {
            let elem_type = p.typ.array_element_type();
            crate::native_call::validate_array_element_type(&elem_type, "PassArray")?;
            let array_data = args.get_value(p.value_index).as_array().ok_or_else(|| {
                windows_core::Error::new(
                    windows_core::HRESULT(0x80070057u32 as i32),
                    "Expected WinRTValue::Array for array in-parameter",
                )
            })?;
            crate::native_call::validate_array_element_type(&array_data.element_type, "PassArray")?;
            let length = u32::try_from(array_data.len()).map_err(|_| {
                windows_core::Error::new(
                    windows_core::HRESULT(0x80070057u32 as i32),
                    "WinRT array length exceeds UINT32_MAX",
                )
            })?;
            let buffer = array_data.as_abi_bytes();
            let data_ptr = buffer.as_ptr();
            array_in_slots.push(Box::new(ArrayInSlot {
                length,
                data_ptr,
                _buffer: buffer,
            }));
        } else if p.typ.is_native_struct() || p.typ.is_native_struct_pointer() {
            let layout = p
                .typ
                .native_struct_layout()
                .expect("native struct input has a layout");
            let input_index = p.input_index.expect("native struct input index");
            let slot = match args.get_native_struct(input_index) {
                Some(value) => Some(NativeStructStorage::from_bytes(layout, value.bytes())?),
                None if p.typ.is_nullable_native_struct_pointer() => None,
                None => panic!("validated native struct input"),
            };
            native_struct_in_slots.push(slot);
        } else if p.typ.is_bstr() {
            bstr_in_slots.push(BstrCallValue::new(
                args.get_bstr(p.input_index.expect("BSTR input index"))
                    .expect("validated BSTR input")
                    .as_deref(),
            )?);
        } else if p.typ.native_union_layout().is_some() {
            let input_index = p.input_index.expect("native union input index");
            let slot = match args.get_native_union(input_index) {
                Some(value) => Some(NativeUnionStorage::from_value(value)?),
                None if p.typ.is_nullable_native_union_pointer() => None,
                None => panic!("validated native union input"),
            };
            native_union_in_slots.push(slot);
        } else if p.typ.is_variant_by_value() {
            variant_by_value_in_slots.push(
                crate::com::automation::VariantCopyValue::new(
                    args.get_variant(p.input_index.expect("by-value VARIANT input index"))
                        .expect("validated by-value VARIANT input"),
                )
                .map_err(|error| {
                    windows_core::Error::new(
                        windows_core::HRESULT(0x80070057u32 as i32),
                        &error.message(),
                    )
                })?,
            );
        } else if p.typ.is_format_etc() {
            format_etc_in_slots.push(Box::new(
                args.get_format_etc(p.input_index.expect("FORMATETC input index"))
                    .expect("validated FORMATETC input")
                    .to_raw(),
            ));
        } else if p.typ.is_stg_medium() {
            stg_medium_in_slots.push(
                crate::com::StgMediumStorage::from_value(
                    args.get_stg_medium(p.input_index.expect("STGMEDIUM input index"))
                        .expect("validated STGMEDIUM input"),
                )
                .map_err(|error| {
                    windows_core::Error::new(
                        windows_core::HRESULT(0x80070057u32 as i32),
                        &error.message(),
                    )
                })?,
            );
        } else if p.typ.is_audio_format() {
            let input_index = p.input_index.expect("WAVEFORMATEX input index");
            let pointer = match args.get_audio_format(input_index) {
                Some(format) => format.as_ptr(),
                None if p.typ.is_nullable_audio_format_input() => std::ptr::null(),
                None => panic!("validated WAVEFORMATEX input"),
            };
            audio_format_in_ptrs.push(pointer);
        } else if p.typ.is_variant() {
            variant_inputs.push(args.get_variant(p.input_index.expect("VARIANT input index")));
        } else if p.typ.is_safe_array() {
            safe_array_inputs.push(
                args.get_safe_array(p.input_index.expect("SAFEARRAY input index"))
                    .expect("validated SAFEARRAY input"),
            );
        } else if p.typ.is_prop_variant() {
            prop_variant_in_ptrs.push(
                args.get_prop_variant(p.input_index.expect("PROPVARIANT input index"))
                    .map_or(std::ptr::null(), |value| value.raw().cast::<c_void>()),
            );
        } else if p.typ.is_dispatch_params() {
            dispatch_params_inputs.push(
                args.get_dispatch_params(p.input_index.expect("DISPPARAMS input index"))
                    .expect("validated DISPPARAMS input"),
            );
        }
    }
    let native_struct_in_ptrs: Vec<*const u8> = if native_struct_in_slots.is_empty() {
        Vec::new()
    } else {
        native_struct_in_slots
            .iter()
            .map(|slot| {
                slot.as_ref()
                    .map_or(std::ptr::null(), NativeStructStorage::as_ptr)
            })
            .collect()
    };
    let native_union_in_ptrs: Vec<*const u8> = if native_union_in_slots.is_empty() {
        Vec::new()
    } else {
        native_union_in_slots
            .iter()
            .map(|slot| {
                slot.as_ref()
                    .map_or(std::ptr::null(), NativeUnionStorage::as_ptr)
            })
            .collect()
    };
    let bstr_in_ptrs: Vec<*const u16> = if bstr_in_slots.is_empty() {
        Vec::new()
    } else {
        bstr_in_slots.iter().map(BstrCallValue::as_raw).collect()
    };
    let mut _variant_in_guards = Vec::new();
    let variant_in_ptrs: Vec<*const c_void> = if variant_inputs.is_empty() {
        Vec::new()
    } else {
        let unique_variants = variant_inputs
            .iter()
            .flatten()
            .map(|value| (value.identity(), *value))
            .collect::<std::collections::BTreeMap<_, _>>();
        _variant_in_guards = unique_variants
            .values()
            .map(|value| {
                value.lock_native().map_err(|error| {
                    windows_core::Error::new(
                        windows_core::HRESULT(0x80070057u32 as i32),
                        &error.message(),
                    )
                })
            })
            .collect::<windows_core::Result<Vec<_>>>()?;
        let variant_raw_by_identity = unique_variants
            .keys()
            .copied()
            .zip(_variant_in_guards.iter().map(|guard| guard.as_raw()))
            .collect::<std::collections::BTreeMap<_, _>>();
        variant_inputs
            .iter()
            .map(|value| {
                value.map_or(std::ptr::null(), |v| {
                    variant_raw_by_identity[&v.identity()].cast::<c_void>()
                })
            })
            .collect()
    };
    let mut _safe_array_in_guards = Vec::new();
    let safe_array_in_ptrs: Vec<*mut c_void> = if safe_array_inputs.is_empty() {
        Vec::new()
    } else {
        let unique_safe_arrays = safe_array_inputs
            .iter()
            .map(|value| (value.identity(), *value))
            .collect::<std::collections::BTreeMap<_, _>>();
        _safe_array_in_guards = unique_safe_arrays
            .values()
            .map(|value| {
                value.lock_native().map_err(|error| {
                    windows_core::Error::new(
                        windows_core::HRESULT(0x80070057u32 as i32),
                        &error.message(),
                    )
                })
            })
            .collect::<windows_core::Result<Vec<_>>>()?;
        let safe_array_raw_by_identity = unique_safe_arrays
            .keys()
            .copied()
            .zip(_safe_array_in_guards.iter().map(|guard| guard.as_raw()))
            .collect::<std::collections::BTreeMap<_, _>>();
        safe_array_inputs
            .iter()
            .map(|value| safe_array_raw_by_identity[&value.identity()].cast::<c_void>())
            .collect()
    };
    let mut _dispatch_params_in_guards = Vec::new();
    let dispatch_params_in_ptrs: Vec<*mut c_void> = if dispatch_params_inputs.is_empty() {
        Vec::new()
    } else {
        let unique_dispatch_params = dispatch_params_inputs
            .iter()
            .map(|value| (value.identity(), *value))
            .collect::<std::collections::BTreeMap<_, _>>();
        _dispatch_params_in_guards = unique_dispatch_params
            .values()
            .map(|value| {
                value.lock_native().map_err(|error| {
                    windows_core::Error::new(
                        windows_core::HRESULT(0x80070057u32 as i32),
                        &error.message(),
                    )
                })
            })
            .collect::<windows_core::Result<Vec<_>>>()?;
        let dispatch_params_raw_by_identity = unique_dispatch_params
            .keys()
            .copied()
            .zip(
                _dispatch_params_in_guards
                    .iter()
                    .map(|guard| guard.as_raw()),
            )
            .collect::<std::collections::BTreeMap<_, _>>();
        dispatch_params_inputs
            .iter()
            .map(|value| dispatch_params_raw_by_identity[&value.identity()].cast::<c_void>())
            .collect()
    };
    let format_etc_in_ptrs: Vec<*mut c_void> = if format_etc_in_slots.is_empty() {
        Vec::new()
    } else {
        format_etc_in_slots
            .iter_mut()
            .map(|value| {
                (&mut **value as *mut windows::Win32::System::Com::FORMATETC).cast::<c_void>()
            })
            .collect()
    };
    let stg_medium_in_ptrs: Vec<*mut c_void> = if stg_medium_in_slots.is_empty() {
        Vec::new()
    } else {
        stg_medium_in_slots
            .iter_mut()
            .map(crate::com::StgMediumStorage::as_mut_ptr)
            .collect()
    };

    // Phase 2: Build ffi_args on stack (<= 8 args) or heap (> 8 args).
    let mut ffi_args = InlineFfiArgs::with_capacity(parameters.len() + extra_ffi_slots + 1);
    ffi_args.push(arg(&obj));

    let out_args_slice = out_args.as_slice();
    let mut array_in_idx = 0usize;
    let mut native_struct_in_idx = 0usize;
    let mut native_union_in_idx = 0usize;
    let mut bstr_in_idx = 0usize;
    let mut variant_by_value_in_idx = 0usize;
    let mut variant_in_idx = 0usize;
    let mut safe_array_in_idx = 0usize;
    let mut prop_variant_in_idx = 0usize;
    let mut dispatch_params_in_idx = 0usize;
    let mut format_etc_in_idx = 0usize;
    let mut stg_medium_in_idx = 0usize;
    let mut audio_format_in_idx = 0usize;
    for p in parameters {
        if p.is_out() {
            match &out_args_slice[p.value_index] {
                OutArgPtr::FillArray {
                    capacity,
                    buffer_ptr,
                } => {
                    ffi_args.push(arg(capacity));
                    ffi_args.push(arg(buffer_ptr));
                }
                OutArgPtr::ReceiveArray { len_ptr, data_ptr } => {
                    ffi_args.push(arg(len_ptr));
                    ffi_args.push(arg(data_ptr));
                }
                OutArgPtr::Single(ptr) => {
                    ffi_args.push(arg(ptr));
                }
            }
        } else if p.typ.is_array() {
            let slot = &*array_in_slots[array_in_idx];
            ffi_args.push(arg(&slot.length));
            ffi_args.push(arg(&slot.data_ptr));
            array_in_idx += 1;
        } else if p.typ.is_native_struct() {
            let slot = native_struct_in_slots[native_struct_in_idx]
                .as_ref()
                .expect("by-value native struct cannot be null");
            ffi_args.push(Arg::new(slot.as_slice()));
            native_struct_in_idx += 1;
        } else if p.typ.is_native_struct_pointer() {
            ffi_args.push(arg(&native_struct_in_ptrs[native_struct_in_idx]));
            native_struct_in_idx += 1;
        } else if p.typ.is_native_union() {
            let slot = native_union_in_slots[native_union_in_idx]
                .as_ref()
                .expect("by-value native union input");
            ffi_args.push(Arg::new(slot.as_slice()));
            native_union_in_idx += 1;
        } else if p.typ.native_union_layout().is_some() {
            ffi_args.push(arg(&native_union_in_ptrs[native_union_in_idx]));
            native_union_in_idx += 1;
        } else if p.typ.is_bstr() {
            ffi_args.push(arg(&bstr_in_ptrs[bstr_in_idx]));
            bstr_in_idx += 1;
        } else if p.typ.is_variant_by_value() {
            ffi_args.push(arg(
                variant_by_value_in_slots[variant_by_value_in_idx].as_ref()
            ));
            variant_by_value_in_idx += 1;
        } else if p.typ.is_format_etc() {
            ffi_args.push(arg(&format_etc_in_ptrs[format_etc_in_idx]));
            format_etc_in_idx += 1;
        } else if p.typ.is_stg_medium() {
            ffi_args.push(arg(&stg_medium_in_ptrs[stg_medium_in_idx]));
            stg_medium_in_idx += 1;
        } else if p.typ.is_audio_format() {
            ffi_args.push(arg(&audio_format_in_ptrs[audio_format_in_idx]));
            audio_format_in_idx += 1;
        } else if p.typ.is_variant() {
            ffi_args.push(arg(&variant_in_ptrs[variant_in_idx]));
            variant_in_idx += 1;
        } else if p.typ.is_safe_array() {
            ffi_args.push(arg(&safe_array_in_ptrs[safe_array_in_idx]));
            safe_array_in_idx += 1;
        } else if p.typ.is_prop_variant() {
            ffi_args.push(arg(&prop_variant_in_ptrs[prop_variant_in_idx]));
            prop_variant_in_idx += 1;
        } else if p.typ.is_dispatch_params() {
            ffi_args.push(arg(&dispatch_params_in_ptrs[dispatch_params_in_idx]));
            dispatch_params_in_idx += 1;
        } else {
            ffi_args.push(args.get_value(p.value_index).libffi_arg());
        }
    }

    // Phase 3: Call
    let ffi_args_slice = ffi_args.as_slice();
    let mut mark_dispatched = Some(mark_dispatched);
    let mut mark_dispatched = || {
        mark_dispatched
            .take()
            .expect("native dispatch marker must run exactly once")()
    };
    let call_result: windows_core::Result<(
        Option<NativeCallValue>,
        Option<windows_core::HRESULT>,
    )> = unsafe {
        match return_kind {
            MethodReturn::HResult => {
                mark_dispatched()?;
                let hr: windows_core::HRESULT = cif.call(CodePtr(fptr), ffi_args_slice);
                Ok((None, Some(hr)))
            }
            MethodReturn::SemanticHResult | MethodReturn::OutputsOnSuccess { .. } => {
                mark_dispatched()?;
                let hr: windows_core::HRESULT = cif.call(CodePtr(fptr), ffi_args_slice);
                Ok((
                    hr.is_ok()
                        .then_some(NativeCallValue::WinRt(WinRTValue::HResult(hr))),
                    Some(hr),
                ))
            }
            MethodReturn::PreservedHResult => {
                mark_dispatched()?;
                let hr: windows_core::HRESULT = cif.call(CodePtr(fptr), ffi_args_slice);
                Ok((Some(NativeCallValue::WinRt(WinRTValue::HResult(hr))), None))
            }
            MethodReturn::CapturedHResult(_) => {
                mark_dispatched()?;
                let hr: windows_core::HRESULT = cif.call(CodePtr(fptr), ffi_args_slice);
                Ok((None, Some(hr)))
            }
            MethodReturn::Void => {
                mark_dispatched()?;
                cif.call::<()>(CodePtr(fptr), ffi_args_slice);
                Ok((None, None))
            }
            MethodReturn::Value { typ, .. } => {
                if let crate::native_call::ParameterType::NativeStruct(layout) = typ {
                    NativeStructStorage::zeroed(layout).and_then(|mut storage| {
                        mark_dispatched()?;
                        cif.call_return_into(CodePtr(fptr), ffi_args_slice, storage.as_ret());
                        storage.validate_canaries()?;
                        crate::com::NativeStructValue::new(layout.clone(), storage.to_vec())
                            .map(|value| (Some(NativeCallValue::NativeStruct(value)), None))
                            .map_err(|error| {
                                windows_core::Error::new(
                                    windows_core::HRESULT(0x80070057u32 as i32),
                                    &error.message(),
                                )
                            })
                    })
                } else if let crate::native_call::ParameterType::NativeUnion(layout) = typ {
                    NativeUnionStorage::zeroed(layout).and_then(|mut storage| {
                        mark_dispatched()?;
                        cif.call_return_into(CodePtr(fptr), ffi_args_slice, storage.as_ret());
                        storage.validate_canaries()?;
                        crate::com::NativeUnionValue::from_returned_bytes(
                            layout.clone(),
                            storage.to_vec(),
                        )
                        .map(|value| (Some(NativeCallValue::NativeUnion(value)), None))
                        .map_err(|error| {
                            windows_core::Error::new(
                                windows_core::HRESULT(0x80070057u32 as i32),
                                &error.message(),
                            )
                        })
                    })
                } else {
                    mark_dispatched()?;
                    let value = match typ.abi_type() {
                        AbiType::Bool => AbiValue::Bool(cif.call(CodePtr(fptr), ffi_args_slice)),
                        AbiType::I8 => AbiValue::I8(cif.call(CodePtr(fptr), ffi_args_slice)),
                        AbiType::U8 => AbiValue::U8(cif.call(CodePtr(fptr), ffi_args_slice)),
                        AbiType::I16 => AbiValue::I16(cif.call(CodePtr(fptr), ffi_args_slice)),
                        AbiType::U16 => AbiValue::U16(cif.call(CodePtr(fptr), ffi_args_slice)),
                        AbiType::I32 => AbiValue::I32(cif.call(CodePtr(fptr), ffi_args_slice)),
                        AbiType::U32 => AbiValue::U32(cif.call(CodePtr(fptr), ffi_args_slice)),
                        AbiType::I64 => AbiValue::I64(cif.call(CodePtr(fptr), ffi_args_slice)),
                        AbiType::U64 => AbiValue::U64(cif.call(CodePtr(fptr), ffi_args_slice)),
                        AbiType::F32 => AbiValue::F32(cif.call(CodePtr(fptr), ffi_args_slice)),
                        AbiType::F64 => AbiValue::F64(cif.call(CodePtr(fptr), ffi_args_slice)),
                        AbiType::Guid => AbiValue::Guid(cif.call(CodePtr(fptr), ffi_args_slice)),
                        AbiType::Ptr => AbiValue::Pointer(cif.call(CodePtr(fptr), ffi_args_slice)),
                    };
                    typ.from_out_value(&value)
                        .map(|value| (Some(NativeCallValue::WinRt(value)), None))
                        .map_err(output_error)
                }
            }
        }
    };
    let slots = out_slots.as_mut_slice();
    let (return_value, native_hresult) = match call_result {
        Ok(result) => result,
        Err(error) => {
            cleanup_failed_outputs(parameters, slots);
            return Err(error);
        }
    };

    if let MethodReturn::CapturedHResult(plan) = return_kind {
        const DISP_E_PARAMNOTFOUND: HRESULT = HRESULT(0x80020004u32 as i32);
        const DISP_E_TYPEMISMATCH: HRESULT = HRESULT(0x80020005u32 as i32);
        let hresult = native_hresult.expect("captured HRESULT call has a native HRESULT");
        let mut outputs = std::iter::repeat_with(|| None)
            .take(out_count)
            .collect::<Vec<_>>();
        let mut finalization_error = None;

        if hresult.is_ok() {
            if let OutSlot::Variant(value) =
                std::mem::replace(&mut slots[plan.result_output_index], OutSlot::Empty)
            {
                value.validate_supported().map_err(|error| {
                    windows_core::Error::new(
                        windows_core::HRESULT(0x80070057u32 as i32),
                        &error.message(),
                    )
                })?;
                outputs[plan.result_output_index] = Some(NativeCallValue::Variant(value));
            }
        } else {
            if let OutSlot::ExcepInfo(output) =
                std::mem::replace(&mut slots[plan.excep_info_output_index], OutSlot::Empty)
            {
                match (*output).into_value() {
                    Ok(value) if value.is_meaningful() => {
                        outputs[plan.excep_info_output_index] =
                            Some(NativeCallValue::ExcepInfo(value));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        finalization_error = Some(windows_core::Error::new(
                            windows_core::HRESULT(0x80070057u32 as i32),
                            &error.message(),
                        ));
                    }
                }
            }
            if matches!(hresult, DISP_E_PARAMNOTFOUND | DISP_E_TYPEMISMATCH)
                && let OutSlot::Scalar(AbiValue::U32(arg_err)) = slots[plan.arg_err_output_index]
            {
                outputs[plan.arg_err_output_index] =
                    Some(NativeCallValue::WinRt(WinRTValue::U32(arg_err)));
            }
            cleanup_failed_outputs(parameters, slots);
        }

        return Ok(DynamicCallOutcome::Captured(CapturedHResultCall {
            hresult,
            outputs,
            finalization_error,
        }));
    }

    let mut excep_info_error = None;
    if has_excep_info_out {
        for slot in slots.iter_mut() {
            if matches!(slot, OutSlot::ExcepInfo(_)) {
                let OutSlot::ExcepInfo(output) = std::mem::replace(slot, OutSlot::Empty) else {
                    unreachable!();
                };
                match (*output).into_value() {
                    Ok(value) => {
                        *slot = OutSlot::ExcepInfoReady(value);
                    }
                    Err(error) => {
                        if excep_info_error.is_none() {
                            excep_info_error = Some(windows_core::Error::new(
                                windows_core::HRESULT(0x80070057u32 as i32),
                                &error.message(),
                            ));
                        }
                    }
                }
            }
        }
    }
    if let Some(hr) = native_hresult.filter(|hr| hr.is_err()) {
        if com_error_info {
            // Capture TLS IErrorInfo before cleanup_failed_outputs or HRESULT::ok()
            // can clear or lose GetSource().
            let error = excep_info_error.unwrap_or_else(|| crate::com::com_error_from_hresult(hr));
            cleanup_failed_outputs(parameters, slots);
            return Err(error);
        }
        // Release during cleanup can overwrite the thread's restricted error info.
        let error = excep_info_error.unwrap_or_else(|| {
            hr.ok()
                .expect_err("a failing HRESULT must produce a windows-core error")
        });
        cleanup_failed_outputs(parameters, slots);
        return Err(error);
    }
    if let Some(error) = excep_info_error {
        cleanup_failed_outputs(parameters, slots);
        return Err(error);
    }
    if let MethodReturn::OutputsOnSuccess { empty_status } = return_kind
        && let Some(hr) = native_hresult
        && hr.0 != 0
    {
        // No payload is valid. Roll back pointer cells and let owning slots
        // drop without decoding them. Keep the ABI result vector positional.
        cleanup_failed_outputs(parameters, slots);
        if hr.0 != *empty_status {
            return Err(windows_core::Error::new(
                HRESULT(0x8000FFFFu32 as i32),
                format!(
                    "Unexpected success HRESULT {:#x} for conditional outputs",
                    hr.0
                ),
            ));
        }
        let mut values = Vec::with_capacity(out_count + 1);
        values.push(NativeCallValue::WinRt(WinRTValue::HResult(hr)));
        values.extend((0..out_count).map(|_| NativeCallValue::WinRt(WinRTValue::Null)));
        return Ok(DynamicCallOutcome::Values(values));
    }

    // Phase 4: Extract results
    let mut single_result: Option<NativeCallValue> = None;
    let mut result_values: Vec<NativeCallValue> = if output_mode == OutputMode::Single {
        Vec::new()
    } else {
        Vec::with_capacity(out_count + usize::from(return_value.is_some()))
    };
    let extraction_result = (|| -> windows_core::Result<()> {
        let mut push_result = |value: NativeCallValue| {
            if output_mode == OutputMode::Single {
                debug_assert!(single_result.is_none());
                single_result = Some(value);
            } else {
                result_values.push(value);
            }
        };
        for p in parameters {
            if !p.is_out() {
                continue;
            }
            let slot_ref = &mut slots[p.value_index];
            if let OutSlot::Scalar(abi) = slot_ref {
                // WinRT adopts the pointer even if async QueryInterface fails.
                // Raw native pointers must remain available for rollback.
                let transferred;
                let value = if let AbiValue::Pointer(ptr) = abi
                    && p.typ.as_winrt().is_some()
                {
                    transferred = AbiValue::Pointer(std::mem::take(ptr));
                    &transferred
                } else {
                    &*abi
                };
                let mut out_value = p.typ.from_out_value(value).map_err(output_error)?;
                // Safety: null IUnknown crashes on clone/drop. Replace with Null variant.
                out_value.sanitize_null_object();
                push_result(NativeCallValue::WinRt(out_value));
                continue;
            }
            match std::mem::replace(slot_ref, OutSlot::Empty) {
                OutSlot::OptionalSkipped => {
                    push_result(NativeCallValue::WinRt(WinRTValue::Null));
                }
                OutSlot::FillArray(mut slot) => {
                    let length = match p.fill_count_output {
                        Some(index) => match slots[index] {
                            OutSlot::Scalar(AbiValue::U32(count)) => count.min(slot.capacity),
                            _ => unreachable!("planned FillArray count must be a trailing UInt32"),
                        },
                        None => slot.capacity,
                    } as usize;
                    // The entire allocation was zeroed before dispatch. A callee
                    // may initialize managed entries beyond the visible prefix.
                    unsafe {
                        crate::array::release_cotaskmem_elements(
                            &slot.element_type,
                            slot.buffer_ptr.cast(),
                            length..slot.capacity as usize,
                        );
                    }
                    let ptr = slot.buffer_ptr as *mut c_void;
                    slot.buffer_ptr = std::ptr::null_mut();
                    push_result(NativeCallValue::WinRt(WinRTValue::Array(
                        crate::array::ArrayData::from_cotaskmem(
                            slot.element_type.clone(),
                            ptr,
                            length,
                        ),
                    )));
                }
                OutSlot::ReceiveArray(mut slot) => {
                    let length = slot.length as usize;
                    let data_ptr = slot.data_ptr;
                    slot.data_ptr = std::ptr::null_mut();
                    let array_value = if data_ptr.is_null() || length == 0 {
                        if !data_ptr.is_null() {
                            unsafe {
                                windows::Win32::System::Com::CoTaskMemFree(Some(data_ptr));
                            }
                        }
                        crate::array::ArrayData::empty(slot.element_type.clone())
                    } else {
                        crate::array::ArrayData::from_cotaskmem(
                            slot.element_type.clone(),
                            data_ptr,
                            length,
                        )
                    };
                    push_result(NativeCallValue::WinRt(WinRTValue::Array(array_value)));
                }
                OutSlot::Bstr(mut value) => {
                    let ptr = value.take().cast_mut().cast();
                    // Preserve pointer for cleanup_failed_outputs if a later output fails extraction.
                    *slot_ref = OutSlot::Scalar(AbiValue::Pointer(ptr));
                    push_result(NativeCallValue::WinRt(WinRTValue::RawPtr(ptr)));
                }
                OutSlot::Guid(guid) => {
                    push_result(NativeCallValue::WinRt(WinRTValue::Guid(guid)));
                }
                OutSlot::NativeStruct(bytes) => {
                    let layout = p
                        .typ
                        .native_struct_layout()
                        .expect("native struct output has a layout")
                        .clone();
                    push_result(NativeCallValue::NativeStruct(
                        crate::com::NativeStructValue::new(layout, bytes.to_vec()).map_err(
                            |error| {
                                windows_core::Error::new(
                                    windows_core::HRESULT(0x80070057u32 as i32),
                                    &error.message(),
                                )
                            },
                        )?,
                    ));
                }
                OutSlot::NativeStructPointer(Some(bytes)) => {
                    let layout = p
                        .typ
                        .native_struct_layout()
                        .expect("native struct output has a layout")
                        .clone();
                    push_result(NativeCallValue::NativeStruct(
                        crate::com::NativeStructValue::new(layout, bytes.to_vec()).map_err(
                            |error| {
                                windows_core::Error::new(
                                    windows_core::HRESULT(0x80070057u32 as i32),
                                    &error.message(),
                                )
                            },
                        )?,
                    ));
                }
                OutSlot::NativeStructPointer(None) => {
                    push_result(NativeCallValue::WinRt(WinRTValue::Null));
                }
                OutSlot::NativeUnion(bytes) => {
                    let layout = p
                        .typ
                        .native_union_layout()
                        .expect("native union output has a layout")
                        .clone();
                    push_result(NativeCallValue::NativeUnion(
                        crate::com::NativeUnionValue::from_returned_bytes(layout, bytes.to_vec())
                            .map_err(|error| {
                            windows_core::Error::new(
                                windows_core::HRESULT(0x80070057u32 as i32),
                                &error.message(),
                            )
                        })?,
                    ));
                }
                OutSlot::Variant(value) => {
                    value.validate_supported().map_err(|error| {
                        windows_core::Error::new(
                            windows_core::HRESULT(0x80070057u32 as i32),
                            &error.message(),
                        )
                    })?;
                    push_result(NativeCallValue::Variant(value));
                }
                OutSlot::SafeArray(value) => {
                    if value.is_null() && p.typ.is_nullable_safe_array() {
                        push_result(NativeCallValue::WinRt(WinRTValue::Null));
                    } else {
                        push_result(NativeCallValue::SafeArray(
                            value
                                .into_value(
                                    p.typ.safe_array_element(),
                                    p.typ.safe_array_interface_iid(),
                                )
                                .map_err(|error| {
                                    windows_core::Error::new(
                                        windows_core::HRESULT(0x80070057u32 as i32),
                                        &error.message(),
                                    )
                                })?,
                        ));
                    }
                }
                OutSlot::PropVariant(value) => {
                    value.validate_supported().map_err(|error| {
                        windows_core::Error::new(
                            windows_core::HRESULT(0x80070057u32 as i32),
                            &error.message(),
                        )
                    })?;
                    push_result(NativeCallValue::PropVariant(value));
                }
                OutSlot::ExcepInfoReady(value) => {
                    push_result(NativeCallValue::ExcepInfo(value));
                }
                OutSlot::StatStg(value) => {
                    push_result(NativeCallValue::StatStg((*value).into_value().map_err(
                        |error| {
                            windows_core::Error::new(
                                windows_core::HRESULT(0x80070057u32 as i32),
                                &error.message(),
                            )
                        },
                    )?));
                }
                OutSlot::FormatEtc(value) => {
                    let value = if let Some(input_index) = p.canonical_format_input {
                        (*value).into_canonical_value(
                            args.get_format_etc(input_index)
                                .expect("validated canonical FORMATETC input"),
                            native_hresult.expect("canonical FORMATETC uses a semantic HRESULT"),
                        )
                    } else {
                        (*value).into_value()
                    };
                    push_result(NativeCallValue::FormatEtc(value.map_err(|error| {
                        windows_core::Error::new(
                            windows_core::HRESULT(0x80070057u32 as i32),
                            &error.message(),
                        )
                    })?));
                }
                OutSlot::StgMedium(value) => {
                    push_result(NativeCallValue::StgMedium((*value).into_value().map_err(
                        |error| {
                            windows_core::Error::new(
                                windows_core::HRESULT(0x80070057u32 as i32),
                                &error.message(),
                            )
                        },
                    )?));
                }
                OutSlot::AudioFormat(value) => {
                    match (*value).into_value(p.is_optional_out()).map_err(|error| {
                        windows_core::Error::new(
                            windows_core::HRESULT(0x80070057u32 as i32),
                            &error.message(),
                        )
                    })? {
                        Some(value) => push_result(NativeCallValue::AudioFormat(value)),
                        None => push_result(NativeCallValue::WinRt(WinRTValue::Null)),
                    }
                }
                OutSlot::Struct(struct_val) => {
                    push_result(NativeCallValue::WinRt(WinRTValue::Struct(struct_val)));
                }
                OutSlot::Scalar(_) | OutSlot::ExcepInfo(_) | OutSlot::Empty => {
                    unreachable!("out slot should have been handled");
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = extraction_result {
        cleanup_failed_outputs(parameters, slots);
        if let MethodReturn::Value { cleanup, .. } = return_kind
            && *cleanup != crate::native_call::OutputCleanup::None
            && let Some(NativeCallValue::WinRt(WinRTValue::RawPtr(ptr))) = &return_value
        {
            unsafe { cleanup.cleanup(*ptr) };
        }
        return Err(error);
    }
    if output_mode == OutputMode::Single {
        debug_assert!(return_value.is_none() || single_result.is_none());
        let final_value = return_value.or(single_result);
        return Ok(DynamicCallOutcome::Single(final_value));
    }
    if let Some(value) = return_value {
        result_values.insert(0, value);
    }
    Ok(DynamicCallOutcome::Values(result_values))
}

#[cfg(test)]
mod tests {
    use crate::com::{
        NativeStructField, NativeStructFieldType, NativeStructLayout, NativeStructScalar,
        NativeUnionField, NativeUnionFieldType, NativeUnionLayout,
    };

    use super::{NativeStructStorage, NativeUnionStorage};

    #[test]
    fn aggregate_return_storage_canaries_detect_out_of_span_writes() {
        let struct_layout = NativeStructLayout::new(
            "Tests.GuardedReturnStruct",
            8,
            8,
            vec![
                NativeStructField::new(
                    "value",
                    0,
                    1,
                    NativeStructFieldType::Scalar(NativeStructScalar::U64),
                )
                .unwrap(),
            ],
        )
        .unwrap();
        let struct_storage = NativeStructStorage::zeroed(&struct_layout).unwrap();
        struct_storage.validate_canaries().unwrap();
        unsafe { struct_storage.ptr.as_ptr().sub(1).write(0) };
        assert!(struct_storage.validate_canaries().is_err());

        let union_layout = NativeUnionLayout::new(
            "Tests.GuardedReturnUnion",
            8,
            8,
            vec![
                NativeUnionField::new(
                    "value",
                    1,
                    NativeUnionFieldType::Scalar(NativeStructScalar::U64),
                )
                .unwrap(),
            ],
        )
        .unwrap();
        let union_storage = NativeUnionStorage::zeroed(&union_layout).unwrap();
        union_storage.validate_canaries().unwrap();
        unsafe { union_storage.ptr.as_ptr().add(union_layout.size()).write(0) };
        assert!(union_storage.validate_canaries().is_err());
    }

    #[test]
    fn bstr_call_value_stack_and_heap_paths_roundtrip_and_balance_frees() {
        use super::{BstrCallValue, bstr_test_counts, bstr_test_lock, reset_bstr_test_counts};
        use windows::Win32::Foundation::SysStringLen;

        let _guard = bstr_test_lock();
        let null_val = BstrCallValue::new(None).unwrap();
        assert!(null_val.as_raw().is_null());
        drop(null_val);

        let exact_256 = "a".repeat(256);
        // 150 CJK chars = 450 UTF-8 bytes (> 256) but 150 UTF-16 code units (<= 256, stays on stack).
        let cjk_stack = "中".repeat(150);
        // 300 UTF-16 code units (> 256, spills to heap Vec<u16>).
        let long_heap = format!("{}😀\0tail", "x".repeat(300));
        let embedded_nul = "ab\0cd😀ef".to_string();

        reset_bstr_test_counts();
        let cases: [&str; 5] = ["", &embedded_nul, &exact_256, &cjk_stack, &long_heap];
        for text in cases {
            let expected: Vec<u16> = text.encode_utf16().collect();
            let bstr = BstrCallValue::new(Some(text)).unwrap();
            let raw_ptr = bstr.as_raw();
            assert!(!raw_ptr.is_null());
            let raw_bstr: &windows_core::BSTR =
                unsafe { &*(&raw_ptr as *const *const u16 as *const windows_core::BSTR) };
            let len = unsafe { SysStringLen(raw_bstr) } as usize;
            assert_eq!(len, expected.len());
            let actual = unsafe { std::slice::from_raw_parts(raw_ptr, len) };
            assert_eq!(actual, expected.as_slice());
        }
        let (allocs, frees) = bstr_test_counts();
        assert_eq!(allocs, cases.len());
        assert_eq!(frees, cases.len());
    }
}
