// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::{
  com_value, scheduled_start, utf16::JsHString, winrt_composition, DynWinRTType, DynWinRTValue,
  DynWinRtCompositionResult, DynWinRtOverrideInterfaceSpec, WinGUID, TABLE,
};
use napi::{
  bindgen_prelude::{BigInt, Either, Function, PromiseRaw, Unknown},
  Env,
};
use napi_derive::napi;
use std::marker::PhantomData;
use windows::core::{IUnknown, Interface, GUID, HRESULT};

native_class! {
  pub struct DynWinRTMethodSig(pub(crate) dynwinrt::MethodSignature);
}
unsafe impl Send for DynWinRTMethodSig {}
unsafe impl Sync for DynWinRTMethodSig {}

#[napi]
impl DynWinRTMethodSig {
  #[napi(constructor)]
  pub fn new() -> Self {
    DynWinRTMethodSig(dynwinrt::MethodSignature::new(&*TABLE))
  }

  /// Add an [in] parameter.
  #[napi]
  pub fn add_in(&self, typ: &DynWinRTType) -> DynWinRTMethodSig {
    DynWinRTMethodSig(self.0.clone().add_in(typ.0.clone()))
  }

  /// Add an [out] parameter.
  #[napi]
  pub fn add_out(&self, typ: &DynWinRTType) -> DynWinRTMethodSig {
    DynWinRTMethodSig(self.0.clone().add_out(typ.0.clone()))
  }

  /// Add a FillArray [out] parameter: caller allocates buffer, callee fills it.
  #[napi]
  pub fn add_out_fill(&self, typ: &DynWinRTType) -> DynWinRTMethodSig {
    DynWinRTMethodSig(self.0.clone().add_out_fill(typ.0.clone()))
  }

  /// Bind a private MethodHandle directly to vtable `vtableIndex` from this
  /// signature without modifying the global IID interface registry.
  #[napi]
  pub fn bind_slot(&self, vtable_index: f64) -> napi::Result<DynWinRTMethodHandle> {
    let slot = crate::js_numbers::js_u32(vtable_index, "vtableIndex")? as usize;
    if slot < 6 {
      return Err(napi::Error::from_reason(format!(
        "bindSlot: vtableIndex {slot} must be >= 6 (after IInspectable)"
      )));
    }
    Ok(DynWinRTMethodHandle(
      dynwinrt::MethodHandle::from_signature(std::sync::Arc::clone(&*TABLE), slot, self.0.clone()),
    ))
  }
}

// ======================================================================
// MethodHandle binding
// ======================================================================

native_class! {
  pub struct DynWinRTMethodHandle(pub(crate) dynwinrt::MethodHandle);
}
unsafe impl Send for DynWinRTMethodHandle {}
unsafe impl Sync for DynWinRTMethodHandle {}

const E_INVALIDARG: HRESULT = HRESULT(0x80070057u32 as i32);

enum BorrowedRawReceiver<'a> {
  Borrowed(*mut std::ffi::c_void, PhantomData<&'a IUnknown>),
  Owned(IUnknown),
}

impl BorrowedRawReceiver<'_> {
  #[inline]
  fn as_raw(&self) -> *mut std::ffi::c_void {
    match self {
      Self::Borrowed(raw, _) => *raw,
      Self::Owned(object) => object.as_raw(),
    }
  }
}

#[inline]
fn checked_object_raw(obj: &DynWinRTValue, error: &str) -> napi::Result<*mut std::ffi::c_void> {
  match obj.checked_winrt_value()? {
    dynwinrt::WinRTValue::Object(o) => {
      let raw = o.as_raw();
      if raw.is_null() {
        Err(napi::Error::from_reason(error))
      } else {
        Ok(raw)
      }
    }
    _ => Err(napi::Error::from_reason(error)),
  }
}

#[inline]
fn borrow_object_receiver<'a>(
  obj: &'a DynWinRTValue,
  error: &str,
) -> napi::Result<BorrowedRawReceiver<'a>> {
  match obj.checked_winrt_value()? {
    dynwinrt::WinRTValue::Object(o) => {
      let raw = o.as_raw();
      if raw.is_null() {
        Err(napi::Error::from_reason(error))
      } else {
        Ok(BorrowedRawReceiver::Borrowed(raw, PhantomData))
      }
    }
    dynwinrt::WinRTValue::Async(a) => a
      .info
      .cast::<IUnknown>()
      .ok()
      .filter(|object| !object.as_raw().is_null())
      .map(BorrowedRawReceiver::Owned)
      .ok_or_else(|| napi::Error::from_reason(error)),
    _ => Err(napi::Error::from_reason(error)),
  }
}

#[inline]
fn query_receiver_on_iid_raw(
  method: &dynwinrt::MethodHandle,
  obj: &DynWinRTValue,
  iid: &WinGUID,
  error: &str,
) -> napi::Result<Result<IUnknown, windows::core::Error>> {
  let registered_iid = method.interface_iid();
  if registered_iid != GUID::zeroed() && registered_iid != iid.0 {
    return Err(napi::Error::from_reason(
      "get_*_on_iid: iid does not match the method handle's registered interface IID",
    ));
  }
  let mut queried = std::ptr::null_mut();
  let hr = match obj.checked_winrt_value()? {
    dynwinrt::WinRTValue::Object(object) => {
      if object.as_raw().is_null() {
        return Err(napi::Error::from_reason(error));
      }
      unsafe { object.query(&iid.0, &mut queried) }
    }
    dynwinrt::WinRTValue::Async(async_info) => unsafe {
      async_info.info.query(&iid.0, &mut queried)
    },
    _ => return Err(napi::Error::from_reason(error)),
  };
  if let Err(err) = hr.ok() {
    return Ok(Err(err));
  }
  if queried.is_null() {
    return Err(napi::Error::from_reason(
      "QueryInterface returned a null pointer",
    ));
  }
  Ok(Ok(unsafe { IUnknown::from_raw(queried) }))
}

#[inline]
fn query_receiver_on_iid(
  env: Env,
  method: &dynwinrt::MethodHandle,
  obj: &DynWinRTValue,
  iid: &WinGUID,
  error: &str,
) -> napi::Result<IUnknown> {
  query_receiver_on_iid_raw(method, obj, iid, error)?.map_err(|e| {
    crate::winrt_error::throw_dynwinrt_context(
      env,
      dynwinrt::Error::WindowsError(e),
      "QueryInterface failed",
    )
  })
}

fn checked_winrt_args(args: &[&DynWinRTValue]) -> napi::Result<Vec<dynwinrt::WinRTValue>> {
  args
    .iter()
    .map(|arg| arg.checked_winrt_value().cloned())
    .collect()
}

#[inline]
fn invoke_single_or_first(
  handle: &dynwinrt::MethodHandle,
  raw: *mut std::ffi::c_void,
  args: &[dynwinrt::WinRTValue],
) -> dynwinrt::Result<Option<dynwinrt::WinRTValue>> {
  match handle.invoke_single(raw, args) {
    Ok(value) => Ok(value),
    Err(dynwinrt::Error::WindowsError(err))
      if err.code() == E_INVALIDARG
        && err
          .message()
          .contains("invoke_single requires a method with at most one output parameter") =>
    {
      Ok(handle.invoke(raw, args)?.into_iter().next())
    }
    Err(err) => Err(err),
  }
}

#[inline]
fn invoke_single_value(
  env: Env,
  method: &dynwinrt::MethodHandle,
  obj: &DynWinRTValue,
  not_object_error: &str,
  no_result_error: &str,
  args: &[dynwinrt::WinRTValue],
) -> napi::Result<DynWinRTValue> {
  let receiver = borrow_object_receiver(obj, not_object_error)?;
  let raw = receiver.as_raw();
  let is_create_ref = method.is_memory_buffer_create_reference();
  let result = method
    .invoke_single(raw, args)
    .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?
    .ok_or_else(|| napi::Error::from_reason(no_result_error))?;
  let mut value = DynWinRTValue::new(result);
  attach_memory_buffer_parent(is_create_ref, raw, &mut value);
  Ok(value)
}

fn attach_memory_buffer_parent(
  is_create_ref: bool,
  receiver_raw: *mut std::ffi::c_void,
  result: &mut DynWinRTValue,
) {
  if !is_create_ref || result.winrt().as_object().is_none() {
    return;
  }
  if let Some(receiver) = unsafe { IUnknown::from_raw_borrowed(&receiver_raw) } {
    if let Ok(weak) = receiver.downgrade() {
      result.set_memory_buffer_parent(Some(std::sync::Arc::new(weak)));
    }
  }
}

#[napi]
impl DynWinRTMethodHandle {
  /// Invoke this method on a COM object.
  #[napi]
  pub fn invoke(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    args: Vec<&DynWinRTValue>,
  ) -> napi::Result<DynWinRTValue> {
    let raw = checked_object_raw(obj, "invoke() requires an Object value")?;
    let is_create_ref = self.0.is_memory_buffer_create_reference();
    let _leases = com_value::collect_invocation_leases(&args)?;
    let result = match args.as_slice() {
      [] => invoke_single_or_first(&self.0, raw, &[]),
      [arg0] => {
        let arg0 = arg0.checked_winrt_value()?;
        invoke_single_or_first(&self.0, raw, std::slice::from_ref(arg0))
      }
      many => {
        let wrt_args = checked_winrt_args(many)?;
        invoke_single_or_first(&self.0, raw, &wrt_args)
      }
    }
    .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?;
    match result {
      None => Ok(DynWinRTValue::new(dynwinrt::WinRTValue::I32(0))),
      Some(value) => {
        let mut value = DynWinRTValue::new(value);
        attach_memory_buffer_parent(is_create_ref, raw, &mut value);
        Ok(value)
      }
    }
  }

  /// Schedule a blocking WinUI Application.Start invocation after the current
  /// JavaScript callback unwinds.
  #[napi]
  pub fn invoke_scheduled<'env>(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    args: Vec<&DynWinRTValue>,
  ) -> napi::Result<PromiseRaw<'env, ()>> {
    let target = obj.checked_winrt_value()?.clone();
    let leases = com_value::collect_invocation_leases(&args)?;
    let wrt_args = checked_winrt_args(&args)?;
    scheduled_start::schedule(env, self.0.clone(), target, wrt_args, leases)
  }

  /// Like `invoke`, but returns all out-parameters as an array.
  /// Used for methods with multiple out params (e.g. IVector.IndexOf → [u32 index, bool found]).
  #[napi]
  pub fn invoke_all(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    args: Vec<&DynWinRTValue>,
  ) -> napi::Result<Vec<DynWinRTValue>> {
    let raw = checked_object_raw(obj, "invoke_all() requires an Object value")?;
    let is_create_ref = self.0.is_memory_buffer_create_reference();
    let _leases = com_value::collect_invocation_leases(&args)?;
    let wrt_args = checked_winrt_args(&args)?;
    let results = self
      .0
      .invoke(raw, &wrt_args)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?;
    let mut wrapped: Vec<DynWinRTValue> = results.into_iter().map(DynWinRTValue::new).collect();
    if let Some(first) = wrapped.first_mut() {
      attach_memory_buffer_parent(is_create_ref, raw, first);
    }
    Ok(wrapped)
  }

  /// Invoke a WinRT composable factory with a runtime-provided outer host and
  /// optional metadata-described local overrides.
  #[napi]
  #[allow(clippy::too_many_arguments)]
  pub fn invoke_composed<'env>(
    &self,
    env: &'env Env,
    factory: &DynWinRTValue,
    args: Vec<&DynWinRTValue>,
    outer_index: f64,
    inner_output_index: f64,
    instance_output_index: f64,
    agile: Option<bool>,
    overrides: Option<Vec<DynWinRtOverrideInterfaceSpec<'_>>>,
    #[napi(
      ts_arg_type = "((interfaceIndex: number, vtableIndex: number, args: DynWinRtValue[]) => DynWinRtValue[]) | null"
    )]
    callback: Option<Function<'_, (), Unknown<'_>>>,
  ) -> napi::Result<DynWinRtCompositionResult<'env>> {
    winrt_composition::invoke_composed(
      env,
      &self.0,
      factory,
      args,
      outer_index,
      inner_output_index,
      instance_output_index,
      agile,
      overrides,
      callback,
    )
  }

  // --- Fast paths: skip Vec alloc + skip DynWinRTValue wrapping for result ---

  /// Getter → string (0 args, returns JS string directly via UTF-16, zero Vec allocation)
  #[napi(ts_return_type = "string")]
  pub fn get_string(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<JsHString> {
    let receiver = borrow_object_receiver(obj, "get_string: not an Object")?;
    self
      .0
      .call_getter_hstring(receiver.as_raw())
      .map(JsHString)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → i32 (0 args, returns JS number directly, zero Vec allocation)
  #[napi]
  pub fn get_i32(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<i32> {
    let receiver = borrow_object_receiver(obj, "get_i32: not an Object")?;
    self
      .0
      .call_getter_i32(receiver.as_raw())
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → u32 (0 args, returns JS number directly, zero Vec allocation)
  #[napi]
  pub fn get_u32(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<u32> {
    let receiver = borrow_object_receiver(obj, "get_u32: not an Object")?;
    self
      .0
      .call_getter_u32(receiver.as_raw())
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → i64 (0 args, returns JS bigint directly, zero Vec allocation)
  #[napi]
  pub fn get_i64(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<BigInt> {
    let receiver = borrow_object_receiver(obj, "get_i64: not an Object")?;
    self
      .0
      .call_getter_i64(receiver.as_raw())
      .map(BigInt::from)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → u64 (0 args, returns JS bigint directly, zero Vec allocation)
  #[napi]
  pub fn get_u64(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<BigInt> {
    let receiver = borrow_object_receiver(obj, "get_u64: not an Object")?;
    self
      .0
      .call_getter_u64(receiver.as_raw())
      .map(BigInt::from)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → f32 (0 args, returns JS number directly, zero Vec allocation)
  #[napi]
  pub fn get_f32(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<f64> {
    let receiver = borrow_object_receiver(obj, "get_f32: not an Object")?;
    self
      .0
      .call_getter_f32(receiver.as_raw())
      .map(f64::from)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → f64 (0 args, returns JS number directly, zero Vec allocation)
  #[napi]
  pub fn get_f64(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<f64> {
    let receiver = borrow_object_receiver(obj, "get_f64: not an Object")?;
    self
      .0
      .call_getter_f64(receiver.as_raw())
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → bool (0 args, returns JS boolean directly, zero Vec allocation)
  #[napi]
  pub fn get_bool(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<bool> {
    let receiver = borrow_object_receiver(obj, "get_bool: not an Object")?;
    self
      .0
      .call_getter_bool(receiver.as_raw())
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → DynWinRTValue (0 args, returns wrapped object, zero Vec allocation)
  #[napi]
  pub fn get_obj(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<DynWinRTValue> {
    let receiver = borrow_object_receiver(obj, "get_obj: not an Object")?;
    let raw = receiver.as_raw();
    let is_create_ref = self.0.is_memory_buffer_create_reference();
    let mut value = self
      .0
      .call_getter_object(raw)
      .map(DynWinRTValue::new)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?;
    attach_memory_buffer_parent(is_create_ref, raw, &mut value);
    Ok(value)
  }

  // --- Fused non-default interface getters: QI + call + deterministic Release in Rust ---

  #[napi(ts_return_type = "string")]
  pub fn get_string_on_iid(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    iid: &WinGUID,
  ) -> napi::Result<JsHString> {
    let queried =
      query_receiver_on_iid(env, &self.0, obj, iid, "get_string_on_iid: not an Object")?;
    self
      .0
      .call_getter_hstring(queried.as_raw())
      .map(JsHString)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn get_i32_on_iid(&self, env: Env, obj: &DynWinRTValue, iid: &WinGUID) -> napi::Result<i32> {
    let queried = query_receiver_on_iid(env, &self.0, obj, iid, "get_i32_on_iid: not an Object")?;
    self
      .0
      .call_getter_i32(queried.as_raw())
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn get_bool_on_iid(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    iid: &WinGUID,
  ) -> napi::Result<bool> {
    let queried = query_receiver_on_iid(env, &self.0, obj, iid, "get_bool_on_iid: not an Object")?;
    self
      .0
      .call_getter_bool(queried.as_raw())
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn get_u32_on_iid(&self, env: Env, obj: &DynWinRTValue, iid: &WinGUID) -> napi::Result<u32> {
    let queried = query_receiver_on_iid(env, &self.0, obj, iid, "get_u32_on_iid: not an Object")?;
    self
      .0
      .call_getter_u32(queried.as_raw())
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn get_f64_on_iid(&self, env: Env, obj: &DynWinRTValue, iid: &WinGUID) -> napi::Result<f64> {
    let queried = query_receiver_on_iid(env, &self.0, obj, iid, "get_f64_on_iid: not an Object")?;
    self
      .0
      .call_getter_f64(queried.as_raw())
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn get_obj_on_iid(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    iid: &WinGUID,
  ) -> napi::Result<DynWinRTValue> {
    let queried = query_receiver_on_iid(env, &self.0, obj, iid, "get_obj_on_iid: not an Object")?;
    let raw = queried.as_raw();
    let is_create_ref = self.0.is_memory_buffer_create_reference();
    let mut value = self
      .0
      .call_getter_object(raw)
      .map(DynWinRTValue::new)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?;
    attach_memory_buffer_parent(is_create_ref, raw, &mut value);
    Ok(value)
  }

  // --- Fast setters ---

  #[napi]
  pub fn set_hstring(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    #[napi(ts_arg_type = "string")] value: JsHString,
  ) -> napi::Result<()> {
    let receiver = borrow_object_receiver(obj, "set_hstring: not an Object")?;
    self
      .0
      .call_setter_hstring(receiver.as_raw(), &value.0)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_bool(&self, env: Env, obj: &DynWinRTValue, value: bool) -> napi::Result<()> {
    let receiver = borrow_object_receiver(obj, "set_bool: not an Object")?;
    self
      .0
      .call_setter_bool(receiver.as_raw(), value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_i32(&self, env: Env, obj: &DynWinRTValue, value: f64) -> napi::Result<()> {
    let value = crate::js_numbers::js_i32(value, "setI32")?;
    let receiver = borrow_object_receiver(obj, "set_i32: not an Object")?;
    self
      .0
      .call_setter_i32(receiver.as_raw(), value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_u32(&self, env: Env, obj: &DynWinRTValue, value: f64) -> napi::Result<()> {
    let value = crate::js_numbers::js_u32(value, "setU32")?;
    let receiver = borrow_object_receiver(obj, "set_u32: not an Object")?;
    self
      .0
      .call_setter_u32(receiver.as_raw(), value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_i64(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    value: Either<BigInt, f64>,
  ) -> napi::Result<()> {
    let value = crate::js_numbers::js_i64(value, "setI64")?;
    let receiver = borrow_object_receiver(obj, "set_i64: not an Object")?;
    self
      .0
      .call_setter_i64(receiver.as_raw(), value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_u64(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    value: Either<BigInt, f64>,
  ) -> napi::Result<()> {
    let value = crate::js_numbers::js_u64(value, "setU64")?;
    let receiver = borrow_object_receiver(obj, "set_u64: not an Object")?;
    self
      .0
      .call_setter_u64(receiver.as_raw(), value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_f32(&self, env: Env, obj: &DynWinRTValue, value: f64) -> napi::Result<()> {
    let value = crate::js_numbers::js_f32(value, "setF32")?;
    let receiver = borrow_object_receiver(obj, "set_f32: not an Object")?;
    self
      .0
      .call_setter_f32(receiver.as_raw(), value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_f64(&self, env: Env, obj: &DynWinRTValue, value: f64) -> napi::Result<()> {
    let receiver = borrow_object_receiver(obj, "set_f64: not an Object")?;
    self
      .0
      .call_setter_f64(receiver.as_raw(), value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_obj(&self, env: Env, obj: &DynWinRTValue, value: &DynWinRTValue) -> napi::Result<()> {
    let receiver = borrow_object_receiver(obj, "set_obj: not an Object")?;
    let _leases = com_value::collect_invocation_leases(&[value])?;
    let arg = value.checked_winrt_value()?;
    self
      .0
      .call_setter_object(receiver.as_raw(), arg)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  // --- Typed 1-in & 2-in direct invokes ---

  /// 1-arg invoke with hstring input → DynWinRTValue result
  #[napi]
  pub fn invoke_hstring(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    #[napi(ts_arg_type = "string")] arg: JsHString,
  ) -> napi::Result<DynWinRTValue> {
    invoke_single_value(
      env,
      &self.0,
      obj,
      "invoke_hstring: not an Object",
      "invoke_hstring: no result",
      &[dynwinrt::WinRTValue::HString(arg.0)],
    )
  }

  /// 1-arg invoke with hstring input → JS string directly (via UTF-16)
  #[napi(ts_return_type = "string")]
  pub fn invoke_hstring_to_string(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    #[napi(ts_arg_type = "string")] arg: JsHString,
  ) -> napi::Result<JsHString> {
    let receiver = borrow_object_receiver(obj, "invoke_hstring_to_string: not an Object")?;
    let result = self
      .0
      .invoke_single(receiver.as_raw(), &[dynwinrt::WinRTValue::HString(arg.0)])
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?
      .ok_or_else(|| napi::Error::from_reason("invoke_hstring_to_string: no result"))?;
    match result {
      dynwinrt::WinRTValue::HString(hs) => Ok(JsHString(hs)),
      other => Err(napi::Error::from_reason(format!(
        "invoke_hstring_to_string: expected HString result, got {:?}",
        other.get_type_kind()
      ))),
    }
  }

  /// 2-arg invoke with two hstring inputs → DynWinRTValue result
  #[napi]
  pub fn invoke_2_hstring(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    #[napi(ts_arg_type = "string")] arg1: JsHString,
    #[napi(ts_arg_type = "string")] arg2: JsHString,
  ) -> napi::Result<DynWinRTValue> {
    invoke_single_value(
      env,
      &self.0,
      obj,
      "invoke_2_hstring: not an Object",
      "invoke_2_hstring: no result",
      &[
        dynwinrt::WinRTValue::HString(arg1.0),
        dynwinrt::WinRTValue::HString(arg2.0),
      ],
    )
  }

  /// 1-arg invoke with i32 input → DynWinRTValue result
  #[napi]
  pub fn invoke_i32(&self, env: Env, obj: &DynWinRTValue, arg: f64) -> napi::Result<DynWinRTValue> {
    let arg = crate::js_numbers::js_i32(arg, "invokeI32")?;
    invoke_single_value(
      env,
      &self.0,
      obj,
      "invoke_i32: not an Object",
      "invoke_i32: no result",
      &[dynwinrt::WinRTValue::I32(arg)],
    )
  }

  /// 1-arg invoke with u32 input → DynWinRTValue result
  #[napi]
  pub fn invoke_u32(&self, env: Env, obj: &DynWinRTValue, arg: f64) -> napi::Result<DynWinRTValue> {
    let arg = crate::js_numbers::js_u32(arg, "invokeU32")?;
    invoke_single_value(
      env,
      &self.0,
      obj,
      "invoke_u32: not an Object",
      "invoke_u32: no result",
      &[dynwinrt::WinRTValue::U32(arg)],
    )
  }

  /// 1-arg invoke with f64 input → DynWinRTValue result
  #[napi]
  pub fn invoke_f64(&self, env: Env, obj: &DynWinRTValue, arg: f64) -> napi::Result<DynWinRTValue> {
    invoke_single_value(
      env,
      &self.0,
      obj,
      "invoke_f64: not an Object",
      "invoke_f64: no result",
      &[dynwinrt::WinRTValue::F64(arg)],
    )
  }

  /// 1-arg invoke with bool input → DynWinRTValue result
  #[napi]
  pub fn invoke_bool(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    arg: bool,
  ) -> napi::Result<DynWinRTValue> {
    invoke_single_value(
      env,
      &self.0,
      obj,
      "invoke_bool: not an Object",
      "invoke_bool: no result",
      &[dynwinrt::WinRTValue::Bool(arg)],
    )
  }

  /// 1-arg invoke with object/null DynWinRTValue input → DynWinRTValue result
  #[napi]
  pub fn invoke_obj(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    arg: &DynWinRTValue,
  ) -> napi::Result<DynWinRTValue> {
    let _leases = com_value::collect_invocation_leases(&[arg])?;
    let arg = arg.checked_winrt_value()?;
    invoke_single_value(
      env,
      &self.0,
      obj,
      "invoke_obj: not an Object",
      "invoke_obj: no result",
      std::slice::from_ref(arg),
    )
  }

  /// 1-arg invoke with object/null DynWinRTValue input → JS boolean directly
  #[napi]
  pub fn invoke_obj_to_bool(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    arg: &DynWinRTValue,
  ) -> napi::Result<bool> {
    let receiver = borrow_object_receiver(obj, "invoke_obj_to_bool: not an Object")?;
    let _leases = com_value::collect_invocation_leases(&[arg])?;
    let arg = arg.checked_winrt_value()?;
    let result = self
      .0
      .invoke_single(receiver.as_raw(), std::slice::from_ref(arg))
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?
      .ok_or_else(|| napi::Error::from_reason("invoke_obj_to_bool: no result"))?;
    match result {
      dynwinrt::WinRTValue::Bool(value) => Ok(value),
      other => Err(napi::Error::from_reason(format!(
        "invoke_obj_to_bool: expected Bool result, got {:?}",
        other.get_type_kind()
      ))),
    }
  }
}

// ======================================================================
// Raw N-API fast getters — bypass napi-rs macro layer entirely
// ======================================================================
//
// These use napi_sys to unwrap napi-rs managed objects directly,
// call dynwinrt's zero-alloc getter path, and return JS primitives.
// Registered as standalone functions: rawGetString(method, obj) → string

// Standalone #[napi] functions — same zero-alloc getter path as methods,
// but as free functions for benchmark comparison.
// napi-rs overhead here: unwrap 2 class refs + return primitive.

/// rawGetString(methodHandle, objValue) → string
#[napi(ts_return_type = "string")]
pub fn raw_get_string(
  env: Env,
  method: &DynWinRTMethodHandle,
  #[napi(ts_arg_type = "DynWinRtValue")] obj: &DynWinRTValue,
) -> napi::Result<JsHString> {
  let raw = checked_object_raw(obj, "not an Object")?;
  method
    .0
    .call_getter_hstring(raw)
    .map(JsHString)
    .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
}

/// rawGetI32(methodHandle, objValue) → number
#[napi]
pub fn raw_get_i32(
  env: Env,
  method: &DynWinRTMethodHandle,
  #[napi(ts_arg_type = "DynWinRtValue")] obj: &DynWinRTValue,
) -> napi::Result<i32> {
  let raw = checked_object_raw(obj, "not an Object")?;
  method
    .0
    .call_getter_i32(raw)
    .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::ffi::c_void;
  use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
  use std::sync::Arc;

  const TARGET_IID: GUID = GUID::from_u128(0x7c8f1122_3344_5566_7788_99aabbccddee);
  const OTHER_IID: GUID = GUID::from_u128(0x11223344_5566_7788_99aa_bbccddeeff00);

  #[repr(C)]
  struct CountingVtbl {
    query_interface:
      unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_iids: unsafe extern "system" fn(*mut c_void, *mut u32, *mut *mut GUID) -> HRESULT,
    get_runtime_class_name: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    get_trust_level: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
    get_value: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
  }

  #[repr(C)]
  struct CountingObject {
    vtbl: *const CountingVtbl,
    refs: AtomicU32,
    add_ref_calls: AtomicUsize,
    release_calls: AtomicUsize,
    qi_calls: AtomicUsize,
  }

  static COUNTING_VTBL: CountingVtbl = CountingVtbl {
    query_interface: counting_qi,
    add_ref: counting_add_ref,
    release: counting_release,
    get_iids: counting_stub_iids,
    get_runtime_class_name: counting_stub_name,
    get_trust_level: counting_stub_trust,
    get_value: counting_get_value,
  };

  unsafe extern "system" fn counting_qi(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
  ) -> HRESULT {
    let obj = unsafe { &*this.cast::<CountingObject>() };
    obj.qi_calls.fetch_add(1, Ordering::Relaxed);
    let requested = unsafe { *iid };
    if requested == IUnknown::IID || requested == TARGET_IID {
      obj.add_ref_calls.fetch_add(1, Ordering::Relaxed);
      obj.refs.fetch_add(1, Ordering::Relaxed);
      unsafe { *out = this };
      HRESULT(0)
    } else {
      unsafe { *out = std::ptr::null_mut() };
      HRESULT(0x80004002u32 as i32)
    }
  }

  unsafe extern "system" fn counting_add_ref(this: *mut c_void) -> u32 {
    let obj = unsafe { &*this.cast::<CountingObject>() };
    obj.add_ref_calls.fetch_add(1, Ordering::Relaxed);
    obj.refs.fetch_add(1, Ordering::Relaxed) + 1
  }

  unsafe extern "system" fn counting_release(this: *mut c_void) -> u32 {
    let obj = unsafe { &*this.cast::<CountingObject>() };
    obj.release_calls.fetch_add(1, Ordering::Relaxed);
    let prev = obj.refs.fetch_sub(1, Ordering::Release);
    if prev == 1 {
      std::sync::atomic::fence(Ordering::Acquire);
      drop(unsafe { Box::from_raw(this.cast::<CountingObject>()) });
      0
    } else {
      prev - 1
    }
  }

  unsafe extern "system" fn counting_stub_iids(
    _: *mut c_void,
    _: *mut u32,
    _: *mut *mut GUID,
  ) -> HRESULT {
    HRESULT(0x80004001u32 as i32)
  }

  unsafe extern "system" fn counting_stub_name(_: *mut c_void, _: *mut *mut c_void) -> HRESULT {
    HRESULT(0x80004001u32 as i32)
  }

  unsafe extern "system" fn counting_stub_trust(_: *mut c_void, _: *mut i32) -> HRESULT {
    HRESULT(0x80004001u32 as i32)
  }

  unsafe extern "system" fn counting_get_value(_: *mut c_void, out: *mut i32) -> HRESULT {
    unsafe { *out = 42 };
    HRESULT(0)
  }

  #[test]
  fn borrow_object_receiver_skips_addref_and_on_iid_releases_deterministically() {
    let raw = Box::into_raw(Box::new(CountingObject {
      vtbl: &COUNTING_VTBL,
      refs: AtomicU32::new(1),
      add_ref_calls: AtomicUsize::new(0),
      release_calls: AtomicUsize::new(0),
      qi_calls: AtomicUsize::new(0),
    }));
    let value = DynWinRTValue::new(dynwinrt::WinRTValue::Object(unsafe {
      IUnknown::from_raw(raw.cast())
    }));
    let table = dynwinrt::MetadataTable::new();
    let iface = table
      .register_interface("ICountingFastPathTest", TARGET_IID)
      .add_method(
        "get_Value",
        dynwinrt::MethodSignature::new(&table).add_out(table.i32_type()),
      );
    let handle = iface.method(6).expect("bound slot 6");

    // 1. Borrowed receiver performs 0 AddRef / 0 Release / 0 QI.
    {
      let receiver = borrow_object_receiver(&value, "not an Object").expect("borrowed receiver");
      assert_eq!(handle.call_getter_i32(receiver.as_raw()).unwrap(), 42);
    }
    let counter = unsafe { &*raw };
    assert_eq!(counter.add_ref_calls.load(Ordering::Relaxed), 0);
    assert_eq!(counter.release_calls.load(Ordering::Relaxed), 0);
    assert_eq!(counter.qi_calls.load(Ordering::Relaxed), 0);
    assert_eq!(counter.refs.load(Ordering::Relaxed), 1);

    // 2. Registered-IID mismatch fails closed BEFORE calling QueryInterface.
    let mismatch = query_receiver_on_iid_raw(&handle, &value, &WinGUID(OTHER_IID), "not an Object");
    assert!(mismatch.is_err());
    assert_eq!(counter.qi_calls.load(Ordering::Relaxed), 0);

    // 3. Matching IID performs exactly 1 QI/AddRef and releases deterministically on drop.
    {
      let queried =
        query_receiver_on_iid_raw(&handle, &value, &WinGUID(TARGET_IID), "not an Object")
          .expect("valid iid")
          .expect("QI succeeded");
      assert_eq!(counter.refs.load(Ordering::Relaxed), 2);
      assert_eq!(handle.call_getter_i32(queried.as_raw()).unwrap(), 42);
    }
    assert_eq!(counter.qi_calls.load(Ordering::Relaxed), 1);
    assert_eq!(counter.add_ref_calls.load(Ordering::Relaxed), 1);
    assert_eq!(counter.release_calls.load(Ordering::Relaxed), 1);
    assert_eq!(counter.refs.load(Ordering::Relaxed), 1);

    // 4. Standalone bindSlot handle (GUID::zeroed) permits explicit IID and propagates E_NOINTERFACE.
    let unbound = dynwinrt::MethodHandle::from_signature(
      Arc::clone(&table),
      6,
      dynwinrt::MethodSignature::new(&table).add_out(table.i32_type()),
    );
    let err = query_receiver_on_iid_raw(&unbound, &value, &WinGUID(OTHER_IID), "not an Object")
      .expect("valid call")
      .expect_err("OTHER_IID is unsupported");
    assert_eq!(err.code(), HRESULT(0x80004002u32 as i32));
    assert_eq!(counter.refs.load(Ordering::Relaxed), 1);

    drop(value);
  }
}
