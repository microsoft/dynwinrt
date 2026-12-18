// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Arc;

use super::{
    Cleanup, Delivery, OwnedResource, ResultPolicy, ResultTarget, Type, Value, invalid_argument,
};
use crate::{
    abi::AbiValue,
    result::{Error, Result},
};

/// Upper bound on code units/bytes scanned when decoding a NUL-terminated
/// owned Win32 string output (`PWSTR*` / `PSTR*`).
pub const MAX_OWNED_STRING_CODE_UNITS: usize = 1024 * 1024;

windows_link::link!("kernel32.dll" "system" "MultiByteToWideChar" fn multi_byte_to_wide_char(
    code_page: u32,
    flags: u32,
    multi_byte_str: *const u8,
    multi_byte_len: i32,
    wide_char_str: *mut u16,
    wide_char_len: i32
) -> i32);

const CP_ACP: u32 = 0;
const MB_ERR_INVALID_CHARS: u32 = 0x0000_0008;

unsafe fn read_owned_wide_string(raw: usize) -> Result<String> {
    let ptr = raw as *const u16;
    let mut len = 0usize;
    loop {
        if len >= MAX_OWNED_STRING_CODE_UNITS {
            return Err(invalid_argument(
                "Owned Win32 wide string output exceeds the bounded maximum length without NUL terminator",
            ));
        }
        let unit = unsafe { ptr.add(len).read_unaligned() };
        if unit == 0 {
            break;
        }
        len += 1;
    }
    let mut units = Vec::new();
    units
        .try_reserve_exact(len)
        .map_err(|_| super::out_of_memory("owned Win32 wide string output"))?;
    for index in 0..len {
        units.push(unsafe { ptr.add(index).read_unaligned() });
    }
    String::from_utf16(&units).map_err(|_| {
        invalid_argument("Owned Win32 wide string output contains ill-formed UTF-16 surrogates")
    })
}

unsafe fn read_owned_ansi_string(raw: usize) -> Result<String> {
    let ptr = raw as *const u8;
    let mut len = 0usize;
    loop {
        if len >= MAX_OWNED_STRING_CODE_UNITS {
            return Err(invalid_argument(
                "Owned Win32 ANSI string output exceeds the bounded maximum length without NUL terminator",
            ));
        }
        let byte = unsafe { ptr.add(len).read() };
        if byte == 0 {
            break;
        }
        len += 1;
    }
    if len == 0 {
        return Ok(String::new());
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    if bytes.is_ascii() {
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(len)
            .map_err(|_| super::out_of_memory("owned Win32 ANSI string output"))?;
        owned.extend_from_slice(bytes);
        return String::from_utf8(owned)
            .map_err(|_| invalid_argument("Owned Win32 ANSI string output is not valid UTF-8"));
    }
    let src_len = i32::try_from(len)
        .map_err(|_| invalid_argument("Owned Win32 ANSI string output length overflow"))?;
    let required = unsafe {
        multi_byte_to_wide_char(
            CP_ACP,
            MB_ERR_INVALID_CHARS,
            ptr,
            src_len,
            std::ptr::null_mut(),
            0,
        )
    };
    if required <= 0 {
        return Err(Error::WindowsError(super::win32_failure(
            "MultiByteToWideChar failed while decoding owned ANSI string output",
        )));
    }
    let wide_len = required as usize;
    let mut units = Vec::new();
    units
        .try_reserve_exact(wide_len)
        .map_err(|_| super::out_of_memory("owned Win32 ANSI string decode buffer"))?;
    units.resize(wide_len, 0u16);
    let written = unsafe {
        multi_byte_to_wide_char(
            CP_ACP,
            MB_ERR_INVALID_CHARS,
            ptr,
            src_len,
            units.as_mut_ptr(),
            required,
        )
    };
    if written <= 0 || (written as usize) > wide_len {
        return Err(Error::WindowsError(super::win32_failure(
            "MultiByteToWideChar failed while copying owned ANSI string output",
        )));
    }
    units.truncate(written as usize);
    String::from_utf16(&units).map_err(|_| {
        invalid_argument("Owned Win32 ANSI string output decoded to ill-formed UTF-16")
    })
}

/// A defined owned result whose native cleanup failed.
#[derive(Debug)]
pub struct CleanupFailure {
    target: ResultTarget,
    resource: Arc<OwnedResource>,
    error: windows_core::Error,
}

impl CleanupFailure {
    pub fn target(&self) -> ResultTarget {
        self.target
    }

    pub fn resource(&self) -> &Arc<OwnedResource> {
        &self.resource
    }

    pub fn error(&self) -> &windows_core::Error {
        &self.error
    }
}

/// A Win32 invocation failure that retains resources needing cleanup retry.
#[derive(Debug)]
pub struct CallError {
    source: Error,
    cleanup_failures: Vec<CleanupFailure>,
}

impl CallError {
    pub fn message(&self) -> String {
        self.source.message()
    }

    pub fn source_error(&self) -> &Error {
        &self.source
    }

    /// Failures from the invocation. Resources remain in this list after a
    /// successful retry, with their shared owner marked closed.
    pub fn cleanup_failures(&self) -> &[CleanupFailure] {
        &self.cleanup_failures
    }

    /// Retries every failed cleanup, preserving failed owners for another retry.
    /// This never invokes the original native function again.
    pub fn retry_cleanup(&self) -> windows_core::Result<()> {
        let mut first_error = None;
        for failure in &self.cleanup_failures {
            if let Err(error) = failure.resource.close() {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl From<Error> for CallError {
    fn from(source: Error) -> Self {
        Self {
            source,
            cleanup_failures: Vec::new(),
        }
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for CallError {}

struct OwnedResult {
    target: ResultTarget,
    resource: Arc<OwnedResource>,
    cleanup_error: Option<windows_core::Error>,
}

#[derive(Default)]
pub(super) struct ResultOwners {
    pub(super) com_objects: Vec<Option<crate::ComObject>>,
    subsystem: Option<Arc<super::subsystem::SubsystemRetention>>,
    factory_origin: bool,
    owned: Vec<OwnedResult>,
    failures: Vec<CleanupFailure>,
}

impl ResultOwners {
    pub(super) fn prepare_com(&mut self, plan: &super::CallPlan) -> Result<()> {
        use super::subsystem::{SubsystemKind, SubsystemRetention};
        let count = plan.output_count();
        self.com_objects
            .try_reserve_exact(count)
            .map_err(|_| super::out_of_memory("COM result owners"))?;
        self.com_objects.resize_with(count, || None);
        // Acquire before dispatch, not while adopting an already-owned pointer.
        const IMF_SAMPLE: u128 = 0xc40a00f2_b93a_4d80_ae8c_5a1c634f58e4;
        const IMF_MEDIA_TYPE: u128 = 0x44ae0fa8_ea31_4109_8d2e_4cae4997c555;
        if plan.contract.results.iter().any(|result| {
            matches!(result.on_success,
            ResultPolicy::Defined { ownership: super::ResultOwnership::OwnedCom { iid }, .. }
                if matches!(u128::from_be_bytes(iid), IMF_SAMPLE | IMF_MEDIA_TYPE))
        }) {
            self.factory_origin = plan.dll().eq_ignore_ascii_case("mfplat.dll")
                && matches!(plan.entry_point(), "MFCreateSample" | "MFCreateMediaType")
                && count == 1
                && plan.input_count() == 0;
            self.subsystem = Some(Arc::new(SubsystemRetention::acquire_active(
                SubsystemKind::MediaFoundation,
            )?));
        }
        Ok(())
    }

    /// Safety: a defined non-null slot transfers one IUnknown-rooted reference.
    pub(super) unsafe fn capture_com(&mut self, index: usize, value: &AbiValue) {
        use windows_core::{IUnknown, Interface};
        let AbiValue::Pointer(pointer) = value else {
            unreachable!("validated COM output is pointer-shaped");
        };
        if !pointer.is_null() {
            // A caller-authored descriptor cannot establish verified QI provenance.
            let object = crate::ComObject::new(unsafe { IUnknown::from_raw(*pointer) });
            self.com_objects[index] =
                Some(object.with_subsystem_lease(self.subsystem.clone(), self.factory_origin));
        }
    }

    pub(super) fn reserve(&mut self, capacity: usize) -> Result<()> {
        self.owned
            .try_reserve_exact(capacity)
            .map_err(|_| super::out_of_memory("native result owners"))?;
        self.failures
            .try_reserve_exact(capacity)
            .map_err(|_| super::out_of_memory("native result cleanup failures"))
    }

    /// The caller has resolved the native result as defined and exclusively
    /// owned, with the exact cleanup matching its resource kind.
    pub(super) unsafe fn capture(
        &mut self,
        target: ResultTarget,
        value: &AbiValue,
        cleanup: &mut Cleanup,
        parent: Option<&Arc<OwnedResource>>,
    ) -> Result<()> {
        if !cleanup.owns_resource() {
            return Ok(());
        }
        let AbiValue::Pointer(pointer) = value else {
            unreachable!("validated owned result is pointer-shaped");
        };
        let bits = *pointer as usize;
        if cleanup.is_invalid_sentinel(bits) {
            return Ok(());
        }
        let mut resource = OwnedResource::try_new(bits, *cleanup)?;
        if let Some(parent) = parent {
            resource.retain_borrowed_parent(parent);
        }
        self.owned.push(OwnedResult {
            target,
            resource: Arc::new(resource),
            cleanup_error: None,
        });
        *cleanup = Cleanup::None;
        Ok(())
    }

    pub(super) fn decode(
        &mut self,
        target: ResultTarget,
        policy: ResultPolicy,
    ) -> Option<Result<Value>> {
        let owned = self.owned.iter_mut().find(|owned| owned.target == target)?;
        let ResultPolicy::Defined {
            ownership: super::ResultOwnership::Owned { .. },
            delivery,
        } = policy
        else {
            unreachable!("captured owner has a defined owned result policy");
        };
        Some(match delivery {
            Delivery::Deliver => Ok(Value::Resource(Arc::clone(&owned.resource))),
            Delivery::Discard => match owned.resource.close() {
                Ok(()) => Ok(Value::Discarded),
                Err(error) => {
                    owned.cleanup_error = Some(error.clone());
                    Err(Error::WindowsError(error))
                }
            },
        })
    }

    /// Decodes a NUL-terminated owned Win32 string output (`PWSTR*`/`PSTR*`)
    /// captured into `ResultOwners` and immediately frees its native pointer
    /// using the declared cleanup (`CoTaskMemFree` / `LocalFree`).
    ///
    /// Strictly honors the resolved [`ResultPolicy`]: `Undefined` leaves the
    /// slot untouched (never invoking allocator cleanup on unverified failure
    /// memory), while explicit owned `Delivery::Discard` closes any captured
    /// pointer and preserves retryable [`CleanupFailure`] records on error.
    pub(super) fn decode_owned_string(
        &mut self,
        target: ResultTarget,
        typ: Type,
        nullable: bool,
        policy: ResultPolicy,
    ) -> Result<Value> {
        let owned = self.owned.iter_mut().find(|owned| owned.target == target);
        match policy {
            ResultPolicy::Undefined {} => {
                debug_assert!(
                    owned.is_none(),
                    "undefined owned string result policy must not capture cleanup ownership"
                );
                Ok(Value::Unavailable)
            }
            ResultPolicy::Defined {
                ownership: super::ResultOwnership::Owned { .. },
                delivery: Delivery::Discard,
            } => {
                if let Some(owned) = owned {
                    if let Err(error) = owned.resource.close() {
                        owned.cleanup_error = Some(error.clone());
                        return Err(Error::WindowsError(error));
                    }
                }
                Ok(Value::Discarded)
            }
            ResultPolicy::Defined {
                ownership: super::ResultOwnership::Owned { .. },
                delivery: Delivery::Deliver,
            } => {
                let Some(owned) = owned else {
                    return if nullable {
                        Ok(Value::Null)
                    } else {
                        Err(invalid_argument(
                            "Non-nullable owned Win32 string output returned NULL",
                        ))
                    };
                };
                let decoded = {
                    let lease = owned.resource.lease(owned.resource.cleanup())?;
                    let raw = lease.raw();
                    match typ {
                        Type::OwnedWideString => unsafe { read_owned_wide_string(raw) },
                        Type::OwnedAnsiString => unsafe { read_owned_ansi_string(raw) },
                        _ => Err(invalid_argument(
                            "decode_owned_string requires OwnedWideString or OwnedAnsiString",
                        )),
                    }
                }?;
                if let Err(error) = owned.resource.close() {
                    owned.cleanup_error = Some(error.clone());
                    return Err(Error::WindowsError(error));
                }
                Ok(Value::String(decoded))
            }
            ResultPolicy::Defined { .. } => Err(invalid_argument(
                "Owned Win32 string output requires owned result ownership",
            )),
        }
    }

    pub(super) fn into_error(mut self, source: Error) -> CallError {
        for owned in self.owned {
            let error = owned.cleanup_error.or_else(|| owned.resource.close().err());
            if let Some(error) = error {
                self.failures.push(CleanupFailure {
                    target: owned.target,
                    resource: owned.resource,
                    error,
                });
            }
        }
        CallError {
            source,
            cleanup_failures: self.failures,
        }
    }
}

#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn test_cleanup_failure_plan() -> Result<Arc<super::CallPlan>> {
    use super::{
        CallContract, CallPlan, CallPlanSpec, CallingConvention, ResultContract, ResultOwnership,
        SuccessRule, Type,
    };
    use windows::Win32::{
        Foundation::{HANDLE_FLAG_PROTECT_FROM_CLOSE, SetHandleInformation},
        System::Threading::CreateEventW,
    };

    unsafe extern "system" fn protected_output() -> *mut std::ffi::c_void {
        let handle = unsafe { CreateEventW(None, true, false, None) }.unwrap();
        unsafe {
            SetHandleInformation(
                handle,
                HANDLE_FLAG_PROTECT_FROM_CLOSE.0,
                HANDLE_FLAG_PROTECT_FROM_CLOSE,
            )
        }
        .unwrap();
        handle.0
    }

    let spec = CallPlanSpec {
        dll: "kernel32.dll".into(),
        entry_point: "GetLastError".into(),
        parameters: Vec::new(),
        return_type: Some(Type::Handle),
        return_cleanup: Cleanup::CloseHandle,
        success_rule: SuccessRule::ReturnNonNull,
        capture_last_error: false,
        calling_convention: CallingConvention::System,
        parameter_aggregates: Vec::new(),
        return_aggregate: None,
    };
    let contract = CallContract::current(
        vec![ResultContract {
            target: ResultTarget::Return {},
            on_success: ResultPolicy::discarded(ResultOwnership::Owned {
                cleanup: dynwinrt_win32_contracts::Cleanup::CloseHandle,
            }),
            on_failure: ResultPolicy::Undefined {},
            overrides: Vec::new(),
        }],
        Vec::new(),
    );
    let mut plan = Arc::try_unwrap(unsafe { CallPlan::new_with_contract(spec, contract) }?)
        .expect("unshared test plan");
    plan.function = protected_output as *const () as usize;
    plan.dll = "test".into();
    plan.entry_point = "cleanupFailure".into();
    Ok(Arc::new(plan))
}
