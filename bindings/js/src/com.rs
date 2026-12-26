// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{
  cell::{Cell, RefCell},
  collections::HashMap,
  ptr,
  rc::Rc,
  sync::{
    atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering},
    Arc, Mutex, OnceLock,
  },
  thread::ThreadId,
};

use napi::bindgen_prelude::{
  Array, BigInt, Buffer, ClassInstance, FromNapiValue, Function, JavaScriptClassExt, ToNapiValue,
  Unknown,
};
use napi::{sys, Env, JsValue};
use napi_derive::napi;
#[cfg(test)]
use windows::core::GUID;
use windows::core::{IUnknown, Interface as _};

use super::{com_raw::DynComRaw, DynWinRTType, DynWinRTValue, WinGUID, TABLE};
use crate::apartment_owners::{ApartmentOwner, Storage};
use crate::com_value::{NativePointerOwner, PointerProvenance};
use crate::diagnostics::{COM_ALLOCATIONS, COM_SAFE_ARRAYS, COM_SINKS, COM_VARIANTS};
use crate::js_storage::{self, CallStorage, RetainedTypedBuffer, RetainedUint8Array};
use dynwinrt::diagnostics::LiveGuard;

#[cfg(all(test, feature = "test-hooks"))]
#[path = "com_input_tests.rs"]
mod input_tests;

// These tests deliberately move unwrapped, exclusively owned fixtures to
// exercise rejection on a foreign thread. Production JS carriers (which may
// now share Rc storage with the apartment drain) must remain !Send.
#[cfg(test)]
struct TestTransfer<T>(T);

#[cfg(test)]
impl<T> TestTransfer<T> {
  fn take(self) -> T {
    self.0
  }
}

#[cfg(test)]
unsafe impl Send for TestTransfer<DynWinRTValue> {}
#[cfg(test)]
unsafe impl Send for TestTransfer<DynComStgMedium> {}
#[cfg(test)]
unsafe impl Send for TestTransfer<DynComDispatchParams> {}
#[cfg(all(test, feature = "test-hooks"))]
unsafe impl Send for TestTransfer<crate::DynWinRTArray> {}
#[cfg(all(test, feature = "test-hooks"))]
unsafe impl Send for TestTransfer<crate::DynWinRTStruct> {}

static NEXT_COM_SINK_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
  // N-API owns these sink controllers on the environment thread. Native
  // callbacks never touch this table; LIFO env cleanup disconnects every sink
  // before ManagedTsfn teardown runs.
  static COM_SINK_ENVIRONMENTS: RefCell<HashMap<usize, Rc<ComSinkEnvironment>>> =
    RefCell::new(HashMap::new());
}

struct ComSinkEnvironment {
  closed: Cell<bool>,
  sinks: RefCell<HashMap<u64, std::sync::Weak<dynwinrt::com::ComSinkControl>>>,
}

impl ApartmentOwner for dynwinrt::com::ComSinkControl {
  fn disconnect(&self) -> napi::Result<()> {
    self.disconnect();
    Ok(())
  }
}

fn com_sink_environment(env: Env) -> napi::Result<Rc<ComSinkEnvironment>> {
  let key = env.raw() as usize;
  if let Some(environment) =
    COM_SINK_ENVIRONMENTS.with(|entries| entries.borrow().get(&key).cloned())
  {
    if environment.closed.get() {
      return Err(napi::Error::from_reason(
        "Cannot create a COM sink while the Node environment is closing",
      ));
    }
    return Ok(environment);
  }
  let environment = Rc::new(ComSinkEnvironment {
    closed: Cell::new(false),
    sinks: RefCell::new(HashMap::new()),
  });
  // Installed after ManagedTsfn's hook. Node runs env cleanup hooks in LIFO
  // (reverse registration) order, so every COM sink disconnects before TSFN
  // teardown runs.
  let _hook = env.add_env_cleanup_hook((key, environment.clone()), |(key, environment)| {
    environment.closed.set(true);
    COM_SINK_ENVIRONMENTS.with(|entries| entries.borrow_mut().remove(&key));
    let controls = environment
      .sinks
      .borrow_mut()
      .drain()
      .filter_map(|(_, control)| control.upgrade())
      .collect::<Vec<_>>();
    for control in controls {
      control.disconnect();
    }
  })?;
  COM_SINK_ENVIRONMENTS.with(|entries| entries.borrow_mut().insert(key, environment.clone()));
  Ok(environment)
}

fn forget_com_sink(env_key: usize, id: u64) {
  let environment = COM_SINK_ENVIRONMENTS.with(|entries| entries.borrow().get(&env_key).cloned());
  if let Some(environment) = environment {
    let removed = environment.sinks.borrow_mut().remove(&id);
    drop(removed);
  }
}

fn com_error_in(env: Env, error: dynwinrt::Error) -> napi::Error {
  crate::winrt_error::throw_com(env, error)
}

fn com_error_opt(env: Option<Env>, error: dynwinrt::Error) -> napi::Error {
  match env {
    Some(env) => com_error_in(env, error),
    None => napi::Error::from_reason(error.message()),
  }
}

fn com_windows_error_opt(env: Option<Env>, error: windows::core::Error) -> napi::Error {
  match env {
    Some(env) => crate::winrt_error::throw_com_windows(env, &error, error.to_string()),
    None => napi::Error::from_reason(error.to_string()),
  }
}

/// Single-threaded apartment for Classic COM initialization.
#[napi]
pub const COM_APARTMENT_STA: i32 = 0;

/// Multi-threaded apartment (the default for Classic COM initialization).
#[napi]
pub const COM_APARTMENT_MTA: i32 = 1;

fn parse_apartment_type(
  apartment_type: Option<f64>,
) -> napi::Result<(dynwinrt::com::ApartmentType, i32)> {
  let mode = match apartment_type {
    None => COM_APARTMENT_MTA,
    Some(value) => crate::js_numbers::js_i32(value, "apartmentType")?,
  };
  match mode {
    COM_APARTMENT_STA => Ok((dynwinrt::com::ApartmentType::SingleThreaded, mode)),
    COM_APARTMENT_MTA => Ok((dynwinrt::com::ApartmentType::MultiThreaded, mode)),
    other => Err(napi::Error::from_reason(format!(
      "apartmentType must be 0 (STA) or 1 (MTA), received {other}",
    ))),
  }
}

fn parse_clsctx(clsctx: Option<f64>) -> napi::Result<u32> {
  match clsctx {
    None => Ok(dynwinrt::com::CLSCTX_INPROC_SERVER),
    Some(value) => {
      let flags = crate::js_numbers::js_u32(value, "clsctx")?;
      if flags == 0 {
        return Err(napi::Error::from_reason("clsctx must be non-zero"));
      }
      Ok(flags)
    }
  }
}

fn parse_clsid(clsid: &str) -> napi::Result<windows::core::GUID> {
  windows::core::GUID::try_from(clsid)
    .map_err(|_| napi::Error::from_reason(format!("Invalid CLSID: '{clsid}'")))
}

fn callback_string_pointer(value: &DynWinRTValue) -> napi::Result<*const std::ffi::c_void> {
  match &*value.winrt() {
    dynwinrt::WinRTValue::RawPtr(value) => Ok(value.cast_const()),
    dynwinrt::WinRTValue::Null => Ok(std::ptr::null()),
    _ => Err(napi::Error::from_reason(
      "COM callback string value is not a native pointer",
    )),
  }
}

fn sink_callback_i32(
  env: napi::sys::napi_env,
  value: napi::sys::napi_value,
  context: &str,
) -> napi::Result<i32> {
  let mut value_type = napi::sys::ValueType::napi_undefined;
  super::napi_status("napi_typeof(COM sink result)", unsafe {
    napi::sys::napi_typeof(env, value, &mut value_type)
  })?;
  if value_type != napi::sys::ValueType::napi_number {
    return Err(napi::Error::from_reason(format!(
      "{context} must be a 32-bit integer",
    )));
  }
  let mut number = 0.0;
  super::napi_status("napi_get_value_double(COM sink result)", unsafe {
    napi::sys::napi_get_value_double(env, value, &mut number)
  })?;
  if !number.is_finite()
    || number.fract() != 0.0
    || number < i32::MIN as f64
    || number > i32::MAX as f64
  {
    return Err(napi::Error::from_reason(format!(
      "{context} must be a 32-bit integer",
    )));
  }
  Ok(number as i32)
}

fn parse_sink_callback_result(
  env: napi::sys::napi_env,
  value: napi::sys::napi_value,
  contract: dynwinrt::com::CallbackContract,
) -> napi::Result<dynwinrt::com::SinkCallbackResult> {
  crate::winrt_implementation::reject_promise_or_thenable(
    env,
    value,
    "COM sink callback",
    "a synchronous result",
  )?;
  if contract.return_kind == dynwinrt::com::CallbackReturnKind::HResult
    && contract.output_count == 0
  {
    return sink_callback_i32(env, value, "COM sink HRESULT")
      .map(|value| dynwinrt::com::SinkCallbackResult::hresult(windows::core::HRESULT(value)));
  }
  if contract.return_kind == dynwinrt::com::CallbackReturnKind::Void && contract.output_count == 0 {
    return Ok(dynwinrt::com::SinkCallbackResult::hresult(
      windows::core::HRESULT(0),
    ));
  }
  if contract.return_kind == dynwinrt::com::CallbackReturnKind::Value && contract.output_count == 0
  {
    return Ok(dynwinrt::com::SinkCallbackResult::with_return(
      callback_com_value(env, value)?,
    ));
  }
  let mut is_array = false;
  super::napi_status("napi_is_array(COM sink result)", unsafe {
    napi::sys::napi_is_array(env, value, &mut is_array)
  })?;
  if !is_array {
    return Err(napi::Error::from_reason(
      "COM sink callback with multiple native results must return an array",
    ));
  }
  let mut length = 0;
  super::napi_status("napi_get_array_length(COM sink result)", unsafe {
    napi::sys::napi_get_array_length(env, value, &mut length)
  })?;
  let prefix = usize::from(contract.return_kind != dynwinrt::com::CallbackReturnKind::Void);
  if length as usize != contract.output_count + prefix {
    return Err(napi::Error::from_reason(
      "COM sink callback returned an unexpected number of outputs",
    ));
  }
  let mut hresult = windows::core::HRESULT(0);
  let mut return_value = None;
  if contract.return_kind == dynwinrt::com::CallbackReturnKind::HResult {
    let mut raw = std::ptr::null_mut();
    super::napi_status("napi_get_element(COM sink HRESULT)", unsafe {
      napi::sys::napi_get_element(env, value, 0, &mut raw)
    })?;
    hresult = windows::core::HRESULT(sink_callback_i32(env, raw, "COM sink HRESULT")?);
  } else if contract.return_kind == dynwinrt::com::CallbackReturnKind::Value {
    let mut raw = std::ptr::null_mut();
    super::napi_status("napi_get_element(COM sink return)", unsafe {
      napi::sys::napi_get_element(env, value, 0, &mut raw)
    })?;
    return_value = Some(callback_com_value(env, raw)?);
  }
  let mut outputs = Vec::with_capacity(contract.output_count);
  for index in 0..contract.output_count {
    let mut output = std::ptr::null_mut();
    super::napi_status("napi_get_element(COM sink output)", unsafe {
      napi::sys::napi_get_element(env, value, (index + prefix) as u32, &mut output)
    })?;
    outputs.push(callback_com_value(env, output)?);
  }
  Ok(dynwinrt::com::SinkCallbackResult {
    hresult,
    return_value,
    outputs,
  })
}

fn callback_com_value(
  env: napi::sys::napi_env,
  value: napi::sys::napi_value,
) -> napi::Result<dynwinrt::com::Value> {
  unsafe {
    crate::native_class_ref::with_ref::<DynWinRTValue, _>(env, value, |value| {
      if value.subsystem_retention().is_some() {
        return Err(napi::Error::from_reason(
          "Cannot transfer a subsystem-dependent COM reference to a callback output",
        ));
      }
      Ok(match value.to_com_value()? {
        dynwinrt::com::Value::Buffer(buffer) => {
          let count = buffer.count();
          dynwinrt::com::Value::Buffer(dynwinrt::com::ComBufferValue::from_owned_bytes(
            // Sink output failures are returned as HRESULTs, not thrown into JS.
            buffer
              .copy_bytes()
              .map_err(|error| com_error_opt(None, error))?,
            count,
          ))
        }
        value => value,
      })
    })
  }
}

struct SinkCallbackFailure {
  hresult: windows::core::HRESULT,
  message: String,
}

fn extract_failing_hresult(env: sys::napi_env, exception: sys::napi_value) -> Option<i32> {
  let mut exc_type = sys::ValueType::napi_undefined;
  if unsafe { sys::napi_typeof(env, exception, &mut exc_type) } != sys::Status::napi_ok
    || !matches!(
      exc_type,
      sys::ValueType::napi_object | sys::ValueType::napi_function
    )
  {
    return None;
  }
  let mut raw_hr = ptr::null_mut();
  if unsafe { sys::napi_get_named_property(env, exception, c"hresult".as_ptr(), &mut raw_hr) }
    != sys::Status::napi_ok
  {
    let mut ignored = ptr::null_mut();
    let _ = unsafe { sys::napi_get_and_clear_last_exception(env, &mut ignored) };
    return None;
  }
  let mut hr_type = sys::ValueType::napi_undefined;
  if unsafe { sys::napi_typeof(env, raw_hr, &mut hr_type) } != sys::Status::napi_ok
    || hr_type != sys::ValueType::napi_number
  {
    return None;
  }
  let mut number = 0.0;
  if unsafe { sys::napi_get_value_double(env, raw_hr, &mut number) } != sys::Status::napi_ok {
    return None;
  }
  if !number.is_finite()
    || number.fract() != 0.0
    || number < f64::from(i32::MIN)
    || number > f64::from(i32::MAX)
  {
    return None;
  }
  let hr = number as i32;
  // A thrown JS exception must never convert into a success HRESULT.
  (hr < 0).then_some(hr)
}

fn capture_com_sink_exception(env: sys::napi_env, fallback: napi::Error) -> SinkCallbackFailure {
  const E_FAIL: windows::core::HRESULT = windows::core::HRESULT(0x80004005u32 as i32);
  let mut pending = false;
  if unsafe { sys::napi_is_exception_pending(env, &mut pending) } != sys::Status::napi_ok
    || !pending
  {
    return SinkCallbackFailure {
      hresult: E_FAIL,
      message: fallback.reason,
    };
  }
  let mut exception = ptr::null_mut();
  if unsafe { sys::napi_get_and_clear_last_exception(env, &mut exception) } != sys::Status::napi_ok
  {
    return SinkCallbackFailure {
      hresult: E_FAIL,
      message: fallback.reason,
    };
  }
  let hresult = extract_failing_hresult(env, exception)
    .map(windows::core::HRESULT)
    .unwrap_or(E_FAIL);
  let mut message_val = ptr::null_mut();
  if unsafe { sys::napi_coerce_to_string(env, exception, &mut message_val) } == sys::Status::napi_ok
  {
    if let Ok(message) = unsafe { String::from_napi_value(env, message_val) } {
      return SinkCallbackFailure { hresult, message };
    }
  }
  let mut ignored = ptr::null_mut();
  let _ = unsafe { sys::napi_get_and_clear_last_exception(env, &mut ignored) };
  SinkCallbackFailure {
    hresult,
    message: format!(
      "JavaScript COM sink handler threw an exception (message unavailable): {}",
      fallback.reason
    ),
  }
}

fn invoke_com_sink_callback<R>(
  direct: &super::DirectJsCallback,
  build_args: impl FnOnce(sys::napi_env) -> napi::Result<Vec<sys::napi_value>>,
  parse_result: impl FnOnce(sys::napi_env, sys::napi_value) -> napi::Result<R>,
) -> Result<R, SinkCallbackFailure> {
  const E_FAIL: windows::core::HRESULT = windows::core::HRESULT(0x80004005u32 as i32);
  if dynwinrt::com::borrowed::callbacks_suppressed() {
    return Err(SinkCallbackFailure {
      hresult: E_FAIL,
      message: "COM sink callbacks are forbidden during a native borrowed-copy transaction".into(),
    });
  }
  if direct.lifecycle.is_closing() {
    return Err(SinkCallbackFailure {
      hresult: E_FAIL,
      message: "COM sink's Node environment is closing".into(),
    });
  }

  let _callback = crate::initialization::SyncCallbackGuard::enter();
  let env = direct.env;
  let mut scope = crate::direct_callback::CallbackHandleScope::open(env).map_err(|error| {
    SinkCallbackFailure {
      hresult: E_FAIL,
      message: error.reason,
    }
  })?;
  let result = (|| {
    let mut function = ptr::null_mut();
    super::napi_status("napi_get_reference_value(COM sink)", unsafe {
      sys::napi_get_reference_value(env, direct.callback_ref, &mut function)
    })?;
    let args = build_args(env)?;
    let mut receiver = ptr::null_mut();
    super::napi_status("napi_get_global(COM sink)", unsafe {
      sys::napi_get_global(env, &mut receiver)
    })?;
    let mut result = ptr::null_mut();
    super::napi_status("napi_make_callback(COM sink)", unsafe {
      sys::napi_make_callback(
        env,
        direct.async_context,
        receiver,
        function,
        args.len(),
        args.as_ptr(),
        &mut result,
      )
    })?;
    parse_result(env, result)
  })()
  .map_err(|error| capture_com_sink_exception(env, error));
  let close = scope.close();
  match result {
    Err(failure) => Err(failure),
    Ok(value) => close.map(|()| value).map_err(|error| SinkCallbackFailure {
      hresult: E_FAIL,
      message: error.reason,
    }),
  }
}

fn create_com_object_core(
  env: Env,
  interfaces: Vec<&DynComInterface>,
  callback: Function<'static, Vec<DynWinRTValue>, ()>,
  include_iid: bool,
) -> napi::Result<(DynWinRTValue, Arc<dynwinrt::com::ComSinkControl>, u64)> {
  let _call = crate::initialization::NativeCallGuard::enter();
  if interfaces.is_empty() {
    return Err(napi::Error::from_reason(
      "COM object requires at least one interface",
    ));
  }
  let owner_thread = std::thread::current().id();
  let raw_env = env.raw();
  let raw_callback = napi::JsValue::raw(&callback);
  crate::winrt_implementation::reject_async_function(raw_env, raw_callback, "COM sink")?;

  let id = NEXT_COM_SINK_ID.fetch_add(1, Ordering::Relaxed);
  let env_key = raw_env as usize;
  let (callback_ref, async_context, finalize_resources) =
    super::create_direct_callback_resources(raw_env, raw_callback, b"dynwinrt.comSink")?;
  let finalizer = Box::new(move |env| {
    forget_com_sink(env_key, id);
    finalize_resources(env);
  });
  // COM sinks dispatch synchronously on the creating thread and never queue onto
  // this TSFN; keep it unref'd so cleanup/lifecycle tracking does not block exit.
  let tsfn =
    super::managed_tsfn::ManagedTsfn::<()>::create_cleanup(raw_env, raw_callback, finalizer)?;
  let sink_env = com_sink_environment(env)?;
  let direct = Arc::new(super::DirectJsCallback {
    env: raw_env,
    callback_ref,
    async_context,
    lifecycle: tsfn.lifecycle(),
  });

  let interfaces = interfaces
    .into_iter()
    .map(|interface| interface.0.clone())
    .collect::<Vec<_>>();
  let make_callback = move |weak_control: std::sync::Weak<dynwinrt::com::ComSinkControl>| {
    // A native alias can keep this callback alive after the JS handle is gone.
    let live = LiveGuard::new(&COM_SINKS);
    let sink_callback: dynwinrt::com::SinkCallback =
      Arc::new(move |iid, vtable_index, values, output| {
        let _keep_callback_resources_alive = (&tsfn, &live);
        if std::thread::current().id() != owner_thread {
          return dynwinrt::com::SinkCallbackResult::hresult(windows::core::HRESULT(
            0x8001010Eu32 as i32,
          ));
        }
        let js_values = values
          .iter()
          .cloned()
          .map(|value| DynWinRTValue::from_com_value(value, dynwinrt::com::PointerOutputKind::None))
          .collect::<Vec<_>>();
        let result = invoke_com_sink_callback(
          &direct,
          |env| {
            let mut slot = std::ptr::null_mut();
            super::napi_status("napi_create_uint32(COM sink slot)", unsafe {
              napi::sys::napi_create_uint32(env, vtable_index as u32, &mut slot)
            })?;
            let mut args = Vec::with_capacity(js_values.len() + 1);
            if include_iid {
              args.push(unsafe { String::to_napi_value(env, format!("{iid:?}")) }?);
            }
            args.push(slot);
            for value in js_values {
              args.push(unsafe { DynWinRTValue::to_napi_value(env, value) }?);
            }
            Ok(args)
          },
          |env, value| parse_sink_callback_result(env, value, output),
        );
        result.unwrap_or_else(|failure| {
          if let Some(control) = weak_control.upgrade() {
            control.record_error(failure.message.clone());
          }
          dynwinrt::diagnostics::stderr_ln!(
            "[dynwinrt] COM sink callback failed: {}",
            failure.message
          );
          dynwinrt::com::SinkCallbackResult::hresult(failure.hresult)
        })
      });
    sink_callback
  };

  let (object, control) = if include_iid {
    dynwinrt::com::create_object_handle(&interfaces, Some(owner_thread), make_callback)
  } else {
    dynwinrt::com::create_sink_handle(&interfaces[0], Some(owner_thread), make_callback)
  }
  .map_err(|error| com_error_in(env, error))?;

  let value = DynWinRTValue::classic(dynwinrt::WinRTValue::object(object));
  if let Err(error) = value.bind_current_com_apartment_in(env) {
    control.disconnect();
    return Err(error);
  }
  value.set_com_sink_control(Some(control.clone()));
  // Native aliases may outlive every JS view. Track the control itself.
  crate::apartment_owners::register_shared(&control);
  sink_env
    .sinks
    .borrow_mut()
    .insert(id, Arc::downgrade(&control));
  Ok((value, control, id))
}

fn create_iunknown_sink(
  env: Env,
  interface: &DynComInterface,
  callback: Function<'static, Vec<DynWinRTValue>, ()>,
) -> napi::Result<DynWinRTValue> {
  create_com_object_core(env, vec![interface], callback, false).map(|(value, _, _)| value)
}

fn create_com_object_value(
  env: Env,
  interfaces: Vec<&DynComInterface>,
  callback: Function<'static, Vec<DynWinRTValue>, ()>,
  include_iid: bool,
) -> napi::Result<DynWinRTValue> {
  create_com_object_core(env, interfaces, callback, include_iid).map(|(value, _, _)| value)
}

native_class! {
  /// Explicitly disposable handle for a synchronous Classic COM sink/object.
  ///
  /// `dispose()` / `[Symbol.dispose]()` disconnects callbacks immediately,
  /// releases the handle's COM reference, and breaks JS<->native cycles.
  pub struct DynComSink {
    env_key: usize,
    id: u64,
    owner_thread: ThreadId,
    object: DynWinRTValue,
    control: Arc<dynwinrt::com::ComSinkControl>,
  }
}

#[napi]
impl DynComSink {
  #[napi]
  pub fn to_value(&self, env: Env) -> napi::Result<DynWinRTValue> {
    if std::thread::current().id() != self.owner_thread {
      return Err(napi::Error::from_reason(
        "DynComSink used from a different apartment thread",
      ));
    }
    let object = self
      .object
      .winrt_as_object()
      .ok_or_else(|| napi::Error::from_reason("COM sink handle has been released or disposed"))?;
    let value = DynWinRTValue::classic(dynwinrt::WinRTValue::object(object));
    value.bind_current_com_apartment_in(env)?;
    value.set_com_sink_control(Some(self.control.clone()));
    Ok(value)
  }

  #[napi]
  pub fn release(&mut self) -> napi::Result<()> {
    if std::thread::current().id() != self.owner_thread {
      return Err(napi::Error::from_reason(
        "DynComSink used from a different apartment thread",
      ));
    }
    self.object.release()
  }

  #[napi]
  pub fn disconnect(&self) {
    self.control.disconnect();
    if std::thread::current().id() == self.owner_thread {
      forget_com_sink(self.env_key, self.id);
    }
  }

  #[napi]
  pub fn dispose(&mut self) -> napi::Result<()> {
    if std::thread::current().id() != self.owner_thread {
      return Err(napi::Error::from_reason(
        "DynComSink.dispose() must run on the creating apartment thread",
      ));
    }
    self.control.disconnect();
    forget_com_sink(self.env_key, self.id);
    self.object.release()
  }

  #[napi(getter)]
  pub fn is_closed(&self) -> bool {
    self.control.is_closed()
  }

  #[napi]
  pub fn take_error(&self) -> Option<String> {
    self.control.take_error()
  }
}

fn bind_com_result(
  env: Option<Env>,
  result: dynwinrt::Result<dynwinrt::WinRTValue>,
) -> napi::Result<DynWinRTValue> {
  let value = result
    .map(DynWinRTValue::classic)
    .map_err(|error| com_error_opt(env, error))?;
  match env {
    Some(env) => value.bind_current_com_apartment_in(env)?,
    None => value.bind_current_com_apartment()?,
  }
  Ok(value)
}

/// Allow a trusted COM server to impersonate the caller on this proxy only.
#[napi]
pub fn set_proxy_impersonation(env: Env, proxy: &DynWinRTValue) -> napi::Result<()> {
  let _call = crate::initialization::NativeCallGuard::enter();
  proxy.ensure_existing_com_apartment()?;
  proxy.ensure_tracked_com_idle_in(env)?;
  let guard = ComInputGuard::pin(Some(env), &[proxy])?;
  let view = proxy
    .winrt_as_object()
    .ok_or_else(|| napi::Error::from_reason("Expected a live COM proxy"))?;
  guard.check(Some(env))?;
  dynwinrt::com::set_proxy_impersonation(&view).map_err(|error| com_error_in(env, error))
}

fn co_create_instance_impl(
  env: Option<Env>,
  clsid: String,
  iid: &WinGUID,
  clsctx: Option<f64>,
) -> napi::Result<DynWinRTValue> {
  let clsctx = parse_clsctx(clsctx)?;
  bind_com_result(
    env,
    dynwinrt::com::co_create_instance_with_clsctx(parse_clsid(&clsid)?, iid.0, clsctx),
  )
}

#[cfg(test)]
fn co_create_instance(clsid: String, iid: &WinGUID) -> napi::Result<DynWinRTValue> {
  co_create_instance_impl(None, clsid, iid, None)
}

fn co_get_class_object_impl(
  env: Option<Env>,
  clsid: String,
  iid: &WinGUID,
  clsctx: Option<f64>,
) -> napi::Result<DynWinRTValue> {
  let clsctx = parse_clsctx(clsctx)?;
  bind_com_result(
    env,
    dynwinrt::com::co_get_class_object_with_clsctx(parse_clsid(&clsid)?, iid.0, clsctx),
  )
}

fn co_get_malloc_impl(env: Option<Env>) -> napi::Result<DynWinRTValue> {
  bind_com_result(env, dynwinrt::com::co_get_malloc())
}

fn create_error_info_impl(env: Option<Env>) -> napi::Result<DynWinRTValue> {
  bind_com_result(env, dynwinrt::com::create_error_info())
}

fn set_error_info_impl(env: Option<Env>, value: Option<&DynWinRTValue>) -> napi::Result<()> {
  if let Some(value) = value {
    value.ensure_existing_com_apartment()?;
    if value.subsystem_retention().is_some() {
      return Err(napi::Error::from_reason(
        "Cannot transfer a subsystem-dependent COM reference to SetErrorInfo",
      ));
    }
  }
  let cloned = value.map(DynWinRTValue::clone_winrt);
  dynwinrt::com::set_error_info(cloned.as_ref()).map_err(|error| com_error_opt(env, error))
}

fn get_error_info_impl(env: Option<Env>) -> napi::Result<Option<DynWinRTValue>> {
  dynwinrt::com::get_error_info()
    .map_err(|error| com_error_opt(env, error))?
    .map(|value| {
      let value = DynWinRTValue::classic(value);
      match env {
        Some(env) => value.bind_current_com_apartment_in(env)?,
        None => value.bind_current_com_apartment()?,
      }
      Ok(value)
    })
    .transpose()
}

pub(super) fn try_cast_impl(
  env: Option<Env>,
  value: &DynWinRTValue,
  iid: &WinGUID,
) -> napi::Result<Option<DynWinRTValue>> {
  const E_NOINTERFACE: windows::core::HRESULT = windows::core::HRESULT(0x80004002u32 as i32);

  value.ensure_existing_com_apartment()?;
  let cloned = value.clone_winrt();
  match cloned.cast(&iid.0) {
    Ok(value) => {
      let value = DynWinRTValue::classic(value);
      match env {
        Some(env) => value.bind_current_com_apartment_in(env)?,
        None => value.bind_current_com_apartment()?,
      }
      Ok(Some(value))
    }
    Err(dynwinrt::Error::WindowsError(error)) if error.code() == E_NOINTERFACE => Ok(None),
    Err(error) => Err(com_error_opt(env, error)),
  }
}

pub(super) fn try_cast(
  value: &DynWinRTValue,
  iid: &WinGUID,
) -> napi::Result<Option<DynWinRTValue>> {
  try_cast_impl(None, value, iid)
}

#[cfg(feature = "test-hooks")]
pub(crate) fn apartment_bound_com_object(value: IUnknown) -> napi::Result<DynWinRTValue> {
  apartment_bound_com_object_opt(None, value, None)
}

fn apartment_bound_com_object_opt(
  env: Option<Env>,
  value: IUnknown,
  retention: MethodRetention,
) -> napi::Result<DynWinRTValue> {
  let value = DynWinRTValue::classic(dynwinrt::WinRTValue::Object(
    dynwinrt::ComObject::from(value).with_subsystem_retention(retention),
  ));
  match env {
    Some(env) => value.bind_current_com_apartment_in(env)?,
    None => value.bind_current_com_apartment()?,
  }
  Ok(value)
}

#[cfg(feature = "test-hooks")]
struct ThreadTestHwnd(windows::Win32::Foundation::HWND);

#[cfg(feature = "test-hooks")]
impl Drop for ThreadTestHwnd {
  fn drop(&mut self) {
    if !self.0.is_invalid() {
      let _ = unsafe { dynwinrt::system_helpers::destroy_window(self.0) };
    }
  }
}

#[cfg(feature = "test-hooks")]
thread_local! {
  static THREAD_TEST_HWND: RefCell<Option<ThreadTestHwnd>> = const { RefCell::new(None) };
}

#[cfg(feature = "test-hooks")]
fn create_test_hwnd(env: Env) -> napi::Result<BigInt> {
  use windows::Win32::UI::WindowsAndMessaging::{WINDOW_EX_STYLE, WS_POPUP};

  THREAD_TEST_HWND.with(|slot| {
    let mut slot = slot.borrow_mut();
    if let Some(existing) = slot.as_ref() {
      return Ok(BigInt::from(existing.0 .0 as usize as u64));
    }
    let class_name: Vec<u16> = "STATIC".encode_utf16().chain(Some(0)).collect();
    let title: Vec<u16> = "dynwinrt-test-hwnd\0".encode_utf16().collect();
    let hwnd = unsafe {
      dynwinrt::system_helpers::create_window_ex(
        WINDOW_EX_STYLE(0),
        windows::core::PCWSTR(class_name.as_ptr()),
        windows::core::PCWSTR(title.as_ptr()),
        WS_POPUP,
        0,
        0,
        1,
        1,
        None,
        None,
        None,
        None,
      )
    }
    .map_err(|error| {
      crate::winrt_error::throw_com_windows(env, &error, format!("CreateWindowExW: {error}"))
    })?;
    let bits = hwnd.0 as usize as u64;
    *slot = Some(ThreadTestHwnd(hwnd));
    Ok(BigInt::from(bits))
  })
}

const SHARED_STORAGE_ERROR: &str =
  "SharedArrayBuffer-backed views cannot be passed to native COM calls";

const BUFFER_MESSAGES: js_storage::TypedBufferMessages = js_storage::TypedBufferMessages {
  inspect_value: "Failed to inspect COM buffer value",
  expected: "DynCom.buffer(): expected Buffer or TypedArray",
  inspect_backing: "Failed to inspect COM TypedArray backing storage",
  shared: SHARED_STORAGE_ERROR,
  detached: "Cannot use a COM buffer whose backing ArrayBuffer is detached",
  element_type: "Unsupported TypedArray element type for a COM buffer",
  overflow: "COM buffer byte length overflow",
  retain: "Failed to retain COM buffer backing storage",
  revalidate: "Failed to revalidate COM buffer owner",
  changed: "Cannot use a COM buffer whose TypedArray backing storage changed",
};

pub(super) fn stage_copy_bytes(value: Unknown) -> napi::Result<Vec<u8>> {
  js_storage::stage_copy_bytes(value, &BUFFER_MESSAGES)
}

pub(super) fn with_unshared_uint8_bytes<R>(
  value: Unknown,
  context: &str,
  action: impl FnOnce(&[u8]) -> napi::Result<R>,
) -> napi::Result<R> {
  let env = value.value().env;
  let raw = value.value().value;
  let Some(array) = uint8_array_info(env, raw)? else {
    return Err(napi::Error::from_reason(format!(
      "{context}: expected Buffer or Uint8Array",
    )));
  };
  if array.length != 0 && array.pointer.is_null() {
    return Err(napi::Error::from_reason(format!(
      "{context}: Buffer/Uint8Array backing storage is null",
    )));
  }
  let bytes = unsafe { array.bytes() };
  action(bytes)
}

pub(super) fn copy_unshared_uint8_bytes(value: Unknown, context: &str) -> napi::Result<Vec<u8>> {
  with_unshared_uint8_bytes(value, context, |bytes| {
    let mut copy = Vec::new();
    copy
      .try_reserve_exact(bytes.len())
      .map_err(|_| napi::Error::from_reason(format!("{context} byte allocation failed")))?;
    copy.extend_from_slice(bytes);
    Ok(copy)
  })
}

pub(super) fn copy_optional_unshared_uint8_bytes(
  value: Option<Unknown>,
  context: &str,
) -> napi::Result<Option<Vec<u8>>> {
  let Some(value) = value else {
    return Ok(None);
  };
  let env = value.value().env;
  let raw = value.value().value;
  let mut value_type = sys::ValueType::napi_undefined;
  super::napi_status("napi_typeof(optional COM bytes)", unsafe {
    sys::napi_typeof(env, raw, &mut value_type)
  })?;
  if matches!(
    value_type,
    sys::ValueType::napi_null | sys::ValueType::napi_undefined
  ) {
    return Ok(None);
  }
  copy_unshared_uint8_bytes(value, context).map(Some)
}

fn com_buffer(env: Env, value: Unknown) -> napi::Result<DynWinRTValue> {
  let raw_env = value.value().env;
  let raw = value.value().value;
  let storage = RetainedTypedBuffer::new(raw_env, raw, &BUFFER_MESSAGES)?;
  let info = storage.info();
  let buffer = unsafe {
    dynwinrt::com::ComBufferValue::borrowed(
      info.bytes.pointer,
      info.bytes.length,
      info.source_element_size,
      info.raw_bytes,
      true,
    )
  }
  .map_err(|error| com_error_in(env, error))?;
  Ok(DynWinRTValue::with_com_buffer(
    buffer,
    CallStorage::TypedBuffer(storage),
  ))
}

fn take_array_bytes(
  env: Option<Env>,
  value: &DynWinRTValue,
  width: usize,
) -> napi::Result<Vec<u8>> {
  let bytes = value
    .inspect_com_buffer("Value is not an owned COM array result", |buffer| {
      buffer.snapshot_bytes()
    })?
    .map_err(|error| com_error_opt(env, error))?
    .ok_or_else(|| napi::Error::from_reason("Borrowed COM arrays cannot be consumed"))?;
  if width == 0 || bytes.len() % width != 0 {
    return Err(napi::Error::from_reason(
      "COM array result has an invalid scalar element width",
    ));
  }
  if let Some(buffer) = value.take_com_buffer() {
    drop(buffer);
    drop(value.take_output_subsystem());
  }
  Ok(bytes)
}

fn validate_wide_string_bytes(bytes: &[u8]) -> napi::Result<()> {
  if bytes.len() < 2 || bytes.len() % 2 != 0 {
    return Err(napi::Error::from_reason(
      "wideStringPointer(): Buffer/Uint8Array must have an even byte length and include a UTF-16 NUL terminator",
    ));
  }
  if bytes[bytes.len() - 2..] != [0, 0] {
    return Err(napi::Error::from_reason(
      "wideStringPointer(): Buffer/Uint8Array must end with a UTF-16 NUL terminator",
    ));
  }
  Ok(())
}

fn validate_ansi_string_bytes(bytes: &[u8]) -> napi::Result<()> {
  if bytes.last() != Some(&0) {
    return Err(napi::Error::from_reason(
      "ansiStringPointer(): Buffer/Uint8Array must end with a NUL terminator",
    ));
  }
  Ok(())
}

fn uint8_array_info(
  env: napi::sys::napi_env,
  raw: napi::sys::napi_value,
) -> napi::Result<Option<js_storage::ByteView>> {
  js_storage::uint8_array_info(env, raw, SHARED_STORAGE_ERROR)
}

pub(super) fn pointer(value: Unknown) -> napi::Result<DynWinRTValue> {
  use napi::sys;

  let env = value.value().env;
  let raw = value.value().value;
  let mut value_type = sys::ValueType::napi_undefined;
  unsafe { sys::napi_typeof(env, raw, &mut value_type) };
  if matches!(
    value_type,
    sys::ValueType::napi_null | sys::ValueType::napi_undefined
  ) {
    return Ok(DynWinRTValue::with_borrowed_pointer(
      dynwinrt::WinRTValue::RawPtr(std::ptr::null_mut()),
    ));
  }

  if value_type == sys::ValueType::napi_bigint {
    let bigint = unsafe { BigInt::from_napi_value(env, raw) }?;
    let (negative, bits, lossless) = bigint.get_u64();
    if negative || !lossless || bits as usize as u64 != bits {
      return Err(napi::Error::from_reason(
        "pointer(): bigint must fit in an unsigned pointer",
      ));
    }
    return Ok(DynWinRTValue::with_borrowed_pointer(
      dynwinrt::WinRTValue::RawPtr(bits as usize as *mut std::ffi::c_void),
    ));
  }
  if value_type == sys::ValueType::napi_number {
    let mut number = 0.0;
    unsafe { sys::napi_get_value_double(env, raw, &mut number) };
    let bits = crate::js_numbers::unsigned_size_number(
      number,
      "pointer(): number must be a non-negative safe integer that fits in a pointer",
    )?;
    return Ok(DynWinRTValue::with_borrowed_pointer(
      dynwinrt::WinRTValue::RawPtr(bits as *mut std::ffi::c_void),
    ));
  }
  if uint8_array_info(env, raw)?.is_some() {
    let storage = RetainedUint8Array::new(env, raw)?;
    let pointer = storage.view().pointer;
    return Ok(DynWinRTValue::with_call_storage(
      dynwinrt::WinRTValue::RawPtr(pointer.cast()),
      CallStorage::Uint8Array(storage),
    ));
  }
  // Reject existing DynWinRtValue inputs. Borrowing an Object's raw COM pointer
  // here would make it indistinguishable from an owned raw pointer to
  // adoptComPointer(), which can double-release the original wrapper's COM
  // object. Callers that already have raw pointer bits should pass those bits.
  if unsafe {
    napi::bindgen_prelude::validate_type_tag(
      env,
      raw,
      &<DynWinRTValue as napi::bindgen_prelude::TypeTag>::type_tag(),
      "DynWinRtValue",
    )
  }
  .is_ok()
  {
    return Err(napi::Error::from_reason(
      "pointer(): DynWinRtValue inputs are not accepted; pass raw pointer bits, Buffer/Uint8Array, or null instead",
    ));
  }
  Err(napi::Error::from_reason(
    "pointer(): expected bigint, number, Buffer, Uint8Array, null, or undefined",
  ))
}

fn exact_null_pointer(value: Unknown) -> napi::Result<DynWinRTValue> {
  use napi::sys;

  let env = value.value().env;
  let raw = value.value().value;
  let mut value_type = sys::ValueType::napi_undefined;
  unsafe { sys::napi_typeof(env, raw, &mut value_type) };
  if !matches!(
    value_type,
    sys::ValueType::napi_null | sys::ValueType::napi_undefined
  ) {
    return Err(napi::Error::from_reason(
      "exactNullPointer(): value must be null or undefined",
    ));
  }
  Ok(DynWinRTValue::with_borrowed_pointer(
    dynwinrt::WinRTValue::RawPtr(std::ptr::null_mut()),
  ))
}

pub(super) fn safe_data_pointer(value: Unknown, nullable: bool) -> napi::Result<DynWinRTValue> {
  use napi::sys;

  let env = value.value().env;
  let raw = value.value().value;
  let mut value_type = sys::ValueType::napi_undefined;
  unsafe { sys::napi_typeof(env, raw, &mut value_type) };
  if matches!(
    value_type,
    sys::ValueType::napi_null | sys::ValueType::napi_undefined
  ) {
    return if nullable {
      pointer(value)
    } else {
      Err(napi::Error::from_reason(
        "safeDataPointer(): null requires an explicitly nullable parameter",
      ))
    };
  }
  if uint8_array_info(env, raw)?.is_some() {
    return pointer(value);
  }
  Err(napi::Error::from_reason(
    "safeDataPointer(): expected Buffer or Uint8Array; arbitrary numeric addresses require @microsoft/dynwinrt/com/unsafe",
  ))
}

fn wide_string_pointer(value: Unknown) -> napi::Result<DynWinRTValue> {
  use napi::sys;

  let env = value.value().env;
  let raw = value.value().value;
  let mut value_type = sys::ValueType::napi_undefined;
  unsafe { sys::napi_typeof(env, raw, &mut value_type) };
  if value_type == sys::ValueType::napi_string {
    let text = unsafe { String::from_napi_value(env, raw) }?;
    if text.contains('\0') {
      return Err(napi::Error::from_reason(
        "wideStringPointer(): string must not contain embedded NUL characters",
      ));
    }
    let mut storage = text
      .encode_utf16()
      .chain(std::iter::once(0))
      .collect::<Vec<_>>()
      .into_boxed_slice();
    let ptr = storage.as_mut_ptr().cast();
    return Ok(DynWinRTValue::with_call_storage(
      dynwinrt::WinRTValue::RawPtr(ptr),
      CallStorage::Words(storage),
    ));
  }
  if let Some(array) = uint8_array_info(env, raw)? {
    let bytes = unsafe { array.bytes() };
    validate_wide_string_bytes(bytes)?;
    if !array.is_aligned(std::mem::align_of::<u16>()) {
      // Node.js pooled Buffer slices may start at an odd byte offset. Copy
      // validated UTF-16LE bytes into aligned call-local storage rather than
      // failing unpredictably on allocator alignment.
      let mut words = Vec::new();
      words.try_reserve_exact(bytes.len() / 2).map_err(|_| {
        napi::Error::from_reason("wideStringPointer(): UTF-16 copy allocation failed")
      })?;
      for chunk in bytes.chunks_exact(2) {
        words.push(u16::from_le_bytes([chunk[0], chunk[1]]));
      }
      let mut storage = words.into_boxed_slice();
      let ptr = storage.as_mut_ptr().cast();
      return Ok(DynWinRTValue::with_call_storage(
        dynwinrt::WinRTValue::RawPtr(ptr),
        CallStorage::Words(storage),
      ));
    }
  }
  pointer(value)
}

fn ansi_string_pointer(value: Unknown) -> napi::Result<DynWinRTValue> {
  use napi::sys;

  let env = value.value().env;
  let raw = value.value().value;
  let mut value_type = sys::ValueType::napi_undefined;
  unsafe { sys::napi_typeof(env, raw, &mut value_type) };
  if value_type == sys::ValueType::napi_string {
    let text = unsafe { String::from_napi_value(env, raw) }?;
    if text.contains('\0') {
      return Err(napi::Error::from_reason(
        "ansiStringPointer(): string must not contain embedded NUL characters",
      ));
    }
    if !text.is_ascii() {
      return Err(napi::Error::from_reason(
        "ansiStringPointer(): non-ASCII strings require an explicitly encoded NUL-terminated Buffer/Uint8Array",
      ));
    }
    let mut storage = text.into_bytes();
    storage.push(0);
    let mut storage = storage.into_boxed_slice();
    let ptr = storage.as_mut_ptr().cast();
    return Ok(DynWinRTValue::with_call_storage(
      dynwinrt::WinRTValue::RawPtr(ptr),
      CallStorage::Bytes(storage),
    ));
  }
  if let Some(array) = uint8_array_info(env, raw)? {
    let bytes = unsafe { array.bytes() };
    validate_ansi_string_bytes(bytes)?;
  }
  pointer(value)
}

fn safe_wide_string_pointer(value: Unknown, nullable: bool) -> napi::Result<DynWinRTValue> {
  safe_string_pointer(value, nullable, true)
}

fn safe_ansi_string_pointer(value: Unknown, nullable: bool) -> napi::Result<DynWinRTValue> {
  safe_string_pointer(value, nullable, false)
}

fn safe_string_pointer(value: Unknown, nullable: bool, wide: bool) -> napi::Result<DynWinRTValue> {
  use napi::sys;

  let env = value.value().env;
  let raw = value.value().value;
  let mut value_type = sys::ValueType::napi_undefined;
  unsafe { sys::napi_typeof(env, raw, &mut value_type) };
  if matches!(
    value_type,
    sys::ValueType::napi_null | sys::ValueType::napi_undefined
  ) {
    return if nullable {
      pointer(value)
    } else {
      Err(napi::Error::from_reason(
        "safe string pointer: null requires an explicitly nullable parameter",
      ))
    };
  }
  if value_type == sys::ValueType::napi_string || uint8_array_info(env, raw)?.is_some() {
    return if wide {
      wide_string_pointer(value)
    } else {
      ansi_string_pointer(value)
    };
  }
  Err(napi::Error::from_reason(
    "safe string pointer: expected string, Buffer, or Uint8Array; arbitrary numeric addresses require @microsoft/dynwinrt/com/unsafe",
  ))
}

fn handle_value(value: Unknown) -> napi::Result<BigInt> {
  use napi::sys;

  let env = value.value().env;
  let raw = value.value().value;
  let mut value_type = sys::ValueType::napi_undefined;
  unsafe { sys::napi_typeof(env, raw, &mut value_type) };
  if value_type == sys::ValueType::napi_bigint {
    let bigint = unsafe { BigInt::from_napi_value(env, raw) }?;
    let (negative, bits, lossless) = bigint.get_u64();
    if negative || !lossless || bits as usize as u64 != bits {
      return Err(napi::Error::from_reason(
        "handleValue(): bigint must fit in an unsigned pointer",
      ));
    }
    return Ok(BigInt::from(bits));
  }
  if value_type == sys::ValueType::napi_number {
    let mut number = 0.0;
    unsafe { sys::napi_get_value_double(env, raw, &mut number) };
    if !number.is_finite()
      || number < 0.0
      || number.fract() != 0.0
      || number > 9_007_199_254_740_991.0
      || number as u64 as usize as u64 != number as u64
    {
      return Err(napi::Error::from_reason(
        "handleValue(): number must be a non-negative safe integer that fits in a pointer",
      ));
    }
    return Ok(BigInt::from(number as u64));
  }
  if let Some(array) = uint8_array_info(env, raw)? {
    let expected = std::mem::size_of::<usize>();
    if array.length != expected {
      return Err(napi::Error::from_reason(format!(
        "handleValue(): Buffer/Uint8Array must contain exactly {expected} bytes on this target",
      )));
    }
    if array.pointer.is_null() {
      return Err(napi::Error::from_reason(
        "handleValue(): Buffer/Uint8Array backing storage is null",
      ));
    }
    let bytes = unsafe { array.bytes() };
    #[cfg(target_pointer_width = "64")]
    let bits = u64::from_le_bytes(bytes.try_into().expect("validated handle byte length"));
    #[cfg(target_pointer_width = "32")]
    let bits = u32::from_le_bytes(bytes.try_into().expect("validated handle byte length")) as u64;
    return Ok(BigInt::from(bits));
  }
  Err(napi::Error::from_reason(
    "handleValue(): expected bigint, number, Buffer, or Uint8Array",
  ))
}

fn adopt_com_pointer(
  env: Env,
  value: &DynWinRTValue,
  iid: Option<&WinGUID>,
) -> napi::Result<DynWinRTValue> {
  value.ensure_existing_com_apartment()?;
  let ptr = take_native_output_pointer(value, PointerProvenance::ComOutput, "COM interface")?;
  let retention = value.take_output_subsystem().pin;
  let binding = value.take_com_binding();
  if ptr.is_null() {
    return Err(napi::Error::from_reason(
      "Owned COM interface output was null",
    ));
  }
  let adopted = dynwinrt::WinRTValue::Object(
    dynwinrt::ComObject::new(unsafe { IUnknown::from_raw(ptr) })
      .with_subsystem_retention(retention),
  );
  match iid {
    Some(iid) => adopted
      .cast(&iid.0)
      .map(DynWinRTValue::classic)
      .map_err(|error| com_error_in(env, error))
      .and_then(|value| {
        value.bind_current_com_apartment_in(env)?;
        if binding.is_some() {
          value.set_com_binding(binding);
        }
        Ok(value)
      }),
    None => {
      let value = DynWinRTValue::classic(adopted);
      value.bind_current_com_apartment_in(env)?;
      if binding.is_some() {
        value.set_com_binding(binding);
      }
      Ok(value)
    }
  }
}

fn project_winrt_async(
  env: Env,
  value: &DynWinRTValue,
  async_type: &DynWinRTType,
) -> napi::Result<DynWinRTValue> {
  if value.subsystem_retention().is_some() {
    return Err(napi::Error::from_reason(
      "Cannot transfer a subsystem-dependent COM reference to a WinRT async operation",
    ));
  }
  let cloned = value.clone_winrt();
  dynwinrt::com::project_winrt_async(&cloned, async_type.type_handle())
    .map(DynWinRTValue::new)
    .map_err(|error| com_error_in(env, error))
}

fn explicit_raw_com_pointer(
  value: Unknown,
  operation: &str,
) -> napi::Result<*mut std::ffi::c_void> {
  let value = pointer(value)?;
  if value.has_pointer_owner() {
    return Err(napi::Error::from_reason(format!(
      "{operation}(): Buffer and Uint8Array backing addresses are not accepted; pass explicit numeric pointer bits",
    )));
  }
  let ptr = match &*value.winrt() {
    dynwinrt::WinRTValue::RawPtr(ptr) => Ok(*ptr),
    dynwinrt::WinRTValue::Null => Ok(std::ptr::null_mut()),
    _ => Err(napi::Error::from_reason(format!(
      "{operation}(): expected bigint, number, null, or undefined",
    ))),
  };
  ptr
}

fn unsafe_adopt_owned_com_pointer(
  env: Env,
  value: Unknown,
  iid: &WinGUID,
) -> napi::Result<DynWinRTValue> {
  let ptr = explicit_raw_com_pointer(value, "adoptOwnedComPointer")?;
  adopt_owned_com_pointer_bits(Some(env), ptr, iid)
}

fn adopt_owned_com_pointer_bits(
  env: Option<Env>,
  ptr: *mut std::ffi::c_void,
  iid: &WinGUID,
) -> napi::Result<DynWinRTValue> {
  if ptr.is_null() {
    return Ok(DynWinRTValue::classic(dynwinrt::WinRTValue::Null));
  }
  unsafe { dynwinrt::com::adopt_com_pointer(ptr) }
    .cast(&iid.0)
    .map(DynWinRTValue::classic)
    .map_err(|error| com_error_opt(env, error))
    .and_then(|value| {
      match env {
        Some(env) => value.bind_current_com_apartment_in(env)?,
        None => value.bind_current_com_apartment()?,
      }
      Ok(value)
    })
}

fn unsafe_borrow_com_pointer(
  env: Env,
  value: Unknown,
  iid: &WinGUID,
) -> napi::Result<DynWinRTValue> {
  let ptr = explicit_raw_com_pointer(value, "borrowComPointer")?;
  borrow_com_pointer_bits(Some(env), ptr, iid)
}

fn borrow_com_pointer_bits(
  env: Option<Env>,
  ptr: *mut std::ffi::c_void,
  iid: &WinGUID,
) -> napi::Result<DynWinRTValue> {
  if ptr.is_null() {
    return Ok(DynWinRTValue::classic(dynwinrt::WinRTValue::Null));
  }
  let borrowed = unsafe { windows::core::IUnknown::from_raw_borrowed(&ptr) }
    .ok_or_else(|| napi::Error::from_reason("borrowComPointer(): pointer must be non-null"))?;
  dynwinrt::WinRTValue::object(borrowed.clone())
    .cast(&iid.0)
    .map(DynWinRTValue::classic)
    .map_err(|error| com_error_opt(env, error))
    .and_then(|value| {
      match env {
        Some(env) => value.bind_current_com_apartment_in(env)?,
        None => value.bind_current_com_apartment()?,
      }
      Ok(value)
    })
}

fn adopt_co_task_mem_pointer(value: &DynWinRTValue) -> napi::Result<DynWinRTValue> {
  let ptr = take_native_output_pointer(
    value,
    PointerProvenance::CoTaskMemOutput,
    "CoTaskMem allocation",
  )?;
  if ptr.is_null() {
    return Ok(DynWinRTValue::classic(dynwinrt::WinRTValue::Null));
  }
  Ok(DynWinRTValue::with_pointer_owner(
    dynwinrt::WinRTValue::RawPtr(ptr),
    NativePointerOwner::CoTaskMem(ptr),
  ))
}

fn as_pointer_bigint(value: &DynWinRTValue) -> napi::Result<BigInt> {
  validate_pointer_owner(value)?;
  let bits = match &*value.winrt() {
    dynwinrt::WinRTValue::Object(_) => {
      return Err(napi::Error::from_reason(
        "Managed COM objects cannot be exported as raw pointer addresses",
      ));
    }
    dynwinrt::WinRTValue::RawPtr(ptr) => *ptr as usize,
    dynwinrt::WinRTValue::Null => 0,
    _ => {
      return Err(napi::Error::from_reason(
        "Value is not a pointer or COM object",
      ));
    }
  };
  Ok(BigInt::from(bits as u64))
}

fn take_co_task_mem_wide_string(value: &DynWinRTValue) -> napi::Result<String> {
  let ptr = take_native_output_pointer(value, PointerProvenance::CoTaskMemOutput, "wide-string")?;
  if ptr.is_null() {
    return Ok(String::new());
  }
  let result = unsafe { windows::core::PCWSTR(ptr.cast()).to_string() }
    .map_err(|error| napi::Error::from_reason(error.to_string()));
  unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(ptr)) };
  result
}

fn take_co_task_mem_ansi_string(value: &DynWinRTValue) -> napi::Result<String> {
  let ptr = take_native_output_pointer(value, PointerProvenance::CoTaskMemOutput, "ANSI-string")?;
  if ptr.is_null() {
    return Ok(String::new());
  }
  let result = unsafe { windows::core::PCSTR(ptr.cast()).to_string() }
    .map_err(|error| napi::Error::from_reason(error.to_string()));
  unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(ptr)) };
  result
}

fn take_bstr(value: &DynWinRTValue) -> napi::Result<String> {
  let ptr = take_native_output_pointer(value, PointerProvenance::BstrOutput, "BSTR")?;
  if ptr.is_null() {
    return Ok(String::new());
  }
  let value = unsafe { windows::core::BSTR::from_raw(ptr.cast()) };
  String::try_from(&value).map_err(|error| napi::Error::from_reason(error.to_string()))
}

fn take_owned_handle(
  value: &DynWinRTValue,
  cleanup: dynwinrt::com::OwnedHandleCleanup,
  description: &str,
) -> napi::Result<DynComOwnedHandle> {
  let ptr = take_native_output_pointer(
    value,
    PointerProvenance::OwnedHandleOutput(cleanup),
    description,
  )?;
  if ptr.is_null() {
    return Err(napi::Error::from_reason(format!(
      "{description} returned a null handle on success"
    )));
  }
  Ok(DynComOwnedHandle::new(ptr.addr(), cleanup))
}

fn copy_callback_bstr(value: &DynWinRTValue) -> napi::Result<Option<String>> {
  let dynwinrt::com::Value::Bstr(value) = value.to_com_value()? else {
    return Err(napi::Error::from_reason("COM callback value is not a BSTR"));
  };
  Ok(value.as_deref().map(str::to_owned))
}

pub(super) fn validate_pointer_owner(value: &DynWinRTValue) -> napi::Result<()> {
  value.validate_pointer_owner()
}

#[cfg(test)]
pub(super) fn with_com_invocation_args<T>(
  args: &[&DynWinRTValue],
  invoke: impl FnOnce(&[dynwinrt::com::Value]) -> napi::Result<T>,
) -> napi::Result<T> {
  with_com_invocation_args_guarded(None, args, |args, _| invoke(args))
}

struct ComInputGuard {
  pins: Vec<super::com_input::InputBindings>,
  bindings: Vec<crate::com_value::ComApartmentBinding>,
  _call: crate::initialization::NativeCallGuard,
}

impl ComInputGuard {
  fn pin(env: Option<Env>, args: &[&DynWinRTValue]) -> napi::Result<Self> {
    let call = crate::initialization::NativeCallGuard::enter();
    // Admit the whole batch before cloning even its first interface reference.
    for arg in args {
      arg.check_com_input_state_opt(env)?;
    }
    Ok(Self {
      pins: args
        .iter()
        .filter_map(|arg| arg.pin_input_bindings())
        .collect::<napi::Result<Vec<_>>>()?,
      bindings: args.iter().filter_map(|arg| arg.com_binding()).collect(),
      _call: call,
    })
  }

  fn check(&self, env: Option<Env>) -> napi::Result<()> {
    for pin in &self.pins {
      pin.ensure_idle_opt(env)?;
    }
    for binding in &self.bindings {
      binding.ensure_idle_opt(env)?;
    }
    Ok(())
  }

  fn check_native(&self) -> windows::core::Result<()> {
    self.check(None).map_err(|error| {
      windows::core::Error::new(
        windows::core::HRESULT(0x80070057u32 as i32),
        error.reason.as_str(),
      )
    })
  }
}

fn admit_com_inputs(env: Option<Env>, args: &[&DynWinRTValue]) -> napi::Result<ComInputGuard> {
  let guard = ComInputGuard::pin(env, args)?;
  for arg in args {
    arg.admit_com_input_opt(env)?;
  }
  guard.check(env)?;
  Ok(guard)
}

pub(super) fn with_win32_input_leases<T>(
  args: &[&DynWinRTValue],
  invoke: impl FnOnce(&dyn Fn() -> napi::Result<()>) -> napi::Result<T>,
) -> napi::Result<T> {
  let guard = admit_com_inputs(None, args)?;
  let _borrows = args
    .iter()
    .map(|arg| arg.acquire_borrow_guard())
    .collect::<napi::Result<Vec<_>>>()?;
  let _leases = crate::com_value::collect_invocation_leases(args)?;
  guard.check(None)?;
  invoke(&|| guard.check(None))
}

fn with_com_invocation_args_guarded<T>(
  env: Option<Env>,
  args: &[&DynWinRTValue],
  invoke: impl FnOnce(
    &[dynwinrt::com::Value],
    &dyn Fn() -> windows::core::Result<()>,
  ) -> napi::Result<T>,
) -> napi::Result<T> {
  let guard = admit_com_inputs(env, args)?;
  let _leases = crate::com_value::collect_invocation_leases(args)?;
  let converted = args
    .iter()
    .map(|arg| match env {
      Some(env) => arg.to_com_value_in(env),
      None => arg.to_com_value(),
    })
    .collect::<napi::Result<Vec<_>>>()?;
  guard.check(env)?;
  invoke(&converted, &|| guard.check_native())
}

pub(super) fn take_native_output_pointer(
  value: &DynWinRTValue,
  expected: PointerProvenance,
  description: &str,
) -> napi::Result<*mut std::ffi::c_void> {
  value.ensure_not_actively_borrowed()?;
  if value.has_pointer_owner() {
    return Err(napi::Error::from_reason(format!(
      "Cannot consume an owner-backed {description} pointer"
    )));
  }
  if value.pointer_provenance() != expected {
    return Err(napi::Error::from_reason(format!(
      "only owned native outputs may be consumed: cannot consume {description} pointer with {:?} provenance; expected {:?}",
      value.pointer_provenance(), expected
    )));
  }
  match value.replace_winrt(dynwinrt::WinRTValue::Null)? {
    dynwinrt::WinRTValue::RawPtr(ptr) => {
      value.clear_pointer_provenance();
      Ok(ptr)
    }
    dynwinrt::WinRTValue::Null => {
      value.clear_pointer_provenance();
      Ok(std::ptr::null_mut())
    }
    other => {
      let _ = value.replace_winrt(other);
      Err(napi::Error::from_reason(format!(
        "Expected a {description} raw pointer"
      )))
    }
  }
}

fn iid_pointer(value: &WinGUID) -> DynWinRTValue {
  // Owner-backed: the boxed GUID is freed when the returned DynWinRtValue is
  // dropped / GC'd, instead of being leaked into a process-lifetime cache. The
  // REFIID is only read during the synchronous COM call the value is passed to,
  // and the JS temporary holding it outlives that call, so this is safe.
  let ptr = Box::into_raw(Box::new(value.0));
  DynWinRTValue::with_pointer_owner(
    dynwinrt::WinRTValue::RawPtr(ptr as *mut std::ffi::c_void),
    NativePointerOwner::Guid(ptr),
  )
}

const MAX_CACHED_POD_LAYOUTS: usize = 4096;

pub(super) fn native_struct_layout(
  descriptor: &str,
) -> napi::Result<std::sync::Arc<dynwinrt::com::NativeStructLayout>> {
  static CACHE: OnceLock<Mutex<HashMap<String, Arc<dynwinrt::com::NativeStructLayout>>>> =
    OnceLock::new();
  let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
  if let Ok(guard) = cache.lock() {
    if let Some(layout) = guard.get(descriptor) {
      return Ok(Arc::clone(layout));
    }
  }
  let parsed = dynwinrt::com::raw::parse_native_struct_descriptor(descriptor)
    .map_err(|error| napi::Error::from_reason(error.into_message()))?;
  if let Ok(mut guard) = cache.lock() {
    if let Some(layout) = guard.get(descriptor) {
      return Ok(Arc::clone(layout));
    }
    if guard.len() < MAX_CACHED_POD_LAYOUTS {
      guard.insert(descriptor.to_owned(), Arc::clone(&parsed));
    }
  }
  Ok(parsed)
}

pub(super) fn native_union_layout(
  descriptor: &str,
) -> napi::Result<std::sync::Arc<dynwinrt::com::NativeUnionLayout>> {
  static CACHE: OnceLock<Mutex<HashMap<String, Arc<dynwinrt::com::NativeUnionLayout>>>> =
    OnceLock::new();
  let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
  if let Ok(guard) = cache.lock() {
    if let Some(layout) = guard.get(descriptor) {
      return Ok(Arc::clone(layout));
    }
  }
  let parsed = dynwinrt::com::raw::parse_native_union_descriptor(descriptor)
    .map_err(|error| napi::Error::from_reason(error.into_message()))?;
  if let Ok(mut guard) = cache.lock() {
    if guard.len() < MAX_CACHED_POD_LAYOUTS {
      guard.insert(descriptor.to_owned(), Arc::clone(&parsed));
    }
  }
  Ok(parsed)
}

fn semantic_native_union_layout(
  descriptor: &str,
) -> napi::Result<std::sync::Arc<dynwinrt::com::NativeUnionLayout>> {
  native_union_layout(descriptor).and_then(|layout| {
    if layout.contains_nested_union() {
      Err(napi::Error::from_reason(format!(
        "Semantic native union `{}` contains a nested union; use @microsoft/dynwinrt/com/unsafe/raw",
        layout.name()
      )))
    } else {
      Ok(layout)
    }
  })
}

#[cfg(test)]
fn com_error(error: dynwinrt::Error) -> napi::Error {
  napi::Error::from_reason(error.message())
}

fn bigint_i64(value: BigInt, name: &str) -> napi::Result<i64> {
  let (value, lossless) = value.get_i64();
  if lossless {
    Ok(value)
  } else {
    Err(napi::Error::from_reason(format!(
      "{name} value must fit in a signed 64-bit integer"
    )))
  }
}

fn bigint_u64(value: BigInt, name: &str) -> napi::Result<u64> {
  let (negative, value, lossless) = value.get_u64();
  if !negative && lossless {
    Ok(value)
  } else {
    Err(napi::Error::from_reason(format!(
      "{name} value must fit in an unsigned 64-bit integer"
    )))
  }
}

fn checked_signed_number(value: f64, min: i64, max: i64, name: &str) -> napi::Result<i64> {
  if !value.is_finite() || value.fract() != 0.0 || value < min as f64 || value > max as f64 {
    return Err(napi::Error::from_reason(format!(
      "{name} value is out of range or not an integral number ({min}..={max})"
    )));
  }
  Ok(value as i64)
}

fn checked_unsigned_number(value: f64, max: u64, name: &str) -> napi::Result<u64> {
  if !value.is_finite() || value.fract() != 0.0 || value < 0.0 || value > max as f64 {
    return Err(napi::Error::from_reason(format!(
      "{name} value is out of range or not an integral number (0..={max})"
    )));
  }
  Ok(value as u64)
}

fn optional_com_object(
  value: Option<&DynWinRTValue>,
  name: &str,
) -> napi::Result<Option<windows::core::IUnknown>> {
  value
    .map(|value| {
      value.admit_com_input()?;
      value
        .winrt_as_object()
        .ok_or_else(|| napi::Error::from_reason(format!("{name} requires a COM object or null")))
    })
    .transpose()
}

fn variant_kind(typ: dynwinrt::com::VariantType) -> &'static str {
  match typ {
    dynwinrt::com::VariantType::Empty => "empty",
    dynwinrt::com::VariantType::Null => "null",
    dynwinrt::com::VariantType::I8 => "i8",
    dynwinrt::com::VariantType::U8 => "u8",
    dynwinrt::com::VariantType::I16 => "i16",
    dynwinrt::com::VariantType::U16 => "u16",
    dynwinrt::com::VariantType::I32 => "i32",
    dynwinrt::com::VariantType::U32 => "u32",
    dynwinrt::com::VariantType::I64 => "i64",
    dynwinrt::com::VariantType::U64 => "u64",
    dynwinrt::com::VariantType::Int => "int",
    dynwinrt::com::VariantType::UInt => "uint",
    dynwinrt::com::VariantType::F32 => "f32",
    dynwinrt::com::VariantType::F64 => "f64",
    dynwinrt::com::VariantType::Date => "date",
    dynwinrt::com::VariantType::Currency => "currency",
    dynwinrt::com::VariantType::Decimal => "decimal",
    dynwinrt::com::VariantType::Error => "error",
    dynwinrt::com::VariantType::Bool => "bool",
    dynwinrt::com::VariantType::Bstr => "bstr",
    dynwinrt::com::VariantType::Unknown => "unknown",
    dynwinrt::com::VariantType::Dispatch => "dispatch",
    dynwinrt::com::VariantType::SafeArray(_) => "safeArray",
  }
}

fn safe_array_element_kind(typ: dynwinrt::com::SafeArrayElementType) -> &'static str {
  match typ {
    dynwinrt::com::SafeArrayElementType::I8 => "i8",
    dynwinrt::com::SafeArrayElementType::U8 => "u8",
    dynwinrt::com::SafeArrayElementType::I16 => "i16",
    dynwinrt::com::SafeArrayElementType::U16 => "u16",
    dynwinrt::com::SafeArrayElementType::I32 => "i32",
    dynwinrt::com::SafeArrayElementType::U32 => "u32",
    dynwinrt::com::SafeArrayElementType::I64 => "i64",
    dynwinrt::com::SafeArrayElementType::U64 => "u64",
    dynwinrt::com::SafeArrayElementType::F32 => "f32",
    dynwinrt::com::SafeArrayElementType::F64 => "f64",
    dynwinrt::com::SafeArrayElementType::Bool => "bool",
    dynwinrt::com::SafeArrayElementType::Bstr => "bstr",
    dynwinrt::com::SafeArrayElementType::Unknown => "unknown",
    dynwinrt::com::SafeArrayElementType::Dispatch => "dispatch",
    dynwinrt::com::SafeArrayElementType::Variant => "variant",
  }
}

fn safe_array_element_type_from_name(
  name: &str,
) -> napi::Result<dynwinrt::com::SafeArrayElementType> {
  Ok(match name {
    "i8" => dynwinrt::com::SafeArrayElementType::I8,
    "u8" => dynwinrt::com::SafeArrayElementType::U8,
    "i16" => dynwinrt::com::SafeArrayElementType::I16,
    "u16" => dynwinrt::com::SafeArrayElementType::U16,
    "i32" => dynwinrt::com::SafeArrayElementType::I32,
    "u32" => dynwinrt::com::SafeArrayElementType::U32,
    "i64" => dynwinrt::com::SafeArrayElementType::I64,
    "u64" => dynwinrt::com::SafeArrayElementType::U64,
    "f32" => dynwinrt::com::SafeArrayElementType::F32,
    "f64" => dynwinrt::com::SafeArrayElementType::F64,
    "bool" => dynwinrt::com::SafeArrayElementType::Bool,
    "bstr" => dynwinrt::com::SafeArrayElementType::Bstr,
    "unknown" => dynwinrt::com::SafeArrayElementType::Unknown,
    "dispatch" => dynwinrt::com::SafeArrayElementType::Dispatch,
    "variant" => dynwinrt::com::SafeArrayElementType::Variant,
    _ => {
      return Err(napi::Error::from_reason(format!(
        "Unsupported SAFEARRAY element type `{name}`"
      )));
    }
  })
}

native_class! {
  pub struct DynComType(pub(super) dynwinrt::com::Type);
}

native_class! {
  pub struct DynComMethodSig(dynwinrt::com::MethodSignature);
}

#[napi]
impl DynComMethodSig {
  #[napi(constructor)]
  pub fn new() -> Self {
    Self(dynwinrt::com::MethodSignature::new(&TABLE))
  }

  #[napi]
  pub fn with_context_effect(&self, descriptor: String) -> napi::Result<Self> {
    let effect = super::com_borrowed::parse_effect(&descriptor)?;
    Ok(Self(self.0.clone().with_context_effect(effect)))
  }

  #[napi]
  pub fn add_in(&self, typ: &DynComType) -> Self {
    Self(self.0.clone().add_in(typ.0.clone()))
  }

  #[napi]
  pub fn add_nullable_in(&self, typ: &DynComType) -> Self {
    Self(self.0.clone().add_nullable_in(typ.0.clone()))
  }

  #[napi]
  pub fn add_out(&self, typ: &DynComType) -> Self {
    Self(self.0.clone().add_out(typ.0.clone()))
  }

  #[napi]
  pub fn add_optional_out(&self, typ: &DynComType) -> Self {
    Self(self.0.clone().add_optional_out(typ.0.clone()))
  }

  #[napi]
  pub fn capture_dispatch_invoke_hresult(&self) -> Self {
    Self(self.0.clone().capture_dispatch_invoke_hresult())
  }

  #[napi]
  pub fn canonical_format_etc_result(
    &self,
    input_param_index: f64,
    output_param_index: f64,
  ) -> napi::Result<Self> {
    let input = checked_unsigned_number(input_param_index, u32::MAX.into(), "inputParamIndex")?;
    let output = checked_unsigned_number(output_param_index, u32::MAX.into(), "outputParamIndex")?;
    Ok(Self(self.0.clone().canonical_format_etc_result(
      input as usize,
      output as usize,
    )))
  }

  #[napi]
  pub fn add_in_out(&self, typ: &DynComType) -> Self {
    Self(self.0.clone().add_in_out(typ.0.clone()))
  }

  #[napi]
  pub fn add_nullable_in_out(&self, typ: &DynComType) -> Self {
    Self(self.0.clone().add_nullable_in_out(typ.0.clone()))
  }

  #[napi]
  pub fn add_out_fill(&self, typ: &DynComType) -> Self {
    Self(self.0.clone().add_out_fill(typ.0.clone()))
  }

  #[napi]
  pub fn add_input_buffer(
    &self,
    env: Env,
    element_type: &DynComType,
    count_param_index: f64,
    actual_length_param_index: Option<f64>,
    count_in_bytes: bool,
  ) -> napi::Result<Self> {
    let count_param_index = crate::js_numbers::js_u32(count_param_index, "countParamIndex")?;
    let actual_length_param_index = actual_length_param_index
      .map(|index| crate::js_numbers::js_u32(index, "actualLengthParamIndex"))
      .transpose()?;
    self
      .0
      .clone()
      .add_input_buffer(
        element_type.0.clone(),
        count_param_index as usize,
        actual_length_param_index.map(|index| index as usize),
        if count_in_bytes {
          dynwinrt::com::BufferCountUnit::Bytes
        } else {
          dynwinrt::com::BufferCountUnit::Elements
        },
      )
      .map(Self)
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn add_input_string_array(
    &self,
    env: Env,
    wide: bool,
    count_param_index: f64,
  ) -> napi::Result<Self> {
    let count_param_index = crate::js_numbers::js_u32(count_param_index, "countParamIndex")?;
    self
      .0
      .clone()
      .add_input_string_array(
        if wide {
          dynwinrt::com::StringEncoding::Utf16
        } else {
          dynwinrt::com::StringEncoding::Ansi
        },
        count_param_index as usize,
      )
      .map(Self)
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn add_caller_output_buffer(
    &self,
    env: Env,
    element_type: &DynComType,
    capacity_param_index: f64,
    actual_length_param_index: Option<f64>,
    count_in_bytes: bool,
    two_call: bool,
  ) -> napi::Result<Self> {
    let capacity_param_index =
      crate::js_numbers::js_u32(capacity_param_index, "capacityParamIndex")?;
    let actual_length_param_index = actual_length_param_index
      .map(|index| crate::js_numbers::js_u32(index, "actualLengthParamIndex"))
      .transpose()?;
    self
      .0
      .clone()
      .add_caller_output_buffer(
        element_type.0.clone(),
        capacity_param_index as usize,
        actual_length_param_index.map(|index| index as usize),
        if count_in_bytes {
          dynwinrt::com::BufferCountUnit::Bytes
        } else {
          dynwinrt::com::BufferCountUnit::Elements
        },
        two_call,
      )
      .map(Self)
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn add_enumerator_next_buffer(
    &self,
    env: Env,
    element_type: &DynComType,
    capacity_param_index: f64,
    fetched_param_index: f64,
  ) -> napi::Result<Self> {
    let capacity_param_index =
      crate::js_numbers::js_u32(capacity_param_index, "capacityParamIndex")?;
    let fetched_param_index = crate::js_numbers::js_u32(fetched_param_index, "fetchedParamIndex")?;
    self
      .0
      .clone()
      .add_enumerator_next_buffer(
        element_type.0.clone(),
        capacity_param_index as usize,
        fetched_param_index as usize,
      )
      .map(Self)
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn add_co_task_mem_output_buffer(
    &self,
    env: Env,
    element_type: &DynComType,
    count_param_index: f64,
    count_in_bytes: bool,
  ) -> napi::Result<Self> {
    let count_param_index = crate::js_numbers::js_u32(count_param_index, "countParamIndex")?;
    self
      .0
      .clone()
      .add_callee_allocated_buffer(
        element_type.0.clone(),
        count_param_index as usize,
        if count_in_bytes {
          dynwinrt::com::BufferCountUnit::Bytes
        } else {
          dynwinrt::com::BufferCountUnit::Elements
        },
        dynwinrt::com::BufferAllocator::CoTaskMem,
      )
      .map(Self)
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn returns(&self, typ: &DynComType) -> Self {
    Self(self.0.clone().returns(typ.0.clone()))
  }

  #[napi]
  pub fn returns_void(&self) -> Self {
    Self(self.0.clone().returns_void())
  }

  #[napi]
  pub fn preserve_hresult(&self) -> Self {
    Self(self.0.clone().preserve_hresult())
  }

  #[napi]
  pub fn outputs_on_success(&self, empty_status: f64) -> napi::Result<Self> {
    let status = crate::js_numbers::js_i32(empty_status, "emptyStatus")?;
    Ok(Self(self.0.clone().outputs_on_success(status)))
  }

  #[napi]
  pub fn preserve_enumerator_next_hresult(&self) -> Self {
    Self(self.0.clone().preserve_enumerator_next_hresult())
  }

  #[napi]
  pub fn preserve_enumerator_next_hresult_at(&self, vtable_index: f64) -> napi::Result<Self> {
    let vtable_index = crate::js_numbers::js_u32(vtable_index, "vtableIndex")?;
    Ok(Self(
      self
        .0
        .clone()
        .preserve_enumerator_next_hresult_at(vtable_index as usize),
    ))
  }
}

native_class! {
  pub struct DynComInterface(dynwinrt::com::Interface);
}

#[napi]
impl DynComInterface {
  #[napi]
  pub fn add_base_interface(&self, env: Env, iid: &WinGUID) -> napi::Result<Self> {
    self
      .0
      .clone()
      .add_base_interface(iid.0)
      .map(Self)
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn add_method(&self, name: String, signature: &DynComMethodSig) -> Self {
    Self(self.0.clone().add_method(&name, signature.0.clone()))
  }

  #[napi]
  pub fn add_method_at(
    &self,
    env: Env,
    vtable_index: f64,
    name: String,
    signature: &DynComMethodSig,
  ) -> napi::Result<Self> {
    let vtable_index = crate::js_numbers::js_u32(vtable_index, "vtableIndex")?;
    self
      .0
      .clone()
      .add_method_at(vtable_index as usize, &name, signature.0.clone())
      .map(Self)
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn method(&self, vtable_index: f64) -> napi::Result<DynComMethodHandle> {
    let vtable_index = crate::js_numbers::js_u32(vtable_index, "vtableIndex")?;
    self
      .0
      .method(vtable_index as usize)
      .map(DynComMethodHandle)
      .ok_or_else(|| {
        napi::Error::from_reason(format!("No COM method at vtable index {vtable_index}"))
      })
  }
}

native_class! {
  pub struct DynComUnsafeInterface(dynwinrt::com::Interface);
}

#[napi]
impl DynComUnsafeInterface {
  #[napi]
  pub fn add_method_at(
    &self,
    env: Env,
    vtable_index: f64,
    name: String,
    signature: &DynComMethodSig,
  ) -> napi::Result<Self> {
    let vtable_index = crate::js_numbers::js_u32(vtable_index, "vtableIndex")?;
    self
      .0
      .clone()
      .add_method_at(vtable_index as usize, &name, signature.0.clone())
      .map(Self)
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn method(&self, vtable_index: f64) -> napi::Result<DynComMethodHandle> {
    let vtable_index = crate::js_numbers::js_u32(vtable_index, "vtableIndex")?;
    self
      .0
      .method(vtable_index as usize)
      .map(DynComMethodHandle)
      .ok_or_else(|| {
        napi::Error::from_reason(format!("No COM method at vtable index {vtable_index}"))
      })
  }
}

native_class! {
  pub struct DynComMethodHandle(dynwinrt::com::MethodHandle);
}

native_class! {
  pub struct DynComRawDispatchState {
    entered: std::cell::Cell<bool>,
  }
}

struct DispatchInvokeResultState {
  owner_thread: ThreadId,
  released: bool,
  result: Option<DynWinRTValue>,
  excep_info: Option<DynWinRTValue>,
}

native_class! {
  pub struct DynComDispatchInvokeResult {
    hresult: i32,
    state: Storage<RefCell<DispatchInvokeResultState>>,
    arg_err: Option<u32>,
    finalization_error: Option<String>,
  }
}

impl ApartmentOwner for RefCell<DispatchInvokeResultState> {
  fn check(&self) -> napi::Result<()> {
    let state = self
      .try_borrow_mut()
      .map_err(|_| napi::Error::from_reason("Active COM dispatch result borrow"))?;
    if state.owner_thread != std::thread::current().id() {
      return Err(napi::Error::from_reason(
        "Apartment-bound DynComDispatchInvokeResult used from a different thread",
      ));
    }
    Ok(())
  }

  fn release(&self) -> napi::Result<()> {
    self.check()?;
    let (result, excep_info) = {
      let mut state = self.borrow_mut();
      state.released = true;
      (state.result.take(), state.excep_info.take())
    };
    // Both slots must be empty before either native release can reenter JS.
    let result = result.map(|v| v.release()).transpose();
    let info = excep_info.map(|v| v.release()).transpose();
    result.and(info).map(|_| ())
  }
}

#[napi]
impl DynComDispatchInvokeResult {
  #[napi(getter)]
  pub fn hresult(&self) -> i32 {
    self.hresult
  }

  #[napi(getter)]
  pub fn arg_err(&self) -> Option<u32> {
    self.arg_err
  }

  #[napi(getter)]
  pub fn finalization_error(&self) -> Option<String> {
    self.finalization_error.clone()
  }

  #[napi(getter)]
  pub fn released(&self) -> bool {
    self.state.borrow().released
  }

  #[napi]
  pub fn take_result(&self) -> napi::Result<Option<DynWinRTValue>> {
    self.state.check()?;
    let mut state = self.state.borrow_mut();
    if state.released {
      return Err(napi::Error::from_reason(
        "DynComDispatchInvokeResult has been released",
      ));
    }
    Ok(state.result.take())
  }

  #[napi]
  pub fn take_excep_info(&self) -> napi::Result<Option<DynWinRTValue>> {
    self.state.check()?;
    let mut state = self.state.borrow_mut();
    if state.released {
      return Err(napi::Error::from_reason(
        "DynComDispatchInvokeResult has been released",
      ));
    }
    Ok(state.excep_info.take())
  }

  #[napi]
  pub fn release(&self) -> napi::Result<()> {
    self.state.release()
  }

  #[napi]
  pub fn dispose(&self) -> napi::Result<()> {
    self.release()
  }
}

type MethodRetention = Option<Arc<dynwinrt::win32::subsystem::SubsystemRetention>>;

fn method_retention(obj: &DynWinRTValue, args: &[&DynWinRTValue]) -> napi::Result<MethodRetention> {
  let retention = obj.subsystem_retention();
  // A native container may retain the input past this call and return it via
  // another wrapper. An inherited lease doesn't cover other aliases of the receiver.
  if (!obj.factory_origin() || retention.is_none())
    && args.iter().any(|arg| arg.subsystem_retention().is_some())
  {
    return Err(napi::Error::from_reason(
      "Cannot pass a subsystem-dependent COM input to a receiver without subsystem retention from a direct factory",
    ));
  }
  Ok(retention)
}

fn method_output(
  value: dynwinrt::com::Value,
  kind: dynwinrt::com::PointerOutputKind,
  retention: &MethodRetention,
) -> DynWinRTValue {
  use dynwinrt::com::Value;
  let value = match value {
    Value::WinRt(dynwinrt::WinRTValue::Object(object)) => Value::WinRt(
      dynwinrt::WinRTValue::Object(object.with_subsystem_retention(retention.clone())),
    ),
    other => other,
  };
  let needs_output_pin = matches!(
    value,
    Value::WinRt(dynwinrt::WinRTValue::Object(_))
      | Value::Buffer(_)
      | Value::PropVariant(_)
      | Value::StgMedium(_)
      | Value::DispatchParams(_)
  ) || matches!(kind, dynwinrt::com::PointerOutputKind::Com);
  let output = DynWinRTValue::from_com_value(value, kind);
  // Capture walks nested VARIANT/SAFEARRAY interfaces, including failed
  // captures. Scalar Automation outputs must not inherit a receiver lease.
  if needs_output_pin || output.has_input_bindings() {
    output.retain_subsystem(retention.clone().into());
  }
  output
}

#[napi]
impl DynComMethodHandle {
  fn invoke_managed(
    &self,
    env: Option<Env>,
    obj: &DynWinRTValue,
    args: Vec<&DynWinRTValue>,
  ) -> napi::Result<Vec<DynWinRTValue>> {
    let retention = method_retention(obj, &args)?;
    if !self.0.has_context_effect() {
      match env {
        Some(env) => obj.ensure_tracked_com_idle_in(env)?,
        None => obj.ensure_tracked_com_idle_opt_for_test()?,
      }
      let receiver_guard = ComInputGuard::pin(env, &[obj])?;
      let view = obj
        .winrt_as_object()
        .ok_or_else(|| napi::Error::from_reason("COM invocation requires a live object"))?;
      receiver_guard.check(env)?;
      return with_com_invocation_args_guarded(env, &args, |args, check| {
        unsafe {
          self
            .0
            .invoke_values_with_output_kinds_guarded(view.as_raw(), args, || {
              receiver_guard.check_native()?;
              check()
            })
        }
        .map_err(|error| com_error_opt(env, error))
        .map(|values| {
          values
            .into_iter()
            .map(|(value, kind)| method_output(value, kind, &retention))
            .collect()
        })
      });
    }
    let context = match env {
      Some(env) => obj.com_context_in(env)?,
      None => obj.com_context_opt_for_test()?,
    };
    let view = obj
      .winrt_as_object()
      .ok_or_else(|| napi::Error::from_reason("COM invocation requires a live object"))?;
    with_com_invocation_args_guarded(env, &args, |args, check| {
      let result = unsafe {
        dynwinrt::com::borrowed::invoke_managed_guarded(&self.0, &context, &view, args, check)
      }
      .map_err(|error| com_error_opt(env, error))?;
      result
        .values
        .into_iter()
        .map(|(value, kind)| {
          let value = method_output(value, kind, &retention);
          if let Some(context) = result.output_context.as_ref() {
            value.retain_com_context(context.clone())?;
          }
          Ok(value)
        })
        .collect::<napi::Result<Vec<_>>>()
    })
  }

  fn invoke_impl(
    &self,
    env: Option<Env>,
    obj: &DynWinRTValue,
    args: Vec<&DynWinRTValue>,
  ) -> napi::Result<DynWinRTValue> {
    obj.ensure_com_apartment()?;
    if self.0.result_count() > 1 {
      return Err(napi::Error::from_reason(
        "invoke() cannot discard multiple COM results; use invokeAll()",
      ));
    }
    let mut results = self.invoke_managed(env, obj, args)?;
    Ok(
      results
        .pop()
        .unwrap_or_else(|| DynWinRTValue::classic(dynwinrt::WinRTValue::I32(0))),
    )
  }

  #[napi]
  pub fn get_string(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<String> {
    obj.ensure_com_apartment()?;
    obj.ensure_tracked_com_idle_in(env)?;
    let receiver_guard = ComInputGuard::pin(Some(env), &[obj])?;
    let view = obj
      .winrt_as_object()
      .ok_or_else(|| napi::Error::from_reason("getString() requires a COM object"))?;
    receiver_guard.check(Some(env))?;
    unsafe { self.0.call_getter_hstring(view.as_raw()) }
      .map(|value| value.to_string())
      .map_err(|error| com_error_in(env, error))
  }

  #[napi(js_name = "invoke")]
  pub fn invoke_js(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    #[napi(ts_arg_type = "Array<DynWinRTValue>")] args: Array<'_>,
  ) -> napi::Result<DynWinRTValue> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let args = crate::winrt_array::read_values(args)?;
    self.invoke_impl(Some(env), obj, args)
  }

  #[napi]
  pub fn invoke_all(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    #[napi(ts_arg_type = "Array<DynWinRTValue>")] args: Array<'_>,
  ) -> napi::Result<Vec<DynWinRTValue>> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let args = crate::winrt_array::read_values(args)?;
    self.invoke_managed(Some(env), obj, args)
  }

  #[napi]
  pub fn invoke_dispatch<'env>(
    &self,
    env: &'env Env,
    obj: &DynWinRTValue,
    #[napi(ts_arg_type = "Array<DynWinRTValue>")] args: Array<'_>,
  ) -> napi::Result<ClassInstance<'env, DynComDispatchInvokeResult>> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let args = crate::winrt_array::read_values(args)?;
    obj.ensure_com_apartment()?;
    obj.ensure_tracked_com_idle_in(*env)?;
    let retention = method_retention(obj, &args)?;
    let receiver_guard = ComInputGuard::pin(Some(*env), &[obj])?;
    let view = obj
      .winrt_as_object()
      .ok_or_else(|| napi::Error::from_reason("invokeDispatch() requires a COM object"))?;
    receiver_guard.check(Some(*env))?;
    let dispatch_result = with_com_invocation_args_guarded(Some(*env), &args, |args, check| {
      let result = unsafe {
        self.0.invoke_dispatch_guarded(view.as_raw(), args, || {
          receiver_guard.check_native()?;
          check()
        })
      }
      .map_err(|error| com_error_in(*env, error))?;
      let (hresult, result, excep_info, arg_err, finalization_error) = result.into_parts();
      Ok(DynComDispatchInvokeResult {
        hresult: hresult.0,
        state: Storage::new(RefCell::new(DispatchInvokeResultState {
          owner_thread: std::thread::current().id(),
          released: false,
          result: result.map(|value| {
            method_output(
              dynwinrt::com::Value::Variant(value),
              dynwinrt::com::PointerOutputKind::None,
              &retention,
            )
          }),
          excep_info: excep_info.map(|value| {
            DynWinRTValue::from_com_value(
              dynwinrt::com::Value::ExcepInfo(value),
              dynwinrt::com::PointerOutputKind::None,
            )
          }),
        })),
        arg_err,
        finalization_error: finalization_error.map(|error| error.message()),
      })
    })?;
    let instance = dispatch_result.into_instance(env)?;
    if let Err(error) = crate::attach_symbol_dispose(*env, instance.as_object(env).raw()) {
      let _ = instance.dispose();
      return Err(error);
    }
    Ok(instance)
  }
}

#[napi]
impl DynComRaw {
  #[napi(js_name = "__validateGuid")]
  pub fn validate_guid(value: &WinGUID) -> WinGUID {
    *value
  }

  #[napi(js_name = "__createDispatchState")]
  pub fn create_dispatch_state() -> DynComRawDispatchState {
    DynComRawDispatchState {
      entered: std::cell::Cell::new(false),
    }
  }

  #[napi(js_name = "__dispatchEntered")]
  pub fn dispatch_entered(dispatch: &DynComRawDispatchState) -> bool {
    dispatch.entered.get()
  }

  #[napi(js_name = "__invokeAllTracked")]
  pub fn invoke_all_tracked_js(
    env: Env,
    method: &DynComMethodHandle,
    obj: &DynWinRTValue,
    #[napi(ts_arg_type = "Array<DynWinRTValue>")] args: Array<'_>,
    dispatch: &DynComRawDispatchState,
  ) -> napi::Result<Vec<DynWinRTValue>> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let args = crate::winrt_array::read_values(args)?;
    Self::invoke_all_tracked_impl(Some(env), method, obj, args, dispatch)
  }
}

impl DynComRaw {
  fn invoke_all_tracked_impl(
    env: Option<Env>,
    method: &DynComMethodHandle,
    obj: &DynWinRTValue,
    args: Vec<&DynWinRTValue>,
    dispatch: &DynComRawDispatchState,
  ) -> napi::Result<Vec<DynWinRTValue>> {
    dispatch.entered.set(false);
    obj.ensure_com_apartment()?;
    let retention = method_retention(obj, &args)?;
    match env {
      Some(env) => obj.ensure_tracked_com_idle_in(env)?,
      None => obj.ensure_tracked_com_idle_opt_for_test()?,
    }
    let receiver_guard = ComInputGuard::pin(env, &[obj])?;
    let view = obj
      .winrt_as_object()
      .ok_or_else(|| napi::Error::from_reason("invokeAllTracked() requires a COM object"))?;
    receiver_guard.check(env)?;
    with_com_invocation_args_guarded(env, &args, |args, check| {
      unsafe {
        method
          .0
          .invoke_values_with_output_kinds_guarded(view.as_raw(), args, || {
            receiver_guard.check_native()?;
            check()?;
            dispatch.entered.set(true);
            Ok(())
          })
      }
      .map_err(|error| com_error_opt(env, error))
      .map(|results| {
        results
          .into_iter()
          .map(|(value, kind)| method_output(value, kind, &retention))
          .collect()
      })
    })
  }

  #[cfg(test)]
  fn invoke_all_tracked(
    method: &DynComMethodHandle,
    obj: &DynWinRTValue,
    args: Vec<&DynWinRTValue>,
    dispatch: &DynComRawDispatchState,
  ) -> napi::Result<Vec<DynWinRTValue>> {
    Self::invoke_all_tracked_impl(None, method, obj, args, dispatch)
  }
}

#[cfg(test)]
impl DynComMethodHandle {
  fn invoke(&self, obj: &DynWinRTValue, args: Vec<&DynWinRTValue>) -> napi::Result<DynWinRTValue> {
    self.invoke_impl(None, obj, args)
  }
}

native_class! {
  pub struct DynCom;
}

native_class! {
  /// Explicit opt-in surface for manually declared native COM ABI contracts.
  ///
  /// Supplying an invalid pointer, IID, vtable slot, direction, count relation,
  /// or ownership contract can crash the process or corrupt memory.
  pub struct DynComUnsafe;
}

#[napi]
impl DynComUnsafe {
  #[napi(js_name = "registerIUnknownInterface")]
  pub fn register_iunknown_interface(name: String, iid: &WinGUID) -> DynComUnsafeInterface {
    DynComUnsafeInterface(dynwinrt::com::register_interface(
      &TABLE,
      &name,
      iid.0,
      dynwinrt::com::InterfaceBase::IUnknown,
    ))
  }

  #[napi(js_name = "registerIInspectableInterface")]
  pub fn register_iinspectable_interface(name: String, iid: &WinGUID) -> DynComUnsafeInterface {
    DynComUnsafeInterface(dynwinrt::com::register_interface(
      &TABLE,
      &name,
      iid.0,
      dynwinrt::com::InterfaceBase::IInspectable,
    ))
  }

  #[napi]
  pub fn interface_type(iid: &WinGUID) -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.interface(iid.0)))
  }

  #[napi]
  pub fn unclassified_pointer_type() -> DynComType {
    DynComType(dynwinrt::com::Type::pointer())
  }

  #[napi]
  pub fn borrowed_handle_output_type() -> DynComType {
    DynComType(dynwinrt::com::Type::borrowed_handle_output())
  }

  #[napi]
  pub fn owned_com_output_type() -> DynComType {
    DynComType(dynwinrt::com::Type::owned_com_pointer())
  }

  #[napi]
  pub fn co_task_mem_output_type() -> DynComType {
    DynComType(dynwinrt::com::Type::co_task_mem_pointer())
  }

  #[napi]
  pub fn bstr_output_type() -> DynComType {
    DynComType(dynwinrt::com::Type::bstr_pointer())
  }

  #[napi]
  pub fn pointer(
    #[napi(ts_arg_type = "bigint | number | Buffer | Uint8Array | null | undefined")]
    value: Unknown,
  ) -> napi::Result<DynWinRTValue> {
    self::pointer(value)
  }

  #[napi]
  pub fn exact_null_pointer(
    #[napi(ts_arg_type = "null | undefined")] value: Unknown,
  ) -> napi::Result<DynWinRTValue> {
    self::exact_null_pointer(value)
  }

  #[napi]
  pub fn wide_string_pointer(
    #[napi(ts_arg_type = "string | bigint | number | Buffer | Uint8Array | null | undefined")]
    value: Unknown,
  ) -> napi::Result<DynWinRTValue> {
    self::wide_string_pointer(value)
  }

  #[napi]
  pub fn ansi_string_pointer(
    #[napi(ts_arg_type = "string | bigint | number | Buffer | Uint8Array | null | undefined")]
    value: Unknown,
  ) -> napi::Result<DynWinRTValue> {
    self::ansi_string_pointer(value)
  }

  #[napi]
  pub fn iid_pointer(value: &WinGUID) -> DynWinRTValue {
    self::iid_pointer(value)
  }

  #[napi]
  pub fn handle_value(
    #[napi(ts_arg_type = "bigint | number | Buffer | Uint8Array")] value: Unknown,
  ) -> napi::Result<BigInt> {
    self::handle_value(value)
  }

  #[napi]
  pub fn co_create_instance(
    env: Env,
    clsid: String,
    iid: &WinGUID,
    clsctx: Option<f64>,
  ) -> napi::Result<DynWinRTValue> {
    co_create_instance_impl(Some(env), clsid, iid, clsctx)
  }

  #[napi]
  pub fn co_get_class_object(
    env: Env,
    clsid: String,
    iid: &WinGUID,
    clsctx: Option<f64>,
  ) -> napi::Result<DynWinRTValue> {
    co_get_class_object_impl(Some(env), clsid, iid, clsctx)
  }

  #[napi]
  pub fn co_get_malloc(env: Env) -> napi::Result<DynWinRTValue> {
    co_get_malloc_impl(Some(env))
  }

  #[napi]
  pub fn create_error_info(env: Env) -> napi::Result<DynWinRTValue> {
    create_error_info_impl(Some(env))
  }

  #[napi]
  pub fn set_error_info(
    env: Env,
    #[napi(ts_arg_type = "DynWinRtValue | null | undefined")] value: Option<&DynWinRTValue>,
  ) -> napi::Result<()> {
    set_error_info_impl(Some(env), value)
  }

  #[napi]
  pub fn get_error_info(env: Env) -> napi::Result<Option<DynWinRTValue>> {
    get_error_info_impl(Some(env))
  }

  /// Takes ownership of one caller-supplied +1 COM reference.
  #[napi]
  pub fn adopt_owned_com_pointer(
    env: Env,
    #[napi(ts_arg_type = "bigint | number | null | undefined")] value: Unknown,
    iid: &WinGUID,
  ) -> napi::Result<DynWinRTValue> {
    unsafe_adopt_owned_com_pointer(env, value, iid)
  }

  /// Queries a caller-owned borrowed pointer and returns a new managed +1 reference.
  #[napi]
  pub fn borrow_com_pointer(
    env: Env,
    #[napi(ts_arg_type = "bigint | number | null | undefined")] value: Unknown,
    iid: &WinGUID,
  ) -> napi::Result<DynWinRTValue> {
    unsafe_borrow_com_pointer(env, value, iid)
  }
}

struct NativePodBuffer {
  owner_thread: ThreadId,
  root_name: String,
  bytes: Mutex<Option<Vec<u8>>>,
  lease: AtomicIsize,
}

impl NativePodBuffer {
  fn new(root_name: String, bytes: Vec<u8>) -> Arc<Self> {
    Arc::new(Self {
      owner_thread: std::thread::current().id(),
      root_name,
      bytes: Mutex::new(Some(bytes)),
      lease: AtomicIsize::new(0),
    })
  }

  fn ensure_owner_thread(&self, op: &str) -> napi::Result<()> {
    if std::thread::current().id() != self.owner_thread {
      return Err(napi::Error::from_reason(format!(
        "{op} on native POD `{}` must run on its owning thread",
        self.root_name
      )));
    }
    Ok(())
  }

  fn ensure_readable(&self, op: &str) -> napi::Result<()> {
    if self.lease.load(Ordering::Acquire) < 0 {
      return Err(napi::Error::from_reason(format!(
        "Cannot {op} native POD `{}` while it is exclusively leased by an in-flight COM invocation",
        self.root_name
      )));
    }
    Ok(())
  }

  fn ensure_writable(&self, op: &str) -> napi::Result<()> {
    if self.lease.load(Ordering::Acquire) != 0 {
      return Err(napi::Error::from_reason(format!(
        "Cannot {op} native POD `{}` while a COM invocation is in flight",
        self.root_name
      )));
    }
    Ok(())
  }

  fn is_released(&self) -> bool {
    self
      .bytes
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner())
      .is_none()
  }

  fn snapshot_slice(&self, base_offset: usize, len: usize, name: &str) -> napi::Result<Vec<u8>> {
    self.ensure_owner_thread("read")?;
    let guard = self
      .bytes
      .lock()
      .map_err(|_| napi::Error::from_reason("Native POD buffer state is poisoned"))?;
    let storage = guard
      .as_ref()
      .ok_or_else(|| napi::Error::from_reason(format!("Native POD `{name}` has been released")))?;
    self.ensure_readable("read")?;
    let end = base_offset
      .checked_add(len)
      .ok_or_else(|| napi::Error::from_reason("Native POD slice offset overflow"))?;
    if end > storage.len() {
      return Err(napi::Error::from_reason(format!(
        "Native POD `{name}` slice [{base_offset}..{end}) exceeds backing buffer size {}",
        storage.len()
      )));
    }
    Ok(storage[base_offset..end].to_vec())
  }

  fn release_owned(&self, name: &str) -> napi::Result<()> {
    self.ensure_owner_thread("release()")?;
    let mut guard = self
      .bytes
      .lock()
      .map_err(|_| napi::Error::from_reason("Native POD buffer state is poisoned"))?;
    if guard.is_none() {
      return Ok(());
    }
    self.ensure_writable("release")?;
    let _ = guard.take();
    let _ = name;
    Ok(())
  }
}

fn pod_to_unknown<'env, T: ToNapiValue>(env: Env, value: T) -> napi::Result<Unknown<'env>> {
  let raw = unsafe { T::to_napi_value(env.raw(), value) }?;
  unsafe { Unknown::from_napi_value(env.raw(), raw) }
}

fn pod_create_array<'env>(env: Env, items: Vec<Unknown<'env>>) -> napi::Result<Unknown<'env>> {
  let raw_env = env.raw();
  let mut result = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_create_array_with_length(raw_env, items.len(), &mut result) },
    "Failed to create JavaScript array"
  )?;
  for (index, item) in items.into_iter().enumerate() {
    napi::check_status!(
      unsafe { sys::napi_set_element(raw_env, result, index as u32, item.raw()) },
      "Failed to populate JavaScript array"
    )?;
  }
  unsafe { Unknown::from_napi_value(raw_env, result) }
}

fn pod_resolve_struct_field<'a>(
  layout: &'a dynwinrt::com::NativeStructLayout,
  field: Unknown<'_>,
) -> napi::Result<&'a dynwinrt::com::NativeStructField> {
  let raw_env = field.value().env;
  let raw_val = field.value().value;
  let mut value_type = sys::ValueType::napi_undefined;
  napi::check_status!(
    unsafe { sys::napi_typeof(raw_env, raw_val, &mut value_type) },
    "Failed to inspect native struct field key"
  )?;
  if value_type == sys::ValueType::napi_number {
    let mut num = 0.0;
    napi::check_status!(
      unsafe { sys::napi_get_value_double(raw_env, raw_val, &mut num) },
      "Failed to read native struct field index"
    )?;
    let idx = crate::js_numbers::unsigned_size_number(
      num,
      "Native struct field index must be a non-negative integer",
    )?;
    return layout.fields().get(idx).ok_or_else(|| {
      napi::Error::from_reason(format!(
        "Native struct `{}` field index {idx} out of range (0..{})",
        layout.name(),
        layout.fields().len()
      ))
    });
  }
  if value_type == sys::ValueType::napi_string {
    let name = unsafe { String::from_napi_value(raw_env, raw_val) }?;
    return layout
      .fields()
      .iter()
      .find(|f| f.name() == name)
      .ok_or_else(|| {
        napi::Error::from_reason(format!(
          "Native struct `{}` has no field `{name}`",
          layout.name()
        ))
      });
  }
  Err(napi::Error::from_reason(
    "Native struct field key must be a non-negative integer index or field name string",
  ))
}

fn pod_read_scalar<'env>(
  env: Env,
  scalar: dynwinrt::com::NativeStructScalar,
  slice: &[u8],
) -> napi::Result<Unknown<'env>> {
  use dynwinrt::com::NativeStructScalar;
  match scalar {
    NativeStructScalar::I8 => {
      pod_to_unknown(env, f64::from(i8::from_ne_bytes(slice.try_into().unwrap())))
    }
    NativeStructScalar::U8 => {
      pod_to_unknown(env, f64::from(u8::from_ne_bytes(slice.try_into().unwrap())))
    }
    NativeStructScalar::I16 => pod_to_unknown(
      env,
      f64::from(i16::from_ne_bytes(slice.try_into().unwrap())),
    ),
    NativeStructScalar::U16 => pod_to_unknown(
      env,
      f64::from(u16::from_ne_bytes(slice.try_into().unwrap())),
    ),
    NativeStructScalar::I32 => pod_to_unknown(
      env,
      f64::from(i32::from_ne_bytes(slice.try_into().unwrap())),
    ),
    NativeStructScalar::U32 => pod_to_unknown(
      env,
      f64::from(u32::from_ne_bytes(slice.try_into().unwrap())),
    ),
    NativeStructScalar::I64 => pod_to_unknown(
      env,
      BigInt::from(i64::from_ne_bytes(slice.try_into().unwrap())),
    ),
    NativeStructScalar::U64 => pod_to_unknown(
      env,
      BigInt::from(u64::from_ne_bytes(slice.try_into().unwrap())),
    ),
    NativeStructScalar::F32 => pod_to_unknown(
      env,
      f64::from(f32::from_ne_bytes(slice.try_into().unwrap())),
    ),
    NativeStructScalar::F64 => pod_to_unknown(env, f64::from_ne_bytes(slice.try_into().unwrap())),
    NativeStructScalar::ISize => pod_to_unknown(
      env,
      BigInt::from(isize::from_ne_bytes(slice.try_into().unwrap()) as i64),
    ),
    NativeStructScalar::USize => pod_to_unknown(
      env,
      BigInt::from(usize::from_ne_bytes(slice.try_into().unwrap()) as u64),
    ),
  }
}

fn pod_extract_number(
  raw_env: sys::napi_env,
  raw_val: sys::napi_value,
  name: &str,
) -> napi::Result<f64> {
  let mut value_type = sys::ValueType::napi_undefined;
  napi::check_status!(
    unsafe { sys::napi_typeof(raw_env, raw_val, &mut value_type) },
    "Failed to inspect native field value type"
  )?;
  if value_type != sys::ValueType::napi_number {
    return Err(napi::Error::from_reason(format!(
      "Native field `{name}` expects a number"
    )));
  }
  let mut num = 0.0;
  napi::check_status!(
    unsafe { sys::napi_get_value_double(raw_env, raw_val, &mut num) },
    "Failed to read native numeric field value"
  )?;
  Ok(num)
}

fn pod_extract_bigint_or_number(
  raw_env: sys::napi_env,
  raw_val: sys::napi_value,
  name: &str,
) -> napi::Result<napi::bindgen_prelude::Either<BigInt, f64>> {
  let mut value_type = sys::ValueType::napi_undefined;
  napi::check_status!(
    unsafe { sys::napi_typeof(raw_env, raw_val, &mut value_type) },
    "Failed to inspect native field value type"
  )?;
  match value_type {
    sys::ValueType::napi_bigint => {
      let bi = unsafe { BigInt::from_napi_value(raw_env, raw_val) }?;
      Ok(napi::bindgen_prelude::Either::A(bi))
    }
    sys::ValueType::napi_number => {
      let mut num = 0.0;
      napi::check_status!(
        unsafe { sys::napi_get_value_double(raw_env, raw_val, &mut num) },
        "Failed to read native numeric field value"
      )?;
      Ok(napi::bindgen_prelude::Either::B(num))
    }
    _ => Err(napi::Error::from_reason(format!(
      "Native field `{name}` expects a bigint or safe integer number"
    ))),
  }
}

fn pod_stage_scalar(
  scalar: dynwinrt::com::NativeStructScalar,
  raw_env: sys::napi_env,
  raw_val: sys::napi_value,
  name: &str,
  dst: &mut [u8],
) -> napi::Result<()> {
  use dynwinrt::com::NativeStructScalar;
  match scalar {
    NativeStructScalar::I8 => {
      let v = crate::js_numbers::js_i8(pod_extract_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&v.to_ne_bytes());
    }
    NativeStructScalar::U8 => {
      let v = crate::js_numbers::js_u8(pod_extract_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&v.to_ne_bytes());
    }
    NativeStructScalar::I16 => {
      let v = crate::js_numbers::js_i16(pod_extract_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&v.to_ne_bytes());
    }
    NativeStructScalar::U16 => {
      let v = crate::js_numbers::js_u16(pod_extract_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&v.to_ne_bytes());
    }
    NativeStructScalar::I32 => {
      let v = crate::js_numbers::js_i32(pod_extract_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&v.to_ne_bytes());
    }
    NativeStructScalar::U32 => {
      let v = crate::js_numbers::js_u32(pod_extract_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&v.to_ne_bytes());
    }
    NativeStructScalar::I64 => {
      let v =
        crate::js_numbers::js_i64(pod_extract_bigint_or_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&v.to_ne_bytes());
    }
    NativeStructScalar::U64 => {
      let v =
        crate::js_numbers::js_u64(pod_extract_bigint_or_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&v.to_ne_bytes());
    }
    NativeStructScalar::F32 => {
      let v = crate::js_numbers::js_f32(pod_extract_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&v.to_ne_bytes());
    }
    NativeStructScalar::F64 => {
      let v = pod_extract_number(raw_env, raw_val, name)?;
      dst.copy_from_slice(&v.to_ne_bytes());
    }
    NativeStructScalar::ISize => {
      let v =
        crate::js_numbers::js_i64(pod_extract_bigint_or_number(raw_env, raw_val, name)?, name)?;
      let narrowed = isize::try_from(v).map_err(|_| {
        napi::Error::from_reason(format!(
          "Native field `{name}` value must fit in a pointer-sized signed integer"
        ))
      })?;
      dst.copy_from_slice(&narrowed.to_ne_bytes());
    }
    NativeStructScalar::USize => {
      let v =
        crate::js_numbers::js_u64(pod_extract_bigint_or_number(raw_env, raw_val, name)?, name)?;
      let narrowed = usize::try_from(v).map_err(|_| {
        napi::Error::from_reason(format!(
          "Native field `{name}` value must fit in a pointer-sized unsigned integer"
        ))
      })?;
      dst.copy_from_slice(&narrowed.to_ne_bytes());
    }
  }
  Ok(())
}

fn pod_stage_single_field(
  typ: &dynwinrt::com::NativeStructFieldType,
  raw_env: sys::napi_env,
  raw_val: sys::napi_value,
  name: &str,
  dst: &mut [u8],
) -> napi::Result<()> {
  use dynwinrt::com::NativeStructFieldType;
  match typ {
    NativeStructFieldType::Scalar(s) => pod_stage_scalar(*s, raw_env, raw_val, name, dst),
    NativeStructFieldType::Guid => {
      let mut value_type = sys::ValueType::napi_undefined;
      napi::check_status!(
        unsafe { sys::napi_typeof(raw_env, raw_val, &mut value_type) },
        "Failed to inspect GUID field value"
      )?;
      let guid = if value_type == sys::ValueType::napi_string {
        let s = unsafe { String::from_napi_value(raw_env, raw_val) }?;
        WinGUID::parse(s)?.0
      } else {
        unsafe { crate::native_class_ref::with_ref::<WinGUID, _>(raw_env, raw_val, |g| Ok(g.0)) }
          .map_err(|_| {
            napi::Error::from_reason(format!(
              "Native field `{name}` expects a GUID string or WinGuid"
            ))
          })?
      };
      unsafe {
        ptr::write_unaligned(dst.as_mut_ptr().cast::<windows::core::GUID>(), guid);
      }
      Ok(())
    }
    NativeStructFieldType::Pointer => {
      // Explicitly reject Buffer/Uint8Array here — only confirmed HWND fields
      // convert Electron Buffers via DynCom.handleValue() in the generated wrapper.
      let v =
        crate::js_numbers::js_u64(pod_extract_bigint_or_number(raw_env, raw_val, name)?, name)?;
      let narrowed = usize::try_from(v).map_err(|_| {
        napi::Error::from_reason(format!(
          "Native pointer/handle field `{name}` value must fit in an unsigned pointer"
        ))
      })?;
      dst.copy_from_slice(&narrowed.to_ne_bytes());
      Ok(())
    }
    NativeStructFieldType::Struct(nested_layout) => {
      let src = unsafe {
        crate::native_class_ref::with_ref::<DynComNativeStruct, _>(raw_env, raw_val, |nested| {
          if &nested.layout != nested_layout {
            return Err(napi::Error::from_reason(format!(
              "Nested native struct mismatch for `{name}`: expected `{}`, received `{}`",
              nested_layout.name(),
              nested.layout.name()
            )));
          }
          // The enclosing host field check projects its own validation message.
          nested.snapshot_bytes_validated(None)
        })
      }
      .map_err(|err| {
        if err.reason.contains("Nested native struct mismatch")
          || err.reason.contains("released")
          || err.reason.contains("thread")
          || err.reason.contains("leased")
        {
          err
        } else {
          napi::Error::from_reason(format!(
            "Native field `{name}` requires a DynComNativeStruct for `{}`",
            nested_layout.name()
          ))
        }
      })?;
      dst.copy_from_slice(&src);
      Ok(())
    }
    NativeStructFieldType::Union(nested_union) => {
      let src = unsafe {
        crate::native_class_ref::with_ref::<DynComNativeUnion, _>(raw_env, raw_val, |nested| {
          if &nested.layout != nested_union {
            return Err(napi::Error::from_reason(format!(
              "Nested native union mismatch for `{name}`: expected `{}`, received `{}`",
              nested_union.name(),
              nested.layout.name()
            )));
          }
          nested.snapshot_bytes()
        })
      }
      .map_err(|err| {
        if err.reason.contains("Nested native union mismatch")
          || err.reason.contains("released")
          || err.reason.contains("thread")
          || err.reason.contains("leased")
        {
          err
        } else {
          napi::Error::from_reason(format!(
            "Native field `{name}` requires a DynComNativeUnion for `{}`",
            nested_union.name()
          ))
        }
      })?;
      dst.copy_from_slice(&src);
      Ok(())
    }
  }
}

fn pod_stage_field_value(
  field: &dynwinrt::com::NativeStructField,
  raw_env: sys::napi_env,
  raw_val: sys::napi_value,
) -> napi::Result<Vec<u8>> {
  let (elem_size, _) = field.field_type().size_alignment();
  let count = field.count() as usize;
  let total_bytes = elem_size
    .checked_mul(count)
    .ok_or_else(|| napi::Error::from_reason("Native struct field size overflow"))?;
  let mut staged = vec![0u8; total_bytes];
  if count == 1 {
    pod_stage_single_field(
      field.field_type(),
      raw_env,
      raw_val,
      field.name(),
      &mut staged,
    )?;
    return Ok(staged);
  }
  // Convenience: accept Buffer/Uint8Array directly for u8 fixed arrays.
  if matches!(
    field.field_type(),
    dynwinrt::com::NativeStructFieldType::Scalar(dynwinrt::com::NativeStructScalar::U8)
  ) {
    if let Some(array) = uint8_array_info(raw_env, raw_val)? {
      if array.length != count {
        return Err(napi::Error::from_reason(format!(
          "Native field `{}` expects {count} byte(s), received {}",
          field.name(),
          array.length
        )));
      }
      if count > 0 {
        staged.copy_from_slice(unsafe { array.bytes() });
      }
      return Ok(staged);
    }
  }
  let mut is_array = false;
  napi::check_status!(
    unsafe { sys::napi_is_array(raw_env, raw_val, &mut is_array) },
    "Failed to inspect native array field value"
  )?;
  if !is_array {
    return Err(napi::Error::from_reason(format!(
      "Native field `{}` expects an Array of {count} elements",
      field.name()
    )));
  }
  let mut len = 0u32;
  napi::check_status!(
    unsafe { sys::napi_get_array_length(raw_env, raw_val, &mut len) },
    "Failed to inspect native array field length"
  )?;
  if len as usize != count {
    return Err(napi::Error::from_reason(format!(
      "Native field `{}` expects {count} elements, received {len}",
      field.name()
    )));
  }
  for index in 0..count {
    let mut element = ptr::null_mut();
    napi::check_status!(
      unsafe { sys::napi_get_element(raw_env, raw_val, index as u32, &mut element) },
      "Failed to read native array field element"
    )?;
    pod_stage_single_field(
      field.field_type(),
      raw_env,
      element,
      field.name(),
      &mut staged[index * elem_size..(index + 1) * elem_size],
    )?;
  }
  Ok(staged)
}

fn pod_read_single_field<'env>(
  env: Env,
  buffer: Option<&Arc<NativePodBuffer>>,
  abs_offset: usize,
  typ: &dynwinrt::com::NativeStructFieldType,
  slice: &[u8],
) -> napi::Result<Unknown<'env>> {
  use dynwinrt::com::NativeStructFieldType;
  match typ {
    NativeStructFieldType::Scalar(s) => pod_read_scalar(env, *s, slice),
    NativeStructFieldType::Guid => {
      let guid = unsafe { ptr::read_unaligned(slice.as_ptr().cast::<windows::core::GUID>()) };
      pod_to_unknown(env, format!("{guid:?}"))
    }
    NativeStructFieldType::Pointer => {
      let addr = usize::from_ne_bytes(slice.try_into().unwrap());
      pod_to_unknown(env, BigInt::from(addr as u64))
    }
    NativeStructFieldType::Struct(nested_layout) => {
      let nested = match buffer {
        Some(parent_buffer) => DynComNativeStruct::subview(
          Arc::clone(parent_buffer),
          Arc::clone(nested_layout),
          abs_offset,
        ),
        None => {
          DynComNativeStruct::from_owned(Arc::clone(nested_layout), String::new(), slice.to_vec())
        }
      };
      pod_to_unknown(env, nested)
    }
    NativeStructFieldType::Union(nested_union) => {
      let value = dynwinrt::com::NativeUnionValue::from_returned_bytes(
        Arc::clone(nested_union),
        slice.to_vec(),
      )
      .map_err(|error| com_error_in(env, error))?;
      pod_to_unknown(
        env,
        DynComNativeUnion::from_owned(Arc::clone(nested_union), String::new(), value),
      )
    }
  }
}

fn pod_read_field_value<'env>(
  env: Env,
  buffer: Option<&Arc<NativePodBuffer>>,
  base_offset: usize,
  field: &dynwinrt::com::NativeStructField,
  struct_snapshot: &[u8],
) -> napi::Result<Unknown<'env>> {
  let (elem_size, _) = field.field_type().size_alignment();
  if field.count() == 1 {
    let start = field.offset();
    return pod_read_single_field(
      env,
      buffer,
      base_offset + start,
      field.field_type(),
      &struct_snapshot[start..start + elem_size],
    );
  }
  let count = field.count() as usize;
  let mut items = Vec::with_capacity(count);
  for index in 0..count {
    let start = field.offset() + index * elem_size;
    items.push(pod_read_single_field(
      env,
      buffer,
      base_offset + start,
      field.field_type(),
      &struct_snapshot[start..start + elem_size],
    )?);
  }
  pod_create_array(env, items)
}

fn union_field_type_as_struct_type(
  typ: &dynwinrt::com::NativeUnionFieldType,
) -> dynwinrt::com::NativeStructFieldType {
  use dynwinrt::com::{NativeStructFieldType, NativeUnionFieldType};
  match typ {
    NativeUnionFieldType::Scalar(s) => NativeStructFieldType::Scalar(*s),
    NativeUnionFieldType::Guid => NativeStructFieldType::Guid,
    NativeUnionFieldType::Pointer => NativeStructFieldType::Pointer,
    NativeUnionFieldType::Struct(l) => NativeStructFieldType::Struct(Arc::clone(l)),
    NativeUnionFieldType::Union(l) => NativeStructFieldType::Union(Arc::clone(l)),
  }
}

native_class! {
  pub struct DynComNativeStruct {
    buffer: Arc<NativePodBuffer>,
    layout: Arc<dynwinrt::com::NativeStructLayout>,
    descriptor: String,
    base_offset: usize,
    owns_buffer: bool,
    view_released: AtomicBool,
  }
}

impl DynComNativeStruct {
  fn from_owned(
    layout: Arc<dynwinrt::com::NativeStructLayout>,
    descriptor: String,
    bytes: Vec<u8>,
  ) -> Self {
    let buffer = NativePodBuffer::new(layout.name().to_owned(), bytes);
    Self {
      buffer,
      layout,
      descriptor,
      base_offset: 0,
      owns_buffer: true,
      view_released: AtomicBool::new(false),
    }
  }

  fn subview(
    buffer: Arc<NativePodBuffer>,
    layout: Arc<dynwinrt::com::NativeStructLayout>,
    base_offset: usize,
  ) -> Self {
    Self {
      buffer,
      layout,
      descriptor: String::new(),
      base_offset,
      owns_buffer: false,
      view_released: AtomicBool::new(false),
    }
  }

  fn ensure_alive(&self) -> napi::Result<()> {
    if self.view_released.load(Ordering::Acquire) || self.buffer.is_released() {
      return Err(napi::Error::from_reason(format!(
        "Native struct `{}` has been released",
        self.layout.name()
      )));
    }
    Ok(())
  }

  fn snapshot_bytes(&self) -> napi::Result<Vec<u8>> {
    self.ensure_alive()?;
    self
      .buffer
      .snapshot_slice(self.base_offset, self.layout.size(), self.layout.name())
  }

  fn snapshot_bytes_validated(&self, env: Option<Env>) -> napi::Result<Vec<u8>> {
    let bytes = self.snapshot_bytes()?;
    if !self.layout.size_field_offsets().is_empty() {
      dynwinrt::com::NativeStructValue::new(Arc::clone(&self.layout), bytes.clone())
        .map_err(|error| com_error_opt(env, error))?;
    }
    Ok(bytes)
  }

  fn validate_size_fields_for_write(
    &self,
    field_offset: usize,
    staged: &[u8],
    current_struct_slice: &[u8],
  ) -> napi::Result<()> {
    if self.layout.size_field_offsets().is_empty() {
      return Ok(());
    }
    let expected = self.layout.size() as u32;
    let write_end = field_offset + staged.len();
    for &size_offset in self.layout.size_field_offsets() {
      let size_end = size_offset + 4;
      if write_end <= size_offset || field_offset >= size_end {
        continue;
      }
      let mut bytes = [0u8; 4];
      bytes.copy_from_slice(&current_struct_slice[size_offset..size_end]);
      let overlap_start = field_offset.max(size_offset);
      let overlap_end = write_end.min(size_end);
      bytes[overlap_start - size_offset..overlap_end - size_offset]
        .copy_from_slice(&staged[overlap_start - field_offset..overlap_end - field_offset]);
      let actual = u32::from_ne_bytes(bytes);
      if actual != expected {
        return Err(napi::Error::from_reason(format!(
          "Cannot modify read-only sizeOfLayout field in `{}` to {actual} (must remain {expected})",
          self.layout.name()
        )));
      }
    }
    Ok(())
  }
}

native_class! {
  pub struct DynComNativeStructArray {
    buffer: Arc<NativePodBuffer>,
    layout: Arc<dynwinrt::com::NativeStructLayout>,
    descriptor: String,
    count: usize,
  }
}

impl DynComNativeStructArray {
  fn from_owned(
    layout: Arc<dynwinrt::com::NativeStructLayout>,
    descriptor: String,
    bytes: Vec<u8>,
  ) -> napi::Result<Self> {
    let elem_size = layout.size();
    if elem_size == 0 || !bytes.len().is_multiple_of(elem_size) {
      return Err(napi::Error::from_reason(format!(
        "Native struct array byte length {} is not a multiple of `{}` element size {elem_size}",
        bytes.len(),
        layout.name()
      )));
    }
    let count = bytes.len() / elem_size;
    let buffer = NativePodBuffer::new(layout.name().to_owned(), bytes);
    Ok(Self {
      buffer,
      layout,
      descriptor,
      count,
    })
  }

  fn snapshot_bytes(&self) -> napi::Result<Vec<u8>> {
    let total = self.count * self.layout.size();
    self.buffer.snapshot_slice(0, total, self.layout.name())
  }
}

#[napi]
impl DynComNativeStructArray {
  #[napi(getter)]
  pub fn name(&self) -> String {
    self.layout.name().to_owned()
  }

  #[napi(getter)]
  pub fn count(&self) -> u32 {
    self.count as u32
  }

  #[napi(getter)]
  pub fn length(&self) -> u32 {
    (self.count * self.layout.size()) as u32
  }

  #[napi(getter)]
  pub fn byte_size(&self) -> u32 {
    (self.count * self.layout.size()) as u32
  }

  #[napi(getter)]
  pub fn element_size(&self) -> u32 {
    self.layout.size() as u32
  }

  #[napi(getter)]
  pub fn alignment(&self) -> u32 {
    self.layout.alignment() as u32
  }

  #[napi(getter)]
  pub fn released(&self) -> bool {
    self.buffer.is_released()
  }

  #[napi(getter)]
  pub fn bytes(&self) -> napi::Result<Buffer> {
    Ok(Buffer::from(self.snapshot_bytes()?))
  }

  #[napi]
  pub fn at(&self, index: f64) -> napi::Result<DynComNativeStruct> {
    self.buffer.ensure_owner_thread("at()")?;
    let idx = crate::js_numbers::unsigned_size_number(
      index,
      "DynComNativeStructArray.at() index must be a non-negative integer",
    )?;
    if idx >= self.count {
      return Err(napi::Error::from_reason(format!(
        "DynComNativeStructArray `{}` index {idx} out of range (count {})",
        self.layout.name(),
        self.count
      )));
    }
    {
      let guard = self
        .buffer
        .bytes
        .lock()
        .map_err(|_| napi::Error::from_reason("Native POD array buffer state is poisoned"))?;
      if guard.is_none() {
        return Err(napi::Error::from_reason(format!(
          "Native struct array `{}` has been released",
          self.layout.name()
        )));
      }
      self.buffer.ensure_readable("index")?;
    }
    let elem_size = self.layout.size();
    let offset = idx
      .checked_mul(elem_size)
      .ok_or_else(|| napi::Error::from_reason("Native struct array byte offset overflow"))?;
    Ok(DynComNativeStruct::subview(
      Arc::clone(&self.buffer),
      Arc::clone(&self.layout),
      offset,
    ))
  }

  #[napi]
  pub fn set(&self, env: Env, index: f64, value: &DynComNativeStruct) -> napi::Result<()> {
    self.buffer.ensure_owner_thread("set()")?;
    let idx = crate::js_numbers::unsigned_size_number(
      index,
      "DynComNativeStructArray.set() index must be a non-negative integer",
    )?;
    if idx >= self.count {
      return Err(napi::Error::from_reason(format!(
        "DynComNativeStructArray `{}` index {idx} out of range (count {})",
        self.layout.name(),
        self.count
      )));
    }
    if value.layout != self.layout {
      return Err(napi::Error::from_reason(format!(
        "DynComNativeStructArray element layout mismatch: expected `{}`, received `{}`",
        self.layout.name(),
        value.layout.name()
      )));
    }
    // Snapshot source outside destination lock so self/overlapping writes never deadlock.
    let src = value.snapshot_bytes_validated(Some(env))?;
    let elem_size = self.layout.size();
    let start = idx
      .checked_mul(elem_size)
      .ok_or_else(|| napi::Error::from_reason("Native struct array byte offset overflow"))?;
    let mut guard = self
      .buffer
      .bytes
      .lock()
      .map_err(|_| napi::Error::from_reason("Native POD array buffer state is poisoned"))?;
    let storage = guard.as_mut().ok_or_else(|| {
      napi::Error::from_reason(format!(
        "Native struct array `{}` has been released",
        self.layout.name()
      ))
    })?;
    self.buffer.ensure_writable("mutate")?;
    storage[start..start + elem_size].copy_from_slice(&src);
    Ok(())
  }

  #[napi]
  pub fn clone(&self) -> napi::Result<DynComNativeStructArray> {
    let bytes = self.snapshot_bytes()?;
    Self::from_owned(Arc::clone(&self.layout), self.descriptor.clone(), bytes)
  }

  #[napi]
  pub fn release(&self) -> napi::Result<()> {
    self.buffer.release_owned(self.layout.name())
  }

  #[napi]
  pub fn dispose(&self) -> napi::Result<()> {
    self.release()
  }
}

struct NativeUnionState {
  active_field: Option<String>,
  bytes: Vec<u8>,
}

native_class! {
  pub struct DynComNativeUnion {
    owner_thread: ThreadId,
    layout: Arc<dynwinrt::com::NativeUnionLayout>,
    descriptor: String,
    state: Mutex<Option<NativeUnionState>>,
    lease: AtomicIsize,
  }
}

impl DynComNativeUnion {
  fn from_owned(
    layout: Arc<dynwinrt::com::NativeUnionLayout>,
    descriptor: String,
    value: dynwinrt::com::NativeUnionValue,
  ) -> Self {
    Self {
      owner_thread: std::thread::current().id(),
      layout,
      descriptor,
      state: Mutex::new(Some(NativeUnionState {
        active_field: value.active_field().map(str::to_owned),
        bytes: value.bytes().to_vec(),
      })),
      lease: AtomicIsize::new(0),
    }
  }

  fn ensure_owner_thread(&self, op: &str) -> napi::Result<()> {
    if std::thread::current().id() != self.owner_thread {
      return Err(napi::Error::from_reason(format!(
        "{op} on native union `{}` must run on its owning thread",
        self.layout.name()
      )));
    }
    Ok(())
  }

  fn ensure_readable(&self, op: &str) -> napi::Result<()> {
    if self.lease.load(Ordering::Acquire) < 0 {
      return Err(napi::Error::from_reason(format!(
        "Cannot {op} native union `{}` while it is exclusively leased by an in-flight COM invocation",
        self.layout.name()
      )));
    }
    Ok(())
  }

  fn ensure_writable(&self, op: &str) -> napi::Result<()> {
    if self.lease.load(Ordering::Acquire) != 0 {
      return Err(napi::Error::from_reason(format!(
        "Cannot {op} native union `{}` while a COM invocation is in flight",
        self.layout.name()
      )));
    }
    Ok(())
  }

  fn snapshot_bytes(&self) -> napi::Result<Vec<u8>> {
    self.ensure_owner_thread("read")?;
    let guard = self
      .state
      .lock()
      .map_err(|_| napi::Error::from_reason("Native union state is poisoned"))?;
    let state = guard.as_ref().ok_or_else(|| {
      napi::Error::from_reason(format!(
        "Native union `{}` has been released",
        self.layout.name()
      ))
    })?;
    self.ensure_readable("read")?;
    Ok(state.bytes.clone())
  }

  fn to_core_value(&self, env: Env) -> napi::Result<dynwinrt::com::NativeUnionValue> {
    self.ensure_owner_thread("invoke")?;
    let guard = self
      .state
      .lock()
      .map_err(|_| napi::Error::from_reason("Native union state is poisoned"))?;
    let state = guard.as_ref().ok_or_else(|| {
      napi::Error::from_reason(format!(
        "Native union `{}` has been released",
        self.layout.name()
      ))
    })?;
    self.ensure_readable("read")?;
    match &state.active_field {
      Some(field) => dynwinrt::com::NativeUnionValue::new(
        Arc::clone(&self.layout),
        field.clone(),
        state.bytes.clone(),
      ),
      None => dynwinrt::com::NativeUnionValue::from_returned_bytes(
        Arc::clone(&self.layout),
        state.bytes.clone(),
      ),
    }
    .map_err(|error| com_error_in(env, error))
  }
}

#[napi]
impl DynComNativeUnion {
  #[napi(getter)]
  pub fn name(&self) -> String {
    self.layout.name().to_owned()
  }

  #[napi(getter)]
  pub fn active_field(&self) -> napi::Result<String> {
    self.ensure_owner_thread("activeField")?;
    let guard = self
      .state
      .lock()
      .map_err(|_| napi::Error::from_reason("Native union state is poisoned"))?;
    let state = guard.as_ref().ok_or_else(|| {
      napi::Error::from_reason(format!(
        "Native union `{}` has been released",
        self.layout.name()
      ))
    })?;
    self.ensure_readable("inspect")?;
    Ok(state.active_field.clone().unwrap_or_default())
  }

  #[napi(getter)]
  pub fn length(&self) -> u32 {
    self.layout.size() as u32
  }

  #[napi(getter)]
  pub fn byte_size(&self) -> u32 {
    self.layout.size() as u32
  }

  #[napi(getter)]
  pub fn alignment(&self) -> u32 {
    self.layout.alignment() as u32
  }

  #[napi(getter)]
  pub fn field_names(&self) -> Vec<String> {
    self
      .layout
      .fields()
      .iter()
      .map(|f| f.name().to_owned())
      .collect()
  }

  #[napi(getter)]
  pub fn released(&self) -> bool {
    self
      .state
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner())
      .is_none()
  }

  #[napi(getter)]
  pub fn bytes(&self) -> napi::Result<Buffer> {
    Ok(Buffer::from(self.snapshot_bytes()?))
  }

  #[napi]
  pub fn assert_active_field(&self, field: String) -> napi::Result<()> {
    self.ensure_owner_thread("assertActiveField()")?;
    if !self.layout.fields().iter().any(|f| f.name() == field) {
      return Err(napi::Error::from_reason(format!(
        "Native union `{}` has no field `{field}`",
        self.layout.name()
      )));
    }
    let mut guard = self
      .state
      .lock()
      .map_err(|_| napi::Error::from_reason("Native union state is poisoned"))?;
    let state = guard.as_mut().ok_or_else(|| {
      napi::Error::from_reason(format!(
        "Native union `{}` has been released",
        self.layout.name()
      ))
    })?;
    self.ensure_writable("assertActiveField")?;
    state.active_field = Some(field);
    Ok(())
  }

  #[napi]
  pub fn get_field<'env>(&self, env: Env, field: Option<String>) -> napi::Result<Unknown<'env>> {
    self.ensure_owner_thread("getField()")?;
    let (target_name, snapshot) = {
      let guard = self
        .state
        .lock()
        .map_err(|_| napi::Error::from_reason("Native union state is poisoned"))?;
      let state = guard.as_ref().ok_or_else(|| {
        napi::Error::from_reason(format!(
          "Native union `{}` has been released",
          self.layout.name()
        ))
      })?;
      self.ensure_readable("read")?;
      let active = state.active_field.as_deref().ok_or_else(|| {
        napi::Error::from_reason(format!(
          "Native union `{}` has no known activeField; call assertActiveField(name) before reading",
          self.layout.name()
        ))
      })?;
      let target = match field {
        Some(ref name) => {
          if name != active {
            return Err(napi::Error::from_reason(format!(
              "Native union `{}` activeField is `{active}`, not `{name}`; call assertActiveField('{name}') or write `{name}` first",
              self.layout.name()
            )));
          }
          name.clone()
        }
        None => active.to_owned(),
      };
      (target, state.bytes.clone())
    };
    let spec = self
      .layout
      .fields()
      .iter()
      .find(|f| f.name() == target_name)
      .ok_or_else(|| {
        napi::Error::from_reason(format!(
          "Native union `{}` has no field `{target_name}`",
          self.layout.name()
        ))
      })?;
    let synthetic = dynwinrt::com::NativeStructField::new(
      spec.name(),
      0,
      spec.count(),
      union_field_type_as_struct_type(spec.field_type()),
    )
    .map_err(|error| com_error_in(env, error))?;
    pod_read_field_value(env, None, 0, &synthetic, &snapshot)
  }

  #[napi]
  pub fn set_field(&self, env: Env, field: String, value: Unknown<'_>) -> napi::Result<()> {
    self.ensure_owner_thread("setField()")?;
    let spec = self
      .layout
      .fields()
      .iter()
      .find(|f| f.name() == field)
      .ok_or_else(|| {
        napi::Error::from_reason(format!(
          "Native union `{}` has no field `{field}`",
          self.layout.name()
        ))
      })?;
    let synthetic = dynwinrt::com::NativeStructField::new(
      spec.name(),
      0,
      spec.count(),
      union_field_type_as_struct_type(spec.field_type()),
    )
    .map_err(|error| com_error_in(env, error))?;
    // Stage outside the mutex so reentrant JS getters/conversions cannot deadlock.
    let field_bytes = pod_stage_field_value(&synthetic, value.value().env, value.value().value)?;
    let mut staged = vec![0u8; self.layout.size()];
    staged[..field_bytes.len()].copy_from_slice(&field_bytes);
    let mut guard = self
      .state
      .lock()
      .map_err(|_| napi::Error::from_reason("Native union state is poisoned"))?;
    let state = guard.as_mut().ok_or_else(|| {
      napi::Error::from_reason(format!(
        "Native union `{}` has been released",
        self.layout.name()
      ))
    })?;
    self.ensure_writable("write")?;
    state.bytes = staged;
    state.active_field = Some(field);
    Ok(())
  }

  #[napi]
  pub fn clone(&self) -> napi::Result<DynComNativeUnion> {
    self.ensure_owner_thread("clone()")?;
    let (active_field, bytes) = {
      let guard = self
        .state
        .lock()
        .map_err(|_| napi::Error::from_reason("Native union state is poisoned"))?;
      let state = guard.as_ref().ok_or_else(|| {
        napi::Error::from_reason(format!(
          "Native union `{}` has been released",
          self.layout.name()
        ))
      })?;
      self.ensure_readable("clone")?;
      (state.active_field.clone(), state.bytes.clone())
    };
    Ok(Self {
      owner_thread: std::thread::current().id(),
      layout: Arc::clone(&self.layout),
      descriptor: self.descriptor.clone(),
      state: Mutex::new(Some(NativeUnionState {
        active_field,
        bytes,
      })),
      lease: AtomicIsize::new(0),
    })
  }

  #[napi]
  pub fn release(&self) -> napi::Result<()> {
    self.ensure_owner_thread("release()")?;
    let mut guard = self
      .state
      .lock()
      .map_err(|_| napi::Error::from_reason("Native union state is poisoned"))?;
    if guard.is_none() {
      return Ok(());
    }
    self.ensure_writable("release")?;
    let _ = guard.take();
    Ok(())
  }

  #[napi]
  pub fn dispose(&self) -> napi::Result<()> {
    self.release()
  }
}

// Native copies strip interface provenance. Method results inherit one pin;
// locally assembled arrays preserve each slot, including unpinned siblings.
#[derive(Clone, Default)]
pub(crate) struct AutomationRetention {
  pub(crate) pin: MethodRetention,
  elements: Option<Arc<[Self]>>,
}

impl From<MethodRetention> for AutomationRetention {
  fn from(pin: MethodRetention) -> Self {
    Self {
      pin,
      elements: None,
    }
  }
}

impl AutomationRetention {
  fn array(mut values: impl Iterator<Item = Self>) -> Self {
    let Some((index, first)) = values.by_ref().enumerate().find(|(_, v)| v.pin.is_some()) else {
      return Self::default();
    };
    let pin = first.pin.clone();
    let mut elements = vec![Self::default(); index];
    elements.push(first);
    elements.extend(values);
    Self {
      pin,
      elements: Some(elements.into()),
    }
  }

  fn interfaces(values: &[&DynWinRTValue]) -> Self {
    Self::array(
      values
        .iter()
        .map(|value| value.subsystem_retention().into()),
    )
  }

  fn variants(values: &[&DynComVariant]) -> Self {
    Self::array(values.iter().map(|value| value.owner.retention()))
  }

  fn element(&self, index: usize) -> &Self {
    self
      .elements
      .as_ref()
      .and_then(|elements| elements.get(index))
      .unwrap_or(self)
  }
}

fn retained_com_value(
  value: dynwinrt::com::Value,
  retention: AutomationRetention,
) -> DynWinRTValue {
  let result = DynWinRTValue::from_com_value(value, dynwinrt::com::PointerOutputKind::None);
  result.retain_subsystem(retention);
  result
}

fn take_retained_buffer(
  value: &DynWinRTValue,
  error: &'static str,
  accepts: impl FnOnce(&dynwinrt::com::ComBufferValue) -> bool,
) -> napi::Result<(dynwinrt::com::ComBufferValue, AutomationRetention)> {
  if value.subsystem_retention().is_some() && !value.inspect_com_buffer(error, accepts)? {
    return Err(napi::Error::from_reason(error));
  }
  let buffer = value
    .take_com_buffer()
    .ok_or_else(|| napi::Error::from_reason(error))?;
  Ok((buffer, value.take_output_subsystem()))
}

#[napi(object, object_from_js = false)]
pub struct DynComDecimal {
  pub scale: u8,
  pub sign: bool,
  pub hi32: u32,
  pub lo64: BigInt,
}

// Detach the payload and its pins together. Native cleanup can reenter JS,
// and must see a released slot while the subsystem is still retained.
struct AutomationPayload<T> {
  value: T,
  inputs: super::com_input::InputBindings,
  retention: AutomationRetention,
  _live: Option<LiveGuard>,
}

struct AutomationOwner<T> {
  owner_thread: ThreadId,
  payload: RefCell<Option<AutomationPayload<T>>>,
}

impl<T: 'static> AutomationOwner<T> {
  fn new(
    value: T,
    inputs: super::com_input::InputBindings,
    retention: AutomationRetention,
    live: Option<LiveGuard>,
  ) -> Storage<Self> {
    Storage::new(Self {
      owner_thread: std::thread::current().id(),
      payload: RefCell::new(Some(AutomationPayload {
        value,
        inputs,
        retention,
        _live: live,
      })),
    })
  }

  fn value(&self, name: &str) -> napi::Result<std::cell::Ref<'_, T>> {
    if self.owner_thread != std::thread::current().id() {
      return Err(napi::Error::from_reason(format!(
        "Apartment-bound {name} used from a different thread"
      )));
    }
    let payload = std::cell::Ref::filter_map(self.payload.borrow(), Option::as_ref)
      .map_err(|_| napi::Error::from_reason(format!("{name} has been released")))?;
    payload.inputs.ensure_idle()?;
    Ok(std::cell::Ref::map(payload, |p| &p.value))
  }

  fn retention(&self) -> AutomationRetention {
    self
      .payload
      .borrow()
      .as_ref()
      .map(|p| p.retention.clone())
      .unwrap_or_default()
  }

  fn set_retention(&self, retention: AutomationRetention) {
    if let Some(payload) = self.payload.borrow_mut().as_mut() {
      if payload.inputs.contains_interfaces() {
        payload.retention = retention;
      }
    }
  }

  fn mutable(&self) -> napi::Result<std::cell::RefMut<'_, Option<AutomationPayload<T>>>> {
    if self.owner_thread != std::thread::current().id() {
      return Err(napi::Error::from_reason(
        "COM Automation owner used from a different apartment thread",
      ));
    }
    self
      .payload
      .try_borrow_mut()
      .map_err(|_| napi::Error::from_reason("Active COM Automation borrow"))
  }
}

impl<T: 'static> ApartmentOwner for AutomationOwner<T> {
  fn check(&self) -> napi::Result<()> {
    if let Some(payload) = self.mutable()?.as_ref() {
      payload.inputs.ensure_owner()?;
    }
    Ok(())
  }

  fn release(&self) -> napi::Result<()> {
    let payload = self.mutable()?.take();
    drop(payload);
    Ok(())
  }
}

impl<T> Drop for AutomationOwner<T> {
  fn drop(&mut self) {
    if self.owner_thread != std::thread::current().id() || super::winui_dispatcher_loop_exited() {
      std::mem::forget(self.payload.get_mut().take());
    }
  }
}

native_class! {
  pub struct DynComVariant {
    owner: Storage<AutomationOwner<dynwinrt::com::VariantValue>>,
  }
}

impl DynComVariant {
  fn new(value: dynwinrt::com::VariantValue) -> Self {
    let inputs =
      super::com_input::InputBindings::capture(&dynwinrt::com::Value::Variant(value.clone()));
    Self {
      owner: AutomationOwner::new(
        value,
        inputs,
        AutomationRetention::default(),
        Some(LiveGuard::new(&COM_VARIANTS)),
      ),
    }
  }

  fn with_retention(self, retention: AutomationRetention) -> Self {
    self.owner.set_retention(retention);
    self
  }

  fn value(&self) -> napi::Result<std::cell::Ref<'_, dynwinrt::com::VariantValue>> {
    self.owner.value("VARIANT")
  }
}

#[napi]
impl DynComVariant {
  #[napi]
  pub fn empty() -> Self {
    Self::new(dynwinrt::com::VariantValue::empty())
  }

  #[napi(js_name = "null")]
  pub fn null_value() -> Self {
    Self::new(dynwinrt::com::VariantValue::null())
  }

  #[napi]
  pub fn i8(value: f64) -> napi::Result<Self> {
    checked_signed_number(value, i8::MIN as i64, i8::MAX as i64, "VARIANT VT_I1")
      .map(|value| Self::new(dynwinrt::com::VariantValue::from_i8(value as i8)))
  }

  #[napi]
  pub fn u8(value: f64) -> napi::Result<Self> {
    checked_unsigned_number(value, u8::MAX as u64, "VARIANT VT_UI1")
      .map(|value| Self::new(dynwinrt::com::VariantValue::from_u8(value as u8)))
  }

  #[napi]
  pub fn i16(value: f64) -> napi::Result<Self> {
    checked_signed_number(value, i16::MIN as i64, i16::MAX as i64, "VARIANT VT_I2")
      .map(|value| Self::new(dynwinrt::com::VariantValue::from_i16(value as i16)))
  }

  #[napi]
  pub fn u16(value: f64) -> napi::Result<Self> {
    checked_unsigned_number(value, u16::MAX as u64, "VARIANT VT_UI2")
      .map(|value| Self::new(dynwinrt::com::VariantValue::from_u16(value as u16)))
  }

  #[napi]
  pub fn i32(value: f64) -> napi::Result<Self> {
    checked_signed_number(value, i32::MIN as i64, i32::MAX as i64, "VARIANT VT_I4")
      .map(|value| Self::new(dynwinrt::com::VariantValue::from_i32(value as i32)))
  }

  #[napi]
  pub fn u32(value: f64) -> napi::Result<Self> {
    checked_unsigned_number(value, u32::MAX as u64, "VARIANT VT_UI4")
      .map(|value| Self::new(dynwinrt::com::VariantValue::from_u32(value as u32)))
  }

  #[napi]
  pub fn int(value: f64) -> napi::Result<Self> {
    checked_signed_number(value, i32::MIN as i64, i32::MAX as i64, "VARIANT VT_INT")
      .map(|value| Self::new(dynwinrt::com::VariantValue::from_int(value as i32)))
  }

  #[napi]
  pub fn uint(value: f64) -> napi::Result<Self> {
    checked_unsigned_number(value, u32::MAX as u64, "VARIANT VT_UINT")
      .map(|value| Self::new(dynwinrt::com::VariantValue::from_uint(value as u32)))
  }

  #[napi]
  pub fn i64(value: BigInt) -> napi::Result<Self> {
    bigint_i64(value, "VARIANT VT_I8")
      .map(dynwinrt::com::VariantValue::from_i64)
      .map(Self::new)
  }

  #[napi]
  pub fn u64(value: BigInt) -> napi::Result<Self> {
    bigint_u64(value, "VARIANT VT_UI8")
      .map(dynwinrt::com::VariantValue::from_u64)
      .map(Self::new)
  }

  #[napi]
  pub fn f32(value: f64) -> napi::Result<Self> {
    crate::js_numbers::js_f32(value, "VARIANT VT_R4")
      .map(dynwinrt::com::VariantValue::from_f32)
      .map(Self::new)
  }

  #[napi]
  pub fn f64(value: f64) -> Self {
    Self::new(dynwinrt::com::VariantValue::from_f64(value))
  }

  #[napi]
  pub fn date(env: Env, value: f64) -> napi::Result<Self> {
    dynwinrt::com::VariantValue::date(value)
      .map(Self::new)
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn currency(value: BigInt) -> napi::Result<Self> {
    bigint_i64(value, "VARIANT VT_CY")
      .map(dynwinrt::com::VariantValue::currency)
      .map(Self::new)
  }

  #[napi]
  pub fn decimal(env: Env, scale: f64, sign: bool, hi32: f64, lo64: BigInt) -> napi::Result<Self> {
    let scale = checked_unsigned_number(scale, 28, "VARIANT VT_DECIMAL scale")?;
    let hi32 = checked_unsigned_number(hi32, u32::MAX as u64, "VARIANT VT_DECIMAL hi32")?;
    let lo64 = bigint_u64(lo64, "VARIANT VT_DECIMAL lo64")?;
    dynwinrt::com::VariantValue::decimal(scale as u8, sign, hi32 as u32, lo64)
      .map(Self::new)
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn error(value: f64) -> napi::Result<Self> {
    checked_signed_number(value, i32::MIN as i64, i32::MAX as i64, "VARIANT VT_ERROR")
      .map(|value| Self::new(dynwinrt::com::VariantValue::error(value as i32)))
  }

  #[napi]
  pub fn missing() -> Self {
    Self::new(dynwinrt::com::VariantValue::missing())
  }

  #[napi]
  pub fn bool(value: bool) -> Self {
    Self::new(dynwinrt::com::VariantValue::from_bool(value))
  }

  #[napi(js_name = "bstr")]
  pub fn bstr_js(env: Env, value: String) -> napi::Result<Self> {
    dynwinrt::com::VariantValue::from_bstr(&value)
      .map(Self::new)
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn unknown(value: Option<&DynWinRTValue>) -> napi::Result<Self> {
    let retention = value.and_then(|v| v.subsystem_retention());
    let value = optional_com_object(value, "VARIANT VT_UNKNOWN")?;
    let variant = dynwinrt::com::VariantValue::from_unknown(value.as_ref());
    Ok(Self::new(variant).with_retention(retention.into()))
  }

  #[napi]
  pub fn dispatch(env: Env, value: Option<&DynWinRTValue>) -> napi::Result<Self> {
    let retention = value.and_then(|v| v.subsystem_retention());
    let value = optional_com_object(value, "VARIANT VT_DISPATCH")?;
    let variant = dynwinrt::com::VariantValue::from_dispatch(value.as_ref())
      .map_err(|error| com_error_in(env, error))?;
    Ok(Self::new(variant).with_retention(retention.into()))
  }

  #[napi(js_name = "safeArray")]
  pub fn safe_array_js(env: Env, value: &DynComSafeArray) -> napi::Result<Self> {
    dynwinrt::com::VariantValue::from_safe_array(&*value.value()?)
      .map(|array| Self::new(array).with_retention(value.owner.retention()))
      .map_err(|error| com_error_in(env, error))
  }

  #[napi(getter)]
  pub fn vartype(&self) -> napi::Result<u32> {
    Ok(u32::from(self.value()?.vartype()))
  }

  #[napi(getter)]
  pub fn vt(&self) -> napi::Result<u32> {
    self.vartype()
  }

  #[napi(getter, js_name = "kind")]
  pub fn kind_js(&self, env: Env) -> napi::Result<String> {
    Ok(
      variant_kind(
        self
          .value()?
          .variant_type()
          .map_err(|error| com_error_in(env, error))?,
      )
      .into(),
    )
  }

  #[napi]
  pub fn to_date(&self, env: Env) -> napi::Result<f64> {
    match self.variant_data(env)? {
      dynwinrt::com::VariantData::Date(value) => Ok(value),
      _ => Err(napi::Error::from_reason("VARIANT does not contain VT_DATE")),
    }
  }

  #[napi]
  pub fn to_currency(&self, env: Env) -> napi::Result<BigInt> {
    match self.variant_data(env)? {
      dynwinrt::com::VariantData::Currency(value) => Ok(BigInt::from(value)),
      _ => Err(napi::Error::from_reason("VARIANT does not contain VT_CY")),
    }
  }

  #[napi]
  pub fn to_decimal(&self, env: Env) -> napi::Result<DynComDecimal> {
    match self.variant_data(env)? {
      dynwinrt::com::VariantData::Decimal {
        scale,
        sign,
        hi32,
        lo64,
      } => Ok(DynComDecimal {
        scale,
        sign,
        hi32,
        lo64: BigInt::from(lo64),
      }),
      _ => Err(napi::Error::from_reason(
        "VARIANT does not contain VT_DECIMAL",
      )),
    }
  }

  #[napi]
  pub fn to_error(&self, env: Env) -> napi::Result<i32> {
    match self.variant_data(env)? {
      dynwinrt::com::VariantData::Error(value) => Ok(value),
      _ => Err(napi::Error::from_reason(
        "VARIANT does not contain VT_ERROR",
      )),
    }
  }

  fn variant_data(&self, env: Env) -> napi::Result<dynwinrt::com::VariantData> {
    self
      .value()?
      .data()
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn to_number(&self, env: Env) -> napi::Result<f64> {
    match self.variant_data(env)? {
      dynwinrt::com::VariantData::I8(value) => Ok(f64::from(value)),
      dynwinrt::com::VariantData::U8(value) => Ok(f64::from(value)),
      dynwinrt::com::VariantData::I16(value) => Ok(f64::from(value)),
      dynwinrt::com::VariantData::U16(value) => Ok(f64::from(value)),
      dynwinrt::com::VariantData::I32(value) | dynwinrt::com::VariantData::Int(value) => {
        Ok(f64::from(value))
      }
      dynwinrt::com::VariantData::U32(value) | dynwinrt::com::VariantData::UInt(value) => {
        Ok(f64::from(value))
      }
      dynwinrt::com::VariantData::F32(value) => Ok(f64::from(value)),
      dynwinrt::com::VariantData::F64(value) => Ok(value),
      _ => Err(napi::Error::from_reason(
        "VARIANT does not contain a number-sized scalar",
      )),
    }
  }

  #[napi]
  pub fn to_bigint(&self, env: Env) -> napi::Result<BigInt> {
    match self.variant_data(env)? {
      dynwinrt::com::VariantData::I64(value) => Ok(BigInt::from(value)),
      dynwinrt::com::VariantData::U64(value) => Ok(BigInt::from(value)),
      _ => Err(napi::Error::from_reason(
        "VARIANT does not contain a 64-bit integer",
      )),
    }
  }

  #[napi(js_name = "toBool")]
  pub fn to_bool_js(&self, env: Env) -> napi::Result<bool> {
    match self.variant_data(env)? {
      dynwinrt::com::VariantData::Bool(value) => Ok(value),
      _ => Err(napi::Error::from_reason("VARIANT does not contain VT_BOOL")),
    }
  }

  #[napi(js_name = "toStringValue")]
  pub fn to_string_value_js(&self, env: Env) -> napi::Result<String> {
    match self.variant_data(env)? {
      dynwinrt::com::VariantData::Bstr(value) => Ok(value),
      _ => Err(napi::Error::from_reason("VARIANT does not contain VT_BSTR")),
    }
  }

  #[napi]
  pub fn to_interface(&self, env: Env) -> napi::Result<Option<DynWinRTValue>> {
    match self.variant_data(env)? {
      dynwinrt::com::VariantData::Unknown(value) | dynwinrt::com::VariantData::Dispatch(value) => {
        value
          .map(|v| apartment_bound_com_object_opt(Some(env), v, self.owner.retention().pin.clone()))
          .transpose()
      }
      _ => Err(napi::Error::from_reason(
        "VARIANT does not contain VT_UNKNOWN or VT_DISPATCH",
      )),
    }
  }

  #[napi(js_name = "toSafeArray")]
  pub fn to_safe_array_js(&self, env: Env) -> napi::Result<DynComSafeArray> {
    match self.variant_data(env)? {
      dynwinrt::com::VariantData::SafeArray(value) => {
        Ok(DynComSafeArray::new(value).with_retention(self.owner.retention()))
      }
      _ => Err(napi::Error::from_reason(
        "VARIANT does not contain a SAFEARRAY",
      )),
    }
  }

  #[napi]
  pub fn release(&mut self) -> napi::Result<()> {
    self.owner.release()
  }

  #[napi]
  pub fn dispose(&mut self) -> napi::Result<()> {
    self.release()
  }
}

#[cfg(test)]
impl DynComVariant {
  fn bstr(value: String) -> napi::Result<Self> {
    dynwinrt::com::VariantValue::from_bstr(&value)
      .map(Self::new)
      .map_err(com_error)
  }

  fn safe_array(value: &DynComSafeArray) -> napi::Result<Self> {
    dynwinrt::com::VariantValue::from_safe_array(&*value.value()?)
      .map(|array| Self::new(array).with_retention(value.owner.retention()))
      .map_err(com_error)
  }

  fn kind(&self) -> napi::Result<String> {
    Ok(variant_kind(self.value()?.variant_type().map_err(com_error)?).into())
  }

  fn to_safe_array(&self) -> napi::Result<DynComSafeArray> {
    match self.value()?.data().map_err(com_error)? {
      dynwinrt::com::VariantData::SafeArray(value) => {
        Ok(DynComSafeArray::new(value).with_retention(self.owner.retention()))
      }
      _ => Err(napi::Error::from_reason(
        "VARIANT does not contain a SAFEARRAY",
      )),
    }
  }

  fn to_bool(&self) -> napi::Result<bool> {
    match self.value()?.data().map_err(com_error)? {
      dynwinrt::com::VariantData::Bool(value) => Ok(value),
      _ => Err(napi::Error::from_reason("VARIANT does not contain VT_BOOL")),
    }
  }

  fn to_string_value(&self) -> napi::Result<String> {
    match self.value()?.data().map_err(com_error)? {
      dynwinrt::com::VariantData::Bstr(value) => Ok(value),
      _ => Err(napi::Error::from_reason("VARIANT does not contain VT_BSTR")),
    }
  }
}

native_class! {
  pub struct DynComDispatchParams {
    owner: Storage<AutomationOwner<dynwinrt::com::DispatchParamsValue>>,
  }
}

impl DynComDispatchParams {
  fn new_impl(
    env: Option<Env>,
    arguments: Vec<&DynComVariant>,
    named_dispids: Option<Vec<f64>>,
  ) -> napi::Result<Self> {
    let retention = AutomationRetention::variants(&arguments);
    let arguments = arguments
      .into_iter()
      .map(|value| value.value().map(|v| v.clone()))
      .collect::<napi::Result<Vec<_>>>()?;
    let named_dispids = named_dispids
      .unwrap_or_default()
      .into_iter()
      .map(|value| {
        checked_signed_number(
          value,
          i32::MIN as i64,
          i32::MAX as i64,
          "DISPPARAMS named DISPID",
        )
        .map(|value| value as i32)
      })
      .collect::<napi::Result<Vec<_>>>()?;
    dynwinrt::com::DispatchParamsValue::new(&arguments, &named_dispids)
      .map(|value| Self::from_value(value, retention))
      .map_err(|error| com_error_opt(env, error))
  }

  #[cfg(test)]
  fn new(arguments: Vec<&DynComVariant>, named_dispids: Option<Vec<f64>>) -> napi::Result<Self> {
    Self::new_impl(None, arguments, named_dispids)
  }

  fn from_value(value: dynwinrt::com::DispatchParamsValue, retention: AutomationRetention) -> Self {
    let inputs = super::com_input::InputBindings::capture(&dynwinrt::com::Value::DispatchParams(
      value.clone(),
    ));
    Self {
      owner: AutomationOwner::new(value, inputs, retention, None),
    }
  }

  fn value(&self) -> napi::Result<std::cell::Ref<'_, dynwinrt::com::DispatchParamsValue>> {
    self.owner.value("DISPPARAMS")
  }
}

#[napi]
impl DynComDispatchParams {
  #[napi(constructor)]
  pub fn new_js(
    env: Env,
    arguments: Vec<&DynComVariant>,
    named_dispids: Option<Vec<f64>>,
  ) -> napi::Result<Self> {
    Self::new_impl(Some(env), arguments, named_dispids)
  }

  #[napi(getter)]
  pub fn argument_count(&self) -> napi::Result<u32> {
    u32::try_from(self.value()?.argument_count())
      .map_err(|_| napi::Error::from_reason("DISPPARAMS argument count exceeds UINT"))
  }

  #[napi(getter)]
  pub fn named_dispids(&self) -> napi::Result<Vec<i32>> {
    Ok(self.value()?.named_dispids())
  }

  #[napi(js_name = "clone")]
  pub fn clone_value(&self) -> napi::Result<Self> {
    Ok(Self::from_value(
      self.value()?.clone(),
      self.owner.retention(),
    ))
  }

  #[napi]
  pub fn release(&mut self) -> napi::Result<()> {
    self.owner.release()
  }

  #[napi]
  pub fn dispose(&mut self) -> napi::Result<()> {
    self.release()
  }
}

native_class! {
  pub struct DynComExcepInfo {
    owner_thread: std::thread::ThreadId,
    value: Option<dynwinrt::com::ExcepInfoValue>,
  }
}

impl DynComExcepInfo {
  fn new(value: dynwinrt::com::ExcepInfoValue) -> Self {
    Self {
      owner_thread: std::thread::current().id(),
      value: Some(value),
    }
  }

  fn value(&self) -> napi::Result<&dynwinrt::com::ExcepInfoValue> {
    if std::thread::current().id() != self.owner_thread {
      return Err(napi::Error::from_reason(
        "Apartment-bound EXCEPINFO used from a different thread",
      ));
    }
    self
      .value
      .as_ref()
      .ok_or_else(|| napi::Error::from_reason("EXCEPINFO has been released"))
  }
}

impl Drop for DynComExcepInfo {
  fn drop(&mut self) {
    if std::thread::current().id() != self.owner_thread || super::winui_dispatcher_loop_exited() {
      if let Some(value) = self.value.take() {
        std::mem::forget(value);
      }
    }
  }
}

unsafe impl Send for DynComExcepInfo {}
unsafe impl Sync for DynComExcepInfo {}

#[napi]
impl DynComExcepInfo {
  #[napi(getter)]
  pub fn code(&self) -> napi::Result<u32> {
    Ok(u32::from(self.value()?.code()))
  }

  #[napi(getter)]
  pub fn source(&self) -> napi::Result<Option<String>> {
    Ok(self.value()?.source().map(str::to_owned))
  }

  #[napi(getter)]
  pub fn description(&self) -> napi::Result<Option<String>> {
    Ok(self.value()?.description().map(str::to_owned))
  }

  #[napi(getter)]
  pub fn help_file(&self) -> napi::Result<Option<String>> {
    Ok(self.value()?.help_file().map(str::to_owned))
  }

  #[napi(getter)]
  pub fn help_context(&self) -> napi::Result<u32> {
    Ok(self.value()?.help_context())
  }

  #[napi(getter)]
  pub fn scode(&self) -> napi::Result<i32> {
    Ok(self.value()?.scode())
  }

  #[napi(js_name = "clone")]
  pub fn clone_value(&self) -> napi::Result<Self> {
    Ok(Self::new(self.value()?.clone()))
  }

  #[napi]
  pub fn release(&mut self) -> napi::Result<()> {
    if std::thread::current().id() != self.owner_thread {
      return Err(napi::Error::from_reason(
        "Apartment-bound EXCEPINFO used from a different thread",
      ));
    }
    self.value = None;
    Ok(())
  }

  #[napi]
  pub fn dispose(&mut self) -> napi::Result<()> {
    self.release()
  }
}

native_class! {
  pub struct DynComStatStg {
    owner_thread: std::thread::ThreadId,
    value: Option<dynwinrt::com::StatStgValue>,
  }
}

native_class! {
  pub struct DynComFormatEtc {
    value: dynwinrt::com::FormatEtcValue,
  }
}

impl DynComFormatEtc {
  fn create(
    env: Env,
    clipboard_format: f64,
    aspect: Option<f64>,
    index: Option<f64>,
    constructor: fn(u16, u32, i32) -> dynwinrt::Result<dynwinrt::com::FormatEtcValue>,
  ) -> napi::Result<Self> {
    let clipboard_format = crate::js_numbers::js_u16(clipboard_format, "clipboardFormat")?;
    let aspect = aspect
      .map(|value| crate::js_numbers::js_u32(value, "aspect"))
      .transpose()?
      .unwrap_or(1);
    let index = index
      .map(|value| crate::js_numbers::js_i32(value, "index"))
      .transpose()?
      .unwrap_or(-1);
    constructor(clipboard_format, aspect, index)
      .map(|value| Self { value })
      .map_err(|error| com_error_in(env, error))
  }
}

#[napi]
impl DynComFormatEtc {
  #[napi(factory)]
  pub fn hglobal(
    env: Env,
    clipboard_format: f64,
    aspect: Option<f64>,
    index: Option<f64>,
  ) -> napi::Result<Self> {
    Self::create(
      env,
      clipboard_format,
      aspect,
      index,
      dynwinrt::com::FormatEtcValue::hglobal,
    )
  }

  #[napi(factory)]
  pub fn file(
    env: Env,
    clipboard_format: f64,
    aspect: Option<f64>,
    index: Option<f64>,
  ) -> napi::Result<Self> {
    Self::create(
      env,
      clipboard_format,
      aspect,
      index,
      dynwinrt::com::FormatEtcValue::file,
    )
  }

  #[napi(factory)]
  pub fn stream(
    env: Env,
    clipboard_format: f64,
    aspect: Option<f64>,
    index: Option<f64>,
  ) -> napi::Result<Self> {
    Self::create(
      env,
      clipboard_format,
      aspect,
      index,
      dynwinrt::com::FormatEtcValue::stream,
    )
  }

  #[napi(getter)]
  pub fn clipboard_format(&self) -> u32 {
    u32::from(self.value.clipboard_format())
  }

  #[napi(getter)]
  pub fn aspect(&self) -> u32 {
    self.value.aspect()
  }

  #[napi(getter)]
  pub fn index(&self) -> i32 {
    self.value.index()
  }

  #[napi(getter)]
  pub fn tymed(&self) -> u32 {
    self.value.tymed()
  }
}

native_class! {
  pub struct DynComStgMedium {
    owner: Storage<AutomationOwner<dynwinrt::com::StgMediumValue>>,
  }
}

impl DynComStgMedium {
  fn new(value: dynwinrt::com::StgMediumValue, retention: AutomationRetention) -> Self {
    let (inputs, retention) = if value.is_agile() {
      (
        super::com_input::InputBindings::deferred(),
        AutomationRetention::default(),
      )
    } else {
      (
        super::com_input::InputBindings::capture(&dynwinrt::com::Value::StgMedium(value.clone())),
        retention,
      )
    };
    Self {
      owner: AutomationOwner::new(value, inputs, retention, None),
    }
  }

  fn value(&self) -> napi::Result<std::cell::Ref<'_, dynwinrt::com::StgMediumValue>> {
    self.owner.value("STGMEDIUM")
  }
}

#[napi]
impl DynComStgMedium {
  #[napi(factory)]
  pub fn hglobal(
    env: Env,
    #[napi(ts_arg_type = "Buffer | Uint8Array")] bytes: Unknown,
  ) -> napi::Result<Self> {
    let bytes = copy_unshared_uint8_bytes(bytes, "DynComStgMedium.hglobal()")?;
    dynwinrt::com::StgMediumValue::hglobal(bytes)
      .map(|value| Self::new(value, AutomationRetention::default()))
      .map_err(|error| com_error_in(env, error))
  }

  /// Takes ownership of a disposable file at an absolute path. Final release deletes the file.
  #[napi(factory)]
  pub fn from_owned_file(
    env: Env,
    #[napi(ts_arg_type = "string")] path: crate::utf16::JsHString,
  ) -> napi::Result<Self> {
    // Lossy UTF-8 conversion could transfer ownership of a different file.
    let path = String::from_utf16(&path.0)
      .map_err(|_| napi::Error::from_reason("Invalid UTF-16 file path"))?;
    dynwinrt::com::StgMediumValue::from_owned_file(&path)
      .map(|value| Self::new(value, AutomationRetention::default()))
      .map_err(|error| com_error_in(env, error))
  }

  #[napi(factory)]
  pub fn from_stream(env: Env, source: &DynWinRTValue) -> napi::Result<Self> {
    source.ensure_com_apartment()?;
    if source.subsystem_retention().is_some() {
      return Err(napi::Error::from_reason(
        "Cannot transfer a subsystem-dependent COM reference to STGMEDIUM",
      ));
    }
    source.check_com_input_state_opt(Some(env))?;
    let stream = source
      .winrt_as_object()
      .ok_or_else(|| napi::Error::from_reason("Expected an IStream object"))?;
    dynwinrt::com::StgMediumValue::from_stream(&stream)
      .map(|value| Self::new(value, AutomationRetention::default()))
      .map_err(|error| com_error_in(env, error))
  }

  #[napi(getter)]
  pub fn tymed(&self) -> napi::Result<u32> {
    Ok(self.value()?.tymed())
  }

  #[napi]
  pub fn to_buffer(&self, env: Env) -> napi::Result<Buffer> {
    self
      .value()?
      .hglobal_bytes()
      .map(|bytes| Buffer::from(bytes.to_vec()))
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn file_path(&self, env: Env) -> napi::Result<String> {
    self
      .value()?
      .file_path()
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn to_stream(&self, env: Env) -> napi::Result<DynWinRTValue> {
    let stream = self
      .value()?
      .to_stream()
      .map_err(|error| com_error_in(env, error))?;
    apartment_bound_com_object_opt(Some(env), stream, self.owner.retention().pin.clone())
  }

  #[napi]
  pub fn release(&mut self) -> napi::Result<()> {
    if let Some(payload) = self.owner.payload.borrow().as_ref() {
      payload.inputs.ensure_idle()?;
    }
    self.owner.release()
  }

  #[napi]
  pub fn dispose(&mut self) -> napi::Result<()> {
    self.release()
  }
}

native_class! {
  pub struct DynComAudioFormat {
    value: dynwinrt::com::AudioFormatValue,
  }
}

#[napi]
impl DynComAudioFormat {
  #[napi(factory)]
  pub fn pcm(
    env: Env,
    channels: f64,
    samples_per_second: f64,
    bits_per_sample: f64,
  ) -> napi::Result<Self> {
    let channels = crate::js_numbers::js_u16(channels, "channels")?;
    let samples_per_second = crate::js_numbers::js_u32(samples_per_second, "samplesPerSecond")?;
    let bits_per_sample = crate::js_numbers::js_u16(bits_per_sample, "bitsPerSample")?;
    dynwinrt::com::AudioFormatValue::pcm(channels, samples_per_second, bits_per_sample)
      .map(|value| Self { value })
      .map_err(|error| com_error_in(env, error))
  }

  #[napi(factory)]
  #[allow(clippy::too_many_arguments)]
  pub fn wave_format_ex(
    env: Env,
    format_tag: f64,
    channels: f64,
    samples_per_second: f64,
    average_bytes_per_second: f64,
    block_align: f64,
    bits_per_sample: f64,
    #[napi(ts_arg_type = "Buffer | Uint8Array | null | undefined")] extra_data: Option<Unknown>,
  ) -> napi::Result<Self> {
    let format_tag = crate::js_numbers::js_u16(format_tag, "formatTag")?;
    let channels = crate::js_numbers::js_u16(channels, "channels")?;
    let samples_per_second = crate::js_numbers::js_u32(samples_per_second, "samplesPerSecond")?;
    let average_bytes_per_second =
      crate::js_numbers::js_u32(average_bytes_per_second, "averageBytesPerSecond")?;
    let block_align = crate::js_numbers::js_u16(block_align, "blockAlign")?;
    let bits_per_sample = crate::js_numbers::js_u16(bits_per_sample, "bitsPerSample")?;
    let extra_data =
      copy_optional_unshared_uint8_bytes(extra_data, "DynComAudioFormat.waveFormatEx()")?
        .unwrap_or_default();
    dynwinrt::com::AudioFormatValue::wave_format_ex(
      format_tag,
      channels,
      samples_per_second,
      average_bytes_per_second,
      block_align,
      bits_per_sample,
      extra_data,
    )
    .map(|value| Self { value })
    .map_err(|error| com_error_in(env, error))
  }

  #[napi(factory)]
  pub fn from_buffer(
    env: Env,
    #[napi(ts_arg_type = "Buffer | Uint8Array")] bytes: Unknown,
  ) -> napi::Result<Self> {
    let bytes = copy_unshared_uint8_bytes(bytes, "DynComAudioFormat.fromBuffer()")?;
    dynwinrt::com::AudioFormatValue::from_wave_format_ex(bytes)
      .map(|value| Self { value })
      .map_err(|error| com_error_in(env, error))
  }

  #[napi(getter)]
  pub fn format_tag(&self) -> u32 {
    u32::from(self.value.format_tag())
  }

  #[napi(getter)]
  pub fn channels(&self) -> u32 {
    u32::from(self.value.channels())
  }

  #[napi(getter)]
  pub fn samples_per_second(&self) -> u32 {
    self.value.samples_per_second()
  }

  #[napi(getter)]
  pub fn average_bytes_per_second(&self) -> u32 {
    self.value.average_bytes_per_second()
  }

  #[napi(getter)]
  pub fn block_align(&self) -> u32 {
    u32::from(self.value.block_align())
  }

  #[napi(getter)]
  pub fn bits_per_sample(&self) -> u32 {
    u32::from(self.value.bits_per_sample())
  }

  #[napi(getter)]
  pub fn extra_data(&self) -> Buffer {
    Buffer::from(self.value.extra_data().to_vec())
  }

  #[napi]
  pub fn to_buffer(&self) -> Buffer {
    Buffer::from(self.value.bytes().to_vec())
  }
}

native_class! {
  #[derive(Debug)]
  pub struct DynComOwnedHandle {
    address: Option<usize>,
    cleanup: dynwinrt::com::OwnedHandleCleanup,
    owner_thread: Option<std::thread::ThreadId>,
  }
}

#[cfg(test)]
thread_local! {
  static FORCE_NEXT_DELETE_OBJECT_FAILURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl DynComOwnedHandle {
  fn new(address: usize, cleanup: dynwinrt::com::OwnedHandleCleanup) -> Self {
    Self {
      address: Some(address),
      cleanup,
      owner_thread: cleanup
        .default_thread_affine()
        .then(|| std::thread::current().id()),
    }
  }

  fn check_owner_thread(&self, op: &str) -> napi::Result<()> {
    if let Some(owner) = self.owner_thread {
      if owner != std::thread::current().id() {
        return Err(napi::Error::from_reason(format!(
          "{op} must run on the OS thread that owns this thread-affine DynComOwnedHandle"
        )));
      }
    }
    Ok(())
  }

  pub(super) fn cleanup_address(
    address: usize,
    cleanup: dynwinrt::com::OwnedHandleCleanup,
  ) -> napi::Result<()> {
    #[cfg(test)]
    if matches!(cleanup, dynwinrt::com::OwnedHandleCleanup::DeleteObject)
      && FORCE_NEXT_DELETE_OBJECT_FAILURE.with(|fail| fail.replace(false))
    {
      return Err(napi::Error::from_reason(
        "DeleteObject failed for an owned GDI handle",
      ));
    }
    unsafe { cleanup.cleanup_address(address) }
      .map_err(|error| napi::Error::from_reason(error.message()))
  }

  #[cfg(test)]
  pub(super) fn force_next_delete_object_failure_for_test() {
    FORCE_NEXT_DELETE_OBJECT_FAILURE.with(|fail| fail.set(true));
  }
}

impl Drop for DynComOwnedHandle {
  fn drop(&mut self) {
    if let Some(address) = self.address.take() {
      if let Some(owner) = self.owner_thread {
        if owner != std::thread::current().id() {
          dynwinrt::diagnostics::stderr_ln!(
            "dynwinrt/com: thread-affine DynComOwnedHandle ({}) was dropped on a different OS thread; native cleanup was skipped",
            self.cleanup.as_str()
          );
          return;
        }
      }
      let _ = Self::cleanup_address(address, self.cleanup);
    }
  }
}

#[napi]
impl DynComOwnedHandle {
  #[napi(getter)]
  pub fn value(&self) -> napi::Result<BigInt> {
    self.check_owner_thread("DynComOwnedHandle.value")?;
    self
      .address
      .map(|address| BigInt::from(address as u64))
      .ok_or_else(|| napi::Error::from_reason("Owned handle has been released"))
  }

  #[napi(getter)]
  pub fn is_released(&self) -> bool {
    self.address.is_none()
  }

  #[napi]
  pub fn release(&mut self) -> napi::Result<()> {
    self.check_owner_thread("DynComOwnedHandle.release()")?;
    let Some(address) = self.address.take() else {
      return Ok(());
    };
    match Self::cleanup_address(address, self.cleanup) {
      Ok(()) => Ok(()),
      Err(error) => {
        self.address = Some(address);
        Err(error)
      }
    }
  }

  #[napi]
  pub fn dispose(&mut self) -> napi::Result<()> {
    self.release()
  }
}

impl DynComStatStg {
  fn new(value: dynwinrt::com::StatStgValue) -> Self {
    Self {
      owner_thread: std::thread::current().id(),
      value: Some(value),
    }
  }

  fn value(&self) -> napi::Result<&dynwinrt::com::StatStgValue> {
    if std::thread::current().id() != self.owner_thread {
      return Err(napi::Error::from_reason(
        "Apartment-bound STATSTG used from a different thread",
      ));
    }
    self
      .value
      .as_ref()
      .ok_or_else(|| napi::Error::from_reason("STATSTG has been released"))
  }
}

// StatStgValue owns immutable Rust data after conversion; the native name
// pointer has already been adopted and nulled before this wrapper is created.
unsafe impl Send for DynComStatStg {}
unsafe impl Sync for DynComStatStg {}

#[napi]
impl DynComStatStg {
  #[napi(getter)]
  pub fn name(&self) -> napi::Result<Option<String>> {
    Ok(self.value()?.name().map(str::to_owned))
  }

  #[napi(getter)]
  pub fn storage_type(&self) -> napi::Result<u32> {
    Ok(self.value()?.stream_type())
  }

  #[napi(getter)]
  pub fn size(&self) -> napi::Result<BigInt> {
    Ok(self.value()?.size().into())
  }

  #[napi(getter)]
  pub fn modified_time(&self) -> napi::Result<BigInt> {
    Ok(self.value()?.modified_time().into())
  }

  #[napi(getter)]
  pub fn creation_time(&self) -> napi::Result<BigInt> {
    Ok(self.value()?.created_time().into())
  }

  #[napi(getter)]
  pub fn access_time(&self) -> napi::Result<BigInt> {
    Ok(self.value()?.accessed_time().into())
  }

  #[napi(getter)]
  pub fn mode(&self) -> napi::Result<u32> {
    Ok(self.value()?.mode())
  }

  #[napi(getter)]
  pub fn locks_supported(&self) -> napi::Result<u32> {
    Ok(self.value()?.locks_supported())
  }

  #[napi(getter)]
  pub fn class_id(&self) -> napi::Result<String> {
    Ok(format!("{:?}", self.value()?.clsid()))
  }

  #[napi(getter)]
  pub fn state_bits(&self) -> napi::Result<u32> {
    Ok(self.value()?.state_bits())
  }

  #[napi]
  pub fn release(&mut self) -> napi::Result<()> {
    if std::thread::current().id() != self.owner_thread {
      return Err(napi::Error::from_reason(
        "Apartment-bound STATSTG used from a different thread",
      ));
    }
    self.value = None;
    Ok(())
  }

  #[napi]
  pub fn dispose(&mut self) -> napi::Result<()> {
    self.release()
  }
}

native_class! {
  pub struct DynComAllocation {
    owner: Storage<AllocationOwner>,
  }
}

struct AllocationOwner {
  owner_thread: ThreadId,
  allocator: RefCell<Option<windows::Win32::System::Com::IMalloc>>,
  pointer: Cell<usize>,
  live: Cell<Option<LiveGuard>>,
}

impl DynComAllocation {
  fn new(allocator: windows::Win32::System::Com::IMalloc, pointer: *mut std::ffi::c_void) -> Self {
    debug_assert!(!pointer.is_null());
    Self {
      owner: Storage::new(AllocationOwner {
        owner_thread: std::thread::current().id(),
        allocator: RefCell::new(Some(allocator)),
        pointer: Cell::new(pointer as usize),
        live: Cell::new(Some(LiveGuard::new(&COM_ALLOCATIONS))),
      }),
    }
  }

  fn ensure_owner_thread(&self) -> napi::Result<()> {
    if std::thread::current().id() == self.owner.owner_thread {
      Ok(())
    } else {
      Err(napi::Error::from_reason(
        "Apartment-bound IMalloc allocation used from a different thread",
      ))
    }
  }

  fn validate_allocator(
    &self,
    env: Option<Env>,
    allocator: &windows::Win32::System::Com::IMalloc,
  ) -> napi::Result<()> {
    self.ensure_owner_thread()?;
    let expected: IUnknown = self
      .owner
      .allocator
      .borrow()
      .as_ref()
      .ok_or_else(|| napi::Error::from_reason("IMalloc allocation has been released"))?
      .cast()
      .map_err(|error| com_windows_error_opt(env, error))?;
    let actual: IUnknown = allocator
      .cast()
      .map_err(|error| com_windows_error_opt(env, error))?;
    if expected.as_raw() != actual.as_raw() {
      return Err(napi::Error::from_reason(
        "IMalloc allocation belongs to a different allocator",
      ));
    }
    if self.owner.pointer.get() == 0 {
      return Err(napi::Error::from_reason(
        "IMalloc allocation has been released",
      ));
    }
    Ok(())
  }

  fn borrowed_pointer(
    &self,
    env: Option<Env>,
    allocator: &windows::Win32::System::Com::IMalloc,
  ) -> napi::Result<*mut std::ffi::c_void> {
    self.validate_allocator(env, allocator)?;
    Ok(self.owner.pointer.get() as *mut std::ffi::c_void)
  }

  fn inspection_pointer(&self) -> napi::Result<*mut std::ffi::c_void> {
    self.ensure_owner_thread()?;
    if self.owner.pointer.get() == 0 {
      return Err(napi::Error::from_reason(
        "IMalloc allocation has been released",
      ));
    }
    Ok(self.owner.pointer.get() as *mut std::ffi::c_void)
  }

  fn take_pointer(
    &mut self,
    env: Option<Env>,
    allocator: &windows::Win32::System::Com::IMalloc,
  ) -> napi::Result<*mut std::ffi::c_void> {
    self.validate_allocator(env, allocator)?;
    let pointer = self.owner.pointer.replace(0);
    self.owner.live.take();
    drop(self.owner.allocator.take());
    Ok(pointer as *mut std::ffi::c_void)
  }
}

impl ApartmentOwner for AllocationOwner {
  fn check(&self) -> napi::Result<()> {
    if self.owner_thread != std::thread::current().id() || self.allocator.try_borrow_mut().is_err()
    {
      return Err(napi::Error::from_reason(
        "Cannot release borrowed or foreign IMalloc allocation",
      ));
    }
    Ok(())
  }

  fn release(&self) -> napi::Result<()> {
    self.check()?;
    let allocator = self.allocator.take();
    let pointer = self.pointer.replace(0);
    self.live.take();
    if let Some(allocator) = allocator {
      unsafe { allocator.Free(Some(pointer as *mut std::ffi::c_void)) };
    }
    Ok(())
  }
}

impl Drop for AllocationOwner {
  fn drop(&mut self) {
    if std::thread::current().id() != self.owner_thread || super::winui_dispatcher_loop_exited() {
      // Never invoke an apartment-bound allocator from a foreign or shut-down thread.
      if let Some(allocator) = self.allocator.take() {
        std::mem::forget(allocator);
      }
      return;
    }
    let _ = self.release();
  }
}

#[napi]
impl DynComAllocation {
  #[napi(getter)]
  pub fn released(&self) -> bool {
    self.owner.pointer.get() == 0
  }

  #[napi]
  pub fn release(&mut self) -> napi::Result<()> {
    self.ensure_owner_thread()?;
    self.owner.release()
  }

  #[napi]
  pub fn dispose(&mut self) -> napi::Result<()> {
    self.release()
  }
}

fn malloc_allocator(
  env: Option<Env>,
  value: &DynWinRTValue,
) -> napi::Result<windows::Win32::System::Com::IMalloc> {
  value.ensure_existing_com_apartment()?;
  value
    .winrt_as_object()
    .ok_or_else(|| napi::Error::from_reason("IMalloc operation requires a COM object"))?
    .cast()
    .map_err(|error| com_windows_error_opt(env, error))
}

fn malloc_pointer_value(pointer: *mut std::ffi::c_void) -> DynWinRTValue {
  DynWinRTValue::with_borrowed_pointer(dynwinrt::WinRTValue::RawPtr(pointer))
}

fn take_malloc_return_pointer(value: &DynWinRTValue) -> napi::Result<*mut std::ffi::c_void> {
  value.ensure_not_actively_borrowed()?;
  if value.has_pointer_owner()
    || value.pointer_provenance() != PointerProvenance::UnclassifiedOutput
  {
    return Err(napi::Error::from_reason(
      "IMalloc allocation requires an unowned direct pointer return",
    ));
  }
  match value.replace_winrt(dynwinrt::WinRTValue::Null)? {
    dynwinrt::WinRTValue::RawPtr(pointer) => {
      value.clear_pointer_provenance();
      Ok(pointer)
    }
    dynwinrt::WinRTValue::Null => {
      value.clear_pointer_provenance();
      Ok(std::ptr::null_mut())
    }
    other => {
      let _ = value.replace_winrt(other);
      Err(napi::Error::from_reason(
        "IMalloc allocation result is not a native pointer",
      ))
    }
  }
}

fn malloc_allocation_pointer(
  env: Env,
  allocator: &DynWinRTValue,
  allocation: Option<&DynComAllocation>,
) -> napi::Result<DynWinRTValue> {
  let allocator = malloc_allocator(Some(env), allocator)?;
  allocation
    .map(|allocation| allocation.borrowed_pointer(Some(env), &allocator))
    .transpose()
    .map(|pointer| malloc_pointer_value(pointer.unwrap_or(std::ptr::null_mut())))
}

fn malloc_inspection_pointer(allocation: Option<&DynComAllocation>) -> napi::Result<DynWinRTValue> {
  allocation
    .map(DynComAllocation::inspection_pointer)
    .transpose()
    .map(|pointer| malloc_pointer_value(pointer.unwrap_or(std::ptr::null_mut())))
}

fn take_malloc_allocation_pointer(
  env: Env,
  allocator: &DynWinRTValue,
  allocation: Option<&mut DynComAllocation>,
) -> napi::Result<DynWinRTValue> {
  let allocator = malloc_allocator(Some(env), allocator)?;
  allocation
    .map(|allocation| allocation.take_pointer(Some(env), &allocator))
    .transpose()
    .map(|pointer| malloc_pointer_value(pointer.unwrap_or(std::ptr::null_mut())))
}

fn take_malloc_allocation(
  env: Env,
  allocator: &DynWinRTValue,
  value: &DynWinRTValue,
) -> napi::Result<Option<DynComAllocation>> {
  let allocator = malloc_allocator(Some(env), allocator)?;
  let pointer = take_malloc_return_pointer(value)?;
  Ok((!pointer.is_null()).then(|| DynComAllocation::new(allocator, pointer)))
}

fn finish_malloc_reallocation(
  env: Env,
  allocator: &DynWinRTValue,
  allocation: Option<&mut DynComAllocation>,
  size: BigInt,
  value: &DynWinRTValue,
) -> napi::Result<Option<DynComAllocation>> {
  let allocator = malloc_allocator(Some(env), allocator)?;
  if let Some(allocation) = allocation.as_deref() {
    allocation.validate_allocator(Some(env), &allocator)?;
  }
  let pointer = take_malloc_return_pointer(value)?;
  if !pointer.is_null() {
    if let Some(allocation) = allocation {
      let _ = allocation.take_pointer(Some(env), &allocator)?;
    }
    return Ok(Some(DynComAllocation::new(allocator, pointer)));
  }

  let (negative, size, lossless) = size.get_u64();
  if negative || !lossless {
    return Err(napi::Error::from_reason(
      "IMalloc reallocation size must be an unsigned integer",
    ));
  }
  if size == 0 {
    if let Some(allocation) = allocation {
      let _ = allocation.take_pointer(Some(env), &allocator)?;
    }
  }
  Ok(None)
}

#[napi(object)]
pub struct DynComSafeArrayBound {
  pub lower_bound: f64,
  pub length: f64,
}

native_class! {
  pub struct DynComSafeArray {
    owner: Storage<AutomationOwner<dynwinrt::com::SafeArrayValue>>,
  }
}

impl DynComSafeArray {
  fn new(value: dynwinrt::com::SafeArrayValue) -> Self {
    let inputs =
      super::com_input::InputBindings::capture(&dynwinrt::com::Value::SafeArray(value.clone()));
    Self {
      owner: AutomationOwner::new(
        value,
        inputs,
        AutomationRetention::default(),
        Some(LiveGuard::new(&COM_SAFE_ARRAYS)),
      ),
    }
  }

  fn with_retention(self, retention: AutomationRetention) -> Self {
    self.owner.set_retention(retention);
    self
  }

  fn value(&self) -> napi::Result<std::cell::Ref<'_, dynwinrt::com::SafeArrayValue>> {
    self.owner.value("SAFEARRAY")
  }

  fn create(
    env: Option<Env>,
    element_type: dynwinrt::com::SafeArrayElementType,
    values: Vec<dynwinrt::com::SafeArrayElementValue>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    let bounds = match bounds {
      Some(bounds) => bounds
        .into_iter()
        .map(|bound| {
          let lower_bound = checked_signed_number(
            bound.lower_bound,
            i32::MIN as i64,
            i32::MAX as i64,
            "SAFEARRAY lower bound",
          )? as i32;
          let length =
            checked_unsigned_number(bound.length, u32::MAX as u64, "SAFEARRAY bound length")?
              as u32;
          dynwinrt::com::SafeArrayBound::new(lower_bound, length)
            .map_err(|error| com_error_opt(env, error))
        })
        .collect::<napi::Result<Vec<_>>>()?,
      None => vec![dynwinrt::com::SafeArrayBound::new(
        0,
        u32::try_from(values.len())
          .map_err(|_| napi::Error::from_reason("SAFEARRAY length exceeds u32"))?,
      )
      .map_err(|error| com_error_opt(env, error))?],
    };
    dynwinrt::com::SafeArrayValue::new(element_type, bounds, values)
      .map(Self::new)
      .map_err(|error| com_error_opt(env, error))
  }

  fn i32_impl(
    env: Option<Env>,
    values: Vec<f64>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        checked_signed_number(value, i32::MIN as i64, i32::MAX as i64, "SAFEARRAY VT_I4")
          .map(|value| dynwinrt::com::SafeArrayElementValue::I32(value as i32))
      })
      .collect::<napi::Result<Vec<_>>>()?;
    Self::create(
      env,
      dynwinrt::com::SafeArrayElementType::I32,
      values,
      bounds,
    )
  }

  fn unknown_impl(
    env: Option<Env>,
    values: Vec<&DynWinRTValue>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    let _guard = admit_com_inputs(env, &values)?;
    let retention = AutomationRetention::interfaces(&values);
    let values = values
      .into_iter()
      .map(|value| {
        optional_com_object(Some(value), "SAFEARRAY VT_UNKNOWN")
          .map(dynwinrt::com::SafeArrayElementValue::Unknown)
      })
      .collect::<napi::Result<Vec<_>>>()?;
    Self::create(
      env,
      dynwinrt::com::SafeArrayElementType::Unknown,
      values,
      bounds,
    )
    .map(|array| array.with_retention(retention))
  }

  fn interface_impl(
    env: Option<Env>,
    iid: &WinGUID,
    values: Vec<&DynWinRTValue>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    let _guard = admit_com_inputs(env, &values)?;
    let retention = AutomationRetention::interfaces(&values);
    let values = values
      .into_iter()
      .map(|value| {
        optional_com_object(Some(value), "SAFEARRAY VT_UNKNOWN")
          .map(dynwinrt::com::SafeArrayElementValue::Unknown)
      })
      .collect::<napi::Result<Vec<_>>>()?;
    let bounds = match bounds {
      Some(bounds) => bounds
        .into_iter()
        .map(|bound| {
          let lower_bound = checked_signed_number(
            bound.lower_bound,
            i32::MIN as i64,
            i32::MAX as i64,
            "SAFEARRAY lower bound",
          )? as i32;
          let length =
            checked_unsigned_number(bound.length, u32::MAX as u64, "SAFEARRAY bound length")?
              as u32;
          dynwinrt::com::SafeArrayBound::new(lower_bound, length)
            .map_err(|error| com_error_opt(env, error))
        })
        .collect::<napi::Result<Vec<_>>>()?,
      None => vec![dynwinrt::com::SafeArrayBound::new(
        0,
        u32::try_from(values.len())
          .map_err(|_| napi::Error::from_reason("SAFEARRAY length exceeds u32"))?,
      )
      .map_err(|error| com_error_opt(env, error))?],
    };
    dynwinrt::com::SafeArrayValue::new_interface(iid.0, bounds, values)
      .map(|array| Self::new(array).with_retention(retention))
      .map_err(|error| com_error_opt(env, error))
  }

  #[cfg(test)]
  fn i32(values: Vec<f64>, bounds: Option<Vec<DynComSafeArrayBound>>) -> napi::Result<Self> {
    Self::i32_impl(None, values, bounds)
  }

  #[cfg(test)]
  fn unknown(
    values: Vec<&DynWinRTValue>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    Self::unknown_impl(None, values, bounds)
  }

  #[cfg(test)]
  fn interface(
    iid: &WinGUID,
    values: Vec<&DynWinRTValue>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    Self::interface_impl(None, iid, values, bounds)
  }

  #[cfg(test)]
  fn to_numbers(&self) -> napi::Result<Vec<f64>> {
    self
      .value()?
      .elements()
      .map_err(com_error)?
      .into_iter()
      .map(|value| match value {
        dynwinrt::com::SafeArrayElementValue::I8(value) => Ok(f64::from(value)),
        dynwinrt::com::SafeArrayElementValue::U8(value) => Ok(f64::from(value)),
        dynwinrt::com::SafeArrayElementValue::I16(value) => Ok(f64::from(value)),
        dynwinrt::com::SafeArrayElementValue::U16(value) => Ok(f64::from(value)),
        dynwinrt::com::SafeArrayElementValue::I32(value) => Ok(f64::from(value)),
        dynwinrt::com::SafeArrayElementValue::U32(value) => Ok(f64::from(value)),
        dynwinrt::com::SafeArrayElementValue::F32(value) => Ok(f64::from(value)),
        dynwinrt::com::SafeArrayElementValue::F64(value) => Ok(value),
        _ => Err(napi::Error::from_reason(
          "SAFEARRAY element type is not number-sized",
        )),
      })
      .collect()
  }

  #[cfg(test)]
  fn variant(
    values: Vec<&DynComVariant>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    Self::variant_impl(None, values, bounds)
  }

  fn variant_impl(
    env: Option<Env>,
    values: Vec<&DynComVariant>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    let retention = AutomationRetention::variants(&values);
    let values = values
      .into_iter()
      .map(|value| {
        value
          .value()
          .map(|v| v.clone())
          .map(dynwinrt::com::SafeArrayElementValue::Variant)
      })
      .collect::<napi::Result<Vec<_>>>()?;
    Self::create(
      env,
      dynwinrt::com::SafeArrayElementType::Variant,
      values,
      bounds,
    )
    .map(|array| array.with_retention(retention))
  }

  #[cfg(test)]
  fn to_strings(&self) -> napi::Result<Vec<String>> {
    self
      .value()?
      .elements()
      .map_err(com_error)?
      .into_iter()
      .map(|value| match value {
        dynwinrt::com::SafeArrayElementValue::Bstr(value) => Ok(value),
        _ => Err(napi::Error::from_reason(
          "SAFEARRAY element type is not VT_BSTR",
        )),
      })
      .collect()
  }

  #[cfg(test)]
  fn to_interfaces(&self) -> napi::Result<Vec<Option<DynWinRTValue>>> {
    self
      .value()?
      .elements()
      .map_err(com_error)?
      .into_iter()
      .enumerate()
      .map(|(index, value)| match value {
        dynwinrt::com::SafeArrayElementValue::Unknown(value)
        | dynwinrt::com::SafeArrayElementValue::Dispatch(value) => value
          .map(|v| {
            apartment_bound_com_object_opt(
              None,
              v,
              self.owner.retention().element(index).pin.clone(),
            )
          })
          .transpose(),
        _ => Err(napi::Error::from_reason(
          "SAFEARRAY element type is not VT_UNKNOWN or VT_DISPATCH",
        )),
      })
      .collect()
  }
}

#[napi]
impl DynComSafeArray {
  #[napi]
  pub fn i8(
    env: Env,
    values: Vec<f64>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        checked_signed_number(value, i8::MIN as i64, i8::MAX as i64, "SAFEARRAY VT_I1")
          .map(|value| dynwinrt::com::SafeArrayElementValue::I8(value as i8))
      })
      .collect::<napi::Result<Vec<_>>>()?;
    Self::create(
      Some(env),
      dynwinrt::com::SafeArrayElementType::I8,
      values,
      bounds,
    )
  }

  #[napi]
  pub fn u8(
    env: Env,
    values: Vec<f64>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        checked_unsigned_number(value, u8::MAX as u64, "SAFEARRAY VT_UI1")
          .map(|value| dynwinrt::com::SafeArrayElementValue::U8(value as u8))
      })
      .collect::<napi::Result<Vec<_>>>()?;
    Self::create(
      Some(env),
      dynwinrt::com::SafeArrayElementType::U8,
      values,
      bounds,
    )
  }

  #[napi]
  pub fn i16(
    env: Env,
    values: Vec<f64>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        checked_signed_number(value, i16::MIN as i64, i16::MAX as i64, "SAFEARRAY VT_I2")
          .map(|value| dynwinrt::com::SafeArrayElementValue::I16(value as i16))
      })
      .collect::<napi::Result<Vec<_>>>()?;
    Self::create(
      Some(env),
      dynwinrt::com::SafeArrayElementType::I16,
      values,
      bounds,
    )
  }

  #[napi]
  pub fn u16(
    env: Env,
    values: Vec<f64>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        checked_unsigned_number(value, u16::MAX as u64, "SAFEARRAY VT_UI2")
          .map(|value| dynwinrt::com::SafeArrayElementValue::U16(value as u16))
      })
      .collect::<napi::Result<Vec<_>>>()?;
    Self::create(
      Some(env),
      dynwinrt::com::SafeArrayElementType::U16,
      values,
      bounds,
    )
  }

  #[napi(js_name = "i32")]
  pub fn i32_js(
    env: Env,
    values: Vec<f64>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    Self::i32_impl(Some(env), values, bounds)
  }

  #[napi]
  pub fn u32(
    env: Env,
    values: Vec<f64>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        checked_unsigned_number(value, u32::MAX as u64, "SAFEARRAY VT_UI4")
          .map(|value| dynwinrt::com::SafeArrayElementValue::U32(value as u32))
      })
      .collect::<napi::Result<Vec<_>>>()?;
    Self::create(
      Some(env),
      dynwinrt::com::SafeArrayElementType::U32,
      values,
      bounds,
    )
  }

  #[napi]
  pub fn i64(
    env: Env,
    values: Vec<BigInt>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        bigint_i64(value, "SAFEARRAY VT_I8").map(dynwinrt::com::SafeArrayElementValue::I64)
      })
      .collect::<napi::Result<Vec<_>>>()?;
    Self::create(
      Some(env),
      dynwinrt::com::SafeArrayElementType::I64,
      values,
      bounds,
    )
  }

  #[napi]
  pub fn u64(
    env: Env,
    values: Vec<BigInt>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        bigint_u64(value, "SAFEARRAY VT_UI8").map(dynwinrt::com::SafeArrayElementValue::U64)
      })
      .collect::<napi::Result<Vec<_>>>()?;
    Self::create(
      Some(env),
      dynwinrt::com::SafeArrayElementType::U64,
      values,
      bounds,
    )
  }

  #[napi]
  pub fn f32(
    env: Env,
    values: Vec<f64>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        crate::js_numbers::js_f32(value, "SAFEARRAY VT_R4")
          .map(dynwinrt::com::SafeArrayElementValue::F32)
      })
      .collect::<napi::Result<Vec<_>>>()?;
    Self::create(
      Some(env),
      dynwinrt::com::SafeArrayElementType::F32,
      values,
      bounds,
    )
  }

  #[napi]
  pub fn f64(
    env: Env,
    values: Vec<f64>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    Self::create(
      Some(env),
      dynwinrt::com::SafeArrayElementType::F64,
      values
        .into_iter()
        .map(dynwinrt::com::SafeArrayElementValue::F64)
        .collect(),
      bounds,
    )
  }

  #[napi]
  pub fn bool(
    env: Env,
    values: Vec<bool>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    Self::create(
      Some(env),
      dynwinrt::com::SafeArrayElementType::Bool,
      values
        .into_iter()
        .map(dynwinrt::com::SafeArrayElementValue::Bool)
        .collect(),
      bounds,
    )
  }

  #[napi]
  pub fn bstr(
    env: Env,
    values: Vec<String>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    Self::create(
      Some(env),
      dynwinrt::com::SafeArrayElementType::Bstr,
      values
        .into_iter()
        .map(dynwinrt::com::SafeArrayElementValue::Bstr)
        .collect(),
      bounds,
    )
  }

  #[napi(js_name = "unknown")]
  pub fn unknown_js(
    env: Env,
    values: Vec<&DynWinRTValue>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    Self::unknown_impl(Some(env), values, bounds)
  }

  #[napi(js_name = "interface")]
  pub fn interface_js(
    env: Env,
    iid: &WinGUID,
    values: Vec<&DynWinRTValue>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    Self::interface_impl(Some(env), iid, values, bounds)
  }

  #[napi]
  pub fn dispatch(
    env: Env,
    values: Vec<&DynWinRTValue>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    let _guard = admit_com_inputs(Some(env), &values)?;
    let retention = AutomationRetention::interfaces(&values);
    let values = values
      .into_iter()
      .map(|value| {
        optional_com_object(Some(value), "SAFEARRAY VT_DISPATCH").and_then(|value| {
          let value = value
            .map(|value| value.cast::<windows::Win32::System::Com::IDispatch>())
            .transpose()
            .map_err(|error| com_windows_error_opt(Some(env), error))?
            .map(|value| value.cast::<windows::core::IUnknown>())
            .transpose()
            .map_err(|error| com_windows_error_opt(Some(env), error))?;
          Ok(dynwinrt::com::SafeArrayElementValue::Dispatch(value))
        })
      })
      .collect::<napi::Result<Vec<_>>>()?;
    Self::create(
      Some(env),
      dynwinrt::com::SafeArrayElementType::Dispatch,
      values,
      bounds,
    )
    .map(|array| array.with_retention(retention))
  }

  #[napi(js_name = "variant")]
  pub fn variant_js(
    env: Env,
    values: Vec<&DynComVariant>,
    bounds: Option<Vec<DynComSafeArrayBound>>,
  ) -> napi::Result<Self> {
    Self::variant_impl(Some(env), values, bounds)
  }

  #[napi(getter)]
  pub fn element_type(&self) -> napi::Result<String> {
    Ok(safe_array_element_kind(self.value()?.element_type()).into())
  }

  #[napi(getter)]
  pub fn interface_iid(&self) -> napi::Result<Option<WinGUID>> {
    Ok(self.value()?.interface_iid().map(WinGUID))
  }

  #[napi(getter)]
  pub fn length(&self) -> napi::Result<BigInt> {
    Ok(BigInt::from(self.value()?.len() as u64))
  }

  #[napi(getter)]
  pub fn bounds(&self) -> napi::Result<Vec<DynComSafeArrayBound>> {
    Ok(
      self
        .value()?
        .bounds()
        .iter()
        .map(|bound| DynComSafeArrayBound {
          lower_bound: f64::from(bound.lower_bound()),
          length: f64::from(bound.length()),
        })
        .collect(),
    )
  }

  #[napi(js_name = "toNumbers")]
  pub fn to_numbers_js(&self, env: Env) -> napi::Result<Vec<f64>> {
    self
      .value()?
      .elements()
      .map_err(|error| com_error_in(env, error))?
      .into_iter()
      .map(|value| match value {
        dynwinrt::com::SafeArrayElementValue::I8(value) => Ok(f64::from(value)),
        dynwinrt::com::SafeArrayElementValue::U8(value) => Ok(f64::from(value)),
        dynwinrt::com::SafeArrayElementValue::I16(value) => Ok(f64::from(value)),
        dynwinrt::com::SafeArrayElementValue::U16(value) => Ok(f64::from(value)),
        dynwinrt::com::SafeArrayElementValue::I32(value) => Ok(f64::from(value)),
        dynwinrt::com::SafeArrayElementValue::U32(value) => Ok(f64::from(value)),
        dynwinrt::com::SafeArrayElementValue::F32(value) => Ok(f64::from(value)),
        dynwinrt::com::SafeArrayElementValue::F64(value) => Ok(value),
        _ => Err(napi::Error::from_reason(
          "SAFEARRAY element type is not number-sized",
        )),
      })
      .collect()
  }

  #[napi]
  pub fn to_bigints(&self, env: Env) -> napi::Result<Vec<BigInt>> {
    self
      .value()?
      .elements()
      .map_err(|error| com_error_in(env, error))?
      .into_iter()
      .map(|value| match value {
        dynwinrt::com::SafeArrayElementValue::I64(value) => Ok(BigInt::from(value)),
        dynwinrt::com::SafeArrayElementValue::U64(value) => Ok(BigInt::from(value)),
        _ => Err(napi::Error::from_reason(
          "SAFEARRAY element type is not a 64-bit integer",
        )),
      })
      .collect()
  }

  #[napi]
  pub fn to_bools(&self, env: Env) -> napi::Result<Vec<bool>> {
    self
      .value()?
      .elements()
      .map_err(|error| com_error_in(env, error))?
      .into_iter()
      .map(|value| match value {
        dynwinrt::com::SafeArrayElementValue::Bool(value) => Ok(value),
        _ => Err(napi::Error::from_reason(
          "SAFEARRAY element type is not VT_BOOL",
        )),
      })
      .collect()
  }

  #[napi(js_name = "toStrings")]
  pub fn to_strings_js(&self, env: Env) -> napi::Result<Vec<String>> {
    self
      .value()?
      .elements()
      .map_err(|error| com_error_in(env, error))?
      .into_iter()
      .map(|value| match value {
        dynwinrt::com::SafeArrayElementValue::Bstr(value) => Ok(value),
        _ => Err(napi::Error::from_reason(
          "SAFEARRAY element type is not VT_BSTR",
        )),
      })
      .collect()
  }

  #[napi(js_name = "toInterfaces")]
  pub fn to_interfaces_js(&self, env: Env) -> napi::Result<Vec<Option<DynWinRTValue>>> {
    self
      .value()?
      .elements()
      .map_err(|error| com_error_in(env, error))?
      .into_iter()
      .enumerate()
      .map(|(index, value)| match value {
        dynwinrt::com::SafeArrayElementValue::Unknown(value)
        | dynwinrt::com::SafeArrayElementValue::Dispatch(value) => value
          .map(|v| {
            apartment_bound_com_object_opt(
              Some(env),
              v,
              self.owner.retention().element(index).pin.clone(),
            )
          })
          .transpose(),
        _ => Err(napi::Error::from_reason(
          "SAFEARRAY element type is not VT_UNKNOWN or VT_DISPATCH",
        )),
      })
      .collect()
  }

  #[napi]
  pub fn to_variants(&self, env: Env) -> napi::Result<Vec<DynComVariant>> {
    self
      .value()?
      .elements()
      .map_err(|error| com_error_in(env, error))?
      .into_iter()
      .enumerate()
      .map(|(index, value)| match value {
        dynwinrt::com::SafeArrayElementValue::Variant(value) => Ok(
          DynComVariant::new(value).with_retention(self.owner.retention().element(index).clone()),
        ),
        _ => Err(napi::Error::from_reason(
          "SAFEARRAY element type is not VT_VARIANT",
        )),
      })
      .collect()
  }

  #[napi]
  pub fn release(&mut self) -> napi::Result<()> {
    self.owner.release()
  }

  #[napi]
  pub fn dispose(&mut self) -> napi::Result<()> {
    self.release()
  }
}

native_class! {
  pub struct DynComPropVariant {
    owner: Storage<AutomationOwner<dynwinrt::com::PropVariantValue>>,
  }
}

impl DynComPropVariant {
  fn new(value: dynwinrt::com::PropVariantValue) -> Self {
    Self {
      owner: AutomationOwner::new(
        value,
        super::com_input::InputBindings::deferred(),
        AutomationRetention::default(),
        Some(LiveGuard::new(&COM_VARIANTS)),
      ),
    }
  }

  fn value(&self) -> napi::Result<std::cell::Ref<'_, dynwinrt::com::PropVariantValue>> {
    self.owner.value("PROPVARIANT")
  }
}

#[napi]
impl DynComPropVariant {
  #[napi]
  pub fn empty() -> Self {
    Self::new(dynwinrt::com::PropVariantValue::empty())
  }

  #[napi(js_name = "null")]
  pub fn null_value() -> Self {
    Self::new(dynwinrt::com::PropVariantValue::null())
  }

  #[napi]
  pub fn i8(value: f64) -> napi::Result<Self> {
    checked_signed_number(value, i8::MIN as i64, i8::MAX as i64, "PROPVARIANT VT_I1")
      .map(|value| Self::new(dynwinrt::com::PropVariantValue::from_i8(value as i8)))
  }

  #[napi]
  pub fn u8(value: f64) -> napi::Result<Self> {
    checked_unsigned_number(value, u8::MAX as u64, "PROPVARIANT VT_UI1")
      .map(|value| Self::new(dynwinrt::com::PropVariantValue::from_u8(value as u8)))
  }

  #[napi]
  pub fn i16(value: f64) -> napi::Result<Self> {
    checked_signed_number(value, i16::MIN as i64, i16::MAX as i64, "PROPVARIANT VT_I2")
      .map(|value| Self::new(dynwinrt::com::PropVariantValue::from_i16(value as i16)))
  }

  #[napi]
  pub fn u16(value: f64) -> napi::Result<Self> {
    checked_unsigned_number(value, u16::MAX as u64, "PROPVARIANT VT_UI2")
      .map(|value| Self::new(dynwinrt::com::PropVariantValue::from_u16(value as u16)))
  }

  #[napi]
  pub fn i32(value: f64) -> napi::Result<Self> {
    checked_signed_number(value, i32::MIN as i64, i32::MAX as i64, "PROPVARIANT VT_I4")
      .map(|value| Self::new(dynwinrt::com::PropVariantValue::from_i32(value as i32)))
  }

  #[napi]
  pub fn u32(value: f64) -> napi::Result<Self> {
    checked_unsigned_number(value, u32::MAX as u64, "PROPVARIANT VT_UI4")
      .map(|value| Self::new(dynwinrt::com::PropVariantValue::from_u32(value as u32)))
  }

  #[napi]
  pub fn int(value: f64) -> napi::Result<Self> {
    checked_signed_number(
      value,
      i32::MIN as i64,
      i32::MAX as i64,
      "PROPVARIANT VT_INT",
    )
    .map(|value| Self::new(dynwinrt::com::PropVariantValue::from_int(value as i32)))
  }

  #[napi]
  pub fn uint(value: f64) -> napi::Result<Self> {
    checked_unsigned_number(value, u32::MAX as u64, "PROPVARIANT VT_UINT")
      .map(|value| Self::new(dynwinrt::com::PropVariantValue::from_uint(value as u32)))
  }

  #[napi]
  pub fn i64(value: BigInt) -> napi::Result<Self> {
    bigint_i64(value, "PROPVARIANT VT_I8")
      .map(dynwinrt::com::PropVariantValue::from_i64)
      .map(Self::new)
  }

  #[napi]
  pub fn u64(value: BigInt) -> napi::Result<Self> {
    bigint_u64(value, "PROPVARIANT VT_UI8")
      .map(dynwinrt::com::PropVariantValue::from_u64)
      .map(Self::new)
  }

  #[napi]
  pub fn f32(value: f64) -> napi::Result<Self> {
    crate::js_numbers::js_f32(value, "PROPVARIANT VT_R4")
      .map(dynwinrt::com::PropVariantValue::from_f32)
      .map(Self::new)
  }

  #[napi]
  pub fn f64(value: f64) -> Self {
    Self::new(dynwinrt::com::PropVariantValue::from_f64(value))
  }

  #[napi]
  pub fn bool(value: bool) -> Self {
    Self::new(dynwinrt::com::PropVariantValue::from_bool(value))
  }

  #[napi(js_name = "string")]
  pub fn string_js(env: Env, value: String) -> napi::Result<Self> {
    dynwinrt::com::PropVariantValue::from_string(&value)
      .map(Self::new)
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn guid(env: Env, value: &WinGUID) -> napi::Result<Self> {
    dynwinrt::com::PropVariantValue::from_guid(value.0)
      .map(Self::new)
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn filetime(value: BigInt) -> napi::Result<Self> {
    bigint_u64(value, "PROPVARIANT VT_FILETIME")
      .map(dynwinrt::com::PropVariantValue::from_filetime)
      .map(Self::new)
  }

  #[napi(js_name = "blob")]
  pub fn blob_js(
    env: Env,
    #[napi(ts_arg_type = "Buffer | Uint8Array")] value: Unknown,
  ) -> napi::Result<Self> {
    with_unshared_uint8_bytes(value, "DynComPropVariant.blob()", |bytes| {
      dynwinrt::com::PropVariantValue::from_blob(bytes)
        .map(Self::new)
        .map_err(|error| com_error_in(env, error))
    })
  }

  #[napi(js_name = "i8Vector")]
  pub fn i8_vector_js(env: Env, values: Vec<f64>) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        checked_signed_number(
          value,
          i8::MIN as i64,
          i8::MAX as i64,
          "PROPVARIANT VT_VECTOR|VT_I1",
        )
        .map(|value| value as i8)
      })
      .collect::<napi::Result<Vec<_>>>()?;
    propvariant_vector(Some(env), dynwinrt::com::PropVariantVector::I8(values))
  }

  #[napi]
  pub fn u8_vector(env: Env, values: Vec<f64>) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        checked_unsigned_number(value, u8::MAX as u64, "PROPVARIANT VT_VECTOR|VT_UI1")
          .map(|value| value as u8)
      })
      .collect::<napi::Result<Vec<_>>>()?;
    propvariant_vector(Some(env), dynwinrt::com::PropVariantVector::U8(values))
  }

  #[napi]
  pub fn i16_vector(env: Env, values: Vec<f64>) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        checked_signed_number(
          value,
          i16::MIN as i64,
          i16::MAX as i64,
          "PROPVARIANT VT_VECTOR|VT_I2",
        )
        .map(|value| value as i16)
      })
      .collect::<napi::Result<Vec<_>>>()?;
    propvariant_vector(Some(env), dynwinrt::com::PropVariantVector::I16(values))
  }

  #[napi]
  pub fn u16_vector(env: Env, values: Vec<f64>) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        checked_unsigned_number(value, u16::MAX as u64, "PROPVARIANT VT_VECTOR|VT_UI2")
          .map(|value| value as u16)
      })
      .collect::<napi::Result<Vec<_>>>()?;
    propvariant_vector(Some(env), dynwinrt::com::PropVariantVector::U16(values))
  }

  #[napi]
  pub fn i32_vector(env: Env, values: Vec<f64>) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        checked_signed_number(
          value,
          i32::MIN as i64,
          i32::MAX as i64,
          "PROPVARIANT VT_VECTOR|VT_I4",
        )
        .map(|value| value as i32)
      })
      .collect::<napi::Result<Vec<_>>>()?;
    propvariant_vector(Some(env), dynwinrt::com::PropVariantVector::I32(values))
  }

  #[napi]
  pub fn u32_vector(env: Env, values: Vec<f64>) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        checked_unsigned_number(value, u32::MAX as u64, "PROPVARIANT VT_VECTOR|VT_UI4")
          .map(|value| value as u32)
      })
      .collect::<napi::Result<Vec<_>>>()?;
    propvariant_vector(Some(env), dynwinrt::com::PropVariantVector::U32(values))
  }

  #[napi]
  pub fn i64_vector(env: Env, values: Vec<BigInt>) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| bigint_i64(value, "PROPVARIANT VT_VECTOR|VT_I8"))
      .collect::<napi::Result<Vec<_>>>()?;
    propvariant_vector(Some(env), dynwinrt::com::PropVariantVector::I64(values))
  }

  #[napi]
  pub fn u64_vector(env: Env, values: Vec<BigInt>) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| bigint_u64(value, "PROPVARIANT VT_VECTOR|VT_UI8"))
      .collect::<napi::Result<Vec<_>>>()?;
    propvariant_vector(Some(env), dynwinrt::com::PropVariantVector::U64(values))
  }

  #[napi]
  pub fn f32_vector(env: Env, values: Vec<f64>) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| crate::js_numbers::js_f32(value, "PROPVARIANT VT_VECTOR|VT_R4"))
      .collect::<napi::Result<Vec<_>>>()?;
    propvariant_vector(Some(env), dynwinrt::com::PropVariantVector::F32(values))
  }

  #[napi]
  pub fn f64_vector(env: Env, values: Vec<f64>) -> napi::Result<Self> {
    propvariant_vector(Some(env), dynwinrt::com::PropVariantVector::F64(values))
  }

  #[napi]
  pub fn bool_vector(env: Env, values: Vec<bool>) -> napi::Result<Self> {
    propvariant_vector(Some(env), dynwinrt::com::PropVariantVector::Bool(values))
  }

  #[napi(js_name = "stringVector")]
  pub fn string_vector_js(env: Env, values: Vec<String>) -> napi::Result<Self> {
    propvariant_vector(Some(env), dynwinrt::com::PropVariantVector::String(values))
  }

  #[napi]
  pub fn guid_vector(env: Env, values: Vec<&WinGUID>) -> napi::Result<Self> {
    propvariant_vector(
      Some(env),
      dynwinrt::com::PropVariantVector::Guid(values.into_iter().map(|value| value.0).collect()),
    )
  }

  #[napi]
  pub fn filetime_vector(env: Env, values: Vec<BigInt>) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| bigint_u64(value, "PROPVARIANT VT_VECTOR|VT_FILETIME"))
      .collect::<napi::Result<Vec<_>>>()?;
    propvariant_vector(
      Some(env),
      dynwinrt::com::PropVariantVector::FileTime(values),
    )
  }

  #[napi(getter)]
  pub fn vartype(&self) -> napi::Result<u32> {
    Ok(u32::from(self.value()?.vartype()))
  }

  #[napi(getter, js_name = "kind")]
  pub fn kind_js(&self, env: Env) -> napi::Result<String> {
    Ok(
      propvariant_kind(
        self
          .value()?
          .propvariant_type()
          .map_err(|error| com_error_in(env, error))?,
      )
      .into(),
    )
  }

  #[napi]
  pub fn to_number(&self, env: Env) -> napi::Result<f64> {
    match self
      .value()?
      .data()
      .map_err(|error| com_error_in(env, error))?
    {
      dynwinrt::com::PropVariantData::I8(value) => Ok(f64::from(value)),
      dynwinrt::com::PropVariantData::U8(value) => Ok(f64::from(value)),
      dynwinrt::com::PropVariantData::I16(value) => Ok(f64::from(value)),
      dynwinrt::com::PropVariantData::U16(value) => Ok(f64::from(value)),
      dynwinrt::com::PropVariantData::I32(value) | dynwinrt::com::PropVariantData::Int(value) => {
        Ok(f64::from(value))
      }
      dynwinrt::com::PropVariantData::U32(value) | dynwinrt::com::PropVariantData::UInt(value) => {
        Ok(f64::from(value))
      }
      dynwinrt::com::PropVariantData::F32(value) => Ok(f64::from(value)),
      dynwinrt::com::PropVariantData::F64(value) => Ok(value),
      _ => Err(napi::Error::from_reason(
        "PROPVARIANT does not contain a number-sized scalar",
      )),
    }
  }

  #[napi]
  pub fn to_bigint(&self, env: Env) -> napi::Result<BigInt> {
    match self
      .value()?
      .data()
      .map_err(|error| com_error_in(env, error))?
    {
      dynwinrt::com::PropVariantData::I64(value) => Ok(BigInt::from(value)),
      dynwinrt::com::PropVariantData::U64(value)
      | dynwinrt::com::PropVariantData::FileTime(value) => Ok(BigInt::from(value)),
      _ => Err(napi::Error::from_reason(
        "PROPVARIANT does not contain a 64-bit integer or FILETIME",
      )),
    }
  }

  #[napi]
  pub fn to_bool(&self, env: Env) -> napi::Result<bool> {
    match self
      .value()?
      .data()
      .map_err(|error| com_error_in(env, error))?
    {
      dynwinrt::com::PropVariantData::Bool(value) => Ok(value),
      _ => Err(napi::Error::from_reason(
        "PROPVARIANT does not contain VT_BOOL",
      )),
    }
  }

  #[napi(js_name = "toStringValue")]
  pub fn to_string_value(&self, env: Env) -> napi::Result<String> {
    match self
      .value()?
      .data()
      .map_err(|error| com_error_in(env, error))?
    {
      dynwinrt::com::PropVariantData::String(value) => Ok(value),
      _ => Err(napi::Error::from_reason(
        "PROPVARIANT does not contain VT_LPWSTR",
      )),
    }
  }

  #[napi]
  pub fn to_guid_string(&self, env: Env) -> napi::Result<String> {
    match self
      .value()?
      .data()
      .map_err(|error| com_error_in(env, error))?
    {
      dynwinrt::com::PropVariantData::Guid(value) => Ok(format!("{value:?}")),
      _ => Err(napi::Error::from_reason(
        "PROPVARIANT does not contain VT_CLSID",
      )),
    }
  }

  #[napi(js_name = "toBlob")]
  pub fn to_blob_js(&self, env: Env) -> napi::Result<Buffer> {
    match self
      .value()?
      .data()
      .map_err(|error| com_error_in(env, error))?
    {
      dynwinrt::com::PropVariantData::Blob(value) => Ok(Buffer::from(value)),
      _ => Err(napi::Error::from_reason(
        "PROPVARIANT does not contain VT_BLOB",
      )),
    }
  }

  #[napi(js_name = "toNumbers")]
  pub fn to_numbers_js(&self, env: Env) -> napi::Result<Vec<f64>> {
    match self
      .value()?
      .data()
      .map_err(|error| com_error_in(env, error))?
    {
      dynwinrt::com::PropVariantData::Vector(value) => propvariant_vector_numbers(value),
      _ => Err(napi::Error::from_reason(
        "PROPVARIANT does not contain a numeric vector",
      )),
    }
  }

  #[napi]
  pub fn to_bigints(&self, env: Env) -> napi::Result<Vec<BigInt>> {
    match self
      .value()?
      .data()
      .map_err(|error| com_error_in(env, error))?
    {
      dynwinrt::com::PropVariantData::Vector(dynwinrt::com::PropVariantVector::I64(values)) => {
        Ok(values.into_iter().map(BigInt::from).collect())
      }
      dynwinrt::com::PropVariantData::Vector(dynwinrt::com::PropVariantVector::U64(values))
      | dynwinrt::com::PropVariantData::Vector(dynwinrt::com::PropVariantVector::FileTime(
        values,
      )) => Ok(values.into_iter().map(BigInt::from).collect()),
      _ => Err(napi::Error::from_reason(
        "PROPVARIANT does not contain a 64-bit integer or FILETIME vector",
      )),
    }
  }

  #[napi]
  pub fn to_bools(&self, env: Env) -> napi::Result<Vec<bool>> {
    match self
      .value()?
      .data()
      .map_err(|error| com_error_in(env, error))?
    {
      dynwinrt::com::PropVariantData::Vector(dynwinrt::com::PropVariantVector::Bool(values)) => {
        Ok(values)
      }
      _ => Err(napi::Error::from_reason(
        "PROPVARIANT does not contain a VT_BOOL vector",
      )),
    }
  }

  #[napi(js_name = "toStrings")]
  pub fn to_strings_js(&self, env: Env) -> napi::Result<Vec<String>> {
    match self
      .value()?
      .data()
      .map_err(|error| com_error_in(env, error))?
    {
      dynwinrt::com::PropVariantData::Vector(dynwinrt::com::PropVariantVector::String(values)) => {
        Ok(values)
      }
      _ => Err(napi::Error::from_reason(
        "PROPVARIANT does not contain a VT_LPWSTR vector",
      )),
    }
  }

  #[napi]
  pub fn to_guid_strings(&self, env: Env) -> napi::Result<Vec<String>> {
    self.to_guids(env).map(|values| {
      values
        .into_iter()
        .map(|value| format!("{:?}", value.0))
        .collect()
    })
  }

  #[napi]
  pub fn to_guids(&self, env: Env) -> napi::Result<Vec<WinGUID>> {
    match self
      .value()?
      .data()
      .map_err(|error| com_error_in(env, error))?
    {
      dynwinrt::com::PropVariantData::Vector(dynwinrt::com::PropVariantVector::Guid(values)) => {
        Ok(values.into_iter().map(WinGUID).collect())
      }
      _ => Err(napi::Error::from_reason(
        "PROPVARIANT does not contain a VT_CLSID vector",
      )),
    }
  }

  #[napi]
  pub fn release(&mut self) -> napi::Result<()> {
    self.owner.release()
  }

  #[napi]
  pub fn dispose(&mut self) -> napi::Result<()> {
    self.release()
  }
}

#[cfg(test)]
impl DynComPropVariant {
  fn string(value: String) -> napi::Result<Self> {
    dynwinrt::com::PropVariantValue::from_string(&value)
      .map(Self::new)
      .map_err(com_error)
  }

  fn blob(value: Buffer) -> napi::Result<Self> {
    dynwinrt::com::PropVariantValue::from_blob(&value)
      .map(Self::new)
      .map_err(com_error)
  }

  fn i8_vector(values: Vec<f64>) -> napi::Result<Self> {
    let values = values
      .into_iter()
      .map(|value| {
        checked_signed_number(
          value,
          i8::MIN as i64,
          i8::MAX as i64,
          "PROPVARIANT VT_VECTOR|VT_I1",
        )
        .map(|value| value as i8)
      })
      .collect::<napi::Result<Vec<_>>>()?;
    propvariant_vector(None, dynwinrt::com::PropVariantVector::I8(values))
  }

  fn string_vector(values: Vec<String>) -> napi::Result<Self> {
    propvariant_vector(None, dynwinrt::com::PropVariantVector::String(values))
  }

  fn to_blob(&self) -> napi::Result<Buffer> {
    match self.value()?.data().map_err(com_error)? {
      dynwinrt::com::PropVariantData::Blob(value) => Ok(Buffer::from(value)),
      _ => Err(napi::Error::from_reason(
        "PROPVARIANT does not contain VT_BLOB",
      )),
    }
  }

  fn kind(&self) -> napi::Result<String> {
    Ok(propvariant_kind(self.value()?.propvariant_type().map_err(com_error)?).into())
  }

  fn to_numbers(&self) -> napi::Result<Vec<f64>> {
    match self.value()?.data().map_err(com_error)? {
      dynwinrt::com::PropVariantData::Vector(value) => propvariant_vector_numbers(value),
      _ => Err(napi::Error::from_reason(
        "PROPVARIANT does not contain a numeric vector",
      )),
    }
  }

  fn to_strings(&self) -> napi::Result<Vec<String>> {
    match self.value()?.data().map_err(com_error)? {
      dynwinrt::com::PropVariantData::Vector(dynwinrt::com::PropVariantVector::String(values)) => {
        Ok(values)
      }
      _ => Err(napi::Error::from_reason(
        "PROPVARIANT does not contain a VT_LPWSTR vector",
      )),
    }
  }
}

fn propvariant_vector(
  env: Option<Env>,
  value: dynwinrt::com::PropVariantVector,
) -> napi::Result<DynComPropVariant> {
  dynwinrt::com::PropVariantValue::from_vector(value)
    .map(DynComPropVariant::new)
    .map_err(|error| com_error_opt(env, error))
}

fn propvariant_vector_numbers(value: dynwinrt::com::PropVariantVector) -> napi::Result<Vec<f64>> {
  Ok(match value {
    dynwinrt::com::PropVariantVector::I8(values) => values.into_iter().map(f64::from).collect(),
    dynwinrt::com::PropVariantVector::U8(values) => values.into_iter().map(f64::from).collect(),
    dynwinrt::com::PropVariantVector::I16(values) => values.into_iter().map(f64::from).collect(),
    dynwinrt::com::PropVariantVector::U16(values) => values.into_iter().map(f64::from).collect(),
    dynwinrt::com::PropVariantVector::I32(values) => values.into_iter().map(f64::from).collect(),
    dynwinrt::com::PropVariantVector::U32(values) => values.into_iter().map(f64::from).collect(),
    dynwinrt::com::PropVariantVector::F32(values) => values.into_iter().map(f64::from).collect(),
    dynwinrt::com::PropVariantVector::F64(values) => values,
    _ => {
      return Err(napi::Error::from_reason(
        "PROPVARIANT vector element type is not number-sized",
      ));
    }
  })
}

fn propvariant_kind(typ: dynwinrt::com::PropVariantType) -> &'static str {
  match typ {
    dynwinrt::com::PropVariantType::Empty => "empty",
    dynwinrt::com::PropVariantType::Null => "null",
    dynwinrt::com::PropVariantType::I8 => "i8",
    dynwinrt::com::PropVariantType::U8 => "u8",
    dynwinrt::com::PropVariantType::I16 => "i16",
    dynwinrt::com::PropVariantType::U16 => "u16",
    dynwinrt::com::PropVariantType::I32 => "i32",
    dynwinrt::com::PropVariantType::U32 => "u32",
    dynwinrt::com::PropVariantType::I64 => "i64",
    dynwinrt::com::PropVariantType::U64 => "u64",
    dynwinrt::com::PropVariantType::Int => "int",
    dynwinrt::com::PropVariantType::UInt => "uint",
    dynwinrt::com::PropVariantType::F32 => "f32",
    dynwinrt::com::PropVariantType::F64 => "f64",
    dynwinrt::com::PropVariantType::Bool => "bool",
    dynwinrt::com::PropVariantType::String => "string",
    dynwinrt::com::PropVariantType::Guid => "guid",
    dynwinrt::com::PropVariantType::FileTime => "filetime",
    dynwinrt::com::PropVariantType::Blob => "blob",
    dynwinrt::com::PropVariantType::Vector(_) => "vector",
  }
}

thread_local! {
  static MANUAL_COM_APARTMENT_DEPTH: Cell<usize> = const { Cell::new(0) };
}

pub(crate) fn manual_apartment_depth() -> usize {
  MANUAL_COM_APARTMENT_DEPTH.get()
}

/// Initialize COM: `0` = single-threaded apartment (STA), `1` = multi-threaded apartment (MTA, default).
/// Unlike Win32 `COINIT_MULTITHREADED = 0`, zero selects STA. Balance each success with `coUninitialize()`.
/// Prefer `enterComApartment(COM_APARTMENT_MTA)` with `using` or `.dispose()` before thread or Worker exit.
#[napi]
pub fn initialize_com(env: Env, apartment_type: Option<f64>) -> napi::Result<()> {
  let (apartment_type, _) = parse_apartment_type(apartment_type)?;
  crate::initialization::ensure_not_leaving()?;
  dynwinrt::com::initialize_apartment(apartment_type).map_err(|error| com_error_in(env, error))?;
  crate::initialization::record_managed_apartment_enter();
  MANUAL_COM_APARTMENT_DEPTH.set(MANUAL_COM_APARTMENT_DEPTH.get() + 1);
  Ok(())
}

#[napi]
pub fn co_uninitialize(env: Env) -> napi::Result<()> {
  let depth = MANUAL_COM_APARTMENT_DEPTH.get();
  let uninit = || dynwinrt::com::co_uninitialize().map_err(|error| com_error_in(env, error));
  if depth == 0 {
    return uninit();
  }
  crate::initialization::leave_managed_apartment_with("coUninitialize()", uninit)?;
  MANUAL_COM_APARTMENT_DEPTH.set(depth - 1);
  Ok(())
}

#[napi]
pub fn get_running_object_table(env: Env) -> napi::Result<DynWinRTValue> {
  bind_com_result(Some(env), dynwinrt::com::get_running_object_table())
}

/// Bind a trusted display name. Binding can activate a COM server.
#[napi]
pub fn co_get_object(
  env: Env,
  display_name: String,
  #[napi(ts_arg_type = "WinGuid | string")] iid: Unknown,
) -> napi::Result<DynWinRTValue> {
  let iid = if iid.get_type()? == napi::ValueType::String {
    WinGUID::parse(unsafe { String::from_napi_value(env.raw(), iid.raw()) }?)?.0
  } else {
    unsafe { crate::native_class_ref::with_ref::<WinGUID, _>(env.raw(), iid.raw(), |g| Ok(g.0)) }?
  };
  bind_com_result(Some(env), dynwinrt::com::co_get_object(&display_name, iid))
}

#[napi]
pub fn get_error_info(env: Env) -> napi::Result<Option<DynWinRTValue>> {
  get_error_info_impl(Some(env))
}

native_class! {
  /// Explicitly disposable Classic COM apartment lease entered via `enterComApartment()`.
  ///
  /// Call `dispose()` (or use `using apt = enterComApartment(...)`) on the creating
  /// thread to balance `CoInitializeEx` with `CoUninitialize`. Disposal is explicit
  /// (not GC-driven), matching `DynWinRtApartment`.
  pub struct DynComApartment {
    apartment_type: i32,
    owner_thread: ThreadId,
    lease: Option<dynwinrt::com::ExplicitComApartment>,
  }
}

#[napi]
impl DynComApartment {
  #[napi(getter)]
  pub fn apartment_type(&self) -> i32 {
    self.apartment_type
  }

  #[napi(getter)]
  pub fn disposed(&self) -> bool {
    self
      .lease
      .as_ref()
      .is_none_or(dynwinrt::com::ExplicitComApartment::is_disposed)
  }

  #[napi]
  pub fn dispose(&mut self, env: Env) -> napi::Result<()> {
    self.dispose_with(|error| com_error_in(env, error))
  }
}

impl DynComApartment {
  fn dispose_with(
    &mut self,
    map_error: impl FnOnce(dynwinrt::Error) -> napi::Error,
  ) -> napi::Result<()> {
    let Some(lease) = &mut self.lease else {
      return Ok(());
    };
    if std::thread::current().id() != self.owner_thread {
      return lease.dispose().map_err(map_error);
    }
    if lease.is_disposed() {
      return Ok(());
    }
    crate::initialization::leave_managed_apartment_with("DynComApartment.dispose()", || {
      lease.dispose().map_err(map_error)
    })
  }
}

/// Enter COM: `0` = single-threaded apartment (STA), `1` = multi-threaded apartment (MTA, default).
/// Unlike Win32 `COINIT_MULTITHREADED = 0`, zero selects STA. Prefer this lease over manual
/// initialization and use `using` or `.dispose()` on the creating thread before thread or Worker exit.
#[napi]
pub fn enter_com_apartment<'env>(
  env: &'env Env,
  apartment_type: Option<f64>,
) -> napi::Result<ClassInstance<'env, DynComApartment>> {
  let (kind, normalized) = parse_apartment_type(apartment_type)?;
  crate::initialization::ensure_not_leaving()?;
  let apartment = DynComApartment {
    apartment_type: normalized,
    owner_thread: std::thread::current().id(),
    lease: None,
  };
  let mut instance = apartment.into_instance(env)?;
  crate::attach_symbol_dispose(*env, instance.as_object(env).raw())?;

  // Symbol lookup can run JS. Acquire only after all fallible JS setup succeeds.
  crate::initialization::ensure_not_leaving()?;
  let lease = dynwinrt::com::enter_com_apartment(kind)
    .map_err(|error| com_error_in(*env, error))?
    .into_explicit();
  instance.lease = Some(lease);
  crate::initialization::record_managed_apartment_enter();
  Ok(instance)
}

#[napi]
impl DynComNativeStruct {
  #[napi(getter)]
  pub fn name(&self) -> String {
    self.layout.name().to_owned()
  }

  #[napi(getter)]
  pub fn length(&self) -> u32 {
    self.layout.size() as u32
  }

  #[napi(getter)]
  pub fn byte_size(&self) -> u32 {
    self.layout.size() as u32
  }

  #[napi(getter)]
  pub fn alignment(&self) -> u32 {
    self.layout.alignment() as u32
  }

  #[napi(getter)]
  pub fn field_count(&self) -> u32 {
    self.layout.fields().len() as u32
  }

  #[napi(getter)]
  pub fn field_names(&self) -> Vec<String> {
    self
      .layout
      .fields()
      .iter()
      .map(|f| f.name().to_owned())
      .collect()
  }

  #[napi(getter)]
  pub fn released(&self) -> bool {
    self.view_released.load(Ordering::Acquire) || self.buffer.is_released()
  }

  #[napi(getter)]
  pub fn bytes(&self) -> napi::Result<Buffer> {
    Ok(Buffer::from(self.snapshot_bytes()?))
  }

  #[napi]
  pub fn get_field<'env>(
    &self,
    env: Env,
    #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
  ) -> napi::Result<Unknown<'env>> {
    let spec = pod_resolve_struct_field(&self.layout, field)?;
    let snapshot = self.snapshot_bytes()?;
    pod_read_field_value(env, Some(&self.buffer), self.base_offset, spec, &snapshot)
  }

  #[napi]
  pub fn get_nested_struct_view(
    &self,
    #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
  ) -> napi::Result<DynComNativeStruct> {
    self.buffer.ensure_owner_thread("getNestedStructView()")?;
    self.ensure_alive()?;
    let spec = pod_resolve_struct_field(&self.layout, field)?;
    if spec.count() != 1 {
      return Err(napi::Error::from_reason(format!(
        "getNestedStructView() requires a single nested struct field, got fixed array `{}`[{}]",
        spec.name(),
        spec.count()
      )));
    }
    let dynwinrt::com::NativeStructFieldType::Struct(nested_layout) = spec.field_type() else {
      return Err(napi::Error::from_reason(format!(
        "getNestedStructView() requires a nested struct field, got `{}`",
        spec.name()
      )));
    };
    let nested_offset = self
      .base_offset
      .checked_add(spec.offset())
      .ok_or_else(|| napi::Error::from_reason("Nested struct byte offset overflow"))?;
    let nested_end = nested_offset
      .checked_add(nested_layout.size())
      .ok_or_else(|| napi::Error::from_reason("Nested struct byte range overflow"))?;
    {
      let guard = self
        .buffer
        .bytes
        .lock()
        .map_err(|_| napi::Error::from_reason("Native POD buffer state is poisoned"))?;
      let storage = guard.as_ref().ok_or_else(|| {
        napi::Error::from_reason(format!(
          "Native struct `{}` has been released",
          self.layout.name()
        ))
      })?;
      self.buffer.ensure_readable("view")?;
      if nested_end > storage.len() {
        return Err(napi::Error::from_reason(format!(
          "Nested struct `{}` range [{nested_offset}..{nested_end}) exceeds backing buffer size {}",
          nested_layout.name(),
          storage.len()
        )));
      }
    }
    Ok(DynComNativeStruct::subview(
      Arc::clone(&self.buffer),
      Arc::clone(nested_layout),
      nested_offset,
    ))
  }

  #[napi]
  pub fn set_field(
    &self,
    #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
    value: Unknown<'_>,
  ) -> napi::Result<()> {
    self.buffer.ensure_owner_thread("setField()")?;
    self.ensure_alive()?;
    let spec = pod_resolve_struct_field(&self.layout, field)?;
    // Stage and validate all JS conversions outside the mutex so reentrant
    // getters or overlapping sub-view copies never deadlock.
    let staged = pod_stage_field_value(spec, value.value().env, value.value().value)?;
    let write_start = self
      .base_offset
      .checked_add(spec.offset())
      .ok_or_else(|| napi::Error::from_reason("Native struct field offset overflow"))?;
    let write_end = write_start
      .checked_add(staged.len())
      .ok_or_else(|| napi::Error::from_reason("Native struct field end overflow"))?;
    let struct_end = self
      .base_offset
      .checked_add(self.layout.size())
      .ok_or_else(|| napi::Error::from_reason("Native struct range overflow"))?;
    let mut guard = self
      .buffer
      .bytes
      .lock()
      .map_err(|_| napi::Error::from_reason("Native POD buffer state is poisoned"))?;
    if self.view_released.load(Ordering::Acquire) {
      return Err(napi::Error::from_reason(format!(
        "Native struct `{}` has been released",
        self.layout.name()
      )));
    }
    let storage = guard.as_mut().ok_or_else(|| {
      napi::Error::from_reason(format!(
        "Native struct `{}` has been released",
        self.layout.name()
      ))
    })?;
    self.buffer.ensure_writable("write")?;
    if struct_end > storage.len() || write_end > struct_end {
      return Err(napi::Error::from_reason(format!(
        "Native struct `{}` field write [{write_start}..{write_end}) exceeds backing buffer",
        self.layout.name()
      )));
    }
    self.validate_size_fields_for_write(
      spec.offset(),
      &staged,
      &storage[self.base_offset..struct_end],
    )?;
    storage[write_start..write_end].copy_from_slice(&staged);
    Ok(())
  }

  #[napi]
  pub fn read_utf16_field(
    &self,
    #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
  ) -> napi::Result<String> {
    let spec = pod_resolve_struct_field(&self.layout, field)?;
    if !matches!(
      spec.field_type(),
      dynwinrt::com::NativeStructFieldType::Scalar(dynwinrt::com::NativeStructScalar::U16)
    ) {
      return Err(napi::Error::from_reason(format!(
        "readUtf16Field() requires a u16 field, got `{}`",
        spec.name()
      )));
    }
    let snapshot = self.snapshot_bytes()?;
    let count = spec.count() as usize;
    let slice = &snapshot[spec.offset()..spec.offset() + count * 2];
    let mut units = Vec::with_capacity(count);
    for chunk in slice.chunks_exact(2) {
      let unit = u16::from_ne_bytes([chunk[0], chunk[1]]);
      if unit == 0 {
        break;
      }
      units.push(unit);
    }
    String::from_utf16(&units)
      .map_err(|_| napi::Error::from_reason("UTF-16 field contains invalid surrogate data"))
  }

  #[napi]
  pub fn write_utf16_field(
    &self,
    #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
    text: String,
  ) -> napi::Result<()> {
    self.buffer.ensure_owner_thread("writeUtf16Field()")?;
    self.ensure_alive()?;
    let spec = pod_resolve_struct_field(&self.layout, field)?;
    if !matches!(
      spec.field_type(),
      dynwinrt::com::NativeStructFieldType::Scalar(dynwinrt::com::NativeStructScalar::U16)
    ) {
      return Err(napi::Error::from_reason(format!(
        "writeUtf16Field() requires a u16 field, got `{}`",
        spec.name()
      )));
    }
    if text.contains('\0') {
      return Err(napi::Error::from_reason(
        "writeUtf16Field() text must not contain embedded NUL characters",
      ));
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let capacity = spec.count() as usize;
    if units.len() >= capacity {
      return Err(napi::Error::from_reason(format!(
        "Text of {} UTF-16 code units does not fit in `{}`[{capacity}] with NUL terminator",
        units.len(),
        spec.name()
      )));
    }
    let write_start = self.base_offset + spec.offset();
    let write_end = write_start + capacity * 2;
    let mut guard = self
      .buffer
      .bytes
      .lock()
      .map_err(|_| napi::Error::from_reason("Native POD buffer state is poisoned"))?;
    if self.view_released.load(Ordering::Acquire) {
      return Err(napi::Error::from_reason(format!(
        "Native struct `{}` has been released",
        self.layout.name()
      )));
    }
    let storage = guard.as_mut().ok_or_else(|| {
      napi::Error::from_reason(format!(
        "Native struct `{}` has been released",
        self.layout.name()
      ))
    })?;
    self.buffer.ensure_writable("write")?;
    let dst = &mut storage[write_start..write_end];
    dst.fill(0);
    for (i, unit) in units.into_iter().enumerate() {
      dst[i * 2..i * 2 + 2].copy_from_slice(&unit.to_ne_bytes());
    }
    Ok(())
  }

  #[napi]
  pub fn read_ansi_field(
    &self,
    #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
  ) -> napi::Result<String> {
    let spec = pod_resolve_struct_field(&self.layout, field)?;
    if !matches!(
      spec.field_type(),
      dynwinrt::com::NativeStructFieldType::Scalar(
        dynwinrt::com::NativeStructScalar::U8 | dynwinrt::com::NativeStructScalar::I8
      )
    ) {
      return Err(napi::Error::from_reason(format!(
        "readAnsiField() requires a u8/i8 field, got `{}`",
        spec.name()
      )));
    }
    let snapshot = self.snapshot_bytes()?;
    let count = spec.count() as usize;
    let slice = &snapshot[spec.offset()..spec.offset() + count];
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    std::str::from_utf8(&slice[..end])
      .map(str::to_owned)
      .map_err(|_| napi::Error::from_reason("ANSI field does not contain valid UTF-8/ASCII"))
  }

  #[napi]
  pub fn write_ansi_field(
    &self,
    #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
    text: String,
  ) -> napi::Result<()> {
    self.buffer.ensure_owner_thread("writeAnsiField()")?;
    self.ensure_alive()?;
    let spec = pod_resolve_struct_field(&self.layout, field)?;
    if !matches!(
      spec.field_type(),
      dynwinrt::com::NativeStructFieldType::Scalar(
        dynwinrt::com::NativeStructScalar::U8 | dynwinrt::com::NativeStructScalar::I8
      )
    ) {
      return Err(napi::Error::from_reason(format!(
        "writeAnsiField() requires a u8/i8 field, got `{}`",
        spec.name()
      )));
    }
    if text.contains('\0') {
      return Err(napi::Error::from_reason(
        "writeAnsiField() text must not contain embedded NUL characters",
      ));
    }
    if !text.is_ascii() {
      return Err(napi::Error::from_reason(
        "writeAnsiField() currently accepts ASCII text only",
      ));
    }
    let capacity = spec.count() as usize;
    if text.len() >= capacity {
      return Err(napi::Error::from_reason(format!(
        "Text of {} bytes does not fit in `{}`[{capacity}] with NUL terminator",
        text.len(),
        spec.name()
      )));
    }
    let write_start = self.base_offset + spec.offset();
    let write_end = write_start + capacity;
    let mut guard = self
      .buffer
      .bytes
      .lock()
      .map_err(|_| napi::Error::from_reason("Native POD buffer state is poisoned"))?;
    if self.view_released.load(Ordering::Acquire) {
      return Err(napi::Error::from_reason(format!(
        "Native struct `{}` has been released",
        self.layout.name()
      )));
    }
    let storage = guard.as_mut().ok_or_else(|| {
      napi::Error::from_reason(format!(
        "Native struct `{}` has been released",
        self.layout.name()
      ))
    })?;
    self.buffer.ensure_writable("write")?;
    let dst = &mut storage[write_start..write_end];
    dst.fill(0);
    dst[..text.len()].copy_from_slice(text.as_bytes());
    Ok(())
  }

  #[napi]
  pub fn clone(&self, env: Env) -> napi::Result<DynComNativeStruct> {
    let bytes = self.snapshot_bytes_validated(Some(env))?;
    Ok(DynComNativeStruct::from_owned(
      Arc::clone(&self.layout),
      self.descriptor.clone(),
      bytes,
    ))
  }

  #[napi]
  pub fn release(&self) -> napi::Result<()> {
    self.buffer.ensure_owner_thread("release()")?;
    if self.owns_buffer {
      self.buffer.release_owned(self.layout.name())?;
      self.view_released.store(true, Ordering::Release);
    } else {
      // Sub-views detach only themselves without destroying the parent buffer.
      self.view_released.store(true, Ordering::Release);
    }
    Ok(())
  }

  #[napi]
  pub fn dispose(&self) -> napi::Result<()> {
    self.release()
  }
}

#[napi]
impl DynCom {
  #[napi]
  pub fn get_running_object_table(env: Env) -> napi::Result<DynWinRTValue> {
    get_running_object_table(env)
  }

  #[napi]
  pub fn co_get_object(
    env: Env,
    display_name: String,
    #[napi(ts_arg_type = "WinGuid | string")] iid: Unknown,
  ) -> napi::Result<DynWinRTValue> {
    co_get_object(env, display_name, iid)
  }

  /// Initialize COM: `0` = single-threaded apartment (STA), `1` = multi-threaded apartment (MTA, default).
  /// Unlike Win32 `COINIT_MULTITHREADED = 0`, zero selects STA. Balance each success with `coUninitialize()`.
  /// Prefer `enterComApartment(COM_APARTMENT_MTA)` with `using` or `.dispose()` before thread or Worker exit.
  #[napi]
  pub fn initialize(env: Env, apartment_type: Option<f64>) -> napi::Result<()> {
    initialize_com(env, apartment_type)
  }

  #[napi(js_name = "createIUnknownSink")]
  pub fn create_iunknown_sink(
    env: Env,
    interface: &DynComInterface,
    #[napi(
      ts_arg_type = "(vtableIndex: number, ...args: DynWinRtValue[]) => number | [number, ...DynWinRtValue[]]"
    )]
    callback: Function<'static, Vec<DynWinRTValue>, ()>,
  ) -> napi::Result<DynWinRTValue> {
    self::create_iunknown_sink(env, interface, callback)
  }

  #[napi(js_name = "createComObject")]
  pub fn create_com_object(
    env: Env,
    interfaces: Vec<&DynComInterface>,
    #[napi(
      ts_arg_type = "(interfaceIid: string, vtableIndex: number, ...args: DynWinRtValue[]) => number | [number, ...DynWinRtValue[]]"
    )]
    callback: Function<'static, Vec<DynWinRTValue>, ()>,
  ) -> napi::Result<DynWinRTValue> {
    create_com_object_value(env, interfaces, callback, true)
  }

  #[napi(js_name = "createIUnknownSinkHandle")]
  pub fn create_iunknown_sink_handle<'env>(
    env: &'env Env,
    interface: &DynComInterface,
    #[napi(
      ts_arg_type = "(vtableIndex: number, ...args: DynWinRtValue[]) => number | [number, ...DynWinRtValue[]]"
    )]
    callback: Function<'static, Vec<DynWinRTValue>, ()>,
  ) -> napi::Result<ClassInstance<'env, DynComSink>> {
    let (value, control, id) = create_com_object_core(*env, vec![interface], callback, false)?;
    let sink = DynComSink {
      env_key: env.raw() as usize,
      id,
      owner_thread: std::thread::current().id(),
      object: value,
      control: control.clone(),
    };
    let mut instance = match sink.into_instance(env) {
      Ok(instance) => instance,
      Err(error) => {
        control.disconnect();
        forget_com_sink(env.raw() as usize, id);
        return Err(error);
      }
    };
    if let Err(error) = crate::attach_symbol_dispose(*env, instance.as_object(env).raw()) {
      let _ = instance.dispose();
      return Err(error);
    }
    Ok(instance)
  }

  #[napi(js_name = "createComObjectHandle")]
  pub fn create_com_object_handle<'env>(
    env: &'env Env,
    interfaces: Vec<&DynComInterface>,
    #[napi(
      ts_arg_type = "(interfaceIid: string, vtableIndex: number, ...args: DynWinRtValue[]) => number | [number, ...DynWinRtValue[]]"
    )]
    callback: Function<'static, Vec<DynWinRTValue>, ()>,
  ) -> napi::Result<ClassInstance<'env, DynComSink>> {
    let (value, control, id) = create_com_object_core(*env, interfaces, callback, true)?;
    let sink = DynComSink {
      env_key: env.raw() as usize,
      id,
      owner_thread: std::thread::current().id(),
      object: value,
      control: control.clone(),
    };
    let mut instance = match sink.into_instance(env) {
      Ok(instance) => instance,
      Err(error) => {
        control.disconnect();
        forget_com_sink(env.raw() as usize, id);
        return Err(error);
      }
    };
    if let Err(error) = crate::attach_symbol_dispose(*env, instance.as_object(env).raw()) {
      let _ = instance.dispose();
      return Err(error);
    }
    Ok(instance)
  }

  #[napi]
  pub fn disconnect_sink(value: &DynWinRTValue) -> napi::Result<()> {
    let control = value.com_sink_control().ok_or_else(|| {
      napi::Error::from_reason("disconnectSink() requires a COM sink created by dynwinrt")
    })?;
    control.disconnect();
    Ok(())
  }

  #[napi]
  pub fn take_sink_error(value: &DynWinRTValue) -> napi::Result<Option<String>> {
    let control = value.com_sink_control().ok_or_else(|| {
      napi::Error::from_reason("takeSinkError() requires a COM sink created by dynwinrt")
    })?;
    Ok(control.take_error())
  }

  #[napi(js_name = "registerIUnknownInterface")]
  pub fn register_iunknown_interface(name: String, iid: &WinGUID) -> DynComInterface {
    DynComInterface(dynwinrt::com::register_interface(
      &TABLE,
      &name,
      iid.0,
      dynwinrt::com::InterfaceBase::IUnknown,
    ))
  }

  #[napi(js_name = "registerIInspectableInterface")]
  pub fn register_iinspectable_interface(name: String, iid: &WinGUID) -> DynComInterface {
    DynComInterface(dynwinrt::com::register_interface(
      &TABLE,
      &name,
      iid.0,
      dynwinrt::com::InterfaceBase::IInspectable,
    ))
  }

  #[napi]
  pub fn bool_type() -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.bool_type()))
  }

  #[napi]
  pub fn i8_type() -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.i8_type()))
  }

  #[napi]
  pub fn u8_type() -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.u8_type()))
  }

  #[napi]
  pub fn i16_type() -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.i16_type()))
  }

  #[napi]
  pub fn u16_type() -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.u16_type()))
  }

  #[napi]
  pub fn i32_type() -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.i32_type()))
  }

  #[napi]
  pub fn u32_type() -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.u32_type()))
  }

  #[napi]
  pub fn i64_type() -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.i64_type()))
  }

  #[napi]
  pub fn u64_type() -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.u64_type()))
  }

  #[napi]
  pub fn isize_type() -> DynComType {
    #[cfg(target_pointer_width = "64")]
    {
      DynComType(dynwinrt::com::Type::winrt(TABLE.i64_type()))
    }
    #[cfg(target_pointer_width = "32")]
    {
      DynComType(dynwinrt::com::Type::winrt(TABLE.i32_type()))
    }
  }

  #[napi]
  pub fn usize_type() -> DynComType {
    #[cfg(target_pointer_width = "64")]
    {
      DynComType(dynwinrt::com::Type::winrt(TABLE.u64_type()))
    }
    #[cfg(target_pointer_width = "32")]
    {
      DynComType(dynwinrt::com::Type::winrt(TABLE.u32_type()))
    }
  }

  #[napi]
  pub fn f32_type() -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.f32_type()))
  }

  #[napi]
  pub fn f64_type() -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.f64_type()))
  }

  #[napi]
  pub fn char16_type() -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.char16_type()))
  }

  #[napi]
  pub fn guid_type() -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.guid_type()))
  }

  #[napi]
  pub fn hstring_type() -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.hstring()))
  }

  #[napi]
  pub fn hstring(value: String) -> DynWinRTValue {
    DynWinRTValue::classic(dynwinrt::WinRTValue::HString(windows::core::HSTRING::from(
      value,
    )))
  }

  #[napi]
  pub fn pointer_type() -> DynComType {
    DynComType(dynwinrt::com::Type::pointer())
  }

  #[napi]
  pub fn copy_callback_wide_string(value: &DynWinRTValue) -> napi::Result<Option<String>> {
    let pointer = callback_string_pointer(value)?;
    if pointer.is_null() {
      return Ok(None);
    }
    unsafe { windows::core::PCWSTR(pointer.cast()).to_string() }
      .map(Some)
      .map_err(|_| napi::Error::from_reason("COM callback string is not valid UTF-16"))
  }

  #[napi]
  pub fn copy_callback_ansi_string(value: &DynWinRTValue) -> napi::Result<Option<String>> {
    let pointer = callback_string_pointer(value)?;
    if pointer.is_null() {
      return Ok(None);
    }
    Ok(Some(
      unsafe { std::ffi::CStr::from_ptr(pointer.cast()) }
        .to_string_lossy()
        .into_owned(),
    ))
  }

  #[napi]
  pub fn copy_callback_guid(value: &DynWinRTValue) -> napi::Result<String> {
    let pointer = callback_string_pointer(value)?;
    if pointer.is_null() {
      return Err(napi::Error::from_reason(
        "COM callback GUID pointer is null",
      ));
    }
    let value = unsafe { pointer.cast::<windows::core::GUID>().read_unaligned() };
    Ok(format!("{value:?}"))
  }

  #[napi]
  pub fn copy_callback_bstr(value: &DynWinRTValue) -> napi::Result<Option<String>> {
    self::copy_callback_bstr(value)
  }

  #[napi]
  pub fn borrowed_handle_output_type() -> DynComType {
    DynComType(dynwinrt::com::Type::borrowed_handle_output())
  }

  #[napi]
  pub fn delete_object_handle_output_type() -> DynComType {
    DynComType(dynwinrt::com::Type::owned_handle_output(
      dynwinrt::com::OwnedHandleCleanup::DeleteObject,
    ))
  }

  #[napi]
  pub fn owned_com_pointer_type() -> DynComType {
    DynComType(dynwinrt::com::Type::owned_com_pointer())
  }

  #[napi]
  pub fn co_task_mem_pointer_type() -> DynComType {
    DynComType(dynwinrt::com::Type::co_task_mem_pointer())
  }

  #[napi]
  pub fn co_task_mem_wide_string_type() -> DynComType {
    DynComType(dynwinrt::com::Type::co_task_mem_wide_string())
  }

  #[napi]
  pub fn bstr_pointer_type() -> DynComType {
    DynComType(dynwinrt::com::Type::bstr_pointer())
  }

  #[napi]
  pub fn bstr_type() -> DynComType {
    DynComType(dynwinrt::com::Type::bstr())
  }

  #[napi]
  pub fn nullable_bstr_type() -> DynComType {
    DynComType(dynwinrt::com::Type::nullable_bstr())
  }

  #[napi]
  pub fn bstr(value: String) -> DynWinRTValue {
    DynWinRTValue::from_com_value(
      dynwinrt::com::Value::Bstr(dynwinrt::com::BstrValue::new(value)),
      dynwinrt::com::PointerOutputKind::None,
    )
  }

  #[napi]
  pub fn null_bstr() -> DynWinRTValue {
    DynWinRTValue::from_com_value(
      dynwinrt::com::Value::Bstr(dynwinrt::com::BstrValue::null()),
      dynwinrt::com::PointerOutputKind::None,
    )
  }

  #[napi]
  pub fn native_struct_type(descriptor: String) -> napi::Result<DynComType> {
    native_struct_layout(&descriptor)
      .and_then(|layout| {
        if layout.contains_union() {
          Err(napi::Error::from_reason(format!(
            "Semantic native struct `{}` contains a union; use @microsoft/dynwinrt/com/unsafe/raw",
            layout.name()
          )))
        } else {
          Ok(dynwinrt::com::Type::native_struct(layout))
        }
      })
      .map(DynComType)
  }

  #[napi]
  pub fn native_struct_pointer_type(
    descriptor: String,
    nullable: Option<bool>,
  ) -> napi::Result<DynComType> {
    native_struct_layout(&descriptor)
      .and_then(|layout| {
        if layout.contains_union() {
          return Err(napi::Error::from_reason(format!(
            "Semantic native struct `{}` contains a union; use @microsoft/dynwinrt/com/unsafe/raw",
            layout.name()
          )));
        }
        if nullable.unwrap_or(false) {
          Ok(dynwinrt::com::Type::nullable_native_struct_pointer(layout))
        } else {
          Ok(dynwinrt::com::Type::native_struct_pointer(layout))
        }
      })
      .map(DynComType)
  }

  #[napi]
  pub fn native_union_pointer_type(descriptor: String) -> napi::Result<DynComType> {
    semantic_native_union_layout(&descriptor)
      .map(dynwinrt::com::Type::native_union_pointer)
      .map(DynComType)
  }

  #[napi]
  pub fn variant_type() -> DynComType {
    DynComType(dynwinrt::com::Type::variant())
  }

  #[napi]
  pub fn variant_by_value_type() -> DynComType {
    DynComType(dynwinrt::com::Type::variant_by_value())
  }

  #[napi]
  pub fn safe_array_type(
    element_type: String,
    interface_iid: Option<&WinGUID>,
    nullable: Option<bool>,
  ) -> napi::Result<DynComType> {
    let element_type = safe_array_element_type_from_name(&element_type)?;
    match (interface_iid, nullable.unwrap_or(false)) {
      (Some(iid), false) if element_type == dynwinrt::com::SafeArrayElementType::Unknown => Ok(
        DynComType(dynwinrt::com::Type::typed_interface_safe_array(iid.0)),
      ),
      (Some(iid), true) if element_type == dynwinrt::com::SafeArrayElementType::Unknown => {
        Ok(DynComType(
          dynwinrt::com::Type::nullable_typed_interface_safe_array(iid.0),
        ))
      }
      (Some(_), _) => Err(napi::Error::from_reason(
        "Exact SAFEARRAY interface IID requires VT_UNKNOWN elements",
      )),
      (None, false) => Ok(DynComType(dynwinrt::com::Type::typed_safe_array(
        element_type,
      ))),
      (None, true) => Ok(DynComType(dynwinrt::com::Type::nullable_typed_safe_array(
        element_type,
      ))),
    }
  }

  #[napi]
  pub fn prop_variant_type() -> DynComType {
    DynComType(dynwinrt::com::Type::prop_variant())
  }

  #[napi]
  pub fn dispatch_params_type() -> DynComType {
    DynComType(dynwinrt::com::Type::dispatch_params())
  }

  #[napi]
  pub fn excep_info_type() -> DynComType {
    DynComType(dynwinrt::com::Type::excep_info())
  }

  #[napi]
  pub fn stat_stg_type() -> DynComType {
    DynComType(dynwinrt::com::Type::stat_stg())
  }

  #[napi]
  pub fn format_etc_type() -> DynComType {
    DynComType(dynwinrt::com::Type::format_etc())
  }

  #[napi]
  pub fn stg_medium_type() -> DynComType {
    DynComType(dynwinrt::com::Type::stg_medium())
  }

  #[napi]
  pub fn audio_format_type() -> DynComType {
    DynComType(dynwinrt::com::Type::audio_format())
  }

  #[napi]
  pub fn interface_type(iid: &WinGUID) -> DynComType {
    DynComType(dynwinrt::com::Type::winrt(TABLE.interface(iid.0)))
  }

  #[napi]
  pub fn bool_value(value: bool) -> DynWinRTValue {
    DynWinRTValue::classic(dynwinrt::WinRTValue::Bool(value))
  }

  #[napi]
  pub fn i8_value(value: f64) -> napi::Result<DynWinRTValue> {
    crate::js_numbers::js_i8(value, "i8Value")
      .map(|v| DynWinRTValue::classic(dynwinrt::WinRTValue::I8(v)))
  }

  #[napi]
  pub fn u8_value(value: f64) -> napi::Result<DynWinRTValue> {
    crate::js_numbers::js_u8(value, "u8Value")
      .map(|v| DynWinRTValue::classic(dynwinrt::WinRTValue::U8(v)))
  }

  #[napi]
  pub fn i16(value: f64) -> napi::Result<DynWinRTValue> {
    crate::js_numbers::js_i16(value, "i16")
      .map(|v| DynWinRTValue::classic(dynwinrt::WinRTValue::I16(v)))
  }

  #[napi]
  pub fn u16(value: f64) -> napi::Result<DynWinRTValue> {
    crate::js_numbers::js_u16(value, "u16")
      .map(|v| DynWinRTValue::classic(dynwinrt::WinRTValue::U16(v)))
  }

  #[napi]
  pub fn i32(value: f64) -> napi::Result<DynWinRTValue> {
    crate::js_numbers::js_i32(value, "i32")
      .map(|v| DynWinRTValue::classic(dynwinrt::WinRTValue::I32(v)))
  }

  #[napi]
  pub fn u32(value: f64) -> napi::Result<DynWinRTValue> {
    crate::js_numbers::js_u32(value, "u32")
      .map(|v| DynWinRTValue::classic(dynwinrt::WinRTValue::U32(v)))
  }

  #[napi]
  pub fn i64(value: BigInt) -> napi::Result<DynWinRTValue> {
    let (value, lossless) = value.get_i64();
    if !lossless {
      return Err(napi::Error::from_reason(
        "DynCom.i64(): value must fit in a signed 64-bit integer",
      ));
    }
    Ok(DynWinRTValue::classic(dynwinrt::WinRTValue::I64(value)))
  }

  #[napi]
  pub fn u64(value: BigInt) -> napi::Result<DynWinRTValue> {
    let (negative, value, lossless) = value.get_u64();
    if negative || !lossless {
      return Err(napi::Error::from_reason(
        "DynCom.u64(): value must fit in an unsigned 64-bit integer",
      ));
    }
    Ok(DynWinRTValue::classic(dynwinrt::WinRTValue::U64(value)))
  }

  #[napi]
  pub fn isize(value: BigInt) -> napi::Result<DynWinRTValue> {
    let (value, lossless) = value.get_i64();
    if !lossless {
      return Err(napi::Error::from_reason(
        "DynCom.isize(): value must fit in a pointer-sized signed integer",
      ));
    }
    #[cfg(target_pointer_width = "64")]
    {
      Ok(DynWinRTValue::classic(dynwinrt::WinRTValue::I64(value)))
    }
    #[cfg(target_pointer_width = "32")]
    {
      let value = i32::try_from(value).map_err(|_| {
        napi::Error::from_reason("DynCom.isize(): value must fit in a pointer-sized signed integer")
      })?;
      Ok(DynWinRTValue::classic(dynwinrt::WinRTValue::I32(value)))
    }
  }

  #[napi]
  pub fn usize(value: BigInt) -> napi::Result<DynWinRTValue> {
    let (negative, value, lossless) = value.get_u64();
    if negative || !lossless {
      return Err(napi::Error::from_reason(
        "DynCom.usize(): value must fit in a pointer-sized unsigned integer",
      ));
    }
    #[cfg(target_pointer_width = "64")]
    {
      Ok(DynWinRTValue::classic(dynwinrt::WinRTValue::U64(value)))
    }
    #[cfg(target_pointer_width = "32")]
    {
      let value = u32::try_from(value).map_err(|_| {
        napi::Error::from_reason(
          "DynCom.usize(): value must fit in a pointer-sized unsigned integer",
        )
      })?;
      Ok(DynWinRTValue::classic(dynwinrt::WinRTValue::U32(value)))
    }
  }

  #[napi]
  pub fn f32(value: f64) -> napi::Result<DynWinRTValue> {
    crate::js_numbers::js_f32(value, "f32")
      .map(|v| DynWinRTValue::classic(dynwinrt::WinRTValue::F32(v)))
  }

  #[napi]
  pub fn f64(value: f64) -> DynWinRTValue {
    DynWinRTValue::classic(dynwinrt::WinRTValue::F64(value))
  }

  #[napi]
  pub fn char16(value: f64) -> napi::Result<DynWinRTValue> {
    crate::js_numbers::js_u16(value, "DynCom.char16()")
      .map(|value| DynWinRTValue::classic(dynwinrt::WinRTValue::U16(value)))
  }

  #[napi]
  pub fn guid(value: &WinGUID) -> DynWinRTValue {
    DynWinRTValue::classic(dynwinrt::WinRTValue::Guid(value.0))
  }

  #[napi]
  pub fn co_create_instance(
    env: Env,
    clsid: String,
    iid: &WinGUID,
    clsctx: Option<f64>,
  ) -> napi::Result<DynWinRTValue> {
    co_create_instance_impl(Some(env), clsid, iid, clsctx)
  }

  #[napi]
  pub fn co_get_class_object(
    env: Env,
    clsid: String,
    iid: &WinGUID,
    clsctx: Option<f64>,
  ) -> napi::Result<DynWinRTValue> {
    co_get_class_object_impl(Some(env), clsid, iid, clsctx)
  }

  #[napi]
  pub fn co_get_malloc(env: Env) -> napi::Result<DynWinRTValue> {
    co_get_malloc_impl(Some(env))
  }

  #[napi]
  pub fn create_error_info(env: Env) -> napi::Result<DynWinRTValue> {
    create_error_info_impl(Some(env))
  }

  #[napi]
  pub fn set_error_info(
    env: Env,
    #[napi(ts_arg_type = "DynWinRtValue | null | undefined")] value: Option<&DynWinRTValue>,
  ) -> napi::Result<()> {
    set_error_info_impl(Some(env), value)
  }

  #[napi]
  pub fn get_error_info(env: Env) -> napi::Result<Option<DynWinRTValue>> {
    get_error_info_impl(Some(env))
  }

  #[napi]
  pub fn try_cast(
    env: Env,
    value: &DynWinRTValue,
    iid: &WinGUID,
  ) -> napi::Result<Option<DynWinRTValue>> {
    try_cast_impl(Some(env), value, iid)
  }

  #[napi]
  pub fn bind_com_object(env: Env, value: &DynWinRTValue) -> napi::Result<()> {
    value.bind_current_com_apartment_in(env)
  }

  #[napi]
  pub fn exact_null_pointer(
    #[napi(ts_arg_type = "null | undefined")] value: Unknown,
  ) -> napi::Result<DynWinRTValue> {
    self::exact_null_pointer(value)
  }

  #[napi]
  pub fn pointer(
    #[napi(ts_arg_type = "bigint | number | Buffer | Uint8Array | null | undefined")]
    value: Unknown,
  ) -> napi::Result<DynWinRTValue> {
    self::pointer(value)
  }

  #[napi]
  pub fn malloc_allocation_pointer(
    env: Env,
    allocator: &DynWinRTValue,
    allocation: Option<&DynComAllocation>,
  ) -> napi::Result<DynWinRTValue> {
    self::malloc_allocation_pointer(env, allocator, allocation)
  }

  #[napi]
  pub fn malloc_inspection_pointer(
    allocation: Option<&DynComAllocation>,
  ) -> napi::Result<DynWinRTValue> {
    self::malloc_inspection_pointer(allocation)
  }

  #[napi]
  pub fn take_malloc_allocation_pointer(
    env: Env,
    allocator: &DynWinRTValue,
    allocation: Option<&mut DynComAllocation>,
  ) -> napi::Result<DynWinRTValue> {
    self::take_malloc_allocation_pointer(env, allocator, allocation)
  }

  #[napi]
  pub fn take_malloc_allocation(
    env: Env,
    allocator: &DynWinRTValue,
    value: &DynWinRTValue,
  ) -> napi::Result<Option<DynComAllocation>> {
    self::take_malloc_allocation(env, allocator, value)
  }

  #[napi]
  pub fn finish_malloc_reallocation(
    env: Env,
    allocator: &DynWinRTValue,
    allocation: Option<&mut DynComAllocation>,
    size: BigInt,
    value: &DynWinRTValue,
  ) -> napi::Result<Option<DynComAllocation>> {
    self::finish_malloc_reallocation(env, allocator, allocation, size, value)
  }

  #[napi]
  pub fn safe_data_pointer(
    #[napi(ts_arg_type = "Buffer | Uint8Array | null | undefined")] value: Unknown,
    nullable: Option<bool>,
  ) -> napi::Result<DynWinRTValue> {
    self::safe_data_pointer(value, nullable.unwrap_or(false))
  }

  #[napi]
  pub fn safe_wide_string_pointer(
    #[napi(ts_arg_type = "string | Buffer | Uint8Array | null | undefined")] value: Unknown,
    nullable: Option<bool>,
  ) -> napi::Result<DynWinRTValue> {
    self::safe_wide_string_pointer(value, nullable.unwrap_or(false))
  }

  #[napi]
  pub fn safe_ansi_string_pointer(
    #[napi(ts_arg_type = "string | Buffer | Uint8Array | null | undefined")] value: Unknown,
    nullable: Option<bool>,
  ) -> napi::Result<DynWinRTValue> {
    self::safe_ansi_string_pointer(value, nullable.unwrap_or(false))
  }

  #[napi]
  pub fn null_buffer() -> DynWinRTValue {
    DynWinRTValue::from_com_value(
      dynwinrt::com::Value::Buffer(dynwinrt::com::ComBufferValue::null()),
      dynwinrt::com::PointerOutputKind::None,
    )
  }

  #[napi]
  pub fn null_string_array(wide: bool) -> DynWinRTValue {
    DynWinRTValue::from_com_value(
      dynwinrt::com::Value::Buffer(dynwinrt::com::ComBufferValue::null_string_array(if wide {
        dynwinrt::com::StringEncoding::Utf16
      } else {
        dynwinrt::com::StringEncoding::Ansi
      })),
      dynwinrt::com::PointerOutputKind::None,
    )
  }

  #[napi]
  pub fn null_native_struct_pointer() -> DynWinRTValue {
    DynWinRTValue::classic(dynwinrt::WinRTValue::Null)
  }

  #[napi]
  pub fn is_null_native_struct_pointer(value: &DynWinRTValue) -> bool {
    !value.has_native_struct() && value.winrt().is_null_object()
  }

  #[napi]
  pub fn null_com_value() -> DynWinRTValue {
    DynWinRTValue::classic(dynwinrt::WinRTValue::Null)
  }

  #[napi]
  pub fn buffer(
    env: Env,
    #[napi(ts_arg_type = "Buffer | ArrayBufferView")] value: Unknown,
  ) -> napi::Result<DynWinRTValue> {
    self::com_buffer(env, value)
  }

  #[napi(js_name = "wideStringArray")]
  pub fn wide_string_array_js(env: Env, values: Vec<String>) -> napi::Result<DynWinRTValue> {
    dynwinrt::com::ComBufferValue::string_array(values, dynwinrt::com::StringEncoding::Utf16)
      .map(|value| {
        DynWinRTValue::from_com_value(
          dynwinrt::com::Value::Buffer(value),
          dynwinrt::com::PointerOutputKind::None,
        )
      })
      .map_err(|error| com_error_in(env, error))
  }

  #[napi(js_name = "ansiStringArray")]
  pub fn ansi_string_array_js(env: Env, values: Vec<String>) -> napi::Result<DynWinRTValue> {
    dynwinrt::com::ComBufferValue::string_array(values, dynwinrt::com::StringEncoding::Ansi)
      .map(|value| {
        DynWinRTValue::from_com_value(
          dynwinrt::com::Value::Buffer(value),
          dynwinrt::com::PointerOutputKind::None,
        )
      })
      .map_err(|error| com_error_in(env, error))
  }

  #[napi(js_name = "interfaceArray")]
  pub fn interface_array_js(
    env: Env,
    iid: &WinGUID,
    values: Vec<&DynWinRTValue>,
  ) -> napi::Result<DynWinRTValue> {
    Self::interface_array_impl(Some(env), iid, values)
  }

  #[napi]
  pub fn bstr_array(values: Vec<String>) -> DynWinRTValue {
    DynWinRTValue::from_com_value(
      dynwinrt::com::Value::Buffer(dynwinrt::com::ComBufferValue::bstr_array(values)),
      dynwinrt::com::PointerOutputKind::None,
    )
  }

  #[napi(js_name = "variantArray")]
  pub fn variant_array_js(env: Env, values: Vec<&DynComVariant>) -> napi::Result<DynWinRTValue> {
    Self::variant_array_impl(Some(env), values)
  }

  #[napi(js_name = "callerOutputArray")]
  pub fn caller_output_array_js(
    env: Env,
    element_type: &DynComType,
    count: BigInt,
  ) -> napi::Result<DynWinRTValue> {
    let (negative, count, lossless) = count.get_u64();
    if negative || !lossless || count as usize as u64 != count {
      return Err(napi::Error::from_reason(
        "callerOutputArray(): count must fit in an unsigned pointer-sized integer",
      ));
    }
    dynwinrt::com::ComBufferValue::caller_output(&element_type.0, count as usize)
      .map(|value| {
        DynWinRTValue::from_com_value(
          dynwinrt::com::Value::Buffer(value),
          dynwinrt::com::PointerOutputKind::None,
        )
      })
      .map_err(|error| com_error_in(env, error))
  }

  #[napi(js_name = "enumeratorOutputArray")]
  pub fn enumerator_output_array_js(
    env: Env,
    element_type: &DynComType,
    count: BigInt,
  ) -> napi::Result<DynWinRTValue> {
    let (negative, count, lossless) = count.get_u64();
    if negative || !lossless || count as usize as u64 != count {
      return Err(napi::Error::from_reason(
        "enumeratorOutputArray(): count must fit in an unsigned pointer-sized integer",
      ));
    }
    dynwinrt::com::ComBufferValue::enumerator_output(&element_type.0, count as usize)
      .map(|value| {
        DynWinRTValue::from_com_value(
          dynwinrt::com::Value::Buffer(value),
          dynwinrt::com::PointerOutputKind::None,
        )
      })
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn take_buffer(env: Env, value: &DynWinRTValue) -> napi::Result<Buffer> {
    let (buffer, _retention) =
      take_retained_buffer(value, "Value is not an owned COM buffer result", |buffer| {
        !buffer.may_hold_com_interfaces()
      })?;
    let bytes = buffer
      .snapshot_bytes()
      .map_err(|error| com_error_in(env, error))?
      .ok_or_else(|| napi::Error::from_reason("Borrowed COM buffers cannot be consumed"))?;
    Ok(Buffer::from(bytes))
  }

  #[napi]
  pub fn take_i8_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<i8>> {
    Ok(
      take_array_bytes(Some(env), value, 1)?
        .into_iter()
        .map(|value| value as i8)
        .collect(),
    )
  }

  #[napi]
  pub fn take_u8_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<u8>> {
    take_array_bytes(Some(env), value, 1)
  }

  #[napi]
  pub fn take_i16_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<i16>> {
    Ok(
      take_array_bytes(Some(env), value, 2)?
        .chunks_exact(2)
        .map(|bytes| i16::from_ne_bytes(bytes.try_into().unwrap()))
        .collect(),
    )
  }

  #[napi]
  pub fn take_u16_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<u16>> {
    Ok(
      take_array_bytes(Some(env), value, 2)?
        .chunks_exact(2)
        .map(|bytes| u16::from_ne_bytes(bytes.try_into().unwrap()))
        .collect(),
    )
  }

  #[napi(js_name = "takeI32Array")]
  pub fn take_i32_array_js(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<i32>> {
    Ok(
      take_array_bytes(Some(env), value, 4)?
        .chunks_exact(4)
        .map(|bytes| i32::from_ne_bytes(bytes.try_into().unwrap()))
        .collect(),
    )
  }

  #[napi]
  pub fn take_u32_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<u32>> {
    Ok(
      take_array_bytes(Some(env), value, 4)?
        .chunks_exact(4)
        .map(|bytes| u32::from_ne_bytes(bytes.try_into().unwrap()))
        .collect(),
    )
  }

  #[napi]
  pub fn take_i64_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<BigInt>> {
    Ok(
      take_array_bytes(Some(env), value, 8)?
        .chunks_exact(8)
        .map(|bytes| BigInt::from(i64::from_ne_bytes(bytes.try_into().unwrap())))
        .collect(),
    )
  }

  #[napi]
  pub fn take_u64_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<BigInt>> {
    Ok(
      take_array_bytes(Some(env), value, 8)?
        .chunks_exact(8)
        .map(|bytes| BigInt::from(u64::from_ne_bytes(bytes.try_into().unwrap())))
        .collect(),
    )
  }

  #[napi]
  pub fn take_f32_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<f64>> {
    Ok(
      take_array_bytes(Some(env), value, 4)?
        .chunks_exact(4)
        .map(|bytes| f32::from_ne_bytes(bytes.try_into().unwrap()) as f64)
        .collect(),
    )
  }

  #[napi]
  pub fn take_f64_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<f64>> {
    Ok(
      take_array_bytes(Some(env), value, 8)?
        .chunks_exact(8)
        .map(|bytes| f64::from_ne_bytes(bytes.try_into().unwrap()))
        .collect(),
    )
  }

  #[napi]
  pub fn take_bool_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<bool>> {
    Ok(
      take_array_bytes(Some(env), value, 1)?
        .into_iter()
        .map(|value| value != 0)
        .collect(),
    )
  }

  #[napi(js_name = "takeGuidArray")]
  pub fn take_guid_array_js(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<String>> {
    Ok(
      take_array_bytes(Some(env), value, std::mem::size_of::<windows::core::GUID>())?
        .chunks_exact(std::mem::size_of::<windows::core::GUID>())
        .map(|bytes| {
          let guid =
            unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<windows::core::GUID>()) };
          format!("{guid:?}")
        })
        .collect(),
    )
  }

  #[napi]
  pub fn take_native_struct_array(
    env: Env,
    value: &DynWinRTValue,
    descriptor: String,
  ) -> napi::Result<Vec<DynComNativeStruct>> {
    let layout = native_struct_layout(&descriptor)?;
    value
      .inspect_com_buffer("Value is not an owned COM array result", |buffer| {
        buffer.validate_native_array_layout(&layout)
      })?
      .map_err(|error| com_error_in(env, error))?;
    Ok(
      take_array_bytes(Some(env), value, layout.size())?
        .chunks_exact(layout.size())
        .map(|bytes| {
          DynComNativeStruct::from_owned(Arc::clone(&layout), descriptor.clone(), bytes.to_vec())
        })
        .collect(),
    )
  }

  #[napi]
  pub fn take_com_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<DynWinRTValue>> {
    value.admit_com_input_in(env)?;
    let (buffer, retention) = take_retained_buffer(
      value,
      "Value is not a managed COM array result",
      dynwinrt::com::ComBufferValue::has_com_values,
    )?;
    let result = buffer
      .into_com_values()
      .map(|values| {
        values
          .into_iter()
          .enumerate()
          .map(|(index, value)| {
            method_output(
              dynwinrt::com::Value::WinRt(value),
              dynwinrt::com::PointerOutputKind::None,
              &retention.element(index).pin,
            )
          })
          .collect()
      })
      .map_err(|error| com_error_in(env, error));
    value.set_input_bindings(None);
    result
  }

  #[napi]
  pub fn take_bstr_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<String>> {
    let (buffer, _retention) =
      take_retained_buffer(value, "Value is not an owned BSTR array result", |buffer| {
        !buffer.may_hold_com_interfaces()
      })?;
    buffer
      .into_strings()
      .map_err(|error| com_error_in(env, error))
  }

  #[napi]
  pub fn take_co_task_mem_wide_string_array(
    env: Env,
    value: &DynWinRTValue,
  ) -> napi::Result<Vec<String>> {
    Self::take_bstr_array(env, value)
  }

  #[napi]
  pub fn take_variant_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<DynComVariant>> {
    value.admit_com_input_in(env)?;
    let (buffer, retention) = take_retained_buffer(
      value,
      "Value is not an owned VARIANT array result",
      dynwinrt::com::ComBufferValue::has_variants,
    )?;
    let result = buffer
      .into_variants()
      .map(|values| {
        values
          .into_iter()
          .enumerate()
          .map(|(index, value)| {
            DynComVariant::new(value).with_retention(retention.element(index).clone())
          })
          .collect()
      })
      .map_err(|error| com_error_in(env, error));
    value.set_input_bindings(None);
    result
  }

  #[napi]
  pub fn take_win32_bool_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<bool>> {
    Ok(
      take_array_bytes(Some(env), value, 4)?
        .chunks_exact(4)
        .map(|bytes| i32::from_ne_bytes(bytes.try_into().unwrap()) != 0)
        .collect(),
    )
  }

  #[napi]
  pub fn take_isize_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<BigInt>> {
    #[cfg(target_pointer_width = "64")]
    {
      Self::take_i64_array(env, value)
    }
    #[cfg(target_pointer_width = "32")]
    {
      Ok(
        Self::take_i32_array_js(env, value)?
          .into_iter()
          .map(|value| BigInt::from(i64::from(value)))
          .collect(),
      )
    }
  }

  #[napi]
  pub fn take_usize_array(env: Env, value: &DynWinRTValue) -> napi::Result<Vec<BigInt>> {
    #[cfg(target_pointer_width = "64")]
    {
      Self::take_u64_array(env, value)
    }
    #[cfg(target_pointer_width = "32")]
    {
      Ok(
        Self::take_u32_array(env, value)?
          .into_iter()
          .map(|value| BigInt::from(u64::from(value)))
          .collect(),
      )
    }
  }

  #[napi]
  pub fn buffer_count(value: &DynWinRTValue) -> napi::Result<BigInt> {
    value.inspect_com_buffer("Value is not a COM buffer result", |buffer| {
      BigInt::from(buffer.count() as u64)
    })
  }

  #[napi]
  pub fn buffer_element_count(
    env: Env,
    value: &DynWinRTValue,
    element_type: &DynComType,
  ) -> napi::Result<BigInt> {
    Self::buffer_element_count_impl(Some(env), value, element_type)
  }

  #[napi]
  pub fn buffer_allocation_length(value: BigInt) -> napi::Result<u32> {
    let (negative, value, lossless) = value.get_u64();
    if negative || !lossless || value > i32::MAX as u64 {
      return Err(napi::Error::from_reason(
        "COM buffer size exceeds the supported projected Buffer size",
      ));
    }
    Ok(value as u32)
  }

  #[napi]
  pub fn assert_native_struct_layout(
    env: Env,
    descriptor: String,
    #[napi(ts_arg_type = "DynComNativeStruct")] value: Unknown<'_>,
  ) -> napi::Result<()> {
    let expected = native_struct_layout(&descriptor)?;
    let actual = unsafe {
      crate::native_class_ref::with_ref::<DynComNativeStruct, _>(env.raw(), value.raw(), |native| {
        Ok(Arc::clone(&native.layout))
      })
    }
    .map_err(|_| {
      crate::winrt_error::throw_type_error(
        env,
        format!(
          "Expected a DynComNativeStruct for layout `{}`",
          expected.name()
        ),
      )
    })?;
    if Arc::ptr_eq(&actual, &expected) || actual == expected {
      return Ok(());
    }
    Err(crate::winrt_error::throw_type_error(
      env,
      format!(
        "Native struct layout mismatch: expected `{}`, received `{}`",
        expected.name(),
        actual.name()
      ),
    ))
  }

  #[napi]
  pub fn assert_native_struct_array_layout(
    env: Env,
    descriptor: String,
    #[napi(ts_arg_type = "DynComNativeStructArray")] value: Unknown<'_>,
  ) -> napi::Result<()> {
    let expected = native_struct_layout(&descriptor)?;
    let actual = unsafe {
      crate::native_class_ref::with_ref::<DynComNativeStructArray, _>(
        env.raw(),
        value.raw(),
        |native| Ok(Arc::clone(&native.layout)),
      )
    }
    .map_err(|_| {
      crate::winrt_error::throw_type_error(
        env,
        format!(
          "Expected a DynComNativeStructArray for layout `{}`",
          expected.name()
        ),
      )
    })?;
    if Arc::ptr_eq(&actual, &expected) || actual == expected {
      return Ok(());
    }
    Err(crate::winrt_error::throw_type_error(
      env,
      format!(
        "Native struct array layout mismatch: expected `{}`, received `{}`",
        expected.name(),
        actual.name()
      ),
    ))
  }

  #[napi]
  pub fn assert_native_union_layout(
    env: Env,
    descriptor: String,
    #[napi(ts_arg_type = "DynComNativeUnion")] value: Unknown<'_>,
  ) -> napi::Result<()> {
    let expected = semantic_native_union_layout(&descriptor)?;
    let actual = unsafe {
      crate::native_class_ref::with_ref::<DynComNativeUnion, _>(env.raw(), value.raw(), |native| {
        Ok(Arc::clone(&native.layout))
      })
    }
    .map_err(|_| {
      crate::winrt_error::throw_type_error(
        env,
        format!(
          "Expected a DynComNativeUnion for layout `{}`",
          expected.name()
        ),
      )
    })?;
    if Arc::ptr_eq(&actual, &expected) || actual == expected {
      return Ok(());
    }
    Err(crate::winrt_error::throw_type_error(
      env,
      format!(
        "Native union layout mismatch: expected `{}`, received `{}`",
        expected.name(),
        actual.name()
      ),
    ))
  }

  #[napi(js_name = "nativeStruct")]
  pub fn native_struct_js(
    env: Env,
    descriptor: String,
    value: &DynComNativeStruct,
  ) -> napi::Result<DynWinRTValue> {
    Self::native_struct_impl(Some(env), descriptor, value)
  }

  #[napi(js_name = "createNativeStruct")]
  pub fn create_native_struct_js(
    env: Env,
    descriptor: String,
    #[napi(ts_arg_type = "Buffer | Uint8Array | null | undefined")] bytes: Option<Unknown>,
  ) -> napi::Result<DynComNativeStruct> {
    let bytes = copy_optional_unshared_uint8_bytes(bytes, "DynCom.createNativeStruct()")?;
    Self::create_native_struct_bytes(Some(env), descriptor, bytes)
  }

  #[napi(js_name = "createNativeStructArray")]
  pub fn create_native_struct_array_js(
    env: Env,
    descriptor: String,
    #[napi(ts_arg_type = "number | Buffer | Uint8Array")] count_or_bytes: Unknown,
  ) -> napi::Result<DynComNativeStructArray> {
    let raw_env = count_or_bytes.value().env;
    let raw_val = count_or_bytes.value().value;
    let mut value_type = sys::ValueType::napi_undefined;
    napi::check_status!(
      unsafe { sys::napi_typeof(raw_env, raw_val, &mut value_type) },
      "Failed to inspect DynCom.createNativeStructArray() argument"
    )?;
    if value_type == sys::ValueType::napi_number {
      let mut num = 0.0;
      napi::check_status!(
        unsafe { sys::napi_get_value_double(raw_env, raw_val, &mut num) },
        "Failed to read DynCom.createNativeStructArray() count"
      )?;
      let count = crate::js_numbers::unsigned_size_number(
        num,
        "DynCom.createNativeStructArray() count must be a non-negative integer",
      )?;
      return Self::create_native_struct_array_count(Some(env), descriptor, count);
    }
    let bytes = copy_unshared_uint8_bytes(count_or_bytes, "DynCom.createNativeStructArray()")?;
    Self::create_native_struct_array_bytes(Some(env), descriptor, bytes)
  }

  #[napi(js_name = "nativeStructBuffer")]
  pub fn native_struct_buffer_js(
    env: Env,
    descriptor: String,
    value: &DynComNativeStructArray,
  ) -> napi::Result<DynWinRTValue> {
    Self::native_struct_buffer_impl(Some(env), descriptor, value)
  }

  #[napi]
  pub fn native_struct_bytes(
    descriptor: String,
    value: &DynWinRTValue,
  ) -> napi::Result<DynComNativeStruct> {
    let expected = native_struct_layout(&descriptor)?;
    let bytes = value.with_native_struct("Value is not a native COM struct", |value| {
      if value.layout() != &expected {
        return Err(napi::Error::from_reason(format!(
          "Native struct type mismatch: expected `{}`, received `{}`",
          expected.name(),
          value.layout().name()
        )));
      }
      Ok(value.bytes().to_vec())
    })??;
    Ok(DynComNativeStruct::from_owned(expected, descriptor, bytes))
  }

  #[napi(js_name = "createNativeUnion")]
  pub fn create_native_union_js(
    env: Env,
    descriptor: String,
    active_field: String,
    #[napi(ts_arg_type = "Buffer | Uint8Array | null | undefined")] bytes: Option<Unknown>,
  ) -> napi::Result<DynComNativeUnion> {
    let bytes = copy_optional_unshared_uint8_bytes(bytes, "DynCom.createNativeUnion()")?;
    Self::create_native_union_bytes(Some(env), descriptor, active_field, bytes)
  }

  #[napi]
  pub fn native_union(
    env: Env,
    descriptor: String,
    value: &DynComNativeUnion,
  ) -> napi::Result<DynWinRTValue> {
    let layout = semantic_native_union_layout(&descriptor)?;
    if value.layout != layout {
      return Err(napi::Error::from_reason(format!(
        "Native union type mismatch: expected `{}`, received `{}`",
        layout.name(),
        value.layout.name()
      )));
    }
    let core_value = value.to_core_value(env)?;
    Ok(DynWinRTValue::from_com_value(
      dynwinrt::com::Value::NativeUnion(core_value),
      dynwinrt::com::PointerOutputKind::None,
    ))
  }

  #[napi]
  pub fn variant(value: &DynComVariant) -> napi::Result<DynWinRTValue> {
    Ok(retained_com_value(
      dynwinrt::com::Value::Variant(value.value()?.clone()),
      value.owner.retention(),
    ))
  }

  #[napi]
  pub fn safe_array(value: &DynComSafeArray) -> napi::Result<DynWinRTValue> {
    Ok(retained_com_value(
      dynwinrt::com::Value::SafeArray(value.value()?.clone()),
      value.owner.retention(),
    ))
  }

  #[napi]
  pub fn prop_variant(value: &DynComPropVariant) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::from_com_value(
      dynwinrt::com::Value::PropVariant(value.value()?.clone()),
      dynwinrt::com::PointerOutputKind::None,
    ))
  }

  #[napi]
  pub fn dispatch_params(value: &DynComDispatchParams) -> napi::Result<DynWinRTValue> {
    Ok(retained_com_value(
      dynwinrt::com::Value::DispatchParams(value.value()?.clone()),
      value.owner.retention(),
    ))
  }

  #[napi]
  pub fn format_etc(value: &DynComFormatEtc) -> DynWinRTValue {
    DynWinRTValue::from_com_value(
      dynwinrt::com::Value::FormatEtc(value.value.clone()),
      dynwinrt::com::PointerOutputKind::None,
    )
  }

  #[napi]
  pub fn stg_medium(value: &DynComStgMedium) -> napi::Result<DynWinRTValue> {
    Ok(retained_com_value(
      dynwinrt::com::Value::StgMedium(value.value()?.clone()),
      value.owner.retention(),
    ))
  }

  #[napi]
  pub fn audio_format(value: &DynComAudioFormat) -> DynWinRTValue {
    DynWinRTValue::from_com_value(
      dynwinrt::com::Value::AudioFormat(value.value.clone()),
      dynwinrt::com::PointerOutputKind::None,
    )
  }

  #[napi]
  pub fn null_audio_format() -> DynWinRTValue {
    DynWinRTValue::from_com_value(
      dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null),
      dynwinrt::com::PointerOutputKind::None,
    )
  }

  #[napi(js_name = "takeVariant")]
  pub fn take_variant_js(env: Env, value: &DynWinRTValue) -> napi::Result<DynComVariant> {
    Self::take_variant_impl(Some(env), value)
  }

  #[napi(js_name = "takeSafeArray")]
  pub fn take_safe_array_js(env: Env, value: &DynWinRTValue) -> napi::Result<DynComSafeArray> {
    Self::take_safe_array_impl(Some(env), value)
  }

  #[napi]
  pub fn take_nullable_safe_array(
    env: Env,
    value: &DynWinRTValue,
  ) -> napi::Result<Option<DynComSafeArray>> {
    if !value.has_automation() && value.winrt().is_null_object() {
      return Ok(None);
    }
    Self::take_safe_array_js(env, value).map(Some)
  }

  #[napi]
  pub fn take_prop_variant(value: &DynWinRTValue) -> napi::Result<DynComPropVariant> {
    let result = value.take_automation_with(
      "Value is not a COM PROPVARIANT",
      crate::com_value::AutomationValue::take_prop_variant,
    )?;
    // The supported PROPVARIANT subset never holds interfaces.
    drop(value.take_output_subsystem());
    Ok(DynComPropVariant::new(result))
  }

  #[napi]
  pub fn take_excep_info(value: &DynWinRTValue) -> napi::Result<DynComExcepInfo> {
    let result = value.take_automation_with(
      "Value is not COM EXCEPINFO",
      crate::com_value::AutomationValue::take_excep_info,
    )?;
    Ok(DynComExcepInfo::new(result))
  }

  #[napi]
  pub fn take_stat_stg(value: &DynWinRTValue) -> napi::Result<DynComStatStg> {
    let result = value.take_automation_with(
      "Value is not COM STATSTG",
      crate::com_value::AutomationValue::take_stat_stg,
    )?;
    Ok(DynComStatStg::new(result))
  }

  #[napi]
  pub fn take_format_etc(value: &DynWinRTValue) -> napi::Result<DynComFormatEtc> {
    let result = value.take_automation_with(
      "Value is not COM FORMATETC",
      crate::com_value::AutomationValue::take_format_etc,
    )?;
    Ok(DynComFormatEtc { value: result })
  }

  #[napi]
  pub fn take_stg_medium(value: &DynWinRTValue) -> napi::Result<DynComStgMedium> {
    value.admit_com_input()?;
    let result = value.take_automation_with(
      "Value is not COM STGMEDIUM",
      crate::com_value::AutomationValue::take_stg_medium,
    )?;
    let result = DynComStgMedium::new(result, value.take_output_subsystem());
    value.set_input_bindings(None);
    Ok(result)
  }

  #[napi]
  pub fn take_audio_format(value: &DynWinRTValue) -> napi::Result<DynComAudioFormat> {
    let result = value.take_automation_with(
      "Value is not a COM WAVEFORMATEX",
      crate::com_value::AutomationValue::take_audio_format,
    )?;
    Ok(DynComAudioFormat { value: result })
  }

  #[napi]
  pub fn take_nullable_audio_format(
    value: &DynWinRTValue,
  ) -> napi::Result<Option<DynComAudioFormat>> {
    if !value.has_automation() && value.winrt().is_null_object() {
      return Ok(None);
    }
    Self::take_audio_format(value).map(Some)
  }

  #[napi]
  pub fn take_delete_object_handle(value: &DynWinRTValue) -> napi::Result<DynComOwnedHandle> {
    take_owned_handle(
      value,
      dynwinrt::com::OwnedHandleCleanup::DeleteObject,
      "DeleteObject-owned handle",
    )
  }

  #[napi]
  pub fn wide_string_pointer(
    #[napi(ts_arg_type = "string | bigint | number | Buffer | Uint8Array | null | undefined")]
    value: Unknown,
  ) -> napi::Result<DynWinRTValue> {
    self::wide_string_pointer(value)
  }

  #[napi]
  pub fn ansi_string_pointer(
    #[napi(ts_arg_type = "string | bigint | number | Buffer | Uint8Array | null | undefined")]
    value: Unknown,
  ) -> napi::Result<DynWinRTValue> {
    self::ansi_string_pointer(value)
  }

  #[napi]
  pub fn handle_value(
    #[napi(ts_arg_type = "bigint | number | Buffer | Uint8Array")] value: Unknown,
  ) -> napi::Result<BigInt> {
    self::handle_value(value)
  }

  #[napi]
  pub fn iid_pointer(value: &WinGUID) -> DynWinRTValue {
    self::iid_pointer(value)
  }

  #[napi]
  pub fn adopt_com_pointer(
    env: Env,
    value: &DynWinRTValue,
    iid: Option<&WinGUID>,
  ) -> napi::Result<DynWinRTValue> {
    self::adopt_com_pointer(env, value, iid)
  }

  #[napi]
  pub fn project_win_rt_async(
    env: Env,
    value: &DynWinRTValue,
    async_type: &DynWinRTType,
  ) -> napi::Result<DynWinRTValue> {
    self::project_winrt_async(env, value, async_type)
  }

  #[napi]
  pub fn adopt_co_task_mem_pointer(value: &DynWinRTValue) -> napi::Result<DynWinRTValue> {
    self::adopt_co_task_mem_pointer(value)
  }

  #[napi]
  pub fn as_pointer_bigint(value: &DynWinRTValue) -> napi::Result<BigInt> {
    self::as_pointer_bigint(value)
  }

  #[napi]
  pub fn to_number(value: &DynWinRTValue) -> napi::Result<f64> {
    value.to_number()
  }

  #[napi]
  pub fn to_bool(value: &DynWinRTValue) -> napi::Result<bool> {
    value.to_bool()
  }

  #[napi]
  pub fn to_f64(value: &DynWinRTValue) -> napi::Result<f64> {
    value.to_f64()
  }

  #[napi]
  pub fn to_guid_string(value: &DynWinRTValue) -> napi::Result<String> {
    value.to_guid().map(|guid| guid.to_string())
  }

  #[napi]
  pub fn take_co_task_mem_wide_string(value: &DynWinRTValue) -> napi::Result<String> {
    self::take_co_task_mem_wide_string(value)
  }

  #[napi]
  pub fn take_co_task_mem_ansi_string(value: &DynWinRTValue) -> napi::Result<String> {
    self::take_co_task_mem_ansi_string(value)
  }

  #[napi]
  pub fn take_bstr(value: &DynWinRTValue) -> napi::Result<String> {
    self::take_bstr(value)
  }

  #[napi]
  pub fn to_u32(value: &DynWinRTValue) -> napi::Result<u32> {
    match &*value.winrt() {
      dynwinrt::WinRTValue::U32(value) => Ok(*value),
      _ => Err(napi::Error::from_reason("Value is not a u32")),
    }
  }

  #[napi]
  pub fn to_i64_bigint(value: &DynWinRTValue) -> napi::Result<BigInt> {
    match &*value.winrt() {
      dynwinrt::WinRTValue::I64(value) => Ok(BigInt::from(*value)),
      _ => Err(napi::Error::from_reason("Value is not an i64")),
    }
  }

  #[napi]
  pub fn to_u64_bigint(value: &DynWinRTValue) -> napi::Result<BigInt> {
    match &*value.winrt() {
      dynwinrt::WinRTValue::U64(value) => Ok(BigInt::from(*value)),
      _ => Err(napi::Error::from_reason("Value is not a u64")),
    }
  }

  #[napi]
  pub fn to_isize_bigint(value: &DynWinRTValue) -> napi::Result<BigInt> {
    #[cfg(target_pointer_width = "64")]
    let result = match &*value.winrt() {
      dynwinrt::WinRTValue::I64(value) => Some(BigInt::from(*value)),
      _ => None,
    };
    #[cfg(target_pointer_width = "32")]
    let result = match &*value.winrt() {
      dynwinrt::WinRTValue::I32(value) => Some(BigInt::from(i64::from(*value))),
      _ => None,
    };
    result.ok_or_else(|| napi::Error::from_reason("Value is not a pointer-sized signed integer"))
  }

  #[napi]
  pub fn to_usize_bigint(value: &DynWinRTValue) -> napi::Result<BigInt> {
    #[cfg(target_pointer_width = "64")]
    let result = match &*value.winrt() {
      dynwinrt::WinRTValue::U64(value) => Some(BigInt::from(*value)),
      _ => None,
    };
    #[cfg(target_pointer_width = "32")]
    let result = match &*value.winrt() {
      dynwinrt::WinRTValue::U32(value) => Some(BigInt::from(u64::from(*value))),
      _ => None,
    };
    result.ok_or_else(|| napi::Error::from_reason("Value is not a pointer-sized unsigned integer"))
  }
}

#[cfg(feature = "test-hooks")]
#[napi]
impl DynCom {
  #[napi]
  pub fn create_test_hwnd(env: Env) -> napi::Result<BigInt> {
    self::create_test_hwnd(env)
  }
}

impl DynCom {
  fn native_struct_impl(
    env: Option<Env>,
    descriptor: String,
    value: &DynComNativeStruct,
  ) -> napi::Result<DynWinRTValue> {
    let layout = native_struct_layout(&descriptor)?;
    if value.layout != layout {
      return Err(napi::Error::from_reason(format!(
        "Native struct type mismatch: expected `{}`, received `{}`",
        layout.name(),
        value.layout.name()
      )));
    }
    let bytes = value.snapshot_bytes()?;
    let value = dynwinrt::com::NativeStructValue::new(layout, bytes)
      .map_err(|error| com_error_opt(env, error))?;
    Ok(DynWinRTValue::from_com_value(
      dynwinrt::com::Value::NativeStruct(value),
      dynwinrt::com::PointerOutputKind::None,
    ))
  }

  fn create_native_struct_bytes(
    env: Option<Env>,
    descriptor: String,
    bytes: Option<Vec<u8>>,
  ) -> napi::Result<DynComNativeStruct> {
    let layout = native_struct_layout(&descriptor)?;
    let value = match bytes {
      Some(bytes) => dynwinrt::com::NativeStructValue::new(Arc::clone(&layout), bytes),
      None => Ok(dynwinrt::com::NativeStructValue::zeroed(Arc::clone(
        &layout,
      ))),
    }
    .map_err(|error| com_error_opt(env, error))?;
    Ok(DynComNativeStruct::from_owned(
      layout,
      descriptor,
      value.bytes().to_vec(),
    ))
  }

  fn create_native_struct_array_count(
    env: Option<Env>,
    descriptor: String,
    count: usize,
  ) -> napi::Result<DynComNativeStructArray> {
    let layout = native_struct_layout(&descriptor)?;
    let elem_size = layout.size();
    let total_bytes = count
      .checked_mul(elem_size)
      .ok_or_else(|| napi::Error::from_reason("Native struct array byte size overflow"))?;
    if total_bytes > i32::MAX as usize {
      return Err(napi::Error::from_reason(
        "Native struct array byte size exceeds maximum supported buffer size",
      ));
    }
    let mut bytes = vec![0u8; total_bytes];
    if count > 0 && !layout.size_field_offsets().is_empty() {
      let zeroed = dynwinrt::com::NativeStructValue::try_zeroed(Arc::clone(&layout))
        .map_err(|error| com_error_opt(env, error))?;
      for chunk in bytes.chunks_exact_mut(elem_size) {
        chunk.copy_from_slice(zeroed.bytes());
      }
    }
    DynComNativeStructArray::from_owned(layout, descriptor, bytes)
  }

  fn create_native_struct_array_bytes(
    env: Option<Env>,
    descriptor: String,
    bytes: Vec<u8>,
  ) -> napi::Result<DynComNativeStructArray> {
    let layout = native_struct_layout(&descriptor)?;
    dynwinrt::com::ComBufferValue::native_struct_input(bytes.clone(), &layout)
      .map_err(|error| com_error_opt(env, error))?;
    DynComNativeStructArray::from_owned(layout, descriptor, bytes)
  }

  fn native_struct_buffer_impl(
    env: Option<Env>,
    descriptor: String,
    value: &DynComNativeStructArray,
  ) -> napi::Result<DynWinRTValue> {
    let layout = native_struct_layout(&descriptor)?;
    if value.layout != layout {
      return Err(napi::Error::from_reason(format!(
        "Native struct array type mismatch: expected `{}`, received `{}`",
        layout.name(),
        value.layout.name()
      )));
    }
    let bytes = value.snapshot_bytes()?;
    let buffer = dynwinrt::com::ComBufferValue::native_struct_input(bytes, &layout)
      .map_err(|error| com_error_opt(env, error))?;
    Ok(DynWinRTValue::from_com_value(
      dynwinrt::com::Value::Buffer(buffer),
      dynwinrt::com::PointerOutputKind::None,
    ))
  }

  fn create_native_union_bytes(
    env: Option<Env>,
    descriptor: String,
    active_field: String,
    bytes: Option<Vec<u8>>,
  ) -> napi::Result<DynComNativeUnion> {
    let layout = semantic_native_union_layout(&descriptor)?;
    let value = match bytes {
      Some(bytes) => dynwinrt::com::NativeUnionValue::new(Arc::clone(&layout), active_field, bytes),
      None => dynwinrt::com::NativeUnionValue::zeroed(Arc::clone(&layout), active_field),
    }
    .map_err(|error| com_error_opt(env, error))?;
    Ok(DynComNativeUnion::from_owned(layout, descriptor, value))
  }

  fn buffer_element_count_impl(
    env: Option<Env>,
    value: &DynWinRTValue,
    element_type: &DynComType,
  ) -> napi::Result<BigInt> {
    value
      .inspect_com_buffer("Value is not a COM buffer", |buffer| {
        buffer.element_count(&element_type.0)
      })?
      .map(|count| BigInt::from(count as u64))
      .map_err(|error| com_error_opt(env, error))
  }

  fn take_variant_impl(env: Option<Env>, value: &DynWinRTValue) -> napi::Result<DynComVariant> {
    value.admit_com_input_opt(env)?;
    let result = value.take_automation_with(
      "Value is not a COM VARIANT",
      crate::com_value::AutomationValue::take_variant,
    )?;
    let retention = value.take_output_subsystem();
    let result = DynComVariant::new(result).with_retention(retention);
    value.set_input_bindings(None);
    Ok(result)
  }

  fn take_safe_array_impl(
    env: Option<Env>,
    value: &DynWinRTValue,
  ) -> napi::Result<DynComSafeArray> {
    value.admit_com_input_opt(env)?;
    let result = value.take_automation_with(
      "Value is not a COM SAFEARRAY",
      crate::com_value::AutomationValue::take_safe_array,
    )?;
    let retention = value.take_output_subsystem();
    let result = DynComSafeArray::new(result).with_retention(retention);
    value.set_input_bindings(None);
    Ok(result)
  }

  #[cfg(test)]
  fn native_struct(descriptor: String, value: &DynComNativeStruct) -> napi::Result<DynWinRTValue> {
    Self::native_struct_impl(None, descriptor, value)
  }

  #[cfg(test)]
  fn create_native_struct(
    descriptor: String,
    bytes: Option<Buffer>,
  ) -> napi::Result<DynComNativeStruct> {
    Self::create_native_struct_bytes(None, descriptor, bytes.map(|b| b.to_vec()))
  }

  #[cfg(test)]
  fn create_native_struct_array(
    descriptor: String,
    bytes: Buffer,
  ) -> napi::Result<DynComNativeStructArray> {
    Self::create_native_struct_array_bytes(None, descriptor, bytes.to_vec())
  }

  #[cfg(test)]
  fn native_struct_buffer(
    descriptor: String,
    value: &DynComNativeStructArray,
  ) -> napi::Result<DynWinRTValue> {
    Self::native_struct_buffer_impl(None, descriptor, value)
  }

  #[cfg(test)]
  fn create_native_union(
    descriptor: String,
    active_field: String,
    bytes: Option<Buffer>,
  ) -> napi::Result<DynComNativeUnion> {
    Self::create_native_union_bytes(None, descriptor, active_field, bytes.map(|b| b.to_vec()))
  }

  #[cfg(test)]
  fn wide_string_array(values: Vec<String>) -> napi::Result<DynWinRTValue> {
    dynwinrt::com::ComBufferValue::string_array(values, dynwinrt::com::StringEncoding::Utf16)
      .map(|value| {
        DynWinRTValue::from_com_value(
          dynwinrt::com::Value::Buffer(value),
          dynwinrt::com::PointerOutputKind::None,
        )
      })
      .map_err(com_error)
  }

  #[cfg(test)]
  fn ansi_string_array(values: Vec<String>) -> napi::Result<DynWinRTValue> {
    dynwinrt::com::ComBufferValue::string_array(values, dynwinrt::com::StringEncoding::Ansi)
      .map(|value| {
        DynWinRTValue::from_com_value(
          dynwinrt::com::Value::Buffer(value),
          dynwinrt::com::PointerOutputKind::None,
        )
      })
      .map_err(com_error)
  }

  #[cfg(test)]
  fn caller_output_array(element_type: &DynComType, count: BigInt) -> napi::Result<DynWinRTValue> {
    let (negative, count, lossless) = count.get_u64();
    if negative || !lossless || count as usize as u64 != count {
      return Err(napi::Error::from_reason(
        "callerOutputArray(): count must fit in an unsigned pointer-sized integer",
      ));
    }
    dynwinrt::com::ComBufferValue::caller_output(&element_type.0, count as usize)
      .map(|value| {
        DynWinRTValue::from_com_value(
          dynwinrt::com::Value::Buffer(value),
          dynwinrt::com::PointerOutputKind::None,
        )
      })
      .map_err(com_error)
  }

  #[cfg(test)]
  fn enumerator_output_array(
    element_type: &DynComType,
    count: BigInt,
  ) -> napi::Result<DynWinRTValue> {
    let (negative, count, lossless) = count.get_u64();
    if negative || !lossless || count as usize as u64 != count {
      return Err(napi::Error::from_reason(
        "enumeratorOutputArray(): count must fit in an unsigned pointer-sized integer",
      ));
    }
    dynwinrt::com::ComBufferValue::enumerator_output(&element_type.0, count as usize)
      .map(|value| {
        DynWinRTValue::from_com_value(
          dynwinrt::com::Value::Buffer(value),
          dynwinrt::com::PointerOutputKind::None,
        )
      })
      .map_err(com_error)
  }

  #[cfg(test)]
  fn take_i32_array(value: &DynWinRTValue) -> napi::Result<Vec<i32>> {
    Ok(
      take_array_bytes(None, value, 4)?
        .chunks_exact(4)
        .map(|bytes| i32::from_ne_bytes(bytes.try_into().unwrap()))
        .collect(),
    )
  }

  #[cfg(test)]
  fn take_guid_array(value: &DynWinRTValue) -> napi::Result<Vec<String>> {
    Ok(
      take_array_bytes(None, value, std::mem::size_of::<windows::core::GUID>())?
        .chunks_exact(std::mem::size_of::<windows::core::GUID>())
        .map(|bytes| {
          let guid =
            unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<windows::core::GUID>()) };
          format!("{guid:?}")
        })
        .collect(),
    )
  }

  #[cfg(test)]
  fn take_variant(value: &DynWinRTValue) -> napi::Result<DynComVariant> {
    Self::take_variant_impl(None, value)
  }

  #[cfg(test)]
  fn interface_array(iid: &WinGUID, values: Vec<&DynWinRTValue>) -> napi::Result<DynWinRTValue> {
    Self::interface_array_impl(None, iid, values)
  }

  fn interface_array_impl(
    env: Option<Env>,
    iid: &WinGUID,
    values: Vec<&DynWinRTValue>,
  ) -> napi::Result<DynWinRTValue> {
    let _guard = admit_com_inputs(env, &values)?;
    let retention = AutomationRetention::interfaces(&values);
    let values = values
      .into_iter()
      .map(|value| {
        value
          .winrt_as_object()
          .ok_or_else(|| napi::Error::from_reason("COM interface arrays require managed objects"))
      })
      .collect::<napi::Result<Vec<_>>>()?;
    dynwinrt::com::ComBufferValue::interface_array(iid.0, values)
      .map(|value| retained_com_value(dynwinrt::com::Value::Buffer(value), retention))
      .map_err(|error| com_error_opt(env, error))
  }

  #[cfg(test)]
  fn variant_array(values: Vec<&DynComVariant>) -> napi::Result<DynWinRTValue> {
    Self::variant_array_impl(None, values)
  }

  fn variant_array_impl(
    env: Option<Env>,
    values: Vec<&DynComVariant>,
  ) -> napi::Result<DynWinRTValue> {
    let retention = AutomationRetention::variants(&values);
    let values = values
      .into_iter()
      .map(|value| value.value().map(|v| v.clone()))
      .collect::<napi::Result<Vec<_>>>()?;
    dynwinrt::com::ComBufferValue::variant_array(values)
      .map(|value| retained_com_value(dynwinrt::com::Value::Buffer(value), retention))
      .map_err(|error| com_error_opt(env, error))
  }

  #[cfg(test)]
  fn take_safe_array(value: &DynWinRTValue) -> napi::Result<DynComSafeArray> {
    Self::take_safe_array_impl(None, value)
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::com_value::AutomationValue;
  use std::ffi::c_void;

  fn enter() -> DynComApartment {
    let lease = dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::MultiThreaded)
      .unwrap()
      .into_explicit();
    crate::initialization::record_managed_apartment_enter();
    DynComApartment {
      apartment_type: COM_APARTMENT_MTA,
      owner_thread: std::thread::current().id(),
      lease: Some(lease),
    }
  }

  #[test]
  fn automation_borrow_blocks_the_whole_drain_until_retry() {
    let outside = DynComVariant::empty();
    let mut apartment = enter();
    let variant = DynComVariant::empty();
    let borrow = variant.value().unwrap();
    let allocator = co_get_malloc_impl(None).unwrap();
    let malloc = malloc_allocator(None, &allocator).unwrap();
    let pointer = unsafe { malloc.Alloc(16) };
    assert!(!pointer.is_null());
    let allocation = DynComAllocation::new(malloc, pointer);
    let error = apartment.dispose_with(com_error).unwrap_err();
    assert!(error.reason.contains("Automation borrow"));
    assert!(!allocation.released());
    assert!(!allocator.is_null());
    drop(borrow);
    apartment.dispose_with(com_error).unwrap();
    assert!(allocation.released());
    assert!(allocator.is_null());
    assert!(variant.value().is_err());
    assert!(outside.value().is_ok());
  }

  #[test]
  fn wrong_thread_dispose_preserves_both_apartments() {
    let mut foreign = enter();
    let mut owner = std::thread::spawn(move || {
      let mut local = enter();
      let pending = crate::apartment_owners::PendingDelivery::start("test").unwrap();
      let error = foreign
        .dispose_with(|error| {
          assert!(matches!(&error, dynwinrt::Error::WindowsError(e)
          if e.code() == windows::Win32::Foundation::RPC_E_WRONG_THREAD));
          com_error(error)
        })
        .unwrap_err();
      assert!(error.reason.contains("OS thread"));
      assert!(!foreign.disposed());
      drop(pending);
      local.dispose_with(com_error).unwrap();
      assert!(!crate::initialization::managed_apartment_active());
      foreign
    })
    .join()
    .unwrap();
    owner.dispose_with(com_error).unwrap();
    assert!(!crate::initialization::managed_apartment_active());
  }

  const TEST_POD_DESCRIPTOR: &str = r#"{"name":"Test.Pod","x86":{"size":8,"alignment":4,"fields":[{"name":"first","offset":0,"count":1,"type":{"kind":"u32"}},{"name":"second","offset":4,"count":2,"type":{"kind":"u16"}}]},"x64":{"size":8,"alignment":4,"fields":[{"name":"first","offset":0,"count":1,"type":{"kind":"u32"}},{"name":"second","offset":4,"count":2,"type":{"kind":"u16"}}]},"arm64":{"size":8,"alignment":4,"fields":[{"name":"first","offset":0,"count":1,"type":{"kind":"u32"}},{"name":"second","offset":4,"count":2,"type":{"kind":"u16"}}]}}"#;
  const TEST_INITIALIZED_POD_DESCRIPTOR: &str = r#"{"name":"Test.Initialized","initializers":[{"kind":"sizeOfLayout","field":"size"}],"x86":{"size":8,"alignment":4,"fields":[{"name":"size","offset":0,"count":1,"type":{"kind":"u32"}},{"name":"value","offset":4,"count":1,"type":{"kind":"u32"}}]},"x64":{"size":8,"alignment":4,"fields":[{"name":"size","offset":0,"count":1,"type":{"kind":"u32"}},{"name":"value","offset":4,"count":1,"type":{"kind":"u32"}}]},"arm64":{"size":8,"alignment":4,"fields":[{"name":"size","offset":0,"count":1,"type":{"kind":"u32"}},{"name":"value","offset":4,"count":1,"type":{"kind":"u32"}}]}}"#;
  const TEST_UNION_DESCRIPTOR: &str = r#"{"name":"Test.Union","x86":{"size":8,"alignment":8,"fields":[{"name":"integer","count":1,"type":{"kind":"u64"}},{"name":"pointer","count":1,"type":{"kind":"pointer"}}]},"x64":{"size":8,"alignment":8,"fields":[{"name":"integer","count":1,"type":{"kind":"u64"}},{"name":"pointer","count":1,"type":{"kind":"pointer"}}]},"arm64":{"size":8,"alignment":8,"fields":[{"name":"integer","count":1,"type":{"kind":"u64"}},{"name":"pointer","count":1,"type":{"kind":"pointer"}}]}}"#;

  #[repr(C)]
  struct FakeComObject {
    vtable: *const *mut c_void,
  }

  static NATIVE_WIDTH_SIGNED_INPUT: std::sync::atomic::AtomicIsize =
    std::sync::atomic::AtomicIsize::new(0);
  static NATIVE_WIDTH_UNSIGNED_INPUT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

  unsafe extern "system" fn native_width_round_trip(
    _this: *mut c_void,
    signed: isize,
    unsigned: usize,
    signed_out: *mut isize,
    unsigned_out: *mut usize,
  ) -> isize {
    NATIVE_WIDTH_SIGNED_INPUT.store(signed, std::sync::atomic::Ordering::Relaxed);
    NATIVE_WIDTH_UNSIGNED_INPUT.store(unsigned, std::sync::atomic::Ordering::Relaxed);
    unsafe {
      *signed_out = isize::MAX;
      *unsigned_out = 0;
    }
    isize::MIN
  }

  unsafe extern "system" fn native_width_unsigned_return(_this: *mut c_void) -> usize {
    usize::MAX
  }

  #[test]
  fn generated_native_width_fake_vtable_uses_exact_target_values() {
    let signed_type = DynCom::isize_type();
    let unsigned_type = DynCom::usize_type();
    let interface = dynwinrt::com::register_interface(
      &TABLE,
      "Tests.IGeneratedNativeWidth",
      windows::core::GUID::from_u128(0x6339e3bb_7981_42fa_91de_10722166f924),
      dynwinrt::com::InterfaceBase::IUnknown,
    )
    .add_method(
      "RoundTrip",
      dynwinrt::com::MethodSignature::new(&TABLE)
        .add_in(signed_type.0.clone())
        .add_in(unsigned_type.0.clone())
        .add_in(DynCom::pointer_type().0)
        .add_in(DynCom::pointer_type().0)
        .returns(signed_type.0.clone()),
    )
    .add_method(
      "UnsignedReturn",
      dynwinrt::com::MethodSignature::new(&TABLE).returns(unsigned_type.0.clone()),
    );
    let vtable = [
      std::ptr::null_mut(),
      std::ptr::null_mut(),
      std::ptr::null_mut(),
      native_width_round_trip as *mut c_void,
      native_width_unsigned_return as *mut c_void,
    ];
    let mut object = FakeComObject {
      vtable: vtable.as_ptr(),
    };
    let signed = DynCom::isize(BigInt::from(isize::MIN as i64)).unwrap();
    let unsigned = DynCom::usize(BigInt::from(usize::MAX as u64)).unwrap();
    let mut signed_out = 0isize;
    let mut unsigned_out = usize::MAX;
    let signed_out_pointer = DynWinRTValue::with_borrowed_pointer(dynwinrt::WinRTValue::RawPtr(
      (&mut signed_out as *mut isize).cast(),
    ));
    let unsigned_out_pointer = DynWinRTValue::with_borrowed_pointer(dynwinrt::WinRTValue::RawPtr(
      (&mut unsigned_out as *mut usize).cast(),
    ));
    let args = [
      signed.to_com_value().unwrap(),
      unsigned.to_com_value().unwrap(),
      signed_out_pointer.to_com_value().unwrap(),
      unsigned_out_pointer.to_com_value().unwrap(),
    ];
    let results = unsafe {
      interface
        .method(3)
        .unwrap()
        .invoke_values_with_output_kinds((&mut object as *mut FakeComObject).cast(), &args)
    }
    .unwrap();

    assert_eq!(
      NATIVE_WIDTH_SIGNED_INPUT.load(std::sync::atomic::Ordering::Relaxed),
      isize::MIN
    );
    assert_eq!(
      NATIVE_WIDTH_UNSIGNED_INPUT.load(std::sync::atomic::Ordering::Relaxed),
      usize::MAX
    );
    assert_eq!(signed_out, isize::MAX);
    assert_eq!(unsigned_out, 0);
    assert_eq!(results.len(), 1);
    let (value, kind) = results.into_iter().next().unwrap();
    let converted = DynWinRTValue::from_com_value(value, kind);
    assert_eq!(
      DynCom::to_isize_bigint(&converted).unwrap().get_i64().0,
      isize::MIN as i64
    );

    let mut direct_unsigned = unsafe {
      interface
        .method(4)
        .unwrap()
        .invoke_values_with_output_kinds((&mut object as *mut FakeComObject).cast(), &[])
    }
    .unwrap();
    let (value, kind) = direct_unsigned.pop().unwrap();
    assert_eq!(
      DynCom::to_usize_bigint(&DynWinRTValue::from_com_value(value, kind))
        .unwrap()
        .get_u64()
        .1,
      usize::MAX as u64
    );

    #[cfg(target_pointer_width = "64")]
    let wrong_signed = DynWinRTValue::new(dynwinrt::WinRTValue::I32(1));
    #[cfg(target_pointer_width = "32")]
    let wrong_signed = DynWinRTValue::new(dynwinrt::WinRTValue::I64(1));
    #[cfg(target_pointer_width = "64")]
    let wrong_unsigned = DynWinRTValue::new(dynwinrt::WinRTValue::U32(1));
    #[cfg(target_pointer_width = "32")]
    let wrong_unsigned = DynWinRTValue::new(dynwinrt::WinRTValue::U64(1));
    assert!(DynCom::to_isize_bigint(&wrong_signed).is_err());
    assert!(DynCom::to_usize_bigint(&wrong_unsigned).is_err());
    let wrong_args = [
      wrong_signed.to_com_value().unwrap(),
      wrong_unsigned.to_com_value().unwrap(),
      signed_out_pointer.to_com_value().unwrap(),
      unsigned_out_pointer.to_com_value().unwrap(),
    ];
    assert!(unsafe {
      interface
        .method(3)
        .unwrap()
        .invoke_values_with_output_kinds((&mut object as *mut FakeComObject).cast(), &wrong_args)
    }
    .is_err());
  }

  #[test]
  fn malloc_inspection_pointer_borrows_without_allocator_validation() {
    dynwinrt::com::initialize_apartment(dynwinrt::com::ApartmentType::MultiThreaded).unwrap();
    let allocator = unsafe { windows::Win32::System::Com::CoGetMalloc(1) }.unwrap();
    let pointer = unsafe { allocator.Alloc(16) };
    assert!(!pointer.is_null());
    let allocation = DynComAllocation::new(allocator, pointer);

    let borrowed = malloc_inspection_pointer(Some(&allocation)).unwrap();
    assert_eq!(
      as_pointer_bigint(&borrowed).unwrap().get_u64().1,
      pointer as usize as u64
    );
    assert!(!allocation.released());
  }

  #[test]
  fn stream_medium_and_carrier_reject_foreign_access_without_consuming_the_owner() {
    use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;

    let _apartment =
      dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::MultiThreaded).unwrap();
    let stream: IUnknown = unsafe { CreateStreamOnHGlobal(Default::default(), true) }
      .unwrap()
      .into();
    let medium = DynComStgMedium::new(
      dynwinrt::com::StgMediumValue::from_stream(&stream).unwrap(),
      AutomationRetention::default(),
    );
    let carrier = TestTransfer(DynCom::stg_medium(&medium).unwrap());
    let medium = TestTransfer(medium);
    let (medium, carrier) = std::thread::spawn(move || {
      let mut medium = medium.take();
      let value = carrier.take();
      assert!(medium.release().is_err());
      assert!(DynCom::stg_medium(&medium).is_err());
      assert!(DynCom::take_stg_medium(&value).is_err());
      assert!(value.release().is_err());
      (TestTransfer(medium), TestTransfer(value))
    })
    .join()
    .unwrap();
    medium.take().release().unwrap();
    let value = carrier.take();
    let copy = DynCom::take_stg_medium(&value).unwrap();
    assert!(!value.has_input_bindings());
    assert!(copy.value().unwrap().to_stream().is_ok());
  }

  #[test]
  fn bstr_values_are_not_apartment_bound() {
    let text = "embedded\0nul \u{1f642}";
    let value = AutomationValue::new(dynwinrt::com::Value::Bstr(dynwinrt::com::BstrValue::new(
      text,
    )));
    let result = std::thread::spawn(move || {
      let dynwinrt::com::Value::Bstr(value) = value.to_com_value().unwrap() else {
        panic!("expected BSTR")
      };
      value.as_deref().unwrap().to_string()
    })
    .join()
    .unwrap();
    assert_eq!(result, text);

    let apartment_bound = AutomationValue::new(dynwinrt::com::Value::Variant(
      dynwinrt::com::VariantValue::from_i32(1),
    ));
    assert!(
      std::thread::spawn(move || apartment_bound.to_com_value().is_err())
        .join()
        .unwrap()
    );
  }

  unsafe extern "system" fn fill_excep_info(
    _this: *mut c_void,
    info: *mut windows::Win32::System::Com::EXCEPINFO,
  ) -> windows::core::HRESULT {
    unsafe {
      (*info).wCode = 7;
      (*info).bstrSource = std::mem::ManuallyDrop::new(windows::core::BSTR::from("js source"));
      (*info).bstrDescription =
        std::mem::ManuallyDrop::new(windows::core::BSTR::from("js description"));
      (*info).bstrHelpFile = std::mem::ManuallyDrop::new(windows::core::BSTR::from("js help"));
      (*info).dwHelpContext = 19;
      (*info).scode = 0x80020009u32 as i32;
    }
    windows::core::HRESULT(0)
  }

  #[link(name = "oleaut32")]
  unsafe extern "system" {
    #[link_name = "SafeArrayCopy"]
    fn safe_array_copy_for_test(
      input: *mut windows::Win32::System::Com::SAFEARRAY,
      output: *mut *mut windows::Win32::System::Com::SAFEARRAY,
    ) -> windows::core::HRESULT;
  }

  unsafe extern "system" fn copy_safe_array_for_test(
    _this: *mut c_void,
    input: *mut windows::Win32::System::Com::SAFEARRAY,
    output: *mut *mut windows::Win32::System::Com::SAFEARRAY,
  ) -> windows::core::HRESULT {
    unsafe { safe_array_copy_for_test(input, output) }
  }

  #[test]
  fn automation_wrappers_are_tagged_typed_and_transfer_once() {
    let union =
      DynCom::create_native_union(TEST_UNION_DESCRIPTOR.into(), "integer".into(), None).unwrap();
    assert_eq!(union.active_field().unwrap(), "integer");
    assert_eq!(union.bytes().unwrap().as_ref(), &[0; 8]);
    assert!(
      DynCom::create_native_union(TEST_UNION_DESCRIPTOR.into(), "missing".into(), None).is_err()
    );

    let variant = DynComVariant::bstr("automation".into()).unwrap();
    assert_eq!(variant.kind().unwrap(), "bstr");
    assert_eq!(variant.to_string_value().unwrap(), "automation");
    assert!(variant.to_bool().is_err());
    assert!(DynComVariant::i8(128.0).is_err());
    assert!(DynComVariant::i8(4_294_967_297.0).is_err());
    assert!(DynComVariant::i32(4_294_967_296.0).is_err());
    assert!(DynComVariant::u32(-1.0).is_err());
    assert!(DynComVariant::bool(true).to_bool().unwrap());

    let array = DynComSafeArray::i32(
      vec![1.0, 2.0, 3.0, 4.0],
      Some(vec![
        DynComSafeArrayBound {
          lower_bound: -2.0,
          length: 2.0,
        },
        DynComSafeArrayBound {
          lower_bound: 5.0,
          length: 2.0,
        },
      ]),
    )
    .unwrap();
    assert_eq!(array.element_type().unwrap(), "i32");
    assert_eq!(array.to_numbers().unwrap(), [1.0, 2.0, 3.0, 4.0]);
    assert_eq!(array.bounds().unwrap()[0].lower_bound, -2.0);
    assert!(array.to_strings().is_err());
    assert!(DynComSafeArray::i32(vec![4_294_967_296.0], None).is_err());
    assert!(DynComSafeArray::i32(
      vec![],
      Some(vec![DynComSafeArrayBound {
        lower_bound: 4_294_967_296.0,
        length: 0.0,
      }]),
    )
    .is_err());

    let array_variant = DynComVariant::safe_array(&array).unwrap();
    assert_eq!(
      array_variant.to_safe_array().unwrap().to_numbers().unwrap(),
      [1.0, 2.0, 3.0, 4.0]
    );

    let prop = DynComPropVariant::string_vector(vec!["a".into(), "b".into()]).unwrap();
    assert_eq!(prop.kind().unwrap(), "vector");
    assert_eq!(prop.to_strings().unwrap(), ["a", "b"]);
    assert!(prop.to_numbers().is_err());
    assert!(DynComPropVariant::i8_vector(vec![4_294_967_297.0]).is_err());
    assert!(DynComPropVariant::string("bad\0value".into()).is_err());
    assert_eq!(
      DynComPropVariant::blob(Buffer::from(vec![1, 2, 3]))
        .unwrap()
        .to_blob()
        .unwrap()
        .as_ref(),
      &[1, 2, 3]
    );

    let mut stored = DynCom::variant(&variant).unwrap();
    let taken = DynCom::take_variant(&mut stored).unwrap();
    assert_eq!(taken.to_string_value().unwrap(), "automation");
    assert!(DynCom::take_variant(&mut stored).is_err());
  }

  #[test]
  fn typed_interface_safearray_outputs_accept_valid_generic_descriptors() {
    use windows::core::Interface as _;
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let expected_iid = windows::core::GUID::from_u128(0x00000035_0000_0000_c000_000000000046);
    let interface = dynwinrt::com::register_interface(
      &TABLE,
      "Tests.ISafeArrayCopy",
      windows::core::GUID::from_u128(0x10000000_0000_0000_0000_000000000002),
      dynwinrt::com::InterfaceBase::IUnknown,
    )
    .add_method(
      "Copy",
      dynwinrt::com::MethodSignature::new(&TABLE)
        .add_in(dynwinrt::com::Type::typed_safe_array(
          dynwinrt::com::SafeArrayElementType::Unknown,
        ))
        .add_out(dynwinrt::com::Type::typed_interface_safe_array(
          expected_iid,
        )),
    );
    let method = interface.method(3).unwrap();
    let vtable = [
      std::ptr::null_mut(),
      std::ptr::null_mut(),
      std::ptr::null_mut(),
      copy_safe_array_for_test as *mut c_void,
    ];
    let mut object = FakeComObject {
      vtable: vtable.as_ptr(),
    };
    let factory = DynWinRTValue::activation_factory_native("Windows.Foundation.Uri").unwrap();

    for descriptor_iid in [None, Some(windows::core::IUnknown::IID)] {
      let array = if let Some(iid) = descriptor_iid {
        DynComSafeArray::interface(
          &WinGUID(iid),
          vec![&factory],
          Some(vec![DynComSafeArrayBound {
            lower_bound: -2.0,
            length: 1.0,
          }]),
        )
        .unwrap()
      } else {
        DynComSafeArray::unknown(
          vec![&factory],
          Some(vec![DynComSafeArrayBound {
            lower_bound: -2.0,
            length: 1.0,
          }]),
        )
        .unwrap()
      };
      let mut output = unsafe {
        method.invoke_values_with_output_kinds(
          (&mut object as *mut FakeComObject).cast(),
          &[dynwinrt::com::Value::SafeArray(
            array.value().unwrap().clone(),
          )],
        )
      }
      .unwrap();
      let (value, kind) = output.pop().unwrap();
      let mut stored = DynWinRTValue::from_com_value(value, kind);
      let projected = DynCom::take_safe_array(&mut stored).unwrap();
      assert_eq!(projected.interface_iid().unwrap().unwrap().0, expected_iid);
      assert_eq!(projected.bounds().unwrap()[0].lower_bound, -2.0);
      assert_eq!(projected.to_interfaces().unwrap().len(), 1);
    }
  }

  #[test]
  fn dispatch_params_validate_ranges_clone_and_apartment_ownership() {
    let first = DynComVariant::i32(10.0).unwrap();
    let second = DynComVariant::bstr("second".into()).unwrap();
    let mut params = DynComDispatchParams::new(vec![&first, &second], Some(vec![42.0])).unwrap();
    assert_eq!(params.argument_count().unwrap(), 2);
    assert_eq!(params.named_dispids().unwrap(), [42]);

    let clone = params.clone_value().unwrap();
    params.release().unwrap();
    assert!(params.argument_count().is_err());
    assert_eq!(clone.argument_count().unwrap(), 2);

    assert!(DynComDispatchParams::new(vec![&first], Some(vec![1.0, 2.0])).is_err());
    assert!(DynComDispatchParams::new(vec![&first], Some(vec![1.5])).is_err());
    assert!(DynComDispatchParams::new(vec![&first], Some(vec![i32::MAX as f64 + 1.0])).is_err());

    let cross_thread = TestTransfer(clone.clone_value().unwrap());
    let error = std::thread::spawn(move || cross_thread.take().argument_count().unwrap_err())
      .join()
      .unwrap();
    assert!(error.reason.contains("different thread"));
  }

  #[test]
  fn excep_info_output_transfers_to_the_js_wrapper_once() {
    let interface = dynwinrt::com::register_interface(
      &TABLE,
      "Tests.IExcepInfo",
      windows::core::GUID::from_u128(0x10000000_0000_0000_0000_000000000001),
      dynwinrt::com::InterfaceBase::IUnknown,
    )
    .add_method(
      "GetInfo",
      dynwinrt::com::MethodSignature::new(&TABLE).add_out(dynwinrt::com::Type::excep_info()),
    );
    let method = interface.method(3).unwrap();
    let vtable = [
      std::ptr::null_mut(),
      std::ptr::null_mut(),
      std::ptr::null_mut(),
      fill_excep_info as *mut c_void,
    ];
    let mut object = FakeComObject {
      vtable: vtable.as_ptr(),
    };
    let mut output = unsafe {
      method.invoke_values_with_output_kinds((&mut object as *mut FakeComObject).cast(), &[])
    }
    .unwrap();
    let (value, kind) = output.pop().unwrap();
    let mut stored = DynWinRTValue::from_com_value(value, kind);
    let mut info = DynCom::take_excep_info(&mut stored).unwrap();
    assert_eq!(info.code().unwrap(), 7);
    assert_eq!(info.source().unwrap().as_deref(), Some("js source"));
    assert_eq!(
      info.description().unwrap().as_deref(),
      Some("js description")
    );
    assert_eq!(info.help_file().unwrap().as_deref(), Some("js help"));
    assert_eq!(info.help_context().unwrap(), 19);
    assert_eq!(info.scode().unwrap(), 0x80020009u32 as i32);
    assert!(DynCom::take_excep_info(&mut stored).is_err());
    info.release().unwrap();
    assert!(info.description().is_err());
  }

  #[test]
  fn native_struct_helpers_validate_identity_size_and_zero_initialization() {
    let layout = native_struct_layout(TEST_POD_DESCRIPTOR).unwrap();
    assert_eq!(layout.name(), "Test.Pod");
    assert_eq!(layout.size(), 8);
    // Repeated lookups hit the bounded layout cache and return the same Arc.
    assert!(Arc::ptr_eq(
      &layout,
      &native_struct_layout(TEST_POD_DESCRIPTOR).unwrap()
    ));

    let zeroed = DynCom::create_native_struct(TEST_POD_DESCRIPTOR.into(), None).unwrap();
    assert_eq!(zeroed.snapshot_bytes().unwrap().as_slice(), &[0; 8]);
    let array =
      DynCom::create_native_struct_array(TEST_POD_DESCRIPTOR.into(), Buffer::from(vec![0; 16]))
        .unwrap();
    assert_eq!(array.length(), 16);
    assert_eq!(array.count(), 2);
    assert!(DynCom::native_struct_buffer(TEST_POD_DESCRIPTOR.into(), &array).is_ok());
    // Live sub-view from array element shares the underlying NativePodBuffer!
    let elem0 = array.at(0.0).unwrap();
    assert!(Arc::ptr_eq(&elem0.buffer, &array.buffer));
    assert!(!elem0.owns_buffer);
    elem0.release().unwrap();
    assert!(elem0.released());
    assert!(!array.released());
    array.release().unwrap();
    assert!(array.released());
    assert!(array.at(0.0).is_err());

    assert!(DynCom::create_native_struct_array(
      TEST_POD_DESCRIPTOR.into(),
      Buffer::from(vec![0; 9]),
    )
    .is_err());
    let initialized = DynCom::create_native_struct(
      TEST_POD_DESCRIPTOR.into(),
      Some(Buffer::from(vec![1, 2, 3, 4, 5, 6, 7, 8])),
    )
    .unwrap();
    assert_eq!(
      initialized.snapshot_bytes().unwrap().as_slice(),
      &[1, 2, 3, 4, 5, 6, 7, 8]
    );
    assert!(DynCom::create_native_struct(
      TEST_POD_DESCRIPTOR.into(),
      Some(Buffer::from(vec![0; 7]))
    )
    .is_err());

    let initialized_zeroed =
      DynCom::create_native_struct(TEST_INITIALIZED_POD_DESCRIPTOR.into(), None).unwrap();
    assert_eq!(
      initialized_zeroed.snapshot_bytes().unwrap().as_slice(),
      &[8, 0, 0, 0, 0, 0, 0, 0]
    );
    assert!(DynCom::create_native_struct(
      TEST_INITIALIZED_POD_DESCRIPTOR.into(),
      Some(Buffer::from(vec![0; 8]))
    )
    .is_err());
    assert!(DynCom::create_native_struct(
      TEST_INITIALIZED_POD_DESCRIPTOR.into(),
      Some(Buffer::from(vec![8, 0, 0, 0, 1, 0, 0, 0]))
    )
    .is_ok());
    // Writing a mismatched sizeOfLayout value must fail closed before mutating bytes.
    assert!(initialized_zeroed
      .validate_size_fields_for_write(0, &99u32.to_ne_bytes(), &[8, 0, 0, 0, 0, 0, 0, 0])
      .is_err());
    assert!(initialized_zeroed
      .validate_size_fields_for_write(0, &8u32.to_ne_bytes(), &[8, 0, 0, 0, 0, 0, 0, 0])
      .is_ok());

    let branded = DynComNativeStruct::from_owned(
      Arc::clone(&layout),
      TEST_POD_DESCRIPTOR.into(),
      vec![1, 2, 3, 4, 5, 6, 7, 8],
    );
    let mut value = DynCom::native_struct(TEST_POD_DESCRIPTOR.into(), &branded).unwrap();
    assert!(!DynCom::is_null_native_struct_pointer(&value));
    assert!(DynCom::is_null_native_struct_pointer(
      &DynCom::null_native_struct_pointer()
    ));
    assert_eq!(
      DynCom::native_struct_bytes(TEST_POD_DESCRIPTOR.into(), &value)
        .unwrap()
        .snapshot_bytes()
        .unwrap()
        .as_slice(),
      &[1, 2, 3, 4, 5, 6, 7, 8]
    );
    value.release().unwrap();
    assert!(DynCom::native_struct_bytes(TEST_POD_DESCRIPTOR.into(), &value).is_err());
    let wrong_desc = TEST_POD_DESCRIPTOR.replace("Test.Pod", "Test.Other");
    let wrong_layout = native_struct_layout(&wrong_desc).unwrap();
    let wrong_type = DynComNativeStruct::from_owned(wrong_layout, wrong_desc, vec![0; 8]);
    assert!(DynCom::native_struct(TEST_POD_DESCRIPTOR.into(), &wrong_type).is_err());
    let wrong_size =
      DynComNativeStruct::from_owned(Arc::clone(&layout), TEST_POD_DESCRIPTOR.into(), vec![0; 7]);
    assert!(DynCom::native_struct(TEST_POD_DESCRIPTOR.into(), &wrong_size).is_err());

    // Wrong-thread guard must fail closed on cross-thread read/release.
    let cross_thread = DynCom::create_native_struct(TEST_POD_DESCRIPTOR.into(), None).unwrap();
    let err = std::thread::spawn(move || {
      let read_err = cross_thread.snapshot_bytes().unwrap_err();
      let rel_err = cross_thread.release().unwrap_err();
      (read_err, rel_err)
    })
    .join()
    .unwrap();
    assert!(err.0.reason.contains("owning thread"), "{}", err.0.reason);
    assert!(err.1.reason.contains("owning thread"), "{}", err.1.reason);
  }

  #[test]
  fn projected_buffer_allocation_length_is_bounded() {
    assert_eq!(
      DynCom::buffer_allocation_length(BigInt::from(1024u64)).unwrap(),
      1024
    );
    assert!(DynCom::buffer_allocation_length(BigInt::from(i32::MAX as u64 + 1)).is_err());
  }

  #[test]
  fn string_pointer_buffers_require_matching_nul_terminators() {
    assert!(validate_wide_string_bytes(&[b'a', 0, 0, 0]).is_ok());
    assert!(validate_wide_string_bytes(&[b'a', 0]).is_err());
    assert!(validate_wide_string_bytes(&[b'a', 0, 0]).is_err());
    assert!(validate_ansi_string_bytes(b"text\0").is_ok());
    assert!(validate_ansi_string_bytes(b"text").is_err());
  }

  #[test]
  fn string_arrays_and_scalar_output_arrays_use_owned_runtime_storage() {
    let wide = DynCom::wide_string_array(vec!["First".into(), "Second".into()]).unwrap();
    assert_eq!(
      DynCom::buffer_count(&wide).unwrap().get_u64(),
      (false, 2, true)
    );
    assert!(DynCom::wide_string_array(vec!["embedded\0nul".into()]).is_err());
    assert!(DynCom::ansi_string_array(vec!["caf\u{e9}".into()]).is_err());

    let mut output = DynCom::caller_output_array(&DynCom::i32_type(), BigInt::from(2u64)).unwrap();
    assert_eq!(DynCom::take_i32_array(&mut output).unwrap(), [0, 0]);
    assert!(DynCom::take_i32_array(&mut output).is_err());
  }

  #[test]
  fn enumerator_array_helpers_preserve_typed_zeroed_storage() {
    let mut guids =
      DynCom::enumerator_output_array(&DynCom::guid_type(), BigInt::from(2u64)).unwrap();
    assert_eq!(
      DynCom::buffer_count(&guids).unwrap().get_u64(),
      (false, 2, true)
    );
    assert!(DynCom::take_guid_array(&mut guids)
      .unwrap()
      .iter()
      .all(|value| value.eq_ignore_ascii_case("00000000-0000-0000-0000-000000000000")));
    assert!(DynCom::take_guid_array(&mut guids).is_err());
    let variants =
      DynCom::enumerator_output_array(&DynCom::variant_type(), BigInt::from(1u64)).unwrap();
    assert_eq!(
      DynCom::buffer_count(&variants).unwrap().get_u64(),
      (false, 1, true)
    );
  }

  #[test]
  fn com_typed_buffer_widths_are_exact() {
    use crate::js_storage::typed_array_element_size;
    use napi::sys::TypedarrayType;

    for typ in [
      TypedarrayType::int8_array,
      TypedarrayType::uint8_array,
      TypedarrayType::uint8_clamped_array,
    ] {
      assert_eq!(typed_array_element_size(typ as i32).unwrap(), 1);
    }
    for typ in [TypedarrayType::int16_array, TypedarrayType::uint16_array] {
      assert_eq!(typed_array_element_size(typ as i32).unwrap(), 2);
    }
    for typ in [
      TypedarrayType::int32_array,
      TypedarrayType::uint32_array,
      TypedarrayType::float32_array,
    ] {
      assert_eq!(typed_array_element_size(typ as i32).unwrap(), 4);
    }
    for typ in [
      TypedarrayType::float64_array,
      TypedarrayType::bigint64_array,
      TypedarrayType::biguint64_array,
    ] {
      assert_eq!(typed_array_element_size(typ as i32).unwrap(), 8);
    }
    assert!(typed_array_element_size(i32::MAX).is_none());
  }

  #[test]
  fn takes_and_clears_cotaskmem_wide_string() {
    let text = "dynwinrt";
    let wide = text.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let bytes = wide.len() * std::mem::size_of::<u16>();
    let ptr = unsafe { windows::Win32::System::Com::CoTaskMemAlloc(bytes) };
    assert!(!ptr.is_null());
    unsafe {
      std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr.cast::<u16>(), wide.len());
    }
    let mut value = DynWinRTValue::from_com_result(
      dynwinrt::WinRTValue::RawPtr(ptr),
      dynwinrt::com::PointerOutputKind::CoTaskMem,
    );

    assert_eq!(take_co_task_mem_wide_string(&value).unwrap(), text);
    assert!(matches!(&*value.winrt(), dynwinrt::WinRTValue::Null));
  }

  #[test]
  fn consuming_native_output_pointer_clears_source_value() {
    let ptr = 0x1234usize as *mut std::ffi::c_void;
    let value = DynWinRTValue::from_com_result(
      dynwinrt::WinRTValue::RawPtr(ptr),
      dynwinrt::com::PointerOutputKind::Com,
    );

    assert_eq!(
      take_native_output_pointer(&value, PointerProvenance::ComOutput, "test").unwrap(),
      ptr
    );
    assert!(matches!(&*value.winrt(), dynwinrt::WinRTValue::Null));
    assert!(take_native_output_pointer(&value, PointerProvenance::ComOutput, "test").is_err());
  }

  #[test]
  fn borrowed_pointer_cannot_be_adopted() {
    let ptr = 0x1234usize as *mut std::ffi::c_void;
    let value = DynWinRTValue::with_borrowed_pointer(dynwinrt::WinRTValue::RawPtr(ptr));

    let error = take_native_output_pointer(&value, PointerProvenance::ComOutput, "COM interface")
      .unwrap_err();
    assert!(error.reason.contains("Borrowed"));
    assert!(matches!(&*value.winrt(), dynwinrt::WinRTValue::RawPtr(raw) if *raw == ptr));
  }

  #[test]
  fn unsafe_raw_com_ownership_is_explicit_and_preserves_the_caller_reference() {
    let _ = dynwinrt::com::initialize_apartment(dynwinrt::com::ApartmentType::MultiThreaded);
    let iid = WinGUID(windows::core::IUnknown::IID);
    let original = co_create_instance("00021401-0000-0000-c000-000000000046".into(), &iid)
      .expect("ShellLink activation");
    let object = original.winrt().as_object().unwrap();

    let borrowed = borrow_com_pointer_bits(None, object.as_raw(), &iid).unwrap();
    drop(borrowed);
    assert!(dynwinrt::WinRTValue::object(object.clone())
      .cast(&iid.0)
      .is_ok());

    let transferred = std::mem::ManuallyDrop::new(object.clone());
    let adopted = adopt_owned_com_pointer_bits(None, transferred.as_raw(), &iid).unwrap();
    drop(adopted);
    assert!(dynwinrt::WinRTValue::object(object.clone())
      .cast(&iid.0)
      .is_ok());

    let transferred = std::mem::ManuallyDrop::new(object.clone());
    let unsupported = WinGUID(windows::core::GUID::from_u128(
      0xffff_ffff_ffff_ffff_ffff_ffff_ffff_ffff,
    ));
    assert!(adopt_owned_com_pointer_bits(None, transferred.as_raw(), &unsupported).is_err());
    assert!(dynwinrt::WinRTValue::object(object.clone())
      .cast(&iid.0)
      .is_ok());
  }

  #[test]
  fn classic_com_objects_reject_cross_thread_use() {
    let _ = dynwinrt::com::initialize_apartment(dynwinrt::com::ApartmentType::MultiThreaded);
    let iid = WinGUID(windows::core::IUnknown::IID);
    let value = co_create_instance("00021401-0000-0000-c000-000000000046".into(), &iid)
      .expect("ShellLink activation");
    value
      .ensure_com_apartment()
      .expect("creating apartment must be accepted");

    let cross_thread_iid = iid;
    let value = TestTransfer(value);
    let (value, error, cast_error) = std::thread::spawn(move || {
      let value = value.take();
      let error = value
        .ensure_com_apartment()
        .expect_err("cross-thread COM use must fail");
      let cast_error = match value.cast_native(&cross_thread_iid) {
        Ok(_) => panic!("QueryInterface must validate the source apartment first"),
        Err(error) => error,
      };
      (TestTransfer(value), error, cast_error)
    })
    .join()
    .unwrap();

    assert!(error.reason.contains("different apartment thread"));
    assert!(cast_error.reason.contains("different apartment thread"));
    value
      .take()
      .ensure_com_apartment()
      .expect("ownership returned to the creating apartment");
  }

  #[test]
  fn borrowed_handle_outputs_convert_null_and_pointer_bits_without_adoption() {
    let null = DynWinRTValue::from_com_result(
      dynwinrt::WinRTValue::RawPtr(std::ptr::null_mut()),
      dynwinrt::com::PointerOutputKind::None,
    );
    assert_eq!(
      as_pointer_bigint(&null).unwrap().get_u64(),
      (false, 0, true)
    );

    let ptr = 0x1234usize as *mut std::ffi::c_void;
    let mut value = DynWinRTValue::from_com_result(
      dynwinrt::WinRTValue::RawPtr(ptr),
      dynwinrt::com::PointerOutputKind::None,
    );
    assert_eq!(
      as_pointer_bigint(&value).unwrap().get_u64(),
      (false, 0x1234, true)
    );
    let error = take_native_output_pointer(&value, PointerProvenance::ComOutput, "COM interface")
      .unwrap_err();
    assert!(error.reason.contains("UnclassifiedOutput"));
    assert!(matches!(&*value.winrt(), dynwinrt::WinRTValue::RawPtr(raw) if *raw == ptr));
  }

  #[test]
  fn pointer_output_requires_the_exact_allocator_provenance() {
    let ptr = unsafe { windows::Win32::System::Com::CoTaskMemAlloc(1) };
    assert!(!ptr.is_null());
    let value = DynWinRTValue::from_com_result(
      dynwinrt::WinRTValue::RawPtr(ptr),
      dynwinrt::com::PointerOutputKind::CoTaskMem,
    );

    let error = take_native_output_pointer(&value, PointerProvenance::ComOutput, "COM interface")
      .unwrap_err();
    assert!(error.reason.contains("CoTaskMemOutput"));
    assert!(matches!(&*value.winrt(), dynwinrt::WinRTValue::RawPtr(raw) if *raw == ptr));
  }

  #[test]
  fn delete_object_owned_handle_consumes_exact_provenance_and_releases_once() {
    dynwinrt::system_helpers::GdiObjectDeleter::resolve().unwrap();
    let bitmap = unsafe { windows::Win32::Graphics::Gdi::CreateBitmap(1, 1, 1, 1, None) };
    assert!(!bitmap.is_invalid());
    let ptr = bitmap.0;
    let value = DynWinRTValue::from_com_result(
      dynwinrt::WinRTValue::RawPtr(ptr),
      dynwinrt::com::PointerOutputKind::OwnedHandle(
        dynwinrt::com::OwnedHandleCleanup::DeleteObject,
      ),
    );

    let mut owner = take_owned_handle(
      &value,
      dynwinrt::com::OwnedHandleCleanup::DeleteObject,
      "test bitmap",
    )
    .unwrap();
    assert!(matches!(&*value.winrt(), dynwinrt::WinRTValue::Null));
    assert!(!owner.is_released());
    owner.release().unwrap();
    assert!(owner.is_released());
    owner.release().unwrap();
    assert!(!unsafe {
      windows::Win32::Graphics::Gdi::DeleteObject(windows::Win32::Graphics::Gdi::HGDIOBJ(ptr))
    }
    .as_bool());
  }

  #[test]
  fn delete_object_owned_handle_drop_releases_bitmap() {
    dynwinrt::system_helpers::GdiObjectDeleter::resolve().unwrap();
    let bitmap = unsafe { windows::Win32::Graphics::Gdi::CreateBitmap(1, 1, 1, 1, None) };
    assert!(!bitmap.is_invalid());
    let pointer = bitmap.0;
    drop(DynComOwnedHandle::new(
      pointer.addr(),
      dynwinrt::com::OwnedHandleCleanup::DeleteObject,
    ));
    assert!(!unsafe {
      windows::Win32::Graphics::Gdi::DeleteObject(windows::Win32::Graphics::Gdi::HGDIOBJ(pointer))
    }
    .as_bool());
  }

  #[test]
  fn delete_object_owned_handle_rejects_other_pointer_provenance() {
    let value = DynWinRTValue::from_com_result(
      dynwinrt::WinRTValue::RawPtr(0x1234usize as *mut std::ffi::c_void),
      dynwinrt::com::PointerOutputKind::CoTaskMem,
    );
    assert!(take_owned_handle(
      &value,
      dynwinrt::com::OwnedHandleCleanup::DeleteObject,
      "test bitmap",
    )
    .unwrap_err()
    .reason
    .contains("CoTaskMemOutput"));
    let _ = value.replace_winrt(dynwinrt::WinRTValue::Null).unwrap();
    value.clear_pointer_provenance();
  }

  #[test]
  fn owned_handle_delegates_all_six_cleanups_with_thread_affinity_and_retry() {
    use dynwinrt::com::OwnedHandleCleanup;

    // 1. CloseHandle
    let event =
      unsafe { windows::Win32::System::Threading::CreateEventW(None, true, false, None) }.unwrap();
    let mut handle = DynComOwnedHandle::new(event.0 as usize, OwnedHandleCleanup::CloseHandle);
    handle.release().unwrap();
    assert!(handle.is_released());

    // 2. DeleteDC
    let dc = unsafe { windows::Win32::Graphics::Gdi::CreateCompatibleDC(None) };
    assert!(!dc.is_invalid());
    let mut dc_handle = DynComOwnedHandle::new(dc.0 as usize, OwnedHandleCleanup::DeleteDC);
    dc_handle.release().unwrap();
    assert!(dc_handle.is_released());

    // 3. DestroyIcon
    let and_mask = [0xffu8; 32];
    let xor_mask = [0u8; 32];
    let icon = unsafe {
      windows::Win32::UI::WindowsAndMessaging::CreateIcon(
        None,
        16,
        16,
        1,
        1,
        and_mask.as_ptr(),
        xor_mask.as_ptr(),
      )
    }
    .unwrap();
    let mut icon_handle = DynComOwnedHandle::new(icon.0 as usize, OwnedHandleCleanup::DestroyIcon);
    icon_handle.release().unwrap();
    assert!(icon_handle.is_released());

    // 4. DestroyMenu (thread-affine)
    let menu = unsafe { windows::Win32::UI::WindowsAndMessaging::CreatePopupMenu() }.unwrap();
    let menu_handle = DynComOwnedHandle::new(menu.0 as usize, OwnedHandleCleanup::DestroyMenu);
    let mut returned_handle = std::thread::spawn(move || {
      let mut h = menu_handle;
      assert!(h.value().is_err());
      assert!(h.release().is_err());
      assert!(!h.is_released());
      h
    })
    .join()
    .unwrap();
    returned_handle.release().unwrap();
    assert!(returned_handle.is_released());

    // 5. RegCloseKey: invalid handle fails AND retains address for retry
    let mut bad_reg = DynComOwnedHandle::new(0x1234_567b, OwnedHandleCleanup::RegCloseKey);
    assert!(bad_reg.release().is_err());
    assert!(!bad_reg.is_released());
    assert_eq!(bad_reg.value().unwrap().get_u64().1, 0x1234_567b);

    // 6. DeleteObject: invalid handle fails AND retains address for retry
    let mut bad_gdi = DynComOwnedHandle::new(0x0BAD_F00D, OwnedHandleCleanup::DeleteObject);
    assert!(bad_gdi.release().is_err());
    assert!(!bad_gdi.is_released());
    assert_eq!(bad_gdi.value().unwrap().get_u64().1, 0x0BAD_F00D);
  }

  #[test]
  fn takes_and_frees_bstr() {
    let raw = windows::core::BSTR::from("dynwinrt").into_raw();
    let value = DynWinRTValue::from_com_result(
      dynwinrt::WinRTValue::RawPtr(raw as *mut std::ffi::c_void),
      dynwinrt::com::PointerOutputKind::Bstr,
    );

    assert_eq!(take_bstr(&value).unwrap(), "dynwinrt");
    assert!(matches!(&*value.winrt(), dynwinrt::WinRTValue::Null));
  }

  #[test]
  fn managed_com_object_address_is_not_exported() {
    dynwinrt::com::initialize_apartment(dynwinrt::com::ApartmentType::MultiThreaded).unwrap();
    let iid = WinGUID(GUID::from_u128(0x000214f9_0000_0000_c000_000000000046));
    let value = co_create_instance("00021401-0000-0000-c000-000000000046".into(), &iid).unwrap();

    let error = as_pointer_bigint(&value).unwrap_err();
    assert!(error
      .reason
      .contains("Managed COM objects cannot be exported"));
  }

  #[test]
  fn try_cast_distinguishes_no_interface_from_other_errors() {
    dynwinrt::com::initialize_apartment(dynwinrt::com::ApartmentType::MultiThreaded).unwrap();
    let shell_link_iid = WinGUID(GUID::from_u128(0x000214f9_0000_0000_c000_000000000046));
    let value = co_create_instance(
      "00021401-0000-0000-c000-000000000046".into(),
      &shell_link_iid,
    )
    .unwrap();

    assert!(try_cast(&value, &shell_link_iid).unwrap().is_some());
    let unsupported = WinGUID(GUID::from_u128(0xaaaaaaaa_bbbb_cccc_dddd_eeeeeeeeeeee));
    assert!(try_cast(&value, &unsupported).unwrap().is_none());
  }

  #[test]
  fn pointer_sized_values_use_the_current_target_width() {
    let signed = DynCom::isize(BigInt::from(-1i64)).unwrap();
    let unsigned = DynCom::usize(BigInt::from(1u64)).unwrap();
    #[cfg(target_pointer_width = "64")]
    {
      assert!(matches!(&*signed.winrt(), dynwinrt::WinRTValue::I64(-1)));
      assert!(matches!(&*unsigned.winrt(), dynwinrt::WinRTValue::U64(1)));
    }
    #[cfg(target_pointer_width = "32")]
    {
      assert!(matches!(&*signed.winrt(), dynwinrt::WinRTValue::I32(-1)));
      assert!(matches!(&*unsigned.winrt(), dynwinrt::WinRTValue::U32(1)));
    }
  }

  #[test]
  fn iid_pointer_is_owner_backed_and_holds_the_guid() {
    // Regression (#4): iid_pointer must return an OWNER-BACKED value so the
    // boxed GUID is freed on drop/GC — not leak one Box<GUID> per distinct GUID
    // into a process-lifetime static cache. The pre-fix version returned an
    // unowned RawPtr into a static cache (stable address per
    // GUID), so both assertions below fail against it.
    let guid = GUID::from_u128(0xa5caee9b_8708_49d1_8d36_67d25a8da00c);

    let value = iid_pointer(&WinGUID(guid));
    assert!(
      value.has_pointer_owner(),
      "iid_pointer must be owner-backed (NativePointerOwner::Guid) so it frees on drop"
    );
    match &*value.winrt() {
      dynwinrt::WinRTValue::RawPtr(ptr) => {
        assert!(!ptr.is_null());
        let read = unsafe { *(*ptr as *const GUID) };
        assert_eq!(
          read, guid,
          "REFIID pointer must hold the correct GUID bytes"
        );
      }
      _ => panic!("iid_pointer must return a RawPtr"),
    }

    // Two concurrently-live calls for the SAME GUID must allocate distinct
    // boxes (distinct addresses) — proving there is no shared static cache.
    let a = iid_pointer(&WinGUID(guid));
    let b = iid_pointer(&WinGUID(guid));
    let pa = match &*a.winrt() {
      dynwinrt::WinRTValue::RawPtr(p) => *p as usize,
      _ => 0,
    };
    let pb = match &*b.winrt() {
      dynwinrt::WinRTValue::RawPtr(p) => *p as usize,
      _ => 0,
    };
    assert_ne!(
      pa, pb,
      "each iid_pointer call must own its own boxed GUID, not share a static one"
    );
  }

  #[test]
  fn buffer_element_count_allows_reentrant_release_inside_variant_addref_and_release() {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use windows::core::{IUnknown, Interface, GUID, HRESULT};

    #[repr(C)]
    struct ReentrantUnknownVtbl {
      qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
      add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
      release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    #[repr(C)]
    struct ReentrantUnknown {
      vtbl: *const ReentrantUnknownVtbl,
      refs: AtomicU32,
      destroyed: Rc<AtomicUsize>,
      on_add_ref: RefCell<Option<Box<dyn FnOnce()>>>,
      on_release: RefCell<Option<Box<dyn FnOnce()>>>,
    }

    unsafe extern "system" fn qi(
      this: *mut c_void,
      iid: *const GUID,
      out: *mut *mut c_void,
    ) -> HRESULT {
      if *iid == IUnknown::IID {
        add_ref(this);
        *out = this;
        HRESULT(0)
      } else {
        *out = std::ptr::null_mut();
        HRESULT(0x80004002u32 as i32)
      }
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
      let obj = &*(this as *const ReentrantUnknown);
      let next = obj.refs.fetch_add(1, Ordering::Relaxed) + 1;
      let hook = obj.on_add_ref.borrow_mut().take();
      if let Some(hook) = hook {
        hook();
      }
      next
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
      let obj = &*(this as *const ReentrantUnknown);
      let prev = obj.refs.fetch_sub(1, Ordering::Release);
      if prev > 1 {
        let hook = obj.on_release.borrow_mut().take();
        if let Some(hook) = hook {
          hook();
        }
      }
      if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        obj.destroyed.fetch_add(1, Ordering::SeqCst);
        drop(Box::from_raw(this as *mut ReentrantUnknown));
      }
      prev - 1
    }

    static VTBL: ReentrantUnknownVtbl = ReentrantUnknownVtbl {
      qi,
      add_ref,
      release,
    };

    for hook_on_release in [false, true] {
      let destroyed = Rc::new(AtomicUsize::new(0));
      let raw = Box::into_raw(Box::new(ReentrantUnknown {
        vtbl: &VTBL,
        refs: AtomicU32::new(1),
        destroyed: destroyed.clone(),
        on_add_ref: RefCell::new(None),
        on_release: RefCell::new(None),
      }));
      let unknown = unsafe { IUnknown::from_raw(raw.cast()) };
      let variant = DynComVariant::new(dynwinrt::com::VariantValue::from_unknown(Some(&unknown)));
      drop(unknown);
      let array = Rc::new(DynCom::variant_array(vec![&variant]).unwrap());
      drop(variant);
      // Buffer holds the sole COM reference to `ReentrantUnknown`.
      assert_eq!(destroyed.load(Ordering::SeqCst), 0);

      let fired = Rc::new(AtomicUsize::new(0));
      let array_for_hook = array.clone();
      let fired_for_hook = fired.clone();
      let hook: Box<dyn FnOnce()> = Box::new(move || {
        fired_for_hook.fetch_add(1, Ordering::SeqCst);
        array_for_hook.release().unwrap();
      });
      unsafe {
        if hook_on_release {
          *(*raw).on_release.borrow_mut() = Some(hook);
        } else {
          *(*raw).on_add_ref.borrow_mut() = Some(hook);
        }
      }

      let count = DynCom::buffer_element_count_impl(
        None,
        &array,
        &DynComType(dynwinrt::com::Type::variant()),
      )
      .unwrap();
      assert_eq!(count.get_u64(), (false, 1, true));
      assert_eq!(fired.load(Ordering::SeqCst), 1);
      assert!(array.is_released());
      assert!(!array.has_com_payload());
      assert_eq!(destroyed.load(Ordering::SeqCst), 1);
    }
  }

  #[test]
  fn dispatch_invoke_result_allows_reentrant_access_during_variant_release() {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use windows::core::{IUnknown, Interface, GUID, HRESULT};

    #[repr(C)]
    struct ReentrantUnknownVtbl {
      qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
      add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
      release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    #[repr(C)]
    struct ReentrantUnknown {
      vtbl: *const ReentrantUnknownVtbl,
      refs: AtomicU32,
      destroyed: Rc<AtomicUsize>,
      on_release: RefCell<Option<Box<dyn FnOnce()>>>,
    }

    unsafe extern "system" fn qi(
      this: *mut c_void,
      iid: *const GUID,
      out: *mut *mut c_void,
    ) -> HRESULT {
      if *iid == IUnknown::IID {
        add_ref(this);
        *out = this;
        HRESULT(0)
      } else {
        *out = std::ptr::null_mut();
        HRESULT(0x80004002u32 as i32)
      }
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
      let obj = &*(this as *const ReentrantUnknown);
      obj.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
      let obj = &*(this as *const ReentrantUnknown);
      let prev = obj.refs.fetch_sub(1, Ordering::Release);
      if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        let hook = obj.on_release.borrow_mut().take();
        if let Some(hook) = hook {
          hook();
        }
        obj.destroyed.fetch_add(1, Ordering::SeqCst);
        drop(Box::from_raw(this as *mut ReentrantUnknown));
      }
      prev - 1
    }

    static VTBL: ReentrantUnknownVtbl = ReentrantUnknownVtbl {
      qi,
      add_ref,
      release,
    };

    let destroyed = Rc::new(AtomicUsize::new(0));
    let raw = Box::into_raw(Box::new(ReentrantUnknown {
      vtbl: &VTBL,
      refs: AtomicU32::new(1),
      destroyed: destroyed.clone(),
      on_release: RefCell::new(None),
    }));
    let unknown = unsafe { IUnknown::from_raw(raw.cast()) };
    let variant = dynwinrt::com::VariantValue::from_unknown(Some(&unknown));
    drop(unknown);
    // The unclaimed VT_UNKNOWN VARIANT holds the sole COM reference.
    assert_eq!(destroyed.load(Ordering::SeqCst), 0);

    let invoke_result = Rc::new(DynComDispatchInvokeResult {
      hresult: 0,
      state: Storage::new(RefCell::new(DispatchInvokeResultState {
        owner_thread: std::thread::current().id(),
        released: false,
        result: Some(DynWinRTValue::from_com_value(
          dynwinrt::com::Value::Variant(variant),
          dynwinrt::com::PointerOutputKind::None,
        )),
        excep_info: None,
      })),
      arg_err: None,
      finalization_error: None,
    });

    let reentered = Rc::new(AtomicUsize::new(0));
    let result_for_hook = invoke_result.clone();
    let reentered_for_hook = reentered.clone();
    unsafe {
      *(*raw).on_release.borrow_mut() = Some(Box::new(move || {
        reentered_for_hook.fetch_add(1, Ordering::SeqCst);
        assert!(result_for_hook.released());
        let take_err = result_for_hook
          .take_result()
          .err()
          .expect("reentrant take_result must fail after release");
        assert!(
          take_err.reason.contains("released"),
          "unexpected take_result error: {take_err}"
        );
        let excep_err = result_for_hook
          .take_excep_info()
          .err()
          .expect("reentrant take_excep_info must fail after release");
        assert!(
          excep_err.reason.contains("released"),
          "unexpected take_excep_info error: {excep_err}"
        );
        result_for_hook
          .dispose()
          .expect("reentrant dispose must be idempotent without BorrowMutError");
      }));
    }

    assert!(!invoke_result.released());
    invoke_result.dispose().unwrap();
    assert_eq!(reentered.load(Ordering::SeqCst), 1);
    assert!(invoke_result.released());
    assert!(invoke_result
      .take_result()
      .err()
      .expect("take_result must fail after release")
      .reason
      .contains("released"));
    invoke_result.dispose().unwrap();
    assert_eq!(destroyed.load(Ordering::SeqCst), 1);
  }
}
