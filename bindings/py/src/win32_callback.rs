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

static LIVE: Mutex<Vec<Weak<Win32Callback>>> = Mutex::new(Vec::new());

pub(crate) fn shutdown() {
    let entries = std::mem::take(&mut *LIVE.lock().unwrap());
    for callback in entries.into_iter().filter_map(|w| w.upgrade()) {
        callback.release();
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
    inner: Arc<Win32Callback>,
}

#[pymethods]
impl DynWin32Callback {
    #[getter]
    fn address(&self) -> usize {
        self.inner.code_pointer()
    }
    #[getter]
    fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }
    fn take_error(&self) -> Option<String> {
        self.inner.take_error()
    }
    fn release(&self) {
        self.inner.release();
    }
    fn __enter__(slf: PyRef<'_, Self>) -> PyResult<PyRef<'_, Self>> {
        if slf.is_closed() {
            return Err(PyRuntimeError::new_err("callback is closed"));
        }
        Ok(slf)
    }
    fn __exit__(
        &self,
        _exc_type: &Bound<'_, PyAny>,
        _exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) {
        self.release();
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
    let inspect = inspect.unbind();
    let inner = Arc::new(
        Win32Callback::new(types, result, Some(fallback), move |args| {
            crate::runtime::with_python_callback(|py| {
                let invoke = || -> PyResult<V> {
                    let args = args
                        .iter()
                        .map(|v| to_python(py, *v))
                        .collect::<PyResult<Vec<_>>>()?;
                    let value = callback.bind(py).call1(PyTuple::new(py, args)?)?;
                    let inspect = inspect.bind(py);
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
        .map_err(PyValueError::new_err)?,
    );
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
