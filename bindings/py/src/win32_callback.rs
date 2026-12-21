// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use dynwinrt::win32_callback::{
    CallbackType as T, CallbackValue as V, MAX_CALLBACK_PARAMETERS, Win32Callback,
};
use pyo3::{
    IntoPyObjectExt,
    exceptions::{PyRuntimeError, PyTypeError, PyValueError},
    prelude::*,
    types::{PyBool, PyInt, PyTuple},
};
use std::sync::{Arc, Mutex, Weak};

struct Roots {
    callback: Py<PyAny>,
    inspect: Py<PyModule>,
}

// Only the Python wrapper and attached shutdown code own registrations.
// The native closure must never own a Python reference after dispatch detaches.
struct Registration {
    native: Win32Callback,
    roots: Mutex<Option<Arc<Roots>>>,
}

impl Registration {
    fn release(&self, _py: Python<'_>) {
        self.native.release();
        let roots = self.roots.lock().unwrap().take();
        // A finalizer can reenter release().
        drop(roots);
    }
}

static LIVE: Mutex<Vec<Weak<Registration>>> = Mutex::new(Vec::new());

pub(crate) fn shutdown(py: Python<'_>) {
    let entries = std::mem::take(&mut *LIVE.lock().unwrap());
    for callback in entries.into_iter().filter_map(|w| w.upgrade()) {
        callback.release(py);
    }
}

fn to_python(py: Python<'_>, value: V) -> PyResult<Py<PyAny>> {
    match value {
        V::Void => unreachable!(),
        V::I8(n) => n.into_py_any(py),
        V::U8(n) => n.into_py_any(py),
        V::I16(n) => n.into_py_any(py),
        V::U16(n) => n.into_py_any(py),
        V::I32(n) | V::Bool32(n) => n.into_py_any(py),
        V::U32(n) => n.into_py_any(py),
        V::I64(n) => n.into_py_any(py),
        V::U64(n) => n.into_py_any(py),
        V::F32(n) => n.into_py_any(py),
        V::F64(n) => n.into_py_any(py),
        V::Pointer(n) | V::Handle(n) => n.into_py_any(py),
    }
}

fn from_python(kind: T, value: &Bound<'_, PyAny>) -> PyResult<V> {
    if kind != T::Bool32 && value.is_instance_of::<PyBool>() {
        return Err(PyTypeError::new_err("expected a Win32 scalar, not bool"));
    }
    Ok(match kind {
        T::Void if value.is_none() => V::Void,
        T::Void => return Err(PyTypeError::new_err("void callback must return None")),
        T::I8 => V::I8(value.extract()?),
        T::U8 => V::U8(value.extract()?),
        T::I16 => V::I16(value.extract()?),
        T::U16 => V::U16(value.extract()?),
        T::I32 => V::I32(value.extract()?),
        T::U32 => V::U32(value.extract()?),
        T::I64 => V::I64(value.extract()?),
        T::U64 => V::U64(value.extract()?),
        T::Bool32 => V::Bool32(value.extract()?),
        T::F32 => {
            let n: f64 = value.extract()?;
            if n.is_finite() && !(n as f32).is_finite() {
                return Err(PyValueError::new_err("callback value exceeds f32 range"));
            }
            V::F32(n as f32)
        }
        T::F64 => V::F64(value.extract()?),
        T::Pointer => V::Pointer(value.extract()?),
        T::Handle => V::Handle(value.extract()?),
    })
}

#[pyclass(frozen, module = "dynwinrt.win32.unsafe")]
struct DynWin32Callback {
    inner: Arc<Registration>,
}

#[pymethods]
impl DynWin32Callback {
    #[getter]
    fn address(&self) -> usize {
        self.inner.native.code_pointer()
    }
    #[getter]
    fn is_closed(&self) -> bool {
        self.inner.native.is_closed()
    }
    fn take_error(&self) -> Option<String> {
        self.inner.native.take_error()
    }
    fn release(&self, py: Python<'_>) {
        self.inner.release(py);
    }
    fn __enter__(slf: PyRef<'_, Self>) -> PyResult<PyRef<'_, Self>> {
        if slf.is_closed() {
            return Err(PyRuntimeError::new_err("callback is closed"));
        }
        Ok(slf)
    }
    fn __exit__(
        &self,
        py: Python<'_>,
        _exc_type: &Bound<'_, PyAny>,
        _exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) {
        self.release(py);
    }
}

#[pyfunction]
fn create_callback(
    py: Python<'_>,
    parameters: &Bound<'_, PyAny>,
    return_type: &str,
    callback: Py<PyAny>,
    fallback: &Bound<'_, PyAny>,
) -> PyResult<DynWin32Callback> {
    if !callback.bind(py).is_callable() {
        return Err(PyTypeError::new_err("expected callable Win32 callback"));
    }
    let mut types = Vec::new();
    for parameter in parameters.try_iter()?.take(MAX_CALLBACK_PARAMETERS + 1) {
        types.push(T::parse(&parameter?.extract::<String>()?).map_err(PyValueError::new_err)?);
    }
    let result = T::parse(return_type).map_err(PyValueError::new_err)?;
    let fallback = if result == T::Void
        && fallback.is_exact_instance_of::<PyInt>()
        && fallback.extract::<i32>()? == 0
    {
        V::Void
    } else {
        from_python(result, fallback)?
    };
    let inspect = py.import("inspect")?;
    for name in [
        "iscoroutinefunction",
        "isasyncgenfunction",
        "isgeneratorfunction",
    ] {
        if inspect
            .call_method1(name, (callback.bind(py),))?
            .is_truthy()?
        {
            return Err(PyTypeError::new_err("Win32 callbacks must be synchronous"));
        }
    }
    let roots = Arc::new(Roots {
        callback,
        inspect: inspect.unbind(),
    });
    let weak = Arc::downgrade(&roots);
    let native = Win32Callback::new(types, result, Some(fallback), move |args| {
        crate::runtime::with_win32_callback(|py| {
            // This invocation's strong reference drops before the attachment
            // and shutdown permit, including on error or panic.
            let roots = weak
                .upgrade()
                .ok_or_else(|| "Win32 callback is closed".to_string())?;
            let invoke = || -> PyResult<V> {
                let args = args
                    .iter()
                    .map(|v| to_python(py, *v))
                    .collect::<PyResult<Vec<_>>>()?;
                let value = roots.callback.bind(py).call1(PyTuple::new(py, args)?)?;
                let inspect = roots.inspect.bind(py);
                if inspect
                    .call_method1("isawaitable", (&value,))?
                    .is_truthy()?
                {
                    if inspect
                        .call_method1("iscoroutine", (&value,))?
                        .is_truthy()?
                    {
                        value.call_method0("close")?;
                    }
                    return Err(PyTypeError::new_err(
                        "Win32 callbacks must return synchronously, not an awaitable",
                    ));
                }
                from_python(result, &value)
            };
            invoke().map_err(|e| e.to_string())
        })
        .ok_or_else(|| "Python callbacks are unavailable".to_string())?
    })
    .map_err(PyValueError::new_err)?;
    let inner = Arc::new(Registration {
        native,
        roots: Mutex::new(Some(roots)),
    });
    let mut live = LIVE.lock().unwrap();
    crate::runtime::ensure_python_callbacks_open()?;
    live.retain(|w| w.strong_count() != 0);
    live.push(Arc::downgrade(&inner));
    Ok(DynWin32Callback { inner })
}

pub(crate) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<DynWin32Callback>()?;
    module.add_function(wrap_pyfunction!(create_callback, module)?)
}
