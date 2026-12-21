// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::path::PathBuf;
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
};

use dynwinrt::{
    WinRtImplementation, WinRtImplementationCallback, WinRtImplementationPlan,
    WinRtInterfaceDefinition, WinRtMethodDefinition, WinRtThreadingPolicy,
};
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::pyclass::{PyTraverseError, PyVisit};
use pyo3::types::PyList;
use windows::core::{Error, HRESULT};

use crate::errors::{map_dynwinrt_error, map_windows_error};
use crate::runtime::{
    DetachedValue, DynWinRTMethodSig, DynWinRTType, DynWinRTValue,
    PYWINRT_E_UNRAISABLE_PYTHON_EXCEPTION, WinGUID, callback_native_argument, detach_native,
    ensure_python_callbacks_open, log_unsafe_native_owner_drop, native_outputs, python_gil_usable,
    track_native_owner, tracked_detached_value, with_python_callback, with_python_drop_gil,
    wrap_python_callback_context,
};

const RO_E_CLOSED: HRESULT = HRESULT(0x80000013_u32 as i32);
const E_FAIL: HRESULT = HRESULT(0x80004005_u32 as i32);

fn closed_error() -> Error {
    Error::new(
        RO_E_CLOSED,
        "Python WinRT implementation callbacks are disconnected or the interpreter is shutting down",
    )
}

#[pyclass(frozen, from_py_object, module = "dynwinrt")]
#[derive(Clone)]
pub struct DynWinRTImplementationMethod(WinRtMethodDefinition);

#[pymethods]
impl DynWinRTImplementationMethod {
    #[new]
    fn new(name: String, vtable_index: usize, signature: &DynWinRTMethodSig) -> Self {
        Self(WinRtMethodDefinition {
            name,
            vtable_index,
            signature: signature.0.clone(),
        })
    }

    #[getter]
    fn name(&self) -> &str {
        &self.0.name
    }

    #[getter]
    fn vtable_index(&self) -> usize {
        self.0.vtable_index
    }

    #[getter]
    fn signature(&self) -> DynWinRTMethodSig {
        DynWinRTMethodSig(self.0.signature.clone())
    }
}

#[pyclass(frozen, from_py_object, module = "dynwinrt")]
#[derive(Clone)]
pub struct DynWinRTInterfacePlan(pub(crate) WinRtInterfaceDefinition);

#[pymethods]
impl DynWinRTInterfacePlan {
    #[staticmethod]
    #[pyo3(
        signature = (name, interface_type, methods, required_iids=Vec::new()),
        text_signature = "(name, interface_type, methods, required_iids=())"
    )]
    fn create(
        name: String,
        interface_type: &DynWinRTType,
        methods: Vec<DynWinRTImplementationMethod>,
        required_iids: Vec<WinGUID>,
    ) -> PyResult<Self> {
        let definition = WinRtInterfaceDefinition {
            name,
            interface_type: interface_type.0.clone(),
            required_iids: required_iids.into_iter().map(|iid| iid.0).collect(),
            methods: methods.into_iter().map(|method| method.0).collect(),
        };
        WinRtImplementationPlan::validate_interface(&definition).map_err(map_windows_error)?;
        Ok(Self(definition))
    }

    #[getter]
    fn name(&self) -> &str {
        &self.0.name
    }

    #[getter]
    fn interface_type(&self) -> DynWinRTType {
        DynWinRTType(self.0.interface_type.clone())
    }

    #[getter]
    fn methods(&self) -> Vec<DynWinRTImplementationMethod> {
        self.0
            .methods
            .iter()
            .cloned()
            .map(DynWinRTImplementationMethod)
            .collect()
    }

    #[getter]
    fn required_iids(&self) -> Vec<WinGUID> {
        self.0.required_iids.iter().copied().map(WinGUID).collect()
    }
}

#[derive(Default)]
pub(crate) struct InterpreterState {
    stopping: AtomicBool,
    callbacks: Mutex<Vec<Weak<CallbackCell>>>,
    com_sinks: Mutex<
        Vec<(
            Weak<dynwinrt::com::ComSinkControl>,
            Weak<crate::com_sink::ComSinkCallbackCell>,
        )>,
    >,
}

impl InterpreterState {
    pub(crate) fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    pub(crate) fn register(&self, callback: &Arc<CallbackCell>) -> PyResult<()> {
        let mut callbacks = self.callbacks.lock().map_err(|_| {
            PyRuntimeError::new_err("WinRT implementation shutdown registry is poisoned")
        })?;
        if self.stopping.load(Ordering::Acquire) {
            return Err(PyRuntimeError::new_err(
                "cannot create a WinRT implementation while the interpreter is shutting down",
            ));
        }
        callbacks.retain(|callback| callback.strong_count() != 0);
        callbacks.push(Arc::downgrade(callback));
        Ok(())
    }

    pub(crate) fn register_com_sink(
        &self,
        control: &Arc<dynwinrt::com::ComSinkControl>,
        callback: &Arc<crate::com_sink::ComSinkCallbackCell>,
    ) -> PyResult<()> {
        let mut sinks = self
            .com_sinks
            .lock()
            .map_err(|_| PyRuntimeError::new_err("COM sink shutdown registry is poisoned"))?;
        if self.stopping.load(Ordering::Acquire) {
            return Err(PyRuntimeError::new_err(
                "cannot create a COM sink while the interpreter is shutting down",
            ));
        }
        sinks.retain(|(ctrl, cb)| ctrl.strong_count() != 0 || cb.strong_count() != 0);
        sinks.push((Arc::downgrade(control), Arc::downgrade(callback)));
        Ok(())
    }

    pub(crate) fn shutdown(&self) {
        self.stopping.store(true, Ordering::Release);
        let com_sinks = {
            let mut registry = self
                .com_sinks
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            std::mem::take(&mut *registry)
        };
        for (control, callback) in com_sinks {
            // Keep the cell alive across `control.disconnect()` so Python decrefs
            // execute outside any native control lock.
            let kept = callback.upgrade();
            if let Some(control) = control.upgrade() {
                control.disconnect();
            }
            if let Some(cell) = kept {
                cell.clear();
            }
        }
        let callbacks = {
            let mut registry = self
                .callbacks
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            std::mem::take(&mut *registry)
        };
        for callback in callbacks {
            if let Some(callback) = callback.upgrade() {
                callback.clear();
            }
        }
    }
}

#[pyclass(frozen, name = "_DynWinRTImplementationRuntime")]
struct ImplementationRuntime(Arc<InterpreterState>);

#[pymethods]
impl ImplementationRuntime {
    fn shutdown(&self) {
        self.0.shutdown();
    }
}

pub(crate) struct CallbackCell {
    // Exactly one Python reference is shared by the native callback and the GC
    // visitor. The owner and shutdown registry hold only Weak references here.
    callback: Mutex<Option<Py<PyAny>>>,
    interpreter: Arc<InterpreterState>,
}

impl Drop for CallbackCell {
    fn drop(&mut self) {
        let Some(callback) = self
            .callback
            .get_mut()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        else {
            return;
        };
        if self.interpreter.stopping.load(Ordering::Acquire) {
            std::mem::forget(callback);
            log_unsafe_native_owner_drop();
            return;
        }
        if python_gil_usable() {
            drop(callback);
            return;
        }
        // A native worker thread (such as the Windows thread pool) often releases
        // the last COM reference without holding the GIL. Attach through the
        // shutdown-synchronized gate (without marking a native callback frame)
        // when Python is still alive, and quarantine only after shutdown/finalization.
        let mut callback = Some(callback);
        let dropped = with_python_drop_gil(|_py| {
            drop(callback.take());
        })
        .is_some();
        if !dropped && let Some(callback) = callback.take() {
            std::mem::forget(callback);
            log_unsafe_native_owner_drop();
        }
    }
}

impl CallbackCell {
    #[cfg(test)]
    pub(crate) fn standalone(callback: Py<PyAny>) -> Arc<Self> {
        Arc::new(Self {
            callback: Mutex::new(Some(callback)),
            interpreter: Arc::new(InterpreterState::default()),
        })
    }

    pub(crate) fn clone_callback(&self, py: Python<'_>) -> windows::core::Result<Py<PyAny>> {
        if self.interpreter.stopping.load(Ordering::Acquire) {
            return Err(closed_error());
        }
        self.callback
            .lock()
            .map_err(|_| Error::new(E_FAIL, "Python WinRT callback state is poisoned"))?
            .as_ref()
            .map(|callback| callback.clone_ref(py))
            .ok_or_else(closed_error)
    }

    fn clear(&self) {
        let callback = self
            .callback
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        // Decref may execute a handler's finalizer and reenter dispose().
        drop(callback);
    }

    pub(crate) fn callback_slot(&self) -> &Mutex<Option<Py<PyAny>>> {
        &self.callback
    }

    pub(crate) fn invoke_override(
        &self,
        vtable_index: usize,
        args: &[dynwinrt::WinRTValue],
    ) -> windows::core::Result<Vec<dynwinrt::WinRTValue>> {
        if self.interpreter.stopping.load(Ordering::Acquire) {
            return Err(closed_error());
        }
        with_python_callback(|py| {
            let callback = self.clone_callback(py)?;
            let result = (|| -> PyResult<Vec<dynwinrt::WinRTValue>> {
                let inputs = args
                    .iter()
                    .map(|value| callback_native_argument(py, value.clone()))
                    .collect::<PyResult<Vec<_>>>()?;
                let inputs = PyList::new(py, inputs)?;
                let outputs = callback.call1(py, (vtable_index, inputs))?;
                native_outputs(py, "override callback", outputs.extract(py)?)
            })();
            result.map_err(|error| {
                let message =
                    format!("Python WinRT override callback at slot {vtable_index}: {error}");
                error.write_unraisable(py, Some(callback.bind(py)));
                Error::new(PYWINRT_E_UNRAISABLE_PYTHON_EXCEPTION, message)
            })
        })
        .unwrap_or_else(|| Err(closed_error()))
    }

    fn invoke(
        &self,
        interface_index: usize,
        vtable_index: usize,
        args: &[dynwinrt::WinRTValue],
    ) -> windows::core::Result<Vec<dynwinrt::WinRTValue>> {
        if self.interpreter.stopping.load(Ordering::Acquire) {
            return Err(closed_error());
        }
        with_python_callback(|py| {
            let callback = self.clone_callback(py)?;
            let result = (|| -> PyResult<Vec<dynwinrt::WinRTValue>> {
                let inputs = args
                    .iter()
                    .map(|value| callback_native_argument(py, value.clone()))
                    .collect::<PyResult<Vec<_>>>()?;
                let inputs = PyList::new(py, inputs)?;
                let outputs = callback.call1(py, (interface_index, vtable_index, inputs))?;
                native_outputs(py, "implementation callback", outputs.extract(py)?)
            })();
            result.map_err(|error| {
                let message = format!(
                    "Python WinRT implementation callback at interface {interface_index}, \
                     slot {vtable_index}: {error}"
                );
                error.write_unraisable(py, Some(callback.bind(py)));
                Error::new(PYWINRT_E_UNRAISABLE_PYTHON_EXCEPTION, message)
            })
        })
        .unwrap_or_else(|| Err(closed_error()))
    }
}

pub(crate) fn implementation_interpreter(py: Python<'_>) -> PyResult<Arc<InterpreterState>> {
    let runtime = py
        .import("dynwinrt.dynwinrt")?
        .getattr("_dynwinrt_implementation_runtime")?;
    Ok(runtime
        .extract::<PyRef<'_, ImplementationRuntime>>()?
        .0
        .clone())
}

pub(crate) fn register_callback(
    py: Python<'_>,
    callback: Py<PyAny>,
) -> PyResult<Arc<CallbackCell>> {
    let interpreter = implementation_interpreter(py)?;
    let cell = Arc::new(CallbackCell {
        callback: Mutex::new(Some(callback)),
        interpreter: interpreter.clone(),
    });
    interpreter.register(&cell)?;
    Ok(cell)
}

pub(crate) fn register_override_callback(
    py: Python<'_>,
    callback: Py<PyAny>,
) -> PyResult<(Arc<CallbackCell>, Arc<InterpreterState>)> {
    ensure_python_callbacks_open()?;
    if unsafe { pyo3::ffi::PyInterpreterState_Get() != pyo3::ffi::PyInterpreterState_Main() } {
        return Err(PyRuntimeError::new_err(
            "WinRT composable overrides do not support Python subinterpreters",
        ));
    }
    let interpreter = implementation_interpreter(py)?;
    if interpreter.is_stopping() {
        return Err(PyRuntimeError::new_err(
            "cannot create a WinRT composable override while the interpreter is shutting down",
        ));
    }
    let wrapped = wrap_python_callback_context(py, callback)?;
    let cell = Arc::new(CallbackCell {
        callback: Mutex::new(Some(wrapped)),
        interpreter: interpreter.clone(),
    });
    interpreter.register(&cell)?;
    ensure_python_callbacks_open()?;
    Ok((cell, interpreter))
}

#[pyclass(frozen, weakref, module = "dynwinrt")]
pub struct DynWinRTImplementation {
    native: Mutex<Option<WinRtImplementation>>,
    callback: Weak<CallbackCell>,
    interpreter: Arc<InterpreterState>,
    agile: bool,
}

impl Drop for DynWinRTImplementation {
    fn drop(&mut self) {
        if !python_gil_usable() {
            let native = self
                .native
                .get_mut()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            if native.is_some() {
                std::mem::forget(native);
                log_unsafe_native_owner_drop();
            }
        }
    }
}

struct NativeLease<'a> {
    slot: &'a Mutex<Option<WinRtImplementation>>,
    value: Option<WinRtImplementation>,
}

impl Drop for NativeLease<'_> {
    fn drop(&mut self) {
        let mut slot = self.slot.lock().unwrap_or_else(|error| error.into_inner());
        debug_assert!(slot.is_none());
        *slot = self.value.take();
    }
}

impl DynWinRTImplementation {
    fn with_native<T>(
        &self,
        action: impl FnOnce(&mut WinRtImplementation) -> PyResult<T>,
    ) -> PyResult<T> {
        let value = self
            .native
            .lock()
            .map_err(|_| PyRuntimeError::new_err("WinRT implementation owner state is poisoned"))?
            .take()
            .ok_or_else(|| {
                PyRuntimeError::new_err("WinRT implementation owner has an active native operation")
            })?;
        let mut lease = NativeLease {
            slot: &self.native,
            value: Some(value),
        };
        // Restore the controller even on unwind, without holding a binding
        // state lock across native AddRef/Release, disconnection, or destruction.
        action(lease.value.as_mut().expect("the lease owns the controller"))
    }

    fn disconnect_native(&self, release: bool, only_if_unique: bool) -> PyResult<()> {
        // Keep the cell alive until the controller is restored. Dropping the
        // captured handler can then reenter this owner through a finalizer.
        // An in-flight native callback retains its own root until it returns.
        let callback = self.callback.upgrade();
        self.with_native(|native| {
            if only_if_unique && !native.has_unique_native_reference() {
                return Ok(());
            }
            if release {
                native.dispose().map_err(map_windows_error)?;
            } else {
                native.disconnect().map_err(map_windows_error)?;
            }
            Ok(())
        })?;
        drop(callback);
        Ok(())
    }
}

#[pymethods]
impl DynWinRTImplementation {
    #[staticmethod]
    #[pyo3(signature = (interfaces, callback, runtime_class_name=None, *, agile=false))]
    fn create(
        py: Python<'_>,
        interfaces: Vec<DynWinRTInterfacePlan>,
        callback: Py<PyAny>,
        runtime_class_name: Option<&str>,
        agile: bool,
    ) -> PyResult<Py<Self>> {
        ensure_python_callbacks_open()?;
        // PyGILState attachment targets the main interpreter. Do not accept a
        // subinterpreter-owned callable and later attach to the wrong one.
        if unsafe { pyo3::ffi::PyInterpreterState_Get() != pyo3::ffi::PyInterpreterState_Main() } {
            return Err(PyRuntimeError::new_err(
                "WinRT interface implementations do not support Python subinterpreters",
            ));
        }
        let module = py.import("dynwinrt.dynwinrt")?;
        let runtime = module.getattr("_dynwinrt_implementation_runtime")?;
        let interpreter = runtime
            .extract::<PyRef<'_, ImplementationRuntime>>()?
            .0
            .clone();
        if interpreter.stopping.load(Ordering::Acquire) {
            return Err(PyRuntimeError::new_err(
                "cannot create a WinRT implementation while the interpreter is shutting down",
            ));
        }
        let threading = if agile {
            WinRtThreadingPolicy::Agile
        } else {
            WinRtThreadingPolicy::OwnerThread
        };
        let plan = WinRtImplementationPlan::new(
            interfaces
                .into_iter()
                .map(|interface| interface.0)
                .collect(),
            threading,
        )
        .map_err(map_windows_error)?;
        let callback = module
            .getattr("_dynwinrt_checked_implementation_callback")?
            .call1((callback,))?
            .unbind();
        let callback = Arc::new(CallbackCell {
            callback: Mutex::new(Some(wrap_python_callback_context(py, callback)?)),
            interpreter: interpreter.clone(),
        });
        let native_callback = callback.clone();
        let native_callback: WinRtImplementationCallback =
            Arc::new(move |interface, slot, args| native_callback.invoke(interface, slot, args));
        let native = WinRtImplementation::new(plan, native_callback, runtime_class_name)
            .map_err(map_windows_error)?;
        // Ensure a WinRT apartment (implicit MTA if uninitialized, no-op in an
        // explicit STA/MTA) before any owner-thread view records NativeOwner::current().
        detach_native(py, (), |_| dynwinrt::ensure_winrt_apartment())
            .map_err(map_dynwinrt_error)?;
        if interpreter.stopping.load(Ordering::Acquire) {
            return Err(PyRuntimeError::new_err(
                "cannot create a WinRT implementation while the interpreter is shutting down",
            ));
        }
        interpreter.register(&callback)?;
        ensure_python_callbacks_open()?;
        let output = Py::new(
            py,
            Self {
                native: Mutex::new(Some(native)),
                callback: Arc::downgrade(&callback),
                interpreter,
                agile,
            },
        )?;
        track_native_owner(py, output.clone_ref(py).into_any())?;
        Ok(output)
    }

    fn to_value(&self, py: Python<'_>) -> PyResult<Py<DynWinRTValue>> {
        let value = self.with_native(|native| native.to_value().map_err(map_windows_error))?;
        detach_native(py, (), |_| dynwinrt::ensure_winrt_apartment())
            .map_err(map_dynwinrt_error)?;
        // WinRtImplementation's pure-Rust Host is atomically refcounted and
        // thread-safe to release from any thread, while method access follows
        // the implementation's WinRtThreadingPolicy (OwnerThread => non-agile).
        let detached = if self.agile {
            DetachedValue::with_known_agility(value, true)
        } else {
            DetachedValue::with_thread_policy(value, false, true)
        };
        tracked_detached_value(py, detached)
    }

    /// Drop this owner's native reference without disconnecting retained views.
    fn release(&self) -> PyResult<()> {
        let callback = self.callback.upgrade();
        self.with_native(|native| {
            native.release();
            Ok(())
        })?;
        drop(callback);
        Ok(())
    }

    /// Disconnect every native view and release this owner's reference.
    fn dispose(&self) -> PyResult<()> {
        self.disconnect_native(true, false)
    }

    fn disconnect(&self) -> PyResult<()> {
        self.disconnect_native(false, false)
    }

    #[getter]
    fn is_closed(&self) -> PyResult<bool> {
        Ok(self.interpreter.stopping.load(Ordering::Acquire)
            || self.with_native(|native| Ok(native.is_closed()))?)
    }

    fn take_error(&self) -> PyResult<Option<String>> {
        self.with_native(|native| Ok(native.take_error()))
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyResult<PyRef<'_, Self>> {
        if slf.is_closed()? {
            return Err(map_windows_error(closed_error()));
        }
        // A released owner may still have live native aliases.
        slf.with_native(|native| native.to_value().map_err(map_windows_error))?;
        Ok(slf)
    }

    fn __exit__(
        &self,
        _exc_type: &Bound<'_, PyAny>,
        _exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        self.dispose()?;
        Ok(false)
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        // Native aliases are external roots, not Python-owned graph edges.
        // try_lock also avoids GC deadlocks during reentrant native cleanup.
        if let Ok(slot) = self.native.try_lock() {
            if let Some(native) = slot.as_ref() {
                if native.has_unique_native_reference() {
                    if let Some(callback) = self.callback.upgrade() {
                        if let Ok(captured) = callback.callback.try_lock() {
                            if let Some(captured) = captured.as_ref() {
                                visit.call(captured)?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn __clear__(slf: &Bound<'_, Self>) {
        // Recheck: a finalizer may have retained a native alias since traverse.
        let result = slf.get().disconnect_native(true, true);
        if let Err(error) = result {
            error.write_unraisable(slf.py(), Some(slf.as_any()));
        }
    }
}

pub(crate) fn init(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<DynWinRTImplementationMethod>()?;
    module.add_class::<DynWinRTInterfacePlan>()?;
    module.add_class::<DynWinRTImplementation>()?;
    let runtime = Py::new(
        module.py(),
        ImplementationRuntime(Arc::new(InterpreterState::default())),
    )?;
    module.py().import("atexit")?.call_method1(
        "register",
        (runtime.bind(module.py()).getattr("shutdown")?,),
    )?;
    module.add("_dynwinrt_implementation_runtime", runtime)?;
    // Load `dynwinrt._implementation` via the import machinery's spec/loader
    // protocol (supporting ordinary installs, editable installs, and frozen
    // archives such as PyInstaller PYZ where no disk `.py` file exists).
    // Keep native globals (including __name__) for API/identity compatibility.
    let py = module.py();
    let sys = py.import("sys")?;
    let parent = sys.getattr("modules")?.call_method1("get", ("dynwinrt",))?;
    let parent_has_spec =
        !parent.is_none() && parent.getattr("__spec__").is_ok_and(|spec| !spec.is_none());

    let spec = if parent_has_spec {
        py.import("importlib.util")?
            .call_method1("find_spec", ("dynwinrt._implementation",))?
    } else {
        let search_paths = if !parent.is_none()
            && let Ok(parent_path) = parent.getattr("__path__")
            && !parent_path.is_none()
        {
            Some(parent_path)
        } else if let Ok(module_spec) = module.getattr("__spec__")
            && !module_spec.is_none()
            && let Ok(origin) = module_spec.getattr("origin")
            && let Ok(origin_path) = origin.extract::<PathBuf>()
            && let Some(parent_dir) = origin_path.parent()
        {
            Some(PyList::new(py, [parent_dir.to_string_lossy().as_ref()])?.into_any())
        } else {
            None
        };
        let meta_path = sys.getattr("meta_path")?;
        let mut found = py.None().into_bound(py);
        for finder in meta_path.try_iter()? {
            let finder = finder?;
            let Ok(find_spec) = finder.getattr("find_spec") else {
                continue;
            };
            let candidate = find_spec.call1(("dynwinrt._implementation", &search_paths))?;
            if !candidate.is_none() {
                found = candidate;
                break;
            }
        }
        found
    };
    if spec.is_none() {
        return Err(pyo3::exceptions::PyImportError::new_err(
            "Could not find module spec for 'dynwinrt._implementation'",
        ));
    }
    let loader = spec.getattr("loader")?;
    if loader.is_none() {
        return Err(pyo3::exceptions::PyImportError::new_err(
            "Module spec for 'dynwinrt._implementation' has no loader",
        ));
    }
    let get_code = loader.getattr("get_code").map_err(|_| {
        pyo3::exceptions::PyImportError::new_err(
            "Loader for 'dynwinrt._implementation' does not implement get_code()",
        )
    })?;
    let source = get_code.call1(("dynwinrt._implementation",))?;
    if source.is_none() {
        return Err(pyo3::exceptions::PyImportError::new_err(
            "Loader returned no code object for 'dynwinrt._implementation'",
        ));
    }
    py.import("builtins")?
        .call_method1("exec", (source, module.dict()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Barrier, mpsc};
    use std::time::Duration;

    use pyo3::types::PyDict;
    use windows::core::Interface;

    use super::*;

    #[test]
    fn gc_cleanup_reports_unexpected_owner_errors_as_unraisable() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<DynWinRTImplementation>();

        let _serial = crate::errors::UNRAISABLE_HOOK_TEST_LOCK.lock().unwrap();
        Python::initialize();
        Python::attach(|py| {
            let table = dynwinrt::MetadataTable::new();
            let plan = WinRtImplementationPlan::new(
                vec![WinRtInterfaceDefinition {
                    name: "Windows.Foundation.IClosable".into(),
                    interface_type: table.interface(windows::Foundation::IClosable::IID),
                    required_iids: vec![],
                    methods: vec![WinRtMethodDefinition {
                        name: "Close".into(),
                        vtable_index: 6,
                        signature: dynwinrt::MethodSignature::new(&table),
                    }],
                }],
                WinRtThreadingPolicy::OwnerThread,
            )
            .unwrap();
            let native =
                WinRtImplementation::new(plan, Arc::new(|_, _, _| Ok(vec![])), None).unwrap();
            let owner = Bound::new(
                py,
                DynWinRTImplementation {
                    native: Mutex::new(Some(native)),
                    callback: Weak::new(),
                    interpreter: Arc::new(InterpreterState::default()),
                    agile: false,
                },
            )
            .unwrap();
            let poisoned = catch_unwind(AssertUnwindSafe(|| {
                let owner = owner.borrow();
                let _guard = owner.native.lock().unwrap();
                panic!("inject a poisoned owner lock");
            }));
            assert!(poisoned.is_err());

            let captured = PyList::empty(py);
            let sys = py.import("sys").unwrap();
            let previous_hook = sys.getattr("unraisablehook").unwrap();
            sys.setattr("unraisablehook", captured.getattr("append").unwrap())
                .unwrap();
            DynWinRTImplementation::__clear__(&owner);
            sys.setattr("unraisablehook", previous_hook).unwrap();

            assert_eq!(captured.len(), 1);
            let record = captured.get_item(0).unwrap();
            let error = record.getattr("exc_value").unwrap();
            assert!(error.is_instance_of::<PyRuntimeError>());
            assert!(error.str().unwrap().to_str().unwrap().contains("poisoned"));
            assert!(record.getattr("object").unwrap().is(&owner));

            owner.borrow().native.clear_poison();
            owner.borrow().dispose().unwrap();
        });
    }

    #[test]
    fn dispose_preserves_already_dispatched_callback_waiting_to_enter_python() {
        Python::initialize();
        Python::attach(|py| {
            let table = dynwinrt::MetadataTable::new();
            let iid = windows::Foundation::IStringable::IID;
            let signature = dynwinrt::MethodSignature::new(&table).add_out(table.hstring());
            let typ = table
                .register_interface("Windows.Foundation.IStringable", iid)
                .add_method("ToString", signature.clone());
            let plan = WinRtImplementationPlan::new(
                vec![WinRtInterfaceDefinition {
                    name: "Windows.Foundation.IStringable".into(),
                    interface_type: typ.clone(),
                    required_iids: vec![],
                    methods: vec![WinRtMethodDefinition {
                        name: "ToString".into(),
                        vtable_index: 6,
                        signature,
                    }],
                }],
                WinRtThreadingPolicy::OwnerThread,
            )
            .unwrap();
            let globals = PyDict::new(py);
            globals
                .set_item(
                    "result",
                    DynWinRTValue::new(dynwinrt::WinRTValue::HString("finished".into())),
                )
                .unwrap();
            let function = py
                .eval(c"lambda *args: [result]", Some(&globals), None)
                .unwrap();
            let function_ref = py
                .import("weakref")
                .unwrap()
                .call_method1("ref", (&function,))
                .unwrap();
            let interpreter = Arc::new(InterpreterState::default());
            let cell = Arc::new(CallbackCell {
                callback: Mutex::new(Some(function.unbind())),
                interpreter: interpreter.clone(),
            });
            let (entered, receiver) = mpsc::channel();
            let proceed = Arc::new(Barrier::new(2));
            let callback_cell = cell.clone();
            let callback_proceed = proceed.clone();
            let native = WinRtImplementation::new(
                plan,
                Arc::new(move |interface, slot, args| {
                    entered.send(()).unwrap();
                    callback_proceed.wait();
                    callback_cell.invoke(interface, slot, args)
                }),
                None,
            )
            .unwrap();
            let owner = Bound::new(
                py,
                DynWinRTImplementation {
                    native: Mutex::new(Some(native)),
                    callback: Arc::downgrade(&cell),
                    interpreter,
                    agile: false,
                },
            )
            .unwrap();
            drop(cell);
            let view = owner
                .call_method0("to_value")
                .unwrap()
                .call_method1("cast", (WinGUID(iid),))
                .unwrap();
            let method = Bound::new(py, DynWinRTType(typ))
                .unwrap()
                .call_method1("method", (6,))
                .unwrap();
            let worker_owner = owner.clone().unbind();
            let worker = std::thread::spawn(move || {
                receiver.recv_timeout(Duration::from_secs(10)).unwrap();
                Python::attach(|py| {
                    worker_owner.bind(py).call_method0("dispose").unwrap();
                });
                proceed.wait();
            });

            let result = method.call_method1("invoke_detached", (&view, PyList::empty(py)));
            py.detach(|| worker.join()).unwrap();
            let result = result.unwrap();
            assert_eq!(
                result
                    .call_method0("to_string")
                    .unwrap()
                    .extract::<String>()
                    .unwrap(),
                "finished"
            );
            assert!(owner.borrow().is_closed().unwrap());
            assert!(function_ref.call0().unwrap().is_none());
            let error = method
                .call_method1("invoke", (&view, PyList::empty(py)))
                .unwrap_err();
            assert_eq!(
                error
                    .value(py)
                    .getattr("winerror")
                    .unwrap()
                    .extract::<i32>()
                    .unwrap(),
                RO_E_CLOSED.0
            );
            view.call_method0("release").unwrap();
        });
    }

    #[test]
    fn real_finalization_quarantines_the_native_implementation_controller() {
        if std::env::var("DYNWINRT_IMPLEMENTATION_FINALIZE_CHILD").as_deref() != Ok("1") {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "implementation::tests::real_finalization_quarantines_the_native_implementation_controller",
                    "--nocapture",
                ])
                .env("DYNWINRT_IMPLEMENTATION_FINALIZE_CHILD", "1")
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
            assert!(
                String::from_utf8_lossy(&child.stdout)
                    .contains("implementation-Py_FinalizeEx-safe")
            );
            return;
        }

        struct CallbackDrop(Arc<AtomicUsize>);
        impl Drop for CallbackDrop {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        Python::initialize();
        let table = dynwinrt::MetadataTable::new();
        let iid = windows::Foundation::IStringable::IID;
        let signature = dynwinrt::MethodSignature::new(&table).add_out(table.hstring());
        let plan = WinRtImplementationPlan::new(
            vec![WinRtInterfaceDefinition {
                name: "Tests.IStringableFinalizeController".into(),
                interface_type: table.interface(iid),
                required_iids: vec![],
                methods: vec![WinRtMethodDefinition {
                    name: "ToString".into(),
                    vtable_index: 6,
                    signature,
                }],
            }],
            WinRtThreadingPolicy::OwnerThread,
        )
        .unwrap();
        let dropped = Arc::new(AtomicUsize::new(0));
        let sentinel = CallbackDrop(dropped.clone());
        let native = WinRtImplementation::new(
            plan,
            Arc::new(move |_, _, _| {
                let _ = &sentinel;
                Ok(vec![dynwinrt::WinRTValue::HString("alive".into())])
            }),
            None,
        )
        .unwrap();
        let owner = DynWinRTImplementation {
            native: Mutex::new(Some(native)),
            callback: Weak::new(),
            interpreter: Arc::new(InterpreterState::default()),
            agile: false,
        };
        let cell = Arc::new(CallbackCell {
            callback: Mutex::new(Some(Python::attach(|py| {
                py.eval(c"lambda *_args: []", None, None).unwrap().unbind()
            }))),
            interpreter: Arc::new(InterpreterState::default()),
        });

        unsafe { pyo3::ffi::PyGILState_Ensure() };
        assert_eq!(unsafe { pyo3::ffi::Py_FinalizeEx() }, 0);
        assert_eq!(unsafe { pyo3::ffi::Py_IsInitialized() }, 0);
        assert_eq!(cell.invoke(0, 6, &[]).unwrap_err().code(), RO_E_CLOSED);
        drop(cell);
        drop(owner);
        assert_eq!(dropped.load(Ordering::SeqCst), 0);
        println!("implementation-Py_FinalizeEx-safe");
    }

    #[test]
    fn to_value_enforces_non_agile_owner_thread_affinity() {
        Python::initialize();
        let value = Python::attach(|py| {
            let table = dynwinrt::MetadataTable::new();
            let iid = windows::Foundation::IStringable::IID;
            let signature = dynwinrt::MethodSignature::new(&table).add_out(table.hstring());
            let typ = table
                .register_interface("Windows.Foundation.IStringable", iid)
                .add_method("ToString", signature.clone());
            let plan = WinRtImplementationPlan::new(
                vec![WinRtInterfaceDefinition {
                    name: "Windows.Foundation.IStringable".into(),
                    interface_type: typ,
                    required_iids: vec![],
                    methods: vec![WinRtMethodDefinition {
                        name: "ToString".into(),
                        vtable_index: 6,
                        signature,
                    }],
                }],
                WinRtThreadingPolicy::OwnerThread,
            )
            .unwrap();
            let native = WinRtImplementation::new(
                plan,
                Arc::new(|_, _, _| Ok(vec![dynwinrt::WinRTValue::HString("ok".into())])),
                None,
            )
            .unwrap();
            let owner = Bound::new(
                py,
                DynWinRTImplementation {
                    native: Mutex::new(Some(native)),
                    callback: Weak::new(),
                    interpreter: Arc::new(InterpreterState::default()),
                    agile: false,
                },
            )
            .unwrap();
            let value = owner.get().to_value(py).unwrap();
            assert!(!value.get().is_agile_flag());
            assert!(value.get().has_owner_flag());
            owner.get().dispose().unwrap();
            value
        });

        let value = std::thread::spawn(move || {
            Python::attach(|py| {
                let access_err = value
                    .get()
                    .check_input("foreign access", crate::errors::InputSlot::Argument(0))
                    .unwrap_err();
                assert!(access_err.is_instance_of::<PyRuntimeError>(py));
                assert!(
                    access_err
                        .to_string()
                        .contains("owning COM apartment thread"),
                    "{access_err}"
                );
                let cast_err = value
                    .bind(py)
                    .call_method1("cast", (WinGUID(windows::Foundation::IStringable::IID),))
                    .unwrap_err();
                assert!(cast_err.is_instance_of::<PyRuntimeError>(py));
                assert!(
                    cast_err.to_string().contains("owning COM apartment thread"),
                    "{cast_err}"
                );
                // Releasing the pure-Rust Host on a foreign thread is safe and never leaks callbacks.
                value.bind(py).call_method0("release").unwrap();
            });
            value
        })
        .join()
        .unwrap();

        Python::attach(|py| {
            assert!(
                value
                    .bind(py)
                    .call_method0("is_released")
                    .unwrap()
                    .extract::<bool>()
                    .unwrap()
            );
        });
    }
}
