// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::ffi::c_void;

use windows::Storage::Streams::{Buffer, IBuffer, IBufferFactory};
use windows_core::{HRESULT, IUnknown, Interface};

use crate::{Error, Result, WinRTValue};

windows_core::imp::define_interface!(
    IBufferByteAccess,
    IBufferByteAccessVtbl,
    0x905a0fef_bc53_11df_8c49_001e4fc686da
);
windows_core::imp::interface_hierarchy!(IBufferByteAccess, IUnknown);

#[repr(C)]
pub struct IBufferByteAccessVtbl {
    base__: windows_core::IUnknown_Vtbl,
    buffer: unsafe extern "system" fn(*mut c_void, *mut *mut u8) -> HRESULT,
}

fn validate_bounds(length: u32, capacity: u32) -> Result<usize> {
    if length > capacity {
        return Err(Error::InvalidIBufferBounds { length, capacity });
    }
    let len = isize::try_from(length).map_err(|_| {
        Error::WindowsError(windows_core::Error::new(
            windows_core::HRESULT(0x80070057u32 as i32),
            format!(
                "IBuffer length {length} exceeds maximum supported slice length {}",
                isize::MAX
            ),
        ))
    })?;
    Ok(len as usize)
}

fn query_byte_access(owner: &IUnknown) -> Result<IBufferByteAccess> {
    owner.cast().map_err(Error::WindowsError)
}

fn query_byte_pointer(owner: &IBuffer) -> Result<(IBufferByteAccess, *mut u8)> {
    let owner: IUnknown = owner.cast().map_err(Error::WindowsError)?;
    let access = query_byte_access(&owner)?;
    let mut bytes = std::ptr::null_mut();
    unsafe { (Interface::vtable(&access).buffer)(Interface::as_raw(&access), &mut bytes) }
        .ok()
        .map_err(Error::WindowsError)?;
    Ok((access, bytes))
}

#[cfg(test)]
fn copy_borrowed_bytes(bytes: *const u8, length: usize) -> Result<Vec<u8>> {
    if length == 0 {
        return Ok(Vec::new());
    }
    if bytes.is_null() {
        return Err(Error::NullIBufferPointer { length });
    }

    let mut copy = vec![0; length];
    unsafe { std::ptr::copy_nonoverlapping(bytes, copy.as_mut_ptr(), length) };
    Ok(copy)
}

/// Owns live COM references to a WinRT `Windows.Storage.Streams.IBuffer` and
/// its `IBufferByteAccess` interface, exposing the validated byte span
/// captured at acquisition time.
pub struct IBufferLease {
    _ibuffer: IBuffer,
    _access: IBufferByteAccess,
    ptr: *mut u8,
    len: usize,
    capacity: usize,
}

impl IBufferLease {
    /// Number of initialized bytes (`IBuffer.Length`) validated against `Capacity`.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Backing allocation capacity (`IBuffer.Capacity`) in bytes.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Non-null pointer to the start of the buffer (returns a valid dangling
    /// pointer when `len == 0` and the underlying COM object returned null).
    pub fn as_ptr(&self) -> *const u8 {
        if self.len == 0 && self.ptr.is_null() {
            std::ptr::NonNull::<u8>::dangling().as_ptr()
        } else {
            self.ptr
        }
    }

    /// Non-null mutable pointer to the start of the buffer (returns a valid
    /// dangling pointer when `len == 0` and the underlying COM object returned null).
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        if self.len == 0 && self.ptr.is_null() {
            std::ptr::NonNull::<u8>::dangling().as_ptr()
        } else {
            self.ptr
        }
    }

    /// Borrow the initialized bytes (`0..len`) while this lease is alive.
    pub fn as_slice(&self) -> &[u8] {
        if self.len == 0 {
            &[]
        } else {
            // Safety: `acquire_ibuffer_lease` verified `ptr` is non-null when
            // `len > 0`, `len <= capacity`, and `len <= isize::MAX`, and
            // `_ibuffer` + `_access` keep the backing allocation alive for `&self`.
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
    }
}

/// Acquire an owned lease over a WinRT `Windows.Storage.Streams.IBuffer` and
/// its `IBufferByteAccess` byte pointer, validating `Length <= Capacity` and
/// rejecting null pointers for non-empty buffers.
pub fn acquire_ibuffer_lease(value: &WinRTValue) -> Result<IBufferLease> {
    let object = value
        .as_object()
        .ok_or_else(|| Error::ExpectedIBuffer(value.get_type_kind()))?;
    let buffer: IBuffer = object.cast().map_err(Error::WindowsError)?;
    let capacity = buffer.Capacity().map_err(Error::WindowsError)?;
    let length = buffer.Length().map_err(Error::WindowsError)?;
    let len = validate_bounds(length, capacity)?;
    let (access, ptr) = query_byte_pointer(&buffer)?;
    if len > 0 && ptr.is_null() {
        return Err(Error::NullIBufferPointer { length: len });
    }
    Ok(IBufferLease {
        _ibuffer: buffer,
        _access: access,
        ptr,
        len,
        capacity: capacity as usize,
    })
}

/// Copy the initialized bytes from a WinRT `Windows.Storage.Streams.IBuffer`.
///
/// The native byte pointer is borrowed from the buffer and remains internal to
/// this function. The owning `IBuffer` and its `IBufferByteAccess` interface are
/// retained until the copy completes.
pub fn copy_from_ibuffer(value: &WinRTValue) -> Result<Vec<u8>> {
    let lease = acquire_ibuffer_lease(value)?;
    Ok(lease.as_slice().to_vec())
}

/// Create an owned WinRT `IBuffer` whose `Length` and `Capacity` equal the
/// number of copied input bytes.
pub fn copy_to_ibuffer(bytes: &[u8]) -> Result<WinRTValue> {
    let length =
        u32::try_from(bytes.len()).map_err(|_| Error::IBufferInputTooLarge(bytes.len()))?;
    crate::apartment::ensure_winrt_apartment()?;
    // Buffer::Create caches a factory whose DLL can unload at RoUninitialize.
    // Use the same activation loader, but keep the factory local to this call.
    let buffer: Buffer = {
        let factory =
            windows_core::factory::<Buffer, IBufferFactory>().map_err(Error::WindowsError)?;
        let mut result = std::ptr::null_mut();
        unsafe {
            (factory.vtable().Create)(factory.as_raw(), length, &mut result)
                .and_then(|| windows_core::Type::from_abi(result))
        }
        .map_err(Error::WindowsError)?
    };
    let ibuffer: IBuffer = buffer.cast().map_err(Error::WindowsError)?;
    let (_access, destination) = query_byte_pointer(&ibuffer)?;

    if !bytes.is_empty() {
        if destination.is_null() {
            return Err(Error::NullIBufferPointer {
                length: bytes.len(),
            });
        }
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), destination, bytes.len()) };
    }
    ibuffer.SetLength(length).map_err(Error::WindowsError)?;

    debug_assert_eq!(ibuffer.Length().ok(), Some(length));
    debug_assert_eq!(ibuffer.Capacity().ok(), Some(length));
    Ok(WinRTValue::object_with_iid(
        ibuffer.into(),
        IBuffer::IID,
        true,
    ))
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;

    use windows::Foundation::Uri;
    use windows_core::{GUID, HRESULT, IUnknown, Interface};

    use super::*;
    use crate::com_helpers::{E_NOINTERFACE, E_POINTER, S_OK};

    #[repr(C)]
    struct NullByteAccessQuery {
        vtable: *const windows_core::IUnknown_Vtbl,
        ref_count: windows_core::imp::RefCount,
    }

    impl NullByteAccessQuery {
        const VTABLE: windows_core::IUnknown_Vtbl = windows_core::IUnknown_Vtbl {
            QueryInterface: Self::query_interface,
            AddRef: Self::add_ref,
            Release: Self::release,
        };

        fn new() -> IUnknown {
            let object = Box::new(Self {
                vtable: &Self::VTABLE,
                ref_count: windows_core::imp::RefCount::new(1),
            });
            unsafe { IUnknown::from_raw(Box::into_raw(object).cast()) }
        }

        unsafe fn from_ptr(this: *mut c_void) -> &'static Self {
            unsafe { &*(this as *const Self) }
        }

        unsafe extern "system" fn query_interface(
            this: *mut c_void,
            iid: *const GUID,
            result: *mut *mut c_void,
        ) -> HRESULT {
            if iid.is_null() || result.is_null() {
                return E_POINTER;
            }

            unsafe {
                *result = std::ptr::null_mut();
                if *iid == IUnknown::IID {
                    *result = this;
                    Self::from_ptr(this).ref_count.add_ref();
                    S_OK
                } else if *iid == IBufferByteAccess::IID {
                    S_OK
                } else {
                    E_NOINTERFACE
                }
            }
        }

        unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
            unsafe { Self::from_ptr(this).ref_count.add_ref() }
        }

        unsafe extern "system" fn release(this: *mut c_void) -> u32 {
            unsafe {
                let object = Self::from_ptr(this);
                let remaining = object.ref_count.release();
                if remaining == 0 {
                    drop(Box::from_raw(this as *mut Self));
                }
                remaining
            }
        }
    }

    #[test]
    fn validates_length_does_not_exceed_capacity() {
        assert_eq!(validate_bounds(0, 0).unwrap(), 0);
        assert_eq!(validate_bounds(3, 4).unwrap(), 3);
        assert!(matches!(
            validate_bounds(5, 4),
            Err(Error::InvalidIBufferBounds {
                length: 5,
                capacity: 4
            })
        ));
        let max_valid = u32::try_from(isize::MAX).unwrap_or(u32::MAX);
        assert_eq!(
            validate_bounds(max_valid, max_valid).unwrap(),
            max_valid as usize
        );
        #[cfg(target_pointer_width = "32")]
        {
            let overflow = (isize::MAX as u32) + 1;
            let error = validate_bounds(overflow, overflow).unwrap_err();
            assert!(matches!(error, Error::WindowsError(_)));
            assert!(error.message().contains("0x80070057"));
        }
    }

    #[test]
    fn handles_null_borrowed_pointers_without_dereferencing_them() {
        assert_eq!(
            copy_borrowed_bytes(std::ptr::null(), 0).unwrap(),
            Vec::<u8>::new()
        );
        assert!(matches!(
            copy_borrowed_bytes(std::ptr::null(), 1),
            Err(Error::NullIBufferPointer { length: 1 })
        ));
    }

    #[test]
    fn rejects_successful_query_interface_with_null_output() {
        let owner = NullByteAccessQuery::new();
        let error = query_byte_access(&owner).unwrap_err();
        assert!(matches!(error, Error::WindowsError(_)));
        assert!(error.message().contains("0x80004003"));
    }

    #[test]
    fn copies_empty_and_binary_buffers() -> Result<()> {
        let empty = copy_to_ibuffer(&[])?;
        assert_eq!(copy_from_ibuffer(&empty)?, Vec::<u8>::new());

        let expected = vec![0, 1, 2, 0, 0xff, 0x80, 3];
        let buffer = copy_to_ibuffer(&expected)?;
        assert_eq!(copy_from_ibuffer(&buffer)?, expected);
        Ok(())
    }

    #[test]
    fn returned_copy_outlives_owner() -> Result<()> {
        let buffer = copy_to_ibuffer(&[9, 8, 7, 0])?;
        let bytes = copy_from_ibuffer(&buffer)?;
        drop(buffer);
        assert_eq!(bytes, [9, 8, 7, 0]);
        Ok(())
    }

    #[test]
    fn input_is_copied() -> Result<()> {
        let mut input = vec![1, 2, 3];
        let buffer = copy_to_ibuffer(&input)?;
        input.fill(9);
        assert_eq!(copy_from_ibuffer(&buffer)?, [1, 2, 3]);
        Ok(())
    }

    #[test]
    fn rejects_non_ibuffer_objects() {
        let uri = Uri::CreateUri(&"https://example.com".into()).unwrap();
        let value = WinRTValue::object(uri.cast().unwrap());
        let error = copy_from_ibuffer(&value).unwrap_err();
        assert!(matches!(error, Error::WindowsError(_)));
        assert!(error.message().contains("0x80004002"));
    }

    #[test]
    fn rejects_non_object_values() {
        let error = copy_from_ibuffer(&WinRTValue::U8(1)).unwrap_err();
        assert!(matches!(error, Error::ExpectedIBuffer(_)));
    }

    #[test]
    fn lease_outlives_value_and_reflects_in_place_writes() -> Result<()> {
        let buffer = copy_to_ibuffer(&[1, 2, 3, 4])?;
        let mut lease = acquire_ibuffer_lease(&buffer)?;
        assert_eq!(lease.len(), 4);
        assert_eq!(lease.capacity(), 4);
        assert_eq!(lease.as_slice(), &[1, 2, 3, 4]);

        unsafe {
            *lease.as_mut_ptr().add(1) = 99;
        }
        assert_eq!(copy_from_ibuffer(&buffer)?, &[1, 99, 3, 4]);

        // Lease owns its own IBuffer and IBufferByteAccess refs.
        drop(buffer);
        assert_eq!(lease.as_slice(), &[1, 99, 3, 4]);

        let empty = copy_to_ibuffer(&[])?;
        let mut empty_lease = acquire_ibuffer_lease(&empty)?;
        assert!(empty_lease.is_empty());
        assert!(!empty_lease.as_ptr().is_null());
        assert!(!empty_lease.as_mut_ptr().is_null());
        assert_eq!(empty_lease.as_slice(), &[] as &[u8]);
        Ok(())
    }
}
