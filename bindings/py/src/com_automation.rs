// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Safe Classic COM Automation & OLE value types for `dynwinrt.com`.
//!
//! Exposes `DynComVariant`, `DynComSafeArrayBound`, `DynComSafeArray`,
//! `DynComPropVariant`, `DynComDispatchParams`, `DynComExcepInfo`,
//! `DynComDispatchInvokeResult`, `DynComStatStg`, `DynComFormatEtc`,
//! `DynComStgMedium`, and `DynComAudioFormat`.
//!
//! All COM operations (`AddRef`, `QueryInterface`, `Release`, `VariantClear`,
//! `PropVariantClear`, `SafeArrayCreate`/`Copy`/`Destroy`, `ReleaseStgMedium`)
//! run outside internal Rust mutexes and detached from the Python GIL via
//! `detach_native()`. Every COM-interface-bearing Automation wrapper enforces
//! `ComOwner` apartment affinity, registers in the thread-local apartment drain
//! list, and routes foreign-thread drops back through `ForeignComDropQueue`.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::{
    Arc, Mutex, MutexGuard, Weak,
    atomic::{AtomicIsize, Ordering},
};
use std::thread::{self, ThreadId};

#[cfg(test)]
use pyo3::exceptions::PyOSError;
use pyo3::exceptions::{PyOverflowError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyByteArray, PyBytes, PyList, PySequence, PyString, PyTuple};
use windows::Win32::Foundation::E_POINTER;
use windows::Win32::System::Com::IDispatch;
use windows::core::{HRESULT, IUnknown, Interface as _};

use crate::com::{DetachedComError, map_com_error};
use crate::com_borrowed::{
    ExtractionContext, OwnedContextSlot, clone_slots_on_owner_thread, ensure_slots_idle_off_gil,
    ensure_slots_idle_py,
};
use crate::com_input::{
    parse_bool_strict, parse_f32_strict, parse_f64_strict, parse_guid, parse_i8, parse_i16,
    parse_i32, parse_i64, parse_u8, parse_u16, parse_u32, parse_u64, snapshot_bytes_like,
};
use crate::com_value::{
    ComInvocationPin, ComOwner, ComValueKind, DetachedPinList, DynComValue, ForeignComDropQueue,
    ForeignDropPayload, PinnedComArg, current_thread_foreign_drops, decrement_tracked_handle,
    drain_foreign_com_drops, enqueue_foreign_payload, increment_tracked_handle,
};
use crate::diagnostics::{self, LiveGuard};
use crate::runtime::{
    SameThreadNative, WinGUID, detach_native, log_unsafe_native_owner_drop, python_gil_usable,
    total_managed_apartment_depth,
};

// ======================================================================
// Pure-native Send/SameThreadNative carrier, off-GIL finalizer drop,
// reentrant thread lock & fail-closed COM-interface probes
// ======================================================================

/// Wrapper carrying pure native COM/WinRT values (never any Python `'py`
/// handle) across `detach_native()` or `ForeignComDropQueue`.
///
/// Safety: Callers must ensure apartment-bound COM values are accessed and
/// dropped only on their verified owning OS thread and COM apartment.
pub(crate) struct NativeSend<T>(pub(crate) T);

unsafe impl<T> Send for NativeSend<T> {}
unsafe impl<T> SameThreadNative for NativeSend<T> {}

/// Drop a pure native COM/WinRT payload detached from the Python GIL whenever
/// the current OS thread is attached to an active Python interpreter (for
/// example inside `tp_dealloc` / GC finalizers). When already detached off-GIL
/// or during interpreter shutdown, drops directly without attempting to attach.
pub(crate) fn drop_detached_if_attached<T: SameThreadNative>(payload: T) {
    let mut slot = Some(payload);
    if python_gil_usable() {
        let _ = Python::try_attach(|py| {
            if let Some(item) = slot.take() {
                detach_native(py, item, drop);
            }
        });
    }
    if let Some(item) = slot.take() {
        drop(item);
    }
}

/// Run a pure native operation detached from the Python GIL whenever the
/// current OS thread is attached to an active Python interpreter, or run it
/// directly when already off-GIL (e.g. in pure Rust unit tests).
pub(crate) fn run_detached_if_attached<I, O, F>(payload: I, operation: F) -> O
where
    I: SameThreadNative,
    O: SameThreadNative,
    F: FnOnce(I) -> O + Send,
{
    let mut input = Some((payload, operation));
    let mut output = None;
    if python_gil_usable() {
        let _ = Python::try_attach(|py| {
            if let Some((item, op)) = input.take() {
                output = Some(detach_native(py, item, op));
            }
        });
    }
    if let Some(res) = output {
        return res;
    }
    let (item, op) = input.take().expect("run_detached_if_attached input");
    op(item)
}

/// RAII guard that resets `releasing = false` on drop even if a detached
/// operation unwinds unexpectedly.
struct ReleasingReset<'a, S> {
    mutex: &'a Mutex<S>,
    clear: fn(&mut S),
}

impl<S> Drop for ReleasingReset<'_, S> {
    fn drop(&mut self) {
        let mut guard = self
            .mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (self.clear)(&mut guard);
    }
}

/// Bounded zero-callback pure-ABI `VARIANT` classification delegating directly
/// to core `VariantValue::may_hold_com_interfaces()` (never invokes `AddRef`,
/// `QueryInterface`, `Release`, `VariantCopy`, `SafeArrayAccessData`,
/// `SafeArrayLock`, or `RoOriginateErrorW`/`GetErrorInfo`).
///
/// `VT_UNKNOWN(NULL)`, `VT_DISPATCH(NULL)`, scalar `VARIANT`s, scalar/empty
/// `SAFEARRAY`s, and bounded pure-scalar/null `SAFEARRAY`s return `false`;
/// non-null interfaces, unsupported `VARTYPE`s, invalid headers, and
/// oversized/deeply-nested `SAFEARRAY`s fail closed (`true`).
pub(crate) fn variant_has_com_interfaces_off_gil(value: &dynwinrt::com::VariantValue) -> bool {
    value.may_hold_com_interfaces()
}

/// Bounded zero-callback pure-ABI `SAFEARRAY` classification delegating
/// directly to core `SafeArrayValue::may_hold_com_interfaces()` (never invokes
/// `AddRef`, `QueryInterface`, `Release`, `SafeArrayAccessData`,
/// `SafeArrayLock`, or `RoOriginateErrorW`/`GetErrorInfo`).
pub(crate) fn safe_array_has_com_interfaces_off_gil(value: &dynwinrt::com::SafeArrayValue) -> bool {
    value.may_hold_com_interfaces()
}

const MAX_CONTEXT_CAPTURE_DEPTH: usize = 8;

/// Recursively capture canonical `OwnedContextSlot` provenance for any COM
/// interfaces held inside `value` (including nested `VT_ARRAY` / `VT_VARIANT`).
///
/// Returns `Some(slots)` ONLY when every nested container was completely
/// inspected; returns `None` if recursion depth was exhausted or native
/// inspection failed, requiring callers to fail closed (conservatively inherit
/// parent provenance or reject parentless native outputs).
///
/// MUST be called off-GIL on the verified owning COM apartment thread (`owner`).
pub(crate) fn capture_variant_context_slots_off_gil(
    value: &dynwinrt::com::VariantValue,
    owner: ComOwner,
) -> Option<Vec<OwnedContextSlot>> {
    capture_variant_context_slots_depth(value, owner, MAX_CONTEXT_CAPTURE_DEPTH)
}

fn capture_variant_context_slots_depth(
    value: &dynwinrt::com::VariantValue,
    owner: ComOwner,
    depth: usize,
) -> Option<Vec<OwnedContextSlot>> {
    if !variant_has_com_interfaces_off_gil(value) {
        return Some(Vec::new());
    }
    if depth == 0 {
        return None;
    }
    let data = value.data().ok()?;
    match data {
        dynwinrt::com::VariantData::Unknown(Some(unk))
        | dynwinrt::com::VariantData::Dispatch(Some(unk)) => {
            Some(vec![OwnedContextSlot::for_object_off_gil(&unk, owner)])
        }
        dynwinrt::com::VariantData::SafeArray(sa) => {
            capture_safearray_context_slots_depth(&sa, owner, depth - 1)
        }
        _ => Some(Vec::new()),
    }
}

/// Recursively capture canonical `OwnedContextSlot` provenance for any COM
/// interfaces held inside a `SAFEARRAY` (including nested `VT_VARIANT` arrays).
///
/// Returns `Some(slots)` ONLY when inspection completed cleanly; returns `None`
/// on depth exhaustion or read failure so callers fail closed.
///
/// MUST be called off-GIL on the verified owning COM apartment thread (`owner`).
pub(crate) fn capture_safearray_context_slots_off_gil(
    value: &dynwinrt::com::SafeArrayValue,
    owner: ComOwner,
) -> Option<Vec<OwnedContextSlot>> {
    capture_safearray_context_slots_depth(value, owner, MAX_CONTEXT_CAPTURE_DEPTH)
}

fn capture_safearray_context_slots_depth(
    value: &dynwinrt::com::SafeArrayValue,
    owner: ComOwner,
    depth: usize,
) -> Option<Vec<OwnedContextSlot>> {
    if !safe_array_has_com_interfaces_off_gil(value) {
        return Some(Vec::new());
    }
    if depth == 0 {
        return None;
    }
    let elems = value.elements().ok()?;
    let mut slots = Vec::new();
    for elem in elems {
        match elem {
            dynwinrt::com::SafeArrayElementValue::Unknown(Some(unk))
            | dynwinrt::com::SafeArrayElementValue::Dispatch(Some(unk)) => {
                slots.push(OwnedContextSlot::for_object_off_gil(&unk, owner));
            }
            dynwinrt::com::SafeArrayElementValue::Variant(v) => {
                slots.extend(capture_variant_context_slots_depth(&v, owner, depth - 1)?);
            }
            _ => {}
        }
    }
    Some(slots)
}

pub(crate) fn resolve_extracted_context_slots(
    py: Python<'_>,
    has_com: bool,
    captured: Option<Vec<OwnedContextSlot>>,
    context: &ExtractionContext<'_>,
    op: &str,
) -> PyResult<Vec<OwnedContextSlot>> {
    if !has_com {
        if let Some(slots) = captured
            && !slots.is_empty()
        {
            detach_native(py, NativeSend(slots), drop);
        }
        return Ok(Vec::new());
    }
    match captured {
        Some(mut slots) => {
            context.inherit_subsystems(&mut slots);
            Ok(slots)
        }
        None if !context.parents.is_empty() => {
            let mut slots = clone_slots_on_owner_thread(context.parents, op)?;
            for slot in &mut slots {
                slot.factory_origin = false;
            }
            Ok(slots)
        }
        None => Err(PyRuntimeError::new_err(format!(
            "{op}: cannot verify borrowed-copy context provenance for deeply nested or unreadable COM Automation value"
        ))),
    }
}

/// Zero-callback pure-ABI `PROPVARIANT` classification delegating directly to
/// core `PropVariantValue::may_hold_com_interfaces()` (never invokes COM
/// methods or `RoOriginateErrorW`/`GetErrorInfo`).
pub(crate) fn propvariant_has_com_interfaces_off_gil(
    value: &dynwinrt::com::PropVariantValue,
) -> bool {
    value.may_hold_com_interfaces()
}

/// Bounded zero-callback pure-ABI tag classification across all
/// `dynwinrt::com::Value` variants (never invokes COM methods or
/// `RoOriginateErrorW`/`GetErrorInfo`). Fails closed on unknown, oversized, or
/// interface-capable tags.
pub(crate) fn value_has_com_interfaces_off_gil(value: &dynwinrt::com::Value) -> bool {
    match value {
        dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Object(_)) => true,
        dynwinrt::com::Value::WinRt(
            dynwinrt::WinRTValue::Null
            | dynwinrt::WinRTValue::Bool(_)
            | dynwinrt::WinRTValue::I8(_)
            | dynwinrt::WinRTValue::U8(_)
            | dynwinrt::WinRTValue::I16(_)
            | dynwinrt::WinRTValue::U16(_)
            | dynwinrt::WinRTValue::I32(_)
            | dynwinrt::WinRTValue::U32(_)
            | dynwinrt::WinRTValue::I64(_)
            | dynwinrt::WinRTValue::U64(_)
            | dynwinrt::WinRTValue::F32(_)
            | dynwinrt::WinRTValue::F64(_)
            | dynwinrt::WinRTValue::HResult(_)
            | dynwinrt::WinRTValue::Guid(_)
            | dynwinrt::WinRTValue::HString(_)
            | dynwinrt::WinRTValue::RawPtr(_),
        ) => false,
        // Any other WinRT value (Async, Array, Struct, etc.) fails closed without callbacks.
        dynwinrt::com::Value::WinRt(_) => true,
        dynwinrt::com::Value::Variant(v) => variant_has_com_interfaces_off_gil(v),
        dynwinrt::com::Value::SafeArray(sa) => safe_array_has_com_interfaces_off_gil(sa),
        dynwinrt::com::Value::PropVariant(pv) => propvariant_has_com_interfaces_off_gil(pv),
        dynwinrt::com::Value::DispatchParams(dp) => dp.may_hold_com_interfaces(),
        dynwinrt::com::Value::Buffer(buf) => buf.may_hold_com_interfaces(),
        dynwinrt::com::Value::StgMedium(sm) => !sm.is_agile(),
        dynwinrt::com::Value::Bstr(_)
        | dynwinrt::com::Value::NativeStruct(_)
        | dynwinrt::com::Value::NativeUnion(_)
        | dynwinrt::com::Value::ExcepInfo(_)
        | dynwinrt::com::Value::StatStg(_)
        | dynwinrt::com::Value::FormatEtc(_)
        | dynwinrt::com::Value::AudioFormat(_) => false,
    }
}

fn check_not_dispatched_on_other_thread(
    dispatch_owner: Option<ThreadId>,
    type_name: &str,
) -> PyResult<()> {
    if let Some(owner) = dispatch_owner
        && owner != thread::current().id()
    {
        return Err(PyRuntimeError::new_err(format!(
            "{type_name} is currently in use by an active native COM invocation on another thread"
        )));
    }
    Ok(())
}

// ======================================================================
// Per-thread COM apartment drain registry for Automation wrappers
// ======================================================================

enum TrackedAutomationOwner {
    Variant(Weak<VariantHolderInner>),
    SafeArray(Weak<SafeArrayHolderInner>),
    DispatchParams(Weak<DispatchParamsHolderInner>),
    DispatchInvokeResult(Weak<DispatchInvokeResultInner>),
}

impl TrackedAutomationOwner {
    fn is_live(&self) -> bool {
        match self {
            Self::Variant(w) => w.strong_count() > 0,
            Self::SafeArray(w) => w.strong_count() > 0,
            Self::DispatchParams(w) => w.strong_count() > 0,
            Self::DispatchInvokeResult(w) => w.strong_count() > 0,
        }
    }

    fn is_busy(&self) -> bool {
        match self {
            Self::Variant(w) => w.upgrade().is_some_and(|inner| {
                inner.lease.load(Ordering::Acquire) != 0
                    || inner
                        .state
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .releasing
            }),
            Self::SafeArray(w) => w.upgrade().is_some_and(|inner| {
                inner.lease.load(Ordering::Acquire) != 0
                    || inner
                        .state
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .releasing
            }),
            Self::DispatchParams(w) => w.upgrade().is_some_and(|inner| {
                inner.lease.load(Ordering::Acquire) != 0
                    || inner
                        .state
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .releasing
            }),
            Self::DispatchInvokeResult(w) => w.upgrade().is_some_and(|inner| {
                inner
                    .state
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .releasing
            }),
        }
    }

    fn release_detached(&self, py: Python<'_>) -> Option<PyResult<()>> {
        match self {
            Self::Variant(w) => w.upgrade().map(|inner| inner.release_detached(py)),
            Self::SafeArray(w) => w.upgrade().map(|inner| inner.release_detached(py)),
            Self::DispatchParams(w) => w.upgrade().map(|inner| inner.release_detached(py)),
            Self::DispatchInvokeResult(w) => w.upgrade().map(|inner| inner.release_detached(py)),
        }
    }
}

thread_local! {
    static COM_APARTMENT_AUTOMATION: RefCell<Vec<TrackedAutomationOwner>> =
        const { RefCell::new(Vec::new()) };
}

fn track_automation_owner(
    entry: TrackedAutomationOwner,
    foreign_drops: &Option<Arc<ForeignComDropQueue>>,
) -> bool {
    if total_managed_apartment_depth() == 0 {
        return false;
    }
    let pushed = COM_APARTMENT_AUTOMATION
        .try_with(|list| {
            if let Ok(mut list) = list.try_borrow_mut() {
                if list.len() >= 256 {
                    list.retain(TrackedAutomationOwner::is_live);
                }
                list.push(entry);
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    if pushed {
        increment_tracked_handle(foreign_drops);
    }
    pushed
}

pub(crate) fn has_pending_apartment_automation() -> bool {
    COM_APARTMENT_AUTOMATION
        .try_with(|list| list.try_borrow().is_ok_and(|entries| !entries.is_empty()))
        .unwrap_or(false)
}

pub(crate) fn drain_com_apartment_automation(py: Python<'_>) -> PyResult<bool> {
    let batch = COM_APARTMENT_AUTOMATION
        .try_with(|list| {
            list.try_borrow_mut()
                .map(|mut entries| std::mem::take(&mut *entries))
                .map_err(|_| {
                    PyRuntimeError::new_err(
                        "COM apartment automation registry is already borrowed on this thread",
                    )
                })
        })
        .map_err(|_| {
            PyRuntimeError::new_err(
                "COM apartment automation registry is unavailable during thread teardown",
            )
        })??;
    if batch.is_empty() {
        return Ok(false);
    }

    // Preflight: fail closed before releasing if any Automation owner is leased
    // or mid-release. Restore the entire batch so retries see every entry.
    for entry in &batch {
        if entry.is_busy() {
            let _ = COM_APARTMENT_AUTOMATION.try_with(|list| {
                if let Ok(mut entries) = list.try_borrow_mut() {
                    entries.extend(batch);
                }
            });
            return Err(PyRuntimeError::new_err(
                "Cannot close ComApartment while a COM Automation object is leased or being released",
            ));
        }
    }

    let mut drained_any = false;
    let mut remaining_on_error = Vec::new();
    let mut first_error: Option<PyErr> = None;
    for entry in batch.into_iter().rev() {
        let Some(res) = entry.release_detached(py) else {
            continue;
        };
        drained_any = true;
        if let Err(err) = res {
            remaining_on_error.push(entry);
            if first_error.is_none() {
                first_error = Some(err);
            }
        }
    }
    if let Some(err) = first_error {
        let _ = COM_APARTMENT_AUTOMATION.try_with(|list| {
            if let Ok(mut entries) = list.try_borrow_mut() {
                entries.extend(remaining_on_error);
            }
        });
        return Err(err);
    }
    Ok(drained_any)
}

// ======================================================================
// Shared helpers
// ======================================================================

fn exit_with_release(
    py: Python<'_>,
    exc_value: &Bound<'_, PyAny>,
    result: PyResult<()>,
) -> PyResult<bool> {
    match result {
        Ok(()) => Ok(false),
        Err(cleanup_error) if !exc_value.is_none() => {
            py.import("dynwinrt.dynwinrt")?
                .getattr("_dynwinrt_append_exception_cause")?
                .call1((exc_value, cleanup_error.value(py)))?;
            Ok(false)
        }
        Err(cleanup_error) => Err(cleanup_error),
    }
}

fn acquire_shared_atomic_lease(lease: &AtomicIsize, type_name: &str) -> PyResult<()> {
    let mut current = lease.load(Ordering::Acquire);
    loop {
        if current < 0 {
            return Err(PyRuntimeError::new_err(format!(
                "{type_name} is exclusively leased by an in-flight native COM invocation"
            )));
        }
        let next = current.checked_add(1).ok_or_else(|| {
            PyRuntimeError::new_err(format!("{type_name} invocation lease counter overflow"))
        })?;
        match lease.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return Ok(()),
            Err(observed) => current = observed,
        }
    }
}

fn require_non_string_sequence<'py>(
    value: &Bound<'py, PyAny>,
    op: &str,
    allow_bytes: bool,
) -> PyResult<Bound<'py, PySequence>> {
    if value.is_instance_of::<PyString>() {
        return Err(PyTypeError::new_err(format!(
            "{op} requires a sequence of elements, not str"
        )));
    }
    if !allow_bytes && (value.is_instance_of::<PyBytes>() || value.is_instance_of::<PyByteArray>())
    {
        return Err(PyTypeError::new_err(format!(
            "{op} requires a sequence of elements, not bytes/bytearray"
        )));
    }
    value.cast::<PySequence>().cloned().map_err(|_| {
        PyTypeError::new_err(format!(
            "{op} requires a sequence, not {}",
            value
                .get_type()
                .name()
                .map_or_else(|_| "unknown".to_string(), |n| n.to_string())
        ))
    })
}

fn require_str(value: &Bound<'_, PyAny>, op: &str) -> PyResult<String> {
    let text = value.cast::<PyString>().map_err(|_| {
        PyTypeError::new_err(format!(
            "{op} requires str, not {}",
            value
                .get_type()
                .name()
                .map_or_else(|_| "unknown".to_string(), |n| n.to_string())
        ))
    })?;
    Ok(text.to_str()?.to_owned())
}

fn variant_kind_name(typ: dynwinrt::com::VariantType) -> &'static str {
    use dynwinrt::com::VariantType;
    match typ {
        VariantType::Empty => "empty",
        VariantType::Null => "null",
        VariantType::I8 => "i8",
        VariantType::U8 => "u8",
        VariantType::I16 => "i16",
        VariantType::U16 => "u16",
        VariantType::I32 => "i32",
        VariantType::U32 => "u32",
        VariantType::I64 => "i64",
        VariantType::U64 => "u64",
        VariantType::Int => "int",
        VariantType::UInt => "uint",
        VariantType::F32 => "f32",
        VariantType::F64 => "f64",
        VariantType::Date => "date",
        VariantType::Currency => "currency",
        VariantType::Decimal => "decimal",
        VariantType::Error => "error",
        VariantType::Bool => "bool",
        VariantType::Bstr => "bstr",
        VariantType::Unknown => "unknown",
        VariantType::Dispatch => "dispatch",
        VariantType::SafeArray(_) => "safe_array",
    }
}

fn safe_array_element_kind_name(typ: dynwinrt::com::SafeArrayElementType) -> &'static str {
    use dynwinrt::com::SafeArrayElementType;
    match typ {
        SafeArrayElementType::I8 => "i8",
        SafeArrayElementType::U8 => "u8",
        SafeArrayElementType::I16 => "i16",
        SafeArrayElementType::U16 => "u16",
        SafeArrayElementType::I32 => "i32",
        SafeArrayElementType::U32 => "u32",
        SafeArrayElementType::I64 => "i64",
        SafeArrayElementType::U64 => "u64",
        SafeArrayElementType::F32 => "f32",
        SafeArrayElementType::F64 => "f64",
        SafeArrayElementType::Bool => "bool",
        SafeArrayElementType::Bstr => "bstr",
        SafeArrayElementType::Unknown => "unknown",
        SafeArrayElementType::Dispatch => "dispatch",
        SafeArrayElementType::Variant => "variant",
    }
}

pub(crate) fn safe_array_element_type_from_name(
    name: &str,
) -> PyResult<dynwinrt::com::SafeArrayElementType> {
    use dynwinrt::com::SafeArrayElementType;
    Ok(match name {
        "i8" => SafeArrayElementType::I8,
        "u8" => SafeArrayElementType::U8,
        "i16" => SafeArrayElementType::I16,
        "u16" => SafeArrayElementType::U16,
        "i32" => SafeArrayElementType::I32,
        "u32" => SafeArrayElementType::U32,
        "i64" => SafeArrayElementType::I64,
        "u64" => SafeArrayElementType::U64,
        "f32" => SafeArrayElementType::F32,
        "f64" => SafeArrayElementType::F64,
        "bool" => SafeArrayElementType::Bool,
        "bstr" => SafeArrayElementType::Bstr,
        "unknown" => SafeArrayElementType::Unknown,
        "dispatch" => SafeArrayElementType::Dispatch,
        "variant" => SafeArrayElementType::Variant,
        other => {
            return Err(PyValueError::new_err(format!(
                "Unsupported SAFEARRAY element type `{other}`; expected one of \
                 'i8', 'u8', 'i16', 'u16', 'i32', 'u32', 'i64', 'u64', 'f32', 'f64', \
                 'bool', 'bstr', 'unknown', 'dispatch', 'variant'"
            )));
        }
    })
}

fn propvariant_kind_name(typ: dynwinrt::com::PropVariantType) -> &'static str {
    use dynwinrt::com::PropVariantType;
    match typ {
        PropVariantType::Empty => "empty",
        PropVariantType::Null => "null",
        PropVariantType::I8 => "i8",
        PropVariantType::U8 => "u8",
        PropVariantType::I16 => "i16",
        PropVariantType::U16 => "u16",
        PropVariantType::I32 => "i32",
        PropVariantType::U32 => "u32",
        PropVariantType::I64 => "i64",
        PropVariantType::U64 => "u64",
        PropVariantType::Int => "int",
        PropVariantType::UInt => "uint",
        PropVariantType::F32 => "f32",
        PropVariantType::F64 => "f64",
        PropVariantType::Bool => "bool",
        PropVariantType::String => "string",
        PropVariantType::Guid => "guid",
        PropVariantType::FileTime => "filetime",
        PropVariantType::Blob => "blob",
        PropVariantType::Vector(_) => "vector",
    }
}

// ======================================================================
// 1. DynComVariant
// ======================================================================

struct VariantState {
    live: Option<LiveGuard>,
    value: Option<dynwinrt::com::VariantValue>,
    context_slots: Vec<OwnedContextSlot>,
    releasing: bool,
    tracked: bool,
    dispatch_owner: Option<ThreadId>,
    dispatch_depth: usize,
}

pub(crate) struct VariantHolderInner {
    owner: Option<ComOwner>,
    foreign_drops: Option<Arc<ForeignComDropQueue>>,
    state: Mutex<VariantState>,
    lease: AtomicIsize,
}

// Safety: COM-bearing variants verify ComOwner on every operation and route
// foreign-thread drops back through ForeignComDropQueue; non-COM variants rely
// on core `VariantInner::access_lock` (`ReentrantThreadLock`) for cross-thread
// VariantCopy/SafeArrayCopy serialization and non-blocking native-call exclusion.
unsafe impl Send for VariantHolderInner {}
unsafe impl Sync for VariantHolderInner {}

impl Drop for VariantHolderInner {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let was_tracked = std::mem::replace(&mut state.tracked, false);
        let context_slots = std::mem::take(&mut state.context_slots);
        let Some(value) = state.value.take() else {
            if !context_slots.is_empty() {
                if self.owner.is_none_or(|o| o == ComOwner::current()) {
                    drop_detached_if_attached(NativeSend(context_slots));
                } else {
                    std::mem::forget(context_slots);
                    log_unsafe_native_owner_drop();
                }
            }
            if was_tracked {
                decrement_tracked_handle(&self.foreign_drops);
            }
            return;
        };
        if let Some(owner) = self.owner {
            if owner == ComOwner::current() {
                drop_detached_if_attached(NativeSend((value, context_slots)));
                if was_tracked {
                    decrement_tracked_handle(&self.foreign_drops);
                }
                return;
            }
            if thread::current().id() != owner.thread {
                enqueue_foreign_payload(
                    &self.foreign_drops,
                    owner,
                    ForeignDropPayload::Variant {
                        value: NativeSend(value),
                        context_slots,
                    },
                    was_tracked,
                );
                return;
            }
            // Same thread after apartment teardown/change: never run Release().
            std::mem::forget((value, context_slots));
            log_unsafe_native_owner_drop();
            if was_tracked {
                decrement_tracked_handle(&self.foreign_drops);
            }
            return;
        }
        drop_detached_if_attached(NativeSend((value, context_slots)));
        if was_tracked {
            decrement_tracked_handle(&self.foreign_drops);
        }
    }
}

pub(crate) struct VariantLease {
    inner: Arc<VariantHolderInner>,
    is_dispatch: bool,
}

impl Drop for VariantLease {
    fn drop(&mut self) {
        if self.is_dispatch {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.dispatch_depth = state.dispatch_depth.saturating_sub(1);
            if state.dispatch_depth == 0 {
                state.dispatch_owner = None;
            }
        }
        self.inner.lease.fetch_sub(1, Ordering::AcqRel);
    }
}

fn released_variant_err() -> PyErr {
    PyRuntimeError::new_err(
        "This DynComVariant has been released (via release(), context manager exit, \
         or ComApartment exit) and can no longer be used.",
    )
}

impl VariantHolderInner {
    fn verify_owner(&self, op: &str) -> PyResult<()> {
        if let Some(owner) = self.owner {
            owner.verify_current(op)?;
        }
        Ok(())
    }

    fn lock_state(&self) -> PyResult<MutexGuard<'_, VariantState>> {
        self.state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComVariant state is poisoned"))
    }

    pub(crate) fn has_com_owner(&self) -> bool {
        self.owner.is_some()
    }

    pub(crate) fn acquire_shared(
        self: &Arc<Self>,
        op: &str,
    ) -> PyResult<(dynwinrt::com::VariantValue, VariantLease)> {
        let state = self.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComVariant is currently being released",
            ));
        }
        check_not_dispatched_on_other_thread(state.dispatch_owner, "DynComVariant")?;
        let value = state.value.as_ref().ok_or_else(released_variant_err)?;
        self.verify_owner(op)?;
        acquire_shared_atomic_lease(&self.lease, "DynComVariant")?;
        // VariantValue::clone only bumps an Arc refcount (no COM AddRef).
        Ok((
            value.clone(),
            VariantLease {
                inner: Arc::clone(self),
                is_dispatch: false,
            },
        ))
    }

    pub(crate) fn ensure_context_idle(&self, op: &str) -> PyResult<()> {
        let slots = {
            let state = self.lock_state()?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComVariant is currently being released",
                ));
            }
            if state.value.is_none() {
                return Err(released_variant_err());
            }
            self.verify_owner(op)?;
            clone_slots_on_owner_thread(&state.context_slots, op)?
        };
        // Drop the holder MutexGuard BEFORE checking context status or creating errors.
        ensure_slots_idle_py(&slots)
    }

    pub(crate) fn clone_context_slots(&self, op: &str) -> PyResult<Vec<OwnedContextSlot>> {
        let slots = self.clone_context_slots_unchecked(op)?;
        // Drop the holder MutexGuard BEFORE checking context status or creating errors.
        ensure_slots_idle_py(&slots)?;
        Ok(slots)
    }

    fn clone_context_slots_unchecked(&self, op: &str) -> PyResult<Vec<OwnedContextSlot>> {
        let state = self.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComVariant is currently being released",
            ));
        }
        if state.value.is_none() {
            return Err(released_variant_err());
        }
        self.verify_owner(op)?;
        clone_slots_on_owner_thread(&state.context_slots, op)
    }

    pub(crate) fn acquire_dispatch(
        self: &Arc<Self>,
        op: &str,
    ) -> PyResult<(
        dynwinrt::com::VariantValue,
        VariantLease,
        Vec<OwnedContextSlot>,
    )> {
        let mut state = self.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComVariant is currently being released",
            ));
        }
        check_not_dispatched_on_other_thread(state.dispatch_owner, "DynComVariant")?;
        let value = state
            .value
            .as_ref()
            .ok_or_else(released_variant_err)?
            .clone();
        self.verify_owner(op)?;
        let slots = clone_slots_on_owner_thread(&state.context_slots, op)?;
        acquire_shared_atomic_lease(&self.lease, "DynComVariant")?;
        state.dispatch_owner = Some(thread::current().id());
        state.dispatch_depth = state.dispatch_depth.saturating_add(1);
        Ok((
            value,
            VariantLease {
                inner: Arc::clone(self),
                is_dispatch: true,
            },
            slots,
        ))
    }

    pub(crate) fn release_detached(&self, py: Python<'_>) -> PyResult<()> {
        let (value, context_slots, was_tracked) = {
            let mut state = self.lock_state()?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComVariant.release() is already in progress on another thread",
                ));
            }
            if state.value.is_none() {
                return Ok(());
            }
            self.verify_owner("DynComVariant.release()")?;
            if self.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot release DynComVariant while a native COM invocation is in flight",
                ));
            }
            state.live = None;
            state.releasing = true;
            let value = state.value.take().expect("checked above");
            let context_slots = std::mem::take(&mut state.context_slots);
            let was_tracked = std::mem::replace(&mut state.tracked, false);
            (value, context_slots, was_tracked)
        };
        let _reset = ReleasingReset {
            mutex: &self.state,
            clear: |s| s.releasing = false,
        };
        detach_native(py, NativeSend((value, context_slots)), drop);
        drop(_reset);
        if was_tracked {
            decrement_tracked_handle(&self.foreign_drops);
        }
        Ok(())
    }
}

#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComVariant {
    pub(crate) inner: Arc<VariantHolderInner>,
}

impl DynComVariant {
    pub(crate) fn from_core(
        value: dynwinrt::com::VariantValue,
        has_com_interfaces: bool,
    ) -> PyResult<Self> {
        Self::from_core_with_slots(value, has_com_interfaces, Vec::new())
    }

    pub(crate) fn from_core_with_slots(
        value: dynwinrt::com::VariantValue,
        has_com_interfaces: bool,
        context_slots: Vec<OwnedContextSlot>,
    ) -> PyResult<Self> {
        let (owner, foreign_drops) = if has_com_interfaces {
            match ComOwner::require_initialized() {
                Ok(owner) => (Some(owner), current_thread_foreign_drops()),
                Err(err) => {
                    drop_detached_if_attached(NativeSend((value, context_slots)));
                    return Err(err);
                }
            }
        } else {
            (None, None)
        };
        let inner = Arc::new(VariantHolderInner {
            owner,
            foreign_drops,
            state: Mutex::new(VariantState {
                live: Some(LiveGuard::new(&diagnostics::COM_VARIANTS)),
                value: Some(value),
                context_slots,
                releasing: false,
                tracked: false,
                dispatch_owner: None,
                dispatch_depth: 0,
            }),
            lease: AtomicIsize::new(0),
        });
        if has_com_interfaces
            && track_automation_owner(
                TrackedAutomationOwner::Variant(Arc::downgrade(&inner)),
                &inner.foreign_drops,
            )
        {
            inner
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .tracked = true;
        }
        Ok(Self { inner })
    }

    fn read_data_detached(
        &self,
        py: Python<'_>,
        op: &str,
    ) -> PyResult<(dynwinrt::com::VariantData, bool)> {
        let (data, has_com, slots) = self.read_data_with_slots_detached(py, op, false)?;
        debug_assert!(slots.is_empty());
        Ok((data, has_com))
    }

    fn read_data_with_slots_detached(
        &self,
        py: Python<'_>,
        op: &str,
        capture_slots: bool,
    ) -> PyResult<(dynwinrt::com::VariantData, bool, Vec<OwnedContextSlot>)> {
        let parent_has_com = self.inner.has_com_owner();
        let owner = self.inner.owner;
        let parent_slots = if capture_slots && parent_has_com {
            self.inner.clone_context_slots_unchecked(op)?
        } else {
            Vec::new()
        };
        let (val, lease) = match self.inner.acquire_shared(op) {
            Ok(pair) => pair,
            Err(err) => {
                if !parent_slots.is_empty() {
                    detach_native(py, NativeSend(parent_slots), drop);
                }
                return Err(err);
            }
        };
        let res = match detach_native(
            py,
            NativeSend((val, lease)),
            move |NativeSend((val, lease))| {
                // Core VariantInner::access_lock serializes cross-thread VariantCopy /
                // SafeArrayCopy while permitting same-thread reentrant COM callbacks.
                let data_res = val.data().map(|data| {
                    let (has_com, captured) = match &data {
                        dynwinrt::com::VariantData::SafeArray(sa) => {
                            let has_com =
                                parent_has_com && safe_array_has_com_interfaces_off_gil(sa);
                            let captured = if capture_slots && has_com {
                                owner.and_then(|o| capture_safearray_context_slots_off_gil(sa, o))
                            } else {
                                Some(Vec::new())
                            };
                            (has_com, captured)
                        }
                        dynwinrt::com::VariantData::Unknown(Some(unk))
                        | dynwinrt::com::VariantData::Dispatch(Some(unk)) => {
                            let slots = if capture_slots {
                                owner.map(|o| vec![OwnedContextSlot::for_object_off_gil(unk, o)])
                            } else {
                                Some(Vec::new())
                            };
                            (true, slots)
                        }
                        _ => (false, Some(Vec::new())),
                    };
                    NativeSend((data, has_com, captured))
                });
                drop(val);
                drop(lease);
                data_res
            },
        ) {
            Ok(res) => res.0,
            Err(err) => {
                if !parent_slots.is_empty() {
                    detach_native(py, NativeSend(parent_slots), drop);
                }
                return Err(map_com_error(err));
            }
        };
        let (data, has_com, captured) = res;
        let resolved = if capture_slots {
            let context = ExtractionContext::new(&parent_slots);
            match resolve_extracted_context_slots(py, has_com, captured, &context, op) {
                Ok(slots) => slots,
                Err(err) => {
                    detach_native(py, NativeSend((data, parent_slots)), drop);
                    return Err(err);
                }
            }
        } else {
            Vec::new()
        };
        if !parent_slots.is_empty() {
            detach_native(py, NativeSend(parent_slots), drop);
        }
        Ok((data, has_com, resolved))
    }
}

#[pymethods]
impl DynComVariant {
    #[staticmethod]
    fn empty() -> PyResult<Self> {
        Self::from_core(dynwinrt::com::VariantValue::empty(), false)
    }

    #[staticmethod]
    fn null() -> PyResult<Self> {
        Self::from_core(dynwinrt::com::VariantValue::null(), false)
    }

    #[staticmethod]
    fn from_i8(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::VariantValue::from_i8(parse_i8(value, "value")?),
            false,
        )
    }

    #[staticmethod]
    fn from_u8(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::VariantValue::from_u8(parse_u8(value, "value")?),
            false,
        )
    }

    #[staticmethod]
    fn from_i16(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::VariantValue::from_i16(parse_i16(value, "value")?),
            false,
        )
    }

    #[staticmethod]
    fn from_u16(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::VariantValue::from_u16(parse_u16(value, "value")?),
            false,
        )
    }

    #[staticmethod]
    fn from_i32(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::VariantValue::from_i32(parse_i32(value, "value")?),
            false,
        )
    }

    #[staticmethod]
    fn from_u32(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::VariantValue::from_u32(parse_u32(value, "value")?),
            false,
        )
    }

    #[staticmethod]
    fn from_int(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::VariantValue::from_int(parse_i32(value, "value")?),
            false,
        )
    }

    #[staticmethod]
    fn from_uint(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::VariantValue::from_uint(parse_u32(value, "value")?),
            false,
        )
    }

    #[staticmethod]
    fn from_i64(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::VariantValue::from_i64(parse_i64(value, "value")?),
            false,
        )
    }

    #[staticmethod]
    fn from_u64(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::VariantValue::from_u64(parse_u64(value, "value")?),
            false,
        )
    }

    #[staticmethod]
    fn from_f32(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::VariantValue::from_f32(parse_f32_strict(value, "value")?),
            false,
        )
    }

    #[staticmethod]
    fn from_f64(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::VariantValue::from_f64(parse_f64_strict(value, "value")?),
            false,
        )
    }

    #[staticmethod]
    fn from_date(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let date = dynwinrt::com::VariantValue::date(parse_f64_strict(value, "value")?)
            .map_err(map_com_error)?;
        Self::from_core(date, false)
    }

    #[staticmethod]
    fn from_currency(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::VariantValue::currency(parse_i64(value, "value")?),
            false,
        )
    }

    #[staticmethod]
    fn from_decimal(
        scale: &Bound<'_, PyAny>,
        sign: &Bound<'_, PyAny>,
        hi32: &Bound<'_, PyAny>,
        lo64: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let decimal = dynwinrt::com::VariantValue::decimal(
            parse_u8(scale, "scale")?,
            parse_bool_strict(sign, "sign")?,
            parse_u32(hi32, "hi32")?,
            parse_u64(lo64, "lo64")?,
        )
        .map_err(map_com_error)?;
        Self::from_core(decimal, false)
    }

    #[staticmethod]
    fn from_error(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::VariantValue::error(parse_i32(value, "value")?),
            false,
        )
    }

    #[staticmethod]
    fn missing() -> PyResult<Self> {
        Self::from_core(dynwinrt::com::VariantValue::missing(), false)
    }

    #[staticmethod]
    fn from_bool(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::VariantValue::from_bool(parse_bool_strict(value, "value")?),
            false,
        )
    }

    #[staticmethod]
    fn from_bstr(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let text = require_str(value, "DynComVariant.from_bstr()")?;
        let variant = dynwinrt::com::VariantValue::from_bstr(&text).map_err(map_com_error)?;
        Self::from_core(variant, false)
    }

    #[staticmethod]
    fn from_unknown(py: Python<'_>, value: Option<&Bound<'_, DynComValue>>) -> PyResult<Self> {
        drain_foreign_com_drops(Some(py));
        let Some(value) = value else {
            return Self::from_core(dynwinrt::com::VariantValue::from_unknown(None), false);
        };
        let (raw_ptr, pin, context_slot) = value
            .get()
            .pin_receiver_with_context("DynComVariant.from_unknown()")?;
        let (variant, context_slot) =
            detach_native(
                py,
                (NativeSend(raw_ptr), pin, context_slot),
                |(raw_ptr, pin, context_slot)| -> dynwinrt::Result<
                    NativeSend<(dynwinrt::com::VariantValue, OwnedContextSlot)>,
                > {
                    let res = (|| {
                        let borrowed = unsafe { IUnknown::from_raw_borrowed(&raw_ptr.0) }
                            .ok_or_else(|| {
                                dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                    E_POINTER,
                                ))
                            })?;
                        context_slot.ensure_tracked_idle_off_gil(borrowed)?;
                        Ok(NativeSend((
                            dynwinrt::com::VariantValue::from_unknown(Some(borrowed)),
                            context_slot,
                        )))
                    })();
                    drop(pin);
                    res
                },
            )
            .map_err(map_com_error)?
            .0;
        Self::from_core_with_slots(variant, true, vec![context_slot])
    }

    #[staticmethod]
    fn from_dispatch(py: Python<'_>, value: Option<&Bound<'_, DynComValue>>) -> PyResult<Self> {
        drain_foreign_com_drops(Some(py));
        let Some(value) = value else {
            let v = dynwinrt::com::VariantValue::from_dispatch(None).map_err(map_com_error)?;
            return Self::from_core(v, false);
        };
        let (raw_ptr, pin, context_slot) = value
            .get()
            .pin_receiver_with_context("DynComVariant.from_dispatch()")?;
        let (variant, context_slot) =
            detach_native(
                py,
                (NativeSend(raw_ptr), pin, context_slot),
                |(raw_ptr, pin, context_slot)| -> dynwinrt::Result<
                    NativeSend<(dynwinrt::com::VariantValue, OwnedContextSlot)>,
                > {
                    let res = (|| {
                        let borrowed = unsafe { IUnknown::from_raw_borrowed(&raw_ptr.0) }
                            .ok_or_else(|| {
                                dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
                                    E_POINTER,
                                ))
                            })?;
                        context_slot.ensure_tracked_idle_off_gil(borrowed)?;
                        let var = dynwinrt::com::VariantValue::from_dispatch(Some(borrowed))?;
                        Ok(NativeSend((var, context_slot)))
                    })();
                    drop(pin);
                    res
                },
            )
            .map_err(map_com_error)?
            .0;
        Self::from_core_with_slots(variant, true, vec![context_slot])
    }

    #[staticmethod]
    fn from_safe_array(py: Python<'_>, value: &DynComSafeArray) -> PyResult<Self> {
        drain_foreign_com_drops(Some(py));
        let has_com = value.inner.has_com_owner();
        let context_slots = value
            .inner
            .clone_context_slots("DynComVariant.from_safe_array()")?;
        let (sa, lease) = match value
            .inner
            .acquire_shared("DynComVariant.from_safe_array()")
        {
            Ok(pair) => pair,
            Err(err) => {
                if !context_slots.is_empty() {
                    detach_native(py, NativeSend(context_slots), drop);
                }
                return Err(err);
            }
        };
        let variant = match detach_native(py, (NativeSend(sa), NativeSend(lease)), |(sa, lease)| {
            let res = dynwinrt::com::VariantValue::from_safe_array(&sa.0).map(NativeSend);
            drop(sa);
            drop(lease);
            res
        }) {
            Ok(v) => v,
            Err(err) => {
                if !context_slots.is_empty() {
                    detach_native(py, NativeSend(context_slots), drop);
                }
                return Err(map_com_error(err));
            }
        };
        Self::from_core_with_slots(variant.0, has_com, context_slots)
    }

    #[getter]
    fn vt(&self) -> PyResult<u16> {
        self.vartype()
    }

    #[getter]
    fn vartype(&self) -> PyResult<u16> {
        let state = self.inner.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComVariant is currently being released",
            ));
        }
        let value = state.value.as_ref().ok_or_else(released_variant_err)?;
        self.inner.verify_owner("DynComVariant.vartype")?;
        Ok(value.vartype())
    }

    #[getter]
    fn kind(&self) -> PyResult<&'static str> {
        let state = self.inner.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComVariant is currently being released",
            ));
        }
        let value = state.value.as_ref().ok_or_else(released_variant_err)?;
        self.inner.verify_owner("DynComVariant.kind")?;
        let typ = value.variant_type().map_err(map_com_error)?;
        Ok(variant_kind_name(typ))
    }

    #[getter]
    fn is_released(&self) -> bool {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.value.is_none() && !state.releasing
    }

    fn to_int(&self, py: Python<'_>) -> PyResult<i128> {
        let (data, _) = self.read_data_detached(py, "DynComVariant.to_int()")?;
        match data {
            dynwinrt::com::VariantData::I8(v) => Ok(i128::from(v)),
            dynwinrt::com::VariantData::U8(v) => Ok(i128::from(v)),
            dynwinrt::com::VariantData::I16(v) => Ok(i128::from(v)),
            dynwinrt::com::VariantData::U16(v) => Ok(i128::from(v)),
            dynwinrt::com::VariantData::I32(v) | dynwinrt::com::VariantData::Int(v) => {
                Ok(i128::from(v))
            }
            dynwinrt::com::VariantData::U32(v) | dynwinrt::com::VariantData::UInt(v) => {
                Ok(i128::from(v))
            }
            dynwinrt::com::VariantData::I64(v) => Ok(i128::from(v)),
            dynwinrt::com::VariantData::U64(v) => Ok(i128::from(v)),
            other => {
                detach_native(py, NativeSend(other), drop);
                Err(PyTypeError::new_err(
                    "DynComVariant does not contain an integer scalar",
                ))
            }
        }
    }

    fn to_float(&self, py: Python<'_>) -> PyResult<f64> {
        let (data, _) = self.read_data_detached(py, "DynComVariant.to_float()")?;
        match data {
            dynwinrt::com::VariantData::F32(v) => Ok(f64::from(v)),
            dynwinrt::com::VariantData::F64(v) => Ok(v),
            other => {
                detach_native(py, NativeSend(other), drop);
                Err(PyTypeError::new_err(
                    "DynComVariant does not contain a floating-point scalar",
                ))
            }
        }
    }

    fn to_date(&self, py: Python<'_>) -> PyResult<f64> {
        let (data, _) = self.read_data_detached(py, "DynComVariant.to_date()")?;
        match data {
            dynwinrt::com::VariantData::Date(v) => Ok(v),
            other => {
                detach_native(py, NativeSend(other), drop);
                Err(PyTypeError::new_err(
                    "DynComVariant does not contain VT_DATE",
                ))
            }
        }
    }

    fn to_currency(&self, py: Python<'_>) -> PyResult<i64> {
        let (data, _) = self.read_data_detached(py, "DynComVariant.to_currency()")?;
        match data {
            dynwinrt::com::VariantData::Currency(v) => Ok(v),
            other => {
                detach_native(py, NativeSend(other), drop);
                Err(PyTypeError::new_err("DynComVariant does not contain VT_CY"))
            }
        }
    }

    fn to_decimal(&self, py: Python<'_>) -> PyResult<(u8, bool, u32, u64)> {
        let (data, _) = self.read_data_detached(py, "DynComVariant.to_decimal()")?;
        match data {
            dynwinrt::com::VariantData::Decimal {
                scale,
                sign,
                hi32,
                lo64,
            } => Ok((scale, sign, hi32, lo64)),
            other => {
                detach_native(py, NativeSend(other), drop);
                Err(PyTypeError::new_err(
                    "DynComVariant does not contain VT_DECIMAL",
                ))
            }
        }
    }

    fn to_error(&self, py: Python<'_>) -> PyResult<i32> {
        let (data, _) = self.read_data_detached(py, "DynComVariant.to_error()")?;
        match data {
            dynwinrt::com::VariantData::Error(v) => Ok(v),
            other => {
                detach_native(py, NativeSend(other), drop);
                Err(PyTypeError::new_err(
                    "DynComVariant does not contain VT_ERROR",
                ))
            }
        }
    }

    fn to_bool(&self, py: Python<'_>) -> PyResult<bool> {
        let (data, _) = self.read_data_detached(py, "DynComVariant.to_bool()")?;
        match data {
            dynwinrt::com::VariantData::Bool(v) => Ok(v),
            other => {
                detach_native(py, NativeSend(other), drop);
                Err(PyTypeError::new_err(
                    "DynComVariant does not contain VT_BOOL",
                ))
            }
        }
    }

    fn to_str(&self, py: Python<'_>) -> PyResult<String> {
        let (data, _) = self.read_data_detached(py, "DynComVariant.to_str()")?;
        match data {
            dynwinrt::com::VariantData::Bstr(v) => Ok(v),
            other => {
                detach_native(py, NativeSend(other), drop);
                Err(PyTypeError::new_err(
                    "DynComVariant does not contain VT_BSTR",
                ))
            }
        }
    }

    fn to_interface(&self, py: Python<'_>) -> PyResult<Option<DynComValue>> {
        let (data, _, slots) =
            self.read_data_with_slots_detached(py, "DynComVariant.to_interface()", true)?;
        match data {
            dynwinrt::com::VariantData::Unknown(v) | dynwinrt::com::VariantData::Dispatch(v) => {
                v.map(|unk| extracted_interface(unk, slots)).transpose()
            }
            other => {
                detach_native(py, NativeSend((other, slots)), drop);
                Err(PyTypeError::new_err(
                    "DynComVariant does not contain VT_UNKNOWN or VT_DISPATCH",
                ))
            }
        }
    }

    fn to_safe_array(&self, py: Python<'_>) -> PyResult<DynComSafeArray> {
        let (data, has_com, slots) =
            self.read_data_with_slots_detached(py, "DynComVariant.to_safe_array()", true)?;
        match data {
            dynwinrt::com::VariantData::SafeArray(sa) => {
                DynComSafeArray::from_core_with_slots(sa, has_com, slots)
            }
            other => {
                detach_native(py, NativeSend((other, slots)), drop);
                Err(PyTypeError::new_err(
                    "DynComVariant does not contain a SAFEARRAY",
                ))
            }
        }
    }

    fn to_py(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.to_python(py)
    }

    fn to_python(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let (data, has_com, slots) =
            self.read_data_with_slots_detached(py, "DynComVariant.to_python()", true)?;
        match data {
            dynwinrt::com::VariantData::Empty | dynwinrt::com::VariantData::Null => Ok(py.None()),
            dynwinrt::com::VariantData::I8(v) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            dynwinrt::com::VariantData::U8(v) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            dynwinrt::com::VariantData::I16(v) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            dynwinrt::com::VariantData::U16(v) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            dynwinrt::com::VariantData::I32(v)
            | dynwinrt::com::VariantData::Int(v)
            | dynwinrt::com::VariantData::Error(v) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            dynwinrt::com::VariantData::U32(v) | dynwinrt::com::VariantData::UInt(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            dynwinrt::com::VariantData::I64(v) | dynwinrt::com::VariantData::Currency(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            dynwinrt::com::VariantData::U64(v) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            dynwinrt::com::VariantData::F32(v) => {
                Ok(f64::from(v).into_pyobject(py)?.into_any().unbind())
            }
            dynwinrt::com::VariantData::F64(v) | dynwinrt::com::VariantData::Date(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            dynwinrt::com::VariantData::Decimal {
                scale,
                sign,
                hi32,
                lo64,
            } => Ok((scale, sign, hi32, lo64)
                .into_pyobject(py)?
                .into_any()
                .unbind()),
            dynwinrt::com::VariantData::Bool(v) => {
                Ok(v.into_pyobject(py)?.to_owned().into_any().unbind())
            }
            dynwinrt::com::VariantData::Bstr(v) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            dynwinrt::com::VariantData::Unknown(v) | dynwinrt::com::VariantData::Dispatch(v) => {
                match v {
                    Some(unk) => Ok(Py::new(py, extracted_interface(unk, slots)?)?.into_any()),
                    None => Ok(py.None()),
                }
            }
            dynwinrt::com::VariantData::SafeArray(sa) => Ok(Py::new(
                py,
                DynComSafeArray::from_core_with_slots(sa, has_com, slots)?,
            )?
            .into_any()),
        }
    }

    fn release(&self, py: Python<'_>) -> PyResult<()> {
        drain_foreign_com_drops(Some(py));
        self.inner.release_detached(py)
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            let state = borrowed.inner.lock_state()?;
            if state.value.is_none() {
                return Err(released_variant_err());
            }
            borrowed.inner.verify_owner("DynComVariant.__enter__()")?;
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
        exit_with_release(py, exc_value, self.inner.release_detached(py))
    }

    fn __repr__(&self) -> String {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match state.value.as_ref() {
            Some(v) => {
                let kind = v
                    .variant_type()
                    .map(variant_kind_name)
                    .unwrap_or("unknown_vt");
                format!("DynComVariant(kind={kind:?}, vartype={:#x})", v.vartype())
            }
            None => "DynComVariant(<released>)".to_string(),
        }
    }
}

// ======================================================================
// 2. DynComSafeArrayBound & DynComSafeArray
// ======================================================================

#[pyclass(frozen, from_py_object, module = "dynwinrt.com")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DynComSafeArrayBound {
    pub(crate) inner: dynwinrt::com::SafeArrayBound,
}

#[pymethods]
impl DynComSafeArrayBound {
    #[new]
    fn new(lower_bound: &Bound<'_, PyAny>, length: &Bound<'_, PyAny>) -> PyResult<Self> {
        let lower_bound = parse_i32(lower_bound, "lower_bound")?;
        let length = parse_u32(length, "length")?;
        let inner =
            dynwinrt::com::SafeArrayBound::new(lower_bound, length).map_err(map_com_error)?;
        Ok(Self { inner })
    }

    #[getter]
    fn lower_bound(&self) -> i32 {
        self.inner.lower_bound()
    }

    #[getter]
    fn length(&self) -> u32 {
        self.inner.length()
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> Py<PyAny> {
        let Ok(other) = other.cast::<DynComSafeArrayBound>() else {
            return py.NotImplemented();
        };
        PyBool::new(py, other.get().inner == self.inner)
            .to_owned()
            .into_any()
            .unbind()
    }

    fn __hash__(&self) -> isize {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.inner.lower_bound().hash(&mut hasher);
        self.inner.length().hash(&mut hasher);
        hasher.finish() as isize
    }

    fn __repr__(&self) -> String {
        format!(
            "DynComSafeArrayBound(lower_bound={}, length={})",
            self.inner.lower_bound(),
            self.inner.length()
        )
    }
}

fn parse_safearray_bounds(
    bounds: Option<&Bound<'_, PyAny>>,
    element_count: usize,
    op: &str,
) -> PyResult<Vec<dynwinrt::com::SafeArrayBound>> {
    let Some(bounds) = bounds else {
        let length = u32::try_from(element_count)
            .map_err(|_| PyOverflowError::new_err(format!("{op} element count exceeds u32")))?;
        return Ok(vec![
            dynwinrt::com::SafeArrayBound::new(0, length).map_err(map_com_error)?,
        ]);
    };
    let seq = require_non_string_sequence(bounds, &format!("{op} bounds"), false)?;
    let len = seq.len()?;
    let mut out = Vec::with_capacity(len);
    for index in 0..len {
        let item = seq.get_item(index)?;
        let bound = item.cast::<DynComSafeArrayBound>().map_err(|_| {
            PyTypeError::new_err(format!(
                "{op} bounds[{index}] must be a DynComSafeArrayBound, not {}",
                item.get_type()
                    .name()
                    .map_or_else(|_| "unknown".to_string(), |n| n.to_string())
            ))
        })?;
        out.push(bound.get().inner);
    }
    Ok(out)
}

struct SafeArrayState {
    live: Option<LiveGuard>,
    value: Option<dynwinrt::com::SafeArrayValue>,
    context_slots: Vec<OwnedContextSlot>,
    releasing: bool,
    tracked: bool,
    dispatch_owner: Option<ThreadId>,
    dispatch_depth: usize,
}

pub(crate) struct SafeArrayHolderInner {
    owner: Option<ComOwner>,
    foreign_drops: Option<Arc<ForeignComDropQueue>>,
    state: Mutex<SafeArrayState>,
    lease: AtomicIsize,
}

// Safety: COM-bearing SafeArrays verify ComOwner and route foreign-thread drops
// back through ForeignComDropQueue; SafeArrayValue internally serializes
// SafeArrayAccessData/SafeArrayCopy behind a Mutex.
unsafe impl Send for SafeArrayHolderInner {}
unsafe impl Sync for SafeArrayHolderInner {}

impl Drop for SafeArrayHolderInner {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let was_tracked = std::mem::replace(&mut state.tracked, false);
        let context_slots = std::mem::take(&mut state.context_slots);
        let Some(value) = state.value.take() else {
            if !context_slots.is_empty() {
                if self.owner.is_none_or(|o| o == ComOwner::current()) {
                    drop_detached_if_attached(NativeSend(context_slots));
                } else {
                    std::mem::forget(context_slots);
                    log_unsafe_native_owner_drop();
                }
            }
            if was_tracked {
                decrement_tracked_handle(&self.foreign_drops);
            }
            return;
        };
        if let Some(owner) = self.owner {
            if owner == ComOwner::current() {
                drop_detached_if_attached(NativeSend((value, context_slots)));
                if was_tracked {
                    decrement_tracked_handle(&self.foreign_drops);
                }
                return;
            }
            if thread::current().id() != owner.thread {
                enqueue_foreign_payload(
                    &self.foreign_drops,
                    owner,
                    ForeignDropPayload::SafeArray {
                        value: NativeSend(value),
                        context_slots,
                    },
                    was_tracked,
                );
                return;
            }
            std::mem::forget((value, context_slots));
            log_unsafe_native_owner_drop();
            if was_tracked {
                decrement_tracked_handle(&self.foreign_drops);
            }
            return;
        }
        drop_detached_if_attached(NativeSend((value, context_slots)));
        if was_tracked {
            decrement_tracked_handle(&self.foreign_drops);
        }
    }
}

pub(crate) struct SafeArrayLease {
    inner: Arc<SafeArrayHolderInner>,
    is_dispatch: bool,
}

impl Drop for SafeArrayLease {
    fn drop(&mut self) {
        if self.is_dispatch {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.dispatch_depth = state.dispatch_depth.saturating_sub(1);
            if state.dispatch_depth == 0 {
                state.dispatch_owner = None;
            }
        }
        self.inner.lease.fetch_sub(1, Ordering::AcqRel);
    }
}

fn released_safearray_err() -> PyErr {
    PyRuntimeError::new_err(
        "This DynComSafeArray has been released (via release(), context manager exit, \
         or ComApartment exit) and can no longer be used.",
    )
}

impl SafeArrayHolderInner {
    fn verify_owner(&self, op: &str) -> PyResult<()> {
        if let Some(owner) = self.owner {
            owner.verify_current(op)?;
        }
        Ok(())
    }

    fn lock_state(&self) -> PyResult<MutexGuard<'_, SafeArrayState>> {
        self.state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComSafeArray state is poisoned"))
    }

    pub(crate) fn has_com_owner(&self) -> bool {
        self.owner.is_some()
    }

    pub(crate) fn acquire_shared(
        self: &Arc<Self>,
        op: &str,
    ) -> PyResult<(dynwinrt::com::SafeArrayValue, SafeArrayLease)> {
        let state = self.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComSafeArray is currently being released",
            ));
        }
        check_not_dispatched_on_other_thread(state.dispatch_owner, "DynComSafeArray")?;
        let value = state.value.as_ref().ok_or_else(released_safearray_err)?;
        self.verify_owner(op)?;
        acquire_shared_atomic_lease(&self.lease, "DynComSafeArray")?;
        Ok((
            value.clone(),
            SafeArrayLease {
                inner: Arc::clone(self),
                is_dispatch: false,
            },
        ))
    }

    pub(crate) fn ensure_context_idle(&self, op: &str) -> PyResult<()> {
        let slots = {
            let state = self.lock_state()?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComSafeArray is currently being released",
                ));
            }
            if state.value.is_none() {
                return Err(released_safearray_err());
            }
            self.verify_owner(op)?;
            clone_slots_on_owner_thread(&state.context_slots, op)?
        };
        // Drop the holder MutexGuard BEFORE checking context status or creating errors.
        ensure_slots_idle_py(&slots)
    }

    pub(crate) fn clone_context_slots(&self, op: &str) -> PyResult<Vec<OwnedContextSlot>> {
        let slots = self.clone_context_slots_unchecked(op)?;
        // Drop the holder MutexGuard BEFORE checking context status or creating errors.
        ensure_slots_idle_py(&slots)?;
        Ok(slots)
    }

    fn clone_context_slots_unchecked(&self, op: &str) -> PyResult<Vec<OwnedContextSlot>> {
        let state = self.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComSafeArray is currently being released",
            ));
        }
        if state.value.is_none() {
            return Err(released_safearray_err());
        }
        self.verify_owner(op)?;
        clone_slots_on_owner_thread(&state.context_slots, op)
    }

    pub(crate) fn acquire_dispatch(
        self: &Arc<Self>,
        op: &str,
    ) -> PyResult<(
        dynwinrt::com::SafeArrayValue,
        SafeArrayLease,
        Vec<OwnedContextSlot>,
    )> {
        let mut state = self.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComSafeArray is currently being released",
            ));
        }
        check_not_dispatched_on_other_thread(state.dispatch_owner, "DynComSafeArray")?;
        let value = state
            .value
            .as_ref()
            .ok_or_else(released_safearray_err)?
            .clone();
        self.verify_owner(op)?;
        let slots = clone_slots_on_owner_thread(&state.context_slots, op)?;
        acquire_shared_atomic_lease(&self.lease, "DynComSafeArray")?;
        state.dispatch_owner = Some(thread::current().id());
        state.dispatch_depth = state.dispatch_depth.saturating_add(1);
        Ok((
            value,
            SafeArrayLease {
                inner: Arc::clone(self),
                is_dispatch: true,
            },
            slots,
        ))
    }

    pub(crate) fn release_detached(&self, py: Python<'_>) -> PyResult<()> {
        let (value, context_slots, was_tracked) = {
            let mut state = self.lock_state()?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComSafeArray.release() is already in progress on another thread",
                ));
            }
            if state.value.is_none() {
                return Ok(());
            }
            self.verify_owner("DynComSafeArray.release()")?;
            if self.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot release DynComSafeArray while a native COM invocation is in flight",
                ));
            }
            state.live = None;
            state.releasing = true;
            let value = state.value.take().expect("checked above");
            let context_slots = std::mem::take(&mut state.context_slots);
            let was_tracked = std::mem::replace(&mut state.tracked, false);
            (value, context_slots, was_tracked)
        };
        let _reset = ReleasingReset {
            mutex: &self.state,
            clear: |s| s.releasing = false,
        };
        detach_native(py, NativeSend((value, context_slots)), drop);
        drop(_reset);
        if was_tracked {
            decrement_tracked_handle(&self.foreign_drops);
        }
        Ok(())
    }
}

#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComSafeArray {
    pub(crate) inner: Arc<SafeArrayHolderInner>,
}

impl DynComSafeArray {
    pub(crate) fn from_core(
        value: dynwinrt::com::SafeArrayValue,
        has_com_interfaces: bool,
    ) -> PyResult<Self> {
        Self::from_core_with_slots(value, has_com_interfaces, Vec::new())
    }

    pub(crate) fn from_core_with_slots(
        value: dynwinrt::com::SafeArrayValue,
        has_com_interfaces: bool,
        context_slots: Vec<OwnedContextSlot>,
    ) -> PyResult<Self> {
        let (owner, foreign_drops) = if has_com_interfaces {
            match ComOwner::require_initialized() {
                Ok(owner) => (Some(owner), current_thread_foreign_drops()),
                Err(err) => {
                    drop_detached_if_attached(NativeSend((value, context_slots)));
                    return Err(err);
                }
            }
        } else {
            (None, None)
        };
        let inner = Arc::new(SafeArrayHolderInner {
            owner,
            foreign_drops,
            state: Mutex::new(SafeArrayState {
                live: Some(LiveGuard::new(&diagnostics::COM_SAFE_ARRAYS)),
                value: Some(value),
                context_slots,
                releasing: false,
                tracked: false,
                dispatch_owner: None,
                dispatch_depth: 0,
            }),
            lease: AtomicIsize::new(0),
        });
        if has_com_interfaces
            && track_automation_owner(
                TrackedAutomationOwner::SafeArray(Arc::downgrade(&inner)),
                &inner.foreign_drops,
            )
        {
            inner
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .tracked = true;
        }
        Ok(Self { inner })
    }

    fn create_non_com(
        py: Python<'_>,
        element_type: dynwinrt::com::SafeArrayElementType,
        values: Vec<dynwinrt::com::SafeArrayElementValue>,
        bounds: Vec<dynwinrt::com::SafeArrayBound>,
    ) -> PyResult<Self> {
        let sa = detach_native(
            py,
            NativeSend((values, bounds)),
            move |NativeSend((values, bounds))| {
                dynwinrt::com::SafeArrayValue::new(element_type, bounds, values).map(NativeSend)
            },
        )
        .map_err(map_com_error)?;
        Self::from_core(sa.0, false)
    }

    fn read_elements_detached(
        &self,
        py: Python<'_>,
        op: &str,
    ) -> PyResult<Vec<(dynwinrt::com::SafeArrayElementValue, bool)>> {
        let elems = self.read_elements_with_slots_detached(py, op, false)?;
        Ok(elems
            .into_iter()
            .map(|(elem, has_com, _)| (elem, has_com))
            .collect())
    }

    fn read_elements_with_slots_detached(
        &self,
        py: Python<'_>,
        op: &str,
        capture_slots: bool,
    ) -> PyResult<Vec<SafeArrayElementWithSlots>> {
        let parent_has_com = self.inner.has_com_owner();
        let owner = self.inner.owner;
        let parent_slots = if capture_slots && parent_has_com {
            self.inner.clone_context_slots_unchecked(op)?
        } else {
            Vec::new()
        };
        let (sa, lease) = match self.inner.acquire_shared(op) {
            Ok(pair) => pair,
            Err(err) => {
                if !parent_slots.is_empty() {
                    detach_native(py, NativeSend(parent_slots), drop);
                }
                return Err(err);
            }
        };
        let raw_elems = match detach_native(
            py,
            NativeSend((sa, lease)),
            move |NativeSend((sa, lease))| {
                let res = sa.elements().map(|elems| {
                    NativeSend(
                        elems
                            .into_iter()
                            .map(|elem| {
                                let (has_com, captured) = match &elem {
                                    dynwinrt::com::SafeArrayElementValue::Variant(v) => {
                                        let has_com =
                                            parent_has_com && variant_has_com_interfaces_off_gil(v);
                                        let captured = if capture_slots && has_com {
                                            owner.and_then(|o| {
                                                capture_variant_context_slots_off_gil(v, o)
                                            })
                                        } else {
                                            Some(Vec::new())
                                        };
                                        (has_com, captured)
                                    }
                                    dynwinrt::com::SafeArrayElementValue::Unknown(Some(unk))
                                    | dynwinrt::com::SafeArrayElementValue::Dispatch(Some(unk)) => {
                                        let slots = if capture_slots {
                                            owner.map(|o| {
                                                vec![OwnedContextSlot::for_object_off_gil(unk, o)]
                                            })
                                        } else {
                                            Some(Vec::new())
                                        };
                                        (true, slots)
                                    }
                                    _ => (false, Some(Vec::new())),
                                };
                                (elem, has_com, captured)
                            })
                            .collect::<Vec<_>>(),
                    )
                });
                drop(sa);
                drop(lease);
                res
            },
        ) {
            Ok(out) => out.0,
            Err(err) => {
                if !parent_slots.is_empty() {
                    detach_native(py, NativeSend(parent_slots), drop);
                }
                return Err(map_com_error(err));
            }
        };

        let mut resolved = Vec::with_capacity(raw_elems.len());
        let context = ExtractionContext::new(&parent_slots);
        let mut iter = raw_elems.into_iter();
        while let Some((elem, has_com, captured)) = iter.next() {
            let slots = if capture_slots {
                match resolve_extracted_context_slots(py, has_com, captured, &context, op) {
                    Ok(slots) => slots,
                    Err(err) => {
                        let rest: Vec<_> = iter.collect();
                        detach_native(py, NativeSend((elem, rest, resolved, parent_slots)), drop);
                        return Err(err);
                    }
                }
            } else {
                Vec::new()
            };
            resolved.push((elem, has_com, slots));
        }
        if !parent_slots.is_empty() {
            detach_native(py, NativeSend(parent_slots), drop);
        }
        Ok(resolved)
    }
}

fn extracted_interface(unk: IUnknown, mut slots: Vec<OwnedContextSlot>) -> PyResult<DynComValue> {
    if slots.len() != 1 {
        drop_detached_if_attached(NativeSend((unk, slots)));
        return Err(PyRuntimeError::new_err(
            "Cannot verify extracted COM interface provenance",
        ));
    }
    DynComValue::from_com_object_with_slot(unk, slots.pop().unwrap())
}

type SafeArrayElementWithSlots = (
    dynwinrt::com::SafeArrayElementValue,
    bool,
    Vec<OwnedContextSlot>,
);

fn convert_safearray_elements_to_list<'py, F>(
    py: Python<'py>,
    elems: Vec<SafeArrayElementWithSlots>,
    mut convert_one: F,
) -> PyResult<Bound<'py, PyList>>
where
    F: FnMut(
        Python<'py>,
        usize,
        dynwinrt::com::SafeArrayElementValue,
        bool,
        Vec<OwnedContextSlot>,
    ) -> PyResult<Py<PyAny>>,
{
    let mut items: Vec<Py<PyAny>> = Vec::with_capacity(elems.len());
    let mut iter = elems.into_iter().enumerate();
    while let Some((index, (elem, has_com, slots))) = iter.next() {
        match convert_one(py, index, elem, has_com, slots) {
            Ok(obj) => items.push(obj),
            Err(err) => {
                let rest: Vec<_> = iter.map(|(_, triple)| triple).collect();
                if !rest.is_empty() {
                    detach_native(py, NativeSend(rest), drop);
                }
                for obj in items {
                    if let Ok(com_val) = obj.bind(py).cast::<DynComValue>() {
                        let _ = com_val.get().inner.release_detached(py);
                    } else if let Ok(var) = obj.bind(py).cast::<DynComVariant>() {
                        let _ = var.get().inner.release_detached(py);
                    }
                }
                return Err(err);
            }
        }
    }
    match PyList::new(py, &items) {
        Ok(list) => Ok(list),
        Err(err) => {
            for obj in items {
                if let Ok(com_val) = obj.bind(py).cast::<DynComValue>() {
                    let _ = com_val.get().inner.release_detached(py);
                } else if let Ok(var) = obj.bind(py).cast::<DynComVariant>() {
                    let _ = var.get().inner.release_detached(py);
                }
            }
            Err(err)
        }
    }
}

type GatheredComPtrs = (
    Vec<Option<usize>>,
    Vec<ComInvocationPin>,
    Vec<OwnedContextSlot>,
);

fn gather_optional_com_ptrs(
    py: Python<'_>,
    values: &Bound<'_, PyAny>,
    op: &str,
) -> PyResult<GatheredComPtrs> {
    let seq = require_non_string_sequence(values, op, false)?;
    let len = seq.len()?;
    let mut ptrs = Vec::with_capacity(len);
    let mut pins = Vec::with_capacity(len);
    let mut slots = Vec::with_capacity(len);
    let gather_res: PyResult<()> = (|| {
        for index in 0..len {
            let item = seq.get_item(index)?;
            if item.is_none() {
                ptrs.push(None);
                continue;
            }
            let com_val = item.cast::<DynComValue>().map_err(|_| {
                PyTypeError::new_err(format!(
                    "{op} element {index} must be a DynComValue or None, not {}",
                    item.get_type()
                        .name()
                        .map_or_else(|_| "unknown".to_string(), |n| n.to_string())
                ))
            })?;
            let (raw_ptr, pin, slot) = com_val.get().pin_receiver_with_context(op)?;
            ptrs.push(Some(raw_ptr as usize));
            pins.push(pin);
            slots.push(slot);
        }
        Ok(())
    })();
    if let Err(err) = gather_res {
        if !pins.is_empty() || !slots.is_empty() {
            detach_native(
                py,
                (DetachedPinList(pins), NativeSend(slots)),
                |(pins, slots)| {
                    drop(slots);
                    pins.release();
                },
            );
        }
        return Err(err);
    }
    Ok((ptrs, pins, slots))
}

#[pymethods]
impl DynComSafeArray {
    #[staticmethod]
    #[pyo3(signature = (values, bounds=None))]
    fn from_i8(
        py: Python<'_>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let seq = require_non_string_sequence(values, "DynComSafeArray.from_i8()", false)?;
        let len = seq.len()?;
        let mut elems = Vec::with_capacity(len);
        for index in 0..len {
            elems.push(dynwinrt::com::SafeArrayElementValue::I8(parse_i8(
                &seq.get_item(index)?,
                "element",
            )?));
        }
        let parsed_bounds =
            parse_safearray_bounds(bounds, elems.len(), "DynComSafeArray.from_i8()")?;
        Self::create_non_com(
            py,
            dynwinrt::com::SafeArrayElementType::I8,
            elems,
            parsed_bounds,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (values, bounds=None))]
    fn from_u8(
        py: Python<'_>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let seq = require_non_string_sequence(values, "DynComSafeArray.from_u8()", true)?;
        let len = seq.len()?;
        let mut elems = Vec::with_capacity(len);
        for index in 0..len {
            elems.push(dynwinrt::com::SafeArrayElementValue::U8(parse_u8(
                &seq.get_item(index)?,
                "element",
            )?));
        }
        let parsed_bounds =
            parse_safearray_bounds(bounds, elems.len(), "DynComSafeArray.from_u8()")?;
        Self::create_non_com(
            py,
            dynwinrt::com::SafeArrayElementType::U8,
            elems,
            parsed_bounds,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (values, bounds=None))]
    fn from_i16(
        py: Python<'_>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let seq = require_non_string_sequence(values, "DynComSafeArray.from_i16()", false)?;
        let len = seq.len()?;
        let mut elems = Vec::with_capacity(len);
        for index in 0..len {
            elems.push(dynwinrt::com::SafeArrayElementValue::I16(parse_i16(
                &seq.get_item(index)?,
                "element",
            )?));
        }
        let parsed_bounds =
            parse_safearray_bounds(bounds, elems.len(), "DynComSafeArray.from_i16()")?;
        Self::create_non_com(
            py,
            dynwinrt::com::SafeArrayElementType::I16,
            elems,
            parsed_bounds,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (values, bounds=None))]
    fn from_u16(
        py: Python<'_>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let seq = require_non_string_sequence(values, "DynComSafeArray.from_u16()", false)?;
        let len = seq.len()?;
        let mut elems = Vec::with_capacity(len);
        for index in 0..len {
            elems.push(dynwinrt::com::SafeArrayElementValue::U16(parse_u16(
                &seq.get_item(index)?,
                "element",
            )?));
        }
        let parsed_bounds =
            parse_safearray_bounds(bounds, elems.len(), "DynComSafeArray.from_u16()")?;
        Self::create_non_com(
            py,
            dynwinrt::com::SafeArrayElementType::U16,
            elems,
            parsed_bounds,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (values, bounds=None))]
    fn from_i32(
        py: Python<'_>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let seq = require_non_string_sequence(values, "DynComSafeArray.from_i32()", false)?;
        let len = seq.len()?;
        let mut elems = Vec::with_capacity(len);
        for index in 0..len {
            elems.push(dynwinrt::com::SafeArrayElementValue::I32(parse_i32(
                &seq.get_item(index)?,
                "element",
            )?));
        }
        let parsed_bounds =
            parse_safearray_bounds(bounds, elems.len(), "DynComSafeArray.from_i32()")?;
        Self::create_non_com(
            py,
            dynwinrt::com::SafeArrayElementType::I32,
            elems,
            parsed_bounds,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (values, bounds=None))]
    fn from_u32(
        py: Python<'_>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let seq = require_non_string_sequence(values, "DynComSafeArray.from_u32()", false)?;
        let len = seq.len()?;
        let mut elems = Vec::with_capacity(len);
        for index in 0..len {
            elems.push(dynwinrt::com::SafeArrayElementValue::U32(parse_u32(
                &seq.get_item(index)?,
                "element",
            )?));
        }
        let parsed_bounds =
            parse_safearray_bounds(bounds, elems.len(), "DynComSafeArray.from_u32()")?;
        Self::create_non_com(
            py,
            dynwinrt::com::SafeArrayElementType::U32,
            elems,
            parsed_bounds,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (values, bounds=None))]
    fn from_i64(
        py: Python<'_>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let seq = require_non_string_sequence(values, "DynComSafeArray.from_i64()", false)?;
        let len = seq.len()?;
        let mut elems = Vec::with_capacity(len);
        for index in 0..len {
            elems.push(dynwinrt::com::SafeArrayElementValue::I64(parse_i64(
                &seq.get_item(index)?,
                "element",
            )?));
        }
        let parsed_bounds =
            parse_safearray_bounds(bounds, elems.len(), "DynComSafeArray.from_i64()")?;
        Self::create_non_com(
            py,
            dynwinrt::com::SafeArrayElementType::I64,
            elems,
            parsed_bounds,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (values, bounds=None))]
    fn from_u64(
        py: Python<'_>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let seq = require_non_string_sequence(values, "DynComSafeArray.from_u64()", false)?;
        let len = seq.len()?;
        let mut elems = Vec::with_capacity(len);
        for index in 0..len {
            elems.push(dynwinrt::com::SafeArrayElementValue::U64(parse_u64(
                &seq.get_item(index)?,
                "element",
            )?));
        }
        let parsed_bounds =
            parse_safearray_bounds(bounds, elems.len(), "DynComSafeArray.from_u64()")?;
        Self::create_non_com(
            py,
            dynwinrt::com::SafeArrayElementType::U64,
            elems,
            parsed_bounds,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (values, bounds=None))]
    fn from_f32(
        py: Python<'_>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let seq = require_non_string_sequence(values, "DynComSafeArray.from_f32()", false)?;
        let len = seq.len()?;
        let mut elems = Vec::with_capacity(len);
        for index in 0..len {
            elems.push(dynwinrt::com::SafeArrayElementValue::F32(parse_f32_strict(
                &seq.get_item(index)?,
                "element",
            )?));
        }
        let parsed_bounds =
            parse_safearray_bounds(bounds, elems.len(), "DynComSafeArray.from_f32()")?;
        Self::create_non_com(
            py,
            dynwinrt::com::SafeArrayElementType::F32,
            elems,
            parsed_bounds,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (values, bounds=None))]
    fn from_f64(
        py: Python<'_>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let seq = require_non_string_sequence(values, "DynComSafeArray.from_f64()", false)?;
        let len = seq.len()?;
        let mut elems = Vec::with_capacity(len);
        for index in 0..len {
            elems.push(dynwinrt::com::SafeArrayElementValue::F64(parse_f64_strict(
                &seq.get_item(index)?,
                "element",
            )?));
        }
        let parsed_bounds =
            parse_safearray_bounds(bounds, elems.len(), "DynComSafeArray.from_f64()")?;
        Self::create_non_com(
            py,
            dynwinrt::com::SafeArrayElementType::F64,
            elems,
            parsed_bounds,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (values, bounds=None))]
    fn from_bool(
        py: Python<'_>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let seq = require_non_string_sequence(values, "DynComSafeArray.from_bool()", false)?;
        let len = seq.len()?;
        let mut elems = Vec::with_capacity(len);
        for index in 0..len {
            elems.push(dynwinrt::com::SafeArrayElementValue::Bool(
                parse_bool_strict(&seq.get_item(index)?, "element")?,
            ));
        }
        let parsed_bounds =
            parse_safearray_bounds(bounds, elems.len(), "DynComSafeArray.from_bool()")?;
        Self::create_non_com(
            py,
            dynwinrt::com::SafeArrayElementType::Bool,
            elems,
            parsed_bounds,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (values, bounds=None))]
    fn from_bstr(
        py: Python<'_>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let seq = require_non_string_sequence(values, "DynComSafeArray.from_bstr()", false)?;
        let len = seq.len()?;
        let mut elems = Vec::with_capacity(len);
        for index in 0..len {
            let text = require_str(&seq.get_item(index)?, "DynComSafeArray.from_bstr() element")?;
            elems.push(dynwinrt::com::SafeArrayElementValue::Bstr(text));
        }
        let parsed_bounds =
            parse_safearray_bounds(bounds, elems.len(), "DynComSafeArray.from_bstr()")?;
        Self::create_non_com(
            py,
            dynwinrt::com::SafeArrayElementType::Bstr,
            elems,
            parsed_bounds,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (values, bounds=None))]
    fn from_unknown(
        py: Python<'_>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        drain_foreign_com_drops(Some(py));
        let (ptrs, pins, slots) =
            gather_optional_com_ptrs(py, values, "DynComSafeArray.from_unknown()")?;
        let parsed_bounds =
            match parse_safearray_bounds(bounds, ptrs.len(), "DynComSafeArray.from_unknown()") {
                Ok(b) => b,
                Err(err) => {
                    if !pins.is_empty() || !slots.is_empty() {
                        detach_native(
                            py,
                            (DetachedPinList(pins), NativeSend(slots)),
                            |(pins, slots)| {
                                drop(slots);
                                pins.release();
                            },
                        );
                    }
                    return Err(err);
                }
            };
        let has_com = ptrs.iter().any(Option::is_some);
        let (sa, slots) = detach_native(
            py,
            NativeSend((ptrs, parsed_bounds, DetachedPinList(pins), slots)),
            |NativeSend((ptrs, bounds, pins, slots))| {
                let res = (|| {
                    ensure_slots_idle_off_gil(&slots)?;
                    let mut elems = Vec::with_capacity(ptrs.len());
                    for item in ptrs {
                        match item {
                            None => elems.push(dynwinrt::com::SafeArrayElementValue::Unknown(None)),
                            Some(addr) => {
                                let raw = addr as *mut c_void;
                                let borrowed = unsafe { IUnknown::from_raw_borrowed(&raw) }
                                    .ok_or_else(|| {
                                        dynwinrt::Error::WindowsError(
                                            windows::core::Error::from_hresult(E_POINTER),
                                        )
                                    })?;
                                elems.push(dynwinrt::com::SafeArrayElementValue::Unknown(Some(
                                    borrowed.clone(),
                                )));
                            }
                        }
                    }
                    let sa = dynwinrt::com::SafeArrayValue::new(
                        dynwinrt::com::SafeArrayElementType::Unknown,
                        bounds,
                        elems,
                    )?;
                    Ok(NativeSend((sa, slots)))
                })();
                pins.release();
                res
            },
        )
        .map_err(map_com_error)?
        .0;
        Self::from_core_with_slots(sa, has_com, slots)
    }

    #[staticmethod]
    #[pyo3(signature = (values, bounds=None))]
    fn from_dispatch(
        py: Python<'_>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        drain_foreign_com_drops(Some(py));
        let (ptrs, pins, slots) =
            gather_optional_com_ptrs(py, values, "DynComSafeArray.from_dispatch()")?;
        let parsed_bounds =
            match parse_safearray_bounds(bounds, ptrs.len(), "DynComSafeArray.from_dispatch()") {
                Ok(b) => b,
                Err(err) => {
                    if !pins.is_empty() || !slots.is_empty() {
                        detach_native(
                            py,
                            (DetachedPinList(pins), NativeSend(slots)),
                            |(pins, slots)| {
                                drop(slots);
                                pins.release();
                            },
                        );
                    }
                    return Err(err);
                }
            };
        let has_com = ptrs.iter().any(Option::is_some);
        let (sa, slots) = detach_native(
            py,
            NativeSend((ptrs, parsed_bounds, DetachedPinList(pins), slots)),
            |NativeSend((ptrs, bounds, pins, slots))| {
                let res = (|| {
                    ensure_slots_idle_off_gil(&slots)?;
                    let mut elems = Vec::with_capacity(ptrs.len());
                    for item in ptrs {
                        match item {
                            None => {
                                elems.push(dynwinrt::com::SafeArrayElementValue::Dispatch(None))
                            }
                            Some(addr) => {
                                let raw = addr as *mut c_void;
                                let borrowed = unsafe { IUnknown::from_raw_borrowed(&raw) }
                                    .ok_or_else(|| {
                                        dynwinrt::Error::WindowsError(
                                            windows::core::Error::from_hresult(E_POINTER),
                                        )
                                    })?;
                                let disp: IDispatch =
                                    borrowed.cast().map_err(dynwinrt::Error::WindowsError)?;
                                let unk: IUnknown =
                                    disp.cast().map_err(dynwinrt::Error::WindowsError)?;
                                elems.push(dynwinrt::com::SafeArrayElementValue::Dispatch(Some(
                                    unk,
                                )));
                            }
                        }
                    }
                    let sa = dynwinrt::com::SafeArrayValue::new(
                        dynwinrt::com::SafeArrayElementType::Dispatch,
                        bounds,
                        elems,
                    )?;
                    Ok(NativeSend((sa, slots)))
                })();
                pins.release();
                res
            },
        )
        .map_err(map_com_error)?
        .0;
        Self::from_core_with_slots(sa, has_com, slots)
    }

    #[staticmethod]
    #[pyo3(signature = (iid, values, bounds=None))]
    fn from_interface(
        py: Python<'_>,
        iid: &Bound<'_, PyAny>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        drain_foreign_com_drops(Some(py));
        let guid = parse_guid(iid, "iid")?;
        let (ptrs, pins, slots) =
            gather_optional_com_ptrs(py, values, "DynComSafeArray.from_interface()")?;
        let parsed_bounds =
            match parse_safearray_bounds(bounds, ptrs.len(), "DynComSafeArray.from_interface()") {
                Ok(b) => b,
                Err(err) => {
                    if !pins.is_empty() || !slots.is_empty() {
                        detach_native(
                            py,
                            (DetachedPinList(pins), NativeSend(slots)),
                            |(pins, slots)| {
                                drop(slots);
                                pins.release();
                            },
                        );
                    }
                    return Err(err);
                }
            };
        let has_com = ptrs.iter().any(Option::is_some);
        let (sa, slots) = detach_native(
            py,
            NativeSend((guid, ptrs, parsed_bounds, DetachedPinList(pins), slots)),
            |NativeSend((guid, ptrs, bounds, pins, slots))| {
                let res = (|| {
                    ensure_slots_idle_off_gil(&slots)?;
                    let mut elems = Vec::with_capacity(ptrs.len());
                    for item in ptrs {
                        match item {
                            None => elems.push(dynwinrt::com::SafeArrayElementValue::Unknown(None)),
                            Some(addr) => {
                                let raw = addr as *mut c_void;
                                let borrowed = unsafe { IUnknown::from_raw_borrowed(&raw) }
                                    .ok_or_else(|| {
                                        dynwinrt::Error::WindowsError(
                                            windows::core::Error::from_hresult(E_POINTER),
                                        )
                                    })?;
                                elems.push(dynwinrt::com::SafeArrayElementValue::Unknown(Some(
                                    borrowed.clone(),
                                )));
                            }
                        }
                    }
                    let sa = dynwinrt::com::SafeArrayValue::new_interface(guid, bounds, elems)?;
                    Ok(NativeSend((sa, slots)))
                })();
                pins.release();
                res
            },
        )
        .map_err(map_com_error)?
        .0;
        Self::from_core_with_slots(sa, has_com, slots)
    }

    #[staticmethod]
    #[pyo3(signature = (values, bounds=None))]
    fn from_variant(
        py: Python<'_>,
        values: &Bound<'_, PyAny>,
        bounds: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        drain_foreign_com_drops(Some(py));
        let seq = require_non_string_sequence(values, "DynComSafeArray.from_variant()", false)?;
        let len = seq.len()?;
        let mut variants = Vec::with_capacity(len);
        let mut leases = Vec::with_capacity(len);
        let mut context_slots = Vec::new();
        let mut has_com = false;
        let gather_res: PyResult<()> = (|| {
            for index in 0..len {
                let item = seq.get_item(index)?;
                let var = item.cast::<DynComVariant>().map_err(|_| {
                    PyTypeError::new_err(format!(
                        "DynComSafeArray.from_variant() element {index} must be a DynComVariant, not {}",
                        item.get_type()
                            .name()
                            .map_or_else(|_| "unknown".to_string(), |n| n.to_string())
                    ))
                })?;
                if var.get().inner.has_com_owner() {
                    has_com = true;
                }
                let item_slots = var
                    .get()
                    .inner
                    .clone_context_slots("DynComSafeArray.from_variant()")?;
                let (v, lease) = var
                    .get()
                    .inner
                    .acquire_shared("DynComSafeArray.from_variant()")?;
                variants.push(dynwinrt::com::SafeArrayElementValue::Variant(v));
                leases.push(lease);
                context_slots.extend(item_slots);
            }
            Ok(())
        })();
        if let Err(err) = gather_res {
            detach_native(
                py,
                (
                    NativeSend(variants),
                    NativeSend(leases),
                    NativeSend(context_slots),
                ),
                drop,
            );
            return Err(err);
        }
        let parsed_bounds = match parse_safearray_bounds(
            bounds,
            variants.len(),
            "DynComSafeArray.from_variant()",
        ) {
            Ok(b) => b,
            Err(err) => {
                detach_native(
                    py,
                    (
                        NativeSend(variants),
                        NativeSend(leases),
                        NativeSend(context_slots),
                    ),
                    drop,
                );
                return Err(err);
            }
        };
        let sa = match detach_native(
            py,
            NativeSend((variants, parsed_bounds, leases)),
            |NativeSend((variants, bounds, leases))| {
                let res = dynwinrt::com::SafeArrayValue::new(
                    dynwinrt::com::SafeArrayElementType::Variant,
                    bounds,
                    variants,
                )
                .map(NativeSend);
                drop(leases);
                res
            },
        ) {
            Ok(sa) => sa,
            Err(err) => {
                if !context_slots.is_empty() {
                    detach_native(py, NativeSend(context_slots), drop);
                }
                return Err(map_com_error(err));
            }
        };
        Self::from_core_with_slots(sa.0, has_com, context_slots)
    }

    #[getter]
    fn element_type(&self) -> PyResult<&'static str> {
        let state = self.inner.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComSafeArray is currently being released",
            ));
        }
        let value = state.value.as_ref().ok_or_else(released_safearray_err)?;
        self.inner.verify_owner("DynComSafeArray.element_type")?;
        Ok(safe_array_element_kind_name(value.element_type()))
    }

    #[getter]
    fn interface_iid(&self) -> PyResult<Option<WinGUID>> {
        let state = self.inner.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComSafeArray is currently being released",
            ));
        }
        let value = state.value.as_ref().ok_or_else(released_safearray_err)?;
        self.inner.verify_owner("DynComSafeArray.interface_iid")?;
        Ok(value.interface_iid().map(WinGUID))
    }

    #[getter]
    fn bounds<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let raw_bounds: Vec<DynComSafeArrayBound> = {
            let state = self.inner.lock_state()?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComSafeArray is currently being released",
                ));
            }
            let value = state.value.as_ref().ok_or_else(released_safearray_err)?;
            self.inner.verify_owner("DynComSafeArray.bounds")?;
            value
                .bounds()
                .iter()
                .copied()
                .map(|inner| DynComSafeArrayBound { inner })
                .collect()
        };
        PyTuple::new(py, raw_bounds)
    }

    #[getter]
    fn rank(&self) -> PyResult<usize> {
        let state = self.inner.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComSafeArray is currently being released",
            ));
        }
        let value = state.value.as_ref().ok_or_else(released_safearray_err)?;
        self.inner.verify_owner("DynComSafeArray.rank")?;
        Ok(value.bounds().len())
    }

    #[getter]
    fn is_released(&self) -> bool {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.value.is_none() && !state.releasing
    }

    fn __len__(&self) -> PyResult<usize> {
        let state = self.inner.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComSafeArray is currently being released",
            ));
        }
        let value = state.value.as_ref().ok_or_else(released_safearray_err)?;
        self.inner.verify_owner("len(DynComSafeArray)")?;
        Ok(value.len())
    }

    fn to_ints(&self, py: Python<'_>) -> PyResult<Vec<i128>> {
        let elem_type = self.element_type()?;
        if !matches!(
            elem_type,
            "i8" | "u8" | "i16" | "u16" | "i32" | "u32" | "i64" | "u64"
        ) {
            return Err(PyTypeError::new_err(format!(
                "DynComSafeArray element type `{elem_type}` is not an integer type"
            )));
        }
        let elems = self.read_elements_detached(py, "DynComSafeArray.to_ints()")?;
        let mut out = Vec::with_capacity(elems.len());
        for (elem, _) in elems {
            match elem {
                dynwinrt::com::SafeArrayElementValue::I8(v) => out.push(i128::from(v)),
                dynwinrt::com::SafeArrayElementValue::U8(v) => out.push(i128::from(v)),
                dynwinrt::com::SafeArrayElementValue::I16(v) => out.push(i128::from(v)),
                dynwinrt::com::SafeArrayElementValue::U16(v) => out.push(i128::from(v)),
                dynwinrt::com::SafeArrayElementValue::I32(v) => out.push(i128::from(v)),
                dynwinrt::com::SafeArrayElementValue::U32(v) => out.push(i128::from(v)),
                dynwinrt::com::SafeArrayElementValue::I64(v) => out.push(i128::from(v)),
                dynwinrt::com::SafeArrayElementValue::U64(v) => out.push(i128::from(v)),
                _ => unreachable!("checked element_type"),
            }
        }
        Ok(out)
    }

    fn to_floats(&self, py: Python<'_>) -> PyResult<Vec<f64>> {
        let elem_type = self.element_type()?;
        if !matches!(elem_type, "f32" | "f64") {
            return Err(PyTypeError::new_err(format!(
                "DynComSafeArray element type `{elem_type}` is not a floating-point type"
            )));
        }
        let elems = self.read_elements_detached(py, "DynComSafeArray.to_floats()")?;
        let mut out = Vec::with_capacity(elems.len());
        for (elem, _) in elems {
            match elem {
                dynwinrt::com::SafeArrayElementValue::F32(v) => out.push(f64::from(v)),
                dynwinrt::com::SafeArrayElementValue::F64(v) => out.push(v),
                _ => unreachable!("checked element_type"),
            }
        }
        Ok(out)
    }

    fn to_bools(&self, py: Python<'_>) -> PyResult<Vec<bool>> {
        let elem_type = self.element_type()?;
        if elem_type != "bool" {
            return Err(PyTypeError::new_err(format!(
                "DynComSafeArray element type `{elem_type}` is not VT_BOOL"
            )));
        }
        let elems = self.read_elements_detached(py, "DynComSafeArray.to_bools()")?;
        Ok(elems
            .into_iter()
            .map(|(elem, _)| match elem {
                dynwinrt::com::SafeArrayElementValue::Bool(v) => v,
                _ => unreachable!("checked element_type"),
            })
            .collect())
    }

    fn to_strings(&self, py: Python<'_>) -> PyResult<Vec<String>> {
        let elem_type = self.element_type()?;
        if elem_type != "bstr" {
            return Err(PyTypeError::new_err(format!(
                "DynComSafeArray element type `{elem_type}` is not VT_BSTR"
            )));
        }
        let elems = self.read_elements_detached(py, "DynComSafeArray.to_strings()")?;
        Ok(elems
            .into_iter()
            .map(|(elem, _)| match elem {
                dynwinrt::com::SafeArrayElementValue::Bstr(v) => v,
                _ => unreachable!("checked element_type"),
            })
            .collect())
    }

    fn to_interfaces(&self, py: Python<'_>) -> PyResult<Vec<Option<DynComValue>>> {
        let elem_type = self.element_type()?;
        if !matches!(elem_type, "unknown" | "dispatch") {
            return Err(PyTypeError::new_err(format!(
                "DynComSafeArray element type `{elem_type}` is not VT_UNKNOWN or VT_DISPATCH"
            )));
        }
        let elems =
            self.read_elements_with_slots_detached(py, "DynComSafeArray.to_interfaces()", true)?;
        let mut out = Vec::with_capacity(elems.len());
        let mut iter = elems.into_iter();
        while let Some((elem, _, slots)) = iter.next() {
            let opt_unk = match elem {
                dynwinrt::com::SafeArrayElementValue::Unknown(v)
                | dynwinrt::com::SafeArrayElementValue::Dispatch(v) => v,
                _ => unreachable!("checked element_type"),
            };
            match opt_unk
                .map(|unk| extracted_interface(unk, slots))
                .transpose()
            {
                Ok(v) => out.push(v),
                Err(err) => {
                    let rest: Vec<_> = iter.collect();
                    if !rest.is_empty() {
                        detach_native(py, NativeSend(rest), drop);
                    }
                    for existing in out.into_iter().flatten() {
                        let _ = existing.inner.release_detached(py);
                    }
                    return Err(err);
                }
            }
        }
        Ok(out)
    }

    fn to_variants(&self, py: Python<'_>) -> PyResult<Vec<DynComVariant>> {
        let elem_type = self.element_type()?;
        if elem_type != "variant" {
            return Err(PyTypeError::new_err(format!(
                "DynComSafeArray element type `{elem_type}` is not VT_VARIANT"
            )));
        }
        let elems =
            self.read_elements_with_slots_detached(py, "DynComSafeArray.to_variants()", true)?;
        let mut out = Vec::with_capacity(elems.len());
        let mut iter = elems.into_iter();
        while let Some((elem, has_com, slots)) = iter.next() {
            let v = match elem {
                dynwinrt::com::SafeArrayElementValue::Variant(v) => v,
                _ => unreachable!("checked element_type"),
            };
            match DynComVariant::from_core_with_slots(v, has_com, slots) {
                Ok(item) => out.push(item),
                Err(err) => {
                    let rest: Vec<_> = iter.collect();
                    if !rest.is_empty() {
                        detach_native(py, NativeSend(rest), drop);
                    }
                    for existing in out {
                        let _ = existing.inner.release_detached(py);
                    }
                    return Err(err);
                }
            }
        }
        Ok(out)
    }

    fn to_list<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let elems =
            self.read_elements_with_slots_detached(py, "DynComSafeArray.to_list()", true)?;
        convert_safearray_elements_to_list(py, elems, |py, _index, elem, has_com, slots| match elem
        {
            dynwinrt::com::SafeArrayElementValue::I8(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            dynwinrt::com::SafeArrayElementValue::U8(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            dynwinrt::com::SafeArrayElementValue::I16(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            dynwinrt::com::SafeArrayElementValue::U16(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            dynwinrt::com::SafeArrayElementValue::I32(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            dynwinrt::com::SafeArrayElementValue::U32(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            dynwinrt::com::SafeArrayElementValue::I64(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            dynwinrt::com::SafeArrayElementValue::U64(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            dynwinrt::com::SafeArrayElementValue::F32(v) => {
                Ok(f64::from(v).into_pyobject(py)?.into_any().unbind())
            }
            dynwinrt::com::SafeArrayElementValue::F64(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            dynwinrt::com::SafeArrayElementValue::Bool(v) => {
                Ok(v.into_pyobject(py)?.to_owned().into_any().unbind())
            }
            dynwinrt::com::SafeArrayElementValue::Bstr(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            dynwinrt::com::SafeArrayElementValue::Unknown(v)
            | dynwinrt::com::SafeArrayElementValue::Dispatch(v) => match v {
                Some(unk) => Ok(Py::new(py, extracted_interface(unk, slots)?)?.into_any()),
                None => Ok(py.None()),
            },
            dynwinrt::com::SafeArrayElementValue::Variant(v) => Ok(Py::new(
                py,
                DynComVariant::from_core_with_slots(v, has_com, slots)?,
            )?
            .into_any()),
        })
    }

    fn release(&self, py: Python<'_>) -> PyResult<()> {
        drain_foreign_com_drops(Some(py));
        self.inner.release_detached(py)
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            let state = borrowed.inner.lock_state()?;
            if state.value.is_none() {
                return Err(released_safearray_err());
            }
            borrowed.inner.verify_owner("DynComSafeArray.__enter__()")?;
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
        exit_with_release(py, exc_value, self.inner.release_detached(py))
    }

    fn __repr__(&self) -> String {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match state.value.as_ref() {
            Some(sa) => format!(
                "DynComSafeArray(element_type={:?}, len={}, rank={})",
                safe_array_element_kind_name(sa.element_type()),
                sa.len(),
                sa.bounds().len()
            ),
            None => "DynComSafeArray(<released>)".to_string(),
        }
    }
}

// ======================================================================
// 3. DynComDispatchParams, DynComExcepInfo, DynComDispatchInvokeResult
// ======================================================================

struct DispatchParamsState {
    value: Option<dynwinrt::com::DispatchParamsValue>,
    context_slots: Vec<OwnedContextSlot>,
    releasing: bool,
    tracked: bool,
    dispatch_owner: Option<ThreadId>,
    dispatch_depth: usize,
}

pub(crate) struct DispatchParamsHolderInner {
    owner: Option<ComOwner>,
    foreign_drops: Option<Arc<ForeignComDropQueue>>,
    state: Mutex<DispatchParamsState>,
    lease: AtomicIsize,
}

unsafe impl Send for DispatchParamsHolderInner {}
unsafe impl Sync for DispatchParamsHolderInner {}

impl Drop for DispatchParamsHolderInner {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let was_tracked = std::mem::replace(&mut state.tracked, false);
        let context_slots = std::mem::take(&mut state.context_slots);
        let Some(value) = state.value.take() else {
            if !context_slots.is_empty() {
                if self.owner.is_none_or(|o| o == ComOwner::current()) {
                    drop_detached_if_attached(NativeSend(context_slots));
                } else {
                    std::mem::forget(context_slots);
                    log_unsafe_native_owner_drop();
                }
            }
            if was_tracked {
                decrement_tracked_handle(&self.foreign_drops);
            }
            return;
        };
        if let Some(owner) = self.owner {
            if owner == ComOwner::current() {
                drop_detached_if_attached(NativeSend((value, context_slots)));
                if was_tracked {
                    decrement_tracked_handle(&self.foreign_drops);
                }
                return;
            }
            if thread::current().id() != owner.thread {
                enqueue_foreign_payload(
                    &self.foreign_drops,
                    owner,
                    ForeignDropPayload::DispatchParams {
                        value: NativeSend(value),
                        context_slots,
                    },
                    was_tracked,
                );
                return;
            }
            std::mem::forget((value, context_slots));
            log_unsafe_native_owner_drop();
            if was_tracked {
                decrement_tracked_handle(&self.foreign_drops);
            }
            return;
        }
        drop_detached_if_attached(NativeSend((value, context_slots)));
        if was_tracked {
            decrement_tracked_handle(&self.foreign_drops);
        }
    }
}

pub(crate) struct DispatchParamsLease {
    inner: Arc<DispatchParamsHolderInner>,
    is_dispatch: bool,
}

impl Drop for DispatchParamsLease {
    fn drop(&mut self) {
        if self.is_dispatch {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.dispatch_depth = state.dispatch_depth.saturating_sub(1);
            if state.dispatch_depth == 0 {
                state.dispatch_owner = None;
            }
        }
        self.inner.lease.fetch_sub(1, Ordering::AcqRel);
    }
}

fn released_dispatch_params_err() -> PyErr {
    PyRuntimeError::new_err(
        "This DynComDispatchParams has been released (via release(), context manager exit, \
         or ComApartment exit) and can no longer be used.",
    )
}

impl DispatchParamsHolderInner {
    pub(crate) fn has_com_owner(&self) -> bool {
        self.owner.is_some()
    }

    fn verify_owner(&self, op: &str) -> PyResult<()> {
        if let Some(owner) = self.owner {
            owner.verify_current(op)?;
        }
        Ok(())
    }

    fn lock_state(&self) -> PyResult<MutexGuard<'_, DispatchParamsState>> {
        self.state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComDispatchParams state is poisoned"))
    }

    pub(crate) fn acquire_shared(
        self: &Arc<Self>,
        op: &str,
    ) -> PyResult<(dynwinrt::com::DispatchParamsValue, DispatchParamsLease)> {
        let state = self.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComDispatchParams is currently being released",
            ));
        }
        check_not_dispatched_on_other_thread(state.dispatch_owner, "DynComDispatchParams")?;
        let value = state
            .value
            .as_ref()
            .ok_or_else(released_dispatch_params_err)?;
        self.verify_owner(op)?;
        acquire_shared_atomic_lease(&self.lease, "DynComDispatchParams")?;
        Ok((
            value.clone(),
            DispatchParamsLease {
                inner: Arc::clone(self),
                is_dispatch: false,
            },
        ))
    }

    pub(crate) fn ensure_context_idle(&self, op: &str) -> PyResult<()> {
        let slots = self.clone_context_slots_unchecked(op)?;
        // Drop the holder MutexGuard BEFORE checking context status or creating errors.
        ensure_slots_idle_py(&slots)
    }

    fn clone_context_slots_unchecked(&self, op: &str) -> PyResult<Vec<OwnedContextSlot>> {
        let state = self.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComDispatchParams is currently being released",
            ));
        }
        if state.value.is_none() {
            return Err(released_dispatch_params_err());
        }
        self.verify_owner(op)?;
        clone_slots_on_owner_thread(&state.context_slots, op)
    }

    pub(crate) fn acquire_dispatch(
        self: &Arc<Self>,
        op: &str,
    ) -> PyResult<(
        dynwinrt::com::DispatchParamsValue,
        DispatchParamsLease,
        Vec<OwnedContextSlot>,
    )> {
        let mut state = self.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComDispatchParams is currently being released",
            ));
        }
        check_not_dispatched_on_other_thread(state.dispatch_owner, "DynComDispatchParams")?;
        let value = state
            .value
            .as_ref()
            .ok_or_else(released_dispatch_params_err)?
            .clone();
        self.verify_owner(op)?;
        let slots = clone_slots_on_owner_thread(&state.context_slots, op)?;
        acquire_shared_atomic_lease(&self.lease, "DynComDispatchParams")?;
        state.dispatch_owner = Some(thread::current().id());
        state.dispatch_depth = state.dispatch_depth.saturating_add(1);
        Ok((
            value,
            DispatchParamsLease {
                inner: Arc::clone(self),
                is_dispatch: true,
            },
            slots,
        ))
    }

    pub(crate) fn release_detached(&self, py: Python<'_>) -> PyResult<()> {
        let (value, context_slots, was_tracked) = {
            let mut state = self.lock_state()?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComDispatchParams.release() is already in progress on another thread",
                ));
            }
            if state.value.is_none() {
                return Ok(());
            }
            self.verify_owner("DynComDispatchParams.release()")?;
            if self.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot release DynComDispatchParams while a native COM invocation is in flight",
                ));
            }
            state.releasing = true;
            let value = state.value.take().expect("checked above");
            let context_slots = std::mem::take(&mut state.context_slots);
            let was_tracked = std::mem::replace(&mut state.tracked, false);
            (value, context_slots, was_tracked)
        };
        let _reset = ReleasingReset {
            mutex: &self.state,
            clear: |s| s.releasing = false,
        };
        detach_native(py, NativeSend((value, context_slots)), drop);
        drop(_reset);
        if was_tracked {
            decrement_tracked_handle(&self.foreign_drops);
        }
        Ok(())
    }
}

#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComDispatchParams {
    pub(crate) inner: Arc<DispatchParamsHolderInner>,
}

impl DynComDispatchParams {
    fn from_core_with_slots(
        value: dynwinrt::com::DispatchParamsValue,
        has_com_interfaces: bool,
        context_slots: Vec<OwnedContextSlot>,
    ) -> PyResult<Self> {
        let (owner, foreign_drops) = if has_com_interfaces {
            match ComOwner::require_initialized() {
                Ok(owner) => (Some(owner), current_thread_foreign_drops()),
                Err(err) => {
                    drop_detached_if_attached(NativeSend((value, context_slots)));
                    return Err(err);
                }
            }
        } else {
            (None, None)
        };
        let inner = Arc::new(DispatchParamsHolderInner {
            owner,
            foreign_drops,
            state: Mutex::new(DispatchParamsState {
                value: Some(value),
                context_slots,
                releasing: false,
                tracked: false,
                dispatch_owner: None,
                dispatch_depth: 0,
            }),
            lease: AtomicIsize::new(0),
        });
        if has_com_interfaces
            && track_automation_owner(
                TrackedAutomationOwner::DispatchParams(Arc::downgrade(&inner)),
                &inner.foreign_drops,
            )
        {
            inner
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .tracked = true;
        }
        Ok(Self { inner })
    }
}

#[pymethods]
impl DynComDispatchParams {
    #[new]
    #[pyo3(signature = (arguments=None, named_dispids=None))]
    fn new(
        py: Python<'_>,
        arguments: Option<&Bound<'_, PyAny>>,
        named_dispids: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        drain_foreign_com_drops(Some(py));
        // Stage named DISPIDs outside any lock first.
        let dispids = match named_dispids {
            None => Vec::new(),
            Some(seq_any) => {
                let seq = require_non_string_sequence(
                    seq_any,
                    "DynComDispatchParams() named_dispids",
                    false,
                )?;
                let len = seq.len()?;
                let mut out = Vec::with_capacity(len);
                for index in 0..len {
                    out.push(parse_i32(&seq.get_item(index)?, "named_dispid")?);
                }
                out
            }
        };

        let mut variants = Vec::new();
        let mut leases = Vec::new();
        let mut context_slots = Vec::new();
        let mut has_com = false;
        if let Some(args_any) = arguments {
            let seq =
                require_non_string_sequence(args_any, "DynComDispatchParams() arguments", false)?;
            let len = seq.len()?;
            variants.reserve(len);
            leases.reserve(len);
            let gather_res: PyResult<()> = (|| {
                for index in 0..len {
                    let item = seq.get_item(index)?;
                    let var = item.cast::<DynComVariant>().map_err(|_| {
                        PyTypeError::new_err(format!(
                            "DynComDispatchParams() argument {index} must be a DynComVariant, not {}",
                            item.get_type()
                                .name()
                                .map_or_else(|_| "unknown".to_string(), |n| n.to_string())
                        ))
                    })?;
                    if var.get().inner.has_com_owner() {
                        has_com = true;
                    }
                    let item_slots = var
                        .get()
                        .inner
                        .clone_context_slots("DynComDispatchParams()")?;
                    let (v, lease) = var.get().inner.acquire_shared("DynComDispatchParams()")?;
                    variants.push(v);
                    leases.push(lease);
                    context_slots.extend(item_slots);
                }
                Ok(())
            })();
            if let Err(err) = gather_res {
                detach_native(
                    py,
                    (
                        NativeSend(variants),
                        NativeSend(leases),
                        NativeSend(context_slots),
                    ),
                    drop,
                );
                return Err(err);
            }
        }
        let params = match detach_native(
            py,
            NativeSend((variants, dispids, leases)),
            |NativeSend((variants, dispids, leases))| {
                let res =
                    dynwinrt::com::DispatchParamsValue::new(&variants, &dispids).map(NativeSend);
                drop(variants);
                drop(leases);
                res
            },
        ) {
            Ok(params) => params,
            Err(err) => {
                if !context_slots.is_empty() {
                    detach_native(py, NativeSend(context_slots), drop);
                }
                return Err(map_com_error(err));
            }
        };
        Self::from_core_with_slots(params.0, has_com, context_slots)
    }

    #[getter]
    fn argument_count(&self) -> PyResult<usize> {
        let state = self.inner.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComDispatchParams is currently being released",
            ));
        }
        let value = state
            .value
            .as_ref()
            .ok_or_else(released_dispatch_params_err)?;
        self.inner
            .verify_owner("DynComDispatchParams.argument_count")?;
        Ok(value.argument_count())
    }

    #[getter]
    fn named_dispids<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let dispids = {
            let state = self.inner.lock_state()?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComDispatchParams is currently being released",
                ));
            }
            let value = state
                .value
                .as_ref()
                .ok_or_else(released_dispatch_params_err)?;
            self.inner
                .verify_owner("DynComDispatchParams.named_dispids")?;
            value.named_dispids()
        };
        PyTuple::new(py, dispids)
    }

    #[getter]
    fn is_released(&self) -> bool {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.value.is_none() && !state.releasing
    }

    fn arguments(&self, py: Python<'_>) -> PyResult<Vec<DynComVariant>> {
        let parent_has_com = self.inner.has_com_owner();
        let owner = self.inner.owner;
        let op = "DynComDispatchParams.arguments()";
        let parent_slots = if parent_has_com {
            self.inner.clone_context_slots_unchecked(op)?
        } else {
            Vec::new()
        };
        let (params, lease) = match self.inner.acquire_shared(op) {
            Ok(pair) => pair,
            Err(err) => {
                if !parent_slots.is_empty() {
                    detach_native(py, NativeSend(parent_slots), drop);
                }
                return Err(err);
            }
        };
        let extracted = match detach_native(
            py,
            NativeSend((params, lease)),
            move |NativeSend((params, lease))| {
                let res = params.arguments().map(|list| {
                    NativeSend(
                        list.into_iter()
                            .map(|v| {
                                let has_com =
                                    parent_has_com && variant_has_com_interfaces_off_gil(&v);
                                let captured = if has_com {
                                    owner.and_then(|o| capture_variant_context_slots_off_gil(&v, o))
                                } else {
                                    Some(Vec::new())
                                };
                                (v, has_com, captured)
                            })
                            .collect::<Vec<_>>(),
                    )
                });
                drop(params);
                drop(lease);
                res
            },
        ) {
            Ok(list) => list.0,
            Err(err) => {
                if !parent_slots.is_empty() {
                    detach_native(py, NativeSend(parent_slots), drop);
                }
                return Err(map_com_error(err));
            }
        };

        let mut out: Vec<DynComVariant> = Vec::with_capacity(extracted.len());
        let context = ExtractionContext::new(&parent_slots);
        let mut iter = extracted.into_iter();
        while let Some((var, has_com, captured)) = iter.next() {
            let slots = match resolve_extracted_context_slots(py, has_com, captured, &context, op) {
                Ok(slots) => slots,
                Err(err) => {
                    let rest: Vec<_> = iter.collect();
                    detach_native(py, NativeSend((var, rest, parent_slots)), drop);
                    for existing in out {
                        let _ = existing.inner.release_detached(py);
                    }
                    return Err(err);
                }
            };
            match DynComVariant::from_core_with_slots(var, has_com, slots) {
                Ok(item) => out.push(item),
                Err(err) => {
                    let rest: Vec<_> = iter.collect();
                    if !rest.is_empty() || !parent_slots.is_empty() {
                        detach_native(py, NativeSend((rest, parent_slots)), drop);
                    }
                    for existing in out {
                        let _ = existing.inner.release_detached(py);
                    }
                    return Err(err);
                }
            }
        }
        if !parent_slots.is_empty() {
            detach_native(py, NativeSend(parent_slots), drop);
        }
        Ok(out)
    }

    fn clone(&self) -> PyResult<Self> {
        let (cloned, has_com, context_slots) = {
            let state = self.inner.lock_state()?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComDispatchParams is currently being released",
                ));
            }
            check_not_dispatched_on_other_thread(state.dispatch_owner, "DynComDispatchParams")?;
            let value = state
                .value
                .as_ref()
                .ok_or_else(released_dispatch_params_err)?;
            self.inner.verify_owner("DynComDispatchParams.clone()")?;
            let slots =
                clone_slots_on_owner_thread(&state.context_slots, "DynComDispatchParams.clone()")?;
            (value.clone(), self.inner.owner.is_some(), slots)
        };
        Self::from_core_with_slots(cloned, has_com, context_slots)
    }

    fn copy(&self) -> PyResult<Self> {
        self.clone()
    }

    fn __copy__(&self) -> PyResult<Self> {
        self.clone()
    }

    fn release(&self, py: Python<'_>) -> PyResult<()> {
        drain_foreign_com_drops(Some(py));
        self.inner.release_detached(py)
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            let state = borrowed.inner.lock_state()?;
            if state.value.is_none() {
                return Err(released_dispatch_params_err());
            }
            borrowed
                .inner
                .verify_owner("DynComDispatchParams.__enter__()")?;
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
        exit_with_release(py, exc_value, self.inner.release_detached(py))
    }

    fn __repr__(&self) -> String {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match state.value.as_ref() {
            Some(p) => format!(
                "DynComDispatchParams(argument_count={}, named_dispids={:?})",
                p.argument_count(),
                p.named_dispids()
            ),
            None => "DynComDispatchParams(<released>)".to_string(),
        }
    }
}

// ======================================================================
// 4. DynComExcepInfo
// ======================================================================

#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComExcepInfo {
    state: Mutex<Option<dynwinrt::com::ExcepInfoValue>>,
}

fn released_excep_info_err() -> PyErr {
    PyRuntimeError::new_err("This DynComExcepInfo has been released and can no longer be used.")
}

impl DynComExcepInfo {
    pub(crate) fn from_core(value: dynwinrt::com::ExcepInfoValue) -> Self {
        Self {
            state: Mutex::new(Some(value)),
        }
    }

    fn lock_live(&self) -> PyResult<MutexGuard<'_, Option<dynwinrt::com::ExcepInfoValue>>> {
        let guard = self
            .state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComExcepInfo state is poisoned"))?;
        if guard.is_none() {
            return Err(released_excep_info_err());
        }
        Ok(guard)
    }
}

#[pymethods]
impl DynComExcepInfo {
    #[getter]
    fn code(&self) -> PyResult<u16> {
        Ok(self.lock_live()?.as_ref().unwrap().code())
    }

    #[getter]
    fn source(&self) -> PyResult<Option<String>> {
        Ok(self
            .lock_live()?
            .as_ref()
            .unwrap()
            .source()
            .map(str::to_owned))
    }

    #[getter]
    fn description(&self) -> PyResult<Option<String>> {
        Ok(self
            .lock_live()?
            .as_ref()
            .unwrap()
            .description()
            .map(str::to_owned))
    }

    #[getter]
    fn help_file(&self) -> PyResult<Option<String>> {
        Ok(self
            .lock_live()?
            .as_ref()
            .unwrap()
            .help_file()
            .map(str::to_owned))
    }

    #[getter]
    fn help_context(&self) -> PyResult<u32> {
        Ok(self.lock_live()?.as_ref().unwrap().help_context())
    }

    #[getter]
    fn scode(&self) -> PyResult<i32> {
        Ok(self.lock_live()?.as_ref().unwrap().scode())
    }

    #[getter]
    fn is_released(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_none()
    }

    fn clone(&self) -> PyResult<Self> {
        Ok(Self::from_core(self.lock_live()?.as_ref().unwrap().clone()))
    }

    fn copy(&self) -> PyResult<Self> {
        self.clone()
    }

    fn __copy__(&self) -> PyResult<Self> {
        self.clone()
    }

    fn release(&self) -> PyResult<()> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComExcepInfo state is poisoned"))?;
        drop(guard.take());
        Ok(())
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            drop(borrowed.lock_live()?);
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
        exit_with_release(py, exc_value, self.release())
    }

    fn __repr__(&self) -> String {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.as_ref() {
            Some(v) => format!(
                "DynComExcepInfo(code={:#x}, scode={:#x}, source={:?}, description={:?})",
                v.code(),
                v.scode(),
                v.source(),
                v.description()
            ),
            None => "DynComExcepInfo(<released>)".to_string(),
        }
    }
}

// ======================================================================
// 5. DynComDispatchInvokeResult
// ======================================================================

struct DispatchInvokeResultState {
    released: bool,
    releasing: bool,
    tracked: bool,
    result: Option<dynwinrt::com::VariantValue>,
    context_slots: Vec<OwnedContextSlot>,
    excep_info: Option<dynwinrt::com::ExcepInfoValue>,
}

pub(crate) struct DispatchInvokeResultInner {
    hresult: i32,
    arg_err: Option<u32>,
    finalization_error: Option<String>,
    owner: Option<ComOwner>,
    foreign_drops: Option<Arc<ForeignComDropQueue>>,
    state: Mutex<DispatchInvokeResultState>,
}

unsafe impl Send for DispatchInvokeResultInner {}
unsafe impl Sync for DispatchInvokeResultInner {}

impl Drop for DispatchInvokeResultInner {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let was_tracked = std::mem::replace(&mut state.tracked, false);
        let Some(result) = state.result.take() else {
            if was_tracked {
                decrement_tracked_handle(&self.foreign_drops);
            }
            return;
        };
        let context_slots = std::mem::take(&mut state.context_slots);
        if let Some(owner) = self.owner {
            if owner == ComOwner::current() {
                drop_detached_if_attached(NativeSend((result, context_slots)));
                if was_tracked {
                    decrement_tracked_handle(&self.foreign_drops);
                }
                return;
            }
            if thread::current().id() != owner.thread {
                enqueue_foreign_payload(
                    &self.foreign_drops,
                    owner,
                    ForeignDropPayload::Variant {
                        value: NativeSend(result),
                        context_slots,
                    },
                    was_tracked,
                );
                return;
            }
            std::mem::forget((result, context_slots));
            log_unsafe_native_owner_drop();
            if was_tracked {
                decrement_tracked_handle(&self.foreign_drops);
            }
            return;
        }
        drop_detached_if_attached(NativeSend((result, context_slots)));
        if was_tracked {
            decrement_tracked_handle(&self.foreign_drops);
        }
    }
}

fn released_dispatch_result_err() -> PyErr {
    PyRuntimeError::new_err(
        "This DynComDispatchInvokeResult has been released and can no longer be used.",
    )
}

impl DispatchInvokeResultInner {
    fn verify_owner(&self, op: &str) -> PyResult<()> {
        if let Some(owner) = self.owner {
            owner.verify_current(op)?;
        }
        Ok(())
    }

    fn lock_state(&self) -> PyResult<MutexGuard<'_, DispatchInvokeResultState>> {
        self.state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComDispatchInvokeResult state is poisoned"))
    }

    pub(crate) fn release_detached(&self, py: Python<'_>) -> PyResult<()> {
        let (result, was_tracked) = {
            let mut state = self.lock_state()?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComDispatchInvokeResult.release() is already in progress on another thread",
                ));
            }
            if state.released {
                return Ok(());
            }
            self.verify_owner("DynComDispatchInvokeResult.release()")?;
            state.releasing = true;
            state.released = true;
            let result = state
                .result
                .take()
                .map(|var| (var, std::mem::take(&mut state.context_slots)));
            let _ = state.excep_info.take();
            let was_tracked = std::mem::replace(&mut state.tracked, false);
            (result, was_tracked)
        };
        let _reset = ReleasingReset {
            mutex: &self.state,
            clear: |s| s.releasing = false,
        };
        if let Some(var) = result {
            detach_native(py, NativeSend(var), drop);
        }
        drop(_reset);
        if was_tracked {
            decrement_tracked_handle(&self.foreign_drops);
        }
        Ok(())
    }
}

#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComDispatchInvokeResult {
    inner: Arc<DispatchInvokeResultInner>,
}

impl DynComDispatchInvokeResult {
    pub(crate) fn from_core(
        hresult: HRESULT,
        result: Option<dynwinrt::com::VariantValue>,
        context_slots: Vec<OwnedContextSlot>,
        excep_info: Option<dynwinrt::com::ExcepInfoValue>,
        arg_err: Option<u32>,
        finalization_error: Option<String>,
    ) -> PyResult<Self> {
        let needs_owner = !context_slots.is_empty();
        let (owner, foreign_drops) = if needs_owner {
            match ComOwner::require_initialized() {
                Ok(owner) => (Some(owner), current_thread_foreign_drops()),
                Err(err) => {
                    drop_detached_if_attached(NativeSend((result, context_slots)));
                    return Err(err);
                }
            }
        } else {
            (None, None)
        };
        let inner = Arc::new(DispatchInvokeResultInner {
            hresult: hresult.0,
            arg_err,
            finalization_error,
            owner,
            foreign_drops,
            state: Mutex::new(DispatchInvokeResultState {
                released: false,
                releasing: false,
                tracked: false,
                result,
                context_slots,
                excep_info,
            }),
        });
        if needs_owner
            && track_automation_owner(
                TrackedAutomationOwner::DispatchInvokeResult(Arc::downgrade(&inner)),
                &inner.foreign_drops,
            )
        {
            inner
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .tracked = true;
        }
        Ok(Self { inner })
    }
}

#[pymethods]
impl DynComDispatchInvokeResult {
    #[getter]
    fn hresult(&self) -> i32 {
        self.inner.hresult
    }

    #[getter]
    fn arg_err(&self) -> Option<u32> {
        self.inner.arg_err
    }

    #[getter]
    fn finalization_error(&self) -> Option<String> {
        self.inner.finalization_error.clone()
    }

    #[getter]
    fn is_released(&self) -> bool {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.released && !state.releasing
    }

    fn take_result(&self, _py: Python<'_>) -> PyResult<Option<DynComVariant>> {
        let (taken, context_slots, was_tracked) = {
            let mut state = self.inner.lock_state()?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComDispatchInvokeResult is currently being released",
                ));
            }
            if state.released {
                return Err(released_dispatch_result_err());
            }
            self.inner
                .verify_owner("DynComDispatchInvokeResult.take_result()")?;
            let taken = state.result.take();
            let context_slots = std::mem::take(&mut state.context_slots);
            let was_tracked = if taken.is_some() {
                std::mem::replace(&mut state.tracked, false)
            } else {
                false
            };
            (taken, context_slots, was_tracked)
        };
        let Some(var) = taken else {
            return Ok(None);
        };
        let has_com = self.inner.owner.is_some();
        // Register the promoted DynComVariant BEFORE decrementing the old
        // tracking count so tracked_live_handles never transiently dips to 0.
        let promoted = match DynComVariant::from_core_with_slots(var, has_com, context_slots) {
            Ok(v) => v,
            Err(err) => {
                if was_tracked {
                    decrement_tracked_handle(&self.inner.foreign_drops);
                }
                return Err(err);
            }
        };
        if was_tracked {
            decrement_tracked_handle(&self.inner.foreign_drops);
        }
        Ok(Some(promoted))
    }

    fn take_excep_info(&self) -> PyResult<Option<DynComExcepInfo>> {
        let mut state = self.inner.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComDispatchInvokeResult is currently being released",
            ));
        }
        if state.released {
            return Err(released_dispatch_result_err());
        }
        Ok(state.excep_info.take().map(DynComExcepInfo::from_core))
    }

    fn raise_for_hresult(&self) -> PyResult<()> {
        let excep_snapshot = {
            let state = self.inner.lock_state()?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComDispatchInvokeResult is currently being released",
                ));
            }
            if state.released {
                return Err(released_dispatch_result_err());
            }
            state.excep_info.clone()
        };
        let hr = HRESULT(self.inner.hresult);
        if hr.is_ok() {
            return Ok(());
        }
        let base = windows::core::Error::from_hresult(hr).message();
        let mut details = Vec::new();
        if let Some(excep) = excep_snapshot {
            let mut excep_parts = Vec::new();
            if let Some(src) = excep.source()
                && !src.is_empty()
            {
                excep_parts.push(format!("source={src:?}"));
            }
            if let Some(desc) = excep.description()
                && !desc.is_empty()
            {
                excep_parts.push(format!("description={desc:?}"));
            }
            if excep.code() != 0 {
                excep_parts.push(format!("code={:#x}", excep.code()));
            }
            if excep.scode() != 0 {
                excep_parts.push(format!("scode={:#010x}", excep.scode() as u32));
            }
            if !excep_parts.is_empty() {
                details.push(format!("EXCEPINFO({})", excep_parts.join(", ")));
            }
        }
        if let Some(arg_err) = self.inner.arg_err {
            details.push(format!("arg_err={arg_err}"));
        }
        if let Some(fin) = self.inner.finalization_error.as_deref() {
            details.push(format!("finalization_error={fin:?}"));
        }
        let message = if details.is_empty() {
            base
        } else if base.is_empty() {
            details.join("; ")
        } else {
            format!("{base} ({})", details.join("; "))
        };
        Err(crate::errors::os_error(
            dynwinrt::error_catalog::ErrorSurface::Com,
            message,
            hr.0,
        ))
    }

    fn release(&self, py: Python<'_>) -> PyResult<()> {
        drain_foreign_com_drops(Some(py));
        self.inner.release_detached(py)
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            let state = borrowed.inner.lock_state()?;
            if state.released {
                return Err(released_dispatch_result_err());
            }
            borrowed
                .inner
                .verify_owner("DynComDispatchInvokeResult.__enter__()")?;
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
        exit_with_release(py, exc_value, self.inner.release_detached(py))
    }

    fn __repr__(&self) -> String {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.released {
            return "DynComDispatchInvokeResult(<released>)".to_string();
        }
        format!(
            "DynComDispatchInvokeResult(hresult={:#010x}, has_result={}, has_excep_info={}, arg_err={:?})",
            self.inner.hresult as u32,
            state.result.is_some(),
            state.excep_info.is_some(),
            self.inner.arg_err
        )
    }
}

// ======================================================================
// 6. DynComPropVariant
// ======================================================================

struct PropVariantState {
    live: Option<LiveGuard>,
    value: Option<dynwinrt::com::PropVariantValue>,
    releasing: bool,
}

pub(crate) struct PropVariantHolderInner {
    state: Mutex<PropVariantState>,
    lease: AtomicIsize,
}

impl Drop for PropVariantHolderInner {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(value) = state.value.take() {
            // Run PropVariantClear detached from the Python GIL.
            drop_detached_if_attached(NativeSend(value));
        }
    }
}

pub(crate) struct PropVariantLease {
    inner: Arc<PropVariantHolderInner>,
}

impl Drop for PropVariantLease {
    fn drop(&mut self) {
        self.inner.lease.fetch_sub(1, Ordering::AcqRel);
    }
}

fn released_propvariant_err() -> PyErr {
    PyRuntimeError::new_err("This DynComPropVariant has been released and can no longer be used.")
}

impl PropVariantHolderInner {
    fn lock_state(&self) -> PyResult<MutexGuard<'_, PropVariantState>> {
        self.state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComPropVariant state is poisoned"))
    }

    pub(crate) fn acquire_shared(
        self: &Arc<Self>,
    ) -> PyResult<(dynwinrt::com::PropVariantValue, PropVariantLease)> {
        let state = self.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComPropVariant is currently being released",
            ));
        }
        let value = state.value.as_ref().ok_or_else(released_propvariant_err)?;
        acquire_shared_atomic_lease(&self.lease, "DynComPropVariant")?;
        Ok((
            value.clone(),
            PropVariantLease {
                inner: Arc::clone(self),
            },
        ))
    }

    pub(crate) fn release_detached(&self, py: Python<'_>) -> PyResult<()> {
        let value = {
            let mut state = self.lock_state()?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComPropVariant.release() is already in progress on another thread",
                ));
            }
            if state.value.is_none() {
                return Ok(());
            }
            if self.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot release DynComPropVariant while a native COM invocation is in flight",
                ));
            }
            state.live = None;
            state.releasing = true;
            state.value.take().expect("checked above")
        };
        let _reset = ReleasingReset {
            mutex: &self.state,
            clear: |s| s.releasing = false,
        };
        // Run PropVariantClear detached from the Python GIL.
        detach_native(py, NativeSend(value), drop);
        Ok(())
    }
}

#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComPropVariant {
    pub(crate) inner: Arc<PropVariantHolderInner>,
}

impl DynComPropVariant {
    pub(crate) fn from_core(value: dynwinrt::com::PropVariantValue) -> Self {
        Self {
            inner: Arc::new(PropVariantHolderInner {
                state: Mutex::new(PropVariantState {
                    live: Some(LiveGuard::new(&diagnostics::COM_VARIANTS)),
                    value: Some(value),
                    releasing: false,
                }),
                lease: AtomicIsize::new(0),
            }),
        }
    }

    fn read_data(&self) -> PyResult<dynwinrt::com::PropVariantData> {
        let (val, _lease) = self.inner.acquire_shared()?;
        val.data().map_err(map_com_error)
    }
}

fn prop_vector_storage<T>(seq: &Bound<'_, PySequence>) -> PyResult<(usize, Vec<T>)> {
    let len = seq.len()?;
    u32::try_from(len)
        .map_err(|_| PyOverflowError::new_err("PROPVARIANT vector length exceeds u32"))?;
    let mut out = Vec::new();
    out.try_reserve_exact(len).map_err(|_| {
        pyo3::exceptions::PyMemoryError::new_err("Cannot allocate PROPVARIANT vector")
    })?;
    Ok((len, out))
}

macro_rules! prop_vector {
    ($value:expr, $kind:ident) => {
        match $value.read_data()? {
            dynwinrt::com::PropVariantData::Vector(dynwinrt::com::PropVariantVector::$kind(v)) => {
                Ok(v)
            }
            _ => Err(PyTypeError::new_err(concat!(
                "DynComPropVariant does not contain a ",
                stringify!($kind),
                " vector"
            ))),
        }
    };
}

#[pymethods]
impl DynComPropVariant {
    #[staticmethod]
    fn empty() -> Self {
        Self::from_core(dynwinrt::com::PropVariantValue::empty())
    }

    #[staticmethod]
    fn null() -> Self {
        Self::from_core(dynwinrt::com::PropVariantValue::null())
    }

    #[staticmethod]
    fn from_i8(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::from_core(dynwinrt::com::PropVariantValue::from_i8(
            parse_i8(value, "value")?,
        )))
    }

    #[staticmethod]
    fn from_u8(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::from_core(dynwinrt::com::PropVariantValue::from_u8(
            parse_u8(value, "value")?,
        )))
    }

    #[staticmethod]
    fn from_i16(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::from_core(dynwinrt::com::PropVariantValue::from_i16(
            parse_i16(value, "value")?,
        )))
    }

    #[staticmethod]
    fn from_u16(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::from_core(dynwinrt::com::PropVariantValue::from_u16(
            parse_u16(value, "value")?,
        )))
    }

    #[staticmethod]
    fn from_i32(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::from_core(dynwinrt::com::PropVariantValue::from_i32(
            parse_i32(value, "value")?,
        )))
    }

    #[staticmethod]
    fn from_u32(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::from_core(dynwinrt::com::PropVariantValue::from_u32(
            parse_u32(value, "value")?,
        )))
    }

    #[staticmethod]
    fn from_int(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::from_core(dynwinrt::com::PropVariantValue::from_int(
            parse_i32(value, "value")?,
        )))
    }

    #[staticmethod]
    fn from_uint(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::from_core(dynwinrt::com::PropVariantValue::from_uint(
            parse_u32(value, "value")?,
        )))
    }

    #[staticmethod]
    fn from_i64(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::from_core(dynwinrt::com::PropVariantValue::from_i64(
            parse_i64(value, "value")?,
        )))
    }

    #[staticmethod]
    fn from_u64(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::from_core(dynwinrt::com::PropVariantValue::from_u64(
            parse_u64(value, "value")?,
        )))
    }

    #[staticmethod]
    fn from_f32(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::from_core(dynwinrt::com::PropVariantValue::from_f32(
            parse_f32_strict(value, "value")?,
        )))
    }

    #[staticmethod]
    fn from_f64(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::from_core(dynwinrt::com::PropVariantValue::from_f64(
            parse_f64_strict(value, "value")?,
        )))
    }

    #[staticmethod]
    fn from_bool(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::from_core(dynwinrt::com::PropVariantValue::from_bool(
            parse_bool_strict(value, "value")?,
        )))
    }

    #[staticmethod]
    fn from_str(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let text = require_str(value, "DynComPropVariant.from_str()")?;
        dynwinrt::com::PropVariantValue::from_string(&text)
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_guid(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let guid = parse_guid(value, "guid")?;
        dynwinrt::com::PropVariantValue::from_guid(guid)
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_filetime(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::from_core(
            dynwinrt::com::PropVariantValue::from_filetime(parse_u64(value, "filetime")?),
        ))
    }

    #[staticmethod]
    fn from_blob(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let bytes = snapshot_bytes_like(value, "DynComPropVariant.from_blob()")?;
        dynwinrt::com::PropVariantValue::from_blob(&bytes)
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_i8_vector(values: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq = require_non_string_sequence(values, "DynComPropVariant.from_i8_vector()", false)?;
        let (len, mut out) = prop_vector_storage(&seq)?;
        for index in 0..len {
            out.push(parse_i8(&seq.get_item(index)?, "element")?);
        }
        dynwinrt::com::PropVariantValue::from_vector(dynwinrt::com::PropVariantVector::I8(out))
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_u8_vector(values: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq = require_non_string_sequence(values, "DynComPropVariant.from_u8_vector()", true)?;
        let (len, mut out) = prop_vector_storage(&seq)?;
        for index in 0..len {
            out.push(parse_u8(&seq.get_item(index)?, "element")?);
        }
        dynwinrt::com::PropVariantValue::from_vector(dynwinrt::com::PropVariantVector::U8(out))
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_i16_vector(values: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq =
            require_non_string_sequence(values, "DynComPropVariant.from_i16_vector()", false)?;
        let (len, mut out) = prop_vector_storage(&seq)?;
        for index in 0..len {
            out.push(parse_i16(&seq.get_item(index)?, "element")?);
        }
        dynwinrt::com::PropVariantValue::from_vector(dynwinrt::com::PropVariantVector::I16(out))
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_u16_vector(values: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq =
            require_non_string_sequence(values, "DynComPropVariant.from_u16_vector()", false)?;
        let (len, mut out) = prop_vector_storage(&seq)?;
        for index in 0..len {
            out.push(parse_u16(&seq.get_item(index)?, "element")?);
        }
        dynwinrt::com::PropVariantValue::from_vector(dynwinrt::com::PropVariantVector::U16(out))
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_i32_vector(values: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq =
            require_non_string_sequence(values, "DynComPropVariant.from_i32_vector()", false)?;
        let (len, mut out) = prop_vector_storage(&seq)?;
        for index in 0..len {
            out.push(parse_i32(&seq.get_item(index)?, "element")?);
        }
        dynwinrt::com::PropVariantValue::from_vector(dynwinrt::com::PropVariantVector::I32(out))
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_u32_vector(values: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq =
            require_non_string_sequence(values, "DynComPropVariant.from_u32_vector()", false)?;
        let (len, mut out) = prop_vector_storage(&seq)?;
        for index in 0..len {
            out.push(parse_u32(&seq.get_item(index)?, "element")?);
        }
        dynwinrt::com::PropVariantValue::from_vector(dynwinrt::com::PropVariantVector::U32(out))
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_i64_vector(values: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq =
            require_non_string_sequence(values, "DynComPropVariant.from_i64_vector()", false)?;
        let (len, mut out) = prop_vector_storage(&seq)?;
        for index in 0..len {
            out.push(parse_i64(&seq.get_item(index)?, "element")?);
        }
        dynwinrt::com::PropVariantValue::from_vector(dynwinrt::com::PropVariantVector::I64(out))
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_u64_vector(values: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq =
            require_non_string_sequence(values, "DynComPropVariant.from_u64_vector()", false)?;
        let (len, mut out) = prop_vector_storage(&seq)?;
        for index in 0..len {
            out.push(parse_u64(&seq.get_item(index)?, "element")?);
        }
        dynwinrt::com::PropVariantValue::from_vector(dynwinrt::com::PropVariantVector::U64(out))
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_f32_vector(values: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq =
            require_non_string_sequence(values, "DynComPropVariant.from_f32_vector()", false)?;
        let (len, mut out) = prop_vector_storage(&seq)?;
        for index in 0..len {
            out.push(parse_f32_strict(&seq.get_item(index)?, "element")?);
        }
        dynwinrt::com::PropVariantValue::from_vector(dynwinrt::com::PropVariantVector::F32(out))
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_f64_vector(values: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq =
            require_non_string_sequence(values, "DynComPropVariant.from_f64_vector()", false)?;
        let (len, mut out) = prop_vector_storage(&seq)?;
        for index in 0..len {
            out.push(parse_f64_strict(&seq.get_item(index)?, "element")?);
        }
        dynwinrt::com::PropVariantValue::from_vector(dynwinrt::com::PropVariantVector::F64(out))
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_bool_vector(values: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq =
            require_non_string_sequence(values, "DynComPropVariant.from_bool_vector()", false)?;
        let (len, mut out) = prop_vector_storage(&seq)?;
        for index in 0..len {
            out.push(parse_bool_strict(&seq.get_item(index)?, "element")?);
        }
        dynwinrt::com::PropVariantValue::from_vector(dynwinrt::com::PropVariantVector::Bool(out))
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_str_vector(values: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq =
            require_non_string_sequence(values, "DynComPropVariant.from_str_vector()", false)?;
        let (len, mut out) = prop_vector_storage(&seq)?;
        for index in 0..len {
            out.push(require_str(
                &seq.get_item(index)?,
                "DynComPropVariant.from_str_vector() element",
            )?);
        }
        dynwinrt::com::PropVariantValue::from_vector(dynwinrt::com::PropVariantVector::String(out))
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_guid_vector(values: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq =
            require_non_string_sequence(values, "DynComPropVariant.from_guid_vector()", false)?;
        let (len, mut out) = prop_vector_storage(&seq)?;
        for index in 0..len {
            out.push(parse_guid(&seq.get_item(index)?, "guid")?);
        }
        dynwinrt::com::PropVariantValue::from_vector(dynwinrt::com::PropVariantVector::Guid(out))
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_filetime_vector(values: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq =
            require_non_string_sequence(values, "DynComPropVariant.from_filetime_vector()", false)?;
        let (len, mut out) = prop_vector_storage(&seq)?;
        for index in 0..len {
            out.push(parse_u64(&seq.get_item(index)?, "filetime")?);
        }
        dynwinrt::com::PropVariantValue::from_vector(dynwinrt::com::PropVariantVector::FileTime(
            out,
        ))
        .map(Self::from_core)
        .map_err(map_com_error)
    }

    #[getter]
    fn vartype(&self) -> PyResult<u16> {
        let state = self.inner.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComPropVariant is currently being released",
            ));
        }
        let value = state.value.as_ref().ok_or_else(released_propvariant_err)?;
        Ok(value.vartype())
    }

    #[getter]
    fn kind(&self) -> PyResult<&'static str> {
        let state = self.inner.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComPropVariant is currently being released",
            ));
        }
        let value = state.value.as_ref().ok_or_else(released_propvariant_err)?;
        let typ = value.propvariant_type().map_err(map_com_error)?;
        Ok(propvariant_kind_name(typ))
    }

    #[getter]
    fn is_released(&self) -> bool {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.value.is_none() && !state.releasing
    }

    fn to_int(&self) -> PyResult<i128> {
        match self.read_data()? {
            dynwinrt::com::PropVariantData::I8(v) => Ok(i128::from(v)),
            dynwinrt::com::PropVariantData::U8(v) => Ok(i128::from(v)),
            dynwinrt::com::PropVariantData::I16(v) => Ok(i128::from(v)),
            dynwinrt::com::PropVariantData::U16(v) => Ok(i128::from(v)),
            dynwinrt::com::PropVariantData::I32(v) | dynwinrt::com::PropVariantData::Int(v) => {
                Ok(i128::from(v))
            }
            dynwinrt::com::PropVariantData::U32(v) | dynwinrt::com::PropVariantData::UInt(v) => {
                Ok(i128::from(v))
            }
            dynwinrt::com::PropVariantData::I64(v) => Ok(i128::from(v)),
            dynwinrt::com::PropVariantData::U64(v)
            | dynwinrt::com::PropVariantData::FileTime(v) => Ok(i128::from(v)),
            _ => Err(PyTypeError::new_err(
                "DynComPropVariant does not contain an integer or FILETIME scalar",
            )),
        }
    }

    fn to_float(&self) -> PyResult<f64> {
        match self.read_data()? {
            dynwinrt::com::PropVariantData::F32(v) => Ok(f64::from(v)),
            dynwinrt::com::PropVariantData::F64(v) => Ok(v),
            _ => Err(PyTypeError::new_err(
                "DynComPropVariant does not contain a floating-point scalar",
            )),
        }
    }

    fn to_bool(&self) -> PyResult<bool> {
        match self.read_data()? {
            dynwinrt::com::PropVariantData::Bool(v) => Ok(v),
            _ => Err(PyTypeError::new_err(
                "DynComPropVariant does not contain VT_BOOL",
            )),
        }
    }

    fn to_str(&self) -> PyResult<String> {
        match self.read_data()? {
            dynwinrt::com::PropVariantData::String(v) => Ok(v),
            _ => Err(PyTypeError::new_err(
                "DynComPropVariant does not contain VT_LPWSTR",
            )),
        }
    }

    fn to_guid(&self) -> PyResult<WinGUID> {
        match self.read_data()? {
            dynwinrt::com::PropVariantData::Guid(v) => Ok(WinGUID(v)),
            _ => Err(PyTypeError::new_err(
                "DynComPropVariant does not contain VT_CLSID",
            )),
        }
    }

    fn to_filetime(&self) -> PyResult<u64> {
        match self.read_data()? {
            dynwinrt::com::PropVariantData::FileTime(v) => Ok(v),
            _ => Err(PyTypeError::new_err(
                "DynComPropVariant does not contain VT_FILETIME",
            )),
        }
    }

    fn to_blob<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        match self.read_data()? {
            dynwinrt::com::PropVariantData::Blob(v) => Ok(PyBytes::new(py, &v)),
            _ => Err(PyTypeError::new_err(
                "DynComPropVariant does not contain VT_BLOB",
            )),
        }
    }

    fn to_i8_vector(&self) -> PyResult<Vec<i8>> {
        prop_vector!(self, I8)
    }

    fn to_u8_vector<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        PyList::new(py, prop_vector!(self, U8)?)
    }

    fn to_i16_vector(&self) -> PyResult<Vec<i16>> {
        prop_vector!(self, I16)
    }

    fn to_u16_vector(&self) -> PyResult<Vec<u16>> {
        prop_vector!(self, U16)
    }

    fn to_i32_vector(&self) -> PyResult<Vec<i32>> {
        prop_vector!(self, I32)
    }

    fn to_u32_vector(&self) -> PyResult<Vec<u32>> {
        prop_vector!(self, U32)
    }

    fn to_i64_vector(&self) -> PyResult<Vec<i64>> {
        prop_vector!(self, I64)
    }

    fn to_u64_vector(&self) -> PyResult<Vec<u64>> {
        prop_vector!(self, U64)
    }

    fn to_f32_vector(&self) -> PyResult<Vec<f32>> {
        prop_vector!(self, F32)
    }

    fn to_f64_vector(&self) -> PyResult<Vec<f64>> {
        prop_vector!(self, F64)
    }

    fn to_bool_vector(&self) -> PyResult<Vec<bool>> {
        self.to_bools()
    }

    fn to_str_vector(&self) -> PyResult<Vec<String>> {
        self.to_strings()
    }

    fn to_guid_vector(&self) -> PyResult<Vec<WinGUID>> {
        self.to_guids()
    }

    fn to_filetime_vector(&self) -> PyResult<Vec<u64>> {
        self.to_filetimes()
    }

    fn to_ints(&self) -> PyResult<Vec<i128>> {
        use dynwinrt::com::{PropVariantData, PropVariantVector};
        match self.read_data()? {
            PropVariantData::Vector(PropVariantVector::I8(v)) => {
                Ok(v.into_iter().map(i128::from).collect())
            }
            PropVariantData::Vector(PropVariantVector::U8(v)) => {
                Ok(v.into_iter().map(i128::from).collect())
            }
            PropVariantData::Vector(PropVariantVector::I16(v)) => {
                Ok(v.into_iter().map(i128::from).collect())
            }
            PropVariantData::Vector(PropVariantVector::U16(v)) => {
                Ok(v.into_iter().map(i128::from).collect())
            }
            PropVariantData::Vector(PropVariantVector::I32(v)) => {
                Ok(v.into_iter().map(i128::from).collect())
            }
            PropVariantData::Vector(PropVariantVector::U32(v)) => {
                Ok(v.into_iter().map(i128::from).collect())
            }
            PropVariantData::Vector(PropVariantVector::I64(v)) => {
                Ok(v.into_iter().map(i128::from).collect())
            }
            PropVariantData::Vector(PropVariantVector::U64(v))
            | PropVariantData::Vector(PropVariantVector::FileTime(v)) => {
                Ok(v.into_iter().map(i128::from).collect())
            }
            _ => Err(PyTypeError::new_err(
                "DynComPropVariant does not contain an integer or FILETIME vector",
            )),
        }
    }

    fn to_floats(&self) -> PyResult<Vec<f64>> {
        use dynwinrt::com::{PropVariantData, PropVariantVector};
        match self.read_data()? {
            PropVariantData::Vector(PropVariantVector::F32(v)) => {
                Ok(v.into_iter().map(f64::from).collect())
            }
            PropVariantData::Vector(PropVariantVector::F64(v)) => Ok(v),
            _ => Err(PyTypeError::new_err(
                "DynComPropVariant does not contain a floating-point vector",
            )),
        }
    }

    fn to_bools(&self) -> PyResult<Vec<bool>> {
        use dynwinrt::com::{PropVariantData, PropVariantVector};
        match self.read_data()? {
            PropVariantData::Vector(PropVariantVector::Bool(v)) => Ok(v),
            _ => Err(PyTypeError::new_err(
                "DynComPropVariant does not contain a VT_BOOL vector",
            )),
        }
    }

    fn to_strings(&self) -> PyResult<Vec<String>> {
        use dynwinrt::com::{PropVariantData, PropVariantVector};
        match self.read_data()? {
            PropVariantData::Vector(PropVariantVector::String(v)) => Ok(v),
            _ => Err(PyTypeError::new_err(
                "DynComPropVariant does not contain a VT_LPWSTR vector",
            )),
        }
    }

    fn to_guids(&self) -> PyResult<Vec<WinGUID>> {
        use dynwinrt::com::{PropVariantData, PropVariantVector};
        match self.read_data()? {
            PropVariantData::Vector(PropVariantVector::Guid(v)) => {
                Ok(v.into_iter().map(WinGUID).collect())
            }
            _ => Err(PyTypeError::new_err(
                "DynComPropVariant does not contain a VT_CLSID vector",
            )),
        }
    }

    fn to_filetimes(&self) -> PyResult<Vec<u64>> {
        use dynwinrt::com::{PropVariantData, PropVariantVector};
        match self.read_data()? {
            PropVariantData::Vector(PropVariantVector::FileTime(v)) => Ok(v),
            _ => Err(PyTypeError::new_err(
                "DynComPropVariant does not contain a VT_FILETIME vector",
            )),
        }
    }

    fn to_python(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        use dynwinrt::com::{PropVariantData, PropVariantVector};
        match self.read_data()? {
            PropVariantData::Empty | PropVariantData::Null => Ok(py.None()),
            PropVariantData::I8(v) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            PropVariantData::U8(v) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            PropVariantData::I16(v) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            PropVariantData::U16(v) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            PropVariantData::I32(v) | PropVariantData::Int(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            PropVariantData::U32(v) | PropVariantData::UInt(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            PropVariantData::I64(v) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            PropVariantData::U64(v) | PropVariantData::FileTime(v) => {
                Ok(v.into_pyobject(py)?.into_any().unbind())
            }
            PropVariantData::F32(v) => Ok(f64::from(v).into_pyobject(py)?.into_any().unbind()),
            PropVariantData::F64(v) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            PropVariantData::Bool(v) => Ok(v.into_pyobject(py)?.to_owned().into_any().unbind()),
            PropVariantData::String(v) => Ok(v.into_pyobject(py)?.into_any().unbind()),
            PropVariantData::Guid(v) => Ok(Py::new(py, WinGUID(v))?.into_any()),
            PropVariantData::Blob(v) => Ok(PyBytes::new(py, &v).into_any().unbind()),
            PropVariantData::Vector(vec) => match vec {
                PropVariantVector::I8(v) => Ok(PyList::new(py, v)?.into_any().unbind()),
                PropVariantVector::U8(v) => Ok(PyList::new(py, v)?.into_any().unbind()),
                PropVariantVector::I16(v) => Ok(PyList::new(py, v)?.into_any().unbind()),
                PropVariantVector::U16(v) => Ok(PyList::new(py, v)?.into_any().unbind()),
                PropVariantVector::I32(v) => Ok(PyList::new(py, v)?.into_any().unbind()),
                PropVariantVector::U32(v) => Ok(PyList::new(py, v)?.into_any().unbind()),
                PropVariantVector::I64(v) => Ok(PyList::new(py, v)?.into_any().unbind()),
                PropVariantVector::U64(v) | PropVariantVector::FileTime(v) => {
                    Ok(PyList::new(py, v)?.into_any().unbind())
                }
                PropVariantVector::F32(v) => Ok(PyList::new(py, v.into_iter().map(f64::from))?
                    .into_any()
                    .unbind()),
                PropVariantVector::F64(v) => Ok(PyList::new(py, v)?.into_any().unbind()),
                PropVariantVector::Bool(v) => Ok(PyList::new(py, v)?.into_any().unbind()),
                PropVariantVector::String(v) => Ok(PyList::new(py, v)?.into_any().unbind()),
                PropVariantVector::Guid(v) => {
                    let guids: Vec<WinGUID> = v.into_iter().map(WinGUID).collect();
                    Ok(PyList::new(py, guids)?.into_any().unbind())
                }
            },
        }
    }

    fn release(&self, py: Python<'_>) -> PyResult<()> {
        self.inner.release_detached(py)
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            let state = borrowed.inner.lock_state()?;
            if state.value.is_none() {
                return Err(released_propvariant_err());
            }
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
        exit_with_release(py, exc_value, self.inner.release_detached(py))
    }

    fn __repr__(&self) -> String {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match state.value.as_ref() {
            Some(v) => {
                let kind = v
                    .propvariant_type()
                    .map(propvariant_kind_name)
                    .unwrap_or("unknown_vt");
                format!(
                    "DynComPropVariant(kind={kind:?}, vartype={:#x})",
                    v.vartype()
                )
            }
            None => "DynComPropVariant(<released>)".to_string(),
        }
    }
}

// ======================================================================
// 7. DynComStatStg
// ======================================================================

#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComStatStg {
    state: Mutex<Option<dynwinrt::com::StatStgValue>>,
}

fn released_stat_stg_err() -> PyErr {
    PyRuntimeError::new_err("This DynComStatStg has been released and can no longer be used.")
}

impl DynComStatStg {
    pub(crate) fn from_core(value: dynwinrt::com::StatStgValue) -> Self {
        Self {
            state: Mutex::new(Some(value)),
        }
    }

    fn lock_live(&self) -> PyResult<MutexGuard<'_, Option<dynwinrt::com::StatStgValue>>> {
        let guard = self
            .state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComStatStg state is poisoned"))?;
        if guard.is_none() {
            return Err(released_stat_stg_err());
        }
        Ok(guard)
    }
}

#[pymethods]
impl DynComStatStg {
    #[getter]
    fn name(&self) -> PyResult<Option<String>> {
        Ok(self
            .lock_live()?
            .as_ref()
            .unwrap()
            .name()
            .map(str::to_owned))
    }

    #[getter]
    fn storage_type(&self) -> PyResult<u32> {
        Ok(self.lock_live()?.as_ref().unwrap().stream_type())
    }

    #[getter]
    fn size(&self) -> PyResult<u64> {
        Ok(self.lock_live()?.as_ref().unwrap().size())
    }

    #[getter]
    fn modified_time(&self) -> PyResult<u64> {
        Ok(self.lock_live()?.as_ref().unwrap().modified_time())
    }

    #[getter]
    fn creation_time(&self) -> PyResult<u64> {
        Ok(self.lock_live()?.as_ref().unwrap().created_time())
    }

    #[getter]
    fn access_time(&self) -> PyResult<u64> {
        Ok(self.lock_live()?.as_ref().unwrap().accessed_time())
    }

    #[getter]
    fn mode(&self) -> PyResult<u32> {
        Ok(self.lock_live()?.as_ref().unwrap().mode())
    }

    #[getter]
    fn locks_supported(&self) -> PyResult<u32> {
        Ok(self.lock_live()?.as_ref().unwrap().locks_supported())
    }

    #[getter]
    fn class_id(&self) -> PyResult<WinGUID> {
        Ok(WinGUID(self.lock_live()?.as_ref().unwrap().clsid()))
    }

    #[getter]
    fn state_bits(&self) -> PyResult<u32> {
        Ok(self.lock_live()?.as_ref().unwrap().state_bits())
    }

    #[getter]
    fn is_released(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_none()
    }

    fn release(&self) -> PyResult<()> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComStatStg state is poisoned"))?;
        drop(guard.take());
        Ok(())
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            drop(borrowed.lock_live()?);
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
        exit_with_release(py, exc_value, self.release())
    }

    fn __repr__(&self) -> String {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.as_ref() {
            Some(v) => format!(
                "DynComStatStg(name={:?}, storage_type={}, size={})",
                v.name(),
                v.stream_type(),
                v.size()
            ),
            None => "DynComStatStg(<released>)".to_string(),
        }
    }
}

// ======================================================================
// 8. DynComFormatEtc
// ======================================================================

struct FormatEtcState {
    value: Option<dynwinrt::com::FormatEtcValue>,
    releasing: bool,
}

pub(crate) struct FormatEtcHolderInner {
    state: Mutex<FormatEtcState>,
    lease: AtomicIsize,
}

pub(crate) struct FormatEtcLease {
    inner: Arc<FormatEtcHolderInner>,
}

impl Drop for FormatEtcLease {
    fn drop(&mut self) {
        self.inner.lease.fetch_sub(1, Ordering::AcqRel);
    }
}

fn released_format_etc_err() -> PyErr {
    PyRuntimeError::new_err("This DynComFormatEtc has been released and can no longer be used.")
}

impl FormatEtcHolderInner {
    fn lock_state(&self) -> PyResult<MutexGuard<'_, FormatEtcState>> {
        self.state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComFormatEtc state is poisoned"))
    }

    pub(crate) fn acquire_shared(
        self: &Arc<Self>,
    ) -> PyResult<(dynwinrt::com::FormatEtcValue, FormatEtcLease)> {
        let state = self.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComFormatEtc is currently being released",
            ));
        }
        let value = state.value.as_ref().ok_or_else(released_format_etc_err)?;
        acquire_shared_atomic_lease(&self.lease, "DynComFormatEtc")?;
        Ok((
            value.clone(),
            FormatEtcLease {
                inner: Arc::clone(self),
            },
        ))
    }

    fn release_inner(&self) -> PyResult<()> {
        let mut state = self.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComFormatEtc.release() is already in progress on another thread",
            ));
        }
        if state.value.is_none() {
            return Ok(());
        }
        if self.lease.load(Ordering::Acquire) != 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot release DynComFormatEtc while a native COM invocation is in flight",
            ));
        }
        state.value = None;
        Ok(())
    }
}

#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComFormatEtc {
    pub(crate) inner: Arc<FormatEtcHolderInner>,
}

impl DynComFormatEtc {
    pub(crate) fn from_core(value: dynwinrt::com::FormatEtcValue) -> Self {
        Self {
            inner: Arc::new(FormatEtcHolderInner {
                state: Mutex::new(FormatEtcState {
                    value: Some(value),
                    releasing: false,
                }),
                lease: AtomicIsize::new(0),
            }),
        }
    }

    fn read_value(&self) -> PyResult<dynwinrt::com::FormatEtcValue> {
        let state = self.inner.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComFormatEtc is currently being released",
            ));
        }
        state.value.clone().ok_or_else(released_format_etc_err)
    }
}

impl DynComFormatEtc {
    fn create(
        factory: fn(u16, u32, i32) -> dynwinrt::Result<dynwinrt::com::FormatEtcValue>,
        clipboard_format: &Bound<'_, PyAny>,
        aspect: Option<&Bound<'_, PyAny>>,
        index: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let clipboard_format = parse_u16(clipboard_format, "clipboard_format")?;
        let aspect = aspect
            .map(|v| parse_u32(v, "aspect"))
            .transpose()?
            .unwrap_or(1);
        let index = index
            .map(|v| parse_i32(v, "index"))
            .transpose()?
            .unwrap_or(-1);
        factory(clipboard_format, aspect, index)
            .map(Self::from_core)
            .map_err(map_com_error)
    }
}

#[pymethods]
impl DynComFormatEtc {
    #[staticmethod]
    #[pyo3(signature = (clipboard_format, aspect=None, index=None))]
    fn hglobal(
        clipboard_format: &Bound<'_, PyAny>,
        aspect: Option<&Bound<'_, PyAny>>,
        index: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        Self::create(
            dynwinrt::com::FormatEtcValue::hglobal,
            clipboard_format,
            aspect,
            index,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (clipboard_format, aspect=None, index=None))]
    fn file(
        clipboard_format: &Bound<'_, PyAny>,
        aspect: Option<&Bound<'_, PyAny>>,
        index: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        Self::create(
            dynwinrt::com::FormatEtcValue::file,
            clipboard_format,
            aspect,
            index,
        )
    }

    #[staticmethod]
    #[pyo3(signature = (clipboard_format, aspect=None, index=None))]
    fn stream(
        clipboard_format: &Bound<'_, PyAny>,
        aspect: Option<&Bound<'_, PyAny>>,
        index: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        Self::create(
            dynwinrt::com::FormatEtcValue::stream,
            clipboard_format,
            aspect,
            index,
        )
    }

    #[getter]
    fn clipboard_format(&self) -> PyResult<u16> {
        Ok(self.read_value()?.clipboard_format())
    }

    #[getter]
    fn aspect(&self) -> PyResult<u32> {
        Ok(self.read_value()?.aspect())
    }

    #[getter]
    fn index(&self) -> PyResult<i32> {
        Ok(self.read_value()?.index())
    }

    #[getter]
    fn tymed(&self) -> PyResult<u32> {
        Ok(self.read_value()?.tymed())
    }

    #[getter]
    fn is_released(&self) -> bool {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.value.is_none() && !state.releasing
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> Py<PyAny> {
        let Ok(other) = other.cast::<DynComFormatEtc>() else {
            return py.NotImplemented();
        };
        let eq = if Arc::ptr_eq(&self.inner, &other.get().inner) {
            true
        } else if let (Ok(a), Ok(b)) = (self.read_value(), other.get().read_value()) {
            a == b
        } else {
            false
        };
        PyBool::new(py, eq).to_owned().into_any().unbind()
    }

    fn release(&self) -> PyResult<()> {
        self.inner.release_inner()
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            let _ = borrowed.read_value()?;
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
        exit_with_release(py, exc_value, self.inner.release_inner())
    }

    fn __repr__(&self) -> String {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match state.value.as_ref() {
            Some(v) => format!(
                "DynComFormatEtc(clipboard_format={}, aspect={}, index={}, tymed={})",
                v.clipboard_format(),
                v.aspect(),
                v.index(),
                v.tymed()
            ),
            None => "DynComFormatEtc(<released>)".to_string(),
        }
    }
}

// ======================================================================
// 9. DynComStgMedium
// ======================================================================

#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComStgMedium {
    // Reuse the ABI holder's apartment registry, invocation leases and foreign-drop queue.
    pub(crate) value: DynComValue,
}

impl DynComStgMedium {
    pub(crate) fn from_core(value: dynwinrt::com::StgMediumValue) -> PyResult<Self> {
        let has_com = !value.is_agile();
        Ok(Self {
            value: DynComValue::from_plain_value(dynwinrt::com::Value::StgMedium(value), has_com)?,
        })
    }

    fn read_value(
        &self,
    ) -> PyResult<(
        dynwinrt::com::StgMediumValue,
        ComInvocationPin,
        Vec<OwnedContextSlot>,
    )> {
        let (arg, pin, slots) = self
            .value
            .pin_argument_with_mode("DynComStgMedium", false)?;
        let PinnedComArg::Shared(holder) = arg else {
            unreachable!()
        };
        let dynwinrt::com::Value::StgMedium(sm) = &holder.0 else {
            unreachable!()
        };
        Ok((sm.clone(), pin, slots))
    }
}

#[pymethods]
impl DynComStgMedium {
    #[staticmethod]
    fn hglobal(data: &Bound<'_, PyAny>) -> PyResult<Self> {
        let bytes = snapshot_bytes_like(data, "DynComStgMedium.hglobal()")?;
        dynwinrt::com::StgMediumValue::hglobal(bytes)
            .map_err(map_com_error)
            .and_then(Self::from_core)
    }

    /// Transfer ownership of a disposable absolute path. ReleaseStgMedium deletes the file.
    #[staticmethod]
    fn from_owned_file(path: &str) -> PyResult<Self> {
        Self::from_core(
            dynwinrt::com::StgMediumValue::from_owned_file(path).map_err(map_com_error)?,
        )
    }

    #[staticmethod]
    fn from_stream(py: Python<'_>, value: &DynComValue) -> PyResult<Self> {
        drain_foreign_com_drops(Some(py));
        let (raw, pin, slot) = value.pin_receiver_with_context("DynComStgMedium.from_stream()")?;
        if slot.subsystem.is_some() {
            detach_native(py, NativeSend((pin, slot)), drop);
            return Err(PyValueError::new_err(
                "Cannot store a subsystem-dependent COM reference in STGMEDIUM",
            ));
        }
        let (sm, slot) = detach_native(py, (NativeSend(raw), pin, slot), |(raw, _pin, slot)| {
            // The receiver pin keeps this borrowed pointer alive through QueryInterface.
            let source = unsafe { IUnknown::from_raw_borrowed(&raw.0) }.ok_or_else(|| {
                DetachedComError::capture_windows_off_gil(windows::core::Error::from_hresult(
                    E_POINTER,
                ))
            })?;
            let sm = slot
                .ensure_tracked_idle_off_gil(source)
                .and_then(|_| dynwinrt::com::StgMediumValue::from_stream(source))
                .map_err(DetachedComError::capture_off_gil)?;
            Ok::<_, DetachedComError>(NativeSend((sm, slot)))
        })
        .map_err(DetachedComError::into_py_err)?
        .0;
        Ok(Self {
            value: DynComValue::new_apartment_bound_with_slots(
                dynwinrt::com::Value::StgMedium(sm),
                ComValueKind::StgMedium,
                vec![slot],
            )?,
        })
    }

    fn to_stream(&self, py: Python<'_>) -> PyResult<DynComValue> {
        let read = self.read_value()?;
        let (stream, slot) =
            detach_native(py, NativeSend(read), |NativeSend((sm, _pin, mut slots))| {
                ensure_slots_idle_off_gil(&slots)
                    .and_then(|_| sm.to_stream())
                    .map(|stream| NativeSend((stream, slots.pop())))
                    .map_err(DetachedComError::capture_off_gil)
            })
            .map_err(DetachedComError::into_py_err)?
            .0;
        match slot {
            Some(slot) => DynComValue::from_com_object_with_slot(stream, slot),
            None => DynComValue::from_com_object(stream),
        }
    }

    #[getter]
    fn file_path(&self) -> PyResult<String> {
        self.read_value()?.0.file_path().map_err(map_com_error)
    }

    #[getter]
    fn tymed(&self) -> PyResult<u32> {
        Ok(self.read_value()?.0.tymed())
    }

    #[getter]
    fn is_released(&self) -> bool {
        self.value.is_released()
    }

    fn to_bytes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let value = self.read_value()?;
        Ok(PyBytes::new(
            py,
            value.0.hglobal_bytes().map_err(map_com_error)?,
        ))
    }

    fn release(&self, py: Python<'_>) -> PyResult<()> {
        self.value.inner.release_detached(py)
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            let _ = borrowed.read_value()?;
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
        exit_with_release(py, exc_value, self.release(py))
    }

    fn __repr__(&self) -> String {
        match self.read_value() {
            Ok((v, ..)) => format!("DynComStgMedium(tymed={})", v.tymed()),
            Err(_) if self.is_released() => "DynComStgMedium(<released>)".to_string(),
            Err(_) => "DynComStgMedium(<unavailable>)".to_string(),
        }
    }
}

// ======================================================================
// 10. DynComAudioFormat
// ======================================================================

struct AudioFormatState {
    value: Option<dynwinrt::com::AudioFormatValue>,
    releasing: bool,
}

pub(crate) struct AudioFormatHolderInner {
    state: Mutex<AudioFormatState>,
    lease: AtomicIsize,
}

pub(crate) struct AudioFormatLease {
    inner: Arc<AudioFormatHolderInner>,
}

impl Drop for AudioFormatLease {
    fn drop(&mut self) {
        self.inner.lease.fetch_sub(1, Ordering::AcqRel);
    }
}

fn released_audio_format_err() -> PyErr {
    PyRuntimeError::new_err("This DynComAudioFormat has been released and can no longer be used.")
}

impl AudioFormatHolderInner {
    fn lock_state(&self) -> PyResult<MutexGuard<'_, AudioFormatState>> {
        self.state
            .lock()
            .map_err(|_| PyRuntimeError::new_err("DynComAudioFormat state is poisoned"))
    }

    pub(crate) fn acquire_shared(
        self: &Arc<Self>,
    ) -> PyResult<(dynwinrt::com::AudioFormatValue, AudioFormatLease)> {
        let state = self.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComAudioFormat is currently being released",
            ));
        }
        let value = state.value.as_ref().ok_or_else(released_audio_format_err)?;
        acquire_shared_atomic_lease(&self.lease, "DynComAudioFormat")?;
        Ok((
            value.clone(),
            AudioFormatLease {
                inner: Arc::clone(self),
            },
        ))
    }

    fn release_inner(&self) -> PyResult<()> {
        let mut state = self.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComAudioFormat.release() is already in progress on another thread",
            ));
        }
        if state.value.is_none() {
            return Ok(());
        }
        if self.lease.load(Ordering::Acquire) != 0 {
            return Err(PyRuntimeError::new_err(
                "Cannot release DynComAudioFormat while a native COM invocation is in flight",
            ));
        }
        drop(state.value.take());
        Ok(())
    }
}

#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComAudioFormat {
    pub(crate) inner: Arc<AudioFormatHolderInner>,
}

impl DynComAudioFormat {
    pub(crate) fn from_core(value: dynwinrt::com::AudioFormatValue) -> Self {
        Self {
            inner: Arc::new(AudioFormatHolderInner {
                state: Mutex::new(AudioFormatState {
                    value: Some(value),
                    releasing: false,
                }),
                lease: AtomicIsize::new(0),
            }),
        }
    }

    fn read_value(&self) -> PyResult<dynwinrt::com::AudioFormatValue> {
        let state = self.inner.lock_state()?;
        if state.releasing {
            return Err(PyRuntimeError::new_err(
                "DynComAudioFormat is currently being released",
            ));
        }
        state.value.clone().ok_or_else(released_audio_format_err)
    }
}

#[pymethods]
impl DynComAudioFormat {
    #[staticmethod]
    fn pcm(
        channels: &Bound<'_, PyAny>,
        samples_per_second: &Bound<'_, PyAny>,
        bits_per_sample: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let channels = parse_u16(channels, "channels")?;
        let samples_per_second = parse_u32(samples_per_second, "samples_per_second")?;
        let bits_per_sample = parse_u16(bits_per_sample, "bits_per_sample")?;
        dynwinrt::com::AudioFormatValue::pcm(channels, samples_per_second, bits_per_sample)
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[staticmethod]
    #[pyo3(signature = (format_tag, channels, samples_per_second, average_bytes_per_second, block_align, bits_per_sample, extra_data=None))]
    #[allow(clippy::too_many_arguments)]
    fn wave_format_ex(
        format_tag: &Bound<'_, PyAny>,
        channels: &Bound<'_, PyAny>,
        samples_per_second: &Bound<'_, PyAny>,
        average_bytes_per_second: &Bound<'_, PyAny>,
        block_align: &Bound<'_, PyAny>,
        bits_per_sample: &Bound<'_, PyAny>,
        extra_data: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let format_tag = parse_u16(format_tag, "format_tag")?;
        let channels = parse_u16(channels, "channels")?;
        let samples_per_second = parse_u32(samples_per_second, "samples_per_second")?;
        let average_bytes_per_second =
            parse_u32(average_bytes_per_second, "average_bytes_per_second")?;
        let block_align = parse_u16(block_align, "block_align")?;
        let bits_per_sample = parse_u16(bits_per_sample, "bits_per_sample")?;
        let extra = match extra_data {
            None => Vec::new(),
            Some(buf) => snapshot_bytes_like(buf, "DynComAudioFormat.wave_format_ex() extra_data")?,
        };
        dynwinrt::com::AudioFormatValue::wave_format_ex(
            format_tag,
            channels,
            samples_per_second,
            average_bytes_per_second,
            block_align,
            bits_per_sample,
            extra,
        )
        .map(Self::from_core)
        .map_err(map_com_error)
    }

    #[staticmethod]
    fn from_bytes(data: &Bound<'_, PyAny>) -> PyResult<Self> {
        let bytes = snapshot_bytes_like(data, "DynComAudioFormat.from_bytes()")?;
        dynwinrt::com::AudioFormatValue::from_wave_format_ex(bytes)
            .map(Self::from_core)
            .map_err(map_com_error)
    }

    #[getter]
    fn format_tag(&self) -> PyResult<u16> {
        Ok(self.read_value()?.format_tag())
    }

    #[getter]
    fn channels(&self) -> PyResult<u16> {
        Ok(self.read_value()?.channels())
    }

    #[getter]
    fn samples_per_second(&self) -> PyResult<u32> {
        Ok(self.read_value()?.samples_per_second())
    }

    #[getter]
    fn average_bytes_per_second(&self) -> PyResult<u32> {
        Ok(self.read_value()?.average_bytes_per_second())
    }

    #[getter]
    fn block_align(&self) -> PyResult<u16> {
        Ok(self.read_value()?.block_align())
    }

    #[getter]
    fn bits_per_sample(&self) -> PyResult<u16> {
        Ok(self.read_value()?.bits_per_sample())
    }

    #[getter]
    fn extra_data<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let value = self.read_value()?;
        Ok(PyBytes::new(py, value.extra_data()))
    }

    #[getter]
    fn is_released(&self) -> bool {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.value.is_none() && !state.releasing
    }

    fn to_bytes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let value = self.read_value()?;
        Ok(PyBytes::new(py, value.bytes()))
    }

    fn release(&self) -> PyResult<()> {
        self.inner.release_inner()
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            let _ = borrowed.read_value()?;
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
        exit_with_release(py, exc_value, self.inner.release_inner())
    }

    fn __repr__(&self) -> String {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match state.value.as_ref() {
            Some(v) => format!(
                "DynComAudioFormat(format_tag={:#x}, channels={}, samples_per_second={}, bits_per_sample={}, extra_len={})",
                v.format_tag(),
                v.channels(),
                v.samples_per_second(),
                v.bits_per_sample(),
                v.extra_data().len()
            ),
            None => "DynComAudioFormat(<released>)".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};
    use windows::Win32::Foundation::E_NOINTERFACE;
    use windows::core::{GUID, IUnknown_Vtbl};

    #[repr(C)]
    struct CountingComObject {
        vtable: *const IUnknown_Vtbl,
        ref_count: AtomicU32,
        destroyed: Arc<AtomicU32>,
    }

    unsafe extern "system" fn counting_qi(
        this: *mut c_void,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        if !iid.is_null() && unsafe { *iid } == IUnknown::IID {
            unsafe {
                counting_addref(this);
                *out = this;
            }
            return HRESULT(0);
        }
        unsafe { *out = std::ptr::null_mut() };
        E_NOINTERFACE
    }

    unsafe extern "system" fn counting_addref(this: *mut c_void) -> u32 {
        unsafe { &*this.cast::<CountingComObject>() }
            .ref_count
            .fetch_add(1, AtomicOrdering::SeqCst)
            + 1
    }

    unsafe extern "system" fn counting_release(this: *mut c_void) -> u32 {
        let obj = unsafe { &*this.cast::<CountingComObject>() };
        let prev = obj.ref_count.fetch_sub(1, AtomicOrdering::SeqCst);
        let remaining = prev - 1;
        if remaining == 0 {
            obj.destroyed.fetch_add(1, AtomicOrdering::SeqCst);
            drop(unsafe { Box::from_raw(this.cast::<CountingComObject>()) });
        }
        remaining
    }

    static COUNTING_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
        QueryInterface: counting_qi,
        AddRef: counting_addref,
        Release: counting_release,
    };

    fn make_counting_com(destroyed: &Arc<AtomicU32>) -> IUnknown {
        let raw = Box::into_raw(Box::new(CountingComObject {
            vtable: &COUNTING_VTBL,
            ref_count: AtomicU32::new(1),
            destroyed: Arc::clone(destroyed),
        }))
        .cast::<c_void>();
        unsafe { IUnknown::from_raw(raw) }
    }

    #[test]
    fn variant_embedded_nul_bstr_and_safearray_bstr_roundtrip() {
        Python::initialize();
        Python::attach(|py| {
            let text = "alpha\0beta\0gamma";
            let py_text = PyString::new(py, text);
            let var = DynComVariant::from_bstr(py_text.as_any()).expect("from_bstr");
            assert_eq!(var.kind().unwrap(), "bstr");
            assert_eq!(var.to_str(py).unwrap(), text);
            var.release(py).unwrap();
            assert!(var.is_released());
            assert!(var.to_str(py).is_err());

            let list = PyList::new(py, ["a\0b", "", "\0"]).unwrap();
            let sa = DynComSafeArray::from_bstr(py, list.as_any(), None).expect("sa from_bstr");
            assert_eq!(sa.to_strings(py).unwrap(), vec!["a\0b", "", "\0"]);
            sa.release(py).unwrap();
            assert!(sa.is_released());
        });
    }

    #[test]
    fn com_bearing_variant_and_safearray_drain_on_sta_apartment_exit_and_foreign_drop() {
        // Run on a dedicated STA thread so parallel Rust tests never touch process MTA.
        let handle = thread::spawn(|| {
            Python::initialize();
            Python::attach(|py| {
                let mut apt = dynwinrt::com::enter_com_apartment(
                    dynwinrt::com::ApartmentType::SingleThreaded,
                )
                .expect("enter STA")
                .into_explicit();
                crate::runtime::record_shared_apartment_enter(true, false);

                let destroyed = Arc::new(AtomicU32::new(0));
                let unk = make_counting_com(&destroyed);
                let com_val = DynComValue::from_com_object(unk).expect("from_com_object");
                let py_com = Py::new(py, com_val).unwrap();
                let var =
                    DynComVariant::from_unknown(py, Some(py_com.bind(py))).expect("from_unknown");
                assert!(var.inner.has_com_owner());

                // Release original DynComValue; only DynComVariant keeps the COM object alive.
                py_com.bind(py).get().release_for_test(py).unwrap();
                assert_eq!(destroyed.load(AtomicOrdering::SeqCst), 0);

                // Drain automation registry: VariantClear must run on this STA thread and destroy the object.
                assert!(drain_com_apartment_automation(py).expect("drain automation"));
                assert!(var.is_released());
                assert_eq!(destroyed.load(AtomicOrdering::SeqCst), 1);

                // Foreign-thread drop of a COM-bearing DynComVariant enqueues into ForeignComDropQueue
                // and does NOT release on the foreign thread.
                let destroyed2 = Arc::new(AtomicU32::new(0));
                let unk2 = make_counting_com(&destroyed2);
                let com_val2 = DynComValue::from_com_object(unk2).expect("from_com_object2");
                let py_com2 = Py::new(py, com_val2).unwrap();
                let var2 =
                    DynComVariant::from_unknown(py, Some(py_com2.bind(py))).expect("from_unknown2");
                py_com2.bind(py).get().release_for_test(py).unwrap();

                let inner_arc = Arc::clone(&var2.inner);
                drop(var2);
                let destroyed2_clone = Arc::clone(&destroyed2);
                let worker = thread::spawn(move || {
                    drop(inner_arc);
                    // Must NOT have been released on the foreign thread!
                    assert_eq!(destroyed2_clone.load(AtomicOrdering::SeqCst), 0);
                });
                worker.join().expect("worker join");

                // Draining foreign drops on the owning STA thread releases it safely.
                assert!(drain_foreign_com_drops(Some(py)) >= 1);
                assert_eq!(destroyed2.load(AtomicOrdering::SeqCst), 1);

                // Forwarding a native output without take_variant() must still
                // pin every nested interface's borrowed-copy context.
                use dynwinrt::com::{
                    PointerOutputKind, SafeArrayBound, SafeArrayElementType, SafeArrayElementValue,
                    SafeArrayValue, Value, VariantValue,
                };
                let destroyed3 = Arc::new(AtomicU32::new(0));
                let output = detach_native(py, NativeSend(make_counting_com(&destroyed3)), |unk| {
                    let array = SafeArrayValue::new(
                        SafeArrayElementType::Variant,
                        vec![SafeArrayBound::new(0, 2).unwrap()],
                        vec![
                            SafeArrayElementValue::Variant(VariantValue::missing()),
                            SafeArrayElementValue::Variant(VariantValue::from_unknown(Some(
                                &unk.0,
                            ))),
                        ],
                    )
                    .unwrap();
                    NativeSend(Value::Variant(
                        VariantValue::from_safe_array(&array).unwrap(),
                    ))
                });
                let outputs = DynComValue::from_invoke_outputs_detached(
                    py,
                    vec![(output.0, PointerOutputKind::None, true, None)],
                    &[],
                    None,
                )
                .unwrap();
                let forwarded = outputs[0].pin_argument_with_mode("test", false).unwrap();
                assert_eq!(forwarded.2.len(), 1);
                detach_native(py, NativeSend(forwarded), drop);
                outputs[0].release_for_test(py).unwrap();
                assert_eq!(destroyed3.load(AtomicOrdering::SeqCst), 1);

                crate::runtime::record_shared_apartment_leave();
                apt.dispose().expect("dispose STA");
            });
        });
        handle.join().expect("STA test thread");
    }

    #[test]
    fn automation_drain_checks_releasing_and_is_released_is_not_transient() {
        Python::initialize();
        Python::attach(|py| {
            let v1 = DynComVariant::from_i32(pyo3::types::PyInt::new(py, 7i32).as_any()).unwrap();
            let v2 = DynComVariant::from_i32(pyo3::types::PyInt::new(py, 9i32).as_any()).unwrap();

            let saved = {
                let mut st = v1.inner.state.lock().unwrap();
                st.releasing = true;
                st.value.take()
            };
            assert!(
                !v1.is_released(),
                "is_released must stay false while releasing is in progress"
            );

            COM_APARTMENT_AUTOMATION.with(|list| {
                let mut entries = list.borrow_mut();
                entries.push(TrackedAutomationOwner::Variant(Arc::downgrade(&v1.inner)));
                entries.push(TrackedAutomationOwner::Variant(Arc::downgrade(&v2.inner)));
            });
            let err = drain_com_apartment_automation(py)
                .err()
                .expect("drain must fail closed when releasing == true");
            assert!(err.is_instance_of::<PyRuntimeError>(py));
            assert!(has_pending_apartment_automation());
            assert!(!v2.is_released());

            {
                let mut st = v1.inner.state.lock().unwrap();
                st.value = saved;
                st.releasing = false;
            }
            assert!(drain_com_apartment_automation(py).expect("retry drain"));
            assert!(!has_pending_apartment_automation());
            assert!(v1.is_released());
            assert!(v2.is_released());
        });
    }

    #[test]
    fn idispatch_idataobject_and_audio_format_native_roundtrips() {
        use windows::Win32::Foundation::{DATA_S_SAMEFORMATETC, DISP_E_EXCEPTION, S_OK};
        use windows::Win32::System::Com::{
            CoTaskMemAlloc, DISPPARAMS, EXCEPINFO, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
        };
        use windows::Win32::System::Memory::{
            GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
        };
        use windows::Win32::System::Variant::{VARIANT, VT_I4};
        use windows::core::BSTR;

        const IID_IDISPATCH: GUID = GUID::from_u128(0x00020400_0000_0000_c000_000000000046);
        const IID_IDATAOBJECT: GUID = GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);
        const IID_AUDIO_FIXTURE: GUID = GUID::from_u128(0x9a112233_4455_6677_8899_aabbccddeeff);

        unsafe extern "system" fn deferred_fill(info: *mut EXCEPINFO) -> HRESULT {
            let ex = unsafe { &mut *info };
            ex.wCode = 0x1234;
            ex.bstrSource = std::mem::ManuallyDrop::new(BSTR::from("DeferredSource"));
            ex.bstrDescription = std::mem::ManuallyDrop::new(BSTR::from("Deferred boom"));
            ex.bstrHelpFile = std::mem::ManuallyDrop::new(BSTR::from("help.chm"));
            ex.dwHelpContext = 77;
            ex.scode = HRESULT(0x80040201u32 as i32).0;
            S_OK
        }

        // Conforming full-vtable IDispatch fixture (slots 0..=6)
        #[repr(C)]
        struct DispatchVtbl {
            qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
            addref: unsafe extern "system" fn(*mut c_void) -> u32,
            release: unsafe extern "system" fn(*mut c_void) -> u32,
            get_type_info_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
            get_type_info:
                unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HRESULT,
            get_ids_of_names: unsafe extern "system" fn(
                *mut c_void,
                *const GUID,
                *const *const u16,
                u32,
                u32,
                *mut i32,
            ) -> HRESULT,
            invoke: unsafe extern "system" fn(
                *mut c_void,
                i32,
                *const GUID,
                u32,
                u16,
                *mut DISPPARAMS,
                *mut VARIANT,
                *mut EXCEPINFO,
                *mut u32,
            ) -> HRESULT,
        }

        #[repr(C)]
        struct TestDispatch {
            vtbl: *const DispatchVtbl,
            ref_count: AtomicU32,
        }

        unsafe extern "system" fn disp_qi(
            this: *mut c_void,
            iid: *const GUID,
            out: *mut *mut c_void,
        ) -> HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            if !iid.is_null() {
                let target = unsafe { *iid };
                if target == IUnknown::IID || target == IID_IDISPATCH {
                    unsafe {
                        disp_addref(this);
                        *out = this;
                    }
                    return S_OK;
                }
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }

        unsafe extern "system" fn disp_addref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<TestDispatch>() }
                .ref_count
                .fetch_add(1, AtomicOrdering::SeqCst)
                + 1
        }

        unsafe extern "system" fn disp_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<TestDispatch>() };
            let remaining = obj.ref_count.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if remaining == 0 {
                drop(unsafe { Box::from_raw(this.cast::<TestDispatch>()) });
            }
            remaining
        }

        unsafe extern "system" fn disp_notimpl_1(_: *mut c_void, _: *mut u32) -> HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn disp_notimpl_2(
            _: *mut c_void,
            _: u32,
            _: u32,
            _: *mut *mut c_void,
        ) -> HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn disp_notimpl_3(
            _: *mut c_void,
            _: *const GUID,
            _: *const *const u16,
            _: u32,
            _: u32,
            _: *mut i32,
        ) -> HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }

        unsafe extern "system" fn disp_invoke(
            _this: *mut c_void,
            dispid: i32,
            _riid: *const GUID,
            _lcid: u32,
            _flags: u16,
            params: *mut DISPPARAMS,
            var_result: *mut VARIANT,
            excep_info: *mut EXCEPINFO,
            arg_err: *mut u32,
        ) -> HRESULT {
            let dp = unsafe { &*params };
            if dispid == 1 {
                // Sum first two VT_I4 args (reversed in DISPPARAMS).
                if dp.cArgs != 2 {
                    return windows::Win32::Foundation::DISP_E_BADPARAMCOUNT;
                }
                let a = unsafe {
                    let arg = &*dp.rgvarg.add(1);
                    let rec = &*(&arg.Anonymous.Anonymous as *const _
                        as *const windows::Win32::System::Variant::VARIANT_0_0);
                    rec.Anonymous.lVal
                };
                let b = unsafe {
                    let arg = &*dp.rgvarg;
                    let rec = &*(&arg.Anonymous.Anonymous as *const _
                        as *const windows::Win32::System::Variant::VARIANT_0_0);
                    rec.Anonymous.lVal
                };
                if !var_result.is_null() {
                    let mut v = dynwinrt::com::VariantValue::from_i32(a + b);
                    unsafe {
                        let raw = &mut *var_result;
                        let rec = &mut *(&mut raw.Anonymous.Anonymous as *mut _
                            as *mut windows::Win32::System::Variant::VARIANT_0_0);
                        rec.vt = VT_I4;
                        rec.Anonymous.lVal = a + b;
                    }
                    let _ = &mut v;
                }
                return S_OK;
            }
            if dispid == 2 {
                if !excep_info.is_null() {
                    unsafe { (*excep_info).pfnDeferredFillIn = Some(deferred_fill) };
                }
                return DISP_E_EXCEPTION;
            }
            if dispid == 3 {
                if !arg_err.is_null() {
                    unsafe { *arg_err = 1 };
                }
                return windows::Win32::Foundation::DISP_E_TYPEMISMATCH;
            }
            windows::Win32::Foundation::DISP_E_MEMBERNOTFOUND
        }

        static DISP_VTBL: DispatchVtbl = DispatchVtbl {
            qi: disp_qi,
            addref: disp_addref,
            release: disp_release,
            get_type_info_count: disp_notimpl_1,
            get_type_info: disp_notimpl_2,
            get_ids_of_names: disp_notimpl_3,
            invoke: disp_invoke,
        };

        // Conforming IDataObject subset fixture (slots 0..=11, unused slots return E_NOTIMPL)
        #[repr(C)]
        struct DataObjectVtbl {
            qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
            addref: unsafe extern "system" fn(*mut c_void) -> u32,
            release: unsafe extern "system" fn(*mut c_void) -> u32,
            get_data:
                unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut STGMEDIUM) -> HRESULT,
            get_data_here:
                unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut STGMEDIUM) -> HRESULT,
            query_get_data: unsafe extern "system" fn(*mut c_void, *const FORMATETC) -> HRESULT,
            get_canonical_format_etc:
                unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut FORMATETC) -> HRESULT,
            set_data: unsafe extern "system" fn(
                *mut c_void,
                *const FORMATETC,
                *const STGMEDIUM,
                i32,
            ) -> HRESULT,
            enum_format_etc:
                unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
            dadvise: unsafe extern "system" fn(
                *mut c_void,
                *const FORMATETC,
                u32,
                *mut c_void,
                *mut u32,
            ) -> HRESULT,
            dunadvise: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
            enum_dadvise: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
        }

        #[repr(C)]
        struct TestDataObject {
            vtbl: *const DataObjectVtbl,
            ref_count: AtomicU32,
        }

        unsafe extern "system" fn data_qi(
            this: *mut c_void,
            iid: *const GUID,
            out: *mut *mut c_void,
        ) -> HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            if !iid.is_null() {
                let target = unsafe { *iid };
                if target == IUnknown::IID || target == IID_IDATAOBJECT {
                    unsafe {
                        data_addref(this);
                        *out = this;
                    }
                    return S_OK;
                }
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }
        unsafe extern "system" fn data_addref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<TestDataObject>() }
                .ref_count
                .fetch_add(1, AtomicOrdering::SeqCst)
                + 1
        }
        unsafe extern "system" fn data_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<TestDataObject>() };
            let remaining = obj.ref_count.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if remaining == 0 {
                drop(unsafe { Box::from_raw(this.cast::<TestDataObject>()) });
            }
            remaining
        }
        unsafe extern "system" fn data_get_data(
            _this: *mut c_void,
            _fmt: *const FORMATETC,
            medium: *mut STGMEDIUM,
        ) -> HRESULT {
            let payload = [0xDEu8, 0xAD, 0xBE, 0xEF];
            let Ok(h) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, payload.len()) }) else {
                return windows::Win32::Foundation::E_OUTOFMEMORY;
            };
            let ptr = unsafe { GlobalLock(h) };
            unsafe {
                std::ptr::copy_nonoverlapping(payload.as_ptr(), ptr.cast::<u8>(), payload.len());
                let _ = GlobalUnlock(h);
                *medium = STGMEDIUM {
                    tymed: TYMED_HGLOBAL.0 as u32,
                    u: STGMEDIUM_0 { hGlobal: h },
                    pUnkForRelease: std::mem::ManuallyDrop::new(None),
                };
            }
            S_OK
        }
        static LAST_REPLACED_HGLOBAL: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(0);

        unsafe extern "system" fn data_get_data_here(
            _this: *mut c_void,
            fmt: *const FORMATETC,
            medium: *mut STGMEDIUM,
        ) -> HRESULT {
            let f = unsafe { &*fmt };
            let m = unsafe { &mut *medium };
            if f.cfFormat == 99 {
                // Intentionally misbehave by replacing caller's HGLOBAL to test fail-closed detection.
                let Ok(other) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, 4) }) else {
                    return windows::Win32::Foundation::E_OUTOFMEMORY;
                };
                LAST_REPLACED_HGLOBAL.store(other.0 as usize, AtomicOrdering::SeqCst);
                m.u = STGMEDIUM_0 { hGlobal: other };
                return S_OK;
            }
            let h = unsafe { m.u.hGlobal };
            let ptr = unsafe { GlobalLock(h) };
            unsafe {
                std::ptr::copy_nonoverlapping([7u8, 8, 9, 10].as_ptr(), ptr.cast::<u8>(), 4);
                let _ = GlobalUnlock(h);
            }
            S_OK
        }
        unsafe extern "system" fn data_query(_: *mut c_void, _: *const FORMATETC) -> HRESULT {
            S_OK
        }
        unsafe extern "system" fn data_canonical(
            _this: *mut c_void,
            in_fmt: *const FORMATETC,
            out_fmt: *mut FORMATETC,
        ) -> HRESULT {
            let inf = unsafe { &*in_fmt };
            if inf.cfFormat == 13 {
                return DATA_S_SAMEFORMATETC;
            }
            unsafe {
                *out_fmt = FORMATETC {
                    cfFormat: 1,
                    ptd: std::ptr::null_mut(),
                    dwAspect: 1,
                    lindex: -1,
                    tymed: 0, // ignored on S_OK canonicalization
                };
            }
            S_OK
        }
        unsafe extern "system" fn data_set_data(
            _: *mut c_void,
            _: *const FORMATETC,
            _: *const STGMEDIUM,
            _: i32,
        ) -> HRESULT {
            S_OK
        }
        unsafe extern "system" fn data_e1(_: *mut c_void, _: u32, _: *mut *mut c_void) -> HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn data_e2(
            _: *mut c_void,
            _: *const FORMATETC,
            _: u32,
            _: *mut c_void,
            _: *mut u32,
        ) -> HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn data_e3(_: *mut c_void, _: u32) -> HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }
        unsafe extern "system" fn data_e4(_: *mut c_void, _: *mut *mut c_void) -> HRESULT {
            windows::Win32::Foundation::E_NOTIMPL
        }

        static DATA_VTBL: DataObjectVtbl = DataObjectVtbl {
            qi: data_qi,
            addref: data_addref,
            release: data_release,
            get_data: data_get_data,
            get_data_here: data_get_data_here,
            query_get_data: data_query,
            get_canonical_format_etc: data_canonical,
            set_data: data_set_data,
            enum_format_etc: data_e1,
            dadvise: data_e2,
            dunadvise: data_e3,
            enum_dadvise: data_e4,
        };

        // Conforming AudioFormat output fixture (slot 3: GetMixFormat -> CoTaskMem WAVEFORMATEX**)
        #[repr(C)]
        struct AudioVtbl {
            qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
            addref: unsafe extern "system" fn(*mut c_void) -> u32,
            release: unsafe extern "system" fn(*mut c_void) -> u32,
            get_mix_format: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
        }
        #[repr(C)]
        struct TestAudio {
            vtbl: *const AudioVtbl,
            ref_count: AtomicU32,
        }
        unsafe extern "system" fn audio_qi(
            this: *mut c_void,
            iid: *const GUID,
            out: *mut *mut c_void,
        ) -> HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            if !iid.is_null() {
                let target = unsafe { *iid };
                if target == IUnknown::IID || target == IID_AUDIO_FIXTURE {
                    unsafe {
                        audio_addref(this);
                        *out = this;
                    }
                    return S_OK;
                }
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }
        unsafe extern "system" fn audio_addref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<TestAudio>() }
                .ref_count
                .fetch_add(1, AtomicOrdering::SeqCst)
                + 1
        }
        unsafe extern "system" fn audio_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<TestAudio>() };
            let remaining = obj.ref_count.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if remaining == 0 {
                drop(unsafe { Box::from_raw(this.cast::<TestAudio>()) });
            }
            remaining
        }
        unsafe extern "system" fn audio_get_mix(
            _this: *mut c_void,
            out: *mut *mut c_void,
        ) -> HRESULT {
            let pcm = dynwinrt::com::AudioFormatValue::pcm(2, 48_000, 16).unwrap();
            let raw = unsafe { CoTaskMemAlloc(pcm.bytes().len()) };
            if raw.is_null() {
                return windows::Win32::Foundation::E_OUTOFMEMORY;
            }
            unsafe {
                std::ptr::copy_nonoverlapping(
                    pcm.bytes().as_ptr(),
                    raw.cast::<u8>(),
                    pcm.bytes().len(),
                );
                *out = raw;
            }
            S_OK
        }
        static AUDIO_VTBL: AudioVtbl = AudioVtbl {
            qi: audio_qi,
            addref: audio_addref,
            release: audio_release,
            get_mix_format: audio_get_mix,
        };

        let handle = thread::spawn(|| {
            Python::initialize();
            Python::attach(|py| {
                let mut apt = dynwinrt::com::enter_com_apartment(
                    dynwinrt::com::ApartmentType::SingleThreaded,
                )
                .expect("enter STA")
                .into_explicit();
                crate::runtime::record_shared_apartment_enter(true, false);

                // 1. Test IDispatch::Invoke (success + DISP_E_EXCEPTION with deferred fill)
                let raw_disp = Box::into_raw(Box::new(TestDispatch {
                    vtbl: &DISP_VTBL,
                    ref_count: AtomicU32::new(1),
                }))
                .cast::<c_void>();
                let disp_obj = Py::new(
                    py,
                    DynComValue::from_com_object(unsafe { IUnknown::from_raw(raw_disp) }).unwrap(),
                )
                .unwrap();

                let table = &crate::runtime::TABLE;
                let disp_iface = dynwinrt::com::register_interface(
                    table,
                    "IDispatch",
                    IID_IDISPATCH,
                    dynwinrt::com::InterfaceBase::IUnknown,
                )
                .add_method_at(
                    6,
                    "Invoke",
                    dynwinrt::com::MethodSignature::new(table)
                        .add_in(dynwinrt::com::Type::winrt(table.i32_type()))
                        .add_in(dynwinrt::com::Type::pointer())
                        .add_in(dynwinrt::com::Type::winrt(table.u32_type()))
                        .add_in(dynwinrt::com::Type::winrt(table.u16_type()))
                        .add_in(dynwinrt::com::Type::dispatch_params())
                        .add_optional_out(dynwinrt::com::Type::variant())
                        .add_optional_out(dynwinrt::com::Type::excep_info())
                        .add_optional_out(dynwinrt::com::Type::winrt(table.u32_type()))
                        .capture_dispatch_invoke_hresult(),
                )
                .unwrap();
                let invoke_m = disp_iface.method(6).unwrap();

                let v1 =
                    DynComVariant::from_i32(pyo3::types::PyInt::new(py, 19i32).as_any()).unwrap();
                let v2 =
                    DynComVariant::from_i32(pyo3::types::PyInt::new(py, 23i32).as_any()).unwrap();
                let py_args =
                    PyList::new(py, [Py::new(py, v1).unwrap(), Py::new(py, v2).unwrap()]).unwrap();
                let dp = DynComDispatchParams::new(py, Some(py_args.as_any()), None).unwrap();
                let (dp_val, _dp_lease) = dp.inner.acquire_shared("test").unwrap();

                let iid_null = GUID::zeroed();
                let res = unsafe {
                    invoke_m.invoke_dispatch(
                        raw_disp,
                        &[
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(1)),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                                (&iid_null as *const GUID).cast_mut().cast(),
                            )),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(0)),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U16(1)),
                            dynwinrt::com::Value::DispatchParams(dp_val.clone()),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(true)),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(true)),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(true)),
                        ],
                    )
                }
                .unwrap();
                let (hr, var_res, ex_res, arg_err, fin_err) = res.into_parts();
                let wrapped = DynComDispatchInvokeResult::from_core(
                    hr,
                    var_res,
                    Vec::new(),
                    ex_res,
                    arg_err,
                    fin_err.map(|e| e.message()),
                )
                .unwrap();
                assert_eq!(wrapped.hresult(), 0);
                assert!(wrapped.raise_for_hresult().is_ok());
                let out_var = wrapped.take_result(py).unwrap().expect("result variant");
                assert_eq!(out_var.to_int(py).unwrap(), 42);

                // Now trigger DISP_E_EXCEPTION with deferred fill!
                let err_res = unsafe {
                    invoke_m.invoke_dispatch(
                        raw_disp,
                        &[
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(2)),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                                (&iid_null as *const GUID).cast_mut().cast(),
                            )),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(0)),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U16(1)),
                            dynwinrt::com::Value::DispatchParams(dp_val),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(false)),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(true)),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(true)),
                        ],
                    )
                }
                .unwrap();
                let (hr, var_res, ex_res, arg_err, fin_err) = err_res.into_parts();
                let wrapped_err = DynComDispatchInvokeResult::from_core(
                    hr,
                    var_res,
                    Vec::new(),
                    ex_res,
                    arg_err,
                    fin_err.map(|e| e.message()),
                )
                .unwrap();
                assert_eq!(wrapped_err.hresult(), DISP_E_EXCEPTION.0);
                // Per IDispatch::Invoke contract, puArgErr is only valid on TYPEMISMATCH/PARAMNOTFOUND.
                assert_eq!(wrapped_err.arg_err(), None);
                let raised = wrapped_err
                    .raise_for_hresult()
                    .err()
                    .expect("raise_for_hresult must fail on DISP_E_EXCEPTION");
                assert!(raised.is_instance_of::<PyOSError>(py));
                let msg = raised.value(py).str().unwrap().to_string();
                assert!(msg.contains("DeferredSource"), "{msg}");
                assert!(msg.contains("Deferred boom"), "{msg}");
                let ex = wrapped_err.take_excep_info().unwrap().expect("excep_info");
                assert_eq!(ex.code().unwrap(), 0x1234);
                assert_eq!(ex.source().unwrap().as_deref(), Some("DeferredSource"));
                assert_eq!(ex.description().unwrap().as_deref(), Some("Deferred boom"));
                assert_eq!(ex.help_file().unwrap().as_deref(), Some("help.chm"));
                assert_eq!(ex.help_context().unwrap(), 77);
                assert_eq!(ex.scode().unwrap(), 0x80040201u32 as i32);

                // Trigger DISP_E_TYPEMISMATCH -> surfaces puArgErr == Some(1) and excep_info == None!
                let (dp_val2, _dp_lease2) = dp.inner.acquire_shared("test").unwrap();
                let tm_res = unsafe {
                    invoke_m.invoke_dispatch(
                        raw_disp,
                        &[
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(3)),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                                (&iid_null as *const GUID).cast_mut().cast(),
                            )),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(0)),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U16(1)),
                            dynwinrt::com::Value::DispatchParams(dp_val2),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(false)),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(true)),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Bool(true)),
                        ],
                    )
                }
                .unwrap();
                let (hr, var_res, ex_res, arg_err, fin_err) = tm_res.into_parts();
                let wrapped_tm = DynComDispatchInvokeResult::from_core(
                    hr,
                    var_res,
                    Vec::new(),
                    ex_res,
                    arg_err,
                    fin_err.map(|e| e.message()),
                )
                .unwrap();
                assert_eq!(
                    wrapped_tm.hresult(),
                    windows::Win32::Foundation::DISP_E_TYPEMISMATCH.0
                );
                assert_eq!(wrapped_tm.arg_err(), Some(1));
                assert!(wrapped_tm.take_excep_info().unwrap().is_none());
                let tm_err = wrapped_tm.raise_for_hresult().unwrap_err();
                assert!(
                    tm_err
                        .value(py)
                        .str()
                        .unwrap()
                        .to_string()
                        .contains("arg_err=1")
                );

                disp_obj.bind(py).get().release_for_test(py).unwrap();

                // 2. Test IDataObject (GetData, GetDataHere, GetCanonicalFormatEtc)
                let raw_data = Box::into_raw(Box::new(TestDataObject {
                    vtbl: &DATA_VTBL,
                    ref_count: AtomicU32::new(1),
                }))
                .cast::<c_void>();
                let data_obj = Py::new(
                    py,
                    DynComValue::from_com_object(unsafe { IUnknown::from_raw(raw_data) }).unwrap(),
                )
                .unwrap();
                let data_iface = dynwinrt::com::register_interface(
                    table,
                    "IDataObject",
                    IID_IDATAOBJECT,
                    dynwinrt::com::InterfaceBase::IUnknown,
                )
                .add_method_at(
                    3,
                    "GetData",
                    dynwinrt::com::MethodSignature::new(table)
                        .add_in(dynwinrt::com::Type::format_etc())
                        .add_out(dynwinrt::com::Type::stg_medium()),
                )
                .unwrap()
                .add_method_at(
                    4,
                    "GetDataHere",
                    dynwinrt::com::MethodSignature::new(table)
                        .add_in(dynwinrt::com::Type::format_etc())
                        .add_in_out(dynwinrt::com::Type::stg_medium()),
                )
                .unwrap()
                .add_method_at(
                    6,
                    "GetCanonicalFormatEtc",
                    dynwinrt::com::MethodSignature::new(table)
                        .add_in(dynwinrt::com::Type::format_etc())
                        .add_out(dynwinrt::com::Type::format_etc())
                        .preserve_hresult()
                        .canonical_format_etc_result(0, 1),
                )
                .unwrap();

                let fmt = dynwinrt::com::FormatEtcValue::hglobal(13, 1, -1).unwrap();
                let gd = unsafe {
                    data_iface
                        .method(3)
                        .unwrap()
                        .invoke_values_with_output_kinds(
                            raw_data,
                            &[dynwinrt::com::Value::FormatEtc(fmt.clone())],
                        )
                }
                .unwrap();
                let dynwinrt::com::Value::StgMedium(ref sm) = gd[0].0 else {
                    panic!("expected STGMEDIUM");
                };
                assert_eq!(sm.bytes(), &[0xDE, 0xAD, 0xBE, 0xEF]);

                let gdh = unsafe {
                    data_iface
                        .method(4)
                        .unwrap()
                        .invoke_values_with_output_kinds(
                            raw_data,
                            &[
                                dynwinrt::com::Value::FormatEtc(fmt.clone()),
                                dynwinrt::com::Value::StgMedium(
                                    dynwinrt::com::StgMediumValue::hglobal(vec![0; 4]).unwrap(),
                                ),
                            ],
                        )
                }
                .unwrap();
                let dynwinrt::com::Value::StgMedium(ref filled) = gdh[0].0 else {
                    panic!("expected filled STGMEDIUM");
                };
                assert_eq!(filled.bytes(), &[7, 8, 9, 10]);

                // GetDataHere must reject when callee replaces caller-owned HGLOBAL!
                let bad_fmt = dynwinrt::com::FormatEtcValue::hglobal(99, 1, -1).unwrap();
                let replace_err = unsafe {
                    data_iface
                        .method(4)
                        .unwrap()
                        .invoke_values_with_output_kinds(
                            raw_data,
                            &[
                                dynwinrt::com::Value::FormatEtc(bad_fmt),
                                dynwinrt::com::Value::StgMedium(
                                    dynwinrt::com::StgMediumValue::hglobal(vec![0; 4]).unwrap(),
                                ),
                            ],
                        )
                }
                .unwrap_err();
                assert!(replace_err.message().contains("replaced by the callee"));
                let leaked_replacement = LAST_REPLACED_HGLOBAL.swap(0, AtomicOrdering::SeqCst);
                if leaked_replacement != 0 {
                    #[link(name = "kernel32")]
                    unsafe extern "system" {
                        fn GlobalFree(hmem: *mut c_void) -> *mut c_void;
                    }
                    unsafe {
                        let _ =
                            GlobalFree(std::ptr::with_exposed_provenance_mut(leaked_replacement));
                    }
                }

                // DATA_S_SAMEFORMATETC preserves input FORMATETC
                let same = unsafe {
                    data_iface
                        .method(6)
                        .unwrap()
                        .invoke_values_with_output_kinds(
                            raw_data,
                            &[dynwinrt::com::Value::FormatEtc(fmt.clone())],
                        )
                }
                .unwrap();
                assert!(matches!(
                    &same[0].0,
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::HResult(h))
                    if *h == DATA_S_SAMEFORMATETC
                ));
                assert!(matches!(&same[1].0, dynwinrt::com::Value::FormatEtc(f) if f == &fmt));

                // S_OK ignores returned tymed=0 and keeps TYMED_HGLOBAL
                let fmt2 = dynwinrt::com::FormatEtcValue::hglobal(7, 1, -1).unwrap();
                let canon = unsafe {
                    data_iface
                        .method(6)
                        .unwrap()
                        .invoke_values_with_output_kinds(
                            raw_data,
                            &[dynwinrt::com::Value::FormatEtc(fmt2)],
                        )
                }
                .unwrap();
                assert!(matches!(
                    &canon[0].0,
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::HResult(h)) if *h == S_OK
                ));
                let dynwinrt::com::Value::FormatEtc(ref out_f) = canon[1].0 else {
                    panic!("expected canonical FORMATETC");
                };
                assert_eq!(out_f.clipboard_format(), 1);
                assert_eq!(out_f.tymed(), TYMED_HGLOBAL.0 as u32);
                data_obj.bind(py).get().release_for_test(py).unwrap();

                // 3. Test AudioFormat CoTaskMem output
                let raw_audio = Box::into_raw(Box::new(TestAudio {
                    vtbl: &AUDIO_VTBL,
                    ref_count: AtomicU32::new(1),
                }))
                .cast::<c_void>();
                let audio_obj = Py::new(
                    py,
                    DynComValue::from_com_object(unsafe { IUnknown::from_raw(raw_audio) }).unwrap(),
                )
                .unwrap();
                let audio_iface = dynwinrt::com::register_interface(
                    table,
                    "ITestAudio",
                    IID_AUDIO_FIXTURE,
                    dynwinrt::com::InterfaceBase::IUnknown,
                )
                .add_method_at(
                    3,
                    "GetMixFormat",
                    dynwinrt::com::MethodSignature::new(table)
                        .add_out(dynwinrt::com::Type::audio_format()),
                )
                .unwrap();
                let mix = unsafe {
                    audio_iface
                        .method(3)
                        .unwrap()
                        .invoke_values_with_output_kinds(raw_audio, &[])
                }
                .unwrap();
                let dynwinrt::com::Value::AudioFormat(ref af) = mix[0].0 else {
                    panic!("expected AudioFormat");
                };
                assert_eq!(af.channels(), 2);
                assert_eq!(af.samples_per_second(), 48_000);
                assert_eq!(af.bits_per_sample(), 16);
                audio_obj.bind(py).get().release_for_test(py).unwrap();

                crate::runtime::record_shared_apartment_leave();
                apt.dispose().expect("dispose STA");
            });
        });
        handle.join().expect("native roundtrip STA thread");
    }

    #[test]
    fn reentrant_same_thread_read_of_variant_and_safearray_never_deadlocks() {
        use std::cell::Cell;
        use windows::Win32::Foundation::S_OK;

        thread_local! {
            static REENTRANT_DEPTH: Cell<u32> = const { Cell::new(0) };
            static REENTRANT_ENTERED: Cell<u32> = const { Cell::new(0) };
            static ACTIVE_VARIANT: RefCell<Option<Py<DynComVariant>>> = const { RefCell::new(None) };
            static ACTIVE_SAFEARRAY: RefCell<Option<Py<DynComSafeArray>>> =
                const { RefCell::new(None) };
        }

        #[repr(C)]
        struct ReentrantCom {
            vtable: *const IUnknown_Vtbl,
            ref_count: AtomicU32,
        }

        unsafe extern "system" fn reent_qi(
            this: *mut c_void,
            iid: *const GUID,
            out: *mut *mut c_void,
        ) -> HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            if !iid.is_null() && unsafe { *iid } == IUnknown::IID {
                unsafe {
                    reent_addref(this);
                    *out = this;
                }
                return S_OK;
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }

        unsafe extern "system" fn reent_addref(this: *mut c_void) -> u32 {
            let next = unsafe { &*this.cast::<ReentrantCom>() }
                .ref_count
                .fetch_add(1, AtomicOrdering::SeqCst)
                + 1;
            let depth = REENTRANT_DEPTH.with(Cell::get);
            if depth == 0 {
                REENTRANT_DEPTH.with(|d| d.set(1));
                Python::attach(|py| {
                    let var_opt =
                        ACTIVE_VARIANT.with(|slot| slot.borrow().as_ref().map(|v| v.clone_ref(py)));
                    if let Some(var) = var_opt {
                        REENTRANT_ENTERED.with(|c| c.set(c.get() + 1));
                        // Reenter the exact same DynComVariant currently mid-read!
                        let kind = var.bind(py).get().kind().expect("reentrant kind");
                        if kind == "unknown" {
                            let iface = var
                                .bind(py)
                                .get()
                                .to_interface(py)
                                .expect("reentrant to_interface")
                                .expect("non-null interface");
                            iface.release_for_test(py).unwrap();
                        } else if kind == "safe_array" {
                            let sa_copy = var
                                .bind(py)
                                .get()
                                .to_safe_array(py)
                                .expect("reentrant to_safe_array");
                            sa_copy.release(py).unwrap();
                        }
                    }
                    let sa_opt = ACTIVE_SAFEARRAY
                        .with(|slot| slot.borrow().as_ref().map(|s| s.clone_ref(py)));
                    if let Some(sa) = sa_opt {
                        REENTRANT_ENTERED.with(|c| c.set(c.get() + 1));
                        // Reenter the exact same DynComSafeArray currently mid-read!
                        let items = sa
                            .bind(py)
                            .get()
                            .to_interfaces(py)
                            .expect("reentrant to_interfaces");
                        for item in items.into_iter().flatten() {
                            item.release_for_test(py).unwrap();
                        }
                    }
                });
                REENTRANT_DEPTH.with(|d| d.set(0));
            }
            next
        }

        unsafe extern "system" fn reent_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<ReentrantCom>() };
            let remaining = obj.ref_count.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if remaining == 0 {
                drop(unsafe { Box::from_raw(this.cast::<ReentrantCom>()) });
            }
            remaining
        }

        static REENT_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
            QueryInterface: reent_qi,
            AddRef: reent_addref,
            Release: reent_release,
        };

        let handle = thread::spawn(|| {
            Python::initialize();
            Python::attach(|py| {
                let mut apt = dynwinrt::com::enter_com_apartment(
                    dynwinrt::com::ApartmentType::SingleThreaded,
                )
                .expect("enter STA")
                .into_explicit();
                crate::runtime::record_shared_apartment_enter(true, false);

                let raw = Box::into_raw(Box::new(ReentrantCom {
                    vtable: &REENT_VTBL,
                    ref_count: AtomicU32::new(1),
                }))
                .cast::<c_void>();
                let com_obj = Py::new(
                    py,
                    DynComValue::from_com_object(unsafe { IUnknown::from_raw(raw) }).unwrap(),
                )
                .unwrap();

                // 1. Reentrant DynComVariant(VT_UNKNOWN).to_interface()
                REENTRANT_DEPTH.with(|d| d.set(1));
                let py_var = Py::new(
                    py,
                    DynComVariant::from_unknown(py, Some(com_obj.bind(py))).unwrap(),
                )
                .unwrap();
                REENTRANT_DEPTH.with(|d| d.set(0));

                REENTRANT_ENTERED.with(|c| c.set(0));
                ACTIVE_VARIANT.with(|slot| *slot.borrow_mut() = Some(py_var.clone_ref(py)));
                let iface = py_var
                    .bind(py)
                    .get()
                    .to_interface(py)
                    .expect("outer to_interface")
                    .expect("non-null");
                ACTIVE_VARIANT.with(|slot| *slot.borrow_mut() = None);
                assert!(REENTRANT_ENTERED.with(Cell::get) >= 1);
                iface.release_for_test(py).unwrap();
                py_var.bind(py).get().release(py).unwrap();

                // 2. Reentrant DynComSafeArray(VT_UNKNOWN).to_interfaces() AND
                //    DynComVariant(VT_ARRAY | VT_UNKNOWN).to_safe_array()
                REENTRANT_DEPTH.with(|d| d.set(1));
                let list = PyList::new(py, [com_obj.clone_ref(py)]).unwrap();
                let py_sa = Py::new(
                    py,
                    DynComSafeArray::from_unknown(py, list.as_any(), None).unwrap(),
                )
                .unwrap();
                let py_var_sa = Py::new(
                    py,
                    DynComVariant::from_safe_array(py, py_sa.bind(py).get()).unwrap(),
                )
                .unwrap();
                REENTRANT_DEPTH.with(|d| d.set(0));

                REENTRANT_ENTERED.with(|c| c.set(0));
                ACTIVE_SAFEARRAY.with(|slot| *slot.borrow_mut() = Some(py_sa.clone_ref(py)));
                let items = py_sa
                    .bind(py)
                    .get()
                    .to_interfaces(py)
                    .expect("outer to_interfaces");
                ACTIVE_SAFEARRAY.with(|slot| *slot.borrow_mut() = None);
                assert!(REENTRANT_ENTERED.with(Cell::get) >= 1);
                for item in items.into_iter().flatten() {
                    item.release_for_test(py).unwrap();
                }

                REENTRANT_ENTERED.with(|c| c.set(0));
                ACTIVE_VARIANT.with(|slot| *slot.borrow_mut() = Some(py_var_sa.clone_ref(py)));
                let sa_copy = py_var_sa
                    .bind(py)
                    .get()
                    .to_safe_array(py)
                    .expect("outer to_safe_array");
                ACTIVE_VARIANT.with(|slot| *slot.borrow_mut() = None);
                assert!(REENTRANT_ENTERED.with(Cell::get) >= 1);

                REENTRANT_DEPTH.with(|d| d.set(1));
                sa_copy.release(py).unwrap();
                py_var_sa.bind(py).get().release(py).unwrap();
                py_sa.bind(py).get().release(py).unwrap();
                com_obj.bind(py).get().release_for_test(py).unwrap();
                REENTRANT_DEPTH.with(|d| d.set(0));

                crate::runtime::record_shared_apartment_leave();
                apt.dispose().expect("dispose STA");
            });
        });
        handle.join().expect("reentrant STA test thread");
    }

    #[test]
    fn owner_thread_finalizer_drop_detaches_gil_before_com_release() {
        use std::sync::atomic::AtomicI32;

        #[repr(C)]
        struct GilCheckingCom {
            vtable: *const IUnknown_Vtbl,
            ref_count: AtomicU32,
            gil_on_final_release: Arc<AtomicI32>,
            destroyed: Arc<AtomicU32>,
        }

        unsafe extern "system" fn gil_qi(
            this: *mut c_void,
            iid: *const GUID,
            out: *mut *mut c_void,
        ) -> HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            if !iid.is_null() && unsafe { *iid } == IUnknown::IID {
                unsafe {
                    gil_addref(this);
                    *out = this;
                }
                return HRESULT(0);
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }

        unsafe extern "system" fn gil_addref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<GilCheckingCom>() }
                .ref_count
                .fetch_add(1, AtomicOrdering::SeqCst)
                + 1
        }

        unsafe extern "system" fn gil_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<GilCheckingCom>() };
            let remaining = obj.ref_count.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if remaining == 0 {
                let held = unsafe { pyo3::ffi::PyGILState_Check() };
                obj.gil_on_final_release.store(held, AtomicOrdering::SeqCst);
                obj.destroyed.fetch_add(1, AtomicOrdering::SeqCst);
                drop(unsafe { Box::from_raw(this.cast::<GilCheckingCom>()) });
            }
            remaining
        }

        static GIL_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
            QueryInterface: gil_qi,
            AddRef: gil_addref,
            Release: gil_release,
        };

        let make_obj = || {
            let gil = Arc::new(AtomicI32::new(-1));
            let destroyed = Arc::new(AtomicU32::new(0));
            let raw = Box::into_raw(Box::new(GilCheckingCom {
                vtable: &GIL_VTBL,
                ref_count: AtomicU32::new(1),
                gil_on_final_release: Arc::clone(&gil),
                destroyed: Arc::clone(&destroyed),
            }))
            .cast::<c_void>();
            (unsafe { IUnknown::from_raw(raw) }, gil, destroyed)
        };

        let handle = thread::spawn(move || {
            Python::initialize();
            Python::attach(|py| {
                assert_ne!(
                    unsafe { pyo3::ffi::PyGILState_Check() },
                    0,
                    "test must start attached to Python"
                );
                let mut apt = dynwinrt::com::enter_com_apartment(
                    dynwinrt::com::ApartmentType::SingleThreaded,
                )
                .expect("enter STA")
                .into_explicit();
                crate::runtime::record_shared_apartment_enter(true, false);

                // 1. DynComValue dropped via final Python decref without calling .release()
                let (unk, gil, destroyed) = make_obj();
                let py_val = Py::new(py, DynComValue::from_com_object(unk).unwrap()).unwrap();
                drop(py_val);
                assert_eq!(destroyed.load(AtomicOrdering::SeqCst), 1);
                assert_eq!(
                    gil.load(AtomicOrdering::SeqCst),
                    0,
                    "DynComValue finalizer drop must detach GIL before IUnknown::Release"
                );

                // 2. DynComVariant dropped via final Python decref without calling .release()
                let (unk, gil, destroyed) = make_obj();
                let com_val = Py::new(py, DynComValue::from_com_object(unk).unwrap()).unwrap();
                let py_var = Py::new(
                    py,
                    DynComVariant::from_unknown(py, Some(com_val.bind(py))).unwrap(),
                )
                .unwrap();
                com_val.bind(py).get().release_for_test(py).unwrap();
                drop(py_var);
                assert_eq!(destroyed.load(AtomicOrdering::SeqCst), 1);
                assert_eq!(
                    gil.load(AtomicOrdering::SeqCst),
                    0,
                    "DynComVariant finalizer drop must detach GIL before VariantClear"
                );

                // 3. DynComSafeArray dropped via final Python decref without calling .release()
                let (unk, gil, destroyed) = make_obj();
                let com_val = Py::new(py, DynComValue::from_com_object(unk).unwrap()).unwrap();
                let list = PyList::new(py, [com_val.clone_ref(py)]).unwrap();
                let py_sa = Py::new(
                    py,
                    DynComSafeArray::from_unknown(py, list.as_any(), None).unwrap(),
                )
                .unwrap();
                com_val.bind(py).get().release_for_test(py).unwrap();
                drop(py_sa);
                assert_eq!(destroyed.load(AtomicOrdering::SeqCst), 1);
                assert_eq!(
                    gil.load(AtomicOrdering::SeqCst),
                    0,
                    "DynComSafeArray finalizer drop must detach GIL before SafeArrayDestroy"
                );

                // 4. DynComDispatchParams dropped via final Python decref without calling .release()
                let (unk, gil, destroyed) = make_obj();
                let com_val = Py::new(py, DynComValue::from_com_object(unk).unwrap()).unwrap();
                let var = Py::new(
                    py,
                    DynComVariant::from_unknown(py, Some(com_val.bind(py))).unwrap(),
                )
                .unwrap();
                let args = PyList::new(py, [var.clone_ref(py)]).unwrap();
                let py_dp = Py::new(
                    py,
                    DynComDispatchParams::new(py, Some(args.as_any()), None).unwrap(),
                )
                .unwrap();
                var.bind(py).get().release(py).unwrap();
                com_val.bind(py).get().release_for_test(py).unwrap();
                drop(py_dp);
                assert_eq!(destroyed.load(AtomicOrdering::SeqCst), 1);
                assert_eq!(
                    gil.load(AtomicOrdering::SeqCst),
                    0,
                    "DynComDispatchParams finalizer drop must detach GIL before VariantClear"
                );

                // 5. DynComDispatchInvokeResult holding untaken COM variant dropped via final decref
                let (unk, gil, destroyed) = make_obj();
                let raw_var = dynwinrt::com::VariantValue::from_unknown(Some(&unk));
                drop(unk);
                let slots = detach_native(py, NativeSend(&raw_var), |NativeSend(var)| {
                    NativeSend(
                        capture_variant_context_slots_off_gil(var, ComOwner::current()).unwrap(),
                    )
                })
                .0;
                let py_res = Py::new(
                    py,
                    DynComDispatchInvokeResult::from_core(
                        HRESULT(0),
                        Some(raw_var),
                        slots,
                        None,
                        None,
                        None,
                    )
                    .unwrap(),
                )
                .unwrap();
                drop(py_res);
                assert_eq!(destroyed.load(AtomicOrdering::SeqCst), 1);
                assert_eq!(
                    gil.load(AtomicOrdering::SeqCst),
                    0,
                    "DynComDispatchInvokeResult finalizer drop must detach GIL before VariantClear"
                );

                crate::runtime::record_shared_apartment_leave();
                apt.dispose().expect("dispose STA");
            });
        });
        handle.join().expect("finalizer GIL test thread");
    }

    #[test]
    fn mixed_unsupported_safearray_discovery_fails_closed_as_com_bearing() {
        use windows::Win32::Foundation::S_OK;
        use windows::Win32::System::Com::{SAFEARRAY, SAFEARRAYBOUND};
        use windows::Win32::System::Ole::{
            SafeArrayAccessData, SafeArrayCreate, SafeArrayUnaccessData,
        };
        use windows::Win32::System::Variant::{
            VARIANT, VARIANT_0_0, VT_HRESULT, VT_UNKNOWN, VT_VARIANT, VariantInit,
        };

        const IID_MIXED_SA_FIXTURE: GUID = GUID::from_u128(0x778899aa_bbcc_ddee_ff00_112233445566);

        #[repr(C)]
        struct MixedSaVtbl {
            qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
            addref: unsafe extern "system" fn(*mut c_void) -> u32,
            release: unsafe extern "system" fn(*mut c_void) -> u32,
            get_mixed: unsafe extern "system" fn(*mut c_void, *mut *mut SAFEARRAY) -> HRESULT,
        }

        #[repr(C)]
        struct MixedSaObj {
            vtbl: *const MixedSaVtbl,
            ref_count: AtomicU32,
            destroyed: Arc<AtomicU32>,
        }

        unsafe extern "system" fn m_qi(
            this: *mut c_void,
            iid: *const GUID,
            out: *mut *mut c_void,
        ) -> HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            if !iid.is_null()
                && (unsafe { *iid } == IUnknown::IID || unsafe { *iid } == IID_MIXED_SA_FIXTURE)
            {
                unsafe {
                    m_addref(this);
                    *out = this;
                }
                return S_OK;
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }

        unsafe extern "system" fn m_addref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<MixedSaObj>() }
                .ref_count
                .fetch_add(1, AtomicOrdering::SeqCst)
                + 1
        }

        unsafe extern "system" fn m_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<MixedSaObj>() };
            let remaining = obj.ref_count.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if remaining == 0 {
                drop(unsafe { Box::from_raw(this.cast::<MixedSaObj>()) });
            }
            remaining
        }

        unsafe extern "system" fn m_get_mixed(
            this: *mut c_void,
            out: *mut *mut SAFEARRAY,
        ) -> HRESULT {
            let obj = unsafe { &*this.cast::<MixedSaObj>() };
            let bound = SAFEARRAYBOUND {
                cElements: 2,
                lLbound: 0,
            };
            let sa = unsafe { SafeArrayCreate(VT_VARIANT, 1, &bound) };
            assert!(!sa.is_null());
            let mut data = std::ptr::null_mut();
            unsafe { SafeArrayAccessData(sa, &mut data) }.unwrap();
            let slots = data.cast::<VARIANT>();
            unsafe {
                // Element 0: unsupported VT_HRESULT (causes visit_interfaces to return Err)
                let v0 = VariantInit();
                slots.write(v0);
                let rec0 = &mut *(&mut (*slots).Anonymous.Anonymous as *mut _ as *mut VARIANT_0_0);
                rec0.vt = VT_HRESULT;

                // Element 1: real COM object (VT_UNKNOWN) whose Release MUST stay on owner apartment
                let unk = make_counting_com(&obj.destroyed);
                let v1 = VariantInit();
                slots.add(1).write(v1);
                let rec1 =
                    &mut *(&mut (*slots.add(1)).Anonymous.Anonymous as *mut _ as *mut VARIANT_0_0);
                rec1.vt = VT_UNKNOWN;
                rec1.Anonymous.punkVal = std::mem::ManuallyDrop::new(Some(unk));

                SafeArrayUnaccessData(sa).unwrap();
                *out = sa;
            }
            S_OK
        }

        static MIXED_VTBL: MixedSaVtbl = MixedSaVtbl {
            qi: m_qi,
            addref: m_addref,
            release: m_release,
            get_mixed: m_get_mixed,
        };

        let handle = thread::spawn(|| {
            Python::initialize();
            Python::attach(|py| {
                let mut apt = dynwinrt::com::enter_com_apartment(
                    dynwinrt::com::ApartmentType::SingleThreaded,
                )
                .expect("enter STA")
                .into_explicit();
                crate::runtime::record_shared_apartment_enter(true, false);

                let destroyed = Arc::new(AtomicU32::new(0));
                let raw = Box::into_raw(Box::new(MixedSaObj {
                    vtbl: &MIXED_VTBL,
                    ref_count: AtomicU32::new(1),
                    destroyed: Arc::clone(&destroyed),
                }))
                .cast::<c_void>();
                let fixture =
                    DynComValue::from_com_object(unsafe { IUnknown::from_raw(raw) }).unwrap();

                let table = &crate::runtime::TABLE;
                let iface = dynwinrt::com::register_interface(
                    table,
                    "IMixedSa",
                    IID_MIXED_SA_FIXTURE,
                    dynwinrt::com::InterfaceBase::IUnknown,
                )
                .add_method_at(
                    3,
                    "GetMixed",
                    dynwinrt::com::MethodSignature::new(table)
                        .add_out(dynwinrt::com::Type::safe_array()),
                )
                .unwrap();
                let res = unsafe {
                    iface
                        .method(3)
                        .unwrap()
                        .invoke_values_with_output_kinds(raw, &[])
                }
                .unwrap();
                let dynwinrt::com::Value::SafeArray(sa) = &res[0].0 else {
                    panic!("expected SafeArray");
                };
                // Discovery encounters VT_HRESULT error -> MUST fail closed as COM-bearing!
                assert!(
                    safe_array_has_com_interfaces_off_gil(sa),
                    "safe_array_has_com_interfaces_off_gil must fail closed on visit error"
                );
                assert!(
                    value_has_com_interfaces_off_gil(&res[0].0),
                    "value_has_com_interfaces_off_gil must fail closed on visit error"
                );
                let py_sa = DynComSafeArray::from_core(sa.clone(), true).unwrap();
                assert!(py_sa.inner.has_com_owner());
                drop(res);

                // Apartment drain must release py_sa and destroy the hidden VT_UNKNOWN element!
                assert_eq!(destroyed.load(AtomicOrdering::SeqCst), 0);
                assert!(drain_com_apartment_automation(py).expect("drain automation"));
                assert!(py_sa.is_released());
                assert_eq!(destroyed.load(AtomicOrdering::SeqCst), 1);

                fixture.release_for_test(py).unwrap();
                crate::runtime::record_shared_apartment_leave();
                apt.dispose().expect("dispose STA");
            });
        });
        handle.join().expect("mixed safearray discovery test");
    }

    #[test]
    fn to_list_conversion_failure_rolls_back_all_elements_off_gil() {
        use std::sync::atomic::AtomicI32;

        #[repr(C)]
        struct RollbackCom {
            vtable: *const IUnknown_Vtbl,
            ref_count: AtomicU32,
            gil_on_release: Arc<AtomicI32>,
            destroyed: Arc<AtomicU32>,
        }

        unsafe extern "system" fn rb_qi(
            this: *mut c_void,
            iid: *const GUID,
            out: *mut *mut c_void,
        ) -> HRESULT {
            if out.is_null() {
                return E_POINTER;
            }
            if !iid.is_null() && unsafe { *iid } == IUnknown::IID {
                unsafe {
                    rb_addref(this);
                    *out = this;
                }
                return HRESULT(0);
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }

        unsafe extern "system" fn rb_addref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<RollbackCom>() }
                .ref_count
                .fetch_add(1, AtomicOrdering::SeqCst)
                + 1
        }

        unsafe extern "system" fn rb_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<RollbackCom>() };
            let remaining = obj.ref_count.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if remaining == 0 {
                obj.gil_on_release.store(
                    unsafe { pyo3::ffi::PyGILState_Check() },
                    AtomicOrdering::SeqCst,
                );
                obj.destroyed.fetch_add(1, AtomicOrdering::SeqCst);
                drop(unsafe { Box::from_raw(this.cast::<RollbackCom>()) });
            }
            remaining
        }

        static RB_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
            QueryInterface: rb_qi,
            AddRef: rb_addref,
            Release: rb_release,
        };

        let make_rb = || {
            let gil = Arc::new(AtomicI32::new(-1));
            let destroyed = Arc::new(AtomicU32::new(0));
            let raw = Box::into_raw(Box::new(RollbackCom {
                vtable: &RB_VTBL,
                ref_count: AtomicU32::new(1),
                gil_on_release: Arc::clone(&gil),
                destroyed: Arc::clone(&destroyed),
            }))
            .cast::<c_void>();
            (unsafe { IUnknown::from_raw(raw) }, gil, destroyed)
        };

        let handle = thread::spawn(move || {
            Python::initialize();
            Python::attach(|py| {
                let mut apt = dynwinrt::com::enter_com_apartment(
                    dynwinrt::com::ApartmentType::SingleThreaded,
                )
                .expect("enter STA")
                .into_explicit();
                crate::runtime::record_shared_apartment_enter(true, false);

                let (u0, g0, d0) = make_rb();
                let (u1, g1, d1) = make_rb();
                let (u2, g2, d2) = make_rb();
                let elems = vec![
                    (
                        dynwinrt::com::SafeArrayElementValue::Unknown(Some(u0)),
                        true,
                        Vec::new(),
                    ),
                    (
                        dynwinrt::com::SafeArrayElementValue::Unknown(Some(u1)),
                        true,
                        Vec::new(),
                    ),
                    (
                        dynwinrt::com::SafeArrayElementValue::Unknown(Some(u2)),
                        true,
                        Vec::new(),
                    ),
                ];

                let err = convert_safearray_elements_to_list(py, elems, |py, idx, elem, _, _| {
                    if idx == 1 {
                        // Drop failing element off-GIL and inject mid-list failure
                        detach_native(py, NativeSend(elem), drop);
                        return Err(PyRuntimeError::new_err("injected mid-list failure"));
                    }
                    let dynwinrt::com::SafeArrayElementValue::Unknown(Some(unk)) = elem else {
                        unreachable!();
                    };
                    Ok(Py::new(py, DynComValue::from_com_object(unk)?)?.into_any())
                })
                .err()
                .expect("mid-list failure must propagate");
                assert!(err.is_instance_of::<PyRuntimeError>(py));

                // All 3 COM objects (already converted, failing, and remaining in iter)
                // must be destroyed with GIL detached!
                assert_eq!(d0.load(AtomicOrdering::SeqCst), 1);
                assert_eq!(d1.load(AtomicOrdering::SeqCst), 1);
                assert_eq!(d2.load(AtomicOrdering::SeqCst), 1);
                assert_eq!(g0.load(AtomicOrdering::SeqCst), 0);
                assert_eq!(g1.load(AtomicOrdering::SeqCst), 0);
                assert_eq!(g2.load(AtomicOrdering::SeqCst), 0);

                crate::runtime::record_shared_apartment_leave();
                apt.dispose().expect("dispose STA");
            });
        });
        handle.join().expect("to_list rollback test");
    }

    #[test]
    fn vartype_classification_is_zero_callback_and_dispatch_lease_fails_closed_cross_thread() {
        #[repr(C)]
        struct ProbeCom {
            vtable: *const IUnknown_Vtbl,
            ref_count: AtomicU32,
            addref_calls: Arc<AtomicU32>,
            qi_calls: Arc<AtomicU32>,
        }

        unsafe extern "system" fn p_qi(
            this: *mut c_void,
            iid: *const GUID,
            out: *mut *mut c_void,
        ) -> HRESULT {
            let obj = unsafe { &*this.cast::<ProbeCom>() };
            obj.qi_calls.fetch_add(1, AtomicOrdering::SeqCst);
            if out.is_null() {
                return E_POINTER;
            }
            if !iid.is_null() && unsafe { *iid } == IUnknown::IID {
                unsafe {
                    p_addref(this);
                    *out = this;
                }
                return HRESULT(0);
            }
            unsafe { *out = std::ptr::null_mut() };
            E_NOINTERFACE
        }

        unsafe extern "system" fn p_addref(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<ProbeCom>() };
            obj.addref_calls.fetch_add(1, AtomicOrdering::SeqCst);
            obj.ref_count.fetch_add(1, AtomicOrdering::SeqCst) + 1
        }

        unsafe extern "system" fn p_release(this: *mut c_void) -> u32 {
            let obj = unsafe { &*this.cast::<ProbeCom>() };
            let remaining = obj.ref_count.fetch_sub(1, AtomicOrdering::SeqCst) - 1;
            if remaining == 0 {
                drop(unsafe { Box::from_raw(this.cast::<ProbeCom>()) });
            }
            remaining
        }

        static PROBE_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
            QueryInterface: p_qi,
            AddRef: p_addref,
            Release: p_release,
        };

        let handle = thread::spawn(|| {
            Python::initialize();
            Python::attach(|py| {
                let mut apt = dynwinrt::com::enter_com_apartment(
                    dynwinrt::com::ApartmentType::SingleThreaded,
                )
                .expect("enter STA")
                .into_explicit();
                crate::runtime::record_shared_apartment_enter(true, false);

                let addrefs = Arc::new(AtomicU32::new(0));
                let qis = Arc::new(AtomicU32::new(0));
                let raw = Box::into_raw(Box::new(ProbeCom {
                    vtable: &PROBE_VTBL,
                    ref_count: AtomicU32::new(1),
                    addref_calls: Arc::clone(&addrefs),
                    qi_calls: Arc::clone(&qis),
                }))
                .cast::<c_void>();
                let unk = unsafe { IUnknown::from_raw(raw) };

                let var_unk = dynwinrt::com::VariantValue::from_unknown(Some(&unk));
                let sa_unk = dynwinrt::com::SafeArrayValue::new(
                    dynwinrt::com::SafeArrayElementType::Unknown,
                    vec![dynwinrt::com::SafeArrayBound::new(0, 1).unwrap()],
                    vec![dynwinrt::com::SafeArrayElementValue::Unknown(Some(
                        unk.clone(),
                    ))],
                )
                .unwrap();
                let dp =
                    dynwinrt::com::DispatchParamsValue::new(std::slice::from_ref(&var_unk), &[])
                        .unwrap();
                let pv_scalar = dynwinrt::com::PropVariantValue::from_u32(7);
                let var_scalar = dynwinrt::com::VariantValue::from_i32(42);
                let sa_scalar = dynwinrt::com::SafeArrayValue::new(
                    dynwinrt::com::SafeArrayElementType::I32,
                    vec![dynwinrt::com::SafeArrayBound::new(0, 1).unwrap()],
                    vec![dynwinrt::com::SafeArrayElementValue::I32(99)],
                )
                .unwrap();

                // Reset counters right before classification: classification MUST execute ZERO COM callbacks!
                addrefs.store(0, AtomicOrdering::SeqCst);
                qis.store(0, AtomicOrdering::SeqCst);

                assert!(variant_has_com_interfaces_off_gil(&var_unk));
                assert!(safe_array_has_com_interfaces_off_gil(&sa_unk));
                assert!(dp.may_hold_com_interfaces());
                assert!(!propvariant_has_com_interfaces_off_gil(&pv_scalar));
                assert!(!variant_has_com_interfaces_off_gil(&var_scalar));
                assert!(!safe_array_has_com_interfaces_off_gil(&sa_scalar));
                assert!(value_has_com_interfaces_off_gil(
                    &dynwinrt::com::Value::Variant(var_unk.clone())
                ));
                assert!(value_has_com_interfaces_off_gil(
                    &dynwinrt::com::Value::SafeArray(sa_unk.clone())
                ));
                assert!(value_has_com_interfaces_off_gil(
                    &dynwinrt::com::Value::DispatchParams(dp.clone())
                ));
                assert!(!value_has_com_interfaces_off_gil(
                    &dynwinrt::com::Value::PropVariant(pv_scalar)
                ));

                assert_eq!(
                    addrefs.load(AtomicOrdering::SeqCst),
                    0,
                    "ABI-only classification must never invoke AddRef"
                );
                assert_eq!(
                    qis.load(AtomicOrdering::SeqCst),
                    0,
                    "ABI-only classification must never invoke QueryInterface"
                );

                // Verify dispatch lease allows same-thread reentrant read while failing closed cross-thread!
                let py_sa = DynComSafeArray::from_core(sa_scalar, false).unwrap();
                let (_val, dispatch_lease, _slots) = py_sa.inner.acquire_dispatch("test").unwrap();
                // Same thread can reentrantly acquire shared read!
                let (_val2, shared_lease) = py_sa.inner.acquire_shared("test").unwrap();
                drop(shared_lease);

                let sa_inner = Arc::clone(&py_sa.inner);
                let worker = thread::spawn(move || {
                    Python::attach(|worker_py| {
                        let err = sa_inner
                            .acquire_shared("cross-thread read")
                            .err()
                            .expect("cross-thread read during dispatch must fail closed");
                        assert!(err.is_instance_of::<PyRuntimeError>(worker_py));
                        let err2 = sa_inner
                            .acquire_dispatch("cross-thread dispatch")
                            .err()
                            .expect("cross-thread dispatch must fail closed");
                        assert!(err2.is_instance_of::<PyRuntimeError>(worker_py));
                    });
                });
                py.detach(|| worker.join().unwrap());
                drop(dispatch_lease);

                drop(dp);
                drop(sa_unk);
                drop(var_unk);
                drop(unk);
                crate::runtime::record_shared_apartment_leave();
                apt.dispose().expect("dispose STA");
            });
        });
        handle.join().expect("classification + dispatch lease test");
    }
}
