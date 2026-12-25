// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::atomic::{AtomicUsize, Ordering};

use dynwinrt::diagnostics::CoreRuntimeDiagnostics;
pub(crate) use dynwinrt::diagnostics::LiveGuard;
use pyo3::prelude::*;

pub(crate) static WINRT_VALUES: AtomicUsize = AtomicUsize::new(0);
pub(crate) static WINRT_ARRAYS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static WINRT_STRUCTS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static ASYNC_OPERATIONS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static EVENT_TOKENS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static COM_VALUES: AtomicUsize = AtomicUsize::new(0);
pub(crate) static COM_REFERENCES: AtomicUsize = AtomicUsize::new(0);
pub(crate) static COM_VARIANTS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static COM_SAFE_ARRAYS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static COM_ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static COM_SINKS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static COM_PENDING_COMPLETIONS: AtomicUsize = AtomicUsize::new(0);

type ThreadCounts = (usize, usize, usize, usize);
type WinRTCounts = (usize, usize, usize, usize, usize, usize, usize, usize);
type ComCounts = (usize, usize, usize, usize, usize, usize, usize);
type Win32Counts = (usize, usize, usize, usize, usize);

#[pyfunction]
pub(crate) fn _get_runtime_diagnostics(
    py: Python<'_>,
) -> PyResult<(ThreadCounts, WinRTCounts, ComCounts, Win32Counts)> {
    let thread = (
        crate::runtime::total_managed_apartment_depth(),
        crate::tracking::active_projected_scopes(),
        crate::tracking::apartment_tracked_objects(py)?,
        crate::runtime::cached_activation_factories(),
    );
    let core = CoreRuntimeDiagnostics::snapshot();
    let winrt = (
        WINRT_VALUES.load(Ordering::Relaxed),
        WINRT_ARRAYS.load(Ordering::Relaxed),
        WINRT_STRUCTS.load(Ordering::Relaxed),
        core.delegates,
        ASYNC_OPERATIONS.load(Ordering::Relaxed),
        core.async_pending_waits,
        core.memory_buffer_pins,
        EVENT_TOKENS.load(Ordering::Relaxed),
    );
    let com = (
        COM_VALUES.load(Ordering::Relaxed),
        COM_REFERENCES.load(Ordering::Relaxed),
        COM_VARIANTS.load(Ordering::Relaxed),
        COM_SAFE_ARRAYS.load(Ordering::Relaxed),
        COM_ALLOCATIONS.load(Ordering::Relaxed),
        COM_SINKS.load(Ordering::Relaxed),
        COM_PENDING_COMPLETIONS.load(Ordering::Relaxed),
    );
    let win32 = (
        core.win32_resources,
        core.win32_pending_io,
        core.win32_message_windows,
        core.win32_callbacks,
        core.win32_allocations,
    );
    Ok((thread, winrt, com, win32))
}
