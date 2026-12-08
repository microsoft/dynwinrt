// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::{
  com_value, scheduled_start, winrt_composition, DynWinRTType, DynWinRTValue,
  DynWinRtCompositionResult, DynWinRtOverrideInterfaceSpec, TABLE,
};
use napi::{
  bindgen_prelude::{Function, PromiseRaw, Unknown},
  Env,
};
use napi_derive::napi;
use windows::core::{Interface, HSTRING};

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

fn checked_object_raw(obj: &DynWinRTValue, error: &str) -> napi::Result<*mut std::ffi::c_void> {
  match obj.checked_winrt_value()? {
    dynwinrt::WinRTValue::Object(o) => Ok(o.as_raw()),
    _ => Err(napi::Error::from_reason(error)),
  }
}

fn checked_as_object_raw(obj: &DynWinRTValue, error: &str) -> napi::Result<*mut std::ffi::c_void> {
  obj
    .checked_winrt_value()?
    .as_object()
    .map(|object| object.as_raw())
    .ok_or_else(|| napi::Error::from_reason(error))
}

fn checked_winrt_args(args: &[&DynWinRTValue]) -> napi::Result<Vec<dynwinrt::WinRTValue>> {
  args
    .iter()
    .map(|arg| arg.checked_winrt_value().cloned())
    .collect()
}

fn attach_memory_buffer_parent(
  is_create_ref: bool,
  receiver_raw: *mut std::ffi::c_void,
  result: &mut DynWinRTValue,
) {
  if !is_create_ref || result.winrt().as_object().is_none() {
    return;
  }
  if let Some(receiver) = unsafe { windows::core::IUnknown::from_raw_borrowed(&receiver_raw) } {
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
    let wrt_args = checked_winrt_args(&args)?;
    let results = self
      .0
      .invoke(raw, &wrt_args)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?;
    if results.is_empty() {
      Ok(DynWinRTValue::new(dynwinrt::WinRTValue::I32(0)))
    } else {
      let mut value = DynWinRTValue::new(
        results
          .into_iter()
          .next()
          .ok_or_else(|| napi::Error::from_reason("invoke: method returned no results"))?,
      );
      attach_memory_buffer_parent(is_create_ref, raw, &mut value);
      Ok(value)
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

  /// Getter → string (0 args, returns JS string directly, zero Vec allocation)
  #[napi]
  pub fn get_string(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<String> {
    let raw = checked_as_object_raw(obj, "get_string: not an Object")?;
    let hs = self
      .0
      .call_getter_hstring(raw)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?;
    Ok(hs.to_string())
  }

  /// Getter → i32 (0 args, returns JS number directly, zero Vec allocation)
  #[napi]
  pub fn get_i32(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<i32> {
    let raw = checked_as_object_raw(obj, "get_i32: not an Object")?;
    self
      .0
      .call_getter_i32(raw)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → bool (0 args, returns JS boolean directly, zero Vec allocation)
  #[napi]
  pub fn get_bool(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<bool> {
    let raw = checked_as_object_raw(obj, "get_bool: not an Object")?;
    self
      .0
      .call_getter_bool(raw)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → DynWinRTValue (0 args, returns wrapped object, zero Vec allocation)
  #[napi]
  pub fn get_obj(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<DynWinRTValue> {
    let raw = checked_as_object_raw(obj, "get_obj: not an Object")?;
    let is_create_ref = self.0.is_memory_buffer_create_reference();
    let mut value = self
      .0
      .call_getter_object(raw)
      .map(DynWinRTValue::new)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?;
    attach_memory_buffer_parent(is_create_ref, raw, &mut value);
    Ok(value)
  }

  #[napi]
  pub fn set_hstring(&self, env: Env, obj: &DynWinRTValue, value: String) -> napi::Result<()> {
    let raw = checked_as_object_raw(obj, "set_hstring: not an Object")?;
    self
      .0
      .call_setter_hstring(raw, &HSTRING::from(value))
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_bool(&self, env: Env, obj: &DynWinRTValue, value: bool) -> napi::Result<()> {
    let raw = checked_as_object_raw(obj, "set_bool: not an Object")?;
    self
      .0
      .call_setter_bool(raw, value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_i32(&self, env: Env, obj: &DynWinRTValue, value: f64) -> napi::Result<()> {
    let value = crate::js_numbers::js_i32(value, "setI32")?;
    let raw = checked_as_object_raw(obj, "set_i32: not an Object")?;
    self
      .0
      .call_setter_i32(raw, value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_u32(&self, env: Env, obj: &DynWinRTValue, value: f64) -> napi::Result<()> {
    let value = crate::js_numbers::js_u32(value, "setU32")?;
    let raw = checked_as_object_raw(obj, "set_u32: not an Object")?;
    self
      .0
      .call_setter_u32(raw, value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_f32(&self, env: Env, obj: &DynWinRTValue, value: f64) -> napi::Result<()> {
    let value = crate::js_numbers::js_f32(value, "setF32")?;
    let raw = checked_as_object_raw(obj, "set_f32: not an Object")?;
    self
      .0
      .call_setter_f32(raw, value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_f64(&self, env: Env, obj: &DynWinRTValue, value: f64) -> napi::Result<()> {
    let raw = checked_as_object_raw(obj, "set_f64: not an Object")?;
    self
      .0
      .call_setter_f64(raw, value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// 1-arg invoke with hstring input → DynWinRTValue result
  #[napi]
  pub fn invoke_hstring(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    arg: String,
  ) -> napi::Result<DynWinRTValue> {
    let raw = checked_as_object_raw(obj, "invoke_hstring: not an Object")?;
    let results = self
      .0
      .invoke(raw, &[dynwinrt::WinRTValue::HString(HSTRING::from(arg))])
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?;
    Ok(DynWinRTValue::new(results.into_iter().next().ok_or_else(
      || napi::Error::from_reason("invoke_hstring: no result"),
    )?))
  }

  /// 1-arg invoke with i32 input → DynWinRTValue result
  #[napi]
  pub fn invoke_i32(&self, env: Env, obj: &DynWinRTValue, arg: f64) -> napi::Result<DynWinRTValue> {
    let arg = crate::js_numbers::js_i32(arg, "invokeI32")?;
    let raw = checked_as_object_raw(obj, "invoke_i32: not an Object")?;
    let results = self
      .0
      .invoke(raw, &[dynwinrt::WinRTValue::I32(arg)])
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?;
    Ok(DynWinRTValue::new(results.into_iter().next().ok_or_else(
      || napi::Error::from_reason("invoke_i32: no result"),
    )?))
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
#[napi]
pub fn raw_get_string(
  env: Env,
  method: &DynWinRTMethodHandle,
  #[napi(ts_arg_type = "DynWinRtValue")] obj: &DynWinRTValue,
) -> napi::Result<String> {
  let raw = checked_object_raw(obj, "not an Object")?;
  Ok(
    method
      .0
      .call_getter_hstring(raw)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?
      .to_string(),
  )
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
