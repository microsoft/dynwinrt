// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Bounded native one-shot COM completion runtime for Python `asyncio`
//! (`activate_audio_interface_async` and `DynComAsync.activate_audio_interface`).
//!
//! Architecture invariants:
//! - Wraps core `dynwinrt::com::completion::{OneShotPlan, CompletionSignal, NativeSignalSink}`.
//! - NEVER assumes `IAsyncInfo` (`IActivateAudioInterfaceAsyncOperation` does not
//!   implement `IAsyncInfo`).
//! - The free-threaded `CompletionSignal` callback holds ONLY a pointer-free
//!   `Weak<CompletionDispatcher>`, token, and `InFlightCounter` — zero COM
//!   operation pointers and zero strong `Py<PyAny>` references.
//! - `OneShotPlan::collect()` ALWAYS runs on the owning COM apartment / event-loop
//!   thread via `loop.call_soon_threadsafe(...)`, off-GIL (`detach_native`), and
//!   registers the returned `+1` `DynComValue` with the active `ComApartment`.
//! - `ComApartment.close()`, `Future.cancel()`, closed event loops, and `atexit`
//!   cleanly close signals and release native resources without UAF or hanging.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};

use dynwinrt::com::completion::{
    CompletionError, CompletionSignal, NativeSignalSink, OneShotContract, OneShotPlan,
    OwnerOperation, ResultArgument, StartArgument,
};
use pyo3::exceptions::{PyOSError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyString;
use windows::Win32::Foundation::{CO_E_NOTINITIALIZED, RPC_E_WRONG_THREAD};
use windows::core::GUID;

use crate::com_automation::{NativeSend, drop_detached_if_attached};
use crate::com_borrowed::OwnedContextSlot;
use crate::com_input::parse_guid;
use crate::com_value::{ComOwner, DynComValue, drain_foreign_com_drops};
use crate::runtime::{
    ApartmentCategory, SameThreadNative, detach_native, ensure_python_callbacks_open,
    log_unsafe_native_owner_drop, python_gil_usable, run_or_defer_terminal_notification,
    with_python_terminal_callback,
};

const MAX_PENDING: usize = 256;
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

const IID_ACTIVATE_HANDLER: GUID = GUID::from_u128(0x41d949ab_9862_444a_80f6_c261334da5eb);
const IID_ACTIVATE_OPERATION: GUID = GUID::from_u128(0x72a22d78_cde4_431d_b8cc_843a71199b6d);
const IID_AUDIO_CLIENT: GUID = GUID::from_u128(0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2);
const IID_AUDIO_ENDPOINT_VOLUME: GUID = GUID::from_u128(0x5cdf2c82_841e_4546_9722_0cf74078229a);

struct ActiveCompletionEntry {
    token: u64,
    owner_thread: std::thread::ThreadId,
    signal: Weak<CompletionSignal>,
    dispatcher: Weak<CompletionDispatcher>,
}

struct ActiveCompletionRegistry {
    closed: bool,
    entries: Vec<ActiveCompletionEntry>,
}

/// Global pointer-free registry of active completions (no COM pointers and no
/// strong `Py<PyAny>`) synchronized with a monotonic `closed` flag so
/// `activate_audio_interface_async` registration and `shutdown_live_completions` /
/// `close_all_completion_signals` cannot race (eliminating TOCTOU across
/// `loop.create_future()` and detached `plan.start()`).
static ALL_ACTIVE_COMPLETIONS: LazyLock<Mutex<ActiveCompletionRegistry>> = LazyLock::new(|| {
    Mutex::new(ActiveCompletionRegistry {
        closed: false,
        entries: Vec::new(),
    })
});

fn is_completion_registry_closed() -> bool {
    let closed = ALL_ACTIVE_COMPLETIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .closed;
    closed || !crate::runtime::python_callback_available()
}

fn try_register_active_completion(
    token: u64,
    owner_thread: std::thread::ThreadId,
    signal: &Arc<CompletionSignal>,
    dispatcher: &Arc<CompletionDispatcher>,
) -> bool {
    let mut reg = ALL_ACTIVE_COMPLETIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if reg.closed || !crate::runtime::python_callback_available() {
        return false;
    }
    if reg.entries.len() >= 128 {
        reg.entries
            .retain(|entry| entry.signal.strong_count() > 0 || entry.dispatcher.strong_count() > 0);
    }
    reg.entries.push(ActiveCompletionEntry {
        token,
        owner_thread,
        signal: Arc::downgrade(signal),
        dispatcher: Arc::downgrade(dispatcher),
    });
    true
}

/// Close every live native completion signal across all threads during
/// interpreter shutdown (`atexit`). Safe to call from any thread without
/// touching Python refcounts.
pub(crate) fn close_all_completion_signals() {
    let entries = {
        let mut reg = ALL_ACTIVE_COMPLETIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reg.closed = true;
        std::mem::take(&mut reg.entries)
    };
    for entry in entries {
        if let Some(signal) = entry.signal.upgrade() {
            signal.close();
        }
    }
}

// ======================================================================
// Error mapping & strict descriptor parsing
// ======================================================================

fn attach_stage(py: Python<'_>, err: PyErr, stage: &'static str) -> PyErr {
    let _ = err.value(py).setattr("stage", stage);
    err
}

fn map_completion_error(py: Python<'_>, error: CompletionError) -> PyErr {
    let stage = error.stage;
    let err = if let Some(hr) = error.hresult {
        PyOSError::new_err((0, error.message, Option::<String>::None, hr.0))
    } else if matches!(stage, "descriptor" | "input") {
        PyValueError::new_err(error.message)
    } else {
        PyRuntimeError::new_err(error.message)
    };
    attach_stage(py, err, stage)
}

pub(crate) fn canonical_audio_activation_contract() -> OneShotContract {
    OneShotContract {
        library: "MMDevAPI.dll".to_owned(),
        export: "ActivateAudioInterfaceAsync".to_owned(),
        start_arguments: vec![
            StartArgument::Utf16Path,
            StartArgument::RefIid,
            StartArgument::NullPropVariant,
            StartArgument::NativeSignal,
            StartArgument::OwnedOperation,
        ],
        handler_iid: IID_ACTIVATE_HANDLER,
        handler_slot: 3,
        operation_iid: IID_ACTIVATE_OPERATION,
        result_slot: 3,
        result_arguments: vec![
            ResultArgument::HResult,
            ResultArgument::NullableOwnedInterface,
        ],
        allowed_targets: vec![IID_AUDIO_CLIENT, IID_AUDIO_ENDPOINT_VOLUME],
    }
}

fn descriptor_err(py: Python<'_>, message: impl Into<String>) -> PyErr {
    map_completion_error(py, CompletionError::contract("descriptor", message))
}

fn check_allowed_keys(
    py: Python<'_>,
    obj: &serde_json::Map<String, serde_json::Value>,
    allowed: &[&str],
    context: &str,
) -> PyResult<()> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(descriptor_err(
                py,
                format!(
                    "Invalid native completion descriptor ({context}): unexpected field `{key}`"
                ),
            ));
        }
    }
    Ok(())
}

fn require_str_field<'a>(
    py: Python<'_>,
    obj: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> PyResult<&'a str> {
    obj.get(key)
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            descriptor_err(
                py,
                format!("Invalid native completion descriptor: missing string `{key}`"),
            )
        })
}

fn require_usize_field(
    py: Python<'_>,
    obj: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> PyResult<usize> {
    let raw = obj
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| {
            descriptor_err(
                py,
                format!("Invalid native completion descriptor: missing integer `{key}`"),
            )
        })?;
    usize::try_from(raw).map_err(|_| {
        descriptor_err(
            py,
            format!("Invalid native completion descriptor: `{key}` overflows usize"),
        )
    })
}

fn parse_descriptor_guid(py: Python<'_>, text: &str) -> PyResult<GUID> {
    GUID::try_from(text).map_err(|_| descriptor_err(py, "Invalid native completion IID"))
}

pub(crate) fn parse_completion_contract(
    py: Python<'_>,
    descriptor: &str,
) -> PyResult<OneShotContract> {
    let root: serde_json::Value = serde_json::from_str(descriptor).map_err(|err| {
        descriptor_err(py, format!("Invalid native completion descriptor: {err}"))
    })?;
    let Some(obj) = root.as_object() else {
        return Err(descriptor_err(
            py,
            "Invalid native completion descriptor: expected a JSON object",
        ));
    };
    const ROOT_KEYS: [&str; 10] = [
        "version",
        "kind",
        "library",
        "export",
        "calling_convention",
        "has_this",
        "start_parameters",
        "handler",
        "result",
        "allowed_targets",
    ];
    check_allowed_keys(py, obj, &ROOT_KEYS, "root")?;

    let version = obj
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| {
            descriptor_err(
                py,
                "Invalid native completion descriptor: missing integer `version`",
            )
        })?;
    let kind = require_str_field(py, obj, "kind")?;
    let library = require_str_field(py, obj, "library")?;
    let export = require_str_field(py, obj, "export")?;
    let calling_convention = require_str_field(py, obj, "calling_convention")?;
    let has_this = obj
        .get("has_this")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| {
            descriptor_err(
                py,
                "Invalid native completion descriptor: missing boolean `has_this`",
            )
        })?;

    let start_arr = obj
        .get("start_parameters")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            descriptor_err(
                py,
                "Invalid native completion descriptor: missing array `start_parameters`",
            )
        })?;
    let mut start_arguments = Vec::with_capacity(start_arr.len());
    for item in start_arr {
        let name = item.as_str().ok_or_else(|| {
            descriptor_err(
                py,
                "Invalid native completion descriptor: `start_parameters` entries must be strings",
            )
        })?;
        start_arguments.push(match name {
            "utf16-path" => StartArgument::Utf16Path,
            "ref-iid" => StartArgument::RefIid,
            "null-prop-variant" => StartArgument::NullPropVariant,
            "native-signal" => StartArgument::NativeSignal,
            "owned-operation" => StartArgument::OwnedOperation,
            _ => {
                return Err(descriptor_err(
                    py,
                    format!("Unsupported native completion start parameter `{name}`"),
                ));
            }
        });
    }

    let handler_obj = obj
        .get("handler")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            descriptor_err(
                py,
                "Invalid native completion descriptor: missing object `handler`",
            )
        })?;
    check_allowed_keys(
        py,
        handler_obj,
        &["iid", "root", "slot", "input", "return_type"],
        "handler",
    )?;
    let handler_iid = parse_descriptor_guid(py, require_str_field(py, handler_obj, "iid")?)?;
    let handler_root = require_str_field(py, handler_obj, "root")?;
    let handler_slot = require_usize_field(py, handler_obj, "slot")?;
    let handler_input = require_str_field(py, handler_obj, "input")?;
    let handler_return = require_str_field(py, handler_obj, "return_type")?;

    let result_obj = obj
        .get("result")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            descriptor_err(
                py,
                "Invalid native completion descriptor: missing object `result`",
            )
        })?;
    check_allowed_keys(
        py,
        result_obj,
        &["iid", "root", "slot", "outputs", "return_type"],
        "result",
    )?;
    let operation_iid = parse_descriptor_guid(py, require_str_field(py, result_obj, "iid")?)?;
    let result_root = require_str_field(py, result_obj, "root")?;
    let result_slot = require_usize_field(py, result_obj, "slot")?;
    let result_return = require_str_field(py, result_obj, "return_type")?;
    let outputs_arr = result_obj
        .get("outputs")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            descriptor_err(
                py,
                "Invalid native completion descriptor: missing array `result.outputs`",
            )
        })?;
    let mut result_arguments = Vec::with_capacity(outputs_arr.len());
    for item in outputs_arr {
        let name = item.as_str().ok_or_else(|| {
            descriptor_err(
                py,
                "Invalid native completion descriptor: `result.outputs` entries must be strings",
            )
        })?;
        result_arguments.push(match name {
            "hresult" => ResultArgument::HResult,
            "nullable-owned-interface" => ResultArgument::NullableOwnedInterface,
            _ => {
                return Err(descriptor_err(
                    py,
                    format!("Unsupported native completion result parameter `{name}`"),
                ));
            }
        });
    }

    let targets_arr = obj
        .get("allowed_targets")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            descriptor_err(
                py,
                "Invalid native completion descriptor: missing array `allowed_targets`",
            )
        })?;
    let mut allowed_targets = Vec::with_capacity(targets_arr.len());
    for item in targets_arr {
        let text = item.as_str().ok_or_else(|| {
            descriptor_err(
                py,
                "Invalid native completion descriptor: `allowed_targets` entries must be strings",
            )
        })?;
        allowed_targets.push(parse_descriptor_guid(py, text)?);
    }

    if version != 1
        || kind != "audio-activation"
        || calling_convention != "system"
        || has_this
        || handler_root != "IUnknown"
        || handler_input != "borrowed-operation"
        || handler_return != "hresult"
        || result_root != "IUnknown"
        || result_return != "hresult"
    {
        return Err(descriptor_err(
            py,
            "Unsupported native completion descriptor",
        ));
    }

    Ok(OneShotContract {
        library: library.to_owned(),
        export: export.to_owned(),
        start_arguments,
        handler_iid,
        handler_slot,
        operation_iid,
        result_slot,
        result_arguments,
        allowed_targets,
    })
}

// ======================================================================
// Owner-thread pending completion table & asyncio dispatcher
// ======================================================================

/// Pure native owner-thread completion state (contains `!Send` `OneShotPlan` and
/// `OwnerOperation`). Passed synchronously through `detach_native` on the
/// verified owning OS thread only.
struct NativeCompletionPayload {
    operation: OwnerOperation,
    _handler: NativeSignalSink,
    plan: OneShotPlan,
}

// Safety: never sent across OS threads; only moves synchronously across
// `detach_native` on the verified owning apartment thread.
unsafe impl SameThreadNative for NativeCompletionPayload {}

struct SameThreadPlan(OneShotPlan);

// Safety: created and consumed synchronously on the same owning apartment thread.
unsafe impl SameThreadNative for SameThreadPlan {}

struct CompletionDispatcher {
    event_loop: Py<PyAny>,
    dispatch_callback: Py<PyAny>,
    active: AtomicBool,
}

struct PendingCompletion {
    owner: ComOwner,
    future: Py<PyAny>,
    event_loop: Py<PyAny>,
    dispatcher: Arc<CompletionDispatcher>,
    signal: Arc<CompletionSignal>,
    native: Option<NativeCompletionPayload>,
    target: GUID,
}

impl PendingCompletion {
    fn disarm(&self) {
        self.dispatcher.active.store(false, Ordering::Release);
        self.signal.close();
    }

    fn release_native_with_py(&mut self, py: Python<'_>) {
        let Some(native) = self.native.take() else {
            return;
        };
        if self.owner == ComOwner::current() {
            detach_native(py, native, drop);
        } else {
            std::mem::forget(native);
            log_unsafe_native_owner_drop();
        }
    }

    fn release_native_for_drop(&mut self) {
        let Some(native) = self.native.take() else {
            return;
        };
        if self.owner == ComOwner::current() {
            drop_detached_if_attached(native);
        } else {
            std::mem::forget(native);
            log_unsafe_native_owner_drop();
        }
    }
}

enum OwnerRecord {
    Starting,
    Pending(Box<PendingCompletion>),
    Collecting,
}

struct OwnerCompletions {
    records: HashMap<u64, OwnerRecord>,
}

impl OwnerCompletions {
    fn new() -> Self {
        Self {
            records: HashMap::new(),
        }
    }
}

impl Drop for OwnerCompletions {
    fn drop(&mut self) {
        let entries: Vec<OwnerRecord> = self.records.drain().map(|(_, v)| v).collect();
        let gil_usable = python_gil_usable();
        for record in entries {
            if let OwnerRecord::Pending(mut pending) = record {
                pending.disarm();
                if gil_usable {
                    pending.release_native_for_drop();
                    drop(pending);
                } else {
                    // During thread TLS teardown or interpreter finalization,
                    // never drop Py<PyAny> without the GIL or call COM Release
                    // on a dead apartment.
                    std::mem::forget(pending);
                    log_unsafe_native_owner_drop();
                }
            }
        }
    }
}

thread_local! {
    static OWNER_COMPLETIONS: RefCell<OwnerCompletions> = RefCell::new(OwnerCompletions::new());
}

struct StartReservation {
    token: u64,
    armed: bool,
}

impl StartReservation {
    fn reserve(py: Python<'_>, token: u64) -> PyResult<Self> {
        OWNER_COMPLETIONS
            .try_with(|cell| {
                let mut table = cell.try_borrow_mut().map_err(|_| {
                    PyRuntimeError::new_err(
                        "Native COM completion registry is already borrowed on this thread",
                    )
                })?;
                if table.records.len() >= MAX_PENDING {
                    return Err(map_completion_error(
                        py,
                        CompletionError::contract(
                            "dispatch",
                            "Native COM completion limit (256) reached",
                        ),
                    ));
                }
                table.records.insert(token, OwnerRecord::Starting);
                Ok(Self { token, armed: true })
            })
            .map_err(|_| {
                PyRuntimeError::new_err(
                    "Native COM completion registry is unavailable during thread teardown",
                )
            })?
    }

    fn publish(mut self, py: Python<'_>, pending: PendingCompletion) -> PyResult<()> {
        let mut pending = Some(pending);
        let published = OWNER_COMPLETIONS
            .try_with(|cell| {
                if let Ok(mut table) = cell.try_borrow_mut()
                    && let Some(slot @ OwnerRecord::Starting) = table.records.get_mut(&self.token)
                {
                    *slot = OwnerRecord::Pending(Box::new(
                        pending.take().expect("unpublished completion"),
                    ));
                    return true;
                }
                false
            })
            .unwrap_or(false);
        if !published {
            if let Some(mut abandoned) = pending {
                abandoned.disarm();
                abandoned.release_native_with_py(py);
            }
            return Err(map_completion_error(
                py,
                CompletionError::contract(
                    "dispatch",
                    "Native COM completion environment closed during start",
                ),
            ));
        }
        self.armed = false;
        Ok(())
    }
}

impl Drop for StartReservation {
    fn drop(&mut self) {
        if self.armed {
            let _ = OWNER_COMPLETIONS.try_with(|cell| {
                if let Ok(mut table) = cell.try_borrow_mut()
                    && matches!(table.records.get(&self.token), Some(OwnerRecord::Starting))
                {
                    table.records.remove(&self.token);
                }
            });
        }
    }
}

struct CollectingGuard {
    token: u64,
}

impl Drop for CollectingGuard {
    fn drop(&mut self) {
        let _ = OWNER_COMPLETIONS.try_with(|cell| {
            if let Ok(mut table) = cell.try_borrow_mut()
                && matches!(
                    table.records.get(&self.token),
                    Some(OwnerRecord::Collecting)
                )
            {
                table.records.remove(&self.token);
            }
        });
    }
}

fn schedule_dispatch(
    py: Python<'_>,
    dispatcher: &CompletionDispatcher,
    token: u64,
) -> PyResult<()> {
    let closed: bool = dispatcher
        .event_loop
        .call_method0(py, "is_closed")?
        .extract(py)?;
    if closed {
        return Ok(());
    }
    match dispatcher.event_loop.call_method1(
        py,
        "call_soon_threadsafe",
        (dispatcher.dispatch_callback.clone_ref(py), token),
    ) {
        Ok(_) => Ok(()),
        Err(err) if err.is_instance_of::<PyRuntimeError>(py) => Ok(()),
        Err(err) => Err(err),
    }
}

/// Prune any pending records on the current thread whose `asyncio.Future` is
/// already done/cancelled or whose `asyncio` event loop has closed.
fn prune_stale_owner_completions(py: Python<'_>) {
    let candidates: Vec<(u64, Py<PyAny>, Py<PyAny>)> = OWNER_COMPLETIONS
        .try_with(|cell| {
            let Ok(table) = cell.try_borrow() else {
                return Vec::new();
            };
            table
                .records
                .iter()
                .filter_map(|(&token, record)| match record {
                    OwnerRecord::Pending(pending) => Some((
                        token,
                        pending.future.clone_ref(py),
                        pending.event_loop.clone_ref(py),
                    )),
                    OwnerRecord::Starting | OwnerRecord::Collecting => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let mut stale_tokens = Vec::new();
    for (token, future, event_loop) in candidates {
        let fut_done = future
            .call_method0(py, "done")
            .and_then(|v| v.extract::<bool>(py))
            .unwrap_or(true);
        let loop_closed = event_loop
            .call_method0(py, "is_closed")
            .and_then(|v| v.extract::<bool>(py))
            .unwrap_or(true);
        if fut_done || loop_closed {
            stale_tokens.push(token);
        }
    }

    for token in stale_tokens {
        let taken = OWNER_COMPLETIONS
            .try_with(|cell| {
                let Ok(mut table) = cell.try_borrow_mut() else {
                    return None;
                };
                match table.records.get(&token) {
                    Some(OwnerRecord::Pending(_)) => match table.records.remove(&token) {
                        Some(OwnerRecord::Pending(pending)) => Some(pending),
                        _ => None,
                    },
                    _ => None,
                }
            })
            .ok()
            .flatten();
        if let Some(mut pending) = taken {
            pending.disarm();
            pending.release_native_with_py(py);
            drop(pending);
        }
    }
}

pub(crate) fn has_pending_apartment_completions() -> bool {
    OWNER_COMPLETIONS
        .try_with(|cell| {
            cell.try_borrow()
                .is_ok_and(|table| !table.records.is_empty())
        })
        .unwrap_or(false)
}

/// Drain every pending native COM completion on the current thread before
/// `CoUninitialize()` runs. Fails closed if a start or collection call is
/// actively in flight on this thread.
pub(crate) fn drain_com_apartment_completions(py: Python<'_>) -> PyResult<bool> {
    let pending_list = OWNER_COMPLETIONS
        .try_with(|cell| {
            let mut table = cell.try_borrow_mut().map_err(|_| {
                PyRuntimeError::new_err(
                    "Native COM completion registry is already borrowed on this thread",
                )
            })?;
            for record in table.records.values() {
                if matches!(record, OwnerRecord::Starting | OwnerRecord::Collecting) {
                    return Err(PyRuntimeError::new_err(
                        "Cannot close ComApartment while a native COM completion start or collection is in flight on this thread",
                    ));
                }
            }
            if table.records.is_empty() {
                return Ok(Vec::new());
            }
            let mut drained = Vec::with_capacity(table.records.len());
            for (_, record) in table.records.drain() {
                if let OwnerRecord::Pending(pending) = record {
                    drained.push(pending);
                }
            }
            Ok(drained)
        })
        .map_err(|_| {
            PyRuntimeError::new_err(
                "Native COM completion registry is unavailable during thread teardown",
            )
        })??;

    if pending_list.is_empty() {
        return Ok(false);
    }

    for mut pending in pending_list {
        pending.disarm();
        pending.release_native_with_py(py);
        let fut_done = pending
            .future
            .call_method0(py, "done")
            .and_then(|v| v.extract::<bool>(py))
            .unwrap_or(true);
        if !fut_done {
            let err = map_completion_error(
                py,
                CompletionError::contract(
                    "dispatch",
                    "COM apartment closed before native completion delivered",
                ),
            );
            let _ = pending
                .future
                .call_method1(py, "set_exception", (err.value(py),));
        }
        drop(pending);
    }
    Ok(true)
}

fn reject_pending_for_shutdown(py: Python<'_>, mut pending: Box<PendingCompletion>) {
    pending.disarm();
    pending.release_native_with_py(py);
    let fut_done = pending
        .future
        .call_method0(py, "done")
        .and_then(|v| v.extract::<bool>(py))
        .unwrap_or(true);
    if !fut_done {
        let err = map_completion_error(
            py,
            CompletionError::contract(
                "dispatch",
                "Python callbacks were shut down before native completion delivered",
            ),
        );
        let _ = pending
            .future
            .call_method1(py, "set_exception", (err.value(py),));
    }
    drop(pending);
}

#[pyfunction]
pub(crate) fn _abort_com_completion_for_shutdown(py: Python<'_>, token: u64) -> PyResult<()> {
    drain_foreign_com_drops(Some(py));
    let taken = OWNER_COMPLETIONS
        .try_with(|cell| {
            let Ok(mut table) = cell.try_borrow_mut() else {
                return None;
            };
            match table.records.get(&token) {
                Some(OwnerRecord::Pending(_)) => match table.records.remove(&token) {
                    Some(OwnerRecord::Pending(pending)) => Some(pending),
                    _ => None,
                },
                _ => None,
            }
        })
        .ok()
        .flatten();
    if let Some(pending) = taken {
        reject_pending_for_shutdown(py, pending);
    }
    Ok(())
}

/// Live explicit shutdown handler for `shutdown_python_callbacks(py)`: closes
/// all active signals, immediately settles and cleans up current-thread pending
/// `asyncio.Future`s, and schedules owner-thread settlement onto any other
/// thread's open `asyncio` event loop so no live Future is ever stranded pending.
pub(crate) fn shutdown_live_completions(py: Python<'_>) {
    let entries = {
        let mut reg = ALL_ACTIVE_COMPLETIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reg.closed = true;
        std::mem::take(&mut reg.entries)
    };
    let current_thread = std::thread::current().id();
    let abort_cb = wrap_pyfunction!(_abort_com_completion_for_shutdown, py)
        .ok()
        .map(|cb| cb.into_any().unbind());

    for entry in entries {
        if let Some(signal) = entry.signal.upgrade() {
            signal.close();
        }
        if let Some(dispatcher) = entry.dispatcher.upgrade() {
            dispatcher.active.store(false, Ordering::Release);
            if entry.owner_thread != current_thread
                && let Some(ref cb) = abort_cb
            {
                let closed = dispatcher
                    .event_loop
                    .call_method0(py, "is_closed")
                    .and_then(|v| v.extract::<bool>(py))
                    .unwrap_or(true);
                if !closed {
                    let _ = dispatcher.event_loop.call_method1(
                        py,
                        "call_soon_threadsafe",
                        (cb.clone_ref(py), entry.token),
                    );
                }
            }
            drop(dispatcher);
        }
    }

    let pending_list: Vec<Box<PendingCompletion>> = OWNER_COMPLETIONS
        .try_with(|cell| {
            let Ok(mut table) = cell.try_borrow_mut() else {
                return Vec::new();
            };
            let keys: Vec<u64> = table
                .records
                .iter()
                .filter_map(|(&token, record)| {
                    matches!(record, OwnerRecord::Pending(_)).then_some(token)
                })
                .collect();
            let mut out = Vec::with_capacity(keys.len());
            for token in keys {
                if let Some(OwnerRecord::Pending(pending)) = table.records.remove(&token) {
                    out.push(pending);
                }
            }
            out
        })
        .unwrap_or_default();

    for pending in pending_list {
        reject_pending_for_shutdown(py, pending);
    }
}

/// Best-effort shutdown drain for `atexit` (`_dynwinrt_close_callback_gate`).
pub(crate) fn drain_current_thread_completions_for_atexit(py: Python<'_>) {
    close_all_completion_signals();
    let pending_list: Vec<Box<PendingCompletion>> = OWNER_COMPLETIONS
        .try_with(|cell| {
            let Ok(mut table) = cell.try_borrow_mut() else {
                return Vec::new();
            };
            let keys: Vec<u64> = table
                .records
                .iter()
                .filter_map(|(&token, record)| {
                    matches!(record, OwnerRecord::Pending(_)).then_some(token)
                })
                .collect();
            let mut out = Vec::with_capacity(keys.len());
            for token in keys {
                if let Some(OwnerRecord::Pending(pending)) = table.records.remove(&token) {
                    out.push(pending);
                }
            }
            out
        })
        .unwrap_or_default();

    for mut pending in pending_list {
        pending.disarm();
        pending.release_native_with_py(py);
        drop(pending);
    }
}

#[pyfunction]
pub(crate) fn _dispatch_com_completion(py: Python<'_>, token: u64) -> PyResult<()> {
    drain_foreign_com_drops(Some(py));
    let pending = OWNER_COMPLETIONS
        .try_with(|cell| {
            let Ok(mut table) = cell.try_borrow_mut() else {
                return None;
            };
            let slot = table.records.get_mut(&token)?;
            if !matches!(slot, OwnerRecord::Pending(_)) {
                return None;
            }
            match std::mem::replace(slot, OwnerRecord::Collecting) {
                OwnerRecord::Pending(pending) => Some(pending),
                _ => None,
            }
        })
        .ok()
        .flatten();

    let Some(mut pending) = pending else {
        return Ok(());
    };
    let collecting_guard = CollectingGuard { token };

    pending.disarm();

    let fut_done = pending
        .future
        .call_method0(py, "done")
        .and_then(|v| v.extract::<bool>(py))
        .unwrap_or(true);

    if pending.owner != ComOwner::current() {
        if let Some(native) = pending.native.take() {
            std::mem::forget(native);
            log_unsafe_native_owner_drop();
        }
        drop(collecting_guard);
        if !fut_done {
            let err =
                map_completion_error(py, CompletionError::native("apartment", RPC_E_WRONG_THREAD));
            let _ = pending
                .future
                .call_method1(py, "set_exception", (err.value(py),));
        }
        return Ok(());
    }

    if fut_done {
        pending.release_native_with_py(py);
        drop(collecting_guard);
        return Ok(());
    }

    let Some(native) = pending.native.take() else {
        drop(collecting_guard);
        return Ok(());
    };
    let target = pending.target;
    let owner = pending.owner;

    // Run `OneShotPlan::collect`, canonical context slot binding, and native
    // operation/handler/plan teardown strictly off-GIL on the owner thread.
    let collected = detach_native(py, native, move |native| {
        let res = native.plan.collect(&native.operation, target).map(|obj| {
            let slot = OwnedContextSlot::for_object_off_gil(&obj, owner);
            NativeSend((obj, slot))
        });
        drop(native);
        res
    });
    // Native collection and teardown are complete; clear Collecting before
    // settling the Future so synchronous callbacks never observe an in-flight state.
    drop(collecting_guard);

    let fut_done_after = pending
        .future
        .call_method0(py, "done")
        .and_then(|v| v.extract::<bool>(py))
        .unwrap_or(true);

    match collected {
        Ok(NativeSend((object, slot))) => {
            if fut_done_after {
                detach_native(py, NativeSend((object, slot)), drop);
                return Ok(());
            }
            match DynComValue::from_com_object_with_slot(object, slot) {
                Ok(com_val) => {
                    let py_val = Py::new(py, com_val)?;
                    if pending
                        .future
                        .call_method1(py, "set_result", (py_val.clone_ref(py),))
                        .is_err()
                    {
                        let _ = py_val.bind(py).get().inner.release_detached(py);
                    }
                }
                Err(py_err) => {
                    let _ = pending
                        .future
                        .call_method1(py, "set_exception", (py_err.value(py),));
                }
            }
        }
        Err(completion_error) => {
            if !fut_done_after {
                let py_err = map_completion_error(py, completion_error);
                let _ = pending
                    .future
                    .call_method1(py, "set_exception", (py_err.value(py),));
            }
        }
    }
    Ok(())
}

#[pyclass(frozen, module = "dynwinrt.dynwinrt._com")]
struct ComCompletionDoneCallback {
    token: u64,
}

#[pymethods]
impl ComCompletionDoneCallback {
    fn __call__(&self, py: Python<'_>, future: &Bound<'_, PyAny>) -> PyResult<()> {
        // Only clean up if the Future became done/cancelled while still Pending
        // (normal dispatch removes the record before calling set_result/set_exception).
        let is_done: bool = future.call_method0("done")?.extract()?;
        if !is_done {
            return Ok(());
        }
        let taken = OWNER_COMPLETIONS
            .try_with(|cell| {
                let Ok(mut table) = cell.try_borrow_mut() else {
                    return None;
                };
                match table.records.get(&self.token) {
                    Some(OwnerRecord::Pending(_)) => match table.records.remove(&self.token) {
                        Some(OwnerRecord::Pending(pending)) => Some(pending),
                        _ => None,
                    },
                    _ => None,
                }
            })
            .ok()
            .flatten();
        if let Some(mut pending) = taken {
            pending.disarm();
            pending.release_native_with_py(py);
            drop(pending);
        }
        Ok(())
    }
}

fn require_device_path<'py>(py: Python<'py>, value: &Bound<'py, PyAny>) -> PyResult<String> {
    let Ok(text) = value.cast::<PyString>() else {
        return Err(PyTypeError::new_err(format!(
            "device_interface_path must be a str, not {}",
            value.get_type().name()?
        )));
    };
    let s = text.to_str()?;
    if s.contains('\0') {
        return Err(map_completion_error(
            py,
            CompletionError::contract("input", "Device interface path contains NUL"),
        ));
    }
    Ok(s.to_owned())
}

fn start_with_plan(
    py: Python<'_>,
    plan: OneShotPlan,
    path: String,
    target: GUID,
) -> PyResult<Py<PyAny>> {
    drain_foreign_com_drops(Some(py));
    if dynwinrt::com::borrowed::callbacks_suppressed() {
        detach_native(py, SameThreadPlan(plan), drop);
        return Err(map_completion_error(
            py,
            CompletionError::contract(
                "dispatch",
                "Cannot start a native COM completion during a borrowed-copy transaction",
            ),
        ));
    }
    ensure_python_callbacks_open()?;

    let event_loop = py.import("asyncio")?.call_method0("get_running_loop")?;
    let owner = ComOwner::current();
    if owner.apartment == ApartmentCategory::Uninitialized {
        detach_native(py, SameThreadPlan(plan), drop);
        return Err(map_completion_error(
            py,
            CompletionError::native("apartment", CO_E_NOTINITIALIZED),
        ));
    }

    prune_stale_owner_completions(py);

    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    let reservation = match StartReservation::reserve(py, token) {
        Ok(res) => res,
        Err(err) => {
            detach_native(py, SameThreadPlan(plan), drop);
            return Err(err);
        }
    };

    let future = match event_loop.call_method0("create_future") {
        Ok(fut) => fut,
        Err(err) => {
            detach_native(py, SameThreadPlan(plan), drop);
            return Err(err);
        }
    };

    if let Err(err) =
        future.call_method1("add_done_callback", (ComCompletionDoneCallback { token },))
    {
        detach_native(py, SameThreadPlan(plan), drop);
        return Err(err);
    }

    let dispatch_callback = match wrap_pyfunction!(_dispatch_com_completion, py) {
        Ok(cb) => cb.into_any().unbind(),
        Err(err) => {
            detach_native(py, SameThreadPlan(plan), drop);
            return Err(err);
        }
    };

    let dispatcher = Arc::new(CompletionDispatcher {
        event_loop: event_loop.clone().unbind(),
        dispatch_callback,
        active: AtomicBool::new(true),
    });
    let weak_dispatcher = Arc::downgrade(&dispatcher);

    let signal = CompletionSignal::new(move || {
        let _ = dynwinrt::diagnostics::catch_ffi_unwind(|| {
            if weak_dispatcher.strong_count() == 0 {
                return;
            }
            let weak_dispatcher = Weak::clone(&weak_dispatcher);
            run_or_defer_terminal_notification(move || {
                if weak_dispatcher.strong_count() == 0 {
                    return;
                }
                let _ = with_python_terminal_callback(|py| {
                    let Some(dispatcher) = weak_dispatcher.upgrade() else {
                        return;
                    };
                    if !dispatcher.active.load(Ordering::Acquire) {
                        drop(dispatcher);
                        return;
                    }
                    let _ = schedule_dispatch(py, &dispatcher, token);
                    drop(dispatcher);
                });
            });
        });
    });

    // Atomically verify shutdown has not begun and register under the same
    // mutex that `shutdown_live_completions` drains (eliminating TOCTOU across
    // `create_future()` / `add_done_callback()`).
    if !try_register_active_completion(token, owner.thread, &signal, &dispatcher) {
        dispatcher.active.store(false, Ordering::Release);
        signal.close();
        detach_native(py, SameThreadPlan(plan), drop);
        return Err(map_completion_error(
            py,
            CompletionError::contract(
                "dispatch",
                "Python callbacks have been shut down; register completions before shutdown_python_callbacks()",
            ),
        ));
    }
    #[cfg(feature = "test-hooks")]
    test_hooks::observe_signal(Arc::downgrade(&signal));

    // Create the FTM signal sink and invoke ActivateAudioInterfaceAsync off-GIL
    // on the owning COM apartment thread.
    let started = detach_native(
        py,
        (
            SameThreadPlan(plan),
            NativeSend((path, Arc::clone(&signal))),
        ),
        move |(SameThreadPlan(plan), NativeSend((path, signal)))| {
            let result = plan.create_signal_sink(signal).and_then(|handler| {
                plan.start(&path, target, &handler)
                    .map(|operation| (handler, operation))
            });
            match result {
                Ok((handler, operation)) => Ok(NativeCompletionPayload {
                    operation,
                    _handler: handler,
                    plan,
                }),
                Err(error) => {
                    drop(plan);
                    Err(error)
                }
            }
        },
    );

    let native = match started {
        Ok(native) => native,
        Err(error) => {
            dispatcher.active.store(false, Ordering::Release);
            signal.close();
            return Err(map_completion_error(py, error));
        }
    };

    // If shutdown ran while detached inside `plan.start()`, abort cleanly without
    // publishing a dead pending record.
    if is_completion_registry_closed() || !dispatcher.active.load(Ordering::Acquire) {
        dispatcher.active.store(false, Ordering::Release);
        signal.close();
        detach_native(py, native, drop);
        return Err(map_completion_error(
            py,
            CompletionError::contract(
                "dispatch",
                "Python callbacks were shut down during native completion start",
            ),
        ));
    }

    let pending = PendingCompletion {
        owner,
        future: future.clone().unbind(),
        event_loop: event_loop.unbind(),
        dispatcher: Arc::clone(&dispatcher),
        signal: Arc::clone(&signal),
        native: Some(native),
        target,
    };

    reservation.publish(py, pending)?;

    // Re-check after publishing so a concurrent free-threaded shutdown that raced
    // between the pre-publish check and `reservation.publish()` cannot strand
    // `pending` in `OWNER_COMPLETIONS`.
    if is_completion_registry_closed() || !dispatcher.active.load(Ordering::Acquire) {
        let taken = OWNER_COMPLETIONS
            .try_with(|cell| {
                let Ok(mut table) = cell.try_borrow_mut() else {
                    return None;
                };
                match table.records.get(&token) {
                    Some(OwnerRecord::Pending(_)) => match table.records.remove(&token) {
                        Some(OwnerRecord::Pending(pending)) => Some(pending),
                        _ => None,
                    },
                    _ => None,
                }
            })
            .ok()
            .flatten();
        if let Some(mut abandoned) = taken {
            abandoned.disarm();
            abandoned.release_native_with_py(py);
            drop(abandoned);
        }
        return Err(map_completion_error(
            py,
            CompletionError::contract(
                "dispatch",
                "Python callbacks were shut down during native completion start",
            ),
        ));
    }

    signal.publish();
    Ok(future.unbind())
}

fn prepare_plan_for_contract(py: Python<'_>, contract: OneShotContract) -> PyResult<OneShotPlan> {
    #[cfg(feature = "test-hooks")]
    let prepared = detach_native(py, NativeSend(contract), |NativeSend(contract)| {
        test_hooks::prepare_plan(contract).map(SameThreadPlan)
    });
    #[cfg(not(feature = "test-hooks"))]
    let prepared = detach_native(py, NativeSend(contract), |NativeSend(contract)| {
        OneShotPlan::prepare(contract).map(SameThreadPlan)
    });
    prepared
        .map(|SameThreadPlan(plan)| plan)
        .map_err(|err| map_completion_error(py, err))
}

// ======================================================================
// Public Python surface (`dynwinrt.com` and `dynwinrt.com.unsafe`)
// ======================================================================

/// Activate a WASAPI audio interface asynchronously via `MMDevAPI.dll!ActivateAudioInterfaceAsync`
/// on the caller's COM apartment and running `asyncio` event loop.
///
/// Allowed targets: `IAudioClient` (`1cb9ad4c-dbfa-4c32-b178-c2f568a703b2`) and
/// `IAudioEndpointVolume` (`5cdf2c82-841e-4546-9722-0cf74078229a`).
/// Returns an `asyncio.Future[DynComValue]` whose result is collected on the
/// owning apartment thread and registered with any active `ComApartment`.
#[pyfunction]
pub(crate) fn activate_audio_interface_async(
    py: Python<'_>,
    device_interface_path: &Bound<'_, PyAny>,
    interface_iid: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let path = require_device_path(py, device_interface_path)?;
    let target = parse_guid(interface_iid, "interface_iid")?;
    let plan = prepare_plan_for_contract(py, canonical_audio_activation_contract())?;
    start_with_plan(py, plan, path, target)
}

/// Low-level descriptor-driven native one-shot COM completion facade
/// (`dynwinrt.com.unsafe.DynComAsync`).
#[pyclass(frozen, module = "dynwinrt.com.unsafe")]
pub struct DynComAsync;

#[pymethods]
impl DynComAsync {
    #[staticmethod]
    fn activate_audio_interface(
        py: Python<'_>,
        descriptor: &str,
        device_interface_path: &Bound<'_, PyAny>,
        interface_iid: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let contract = parse_completion_contract(py, descriptor)?;
        let path = require_device_path(py, device_interface_path)?;
        let target = parse_guid(interface_iid, "interface_iid")?;
        let plan = prepare_plan_for_contract(py, contract)?;
        start_with_plan(py, plan, path, target)
    }
}

// ======================================================================
// Test-hooks-only fake ActivateAudioInterfaceAsync export (parity with JS)
// Strictly absent from production `.pyd` builds!
// ======================================================================

#[cfg(feature = "test-hooks")]
pub(crate) mod test_hooks {
    use super::*;
    use pyo3::types::PyDict;
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::{AtomicI32, AtomicU32};
    use std::thread;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{
        E_ACCESSDENIED, E_FAIL, E_NOINTERFACE, E_NOTIMPL, E_POINTER, HANDLE,
    };
    use windows::Win32::Media::Audio::Endpoints::{
        IAudioEndpointVolume, IAudioEndpointVolume_Vtbl,
    };
    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE, IActivateAudioInterfaceAsyncOperation,
        IActivateAudioInterfaceAsyncOperation_Vtbl, IActivateAudioInterfaceCompletionHandler,
        IAudioClient, IAudioClient_Vtbl, WAVEFORMATEX,
    };
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{
        COINIT_MULTITHREADED, CoCreateFreeThreadedMarshaler, CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::core::{AgileReference, BOOL, HRESULT, IUnknown, IUnknown_Vtbl, Interface as _};

    const IID_AGILE: GUID = GUID::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);
    const IID_MARSHAL: GUID = GUID::from_u128(0x00000003_0000_0000_c000_000000000046);

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Mta,
        Early,
        Duplicate,
        StartFailure,
        EarlyStartFailure,
        StartNull,
        OuterFailure,
        OuterFailureWritten,
        InnerFailure,
        InnerFailureWritten,
        NullResult,
        ProjectionFailure,
        Held,
        PauseInput,
    }

    #[derive(Default)]
    struct Stats {
        start_calls: AtomicU32,
        validated_arguments: AtomicU32,
        signal_qi_checks: AtomicU32,
        operation_created: AtomicU32,
        operation_dropped: AtomicU32,
        result_calls: AtomicU32,
        result_created: AtomicU32,
        result_dropped: AtomicU32,
        wrong_thread: AtomicU32,
        callbacks: AtomicU32,
        mta_callbacks: AtomicU32,
        callback_errors: AtomicU32,
        callback_hresult: AtomicI32,
        marshaling_errors: AtomicU32,
        callback_entered: AtomicBool,
        release_input: AtomicBool,
        inside_callback: AtomicBool,
        signals: Mutex<Vec<Weak<CompletionSignal>>>,
    }

    thread_local! {
        static CONFIG: RefCell<Option<(Mode, Arc<Stats>)>> = const { RefCell::new(None) };
    }
    static LAST_STATS: LazyLock<Mutex<Arc<Stats>>> =
        LazyLock::new(|| Mutex::new(Arc::new(Stats::default())));
    static HELD: LazyLock<Mutex<Vec<CallbackJob>>> = LazyLock::new(|| Mutex::new(Vec::new()));

    pub(crate) fn prepare_plan(contract: OneShotContract) -> Result<OneShotPlan, CompletionError> {
        if CONFIG.with(|config| config.borrow().is_some()) {
            unsafe {
                OneShotPlan::with_test_export(contract, fake_start as *const () as *mut c_void)
            }
        } else {
            OneShotPlan::prepare(contract)
        }
    }

    pub(crate) fn observe_signal(signal: Weak<CompletionSignal>) {
        CONFIG.with(|config| {
            if let Some((_, stats)) = &*config.borrow() {
                stats
                    .signals
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(signal);
            }
        });
    }

    fn pending_count_current_thread() -> usize {
        OWNER_COMPLETIONS
            .try_with(|cell| cell.try_borrow().map_or(0, |t| t.records.len()))
            .unwrap_or(0)
    }

    #[pyfunction]
    #[pyo3(signature = (mode = None))]
    pub(crate) fn _test_com_completion_configure(mode: Option<&str>) -> PyResult<()> {
        let Some(mode) = mode else {
            CONFIG.with(|config| config.borrow_mut().take());
            return Ok(());
        };
        let mode = match mode {
            "mta" => Mode::Mta,
            "early" => Mode::Early,
            "duplicate" => Mode::Duplicate,
            "start-failure" => Mode::StartFailure,
            "early-start-failure" => Mode::EarlyStartFailure,
            "start-null" => Mode::StartNull,
            "outer-failure" => Mode::OuterFailure,
            "outer-failure-written" => Mode::OuterFailureWritten,
            "inner-failure" => Mode::InnerFailure,
            "inner-failure-written" => Mode::InnerFailureWritten,
            "null-result" => Mode::NullResult,
            "projection-failure" => Mode::ProjectionFailure,
            "held" => Mode::Held,
            "pause-input" => Mode::PauseInput,
            _ => {
                return Err(PyValueError::new_err(format!(
                    "Unknown native completion fake mode: {mode:?}"
                )));
            }
        };
        let stats = Arc::new(Stats::default());
        *LAST_STATS.lock().unwrap_or_else(|e| e.into_inner()) = Arc::clone(&stats);
        CONFIG.with(|config| *config.borrow_mut() = Some((mode, stats)));
        Ok(())
    }

    #[pyfunction]
    pub(crate) fn _test_com_completion_stats<'py>(py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let stats = LAST_STATS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let signals_live = stats
            .signals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|signal| signal.strong_count() != 0)
            .count() as u32;
        let dict = PyDict::new(py);
        dict.set_item("start_calls", stats.start_calls.load(Ordering::SeqCst))?;
        dict.set_item(
            "validated_arguments",
            stats.validated_arguments.load(Ordering::SeqCst),
        )?;
        dict.set_item(
            "signal_qi_checks",
            stats.signal_qi_checks.load(Ordering::SeqCst),
        )?;
        dict.set_item(
            "operation_created",
            stats.operation_created.load(Ordering::SeqCst),
        )?;
        dict.set_item(
            "operation_dropped",
            stats.operation_dropped.load(Ordering::SeqCst),
        )?;
        dict.set_item("result_calls", stats.result_calls.load(Ordering::SeqCst))?;
        dict.set_item(
            "result_created",
            stats.result_created.load(Ordering::SeqCst),
        )?;
        dict.set_item(
            "result_dropped",
            stats.result_dropped.load(Ordering::SeqCst),
        )?;
        dict.set_item("wrong_thread", stats.wrong_thread.load(Ordering::SeqCst))?;
        dict.set_item("callbacks", stats.callbacks.load(Ordering::SeqCst))?;
        dict.set_item("mta_callbacks", stats.mta_callbacks.load(Ordering::SeqCst))?;
        dict.set_item(
            "callback_errors",
            stats.callback_errors.load(Ordering::SeqCst),
        )?;
        dict.set_item(
            "callback_hresult",
            stats.callback_hresult.load(Ordering::SeqCst),
        )?;
        dict.set_item(
            "marshaling_errors",
            stats.marshaling_errors.load(Ordering::SeqCst),
        )?;
        dict.set_item(
            "callback_entered",
            stats.callback_entered.load(Ordering::SeqCst),
        )?;
        dict.set_item("signals_live", signals_live)?;
        dict.set_item("pending", pending_count_current_thread() as u32)?;
        Ok(dict)
    }

    #[pyfunction]
    pub(crate) fn _test_com_completion_release() {
        LAST_STATS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .release_input
            .store(true, Ordering::SeqCst);
        let jobs = std::mem::take(&mut *HELD.lock().unwrap_or_else(|e| e.into_inner()));
        if !jobs.is_empty() {
            spawn_jobs(jobs);
        }
    }

    #[cfg(test)]
    pub(super) fn deliver_held_synchronously_on_current_thread() {
        let jobs = std::mem::take(&mut *HELD.lock().unwrap_or_else(|e| e.into_inner()));
        for job in jobs {
            let operation = job.operation.resolve().unwrap();
            let handler = job.handler.resolve().unwrap();
            deliver(&handler, &operation, &job.stats, false);
            drop(handler);
            drop(operation);
        }
    }

    #[pyfunction]
    pub(crate) fn _test_com_completion_close_owner(py: Python<'_>) -> PyResult<bool> {
        drain_com_apartment_completions(py)
    }

    #[pyfunction]
    pub(crate) fn _test_com_completion_descriptor() -> String {
        serde_json::json!({
            "version": 1,
            "kind": "audio-activation",
            "library": "MMDevAPI.dll",
            "export": "ActivateAudioInterfaceAsync",
            "calling_convention": "system",
            "has_this": false,
            "start_parameters": [
                "utf16-path",
                "ref-iid",
                "null-prop-variant",
                "native-signal",
                "owned-operation"
            ],
            "handler": {
                "iid": "41d949ab-9862-444a-80f6-c261334da5eb",
                "root": "IUnknown",
                "slot": 3,
                "input": "borrowed-operation",
                "return_type": "hresult"
            },
            "result": {
                "iid": "72a22d78-cde4-431d-b8cc-843a71199b6d",
                "root": "IUnknown",
                "slot": 3,
                "outputs": [
                    "hresult",
                    "nullable-owned-interface"
                ],
                "return_type": "hresult"
            },
            "allowed_targets": [
                "1cb9ad4c-dbfa-4c32-b178-c2f568a703b2",
                "5cdf2c82-841e-4546-9722-0cf74078229a"
            ]
        })
        .to_string()
    }

    fn query(object: &IUnknown, iid: &GUID) -> windows::core::Result<IUnknown> {
        let mut value = ptr::null_mut();
        let hr = unsafe { object.query(iid, &mut value) };
        if hr.is_err() {
            if !value.is_null() {
                drop(unsafe { IUnknown::from_raw(value) });
            }
            return Err(windows::core::Error::from_hresult(hr));
        }
        if value.is_null() {
            return Err(windows::core::Error::from_hresult(E_POINTER));
        }
        Ok(unsafe { IUnknown::from_raw(value) })
    }

    fn probe_signal(handler: &IUnknown, stats: &Stats) -> windows::core::Result<()> {
        let identity = query(handler, &IUnknown::IID)?;
        for iid in [
            IActivateAudioInterfaceCompletionHandler::IID,
            IID_AGILE,
            IID_MARSHAL,
        ] {
            let view = query(handler, &iid)?;
            let canonical = query(&view, &IUnknown::IID)?;
            if canonical.as_raw() != identity.as_raw() {
                return Err(windows::core::Error::from_hresult(E_FAIL));
            }
        }
        let mut unsupported = ptr::null_mut();
        let hr = unsafe { handler.query(&IAudioClient::IID, &mut unsupported) };
        if hr != E_NOINTERFACE || !unsupported.is_null() {
            return Err(windows::core::Error::from_hresult(E_FAIL));
        }
        let handler: IActivateAudioInterfaceCompletionHandler = handler.cast()?;
        let null_hr =
            unsafe { (handler.vtable().ActivateCompleted)(handler.as_raw(), ptr::null_mut()) };
        if null_hr != E_POINTER {
            return Err(windows::core::Error::from_hresult(E_FAIL));
        }
        let wrong_interface =
            unsafe { (handler.vtable().ActivateCompleted)(handler.as_raw(), handler.as_raw()) };
        if wrong_interface != E_NOINTERFACE {
            return Err(windows::core::Error::from_hresult(E_FAIL));
        }
        stats.signal_qi_checks.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    #[repr(C)]
    struct FakeOperation {
        vtable: *const IActivateAudioInterfaceAsyncOperation_Vtbl,
        references: AtomicU32,
        marshaler: Option<IUnknown>,
        _handler: AgileReference<IActivateAudioInterfaceCompletionHandler>,
        owner: u32,
        target: GUID,
        mode: Mode,
        stats: Arc<Stats>,
    }

    impl Drop for FakeOperation {
        fn drop(&mut self) {
            self.stats.operation_dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    unsafe extern "system" fn operation_query(
        this: *mut c_void,
        iid: *const GUID,
        output: *mut *mut c_void,
    ) -> HRESULT {
        dynwinrt::diagnostics::catch_ffi_unwind(|| unsafe {
            if output.is_null() {
                return E_POINTER;
            }
            *output = ptr::null_mut();
            if iid.is_null() {
                return E_POINTER;
            }
            let operation = &*this.cast::<FakeOperation>();
            let iid = *iid;
            if iid == IID_MARSHAL {
                return operation
                    .marshaler
                    .as_ref()
                    .map_or(E_NOINTERFACE, |marshaler| marshaler.query(&iid, output));
            }
            if iid != IUnknown::IID
                && iid != IActivateAudioInterfaceAsyncOperation::IID
                && iid != IID_AGILE
            {
                return E_NOINTERFACE;
            }
            if iid == IActivateAudioInterfaceAsyncOperation::IID
                && operation.mode == Mode::PauseInput
                && GetCurrentThreadId() != operation.owner
                && operation.stats.inside_callback.load(Ordering::SeqCst)
            {
                operation
                    .stats
                    .callback_entered
                    .store(true, Ordering::SeqCst);
                let deadline = Instant::now() + Duration::from_secs(30);
                while !operation.stats.release_input.load(Ordering::SeqCst)
                    && Instant::now() < deadline
                {
                    thread::sleep(Duration::from_millis(1));
                }
            }
            *output = this;
            operation_add_ref(this);
            HRESULT(0)
        })
        .unwrap_or(E_FAIL)
    }

    unsafe extern "system" fn operation_add_ref(this: *mut c_void) -> u32 {
        unsafe { &*this.cast::<FakeOperation>() }
            .references
            .fetch_add(1, Ordering::SeqCst)
            + 1
    }

    unsafe extern "system" fn operation_release(this: *mut c_void) -> u32 {
        dynwinrt::diagnostics::catch_ffi_unwind(|| unsafe {
            let count = (&*this.cast::<FakeOperation>())
                .references
                .fetch_sub(1, Ordering::SeqCst)
                - 1;
            if count == 0 {
                drop(Box::from_raw(this.cast::<FakeOperation>()));
            }
            count
        })
        .unwrap_or(0)
    }

    unsafe extern "system" fn operation_result(
        this: *mut c_void,
        activation: *mut HRESULT,
        output: *mut *mut c_void,
    ) -> HRESULT {
        dynwinrt::diagnostics::catch_ffi_unwind(|| unsafe {
            let operation = &*this.cast::<FakeOperation>();
            operation.stats.result_calls.fetch_add(1, Ordering::SeqCst);
            if GetCurrentThreadId() != operation.owner {
                operation.stats.wrong_thread.fetch_add(1, Ordering::SeqCst);
                return RPC_E_WRONG_THREAD;
            }
            if activation.is_null() || output.is_null() || !(*output).is_null() {
                return E_POINTER;
            }
            let inner_failure = matches!(
                operation.mode,
                Mode::InnerFailure | Mode::InnerFailureWritten
            );
            *activation = if inner_failure {
                E_ACCESSDENIED
            } else {
                HRESULT(0)
            };
            if !matches!(
                operation.mode,
                Mode::InnerFailure | Mode::OuterFailure | Mode::NullResult
            ) {
                let value = new_result(
                    operation.target,
                    operation.owner,
                    operation.mode,
                    Arc::clone(&operation.stats),
                );
                *output = value.into_raw();
            }
            if matches!(
                operation.mode,
                Mode::OuterFailure | Mode::OuterFailureWritten
            ) {
                E_FAIL
            } else {
                HRESULT(0)
            }
        })
        .unwrap_or(E_FAIL)
    }

    static OPERATION_VTABLE: IActivateAudioInterfaceAsyncOperation_Vtbl =
        IActivateAudioInterfaceAsyncOperation_Vtbl {
            base__: IUnknown_Vtbl {
                QueryInterface: operation_query,
                AddRef: operation_add_ref,
                Release: operation_release,
            },
            GetActivateResult: operation_result,
        };

    fn new_operation(
        handler: &IUnknown,
        target: GUID,
        mode: Mode,
        stats: Arc<Stats>,
    ) -> windows::core::Result<IUnknown> {
        let handler: IActivateAudioInterfaceCompletionHandler = handler.cast()?;
        let handler = AgileReference::new(&handler)?;
        let object = Box::new(FakeOperation {
            vtable: &OPERATION_VTABLE,
            references: AtomicU32::new(1),
            marshaler: None,
            _handler: handler,
            owner: unsafe { GetCurrentThreadId() },
            target,
            mode,
            stats: Arc::clone(&stats),
        });
        stats.operation_created.fetch_add(1, Ordering::SeqCst);
        let raw = Box::into_raw(object);
        let identity = unsafe { IUnknown::from_raw(raw.cast()) };
        let marshaler = unsafe { CoCreateFreeThreadedMarshaler(&identity)? };
        unsafe {
            (*raw).marshaler = Some(marshaler);
        }
        Ok(identity)
    }

    struct CallbackJob {
        operation: AgileReference<IActivateAudioInterfaceAsyncOperation>,
        handler: AgileReference<IActivateAudioInterfaceCompletionHandler>,
        duplicate: bool,
        stats: Arc<Stats>,
    }

    fn deliver(
        handler: &IActivateAudioInterfaceCompletionHandler,
        operation: &IActivateAudioInterfaceAsyncOperation,
        stats: &Stats,
        mta: bool,
    ) {
        stats.callbacks.fetch_add(1, Ordering::SeqCst);
        if mta {
            stats.mta_callbacks.fetch_add(1, Ordering::SeqCst);
        }
        stats.inside_callback.store(true, Ordering::SeqCst);
        let hr =
            unsafe { (handler.vtable().ActivateCompleted)(handler.as_raw(), operation.as_raw()) };
        stats.inside_callback.store(false, Ordering::SeqCst);
        stats.callback_hresult.store(hr.0, Ordering::SeqCst);
        if hr.is_err() {
            stats.callback_errors.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn spawn_jobs(jobs: Vec<CallbackJob>) {
        thread::spawn(move || {
            let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if initialized.is_err() {
                for job in &jobs {
                    job.stats.marshaling_errors.fetch_add(1, Ordering::SeqCst);
                }
                return;
            }
            for job in jobs {
                let result = (|| -> windows::core::Result<()> {
                    let operation = job.operation.resolve()?;
                    let handler = job.handler.resolve()?;
                    deliver(&handler, &operation, &job.stats, true);
                    if job.duplicate {
                        deliver(&handler, &operation, &job.stats, true);
                    }
                    drop(handler);
                    drop(operation);
                    Ok(())
                })();
                if result.is_err() {
                    job.stats.marshaling_errors.fetch_add(1, Ordering::SeqCst);
                }
            }
            unsafe {
                CoUninitialize();
            }
        });
    }

    unsafe extern "system" fn fake_start(
        path: *const u16,
        iid: *const GUID,
        activation_params: *const PROPVARIANT,
        handler: *mut c_void,
        operation: *mut *mut c_void,
    ) -> HRESULT {
        dynwinrt::diagnostics::catch_ffi_unwind(|| unsafe {
            fake_start_inner(path, iid, activation_params, handler, operation)
        })
        .unwrap_or(E_FAIL)
    }

    unsafe fn fake_start_inner(
        path: *const u16,
        iid: *const GUID,
        activation_params: *const PROPVARIANT,
        handler: *mut c_void,
        output: *mut *mut c_void,
    ) -> HRESULT {
        let Some((mode, stats)) = CONFIG.with(|config| config.borrow().clone()) else {
            return E_FAIL;
        };
        stats.start_calls.fetch_add(1, Ordering::SeqCst);
        if path.is_null()
            || iid.is_null()
            || !activation_params.is_null()
            || handler.is_null()
            || output.is_null()
            || unsafe { !(*output).is_null() }
        {
            return E_POINTER;
        }
        let expected = "dynwinrt-test-render\0".encode_utf16().collect::<Vec<_>>();
        for (index, expected) in expected.iter().enumerate() {
            if unsafe { *path.add(index) } != *expected {
                return E_FAIL;
            }
        }
        let target = unsafe { *iid };
        if target != IAudioClient::IID && target != IAudioEndpointVolume::IID {
            return E_NOINTERFACE;
        }
        stats.validated_arguments.fetch_add(1, Ordering::SeqCst);
        let Some(handler) = (unsafe { IUnknown::from_raw_borrowed(&handler) }) else {
            return E_POINTER;
        };
        let started = (|| -> windows::core::Result<()> {
            probe_signal(handler, &stats)?;
            if mode == Mode::StartNull {
                return Ok(());
            }
            let operation = new_operation(handler, target, mode, Arc::clone(&stats))?;
            unsafe {
                *output = operation.clone().into_raw();
            }
            let callback: IActivateAudioInterfaceCompletionHandler = handler.cast()?;
            let operation_view: IActivateAudioInterfaceAsyncOperation = operation.cast()?;
            if matches!(mode, Mode::Early | Mode::EarlyStartFailure) {
                deliver(&callback, &operation_view, &stats, false);
                deliver(&callback, &operation_view, &stats, false);
            } else if mode != Mode::StartFailure {
                let job = CallbackJob {
                    operation: AgileReference::new(&operation_view)?,
                    handler: AgileReference::new(&callback)?,
                    duplicate: mode == Mode::Duplicate,
                    stats: Arc::clone(&stats),
                };
                if mode == Mode::Held {
                    HELD.lock().unwrap_or_else(|e| e.into_inner()).push(job);
                } else {
                    spawn_jobs(vec![job]);
                }
            }
            Ok(())
        })();
        if let Err(error) = started {
            stats.marshaling_errors.fetch_add(1, Ordering::SeqCst);
            return error.code();
        }
        if matches!(mode, Mode::StartFailure | Mode::EarlyStartFailure) {
            E_ACCESSDENIED
        } else {
            HRESULT(0)
        }
    }

    #[repr(C)]
    struct FakeResult {
        vtable: *const c_void,
        references: AtomicU32,
        target: GUID,
        owner: u32,
        supports_target: bool,
        stats: Arc<Stats>,
    }

    impl Drop for FakeResult {
        fn drop(&mut self) {
            self.stats.result_dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn result_owner(value: &FakeResult) -> bool {
        if unsafe { GetCurrentThreadId() } == value.owner {
            true
        } else {
            value.stats.wrong_thread.fetch_add(1, Ordering::SeqCst);
            false
        }
    }

    unsafe extern "system" fn result_query(
        this: *mut c_void,
        iid: *const GUID,
        output: *mut *mut c_void,
    ) -> HRESULT {
        dynwinrt::diagnostics::catch_ffi_unwind(|| unsafe {
            if output.is_null() {
                return E_POINTER;
            }
            *output = ptr::null_mut();
            if iid.is_null() {
                return E_POINTER;
            }
            let result = &*this.cast::<FakeResult>();
            if !result_owner(result) {
                return RPC_E_WRONG_THREAD;
            }
            let iid = *iid;
            if iid == IUnknown::IID || (result.supports_target && iid == result.target) {
                *output = this;
                result_add_ref(this);
                HRESULT(0)
            } else {
                E_NOINTERFACE
            }
        })
        .unwrap_or(E_FAIL)
    }

    unsafe extern "system" fn result_add_ref(this: *mut c_void) -> u32 {
        unsafe { &*this.cast::<FakeResult>() }
            .references
            .fetch_add(1, Ordering::SeqCst)
            + 1
    }

    unsafe extern "system" fn result_release(this: *mut c_void) -> u32 {
        dynwinrt::diagnostics::catch_ffi_unwind(|| unsafe {
            let result = &*this.cast::<FakeResult>();
            result_owner(result);
            let count = result.references.fetch_sub(1, Ordering::SeqCst) - 1;
            if count == 0 {
                drop(Box::from_raw(this.cast::<FakeResult>()));
            }
            count
        })
        .unwrap_or(0)
    }

    unsafe extern "system" fn audio_initialize(
        _this: *mut c_void,
        _mode: AUDCLNT_SHAREMODE,
        _flags: u32,
        _duration: i64,
        _period: i64,
        _format: *const WAVEFORMATEX,
        _session: *const GUID,
    ) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn audio_buffer_size(this: *mut c_void, frames: *mut u32) -> HRESULT {
        dynwinrt::diagnostics::catch_ffi_unwind(|| unsafe {
            if !result_owner(&*this.cast::<FakeResult>()) {
                return RPC_E_WRONG_THREAD;
            }
            if frames.is_null() {
                return E_POINTER;
            }
            *frames = 384;
            HRESULT(0)
        })
        .unwrap_or(E_FAIL)
    }
    unsafe extern "system" fn audio_i64(_this: *mut c_void, _value: *mut i64) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn audio_u32(_this: *mut c_void, _value: *mut u32) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn audio_format_supported(
        _this: *mut c_void,
        _mode: AUDCLNT_SHAREMODE,
        _format: *const WAVEFORMATEX,
        _closest: *mut *mut WAVEFORMATEX,
    ) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn audio_mix_format(
        _this: *mut c_void,
        _format: *mut *mut WAVEFORMATEX,
    ) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn audio_device_period(
        _this: *mut c_void,
        _default_period: *mut i64,
        _min_period: *mut i64,
    ) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn audio_void(_this: *mut c_void) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn audio_event(_this: *mut c_void, _event: HANDLE) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn audio_service(
        _this: *mut c_void,
        _iid: *const GUID,
        _out: *mut *mut c_void,
    ) -> HRESULT {
        E_NOTIMPL
    }

    static AUDIO_CLIENT_VTABLE: IAudioClient_Vtbl = IAudioClient_Vtbl {
        base__: IUnknown_Vtbl {
            QueryInterface: result_query,
            AddRef: result_add_ref,
            Release: result_release,
        },
        Initialize: audio_initialize,
        GetBufferSize: audio_buffer_size,
        GetStreamLatency: audio_i64,
        GetCurrentPadding: audio_u32,
        IsFormatSupported: audio_format_supported,
        GetMixFormat: audio_mix_format,
        GetDevicePeriod: audio_device_period,
        Start: audio_void,
        Stop: audio_void,
        Reset: audio_void,
        SetEventHandle: audio_event,
        GetService: audio_service,
    };

    unsafe extern "system" fn endpoint_notify(_this: *mut c_void, _notify: *mut c_void) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn endpoint_channels(this: *mut c_void, count: *mut u32) -> HRESULT {
        dynwinrt::diagnostics::catch_ffi_unwind(|| unsafe {
            if !result_owner(&*this.cast::<FakeResult>()) {
                return RPC_E_WRONG_THREAD;
            }
            if count.is_null() {
                return E_POINTER;
            }
            *count = 2;
            HRESULT(0)
        })
        .unwrap_or(E_FAIL)
    }
    unsafe extern "system" fn endpoint_set_f32(
        _this: *mut c_void,
        _level: f32,
        _ctx: *const GUID,
    ) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn endpoint_set_chan_f32(
        _this: *mut c_void,
        _chan: u32,
        _level: f32,
        _ctx: *const GUID,
    ) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn endpoint_get_f32(_this: *mut c_void, _level: *mut f32) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn endpoint_get_chan_f32(
        _this: *mut c_void,
        _chan: u32,
        _level: *mut f32,
    ) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn endpoint_set_bool(
        _this: *mut c_void,
        _mute: BOOL,
        _ctx: *const GUID,
    ) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn endpoint_get_bool(_this: *mut c_void, _mute: *mut BOOL) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn endpoint_step_info(
        _this: *mut c_void,
        _step: *mut u32,
        _count: *mut u32,
    ) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn endpoint_step(_this: *mut c_void, _ctx: *const GUID) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn endpoint_hw_support(_this: *mut c_void, _mask: *mut u32) -> HRESULT {
        E_NOTIMPL
    }
    unsafe extern "system" fn endpoint_range(
        _this: *mut c_void,
        _min: *mut f32,
        _max: *mut f32,
        _inc: *mut f32,
    ) -> HRESULT {
        E_NOTIMPL
    }

    static ENDPOINT_VOLUME_VTABLE: IAudioEndpointVolume_Vtbl = IAudioEndpointVolume_Vtbl {
        base__: IUnknown_Vtbl {
            QueryInterface: result_query,
            AddRef: result_add_ref,
            Release: result_release,
        },
        RegisterControlChangeNotify: endpoint_notify,
        UnregisterControlChangeNotify: endpoint_notify,
        GetChannelCount: endpoint_channels,
        SetMasterVolumeLevel: endpoint_set_f32,
        SetMasterVolumeLevelScalar: endpoint_set_f32,
        GetMasterVolumeLevel: endpoint_get_f32,
        GetMasterVolumeLevelScalar: endpoint_get_f32,
        SetChannelVolumeLevel: endpoint_set_chan_f32,
        SetChannelVolumeLevelScalar: endpoint_set_chan_f32,
        GetChannelVolumeLevel: endpoint_get_chan_f32,
        GetChannelVolumeLevelScalar: endpoint_get_chan_f32,
        SetMute: endpoint_set_bool,
        GetMute: endpoint_get_bool,
        GetVolumeStepInfo: endpoint_step_info,
        VolumeStepUp: endpoint_step,
        VolumeStepDown: endpoint_step,
        QueryHardwareSupport: endpoint_hw_support,
        GetVolumeRange: endpoint_range,
    };

    fn new_result(target: GUID, owner: u32, mode: Mode, stats: Arc<Stats>) -> IUnknown {
        let vtable = if target == IAudioEndpointVolume::IID {
            (&ENDPOINT_VOLUME_VTABLE as *const IAudioEndpointVolume_Vtbl).cast::<c_void>()
        } else {
            (&AUDIO_CLIENT_VTABLE as *const IAudioClient_Vtbl).cast::<c_void>()
        };
        let value = Box::new(FakeResult {
            vtable,
            references: AtomicU32::new(1),
            target,
            owner,
            supports_target: mode != Mode::ProjectionFailure,
            stats: Arc::clone(&stats),
        });
        stats.result_created.fetch_add(1, Ordering::SeqCst);
        unsafe { IUnknown::from_raw(Box::into_raw(value).cast()) }
    }
}

// ======================================================================
// Unit tests (per-thread SingleThreaded apartments only!)
// ======================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_descriptor_json() -> String {
        serde_json::json!({
            "version": 1,
            "kind": "audio-activation",
            "library": "MMDevAPI.dll",
            "export": "ActivateAudioInterfaceAsync",
            "calling_convention": "system",
            "has_this": false,
            "start_parameters": [
                "utf16-path",
                "ref-iid",
                "null-prop-variant",
                "native-signal",
                "owned-operation"
            ],
            "handler": {
                "iid": "41d949ab-9862-444a-80f6-c261334da5eb",
                "root": "IUnknown",
                "slot": 3,
                "input": "borrowed-operation",
                "return_type": "hresult"
            },
            "result": {
                "iid": "72a22d78-cde4-431d-b8cc-843a71199b6d",
                "root": "IUnknown",
                "slot": 3,
                "outputs": [
                    "hresult",
                    "nullable-owned-interface"
                ],
                "return_type": "hresult"
            },
            "allowed_targets": [
                "1cb9ad4c-dbfa-4c32-b178-c2f568a703b2",
                "5cdf2c82-841e-4546-9722-0cf74078229a"
            ]
        })
        .to_string()
    }

    #[test]
    fn parse_completion_contract_validates_exact_schema_and_rejects_drift() {
        Python::initialize();
        Python::attach(|py| {
            let contract = parse_completion_contract(py, &valid_descriptor_json()).unwrap();
            assert_eq!(contract.library, "MMDevAPI.dll");
            assert_eq!(contract.export, "ActivateAudioInterfaceAsync");
            assert_eq!(contract.handler_iid, IID_ACTIVATE_HANDLER);
            assert_eq!(contract.operation_iid, IID_ACTIVATE_OPERATION);
            assert_eq!(
                contract.allowed_targets,
                vec![IID_AUDIO_CLIENT, IID_AUDIO_ENDPOINT_VOLUME]
            );

            // Unknown root field fails closed with stage="descriptor".
            let extra =
                valid_descriptor_json().replace("\"version\":1", "\"version\":1,\"extra\":1");
            let err = parse_completion_contract(py, &extra).unwrap_err();
            assert!(err.is_instance_of::<PyValueError>(py));
            assert_eq!(
                err.value(py)
                    .getattr("stage")
                    .unwrap()
                    .extract::<String>()
                    .unwrap(),
                "descriptor"
            );

            // Version drift rejected.
            let bad_ver = valid_descriptor_json().replace("\"version\":1", "\"version\":2");
            assert!(parse_completion_contract(py, &bad_ver).is_err());

            // has_this=true rejected.
            let bad_this =
                valid_descriptor_json().replace("\"has_this\":false", "\"has_this\":true");
            assert!(parse_completion_contract(py, &bad_this).is_err());

            // Unknown handler key rejected.
            let mut bad_handler: serde_json::Value =
                serde_json::from_str(&valid_descriptor_json()).unwrap();
            bad_handler["handler"]
                .as_object_mut()
                .unwrap()
                .insert("bogus".to_owned(), serde_json::json!(1));
            assert!(parse_completion_contract(py, &bad_handler.to_string()).is_err());

            // Unknown result key rejected.
            let mut bad_result: serde_json::Value =
                serde_json::from_str(&valid_descriptor_json()).unwrap();
            bad_result["result"]
                .as_object_mut()
                .unwrap()
                .insert("bogus".to_owned(), serde_json::json!(1));
            assert!(parse_completion_contract(py, &bad_result.to_string()).is_err());
        });
    }

    #[test]
    fn one_shot_plan_prepares_canonical_mmdevapi_on_per_thread_sta() {
        std::thread::spawn(|| {
            let _apt =
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::SingleThreaded)
                    .unwrap();
            let plan = OneShotPlan::prepare(canonical_audio_activation_contract()).unwrap();
            let signal = CompletionSignal::new(|| {});
            let sink = plan.create_signal_sink(Arc::clone(&signal)).unwrap();
            drop(sink);
            signal.close();
            drop(plan);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn completion_error_mapping_preserves_winerror_and_stage() {
        Python::initialize();
        Python::attach(|py| {
            let err = map_completion_error(
                py,
                CompletionError::native("apartment", CO_E_NOTINITIALIZED),
            );
            assert!(err.is_instance_of::<PyOSError>(py));
            assert_eq!(
                err.value(py)
                    .getattr("winerror")
                    .unwrap()
                    .extract::<i32>()
                    .unwrap(),
                CO_E_NOTINITIALIZED.0
            );
            assert_eq!(
                err.value(py)
                    .getattr("stage")
                    .unwrap()
                    .extract::<String>()
                    .unwrap(),
                "apartment"
            );

            let input_err =
                map_completion_error(py, CompletionError::contract("input", "bad target"));
            assert!(input_err.is_instance_of::<PyValueError>(py));
            assert_eq!(
                input_err
                    .value(py)
                    .getattr("stage")
                    .unwrap()
                    .extract::<String>()
                    .unwrap(),
                "input"
            );

            let dispatch_err =
                map_completion_error(py, CompletionError::contract("dispatch", "closed"));
            assert!(dispatch_err.is_instance_of::<PyRuntimeError>(py));
            assert_eq!(
                dispatch_err
                    .value(py)
                    .getattr("stage")
                    .unwrap()
                    .extract::<String>()
                    .unwrap(),
                "dispatch"
            );
        });
    }

    #[cfg(feature = "test-hooks")]
    #[test]
    fn terminal_notifications_delivered_during_borrowed_copy_are_deferred_and_flushed() {
        use std::rc::Rc;

        std::thread::spawn(|| {
            Python::initialize();
            let _apt =
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::SingleThreaded)
                    .unwrap();
            Python::attach(|py| {
                // Start an asyncio loop on this STA thread and enter a coroutine that
                // starts a held native audio activation, then runs a borrowed-copy
                // transaction whose native Lock() synchronously fires BOTH the
                // ActivateCompleted signal AND a WinRT-style deferred terminal callback
                // on the exact same thread while callbacks_suppressed() == true.
                let asyncio = py.import("asyncio").unwrap();
                let loop_obj = asyncio.call_method0("new_event_loop").unwrap();
                asyncio
                    .call_method1("set_event_loop", (&loop_obj,))
                    .unwrap();

                let saw_suppressed = Arc::new(AtomicBool::new(false));
                let user_cb_rejected = Arc::new(AtomicBool::new(false));
                let winrt_ran_during_tx = Arc::new(AtomicBool::new(false));
                let winrt_ran = Arc::new(AtomicBool::new(false));

                let saw_suppressed_hook = Arc::clone(&saw_suppressed);
                let user_cb_rejected_hook = Arc::clone(&user_cb_rejected);
                let winrt_ran_during_tx_hook = Arc::clone(&winrt_ran_during_tx);
                let winrt_ran_hook = Arc::clone(&winrt_ran);

                let fixture = dynwinrt::com::borrowed::testing::CopyFixture::default();
                let media_unk = fixture.object("media").unwrap();
                let media = Py::new(py, DynComValue::from_com_object(media_unk).unwrap()).unwrap();
                let media_desc =
                    crate::com_borrowed::_test_com_borrowed_descriptor("media-buffer").unwrap();
                let plan =
                    crate::com_borrowed::DynComBorrowedCopyPlan::prepare_for_test(&media_desc)
                        .unwrap();

                fixture.hook(Some(Rc::new(move |event| {
                    if event == "media.acquire" {
                        let suppressed = dynwinrt::com::borrowed::callbacks_suppressed();
                        saw_suppressed_hook.store(suppressed, Ordering::SeqCst);
                        // Synchronous user callbacks must remain strictly suppressed!
                        let user_res = crate::runtime::with_python_callback(|_| 1usize);
                        user_cb_rejected_hook.store(user_res.is_none(), Ordering::SeqCst);

                        // Trigger WinRT-style internal terminal notification on this thread.
                        let flag = Arc::clone(&winrt_ran_hook);
                        run_or_defer_terminal_notification(move || {
                            flag.store(true, Ordering::SeqCst);
                        });
                        // Trigger COM one-shot ActivateCompleted synchronously on this thread.
                        test_hooks::deliver_held_synchronously_on_current_thread();

                        // Neither terminal notification may run reentrantly inside the transaction!
                        winrt_ran_during_tx_hook
                            .store(winrt_ran_hook.load(Ordering::SeqCst), Ordering::SeqCst);
                    }
                })));

                test_hooks::_test_com_completion_configure(Some("held")).unwrap();

                // Run the activation start inside the loop (so asyncio.get_running_loop() works).
                let start_fn = pyo3::types::PyCFunction::new_closure(
                    py,
                    None,
                    None,
                    move |args, _kwargs| -> PyResult<Py<PyAny>> {
                        let py = args.py();
                        let path = "dynwinrt-test-render".into_pyobject(py)?.into_any();
                        let iid = "1cb9ad4c-dbfa-4c32-b178-c2f568a703b2"
                            .into_pyobject(py)?
                            .into_any();
                        activate_audio_interface_async(py, &path, &iid)
                    },
                )
                .unwrap();

                let runner_ns = pyo3::types::PyDict::new(py);
                runner_ns.set_item("start_fn", start_fn).unwrap();
                py.run(
                    c"
async def _start_coro():
    return start_fn()
",
                    Some(&runner_ns),
                    None,
                )
                .unwrap();
                let fut = loop_obj
                    .call_method1(
                        "run_until_complete",
                        (runner_ns
                            .get_item("_start_coro")
                            .unwrap()
                            .unwrap()
                            .call0()
                            .unwrap(),),
                    )
                    .unwrap();
                assert!(!fut.call_method0("done").unwrap().extract::<bool>().unwrap());

                // Execute borrowed-copy read_copy: hook fires ActivateCompleted + WinRT terminal
                // notification on THIS thread while callbacks_suppressed() == true; exit guard
                // flushes both immediately when the transaction completes.
                let copied = plan.read_copy_for_test(py, media.bind(py)).unwrap();
                assert_eq!(copied, vec![0, 1, 2, 3]);

                assert!(saw_suppressed.load(Ordering::SeqCst));
                assert!(user_cb_rejected.load(Ordering::SeqCst));
                assert!(
                    !winrt_ran_during_tx.load(Ordering::SeqCst),
                    "deferred terminal notification must not run reentrantly inside transaction"
                );
                assert!(
                    winrt_ran.load(Ordering::SeqCst),
                    "deferred terminal notification must flush on transaction exit"
                );

                // The asyncio Future MUST settle cleanly (not hang!) on the next loop turn!
                let activated = loop_obj
                    .call_method1("run_until_complete", (&fut,))
                    .unwrap();
                let com_val = activated.cast::<DynComValue>().unwrap();
                assert!(
                    !activated
                        .call_method0("is_released")
                        .unwrap()
                        .extract::<bool>()
                        .unwrap()
                );
                com_val.get().inner.release_detached(py).unwrap();

                media.bind(py).get().inner.release_detached(py).unwrap();
                test_hooks::_test_com_completion_configure(None).unwrap();
                loop_obj.call_method0("close").unwrap();
            });
        })
        .join()
        .unwrap();
    }
}
