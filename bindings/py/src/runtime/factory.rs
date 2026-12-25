// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;

/// A reusable slot, not a COM reference. Different callers may be in different apartments.
#[pyclass(frozen, module = "dynwinrt")]
pub struct DynWinRTFactoryMethodHandle {
    pub(super) method: dynwinrt::MethodHandle,
    pub(super) class_name: Arc<str>,
    pub(super) iid: GUID,
}

impl DynWinRTFactoryMethodHandle {
    fn object_getter(&self, py: Python<'_>) -> PyResult<DetachedValue> {
        self.call(
            py,
            || Ok(()),
            |method, raw, ()| DetachedValue::resolve(method.call_getter_object(raw)?),
        )
    }

    fn call<I: SameThreadNative, O: SameThreadNative>(
        &self,
        py: Python<'_>,
        prepare: impl FnOnce() -> PyResult<I>,
        invoke: impl FnOnce(&dynwinrt::MethodHandle, *mut std::ffi::c_void, I) -> dynwinrt::Result<O>
        + Send,
    ) -> PyResult<O> {
        crate::tracking::preflight_active_scope_owner(py)?;
        let input = prepare()?;
        detach_native(py, input, move |input| {
            // Keep the Arc pinned across reentrant cache clears. Both it and the
            // input pins drop here, including on activation or invocation failure.
            let entry = cached_factory(&self.class_name, self.iid)?;
            invoke(&self.method, entry.factory.as_raw(), input)
        })
        .map_err(map_dynwinrt_error)
    }

    fn typed(
        &self,
        py: Python<'_>,
        arg: dynwinrt::WinRTValue,
        operation: &'static str,
    ) -> PyResult<Py<DynWinRTValue>> {
        let value = self.call(
            py,
            || Ok(arg),
            |method, raw, arg| resolve_result(invoke_handle_single_or_first(method, raw, &[arg])?),
        )?;
        track_result(py, value, operation)
    }
}

fn resolve_result(value: Option<dynwinrt::WinRTValue>) -> dynwinrt::Result<Option<DetachedValue>> {
    value.map(DetachedValue::resolve).transpose()
}

fn track_result(
    py: Python<'_>,
    value: Option<DetachedValue>,
    operation: &str,
) -> PyResult<Py<DynWinRTValue>> {
    let value = value.ok_or_else(|| PyRuntimeError::new_err(format!("{operation}: no result")))?;
    tracked_detached_value(py, value)
}

fn pin(arg: &Bound<'_, DynWinRTValue>, operation: &str) -> PyResult<PinnedArcReceiver> {
    arg.get()
        .pin_input_arc(operation, InputSlot::Argument(0))
        .map(PinnedArcReceiver)
}

fn with_args<O>(
    args: Vec<PinnedArcReceiver>,
    call: impl FnOnce(&[dynwinrt::WinRTValue]) -> O,
) -> O {
    match args.as_slice() {
        [] => call(&[]),
        [one] => call(std::slice::from_ref(&*one.0)),
        [a, b] => call(&[(*a.0).clone(), (*b.0).clone()]),
        _ => call(&args.iter().map(|a| (*a.0).clone()).collect::<Vec<_>>()),
    }
}

#[pymethods]
impl DynWinRTFactoryMethodHandle {
    fn get_i32(&self, py: Python<'_>) -> PyResult<i32> {
        self.call(py, || Ok(()), |method, raw, ()| method.call_getter_i32(raw))
    }

    fn set_i32(&self, py: Python<'_>, value: i32) -> PyResult<()> {
        self.call(
            py,
            || Ok(value),
            |method, raw, value| method.call_setter_i32(raw, value),
        )
    }

    fn get_u32(&self, py: Python<'_>) -> PyResult<u32> {
        self.call(py, || Ok(()), |method, raw, ()| method.call_getter_u32(raw))
    }

    fn set_u32(&self, py: Python<'_>, value: u32) -> PyResult<()> {
        self.call(
            py,
            || Ok(value),
            |method, raw, value| method.call_setter_u32(raw, value),
        )
    }

    fn get_i64(&self, py: Python<'_>) -> PyResult<i64> {
        self.call(py, || Ok(()), |method, raw, ()| method.call_getter_i64(raw))
    }

    fn set_i64(&self, py: Python<'_>, value: i64) -> PyResult<()> {
        self.call(
            py,
            || Ok(value),
            |method, raw, value| method.call_setter_i64(raw, value),
        )
    }

    fn get_u64(&self, py: Python<'_>) -> PyResult<u64> {
        self.call(py, || Ok(()), |method, raw, ()| method.call_getter_u64(raw))
    }

    fn set_u64(&self, py: Python<'_>, value: u64) -> PyResult<()> {
        self.call(
            py,
            || Ok(value),
            |method, raw, value| method.call_setter_u64(raw, value),
        )
    }

    fn get_f32(&self, py: Python<'_>) -> PyResult<f32> {
        self.call(py, || Ok(()), |method, raw, ()| method.call_getter_f32(raw))
    }

    fn set_f32(&self, py: Python<'_>, value: f32) -> PyResult<()> {
        self.call(
            py,
            || Ok(value),
            |method, raw, value| method.call_setter_f32(raw, value),
        )
    }

    fn get_f64(&self, py: Python<'_>) -> PyResult<f64> {
        self.call(py, || Ok(()), |method, raw, ()| method.call_getter_f64(raw))
    }

    fn set_f64(&self, py: Python<'_>, value: f64) -> PyResult<()> {
        self.call(
            py,
            || Ok(value),
            |method, raw, value| method.call_setter_f64(raw, value),
        )
    }

    fn get_bool(&self, py: Python<'_>) -> PyResult<bool> {
        self.call(
            py,
            || Ok(()),
            |method, raw, ()| method.call_getter_bool(raw),
        )
    }

    fn set_bool(&self, py: Python<'_>, value: bool) -> PyResult<()> {
        self.call(
            py,
            || Ok(value),
            |method, raw, value| method.call_setter_bool(raw, value),
        )
    }

    fn invoke(&self, py: Python<'_>, args: Vec<Py<PyAny>>) -> PyResult<Py<DynWinRTValue>> {
        let value = self.call(
            py,
            || DynWinRTMethodHandle::pin_input_arcs(&self.method, py, "invoke()", &args),
            |method, raw, pins| {
                with_args(pins, |args| {
                    resolve_result(invoke_handle_single_or_first(method, raw, args)?)
                })
            },
        )?;
        tracked_detached_value(
            py,
            value.unwrap_or_else(|| DetachedValue::scalar(dynwinrt::WinRTValue::I32(0))),
        )
    }

    fn invoke_all(&self, py: Python<'_>, args: Vec<Py<PyAny>>) -> PyResult<Vec<Py<DynWinRTValue>>> {
        let values: Vec<DetachedValue> = self.call(
            py,
            || DynWinRTMethodHandle::pin_input_arcs(&self.method, py, "invoke_all()", &args),
            |method, raw, pins| {
                with_args(pins, |args| {
                    method
                        .invoke(raw, args)?
                        .into_iter()
                        .map(DetachedValue::resolve)
                        .collect()
                })
            },
        )?;
        values
            .into_iter()
            .map(|v| tracked_detached_value(py, v))
            .collect()
    }

    fn get_string<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyString>> {
        let hs = self.call(
            py,
            || Ok(()),
            |method, raw, ()| method.call_getter_hstring(raw),
        )?;
        wide_to_py_str_preserving_surrogates(py, &hs)
    }

    fn get_obj(&self, py: Python<'_>) -> PyResult<Py<DynWinRTValue>> {
        tracked_detached_value(py, self.object_getter(py)?)
    }

    fn get_obj_or_none(&self, py: Python<'_>) -> PyResult<Option<Py<DynWinRTValue>>> {
        track_nullable_object(py, self.object_getter(py)?)
    }

    fn set_hstring(&self, py: Python<'_>, value: &Bound<'_, PyString>) -> PyResult<()> {
        self.call(
            py,
            || py_str_to_hstring(value),
            |method, raw, hs| method.call_setter_hstring(raw, &hs),
        )
    }

    fn set_string(&self, py: Python<'_>, value: &Bound<'_, PyString>) -> PyResult<()> {
        self.set_hstring(py, value)
    }

    fn set_obj(&self, py: Python<'_>, value: &Bound<'_, DynWinRTValue>) -> PyResult<()> {
        self.call(
            py,
            || pin(value, "set_obj()"),
            |method, raw, arg| method.call_setter_object(raw, &arg.0),
        )
    }

    fn invoke_i32(&self, py: Python<'_>, arg: i32) -> PyResult<Py<DynWinRTValue>> {
        self.typed(py, dynwinrt::WinRTValue::I32(arg), "invoke_i32")
    }
    fn invoke_u32(&self, py: Python<'_>, arg: u32) -> PyResult<Py<DynWinRTValue>> {
        self.typed(py, dynwinrt::WinRTValue::U32(arg), "invoke_u32")
    }
    fn invoke_f64(&self, py: Python<'_>, arg: f64) -> PyResult<Py<DynWinRTValue>> {
        self.typed(py, dynwinrt::WinRTValue::F64(arg), "invoke_f64")
    }
    fn invoke_bool(&self, py: Python<'_>, arg: bool) -> PyResult<Py<DynWinRTValue>> {
        self.typed(py, dynwinrt::WinRTValue::Bool(arg), "invoke_bool")
    }
    fn invoke_hstring(
        &self,
        py: Python<'_>,
        arg: &Bound<'_, PyString>,
    ) -> PyResult<Py<DynWinRTValue>> {
        self.typed(
            py,
            dynwinrt::WinRTValue::HString(py_str_to_hstring(arg)?),
            "invoke_hstring",
        )
    }

    fn invoke_2_hstring(
        &self,
        py: Python<'_>,
        arg1: &Bound<'_, PyString>,
        arg2: &Bound<'_, PyString>,
    ) -> PyResult<Py<DynWinRTValue>> {
        let value = self.call(
            py,
            || Ok((py_str_to_hstring(arg1)?, py_str_to_hstring(arg2)?)),
            |method, raw, (a, b)| {
                resolve_result(method.invoke_single(
                    raw,
                    &[
                        dynwinrt::WinRTValue::HString(a),
                        dynwinrt::WinRTValue::HString(b),
                    ],
                )?)
            },
        )?;
        track_result(py, value, "invoke_2_hstring")
    }

    fn invoke_obj(
        &self,
        py: Python<'_>,
        arg: &Bound<'_, DynWinRTValue>,
    ) -> PyResult<Py<DynWinRTValue>> {
        let value = self.call(
            py,
            || pin(arg, "invoke_obj()"),
            |method, raw, arg| {
                resolve_result(invoke_handle_single_or_first(
                    method,
                    raw,
                    std::slice::from_ref(&*arg.0),
                )?)
            },
        )?;
        track_result(py, value, "invoke_obj")
    }

    fn invoke_hstring_to_str<'py>(
        &self,
        py: Python<'py>,
        arg: &Bound<'_, PyString>,
    ) -> PyResult<Bound<'py, PyString>> {
        let out = self.call(
            py,
            || py_str_to_hstring(arg),
            |method, raw, hs| method.invoke_single(raw, &[dynwinrt::WinRTValue::HString(hs)]),
        )?;
        string_result(py, out)
    }

    fn invoke_obj_to_bool(&self, py: Python<'_>, arg: &Bound<'_, DynWinRTValue>) -> PyResult<bool> {
        let out = self.call(
            py,
            || pin(arg, "invoke_obj_to_bool()"),
            |method, raw, arg| method.invoke_single(raw, std::slice::from_ref(&*arg.0)),
        )?;
        bool_result(py, out)
    }
}
