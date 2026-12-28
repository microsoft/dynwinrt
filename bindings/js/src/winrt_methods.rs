// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::{
  com_value, scheduled_start,
  utf16::JsHString,
  value::{ObjectOrAsyncReceiver, ReceiverBorrowGuard},
  winrt_composition, DynWinRTType, DynWinRTValue, DynWinRtCompositionResult,
  DynWinRtOverrideInterfaceSpec, WinGUID, TABLE,
};
use napi::{
  bindgen_prelude::{Array, BigInt, Either, FromNapiValue, Function, PromiseRaw, Unknown},
  Env, JsValue, ValueType,
};
use napi_derive::napi;
use windows::core::{IUnknown, Interface, GUID};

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

  /// Keep the full FillArray when a trailing UInt32 output is not a count.
  #[napi]
  pub fn without_fill_count(&self) -> DynWinRTMethodSig {
    DynWinRTMethodSig(self.0.clone().without_fill_count())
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

native_class! {
  /// A factory slot resolved in the calling thread's current apartment.
  pub struct DynWinRTFactoryMethodHandle {
    method: DynWinRTMethodHandle,
    key: crate::activation_factory::Key,
  }
}

impl DynWinRTFactoryMethodHandle {
  fn call<T>(
    &self,
    env: Env,
    invoke: impl FnOnce(&DynWinRTValue) -> napi::Result<T>,
  ) -> napi::Result<T> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let factory = crate::activation_factory::borrow_cached(env, &self.key)?;
    invoke(&factory)
  }
}

// Forward directly to the instance implementation, including its argument
// validation, input leases, result ownership and restricted-error capture.
macro_rules! factory_methods {
  ($($(#[napi($attr:meta)])? fn $name:ident($($(#[napi($param:meta)])? $arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
    #[napi]
    impl DynWinRTFactoryMethodHandle {
      $(
        #[napi $(($attr))?]
        pub fn $name(&self, env: Env, $($(#[napi($param)])? $arg: $ty),*) -> napi::Result<$ret> {
          self.call(env, |factory| self.method.$name(env, factory, $($arg),*))
        }
      )*
    }
  };
}

factory_methods! {
  fn invoke(#[napi(ts_arg_type = "readonly (DynWinRTValue | DynWinRTStruct | readonly unknown[] | number | bigint | boolean | string | null)[]")] args: Array<'_>) -> DynWinRTValue;
  fn invoke_all(#[napi(ts_arg_type = "readonly (DynWinRTValue | DynWinRTStruct | readonly unknown[] | number | bigint | boolean | string | null)[]")] args: Array<'_>) -> Vec<DynWinRTValue>;
  #[napi(ts_return_type = "string")]
  fn get_string() -> JsHString;
  fn get_i32() -> i32;
  fn get_u32() -> u32;
  fn get_i64() -> BigInt;
  fn get_u64() -> BigInt;
  fn get_f32() -> f64;
  fn get_f64() -> f64;
  fn get_bool() -> bool;
  fn get_obj() -> DynWinRTValue;
  fn set_hstring(#[napi(ts_arg_type = "string")] value: JsHString) -> ();
  fn set_bool(value: bool) -> ();
  fn set_i32(value: f64) -> ();
  fn set_u32(value: f64) -> ();
  fn set_i64(value: Either<BigInt, f64>) -> ();
  fn set_u64(value: Either<BigInt, f64>) -> ();
  fn set_f32(value: f64) -> ();
  fn set_f64(value: f64) -> ();
  fn set_obj(value: &DynWinRTValue) -> ();
  fn invoke_hstring(#[napi(ts_arg_type = "string")] arg: JsHString) -> DynWinRTValue;
  #[napi(ts_return_type = "string")]
  fn invoke_hstring_to_string(#[napi(ts_arg_type = "string")] arg: JsHString) -> JsHString;
  fn invoke_2_hstring(#[napi(ts_arg_type = "string")] arg1: JsHString, #[napi(ts_arg_type = "string")] arg2: JsHString) -> DynWinRTValue;
  fn invoke_i32(arg: f64) -> DynWinRTValue;
  fn invoke_u32(arg: f64) -> DynWinRTValue;
  fn invoke_f64(arg: f64) -> DynWinRTValue;
  fn invoke_bool(arg: bool) -> DynWinRTValue;
  fn invoke_obj(arg: &DynWinRTValue) -> DynWinRTValue;
  fn invoke_obj_to_bool(arg: &DynWinRTValue) -> bool;
}

#[napi]
impl DynWinRTFactoryMethodHandle {
  #[napi]
  pub fn invoke_scheduled<'env>(
    &self,
    env: Env,
    #[napi(ts_arg_type = "Array<DynWinRTValue>")] args: Array<'_>,
  ) -> napi::Result<PromiseRaw<'env, ()>> {
    self.call(env, |factory| {
      self.method.invoke_scheduled(env, factory, args)
    })
  }

  #[napi]
  pub fn set_string(
    &self,
    env: Env,
    #[napi(ts_arg_type = "string")] value: JsHString,
  ) -> napi::Result<()> {
    self.set_hstring(env, value)
  }

  #[napi]
  pub fn invoke_i64(&self, env: Env, arg: Either<BigInt, f64>) -> napi::Result<DynWinRTValue> {
    self.call(env, |factory| {
      invoke_single_value(
        env,
        &self.method.0,
        factory,
        "invoke_i64: not an Object",
        "invoke_i64: no result",
        &[dynwinrt::WinRTValue::I64(crate::js_numbers::js_i64(
          arg,
          "invokeI64",
        )?)],
      )
    })
  }

  #[napi]
  pub fn invoke_u64(&self, env: Env, arg: Either<BigInt, f64>) -> napi::Result<DynWinRTValue> {
    self.call(env, |factory| {
      invoke_single_value(
        env,
        &self.method.0,
        factory,
        "invoke_u64: not an Object",
        "invoke_u64: no result",
        &[dynwinrt::WinRTValue::U64(crate::js_numbers::js_u64(
          arg,
          "invokeU64",
        )?)],
      )
    })
  }
}

enum BorrowedRawReceiver<'a> {
  Borrowed(ReceiverBorrowGuard<'a>),
  // Drop the QI reference before unpinning the receiver, even on error.
  Queried {
    object: IUnknown,
    _guard: ReceiverBorrowGuard<'a>,
  },
}

impl BorrowedRawReceiver<'_> {
  #[inline]
  fn as_raw(&self) -> *mut std::ffi::c_void {
    match self {
      Self::Borrowed(guard) => guard.as_raw(),
      Self::Queried { object, .. } => object.as_raw(),
    }
  }
}

#[inline]
fn borrow_object_receiver_raw<'a>(
  method: &dynwinrt::MethodHandle,
  obj: &'a DynWinRTValue,
  error: &str,
) -> napi::Result<Result<BorrowedRawReceiver<'a>, windows::core::Error>> {
  match obj.borrow_object_or_async(error)? {
    ObjectOrAsyncReceiver::Object(guard) => Ok(Ok(BorrowedRawReceiver::Borrowed(guard))),
    ObjectOrAsyncReceiver::Async(guard) => {
      let target_iid = method.interface_iid();
      if target_iid == GUID::zeroed() {
        return Err(napi::Error::from_reason(
          "Cannot invoke an unbound MethodHandle directly on an Async value; cast() to the target interface or use a get*OnIid() fast path",
        ));
      }
      query_pinned_receiver(guard, &target_iid, error)
    }
  }
}

#[inline]
fn borrow_object_receiver<'a>(
  env: Env,
  method: &dynwinrt::MethodHandle,
  obj: &'a DynWinRTValue,
  error: &str,
) -> napi::Result<BorrowedRawReceiver<'a>> {
  borrow_object_receiver_raw(method, obj, error)?.map_err(|e| {
    crate::winrt_error::throw_dynwinrt_context(
      env,
      dynwinrt::Error::WindowsError(e),
      "QueryInterface failed",
    )
  })
}

#[inline]
fn query_receiver_on_iid_raw<'a>(
  method: &dynwinrt::MethodHandle,
  obj: &'a DynWinRTValue,
  iid: &WinGUID,
  error: &str,
) -> napi::Result<Result<BorrowedRawReceiver<'a>, windows::core::Error>> {
  let registered_iid = method.interface_iid();
  if registered_iid != GUID::zeroed() && registered_iid != iid.0 {
    return Err(napi::Error::from_reason(
      "get_*_on_iid: iid does not match the method handle's registered interface IID",
    ));
  }
  let guard = match obj.borrow_object_or_async(error)? {
    ObjectOrAsyncReceiver::Object(guard) | ObjectOrAsyncReceiver::Async(guard) => guard,
  };
  query_pinned_receiver(guard, &iid.0, error)
}

fn query_pinned_receiver<'a>(
  guard: ReceiverBorrowGuard<'a>,
  iid: &GUID,
  error: &str,
) -> napi::Result<Result<BorrowedRawReceiver<'a>, windows::core::Error>> {
  let raw = guard.as_raw();
  let object =
    unsafe { IUnknown::from_raw_borrowed(&raw) }.ok_or_else(|| napi::Error::from_reason(error))?;
  let mut queried = std::ptr::null_mut();
  let hr = unsafe { object.query(iid, &mut queried) };
  if let Err(err) = hr.ok() {
    return Ok(Err(err));
  }
  if queried.is_null() {
    return Err(napi::Error::from_reason(
      "QueryInterface returned a null pointer",
    ));
  }
  Ok(Ok(BorrowedRawReceiver::Queried {
    object: unsafe { IUnknown::from_raw(queried) },
    _guard: guard,
  }))
}

#[inline]
fn query_receiver_on_iid<'a>(
  env: Env,
  method: &dynwinrt::MethodHandle,
  obj: &'a DynWinRTValue,
  iid: &WinGUID,
  error: &str,
) -> napi::Result<BorrowedRawReceiver<'a>> {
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
    .map(|arg| arg.clone_checked_winrt_value())
    .collect()
}

enum Input<'a> {
  Wrapped(&'a DynWinRTValue),
  Plain(dynwinrt::WinRTValue),
}

impl<'a> Input<'a> {
  fn wrapped(&self) -> Option<&'a DynWinRTValue> {
    match self {
      Self::Wrapped(value) => Some(value),
      Self::Plain(_) => None,
    }
  }

  fn into_value(self) -> napi::Result<dynwinrt::WinRTValue> {
    match self {
      Self::Wrapped(value) => value.clone_checked_winrt_value(),
      Self::Plain(value) => Ok(value),
    }
  }
}

fn read_inputs<'a>(
  env: Env,
  method: &dynwinrt::MethodHandle,
  args: Array<'a>,
  pins: &mut Vec<crate::com_input::InputBindings>,
) -> napi::Result<Vec<Input<'a>>> {
  let mut types = method.in_param_types();
  let mut inputs = Vec::new();
  for index in 0..args.len() {
    let item = args
      .get::<Unknown>(index)?
      .ok_or_else(|| napi::Error::from_reason("Missing WinRT value"))?;
    let typ = types.next();
    let kind = item.get_type()?;
    let input = match (kind, typ.as_ref()) {
      (ValueType::Object, Some(typ))
        if matches!(typ.kind(), dynwinrt::TypeKind::Struct(_))
          && (item.is_array()?
            || crate::winrt_implementation::require_instance::<DynWinRTValue>(&item, "")
              .is_err()) =>
      {
        let packed = crate::winrt_struct::read_struct(env, typ, item, 0).map_err(|mut e| {
          e.reason = format!("argument {index}: {}", e.reason);
          e
        })?;
        if let Some(inputs) = packed.inputs {
          pins.push(inputs);
        }
        Input::Plain(dynwinrt::WinRTValue::Struct(packed.data))
      }
      (ValueType::Object, _) => {
        // The array element's local handle roots this checked native reference for the call.
        Input::Wrapped(<&DynWinRTValue>::from_unknown(item).map_err(|e| {
          crate::winrt_error::throw_type_error(
            env,
            format!(
              "argument {index}: expected DynWinRtValue for {:?}: {}",
              typ.as_ref().map(|t| t.kind()),
              e.reason
            ),
          )
        })?)
      }
      _ => {
        let typ = typ.ok_or_else(|| {
          crate::winrt_error::throw_type_error(env, format!("Unexpected argument {index}"))
        })?;
        Input::Plain(plain_value(&typ, item, kind).map_err(|e| {
          crate::winrt_error::throw_type_error(
            env,
            format!("argument {index}: expected {:?}: {}", typ.kind(), e.reason),
          )
        })?)
      }
    };
    inputs.push(input);
  }
  Ok(inputs)
}

pub(crate) fn plain_value(
  typ: &dynwinrt::TypeHandle,
  item: Unknown,
  kind: ValueType,
) -> napi::Result<dynwinrt::WinRTValue> {
  use crate::js_numbers::*;
  use dynwinrt::{TypeKind::*, WinRTValue as V};
  use ValueType as Js;
  let invalid = || napi::Error::from_reason("incompatible input; use an explicit DynWinRtValue");
  Ok(match (typ.kind(), kind) {
    (Bool, Js::Boolean) => V::Bool(bool::from_unknown(item)?),
    (HString, Js::String) => V::HString(JsHString::from_unknown(item)?.0),
    (kind, Js::Null) if kind.is_com_pointer() => V::Null,
    (I64, Js::BigInt | Js::Number) => V::I64(js_i64(Either::from_unknown(item)?, "i64")?),
    (U64, Js::BigInt | Js::Number) => V::U64(js_u64(Either::from_unknown(item)?, "u64")?),
    (expected, Js::Number) => {
      let n = f64::from_unknown(item)?;
      match expected {
        I8 => V::I8(js_i8(n, "i8")?),
        U8 => V::U8(js_u8(n, "u8")?),
        I16 => V::I16(js_i16(n, "i16")?),
        U16 | Char16 => V::U16(js_u16(n, "u16")?),
        I32 => V::I32(js_i32(n, "i32")?),
        U32 => V::U32(js_u32(n, "u32")?),
        HResult => V::HResult(windows::core::HRESULT(js_i32(n, "HRESULT")?)),
        Enum(_) => {
          let value = if typ.underlying_kind() == U32 {
            i64::from(js_u32(n, "enum")?)
          } else {
            i64::from(js_i32(n, "enum")?)
          };
          typ
            .enum_value(value)
            .map_err(|e| napi::Error::from_reason(e.message()))?
        }
        F32 => V::F32(js_f32(n, "f32")?),
        F64 => V::F64(n),
        _ => return Err(invalid()),
      }
    }
    _ => return Err(invalid()),
  })
}

#[inline]
fn invoke_single_or_first(
  handle: &dynwinrt::MethodHandle,
  raw: *mut std::ffi::c_void,
  args: &[dynwinrt::WinRTValue],
) -> dynwinrt::Result<Option<dynwinrt::WinRTValue>> {
  if handle.out_count() <= 1 {
    handle.invoke_single(raw, args)
  } else {
    Ok(handle.invoke(raw, args)?.into_iter().next())
  }
}

#[inline]
fn invoke_first_value(
  env: Env,
  method: &dynwinrt::MethodHandle,
  obj: &DynWinRTValue,
  not_object_error: &str,
  no_result_error: &str,
  args: &[dynwinrt::WinRTValue],
) -> napi::Result<DynWinRTValue> {
  let receiver = borrow_object_receiver(env, method, obj, not_object_error)?;
  let raw = receiver.as_raw();
  let is_create_ref = method.is_memory_buffer_create_reference();
  let result = invoke_single_or_first(method, raw, args)
    .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?
    .ok_or_else(|| napi::Error::from_reason(no_result_error))?;
  let mut value = DynWinRTValue::new(result);
  attach_memory_buffer_parent(is_create_ref, raw, &mut value);
  Ok(value)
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
  let receiver = borrow_object_receiver(env, method, obj, not_object_error)?;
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
  result: &DynWinRTValue,
) {
  if !is_create_ref {
    return;
  }
  let has_object = matches!(
    &*result.winrt(),
    dynwinrt::WinRTValue::Object(o) if !o.as_raw().is_null()
  ) || matches!(&*result.winrt(), dynwinrt::WinRTValue::Async(_));
  if !has_object {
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
  /// Bind metadata only; activation remains lazy and apartment-local.
  #[napi]
  pub fn bind_factory(
    &self,
    class_name: String,
    iid: &WinGUID,
  ) -> napi::Result<DynWinRTFactoryMethodHandle> {
    if iid.0 == GUID::zeroed() || self.0.interface_iid() != iid.0 {
      return Err(napi::Error::from_reason(
        "bindFactory(): iid does not match the method handle's registered interface IID",
      ));
    }
    Ok(DynWinRTFactoryMethodHandle {
      method: DynWinRTMethodHandle(self.0.clone()),
      key: (class_name, Some(iid.0)),
    })
  }

  /// Invoke this method on a COM object.
  #[napi]
  pub fn invoke(
    &self,
    env: Env,
    obj: &DynWinRTValue,
    #[napi(
      ts_arg_type = "readonly (DynWinRTValue | DynWinRTStruct | readonly unknown[] | number | bigint | boolean | string | null)[]"
    )]
    args: Array<'_>,
  ) -> napi::Result<DynWinRTValue> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let mut pins = Vec::new();
    let args = read_inputs(env, &self.0, args, &mut pins)?;
    let receiver = obj.borrow_object_raw("invoke() requires an Object value")?;
    let raw = receiver.as_raw();
    let is_create_ref = self.0.is_memory_buffer_create_reference();
    let _leases = com_value::invocation_leases(args.iter().filter_map(Input::wrapped))?;
    let result = match args.as_slice() {
      [] => invoke_single_or_first(&self.0, raw, &[]),
      [Input::Plain(value)] => invoke_single_or_first(&self.0, raw, std::slice::from_ref(value)),
      [Input::Wrapped(arg0)] => {
        // Borrow under `ActiveBorrowGuard` (zero COM AddRef/Release) while
        // pinning physical lifetime across any synchronous JS reentrant `arg.release()`.
        let borrowed_arg = arg0.borrow_checked_winrt_value()?;
        invoke_single_or_first(&self.0, raw, std::slice::from_ref(&*borrowed_arg))
      }
      [Input::Wrapped(arg0), Input::Wrapped(arg1)] => {
        let owned_args = [
          arg0.clone_checked_winrt_value()?,
          arg1.clone_checked_winrt_value()?,
        ];
        invoke_single_or_first(&self.0, raw, &owned_args)
      }
      _ => {
        let wrt_args = args
          .into_iter()
          .map(Input::into_value)
          .collect::<napi::Result<Vec<_>>>()?;
        invoke_single_or_first(&self.0, raw, &wrt_args)
      }
    }
    .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?;
    match result {
      None => Ok(DynWinRTValue::new(dynwinrt::WinRTValue::I32(0))),
      Some(value) => {
        let value = DynWinRTValue::new(value);
        attach_memory_buffer_parent(is_create_ref, raw, &value);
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
    #[napi(ts_arg_type = "Array<DynWinRTValue>")] args: Array<'_>,
  ) -> napi::Result<PromiseRaw<'env, ()>> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let args = crate::winrt_array::read_values(args)?;
    let target = obj.clone_checked_winrt_value()?;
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
    #[napi(
      ts_arg_type = "readonly (DynWinRTValue | DynWinRTStruct | readonly unknown[] | number | bigint | boolean | string | null)[]"
    )]
    args: Array<'_>,
  ) -> napi::Result<Vec<DynWinRTValue>> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let mut pins = Vec::new();
    let args = read_inputs(env, &self.0, args, &mut pins)?;
    let receiver = obj.borrow_object_raw("invoke_all() requires an Object value")?;
    let raw = receiver.as_raw();
    let is_create_ref = self.0.is_memory_buffer_create_reference();
    let _leases = com_value::invocation_leases(args.iter().filter_map(Input::wrapped))?;
    let wrt_args = args
      .into_iter()
      .map(Input::into_value)
      .collect::<napi::Result<Vec<_>>>()?;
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
    #[napi(ts_arg_type = "Array<DynWinRTValue>")] args: Array<'_>,
    outer_index: f64,
    inner_output_index: f64,
    instance_output_index: f64,
    agile: Option<bool>,
    #[napi(ts_arg_type = "Array<DynWinRtOverrideInterfaceSpec> | undefined | null")]
    overrides: Option<Array<'_>>,
    #[napi(
      ts_arg_type = "((interfaceIndex: number, vtableIndex: number, args: DynWinRtValue[]) => DynWinRtValue[]) | null"
    )]
    callback: Option<Function<'_, (), Unknown<'_>>>,
  ) -> napi::Result<DynWinRtCompositionResult<'env>> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let args = crate::winrt_array::read_values(args)?;
    let overrides = overrides
      .map(crate::winrt_array::read_items::<DynWinRtOverrideInterfaceSpec>)
      .transpose()?;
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
    let receiver = borrow_object_receiver(env, &self.0, obj, "get_string: not an Object")?;
    self
      .0
      .call_getter_hstring(receiver.as_raw())
      .map(JsHString)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → i32 (0 args, returns JS number directly, zero Vec allocation)
  #[napi]
  pub fn get_i32(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<i32> {
    let receiver = borrow_object_receiver(env, &self.0, obj, "get_i32: not an Object")?;
    self
      .0
      .call_getter_i32(receiver.as_raw())
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → u32 (0 args, returns JS number directly, zero Vec allocation)
  #[napi]
  pub fn get_u32(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<u32> {
    let receiver = borrow_object_receiver(env, &self.0, obj, "get_u32: not an Object")?;
    self
      .0
      .call_getter_u32(receiver.as_raw())
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → i64 (0 args, returns JS bigint directly, zero Vec allocation)
  #[napi]
  pub fn get_i64(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<BigInt> {
    let receiver = borrow_object_receiver(env, &self.0, obj, "get_i64: not an Object")?;
    self
      .0
      .call_getter_i64(receiver.as_raw())
      .map(BigInt::from)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → u64 (0 args, returns JS bigint directly, zero Vec allocation)
  #[napi]
  pub fn get_u64(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<BigInt> {
    let receiver = borrow_object_receiver(env, &self.0, obj, "get_u64: not an Object")?;
    self
      .0
      .call_getter_u64(receiver.as_raw())
      .map(BigInt::from)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → f32 (0 args, returns JS number directly, zero Vec allocation)
  #[napi]
  pub fn get_f32(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<f64> {
    let receiver = borrow_object_receiver(env, &self.0, obj, "get_f32: not an Object")?;
    self
      .0
      .call_getter_f32(receiver.as_raw())
      .map(f64::from)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → f64 (0 args, returns JS number directly, zero Vec allocation)
  #[napi]
  pub fn get_f64(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<f64> {
    let receiver = borrow_object_receiver(env, &self.0, obj, "get_f64: not an Object")?;
    self
      .0
      .call_getter_f64(receiver.as_raw())
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → bool (0 args, returns JS boolean directly, zero Vec allocation)
  #[napi]
  pub fn get_bool(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<bool> {
    let receiver = borrow_object_receiver(env, &self.0, obj, "get_bool: not an Object")?;
    self
      .0
      .call_getter_bool(receiver.as_raw())
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Getter → DynWinRTValue (0 args, returns wrapped object, zero Vec allocation)
  #[napi]
  pub fn get_obj(&self, env: Env, obj: &DynWinRTValue) -> napi::Result<DynWinRTValue> {
    let receiver = borrow_object_receiver(env, &self.0, obj, "get_obj: not an Object")?;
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
    let receiver = borrow_object_receiver(env, &self.0, obj, "set_hstring: not an Object")?;
    self
      .0
      .call_setter_hstring(receiver.as_raw(), &value.0)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_bool(&self, env: Env, obj: &DynWinRTValue, value: bool) -> napi::Result<()> {
    let receiver = borrow_object_receiver(env, &self.0, obj, "set_bool: not an Object")?;
    self
      .0
      .call_setter_bool(receiver.as_raw(), value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_i32(&self, env: Env, obj: &DynWinRTValue, value: f64) -> napi::Result<()> {
    let value = crate::js_numbers::js_i32(value, "setI32")?;
    let receiver = borrow_object_receiver(env, &self.0, obj, "set_i32: not an Object")?;
    self
      .0
      .call_setter_i32(receiver.as_raw(), value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_u32(&self, env: Env, obj: &DynWinRTValue, value: f64) -> napi::Result<()> {
    let value = crate::js_numbers::js_u32(value, "setU32")?;
    let receiver = borrow_object_receiver(env, &self.0, obj, "set_u32: not an Object")?;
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
    let receiver = borrow_object_receiver(env, &self.0, obj, "set_i64: not an Object")?;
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
    let receiver = borrow_object_receiver(env, &self.0, obj, "set_u64: not an Object")?;
    self
      .0
      .call_setter_u64(receiver.as_raw(), value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_f32(&self, env: Env, obj: &DynWinRTValue, value: f64) -> napi::Result<()> {
    let value = crate::js_numbers::js_f32(value, "setF32")?;
    let receiver = borrow_object_receiver(env, &self.0, obj, "set_f32: not an Object")?;
    self
      .0
      .call_setter_f32(receiver.as_raw(), value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_f64(&self, env: Env, obj: &DynWinRTValue, value: f64) -> napi::Result<()> {
    let receiver = borrow_object_receiver(env, &self.0, obj, "set_f64: not an Object")?;
    self
      .0
      .call_setter_f64(receiver.as_raw(), value)
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  #[napi]
  pub fn set_obj(&self, env: Env, obj: &DynWinRTValue, value: &DynWinRTValue) -> napi::Result<()> {
    let receiver = borrow_object_receiver(env, &self.0, obj, "set_obj: not an Object")?;
    let _leases = com_value::collect_invocation_leases(&[value])?;
    let borrowed_arg = value.borrow_checked_winrt_value()?;
    self
      .0
      .call_setter_object(receiver.as_raw(), &borrowed_arg)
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
    invoke_first_value(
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
    let receiver =
      borrow_object_receiver(env, &self.0, obj, "invoke_hstring_to_string: not an Object")?;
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
    invoke_first_value(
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
    let borrowed_arg = arg.borrow_checked_winrt_value()?;
    invoke_single_value(
      env,
      &self.0,
      obj,
      "invoke_obj: not an Object",
      "invoke_obj: no result",
      std::slice::from_ref(&*borrowed_arg),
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
    let receiver = borrow_object_receiver(env, &self.0, obj, "invoke_obj_to_bool: not an Object")?;
    let _leases = com_value::collect_invocation_leases(&[arg])?;
    let borrowed_arg = arg.borrow_checked_winrt_value()?;
    let result = self
      .0
      .invoke_single(receiver.as_raw(), std::slice::from_ref(&*borrowed_arg))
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
  let receiver = obj.borrow_object_raw("not an Object")?;
  method
    .0
    .call_getter_hstring(receiver.as_raw())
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
  let receiver = obj.borrow_object_raw("not an Object")?;
  method
    .0
    .call_getter_i32(receiver.as_raw())
    .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::ffi::c_void;
  use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
  use std::sync::Arc;
  use windows::core::HRESULT;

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
    let value = DynWinRTValue::new(dynwinrt::WinRTValue::object(unsafe {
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
      let receiver = borrow_object_receiver_raw(&handle, &value, "not an Object")
        .expect("borrowed receiver")
        .expect("no QI error");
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
    drop(mismatch);
    assert_eq!(counter.qi_calls.load(Ordering::Relaxed), 0);

    // 3. Matching IID performs exactly 1 QI/AddRef and releases deterministically on drop.
    {
      let queried =
        query_receiver_on_iid_raw(&handle, &value, &WinGUID(TARGET_IID), "not an Object")
          .expect("valid iid")
          .expect("QI succeeded");
      assert_eq!(counter.refs.load(Ordering::Relaxed), 2);
      assert_eq!(value.active_borrows.get(), 1);
      assert_eq!(handle.call_getter_i32(queried.as_raw()).unwrap(), 42);
    }
    assert_eq!(value.active_borrows.get(), 0);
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
      .err()
      .expect("OTHER_IID is unsupported");
    assert_eq!(err.code(), HRESULT(0x80004002u32 as i32));
    assert_eq!(counter.refs.load(Ordering::Relaxed), 1);

    drop(value);
  }

  /// Multi-interface COM object whose canonical `IUnknown` vtable panics on
  /// slot 6, while distinct `IAsyncInfo` and `TARGET_IID` sub-object vtables
  /// return 777 and 999 respectively.
  #[repr(C)]
  struct MultiInterfaceAsyncObject {
    iunknown_vtbl: *const CountingVtbl,
    async_info_vtbl: *const CountingVtbl,
    target_vtbl: *const CountingVtbl,
    refs: AtomicU32,
    qi_calls: AtomicUsize,
  }

  const OFFSET_ASYNC_INFO: usize = std::mem::offset_of!(MultiInterfaceAsyncObject, async_info_vtbl);
  const OFFSET_TARGET: usize = std::mem::offset_of!(MultiInterfaceAsyncObject, target_vtbl);

  unsafe fn multi_base<const OFFSET: usize>(this: *mut c_void) -> *mut MultiInterfaceAsyncObject {
    unsafe { this.cast::<u8>().sub(OFFSET).cast() }
  }

  unsafe extern "system" fn multi_qi<const OFFSET: usize>(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
  ) -> HRESULT {
    let base = unsafe { multi_base::<OFFSET>(this) };
    let obj = unsafe { &*base };
    obj.qi_calls.fetch_add(1, Ordering::Relaxed);
    let requested = unsafe { *iid };
    let ptr = if requested == IUnknown::IID {
      base.cast::<c_void>()
    } else if requested == windows_future::IAsyncInfo::IID {
      unsafe { base.cast::<u8>().add(OFFSET_ASYNC_INFO).cast::<c_void>() }
    } else if requested == TARGET_IID {
      unsafe { base.cast::<u8>().add(OFFSET_TARGET).cast::<c_void>() }
    } else {
      unsafe { *out = std::ptr::null_mut() };
      return HRESULT(0x80004002u32 as i32);
    };
    obj.refs.fetch_add(1, Ordering::Relaxed);
    unsafe { *out = ptr };
    HRESULT(0)
  }

  unsafe extern "system" fn multi_add_ref<const OFFSET: usize>(this: *mut c_void) -> u32 {
    let obj = unsafe { &*multi_base::<OFFSET>(this) };
    obj.refs.fetch_add(1, Ordering::Relaxed) + 1
  }

  unsafe extern "system" fn multi_release<const OFFSET: usize>(this: *mut c_void) -> u32 {
    let base = unsafe { multi_base::<OFFSET>(this) };
    let obj = unsafe { &*base };
    let prev = obj.refs.fetch_sub(1, Ordering::Release);
    if prev == 1 {
      std::sync::atomic::fence(Ordering::Acquire);
      drop(unsafe { Box::from_raw(base) });
      0
    } else {
      prev - 1
    }
  }

  unsafe extern "system" fn multi_panic_slot6(_: *mut c_void, _: *mut i32) -> HRESULT {
    panic!("dispatched slot 6 on canonical IUnknown vtable instead of target interface vtable")
  }

  unsafe extern "system" fn multi_async_info_slot6(_: *mut c_void, out: *mut i32) -> HRESULT {
    unsafe { *out = 777 };
    HRESULT(0)
  }

  unsafe extern "system" fn multi_target_slot6(_: *mut c_void, out: *mut i32) -> HRESULT {
    unsafe { *out = 999 };
    HRESULT(0)
  }

  static MULTI_IUNKNOWN_VTBL: CountingVtbl = CountingVtbl {
    query_interface: multi_qi::<0>,
    add_ref: multi_add_ref::<0>,
    release: multi_release::<0>,
    get_iids: counting_stub_iids,
    get_runtime_class_name: counting_stub_name,
    get_trust_level: counting_stub_trust,
    get_value: multi_panic_slot6,
  };

  static MULTI_ASYNC_INFO_VTBL: CountingVtbl = CountingVtbl {
    query_interface: multi_qi::<OFFSET_ASYNC_INFO>,
    add_ref: multi_add_ref::<OFFSET_ASYNC_INFO>,
    release: multi_release::<OFFSET_ASYNC_INFO>,
    get_iids: counting_stub_iids,
    get_runtime_class_name: counting_stub_name,
    get_trust_level: counting_stub_trust,
    get_value: multi_async_info_slot6,
  };

  static MULTI_TARGET_VTBL: CountingVtbl = CountingVtbl {
    query_interface: multi_qi::<OFFSET_TARGET>,
    add_ref: multi_add_ref::<OFFSET_TARGET>,
    release: multi_release::<OFFSET_TARGET>,
    get_iids: counting_stub_iids,
    get_runtime_class_name: counting_stub_name,
    get_trust_level: counting_stub_trust,
    get_value: multi_target_slot6,
  };

  #[test]
  fn async_receiver_binds_method_interface_iid_not_canonical_iunknown() {
    let base = Box::into_raw(Box::new(MultiInterfaceAsyncObject {
      iunknown_vtbl: &MULTI_IUNKNOWN_VTBL,
      async_info_vtbl: &MULTI_ASYNC_INFO_VTBL,
      target_vtbl: &MULTI_TARGET_VTBL,
      refs: AtomicU32::new(1),
      qi_calls: AtomicUsize::new(0),
    }));
    let info_ptr = unsafe { base.cast::<u8>().add(OFFSET_ASYNC_INFO).cast::<c_void>() };
    let info: windows_future::IAsyncInfo = unsafe { Interface::from_raw(info_ptr) };
    let table = dynwinrt::MetadataTable::new();
    let async_val = DynWinRTValue::new(dynwinrt::WinRTValue::Async(dynwinrt::AsyncInfo {
      info,
      async_type: table.async_action(),
    }));

    let async_info_handle = table
      .register_interface("IMultiAsyncInfoTest", windows_future::IAsyncInfo::IID)
      .add_method(
        "get_Id",
        dynwinrt::MethodSignature::new(&table).add_out(table.i32_type()),
      )
      .method(6)
      .unwrap();
    let target_handle = table
      .register_interface("IMultiTargetTest", TARGET_IID)
      .add_method(
        "get_Value",
        dynwinrt::MethodSignature::new(&table).add_out(table.i32_type()),
      )
      .method(6)
      .unwrap();
    let other_handle = table
      .register_interface("IMultiOtherTest", OTHER_IID)
      .add_method(
        "get_Other",
        dynwinrt::MethodSignature::new(&table).add_out(table.i32_type()),
      )
      .method(6)
      .unwrap();
    let unbound_handle = dynwinrt::MethodHandle::from_signature(
      Arc::clone(&table),
      6,
      dynwinrt::MethodSignature::new(&table).add_out(table.i32_type()),
    );

    let obj = unsafe { &*base };

    // 1. Unbound bindSlot handle fails closed BEFORE calling QI.
    let err = borrow_object_receiver_raw(&unbound_handle, &async_val, "not an Object")
      .err()
      .expect("unbound handle must reject Async receiver");
    assert!(err.reason.contains("unbound MethodHandle"));
    assert_eq!(obj.qi_calls.load(Ordering::Relaxed), 0);

    // 2. Method registered on IAsyncInfo dispatches on the IAsyncInfo sub-object vtable (777).
    {
      let receiver = borrow_object_receiver_raw(&async_info_handle, &async_val, "not an Object")
        .unwrap()
        .unwrap();
      assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
      assert_eq!(
        async_info_handle
          .call_getter_i32(receiver.as_raw())
          .unwrap(),
        777
      );
    }
    assert_eq!(obj.refs.load(Ordering::Relaxed), 1);

    // 3. Method registered on TARGET_IID dispatches on TARGET_IID sub-object vtable (999),
    // never touching canonical IUnknown (whose slot 6 panics).
    {
      let receiver = borrow_object_receiver_raw(&target_handle, &async_val, "not an Object")
        .unwrap()
        .unwrap();
      assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
      assert_eq!(
        target_handle.call_getter_i32(receiver.as_raw()).unwrap(),
        999
      );
    }
    assert_eq!(obj.refs.load(Ordering::Relaxed), 1);

    // 4. Unsupported interface IID fails with E_NOINTERFACE without touching any vtable slot.
    let no_iface = borrow_object_receiver_raw(&other_handle, &async_val, "not an Object")
      .unwrap()
      .err()
      .expect("OTHER_IID must fail QI");
    assert_eq!(no_iface.code(), HRESULT(0x80004002u32 as i32));
    assert_eq!(obj.refs.load(Ordering::Relaxed), 1);

    drop(async_val);
  }

  #[test]
  fn reentrant_release_defers_physical_drop_until_outermost_borrow_guard_exits() {
    let released_flag = Arc::new(AtomicUsize::new(0));
    #[repr(C)]
    struct DropFlagVtbl {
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
    struct DropFlagObject {
      vtbl: *const DropFlagVtbl,
      refs: AtomicU32,
      add_ref_calls: AtomicUsize,
      destroyed: Arc<AtomicUsize>,
    }
    unsafe extern "system" fn df_qi(
      _: *mut c_void,
      _: *const GUID,
      out: *mut *mut c_void,
    ) -> HRESULT {
      unsafe { *out = std::ptr::null_mut() };
      HRESULT(0x80004002u32 as i32)
    }
    unsafe extern "system" fn df_add_ref(this: *mut c_void) -> u32 {
      let obj = unsafe { &*this.cast::<DropFlagObject>() };
      obj.add_ref_calls.fetch_add(1, Ordering::Relaxed);
      obj.refs.fetch_add(1, Ordering::Relaxed) + 1
    }
    unsafe extern "system" fn df_release(this: *mut c_void) -> u32 {
      let obj = unsafe { &*this.cast::<DropFlagObject>() };
      let prev = obj.refs.fetch_sub(1, Ordering::Release);
      if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        obj.destroyed.fetch_add(1, Ordering::SeqCst);
        drop(unsafe { Box::from_raw(this.cast::<DropFlagObject>()) });
        0
      } else {
        prev - 1
      }
    }
    static DF_VTBL: DropFlagVtbl = DropFlagVtbl {
      query_interface: df_qi,
      add_ref: df_add_ref,
      release: df_release,
      get_iids: counting_stub_iids,
      get_runtime_class_name: counting_stub_name,
      get_trust_level: counting_stub_trust,
      get_value: counting_get_value,
    };

    let raw = Box::into_raw(Box::new(DropFlagObject {
      vtbl: &DF_VTBL,
      refs: AtomicU32::new(1),
      add_ref_calls: AtomicUsize::new(0),
      destroyed: Arc::clone(&released_flag),
    }));
    let value = DynWinRTValue::new(dynwinrt::WinRTValue::object(unsafe {
      IUnknown::from_raw(raw.cast())
    }));
    let table = dynwinrt::MetadataTable::new();
    let handle = table
      .register_interface("IDeferredReleaseTest", TARGET_IID)
      .add_method(
        "get_Value",
        dynwinrt::MethodSignature::new(&table).add_out(table.i32_type()),
      )
      .method(6)
      .unwrap();

    {
      let outer = value.borrow_object_raw("not an Object").unwrap();
      {
        let inner = value.borrow_object_raw("not an Object").unwrap();
        assert_eq!(handle.call_getter_i32(inner.as_raw()).unwrap(), 42);
        // Simulate reentrant JS `value.release()` while nested guards are live.
        value.release().unwrap();
        assert!(value.is_released());
        assert!(value.is_null());
        assert!(value.borrow_object_raw("not an Object").is_err());
        assert!(value.checked_winrt_value().is_err());
        assert!(value.borrow_checked_winrt_value().is_err());
        assert!(value.clone_checked_winrt_value().is_err());
        assert!(value.checked_as_object().is_err());
        assert!(value.ensure_not_actively_borrowed().is_err());
        // Physical COM reference is STILL alive and performed 0 AddRefs.
        assert_eq!(released_flag.load(Ordering::SeqCst), 0);
        assert_eq!(unsafe { &*raw }.add_ref_calls.load(Ordering::Relaxed), 0);
        // Idempotent second reentrant release().
        value.release().unwrap();
        assert_eq!(released_flag.load(Ordering::SeqCst), 0);
      }
      // Inner guard exited, outer guard still pins the COM object alive.
      assert_eq!(released_flag.load(Ordering::SeqCst), 0);
      assert_eq!(handle.call_getter_i32(outer.as_raw()).unwrap(), 42);
    }
    // Outermost guard dropped -> physical IUnknown::Release() ran deterministically.
    assert_eq!(released_flag.load(Ordering::SeqCst), 1);
    assert!(value.is_released());
    assert!(value.is_null());
  }

  #[test]
  fn reentrant_release_inside_com_addref_and_qi_never_panics_with_borrow_mut_error() {
    use std::cell::Cell;

    #[repr(C)]
    struct ReentrantComObject {
      vtbl: *const CountingVtbl,
      refs: AtomicU32,
      destroyed: Arc<AtomicUsize>,
      reentered: AtomicUsize,
      owner_value: Cell<*const DynWinRTValue>,
      owner_struct: Cell<*const crate::DynWinRTStruct>,
      release_on_addref: bool,
      release_on_qi: bool,
    }

    unsafe extern "system" fn re_qi(
      this: *mut c_void,
      iid: *const GUID,
      out: *mut *mut c_void,
    ) -> HRESULT {
      let obj = unsafe { &*this.cast::<ReentrantComObject>() };
      if obj.release_on_qi {
        let owner = obj.owner_value.get();
        if !owner.is_null() {
          obj.reentered.fetch_add(1, Ordering::SeqCst);
          unsafe { &*owner }
            .release()
            .expect("reentrant release inside QueryInterface must not panic");
        }
      }
      let requested = unsafe { *iid };
      if requested == IUnknown::IID || requested == TARGET_IID {
        obj.refs.fetch_add(1, Ordering::Relaxed);
        unsafe { *out = this };
        HRESULT(0)
      } else {
        unsafe { *out = std::ptr::null_mut() };
        HRESULT(0x80004002u32 as i32)
      }
    }

    unsafe extern "system" fn re_add_ref(this: *mut c_void) -> u32 {
      let obj = unsafe { &*this.cast::<ReentrantComObject>() };
      if obj.release_on_addref {
        let structure = obj.owner_struct.replace(std::ptr::null());
        if !structure.is_null() {
          obj.reentered.fetch_add(1, Ordering::SeqCst);
          let structure = unsafe { &*structure };
          assert!(structure.set_i32(1.0, 0.0).is_err());
          structure.release().unwrap();
          assert!(structure.is_released());
          assert!(structure.to_value().is_err());
        }
        let owner = obj.owner_value.get();
        if !owner.is_null() {
          obj.reentered.fetch_add(1, Ordering::SeqCst);
          unsafe { &*owner }
            .release()
            .expect("reentrant release inside AddRef must not panic");
        }
      }
      obj.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn re_release(this: *mut c_void) -> u32 {
      let obj = unsafe { &*this.cast::<ReentrantComObject>() };
      let prev = obj.refs.fetch_sub(1, Ordering::Release);
      if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        obj.destroyed.fetch_add(1, Ordering::SeqCst);
        drop(unsafe { Box::from_raw(this.cast::<ReentrantComObject>()) });
        0
      } else {
        prev - 1
      }
    }

    static RE_VTBL: CountingVtbl = CountingVtbl {
      query_interface: re_qi,
      add_ref: re_add_ref,
      release: re_release,
      get_iids: counting_stub_iids,
      get_runtime_class_name: counting_stub_name,
      get_trust_level: counting_stub_trust,
      get_value: counting_get_value,
    };

    let make_obj = |release_on_addref: bool, release_on_qi: bool| {
      let destroyed = Arc::new(AtomicUsize::new(0));
      let raw = Box::into_raw(Box::new(ReentrantComObject {
        vtbl: &RE_VTBL,
        refs: AtomicU32::new(1),
        destroyed: Arc::clone(&destroyed),
        reentered: AtomicUsize::new(0),
        owner_value: Cell::new(std::ptr::null()),
        owner_struct: Cell::new(std::ptr::null()),
        release_on_addref,
        release_on_qi,
      }));
      (raw, destroyed)
    };

    // Snapshot both carriers while AddRef releases each source. Bookkeeping
    // must follow the copied object even after logical release.
    {
      let (raw, destroyed) = make_obj(true, false);
      let object = DynWinRTValue::new(dynwinrt::WinRTValue::object(unsafe {
        IUnknown::from_raw(raw.cast())
      }));
      object
        .copy_input_bindings()
        .unwrap()
        .bind_current_apartment()
        .unwrap();
      let table = dynwinrt::MetadataTable::new();
      let typ = crate::DynWinRTType(table.struct_type(
        "Tests.ReentrantFields",
        &[table.interface(TARGET_IID), table.i32_type()],
      ));
      let structure = crate::DynWinRTStruct::create(&typ).unwrap();
      structure.set_object(0.0, &object).unwrap();
      structure.set_i32(1.0, 42.0).unwrap();
      object.release().unwrap();
      unsafe { &*raw }.owner_struct.set(&structure);
      let snapshot = structure.to_value().unwrap();
      assert!(structure.is_released());
      assert!(snapshot.has_apartment_bound_inputs());
      unsafe { &*raw }.owner_value.set(&snapshot);
      let other = crate::DynWinRTType(table.struct_type(
        "Tests.OtherFields",
        &[table.interface(TARGET_IID), table.i32_type()],
      ));
      assert!(snapshot
        .checked_struct_data_with_bindings(Some(&other))
        .is_err());
      assert!(!snapshot.is_released(), "schema mismatch must not AddRef");
      let restored = snapshot.as_struct().unwrap();
      unsafe { &*raw }.owner_value.set(std::ptr::null());
      assert!(snapshot.is_released());
      assert_eq!(unsafe { &*raw }.reentered.load(Ordering::SeqCst), 2);
      assert_eq!(restored.get_i32(1.0).unwrap(), 42);
      let field = restored.get_object(0.0).unwrap();
      assert!(field.has_apartment_bound_inputs());
      restored.release().unwrap();
      assert_eq!(destroyed.load(Ordering::SeqCst), 0);
      field.release().unwrap();
      assert_eq!(destroyed.load(Ordering::SeqCst), 1);
    }

    // 1. Reentrant `value.release()` inside AddRef during `clone_checked_winrt_value`.
    {
      let (raw, destroyed) = make_obj(true, false);
      let value = DynWinRTValue::new(dynwinrt::WinRTValue::object(unsafe {
        IUnknown::from_raw(raw.cast())
      }));
      unsafe { &*raw }.owner_value.set(&value);
      let cloned = value.clone_checked_winrt_value().unwrap();
      assert!(value.is_released());
      assert!(value.is_null());
      // Original owner ref was released deterministically on guard drop; cloned holds the 1 remaining ref.
      assert_eq!(destroyed.load(Ordering::SeqCst), 0);
      assert_eq!(unsafe { &*raw }.reentered.load(Ordering::SeqCst), 1);
      drop(cloned);
      assert_eq!(destroyed.load(Ordering::SeqCst), 1);
    }

    // 2. Reentrant `value.release()` inside AddRef during `get_runtime_class_name` (`checked_as_object`).
    {
      let (raw, destroyed) = make_obj(true, false);
      let value = DynWinRTValue::new(dynwinrt::WinRTValue::object(unsafe {
        IUnknown::from_raw(raw.cast())
      }));
      unsafe { &*raw }.owner_value.set(&value);
      // get_runtime_class_name clones via checked_as_object, QI(IInspectable) fails cleanly, then drops.
      assert_eq!(value.get_runtime_class_name().unwrap(), None);
      assert!(value.is_released());
      assert_eq!(destroyed.load(Ordering::SeqCst), 1);
    }

    // 3. Reentrant `value.release()` inside AddRef AND QI on an Async receiver in `borrow_object_receiver_raw`.
    {
      let (raw, destroyed) = make_obj(true, true);
      let info: windows_future::IAsyncInfo = unsafe { Interface::from_raw(raw.cast()) };
      let table = dynwinrt::MetadataTable::new();
      let handle = table
        .register_interface("IReentrantAsyncQiTest", TARGET_IID)
        .add_method(
          "get_Value",
          dynwinrt::MethodSignature::new(&table).add_out(table.i32_type()),
        )
        .method(6)
        .unwrap();
      let value = DynWinRTValue::new(dynwinrt::WinRTValue::Async(dynwinrt::AsyncInfo {
        info,
        async_type: table.async_action(),
      }));
      unsafe { &*raw }.owner_value.set(&value);
      {
        let receiver = borrow_object_receiver_raw(&handle, &value, "not an Object")
          .unwrap()
          .unwrap();
        assert!(value.is_released());
        assert_eq!(handle.call_getter_i32(receiver.as_raw()).unwrap(), 42);
        assert_eq!(destroyed.load(Ordering::SeqCst), 0);
      }
      assert_eq!(destroyed.load(Ordering::SeqCst), 1);
    }

    // 4a. Reentrant `value.release()` inside AddRef during `admit_com_input` inside `to_com_value`.
    {
      let (raw, destroyed) = make_obj(true, false);
      let value = DynWinRTValue::new(dynwinrt::WinRTValue::object(unsafe {
        IUnknown::from_raw(raw.cast())
      }));
      unsafe { &*raw }.owner_value.set(&value);
      let com_val = value.to_com_value().unwrap();
      assert!(value.is_released());
      assert!(matches!(
        com_val,
        dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null)
      ));
      assert_eq!(destroyed.load(Ordering::SeqCst), 1);
    }

    // 4b. Reentrant `value.release()` inside AddRef during `to_com_value`'s direct WinRt clone.
    {
      let (raw, destroyed) = make_obj(true, false);
      let value = DynWinRTValue::new(dynwinrt::WinRTValue::object(unsafe {
        IUnknown::from_raw(raw.cast())
      }));
      value.set_input_bindings(None);
      unsafe { &*raw }.owner_value.set(&value);
      let com_val = value.to_com_value().unwrap();
      assert!(value.is_released());
      assert!(matches!(
        com_val,
        dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Object(_))
      ));
      assert_eq!(destroyed.load(Ordering::SeqCst), 0);
      drop(com_val);
      assert_eq!(destroyed.load(Ordering::SeqCst), 1);
    }
  }

  #[test]
  fn cast_native_and_borrowed_arg_elide_qi_and_preserve_independent_ownership() {
    let raw = Box::into_raw(Box::new(CountingObject {
      vtbl: &COUNTING_VTBL,
      refs: AtomicU32::new(1),
      add_ref_calls: AtomicUsize::new(0),
      release_calls: AtomicUsize::new(0),
      qi_calls: AtomicUsize::new(0),
    }));
    // Acquire verified provenance through real QueryInterface (1 QI, 1 AddRef).
    let root = unsafe { IUnknown::from_raw(raw.cast()) };
    let queried = dynwinrt::WinRTValue::query_interface(&root, &TARGET_IID).unwrap();
    drop(root);
    let value = DynWinRTValue::new(queried);
    let base_qi = unsafe { &*raw }.qi_calls.load(Ordering::Relaxed);
    let base_addref = unsafe { &*raw }.add_ref_calls.load(Ordering::Relaxed);
    let base_release = unsafe { &*raw }.release_calls.load(Ordering::Relaxed);
    assert_eq!(base_qi, 1);

    // 1. Borrowing as an argument does 0 AddRef / 0 Release and retains verified provenance.
    {
      let borrowed = value.borrow_checked_winrt_value().unwrap();
      assert_eq!(
        unsafe { &*raw }.add_ref_calls.load(Ordering::Relaxed),
        base_addref
      );
      assert_eq!(unsafe { &*raw }.qi_calls.load(Ordering::Relaxed), base_qi);
      match &*borrowed {
        dynwinrt::WinRTValue::Object(obj) => {
          assert_eq!(obj.known_iid(), TARGET_IID);
          assert!(!obj.is_inspectable());
        }
        other => panic!("expected Object, got {other:?}"),
      }
    }
    assert_eq!(
      unsafe { &*raw }.release_calls.load(Ordering::Relaxed),
      base_release
    );

    // 2. cast_native(TARGET_IID) skips QI (0 additional QI calls) and gives an independent +1 COM ref.
    let casted = value
      .cast_native(&WinGUID(TARGET_IID))
      .unwrap()
      .expect("matching known_iid cast succeeds");
    assert_eq!(unsafe { &*raw }.qi_calls.load(Ordering::Relaxed), base_qi);
    assert_eq!(
      unsafe { &*raw }.add_ref_calls.load(Ordering::Relaxed),
      base_addref + 1
    );
    match &*casted.checked_winrt_value().unwrap() {
      dynwinrt::WinRTValue::Object(obj) => {
        assert_eq!(obj.known_iid(), TARGET_IID);
        assert!(!obj.is_inspectable());
      }
      other => panic!("expected Object, got {other:?}"),
    }

    // Releasing the cast result must NOT invalidate the source.
    casted.release().unwrap();
    assert!(!value.is_released());
    assert_eq!(
      unsafe { &*raw }.release_calls.load(Ordering::Relaxed),
      base_release + 1
    );

    // 3. cast_native(IUnknown::IID) differs from known_iid -> runs 1 QI and sets is_inspectable=false.
    let as_unk = value
      .cast_native(&WinGUID(IUnknown::IID))
      .unwrap()
      .expect("QI to IUnknown succeeds");
    assert_eq!(
      unsafe { &*raw }.qi_calls.load(Ordering::Relaxed),
      base_qi + 1
    );
    match &*as_unk.checked_winrt_value().unwrap() {
      dynwinrt::WinRTValue::Object(obj) => {
        assert_eq!(obj.known_iid(), IUnknown::IID);
        assert!(!obj.is_inspectable());
      }
      other => panic!("expected Object, got {other:?}"),
    }
    as_unk.release().unwrap();
    value.release().unwrap();
  }
}
