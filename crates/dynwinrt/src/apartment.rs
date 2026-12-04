// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use windows::Win32::Foundation::CO_E_NOTINITIALIZED;
use windows::Win32::System::Com::{
    APTTYPE, APTTYPE_MTA, APTTYPE_NA, APTTYPEQUALIFIER, APTTYPEQUALIFIER_IMPLICIT_MTA,
    APTTYPEQUALIFIER_NA_ON_IMPLICIT_MTA, CoGetApartmentType, CoIncrementMTAUsage,
};

static IMPLICIT_MTA_ACTIVE: AtomicBool = AtomicBool::new(false);
static IMPLICIT_MTA_LOCK: Mutex<bool> = Mutex::new(false);

fn needs_implicit_mta() -> windows_core::Result<bool> {
    let mut apartment_type = APTTYPE::default();
    let mut qualifier = APTTYPEQUALIFIER::default();
    match unsafe { CoGetApartmentType(&mut apartment_type, &mut qualifier) } {
        Ok(()) => Ok(
            (apartment_type == APTTYPE_MTA && qualifier == APTTYPEQUALIFIER_IMPLICIT_MTA)
                || (apartment_type == APTTYPE_NA
                    && qualifier == APTTYPEQUALIFIER_NA_ON_IMPLICIT_MTA),
        ),
        Err(error) if error.code() == CO_E_NOTINITIALIZED => Ok(true),
        Err(error) => Err(error),
    }
}

fn acquire_implicit_mta() -> windows_core::Result<()> {
    let mut active = IMPLICIT_MTA_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if *active {
        return Ok(());
    }
    // Intentionally keep the process-wide MTA usage cookie until process exit
    // (matching windows-core::init_mta) so late GC drops and worker threads
    // never release COM objects after the implicit MTA has been torn down.
    let _cookie = unsafe { CoIncrementMTAUsage() }?;
    *active = true;
    IMPLICIT_MTA_ACTIVE.store(true, Ordering::Release);
    Ok(())
}

/// Ensure the calling thread can use WinRT without explicit `RoInitialize`.
///
/// Threads that already own an explicit COM apartment (STA or explicit MTA)
/// are left untouched and do not acquire a process-wide implicit MTA cookie.
/// Uninitialized threads, and threads only riding another thread's temporary
/// implicit MTA, lazily acquire one process-wide `CoIncrementMTAUsage` cookie
/// so WinRT works on the calling thread and worker threads while still
/// allowing the same thread to call `RoInitialize(RO_INIT_SINGLETHREADED)`.
pub(crate) fn ensure_winrt_apartment_win32() -> windows_core::Result<()> {
    if IMPLICIT_MTA_ACTIVE.load(Ordering::Acquire) {
        return Ok(());
    }
    if needs_implicit_mta()? {
        acquire_implicit_mta()?;
    }
    Ok(())
}

pub fn ensure_winrt_apartment() -> crate::Result<()> {
    ensure_winrt_apartment_win32().map_err(crate::Error::WindowsError)
}
