// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python Classic COM Sinks & Canonical-`IUnknown` COM Object runtime
//! (`bindings/py/src/com_sink.rs`).
//!
//! Bridges core `dynwinrt::com::{create_sink_handle, create_object_handle,
//! ComSinkControl, SinkCallbackResult}` into Python under `dynwinrt.com`
//! (`DynComSinkHandle`) and `dynwinrt.com.abi` (`create_sink_handle`,
//! `create_object_handle`, `copy_callback_*`).
//!
//! Hard invariants enforced across every path:
//! - Zero static `gdi32`/`user32`/`CoreMessaging` PE imports.
//! - Never invokes Python dunders/callbacks or COM `AddRef`/`QI`/`Release`
//!   while holding any internal Rust `Mutex`.
//! - Never invokes COM `Release` while attached to the Python GIL (uses
//!   `detach_native` / `drop_detached_if_attached`).
//! - Free-threaded Python (`3.14t`/`3.15t`) safe: `#[pyclass(frozen)]`,
//!   atomic/mutex-guarded state transitions, lock-free `ComSinkControl`
//!   refcount and concurrent `disconnect()` + callback + final `Release`.
//! - Python GC cycle safe (`__traverse__` / `__clear__`) plus deterministic
//!   `ComApartment` drain and `InterpreterState` `atexit` shutdown disconnect.
//! - Eager and return-time rejection of `async def` / coroutine / awaitable
//!   callbacks (closing stray coroutines and returning `E_FAIL` cleanly).
//! - FFI callback and `Drop` boundaries guarded by `catch_ffi_unwind` /
//!   `drop_ffi_unwind`.

use std::cell::RefCell;
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicIsize, Ordering},
};
use std::thread;

use dynwinrt::com::{
    CallbackContract, CallbackReturnKind, ComSinkControl, SinkCallbackResult, SinkDispatchOptions,
};
use pyo3::exceptions::{PyOSError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::pyclass::{PyTraverseError, PyVisit};
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBool, PyList, PySequence, PyTuple};
use windows::Win32::Foundation::{E_FAIL, E_POINTER, S_OK};
use windows::core::{GUID, HRESULT, IUnknown, Interface as _};

use crate::com::{DynComInterface, map_com_error, map_com_windows_error};
use crate::com_automation::{
    NativeSend, drop_detached_if_attached, value_has_com_interfaces_off_gil,
};
use crate::com_input::parse_i32;
use crate::com_value::{
    CallbackPointerScope, ComInvocationPin, ComOwner, DynComValue, ForeignComDropQueue,
    PinnedComArg, RawComPtr, current_thread_foreign_drops, decrement_tracked_handle,
    drain_foreign_com_drops, increment_tracked_handle,
};
use crate::diagnostics::{self, LiveGuard};
use crate::implementation::{InterpreterState, implementation_interpreter};
use crate::runtime::{
    SameThreadNative, WinGUID, detach_native, ensure_python_callbacks_open,
    log_unsafe_native_owner_drop, python_gil_usable, total_managed_apartment_depth,
    with_python_callback, with_python_drop_gil, wrap_python_callback_context,
};

// ======================================================================
// Cached `inspect` helpers for eager & return-time coroutine rejection
// ======================================================================

struct InspectHelpers {
    iscoroutinefunction: Py<PyAny>,
    isasyncgenfunction: Py<PyAny>,
    isawaitable: Py<PyAny>,
    isasyncgen: Py<PyAny>,
    iscoroutine: Py<PyAny>,
}

static INSPECT_HELPERS: PyOnceLock<InspectHelpers> = PyOnceLock::new();

fn inspect_helpers(py: Python<'_>) -> PyResult<&'static InspectHelpers> {
    INSPECT_HELPERS.get_or_try_init(py, || {
        let inspect = py.import("inspect")?;
        Ok(InspectHelpers {
            iscoroutinefunction: inspect.getattr("iscoroutinefunction")?.unbind(),
            isasyncgenfunction: inspect.getattr("isasyncgenfunction")?.unbind(),
            isawaitable: inspect.getattr("isawaitable")?.unbind(),
            isasyncgen: inspect.getattr("isasyncgen")?.unbind(),
            iscoroutine: inspect.getattr("iscoroutine")?.unbind(),
        })
    })
}

fn require_sync_com_sink_callable(py: Python<'_>, callback: &Bound<'_, PyAny>) -> PyResult<()> {
    if !callback.is_callable() {
        return Err(PyTypeError::new_err("COM sink callback must be callable"));
    }
    let helpers = inspect_helpers(py)?;
    let call_attr = callback.getattr_opt("__call__")?;
    for candidate in std::iter::once(callback.clone()).chain(call_attr) {
        if helpers
            .iscoroutinefunction
            .bind(py)
            .call1((&candidate,))?
            .is_truthy()?
            || helpers
                .isasyncgenfunction
                .bind(py)
                .call1((&candidate,))?
                .is_truthy()?
        {
            return Err(PyTypeError::new_err(
                "COM sink callbacks must be synchronous; async callables are not supported",
            ));
        }
    }
    Ok(())
}

fn close_if_coroutine(py: Python<'_>, value: &Bound<'_, PyAny>) {
    if let Ok(helpers) = inspect_helpers(py)
        && helpers
            .iscoroutine
            .bind(py)
            .call1((value,))
            .and_then(|res| res.is_truthy())
            .unwrap_or(false)
    {
        let _ = value.call_method0("close");
    }
}

fn reject_awaitable_result(py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let helpers = inspect_helpers(py)?;
    let is_awaitable = helpers.isawaitable.bind(py).call1((value,))?.is_truthy()?;
    let is_asyncgen = !is_awaitable && helpers.isasyncgen.bind(py).call1((value,))?.is_truthy()?;
    if is_awaitable || is_asyncgen {
        close_if_coroutine(py, value);
        return Err(PyTypeError::new_err(
            "COM sink callbacks must return synchronously; \
             coroutine and awaitable results are not supported",
        ));
    }
    Ok(())
}

// ======================================================================
// CallbackCell — single Python reference shared by native sink & GC visitor
// ======================================================================

pub(crate) struct ComSinkCallbackCell {
    callback: Mutex<Option<Py<PyAny>>>,
    interpreter: Arc<InterpreterState>,
}

impl Drop for ComSinkCallbackCell {
    fn drop(&mut self) {
        let Some(callback) = self
            .callback
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        else {
            return;
        };
        if self.interpreter.is_stopping() {
            std::mem::forget(callback);
            log_unsafe_native_owner_drop();
            return;
        }
        if python_gil_usable() {
            dynwinrt::diagnostics::drop_ffi_unwind(
                callback,
                "[dynwinrt] panic while dropping Python COM sink callback",
            );
            return;
        }
        let mut callback = Some(callback);
        let dropped = dynwinrt::diagnostics::catch_ffi_unwind(|| {
            with_python_drop_gil(|_py| {
                dynwinrt::diagnostics::drop_ffi_unwind(
                    callback.take(),
                    "[dynwinrt] panic while dropping Python COM sink callback",
                );
            })
            .is_some()
        })
        .unwrap_or(false);
        if !dropped && let Some(callback) = callback.take() {
            std::mem::forget(callback);
            log_unsafe_native_owner_drop();
        }
    }
}

impl ComSinkCallbackCell {
    fn new(callback: Py<PyAny>, interpreter: Arc<InterpreterState>) -> Arc<Self> {
        Arc::new(Self {
            callback: Mutex::new(Some(callback)),
            interpreter,
        })
    }

    pub(crate) fn clear(&self) {
        let callback = self
            .callback
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        // Drop outside the mutex so Python __del__ finalizers may reenter safely.
        drop(callback);
    }

    pub(crate) fn callback_slot(&self) -> &Mutex<Option<Py<PyAny>>> {
        &self.callback
    }

    fn clone_callback(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        if self.interpreter.is_stopping() {
            return None;
        }
        self.callback
            .lock()
            .ok()?
            .as_ref()
            .map(|cb| cb.clone_ref(py))
    }
}

// ======================================================================
// Callback result parsing (on-GIL) & materialization (off-GIL)
// ======================================================================

struct DetachedSinkResult {
    hresult: HRESULT,
    return_value: Option<PinnedComArg>,
    outputs: Vec<PinnedComArg>,
    pins: Vec<ComInvocationPin>,
}

// Safety: holds only pure native COM values and invocation leases, never Python `'py` handles.
unsafe impl SameThreadNative for DetachedSinkResult {}

/// Off-GIL rollback container mirroring `DetachedInvokeCleanup` (`com.rs`):
/// drops `return_value` and `outputs` strictly BEFORE releasing `pins` so
/// concurrent `.release()` calls can never make a pinned payload the final
/// owner while still attached to the Python GIL.
struct DetachedCallbackOutputCleanup {
    return_value: Option<PinnedComArg>,
    outputs: Vec<PinnedComArg>,
    pins: Vec<ComInvocationPin>,
}

// Safety: holds only pure native COM/WinRT values and invocation leases, never
// any Python `'py` handle, and executes synchronously on the same OS thread.
unsafe impl SameThreadNative for DetachedCallbackOutputCleanup {}

impl DetachedCallbackOutputCleanup {
    fn release(self) {
        drop(self.return_value);
        drop(self.outputs);
        drop(self.pins);
    }
}

struct CallbackScopeGuard {
    scope: Arc<CallbackPointerScope>,
}

impl Drop for CallbackScopeGuard {
    fn drop(&mut self) {
        self.scope.invalidate();
    }
}

impl DetachedSinkResult {
    fn hresult(hresult: HRESULT) -> Self {
        Self {
            hresult,
            return_value: None,
            outputs: Vec::new(),
            pins: Vec::new(),
        }
    }

    fn materialize_off_gil(self) -> Result<SinkCallbackResult, String> {
        let Self {
            hresult,
            return_value,
            outputs,
            pins,
        } = self;
        let result = (|| -> Result<SinkCallbackResult, String> {
            let materialized_return = return_value.map(materialize_pinned_arg).transpose()?;
            let mut materialized_outputs = Vec::with_capacity(outputs.len());
            for arg in outputs {
                materialized_outputs.push(materialize_pinned_arg(arg)?);
            }
            Ok(SinkCallbackResult {
                hresult,
                return_value: materialized_return,
                outputs: materialized_outputs,
            })
        })();
        // Release all invocation pins off-GIL before returning to the native thunk.
        drop(pins);
        result
    }
}

fn materialize_pinned_arg(arg: PinnedComArg) -> Result<dynwinrt::com::Value, String> {
    let value = match arg {
        PinnedComArg::Owned(v) => v,
        PinnedComArg::Shared(arc) => arc.0.clone(),
    };
    match value {
        dynwinrt::com::Value::Buffer(buffer) => {
            let count = buffer.count();
            let bytes = buffer.copy_bytes().map_err(|err| {
                format!("failed to copy COM sink output buffer: {}", err.message())
            })?;
            Ok(dynwinrt::com::Value::Buffer(
                dynwinrt::com::ComBufferValue::from_owned_bytes(bytes, count),
            ))
        }
        other => Ok(other),
    }
}

fn parse_sink_hresult(value: &Bound<'_, PyAny>, name: &str) -> PyResult<i32> {
    if let Ok(signed) = parse_i32(value, name) {
        return Ok(signed);
    }
    if value.is_instance_of::<PyBool>() {
        return Err(PyTypeError::new_err(format!(
            "{name} must be a 32-bit integer HRESULT, not bool"
        )));
    }
    let idx = crate::com_input::extract_index(value, name)?;
    if let Ok(unsigned) = idx.extract::<u32>()
        && unsigned >= 0x8000_0000
    {
        return Ok(unsigned as i32);
    }
    Err(pyo3::exceptions::PyOverflowError::new_err(format!(
        "{name} must fit in a 32-bit HRESULT ({}..={} or 0x80000000..=0xFFFFFFFF)",
        i32::MIN,
        i32::MAX
    )))
}

fn extract_failing_hresult(py: Python<'_>, err: &PyErr) -> HRESULT {
    let extract_neg = |attr: &Bound<'_, PyAny>| -> Option<HRESULT> {
        if attr.is_none() || attr.is_instance_of::<PyBool>() {
            return None;
        }
        if let Ok(code) = attr.extract::<i32>()
            && code < 0
        {
            return Some(HRESULT(code));
        }
        if let Ok(code) = attr.extract::<u32>()
            && code >= 0x8000_0000
        {
            return Some(HRESULT(code as i32));
        }
        None
    };

    let exc = err.value(py);
    if err.is_instance_of::<PyOSError>(py)
        && let Ok(Some(winerror)) = exc.getattr_opt("winerror")
        && let Some(hr) = extract_neg(&winerror)
    {
        return hr;
    }
    if let Ok(Some(hr_attr)) = exc.getattr_opt("hresult")
        && let Some(hr) = extract_neg(&hr_attr)
    {
        return hr;
    }
    E_FAIL
}

fn pin_single_output(
    py: Python<'_>,
    item: &Bound<'_, PyAny>,
    operation: &str,
) -> PyResult<(PinnedComArg, ComInvocationPin)> {
    reject_awaitable_result(py, item)?;
    let com_val = item.cast::<DynComValue>().map_err(|_| {
        PyTypeError::new_err(format!(
            "{operation} must be a DynComValue, not {}",
            item.get_type()
                .name()
                .map_or_else(|_| "unknown".to_string(), |n| n.to_string())
        ))
    })?;
    com_val.get().pin_callback_output(operation)
}

fn extract_tuple_or_list<'py>(value: &Bound<'py, PyAny>) -> Option<Vec<Bound<'py, PyAny>>> {
    if let Ok(tuple) = value.cast::<PyTuple>() {
        return Some(tuple.iter().collect());
    }
    if let Ok(list) = value.cast::<PyList>() {
        return Some(list.iter().collect());
    }
    None
}

fn parse_sink_callback_result(
    py: Python<'_>,
    result: &Bound<'_, PyAny>,
    contract: CallbackContract,
) -> PyResult<DetachedSinkResult> {
    reject_awaitable_result(py, result)?;

    match (contract.return_kind, contract.output_count) {
        (CallbackReturnKind::HResult, 0) => {
            let hr = parse_sink_hresult(result, "COM sink HRESULT")?;
            Ok(DetachedSinkResult::hresult(HRESULT(hr)))
        }
        (CallbackReturnKind::Void, 0) => {
            if !result.is_none() {
                return Err(PyTypeError::new_err(format!(
                    "COM sink void callback must return None, not {}",
                    result
                        .get_type()
                        .name()
                        .map_or_else(|_| "unknown".to_string(), |n| n.to_string())
                )));
            }
            Ok(DetachedSinkResult::hresult(S_OK))
        }
        (CallbackReturnKind::Value, 0) => {
            let (pinned, pin) = pin_single_output(py, result, "COM sink direct return value")?;
            Ok(DetachedSinkResult {
                hresult: S_OK,
                return_value: Some(pinned),
                outputs: Vec::new(),
                pins: vec![pin],
            })
        }
        (CallbackReturnKind::HResult, output_count) => {
            let Some(items) = extract_tuple_or_list(result) else {
                // Ergonomic failure short-circuit: a handler for an HRESULT method with
                // [out] parameters may return a failing HRESULT int directly (e.g. E_NOTIMPL)
                // without fabricating dummy output DynComValues.
                if let Ok(code) = parse_sink_hresult(result, "COM sink HRESULT")
                    && code < 0
                {
                    return Ok(DetachedSinkResult::hresult(HRESULT(code)));
                }
                return Err(PyTypeError::new_err(format!(
                    "COM sink callback with {output_count} output(s) must return a tuple or list \
                     (hresult, ...outputs) or a failing HRESULT int"
                )));
            };
            if items.len() == 1 {
                reject_awaitable_result(py, &items[0])?;
                let code = parse_sink_hresult(&items[0], "COM sink HRESULT")?;
                if code < 0 {
                    return Ok(DetachedSinkResult::hresult(HRESULT(code)));
                }
                return Err(PyValueError::new_err(format!(
                    "COM sink callback returned 1 item (success HRESULT {code:#x}), expected {}",
                    1 + output_count
                )));
            }
            if items.len() != 1 + output_count {
                for item in &items {
                    close_if_coroutine(py, item);
                }
                return Err(PyValueError::new_err(format!(
                    "COM sink callback returned {} item(s), expected {}",
                    items.len(),
                    1 + output_count
                )));
            }
            let hr = match reject_awaitable_result(py, &items[0])
                .and_then(|()| parse_sink_hresult(&items[0], "COM sink HRESULT"))
            {
                Ok(code) => code,
                Err(err) => {
                    for remaining in &items[1..] {
                        close_if_coroutine(py, remaining);
                    }
                    return Err(err);
                }
            };
            if hr < 0 {
                // Reject awaitables even on failing HRESULT so coroutines are never silently dropped.
                for (idx, item) in items[1..].iter().enumerate() {
                    if let Err(err) = reject_awaitable_result(py, item) {
                        for remaining in &items[idx + 2..] {
                            close_if_coroutine(py, remaining);
                        }
                        return Err(err);
                    }
                }
                return Ok(DetachedSinkResult::hresult(HRESULT(hr)));
            }
            let mut outputs = Vec::with_capacity(output_count);
            let mut pins = Vec::with_capacity(output_count);
            for (idx, item) in items[1..].iter().enumerate() {
                match pin_single_output(py, item, &format!("COM sink output {idx}")) {
                    Ok((pinned, pin)) => {
                        outputs.push(pinned);
                        pins.push(pin);
                    }
                    Err(err) => {
                        for remaining in &items[idx + 2..] {
                            close_if_coroutine(py, remaining);
                        }
                        if !outputs.is_empty() || !pins.is_empty() {
                            detach_native(
                                py,
                                DetachedCallbackOutputCleanup {
                                    return_value: None,
                                    outputs,
                                    pins,
                                },
                                DetachedCallbackOutputCleanup::release,
                            );
                        }
                        return Err(err);
                    }
                }
            }
            Ok(DetachedSinkResult {
                hresult: HRESULT(hr),
                return_value: None,
                outputs,
                pins,
            })
        }
        (CallbackReturnKind::Value, output_count) => {
            let Some(items) = extract_tuple_or_list(result) else {
                return Err(PyTypeError::new_err(format!(
                    "COM sink callback with direct return and {output_count} output(s) must return \
                     a tuple or list (return_value, ...outputs)"
                )));
            };
            if items.len() != 1 + output_count {
                for item in &items {
                    close_if_coroutine(py, item);
                }
                return Err(PyValueError::new_err(format!(
                    "COM sink callback returned {} item(s), expected {}",
                    items.len(),
                    1 + output_count
                )));
            }
            let mut pins = Vec::with_capacity(1 + output_count);
            let (ret_arg, ret_pin) = match pin_single_output(py, &items[0], "COM sink return value")
            {
                Ok(pair) => pair,
                Err(err) => {
                    for remaining in &items[1..] {
                        close_if_coroutine(py, remaining);
                    }
                    return Err(err);
                }
            };
            pins.push(ret_pin);
            let mut outputs = Vec::with_capacity(output_count);
            for (idx, item) in items[1..].iter().enumerate() {
                match pin_single_output(py, item, &format!("COM sink output {idx}")) {
                    Ok((pinned, pin)) => {
                        outputs.push(pinned);
                        pins.push(pin);
                    }
                    Err(err) => {
                        for remaining in &items[idx + 2..] {
                            close_if_coroutine(py, remaining);
                        }
                        detach_native(
                            py,
                            DetachedCallbackOutputCleanup {
                                return_value: Some(ret_arg),
                                outputs,
                                pins,
                            },
                            DetachedCallbackOutputCleanup::release,
                        );
                        return Err(err);
                    }
                }
            }
            Ok(DetachedSinkResult {
                hresult: S_OK,
                return_value: Some(ret_arg),
                outputs,
                pins,
            })
        }
        (CallbackReturnKind::Void, output_count) => {
            let Some(items) = extract_tuple_or_list(result) else {
                return Err(PyTypeError::new_err(format!(
                    "COM sink void callback with {output_count} output(s) must return a tuple or list"
                )));
            };
            if items.len() != output_count {
                for item in &items {
                    close_if_coroutine(py, item);
                }
                return Err(PyValueError::new_err(format!(
                    "COM sink callback returned {} item(s), expected {}",
                    items.len(),
                    output_count
                )));
            }
            let mut outputs = Vec::with_capacity(output_count);
            let mut pins = Vec::with_capacity(output_count);
            for (idx, item) in items.iter().enumerate() {
                match pin_single_output(py, item, &format!("COM sink output {idx}")) {
                    Ok((pinned, pin)) => {
                        outputs.push(pinned);
                        pins.push(pin);
                    }
                    Err(err) => {
                        for remaining in &items[idx + 1..] {
                            close_if_coroutine(py, remaining);
                        }
                        if !outputs.is_empty() || !pins.is_empty() {
                            detach_native(
                                py,
                                DetachedCallbackOutputCleanup {
                                    return_value: None,
                                    outputs,
                                    pins,
                                },
                                DetachedCallbackOutputCleanup::release,
                            );
                        }
                        return Err(err);
                    }
                }
            }
            Ok(DetachedSinkResult {
                hresult: S_OK,
                return_value: None,
                outputs,
                pins,
            })
        }
    }
}

fn invoke_sink_callback(
    cell: &ComSinkCallbackCell,
    weak_control: &Weak<ComSinkControl>,
    include_iid: bool,
    iid: GUID,
    vtable_index: usize,
    values: &[dynwinrt::com::Value],
    contract: CallbackContract,
) -> SinkCallbackResult {
    dynwinrt::diagnostics::catch_ffi_unwind(|| {
        if dynwinrt::com::borrowed::callbacks_suppressed() {
            if let Some(control) = weak_control.upgrade() {
                control.record_error(
                    "COM sink callbacks are forbidden during a native borrowed-copy transaction",
                );
            }
            return SinkCallbackResult::hresult(E_FAIL);
        }
        if cell.interpreter.is_stopping() {
            return SinkCallbackResult::hresult(E_FAIL);
        }

        // Clone inputs (including any IUnknown AddRef) strictly OFF-GIL before
        // attaching to Python.
        let owned_inputs: Vec<(dynwinrt::com::Value, bool)> = values
            .iter()
            .cloned()
            .map(|value| {
                let has_com = value_has_com_interfaces_off_gil(&value);
                (value, has_com)
            })
            .collect();
        let mut owned_inputs_slot = Some(owned_inputs);

        let py_outcome: Option<Result<DetachedSinkResult, HRESULT>> = with_python_callback(|py| {
            let inputs = owned_inputs_slot.take().unwrap_or_default();
            let Some(callback) = cell.clone_callback(py) else {
                if !inputs.is_empty() {
                    detach_native(py, NativeSend(inputs), drop);
                }
                return Err(E_FAIL);
            };

            let call_result: PyResult<DetachedSinkResult> = (|| {
                let callback_scope = CallbackPointerScope::new();
                let _scope_guard = CallbackScopeGuard {
                    scope: Arc::clone(&callback_scope),
                };
                let mut py_inputs: Vec<Py<DynComValue>> = Vec::with_capacity(inputs.len());
                let mut iter = inputs.into_iter();
                while let Some((val, has_com)) = iter.next() {
                    match DynComValue::from_callback_input(val, has_com, &callback_scope)
                        .and_then(|wrapped| Py::new(py, wrapped))
                    {
                        Ok(obj) => py_inputs.push(obj),
                        Err(err) => {
                            let rest: Vec<_> = iter.collect();
                            if !rest.is_empty() {
                                detach_native(py, NativeSend(rest), drop);
                            }
                            for existing in py_inputs {
                                let _ = existing.borrow(py).inner.release_detached(py);
                            }
                            return Err(err);
                        }
                    }
                }

                let mut raw_args: Vec<Py<PyAny>> =
                    Vec::with_capacity(py_inputs.len() + 1 + usize::from(include_iid));
                if include_iid {
                    raw_args.push(format!("{iid:?}").into_pyobject(py)?.into_any().unbind());
                }
                raw_args.push(vtable_index.into_pyobject(py)?.into_any().unbind());
                for arg in py_inputs {
                    raw_args.push(arg.into_any());
                }
                let args_tuple = PyTuple::new(py, raw_args)?;
                let py_result = callback.call1(py, &args_tuple)?;
                let parsed = parse_sink_callback_result(py, py_result.bind(py), contract)?;
                // Invalidate all callback-borrowed pointers immediately on return
                // (also guaranteed by `_scope_guard` on any early error/exception).
                drop(_scope_guard);
                // Drop args_tuple now while attached to Python; any unretained
                // borrowed interface DynComValue drops its ref off-GIL via
                // ComValueInner::drop -> drop_detached_if_attached. Any input
                // also returned as an output stays pinned by `parsed.pins`.
                drop(args_tuple);
                Ok(parsed)
            })();

            match call_result {
                Ok(detached) => Ok(detached),
                Err(error) => {
                    let hr = extract_failing_hresult(py, &error);
                    let message = if include_iid {
                        format!(
                            "Python COM object callback ({iid:?}, slot {vtable_index}): {error}"
                        )
                    } else {
                        format!("Python COM sink callback (slot {vtable_index}): {error}")
                    };
                    if let Some(control) = weak_control.upgrade() {
                        control.record_error(message);
                    }
                    error.write_unraisable(py, Some(callback.bind(py)));
                    Err(hr)
                }
            }
        });

        // If `with_python_callback` could not attach (e.g. shutdown), drop inputs off-GIL.
        drop(owned_inputs_slot);

        match py_outcome {
            None => SinkCallbackResult::hresult(E_FAIL),
            Some(Err(hr)) => SinkCallbackResult::hresult(hr),
            Some(Ok(detached)) => match detached.materialize_off_gil() {
                Ok(result) => result,
                Err(message) => {
                    if let Some(control) = weak_control.upgrade() {
                        control.record_error(message);
                    }
                    SinkCallbackResult::hresult(E_FAIL)
                }
            },
        }
    })
    .unwrap_or_else(|| {
        if let Some(control) = weak_control.upgrade() {
            control.record_error("Panic inside Python COM sink callback");
        }
        dynwinrt::diagnostics::stderr_ln!("[dynwinrt] panic inside Python COM sink callback");
        SinkCallbackResult::hresult(E_FAIL)
    })
}

// ======================================================================
// Per-thread COM apartment drain registry for COM sinks
// ======================================================================

struct TrackedApartmentSink {
    handle: Weak<SinkHandleInner>,
    control: Weak<ComSinkControl>,
    callback: Weak<ComSinkCallbackCell>,
}

impl TrackedApartmentSink {
    fn is_live(&self) -> bool {
        self.handle.strong_count() > 0
            || self.control.strong_count() > 0
            || self.callback.strong_count() > 0
    }
}

thread_local! {
    static COM_APARTMENT_SINKS: RefCell<Vec<TrackedApartmentSink>> =
        const { RefCell::new(Vec::new()) };
}

fn track_com_sink_if_in_apartment(inner: &Arc<SinkHandleInner>) -> bool {
    if total_managed_apartment_depth() == 0 {
        return false;
    }
    let pushed = COM_APARTMENT_SINKS
        .try_with(|list| {
            if let Ok(mut list) = list.try_borrow_mut() {
                if list.len() >= 256 {
                    list.retain(TrackedApartmentSink::is_live);
                }
                list.push(TrackedApartmentSink {
                    handle: Arc::downgrade(inner),
                    control: Arc::downgrade(&inner.control),
                    callback: Weak::clone(&inner.callback),
                });
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    if pushed {
        increment_tracked_handle(&inner.foreign_drops);
    }
    pushed
}

pub(crate) fn has_pending_apartment_sinks() -> bool {
    COM_APARTMENT_SINKS
        .try_with(|list| list.try_borrow().is_ok_and(|entries| !entries.is_empty()))
        .unwrap_or(false)
}

pub(crate) fn drain_com_apartment_sinks(py: Python<'_>) -> PyResult<bool> {
    let mut drained_any = false;
    for _ in 0..1024 {
        let batch = COM_APARTMENT_SINKS
            .try_with(|list| {
                list.try_borrow_mut()
                    .map(|mut entries| std::mem::take(&mut *entries))
                    .map_err(|_| {
                        PyRuntimeError::new_err(
                            "COM apartment sink registry is already borrowed on this thread",
                        )
                    })
            })
            .map_err(|_| {
                PyRuntimeError::new_err(
                    "COM apartment sink registry is unavailable during thread teardown",
                )
            })??;
        if batch.is_empty() {
            return Ok(drained_any);
        }

        // Preflight: fail closed if any sink handle has an in-flight lease or release.
        for entry in &batch {
            if let Some(inner) = entry.handle.upgrade() {
                let busy = inner.lease.load(Ordering::Acquire) != 0
                    || inner
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .releasing;
                if busy {
                    let _ = COM_APARTMENT_SINKS.try_with(|list| {
                        if let Ok(mut entries) = list.try_borrow_mut() {
                            entries.extend(batch);
                        }
                    });
                    return Err(PyRuntimeError::new_err(
                        "Cannot close ComApartment while a DynComSinkHandle operation is in flight on this thread",
                    ));
                }
            }
        }

        let mut remaining_on_error: Vec<TrackedApartmentSink> = Vec::new();
        let mut first_error: Option<PyErr> = None;
        for entry in batch.into_iter().rev() {
            if let Some(inner) = entry.handle.upgrade() {
                drained_any = true;
                if let Err(err) = inner.dispose_detached(py, true) {
                    remaining_on_error.push(entry);
                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                }
            } else {
                // Even if the Python DynComSinkHandle was dropped while a COM host
                // still retained an advised view, disconnect the control and clear
                // the callback cell before ComApartment releases COM host values.
                let kept_callback = entry.callback.upgrade();
                if let Some(control) = entry.control.upgrade() {
                    if !control.is_closed() {
                        drained_any = true;
                    }
                    control.disconnect();
                }
                if let Some(cell) = kept_callback {
                    drained_any = true;
                    cell.clear();
                }
            }
        }
        if let Some(err) = first_error {
            let _ = COM_APARTMENT_SINKS.try_with(|list| {
                if let Ok(mut entries) = list.try_borrow_mut() {
                    entries.extend(remaining_on_error);
                }
            });
            return Err(err);
        }
    }
    Err(PyRuntimeError::new_err(
        "COM apartment sink cleanup did not settle; retry on the owner thread.",
    ))
}

// ======================================================================
// SinkHandleInner & DynComSinkHandle
// ======================================================================

struct SinkHandleState {
    object: Option<IUnknown>,
    tracked: bool,
    releasing: bool,
}

struct SinkLeasePin {
    inner: Arc<SinkHandleInner>,
}

// Safety: holds only Arc<SinkHandleInner>, never any Python `'py` handle.
unsafe impl SameThreadNative for SinkLeasePin {}

impl Drop for SinkLeasePin {
    fn drop(&mut self) {
        self.inner.lease.fetch_sub(1, Ordering::AcqRel);
    }
}

struct ResetSinkReleasing<'a>(&'a Mutex<SinkHandleState>);

impl Drop for ResetSinkReleasing<'_> {
    fn drop(&mut self) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.releasing = false;
    }
}

pub(crate) struct SinkHandleInner {
    state: Mutex<SinkHandleState>,
    owner: ComOwner,
    foreign_drops: Option<Arc<ForeignComDropQueue>>,
    control: Arc<ComSinkControl>,
    callback: Weak<ComSinkCallbackCell>,
    interpreter: Arc<InterpreterState>,
    iids: Arc<[GUID]>,
    lease: AtomicIsize,
}

// Safety: `object` is always a pure-Rust `DynamicComSink` with atomic refcount
// (never an external STA COM proxy). All explicit handle operations verify
// `owner` against the current OS thread and COM apartment; `Drop` and GC
// `__clear__` release our pure-Rust `DynamicComSink` off-GIL and safely drop
// Python handler references through `ComSinkCallbackCell`.
unsafe impl Send for SinkHandleInner {}
unsafe impl Sync for SinkHandleInner {}

impl Drop for SinkHandleInner {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let was_tracked = std::mem::replace(&mut state.tracked, false);
        let object = state.object.take();
        let kept_callback = self.callback.upgrade();

        if let Some(object) = object {
            if self.interpreter.is_stopping() && !python_gil_usable() {
                std::mem::forget(object);
                log_unsafe_native_owner_drop();
            } else if dynwinrt::diagnostics::catch_ffi_unwind(|| {
                drop_detached_if_attached(NativeSend(object));
            })
            .is_none()
            {
                dynwinrt::diagnostics::stderr_ln!(
                    "[dynwinrt] panic while releasing DynComSinkHandle"
                );
            }
        }
        // Drop `kept_callback` AFTER releasing `object` and BEFORE decrementing
        // `tracked_live_handles`, so any apartment-bound `DynComValue` owned by
        // the Python handler is dropped/enqueued before ComApartment drain
        // observes `tracked_live_handles == 0`.
        dynwinrt::diagnostics::drop_ffi_unwind(
            kept_callback,
            "[dynwinrt] panic while dropping COM sink callback handle",
        );
        if was_tracked {
            decrement_tracked_handle(&self.foreign_drops);
        }
    }
}

impl SinkHandleInner {
    fn is_disconnected(&self) -> bool {
        self.interpreter.is_stopping() || self.control.is_closed()
    }

    fn is_released(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.object.is_none() && !state.releasing
    }

    fn acquire_shared_lease(self: &Arc<Self>) -> PyResult<SinkLeasePin> {
        let mut current = self.lease.load(Ordering::Acquire);
        loop {
            if current < 0 {
                return Err(PyRuntimeError::new_err(
                    "DynComSinkHandle is currently being released",
                ));
            }
            let next = current.checked_add(1).ok_or_else(|| {
                PyRuntimeError::new_err("DynComSinkHandle lease counter overflow")
            })?;
            match self.lease.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(SinkLeasePin {
                        inner: Arc::clone(self),
                    });
                }
                Err(observed) => current = observed,
            }
        }
    }

    fn to_value(self: &Arc<Self>, py: Python<'_>, operation: &str) -> PyResult<DynComValue> {
        drain_foreign_com_drops(Some(py));
        self.owner.verify_current(operation)?;
        let (raw_ptr, pin) = {
            let state = self
                .state
                .lock()
                .map_err(|_| PyRuntimeError::new_err("DynComSinkHandle state is poisoned"))?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComSinkHandle is currently being released",
                ));
            }
            let object = state.object.as_ref().ok_or_else(|| {
                PyRuntimeError::new_err(
                    "This DynComSinkHandle has been released and can no longer produce views",
                )
            })?;
            let pin = self.acquire_shared_lease()?;
            (object.as_raw(), pin)
        };
        let cloned = detach_native(py, (RawComPtr(raw_ptr), pin), |(ptr, pin)| {
            let res = (|| {
                let borrowed = unsafe { IUnknown::from_raw_borrowed(&ptr.0) }
                    .ok_or_else(|| windows::core::Error::from_hresult(E_POINTER))?;
                Ok::<IUnknown, windows::core::Error>(borrowed.clone())
            })();
            drop(pin);
            res
        })
        .map_err(map_com_windows_error)?;
        DynComValue::from_com_object(cloned)
    }

    fn disconnect(&self) {
        // Keep the callback cell alive across `control.disconnect()` so Python
        // decrefs execute outside `ComSinkControl`'s RwLock while on-GIL.
        let kept = self.callback.upgrade();
        self.control.disconnect();
        if let Some(cell) = kept {
            cell.clear();
        }
    }

    fn release_detached(&self, py: Python<'_>, check_owner: bool) -> PyResult<()> {
        drain_foreign_com_drops(Some(py));
        if check_owner {
            self.owner.verify_current("DynComSinkHandle.release()")?;
        }
        let (object, was_tracked) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| PyRuntimeError::new_err("DynComSinkHandle state is poisoned"))?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComSinkHandle release is already in progress",
                ));
            }
            if state.object.is_none() {
                return Ok(());
            }
            if self.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot release DynComSinkHandle while an operation is in flight",
                ));
            }
            state.releasing = true;
            let object = state.object.take();
            let was_tracked = std::mem::replace(&mut state.tracked, false);
            (object, was_tracked)
        };
        let _reset = ResetSinkReleasing(&self.state);
        let kept_callback = self.callback.upgrade();
        if let Some(object) = object {
            detach_native(py, NativeSend(object), drop);
        }
        // Clear `releasing` before dropping `kept_callback` so a Python handler's
        // `__del__` finalizer can reentrantly call `dispose()` / `release()`.
        drop(_reset);
        drop(kept_callback);
        if was_tracked {
            decrement_tracked_handle(&self.foreign_drops);
        }
        Ok(())
    }

    fn dispose_detached(&self, py: Python<'_>, check_owner: bool) -> PyResult<()> {
        drain_foreign_com_drops(Some(py));
        if check_owner {
            self.owner.verify_current("DynComSinkHandle.dispose()")?;
        }
        let (object, was_tracked) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| PyRuntimeError::new_err("DynComSinkHandle state is poisoned"))?;
            if state.releasing {
                return Err(PyRuntimeError::new_err(
                    "DynComSinkHandle disposal is already in progress",
                ));
            }
            if self.lease.load(Ordering::Acquire) != 0 {
                return Err(PyRuntimeError::new_err(
                    "Cannot dispose DynComSinkHandle while an operation is in flight",
                ));
            }
            state.releasing = true;
            let object = state.object.take();
            let was_tracked = std::mem::replace(&mut state.tracked, false);
            (object, was_tracked)
        };
        let _reset = ResetSinkReleasing(&self.state);
        let kept_callback = self.callback.upgrade();
        self.control.disconnect();
        if let Some(object) = object {
            detach_native(py, NativeSend(object), drop);
        }
        // Clear `releasing` before dropping the Python callback so handler
        // `__del__` finalizers can reentrantly call `dispose()` / `release()`.
        drop(_reset);
        if let Some(cell) = kept_callback {
            cell.clear();
        }
        if was_tracked {
            decrement_tracked_handle(&self.foreign_drops);
        }
        Ok(())
    }

    /// Used solely by GC `__clear__`: rechecks under lock that this handle
    /// still owns the unique native COM reference before breaking the cycle.
    fn dispose_if_unique_detached(&self, py: Python<'_>) -> PyResult<()> {
        let (object, was_tracked) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| PyRuntimeError::new_err("DynComSinkHandle state is poisoned"))?;
            if state.releasing
                || state.object.is_none()
                || self.lease.load(Ordering::Acquire) != 0
                || !self.control.has_unique_native_reference()
            {
                return Ok(());
            }
            state.releasing = true;
            let object = state.object.take();
            let was_tracked = std::mem::replace(&mut state.tracked, false);
            (object, was_tracked)
        };
        let _reset = ResetSinkReleasing(&self.state);
        let kept_callback = self.callback.upgrade();
        self.control.disconnect();
        if let Some(object) = object {
            detach_native(py, NativeSend(object), drop);
        }
        drop(_reset);
        if let Some(cell) = kept_callback {
            cell.clear();
        }
        if was_tracked {
            decrement_tracked_handle(&self.foreign_drops);
        }
        Ok(())
    }
}

/// Explicitly disposable, GC-cycle-aware owner handle for a Classic COM sink
/// or multi-interface canonical-`IUnknown` COM object.
#[pyclass(frozen, weakref, module = "dynwinrt.com")]
pub struct DynComSinkHandle {
    pub(crate) inner: Arc<SinkHandleInner>,
}

#[pymethods]
impl DynComSinkHandle {
    /// Return a new apartment-bound owned `+1` `DynComValue` view of this sink
    /// (the registered interface view for single-interface sinks, or canonical
    /// `IUnknown` identity for multi-interface COM objects).
    #[getter]
    fn value(&self, py: Python<'_>) -> PyResult<DynComValue> {
        self.inner.to_value(py, "DynComSinkHandle.value")
    }

    /// Return a new apartment-bound owned `+1` `DynComValue` view of this sink.
    fn to_value(&self, py: Python<'_>) -> PyResult<DynComValue> {
        self.inner.to_value(py, "DynComSinkHandle.to_value()")
    }

    /// Whether callbacks have been disconnected (explicitly, on final native
    /// release, on apartment exit, or during interpreter shutdown).
    #[getter]
    fn is_disconnected(&self) -> bool {
        self.inner.is_disconnected()
    }

    /// Alias for `is_disconnected`.
    #[getter]
    fn is_closed(&self) -> bool {
        self.inner.is_disconnected()
    }

    /// Whether this handle has released its own COM reference.
    #[getter]
    fn is_released(&self) -> bool {
        self.inner.is_released()
    }

    /// Registered interface IIDs implemented by this COM sink/object.
    #[getter]
    fn iids<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let items: Vec<WinGUID> = self.inner.iids.iter().copied().map(WinGUID).collect();
        PyTuple::new(py, items)
    }

    /// Disconnect callbacks immediately, dropping the captured Python handler
    /// while leaving any retained native COM views as disconnected stubs.
    fn disconnect(&self) {
        self.inner.disconnect();
    }

    /// Release this handle's own COM reference without disconnecting retained
    /// native views (unless this was the final COM reference).
    fn release(&self, py: Python<'_>) -> PyResult<()> {
        self.inner.release_detached(py, true)
    }

    /// Disconnect callbacks immediately and release this handle's COM reference.
    fn dispose(&self, py: Python<'_>) -> PyResult<()> {
        self.inner.dispose_detached(py, true)
    }

    /// Take and clear the most recent callback error recorded on this sink.
    fn take_error(&self) -> Option<String> {
        self.inner.control.take_error()
    }

    fn __enter__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<Self>> {
        {
            let borrowed = slf.borrow(py);
            borrowed
                .inner
                .owner
                .verify_current("DynComSinkHandle.__enter__()")?;
            if borrowed.inner.is_disconnected() {
                return Err(PyRuntimeError::new_err(
                    "Cannot enter a disconnected DynComSinkHandle",
                ));
            }
            if borrowed.inner.is_released() {
                return Err(PyRuntimeError::new_err(
                    "Cannot enter a released DynComSinkHandle",
                ));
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
        match self.inner.dispose_detached(py, true) {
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

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        // External native aliases are roots outside Python's object graph.
        // `try_lock` avoids GC deadlocks during reentrant teardown.
        if let Ok(state) = self.inner.state.try_lock()
            && !state.releasing
            && state.object.is_some()
            && self.inner.control.has_unique_native_reference()
            && let Some(callback) = self.inner.callback.upgrade()
            && let Ok(captured) = callback.callback_slot().try_lock()
            && let Some(captured) = captured.as_ref()
        {
            visit.call(captured)?;
        }
        Ok(())
    }

    fn __clear__(slf: &Bound<'_, Self>) {
        if let Err(error) = slf.get().inner.dispose_if_unique_detached(slf.py()) {
            error.write_unraisable(slf.py(), Some(slf.as_any()));
        }
    }

    fn __repr__(&self) -> String {
        format!(
            "DynComSinkHandle(interfaces={}, disconnected={}, released={})",
            self.inner.iids.len(),
            self.inner.is_disconnected(),
            self.inner.is_released(),
        )
    }
}

// ======================================================================
// Creation & callback pointer reading functions (`dynwinrt.com.abi`)
// ======================================================================

fn create_com_sink_with_interpreter(
    py: Python<'_>,
    interfaces: Vec<dynwinrt::com::Interface>,
    callback: Py<PyAny>,
    include_iid: bool,
    interpreter: Arc<InterpreterState>,
    wrap_context: bool,
) -> PyResult<DynComSinkHandle> {
    ensure_python_callbacks_open()?;
    if unsafe { pyo3::ffi::PyInterpreterState_Get() != pyo3::ffi::PyInterpreterState_Main() } {
        return Err(PyRuntimeError::new_err(
            "Classic COM sinks do not support Python subinterpreters",
        ));
    }
    if interpreter.is_stopping() {
        return Err(PyRuntimeError::new_err(
            "cannot create a COM sink while the interpreter is shutting down",
        ));
    }
    if interfaces.is_empty() {
        return Err(PyValueError::new_err(
            "COM object requires at least one DynComInterface",
        ));
    }
    require_sync_com_sink_callable(py, callback.bind(py))?;
    let owner = ComOwner::require_initialized()?;
    let owner_thread = thread::current().id();

    let wrapped = if wrap_context {
        wrap_python_callback_context(py, callback)?
    } else {
        callback
    };
    let cell = ComSinkCallbackCell::new(wrapped, Arc::clone(&interpreter));
    let iids: Arc<[GUID]> = interfaces.iter().map(|iface| iface.iid()).collect();

    let make_callback = {
        let cell = Arc::clone(&cell);
        move |weak_control: Weak<ComSinkControl>| -> dynwinrt::com::SinkCallback {
            // Retained COM views can keep the callback connected after handle.release().
            let live = LiveGuard::new(&diagnostics::COM_SINKS);
            Arc::new(move |iid, vtable_index, values, contract| {
                let _live = &live;
                invoke_sink_callback(
                    &cell,
                    &weak_control,
                    include_iid,
                    iid,
                    vtable_index,
                    values,
                    contract,
                )
            })
        }
    };

    // Keep `cell` alive on the Python stack across `detach_native` so any
    // error-path `control.disconnect()` inside core only decrements the Arc
    // count off-GIL; `cell.clear()` then releases the Python callback on-GIL.
    let dispatch_options = SinkDispatchOptions::new().with_owned_variant_inputs(true);
    let created = detach_native(
        py,
        NativeSend((interfaces, make_callback)),
        move |NativeSend((interfaces, make_callback))| {
            let res = if include_iid {
                dynwinrt::com::create_object_handle_with_options(
                    &interfaces,
                    Some(owner_thread),
                    dispatch_options,
                    make_callback,
                )
            } else {
                dynwinrt::com::create_sink_handle_with_options(
                    &interfaces[0],
                    Some(owner_thread),
                    dispatch_options,
                    make_callback,
                )
            };
            res.map(NativeSend)
        },
    );
    let (object, control) = match created {
        Ok(NativeSend(pair)) => pair,
        Err(err) => {
            cell.clear();
            return Err(map_com_error(err));
        }
    };

    if let Err(err) = interpreter.register_com_sink(&control, &cell) {
        control.disconnect();
        detach_native(py, NativeSend(object), drop);
        cell.clear();
        return Err(err);
    }
    if let Err(err) = ensure_python_callbacks_open() {
        control.disconnect();
        detach_native(py, NativeSend(object), drop);
        cell.clear();
        return Err(err);
    }

    let inner = Arc::new(SinkHandleInner {
        state: Mutex::new(SinkHandleState {
            object: Some(object),
            tracked: false,
            releasing: false,
        }),
        owner,
        foreign_drops: current_thread_foreign_drops(),
        control,
        callback: Arc::downgrade(&cell),
        interpreter,
        iids,
        lease: AtomicIsize::new(0),
    });
    if track_com_sink_if_in_apartment(&inner) {
        inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .tracked = true;
    }
    Ok(DynComSinkHandle { inner })
}

/// Create a synchronous single-interface Classic COM sink returning a
/// disposable `DynComSinkHandle`.
///
/// The callback is invoked synchronously on the creating apartment thread as
/// `callback(vtable_index: int, *args: DynComValue)`.
#[pyfunction]
pub(crate) fn create_sink_handle(
    py: Python<'_>,
    interface: &DynComInterface,
    callback: Py<PyAny>,
) -> PyResult<DynComSinkHandle> {
    let interpreter = implementation_interpreter(py)?;
    create_com_sink_with_interpreter(
        py,
        vec![interface.inner().clone()],
        callback,
        false,
        interpreter,
        true,
    )
}

/// Create a synchronous multi-interface canonical-`IUnknown` Classic COM object
/// returning a disposable `DynComSinkHandle`.
///
/// The callback is invoked synchronously on the creating apartment thread as
/// `callback(interface_iid: str, vtable_index: int, *args: DynComValue)`.
#[pyfunction]
pub(crate) fn create_object_handle(
    py: Python<'_>,
    interfaces: &Bound<'_, PyAny>,
    callback: Py<PyAny>,
) -> PyResult<DynComSinkHandle> {
    let seq = interfaces.cast::<PySequence>().map_err(|_| {
        PyTypeError::new_err(
            "create_object_handle() interfaces must be a sequence of DynComInterface",
        )
    })?;
    let len = seq.len()?;
    if len == 0 {
        return Err(PyValueError::new_err(
            "create_object_handle() requires at least one DynComInterface",
        ));
    }
    let mut native_interfaces = Vec::with_capacity(len);
    for idx in 0..len {
        let item = seq.get_item(idx)?;
        let iface = item.cast::<DynComInterface>().map_err(|_| {
            PyTypeError::new_err(format!(
                "create_object_handle() interface {idx} must be a DynComInterface, not {}",
                item.get_type()
                    .name()
                    .map_or_else(|_| "unknown".to_string(), |n| n.to_string())
            ))
        })?;
        native_interfaces.push(iface.get().inner().clone());
    }
    let interpreter = implementation_interpreter(py)?;
    create_com_sink_with_interpreter(py, native_interfaces, callback, true, interpreter, true)
}

/// Read a NUL-terminated UTF-16 string pointer (`PCWSTR`) passed to a COM sink callback.
#[pyfunction]
pub(crate) fn copy_callback_wide_string(value: &DynComValue) -> PyResult<Option<String>> {
    value.read_callback_wide_string()
}

/// Read a NUL-terminated ANSI string pointer (`PCSTR`) passed to a COM sink callback.
#[pyfunction]
pub(crate) fn copy_callback_ansi_string(value: &DynComValue) -> PyResult<Option<String>> {
    value.read_callback_ansi_string()
}

/// Copy a `GUID` from a `REFGUID`/`REFIID` pointer passed to a COM sink callback.
#[pyfunction]
pub(crate) fn copy_callback_guid(value: &DynComValue) -> PyResult<WinGUID> {
    value.read_callback_guid()
}

/// Read a `BSTR` value passed to a COM sink callback (preserving embedded NULs).
#[pyfunction]
pub(crate) fn copy_callback_bstr(value: &DynComValue) -> PyResult<Option<String>> {
    value.callback_bstr()
}

// ======================================================================
// Rust unit tests (every test uses per-thread STA; never touches global MTA)
// ======================================================================

#[cfg(test)]
mod tests {
    use std::sync::{
        Barrier,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    use dynwinrt::com::{ApartmentType, InterfaceBase, MethodSignature, Type, enter_com_apartment};
    use pyo3::types::PyDict;
    use windows::Win32::Foundation::E_ACCESSDENIED;

    use super::*;
    use crate::runtime::TABLE;

    fn run_on_sta_thread<F, R>(f: F) -> R
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        thread::spawn(move || {
            let _apt =
                enter_com_apartment(ApartmentType::SingleThreaded).expect("enter STA apartment");
            f()
        })
        .join()
        .expect("STA test thread panicked")
    }

    #[test]
    fn sink_handle_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<DynComSinkHandle>();
        assert_send_sync::<SinkHandleInner>();
    }

    #[test]
    fn sink_rejects_async_and_coroutine_returning_callbacks() {
        let _serial = crate::errors::UNRAISABLE_HOOK_TEST_LOCK.lock().unwrap();
        Python::initialize();
        run_on_sta_thread(|| {
            Python::attach(|py| {
                let iid = GUID::from_u128(0x1111_2222_3333_4444_5555_6666_7777_0001);
                let iface = dynwinrt::com::register_interface(
                    &TABLE,
                    "Tests.IAsyncRejectSink",
                    iid,
                    InterfaceBase::IUnknown,
                )
                .add_method("Ping", MethodSignature::new(&TABLE));

                let globals = PyDict::new(py);
                py.run(
                    c"
async def async_cb(slot):
    return 0

class AsyncCallable:
    async def __call__(self, slot):
        return 0

async def _inner():
    return 0

def returns_coro(slot):
    return _inner()
",
                    Some(&globals),
                    None,
                )
                .unwrap();

                let interp = Arc::new(InterpreterState::default());
                let async_cb = globals.get_item("async_cb").unwrap().unwrap().unbind();
                let err = create_com_sink_with_interpreter(
                    py,
                    vec![iface.clone()],
                    async_cb,
                    false,
                    Arc::clone(&interp),
                    false,
                )
                .err()
                .expect("async def must be rejected");
                assert!(err.is_instance_of::<PyTypeError>(py));

                let async_callable = globals
                    .get_item("AsyncCallable")
                    .unwrap()
                    .unwrap()
                    .call0()
                    .unwrap()
                    .unbind();
                let err = create_com_sink_with_interpreter(
                    py,
                    vec![iface.clone()],
                    async_callable,
                    false,
                    Arc::clone(&interp),
                    false,
                )
                .err()
                .expect("async __call__ must be rejected");
                assert!(err.is_instance_of::<PyTypeError>(py));

                let returns_coro = globals.get_item("returns_coro").unwrap().unwrap().unbind();
                let handle = create_com_sink_with_interpreter(
                    py,
                    vec![iface.clone()],
                    returns_coro,
                    false,
                    Arc::clone(&interp),
                    false,
                )
                .unwrap();
                let view = handle.inner.to_value(py, "test").unwrap();
                let (raw, pin, slot) = view.pin_receiver_with_context("test").unwrap();

                let captured = PyList::empty(py);
                let sys = py.import("sys").unwrap();
                let prev_hook = sys.getattr("unraisablehook").unwrap();
                sys.setattr("unraisablehook", captured.getattr("append").unwrap())
                    .unwrap();

                let method = iface.method(3).unwrap();
                let invoke_res =
                    detach_native(py, (RawComPtr(raw), pin, slot), move |(ptr, pin, slot)| {
                        let res = unsafe { method.invoke(ptr.0, &[]) };
                        drop(slot);
                        drop(pin);
                        res
                    });

                sys.setattr("unraisablehook", prev_hook).unwrap();

                match invoke_res {
                    Err(dynwinrt::Error::WindowsError(e)) => assert_eq!(e.code(), E_FAIL),
                    other => panic!("expected E_FAIL for coroutine return, got {other:?}"),
                }
                assert_eq!(captured.len(), 1);
                let recorded = handle.inner.control.take_error().unwrap();
                assert!(recorded.contains("coroutine"), "{recorded}");

                view.release_for_test(py).unwrap();
                handle.inner.dispose_detached(py, true).unwrap();
            });
        });
    }

    #[test]
    fn sink_exception_maps_hresult_and_shutdown_disconnects() {
        let _serial = crate::errors::UNRAISABLE_HOOK_TEST_LOCK.lock().unwrap();
        Python::initialize();
        run_on_sta_thread(|| {
            Python::attach(|py| {
                let iid = GUID::from_u128(0x1111_2222_3333_4444_5555_6666_7777_0002);
                let iface = dynwinrt::com::register_interface(
                    &TABLE,
                    "Tests.IExceptionSink",
                    iid,
                    InterfaceBase::IUnknown,
                )
                .add_method("Boom", MethodSignature::new(&TABLE));

                let globals = PyDict::new(py);
                py.run(
                    c"
def boom(slot):
    err = OSError('access denied')
    err.winerror = -2147024891  # E_ACCESSDENIED
    raise err
",
                    Some(&globals),
                    None,
                )
                .unwrap();

                let interp = Arc::new(InterpreterState::default());
                let boom = globals.get_item("boom").unwrap().unwrap().unbind();
                let handle = create_com_sink_with_interpreter(
                    py,
                    vec![iface.clone()],
                    boom,
                    false,
                    Arc::clone(&interp),
                    false,
                )
                .unwrap();
                let view = handle.inner.to_value(py, "test").unwrap();
                let (raw, pin, slot) = view.pin_receiver_with_context("test").unwrap();

                let captured = PyList::empty(py);
                let sys = py.import("sys").unwrap();
                let prev_hook = sys.getattr("unraisablehook").unwrap();
                sys.setattr("unraisablehook", captured.getattr("append").unwrap())
                    .unwrap();

                let method = iface.method(3).unwrap();
                let invoke_res =
                    detach_native(py, (RawComPtr(raw), pin, slot), move |(ptr, pin, slot)| {
                        let res = unsafe { method.invoke(ptr.0, &[]) };
                        drop(slot);
                        drop(pin);
                        res
                    });

                sys.setattr("unraisablehook", prev_hook).unwrap();

                match invoke_res {
                    Err(dynwinrt::Error::WindowsError(e)) => assert_eq!(e.code(), E_ACCESSDENIED),
                    other => panic!("expected E_ACCESSDENIED, got {other:?}"),
                }
                assert_eq!(captured.len(), 1);
                assert!(handle.inner.control.take_error().is_some());

                // Interpreter shutdown disconnects all registered COM sinks immediately.
                interp.shutdown();
                assert!(handle.inner.is_disconnected());

                let (raw2, pin2, slot2) = view.pin_receiver_with_context("test").unwrap();
                let method2 = iface.method(3).unwrap();
                let post_shutdown = detach_native(
                    py,
                    (RawComPtr(raw2), pin2, slot2),
                    move |(ptr, pin, slot)| {
                        let res = unsafe { method2.invoke(ptr.0, &[]) };
                        drop(slot);
                        drop(pin);
                        res
                    },
                );
                match post_shutdown {
                    Err(dynwinrt::Error::WindowsError(e)) => assert_eq!(e.code(), E_FAIL),
                    other => panic!("expected E_FAIL after shutdown, got {other:?}"),
                }

                view.release_for_test(py).unwrap();
                handle.inner.dispose_detached(py, true).unwrap();
            });
        });
    }

    #[test]
    fn sink_concurrent_disconnect_while_invoking_is_race_free() {
        Python::initialize();
        run_on_sta_thread(|| {
            Python::attach(|py| {
                let iid = GUID::from_u128(0x1111_2222_3333_4444_5555_6666_7777_0003);
                let iface = dynwinrt::com::register_interface(
                    &TABLE,
                    "Tests.IConcurrentDisconnectSink",
                    iid,
                    InterfaceBase::IUnknown,
                )
                .add_method(
                    "Tick",
                    MethodSignature::new(&TABLE).add_in(Type::winrt(TABLE.i32_type())),
                );

                let globals = PyDict::new(py);
                py.run(
                    c"
count = 0
def tick(slot, v):
    global count
    count += v.to_int()
    return 0
",
                    Some(&globals),
                    None,
                )
                .unwrap();

                let interp = Arc::new(InterpreterState::default());
                let tick = globals.get_item("tick").unwrap().unwrap().unbind();
                let handle = create_com_sink_with_interpreter(
                    py,
                    vec![iface.clone()],
                    tick,
                    false,
                    Arc::clone(&interp),
                    false,
                )
                .unwrap();
                let view = handle.inner.to_value(py, "test").unwrap();
                let (raw, pin, slot) = view.pin_receiver_with_context("test").unwrap();

                let barrier = Arc::new(Barrier::new(2));
                let b_worker = Arc::clone(&barrier);
                let ctrl = Arc::clone(&handle.inner.control);
                let done = Arc::new(AtomicBool::new(false));
                let done_worker = Arc::clone(&done);
                let disconnector = thread::spawn(move || {
                    b_worker.wait();
                    ctrl.disconnect();
                    done_worker.store(true, Ordering::Release);
                });

                let method = iface.method(3).unwrap();
                let succeeded = Arc::new(AtomicUsize::new(0));
                let failed_closed = Arc::new(AtomicUsize::new(0));
                let s_clone = Arc::clone(&succeeded);
                let f_clone = Arc::clone(&failed_closed);
                detach_native(py, (RawComPtr(raw), pin, slot), move |(ptr, pin, slot)| {
                    barrier.wait();
                    for i in 0..200 {
                        let res = unsafe {
                            method.invoke_values_with_output_kinds(
                                ptr.0,
                                &[dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(1))],
                            )
                        };
                        match res {
                            Ok(_) => {
                                s_clone.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(dynwinrt::Error::WindowsError(e)) if e.code() == E_FAIL => {
                                f_clone.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(other) => {
                                panic!("unexpected error on iteration {i}: {other:?}");
                            }
                        }
                    }
                    // Join off-GIL: `ctrl.disconnect()` may drop the last strong
                    // `Arc<ComSinkCallbackCell>`, whose `Drop` attaches to the GIL.
                    disconnector.join().unwrap();
                    // Deterministically verify post-disconnect fail-closed even if the
                    // race loop finished before `disconnector` executed `disconnect()`.
                    let post_disconnect = unsafe {
                        method.invoke_values_with_output_kinds(
                            ptr.0,
                            &[dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(1))],
                        )
                    };
                    drop(slot);
                    drop(pin);
                    match post_disconnect {
                        Err(dynwinrt::Error::WindowsError(e)) => assert_eq!(e.code(), E_FAIL),
                        other => panic!("expected E_FAIL after disconnect, got {other:?}"),
                    }
                });

                assert!(done.load(Ordering::Acquire));
                assert!(handle.inner.is_disconnected());
                assert_eq!(
                    succeeded.load(Ordering::Relaxed) + failed_closed.load(Ordering::Relaxed),
                    200
                );

                view.release_for_test(py).unwrap();
                handle.inner.dispose_detached(py, true).unwrap();
            });
        });
    }

    #[test]
    fn sink_multi_interface_object_has_canonical_iunknown_and_gc_cycle_breaks() {
        Python::initialize();
        run_on_sta_thread(|| {
            Python::attach(|py| {
                let iid_a = GUID::from_u128(0x1111_2222_3333_4444_5555_6666_7777_0010);
                let iid_b = GUID::from_u128(0x1111_2222_3333_4444_5555_6666_7777_0011);
                let iface_a = dynwinrt::com::register_interface(
                    &TABLE,
                    "Tests.IMultiA",
                    iid_a,
                    InterfaceBase::IUnknown,
                )
                .add_method(
                    "Add",
                    MethodSignature::new(&TABLE)
                        .add_in(Type::winrt(TABLE.i32_type()))
                        .add_out(Type::winrt(TABLE.i32_type())),
                );
                let iface_b = dynwinrt::com::register_interface(
                    &TABLE,
                    "Tests.IMultiB",
                    iid_b,
                    InterfaceBase::IUnknown,
                )
                .add_method(
                    "Mul",
                    MethodSignature::new(&TABLE)
                        .add_in(Type::winrt(TABLE.i32_type()))
                        .returns(Type::winrt(TABLE.i32_type())),
                );

                let globals = PyDict::new(py);
                globals
                    .set_item("DynComValue", py.get_type::<DynComValue>())
                    .unwrap();
                globals.set_item("IID_A", format!("{iid_a:?}")).unwrap();
                globals.set_item("IID_B", format!("{iid_b:?}")).unwrap();
                py.run(
                    c"
class Handler:
    def __init__(self):
        self.owner = None
    def dispatch(self, iid, slot, val):
        if iid == IID_A:
            return (0, DynComValue.from_i32(val.to_int() + 10))
        if iid == IID_B:
            return DynComValue.from_i32(val.to_int() * 3)
        raise RuntimeError(f'unexpected iid {iid}')
",
                    Some(&globals),
                    None,
                )
                .unwrap();

                let handler = globals
                    .get_item("Handler")
                    .unwrap()
                    .unwrap()
                    .call0()
                    .unwrap();
                let interp = Arc::new(InterpreterState::default());
                let handle = Py::new(
                    py,
                    create_com_sink_with_interpreter(
                        py,
                        vec![iface_a.clone(), iface_b.clone()],
                        handler.getattr("dispatch").unwrap().unbind(),
                        true,
                        Arc::clone(&interp),
                        false,
                    )
                    .unwrap(),
                )
                .unwrap();
                // Create Python GC cycle: handler -> handle -> Native Sink -> handler
                handler.setattr("owner", handle.clone_ref(py)).unwrap();

                let weakref = py.import("weakref").unwrap();
                let handler_weak = weakref.call_method1("ref", (&handler,)).unwrap();
                let handle_weak = weakref.call_method1("ref", (handle.bind(py),)).unwrap();

                // Verify QI canonical IUnknown identity and both interface dispatch paths.
                let identity = handle.borrow(py).inner.to_value(py, "test").unwrap();
                let (id_raw, id_pin, id_slot) = identity.pin_receiver_with_context("test").unwrap();
                let (add_res, mul_res, same_identity) = detach_native(
                    py,
                    (RawComPtr(id_raw), id_pin, id_slot),
                    move |(ptr, pin, slot)| {
                        let unk = unsafe { IUnknown::from_raw_borrowed(&ptr.0) }.unwrap();
                        let mut ptr_a = std::ptr::null_mut();
                        let mut ptr_b = std::ptr::null_mut();
                        unsafe { unk.query(&iid_a, &mut ptr_a) }.ok().unwrap();
                        unsafe { unk.query(&iid_b, &mut ptr_b) }.ok().unwrap();
                        let view_a = unsafe { IUnknown::from_raw(ptr_a) };
                        let view_b = unsafe { IUnknown::from_raw(ptr_b) };

                        let mut unk_from_a = std::ptr::null_mut();
                        let mut unk_from_b = std::ptr::null_mut();
                        unsafe { view_a.query(&IUnknown::IID, &mut unk_from_a) }
                            .ok()
                            .unwrap();
                        unsafe { view_b.query(&IUnknown::IID, &mut unk_from_b) }
                            .ok()
                            .unwrap();
                        let same = unk_from_a == unk_from_b && unk_from_a == ptr.0;
                        unsafe {
                            drop(IUnknown::from_raw(unk_from_a));
                            drop(IUnknown::from_raw(unk_from_b));
                        }

                        let r_a = unsafe {
                            iface_a.method(3).unwrap().invoke_values_with_output_kinds(
                                view_a.as_raw(),
                                &[dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(5))],
                            )
                        }
                        .unwrap();
                        let r_b = unsafe {
                            iface_b.method(3).unwrap().invoke_values_with_output_kinds(
                                view_b.as_raw(),
                                &[dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(7))],
                            )
                        }
                        .unwrap();
                        drop(view_a);
                        drop(view_b);
                        drop(slot);
                        drop(pin);
                        (r_a, r_b, same)
                    },
                );
                assert!(same_identity);
                assert!(matches!(
                    add_res[0].0,
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(15))
                ));
                assert!(matches!(
                    mul_res[0].0,
                    dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(21))
                ));

                // While external `identity` view exists, GC must NOT break the cycle.
                let gc_mod = py.import("gc").unwrap();
                drop(handler);
                drop(handle);
                gc_mod.call_method0("collect").unwrap();
                assert!(!handler_weak.call0().unwrap().is_none());
                assert!(!handle_weak.call0().unwrap().is_none());

                // Once `identity` view is released, native_ref_count == 1 -> GC breaks cycle!
                identity.release_for_test(py).unwrap();
                gc_mod.call_method0("collect").unwrap();
                assert!(handle_weak.call0().unwrap().is_none());
                assert!(handler_weak.call0().unwrap().is_none());
            });
        });
    }
}
