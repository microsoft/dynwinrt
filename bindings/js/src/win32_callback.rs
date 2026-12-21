// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::{storage, DynWin32Unsafe};
use crate::{
  direct_callback::{
    create_direct_callback_resources, invoke_direct_js_callback_catching, DirectJsCallback,
  },
  js_numbers::*,
  managed_tsfn::ManagedTsfn,
  winrt_implementation::{reject_async_function, reject_promise_or_thenable},
};
use dynwinrt::win32_callback::{
  CallbackType as T, CallbackValue as V, Win32Callback, MAX_CALLBACK_PARAMETERS,
};
use napi::{
  bindgen_prelude::{
    Array, BigInt, FromNapiValue, Function, JsObjectValue, Object, ToNapiValue, Unknown,
  },
  sys, Env, Error, JsValue, ValueType,
};
use napi_derive::napi;
use std::{
  cell::RefCell,
  collections::HashMap,
  sync::{Arc, Weak},
};

const LABEL: &str = "Win32 callback";

thread_local! {
  static LIVE: RefCell<HashMap<usize, Vec<Weak<Win32Callback>>>> = RefCell::default();
}

fn track(env: Env, callback: &Arc<Win32Callback>) -> napi::Result<()> {
  let key = env.raw() as usize;
  LIVE.with(|live| {
    let mut live = live.borrow_mut();
    if !live.contains_key(&key) {
      let _hook = env.add_env_cleanup_hook(key, |key| {
        let entries = LIVE.with(|live| live.borrow_mut().remove(&key));
        for callback in entries.into_iter().flatten().filter_map(|w| w.upgrade()) {
          callback.release();
        }
      })?;
    }
    let entries = live.entry(key).or_default();
    entries.retain(|w| w.strong_count() != 0);
    entries.push(Arc::downgrade(callback));
    Ok(())
  })
}

fn from_js(kind: T, value: Unknown) -> napi::Result<V> {
  let number = || unsafe { f64::from_napi_value(value.value().env, value.raw()) };
  Ok(match kind {
    T::Void if value.get_type()? == ValueType::Undefined => V::Void,
    T::Void => return Err(Error::from_reason("void callback must return undefined")),
    T::I8 => V::I8(js_i8(number()?, LABEL)?),
    T::U8 => V::U8(js_u8(number()?, LABEL)?),
    T::I16 => V::I16(js_i16(number()?, LABEL)?),
    T::U16 => V::U16(js_u16(number()?, LABEL)?),
    T::I32 => V::I32(js_i32(number()?, LABEL)?),
    T::U32 => V::U32(js_u32(number()?, LABEL)?),
    T::Bool32 => V::Bool32(js_i32(number()?, LABEL)?),
    T::F32 => V::F32(js_f32(number()?, LABEL)?),
    T::F64 => V::F64(number()?),
    T::I64 => V::I64(storage::signed64(&value)?),
    T::U64 => V::U64(storage::unsigned64(&value)?),
    T::Pointer | T::Handle => {
      let bits = usize::try_from(storage::unsigned64(&value)?)
        .map_err(|_| Error::from_reason("callback value exceeds pointer width"))?;
      if kind == T::Handle {
        V::Handle(bits)
      } else {
        V::Pointer(bits)
      }
    }
  })
}

fn to_js(env: sys::napi_env, v: V) -> napi::Result<sys::napi_value> {
  unsafe {
    match v {
      V::Void => unreachable!(),
      V::I8(n) => i32::to_napi_value(env, n.into()),
      V::U8(n) => u32::to_napi_value(env, n.into()),
      V::I16(n) => i32::to_napi_value(env, n.into()),
      V::U16(n) => u32::to_napi_value(env, n.into()),
      V::I32(n) | V::Bool32(n) => i32::to_napi_value(env, n),
      V::U32(n) => u32::to_napi_value(env, n),
      V::I64(n) => BigInt::to_napi_value(env, BigInt::from(n)),
      V::U64(n) => BigInt::to_napi_value(env, BigInt::from(n)),
      V::Pointer(n) | V::Handle(n) => BigInt::to_napi_value(env, BigInt::from(n as u64)),
      V::F32(n) => f64::to_napi_value(env, n.into()),
      V::F64(n) => f64::to_napi_value(env, n),
    }
  }
}

native_class! {
  pub struct DynWin32Callback {
    inner: Arc<Win32Callback>,
  }
}

#[napi]
impl DynWin32Callback {
  #[napi(getter)]
  pub fn address(&self) -> BigInt {
    BigInt::from(self.inner.code_pointer() as u64)
  }
  #[napi(getter)]
  pub fn pointer(&self) -> BigInt {
    self.address()
  }
  #[napi(getter)]
  pub fn is_closed(&self) -> bool {
    self.inner.is_closed()
  }
  #[napi(ts_return_type = "string | null")]
  pub fn take_error(&self) -> Option<String> {
    self.inner.take_error()
  }
  #[napi]
  pub fn dispose(&self) {
    self.inner.release();
  }
  #[napi]
  pub fn release(&self) {
    self.inner.release();
  }
}

#[napi]
impl DynWin32Unsafe {
  #[napi]
  pub fn create_callback(
    env: Env,
    #[napi(
      ts_arg_type = "{ parameters: readonly ('i8' | 'u8' | 'i16' | 'u16' | 'i32' | 'u32' | 'i64' | 'u64' | 'f32' | 'f64' | 'bool32' | 'pointer' | 'handle')[]; returnType: 'void' | 'i8' | 'u8' | 'i16' | 'u16' | 'i32' | 'u32' | 'i64' | 'u64' | 'f32' | 'f64' | 'bool32' | 'pointer' | 'handle'; fallback?: number | bigint }"
    )]
    spec: Object,
    #[napi(ts_arg_type = "(...args: (number | bigint)[]) => number | bigint | void")]
    callback: Function,
  ) -> napi::Result<DynWin32Callback> {
    reject_async_function(env.raw(), callback.raw(), LABEL)?;
    super::specification::closed_object(
      env.raw(),
      spec.raw(),
      &["parameters", "returnType", "fallback"],
    )?;
    let array: Array = spec.get_named_property("parameters")?;
    if array.len() as usize > MAX_CALLBACK_PARAMETERS {
      return Err(Error::from_reason(
        "Win32 callback accepts at most 8 parameters",
      ));
    }
    let mut parameters = Vec::new();
    for i in 0..array.len() {
      let name = array
        .get::<String>(i)?
        .ok_or_else(|| Error::from_reason("missing callback parameter"))?;
      parameters.push(T::parse(&name).map_err(Error::from_reason)?);
    }
    let result =
      T::parse(&spec.get_named_property::<String>("returnType")?).map_err(Error::from_reason)?;
    let fallback: Unknown = spec.get_named_property("fallback")?;
    let fallback = if fallback.get_type()? == ValueType::Undefined {
      None
    } else {
      Some(from_js(result, fallback)?)
    };
    let (callback_ref, async_context, finalizer) =
      create_direct_callback_resources(env.raw(), callback.raw(), b"dynwinrt.win32Callback")?;
    let cleanup = ManagedTsfn::<()>::create_cleanup(env.raw(), callback.raw(), finalizer)?;
    let direct = DirectJsCallback {
      env: env.raw(),
      callback_ref,
      async_context,
      lifecycle: cleanup.lifecycle(),
    };
    let inner = Arc::new(
      Win32Callback::new(parameters, result, fallback, move |args| {
        let _resources = &cleanup;
        invoke_direct_js_callback_catching(
          &direct,
          LABEL,
          |env| args.iter().map(|v| to_js(env, *v)).collect(),
          |env, raw| {
            reject_promise_or_thenable(env, raw, LABEL, "a synchronous scalar or void")?;
            from_js(result, unsafe { Unknown::from_napi_value(env, raw) }?)
          },
        )
        .map_err(|e| e.reason)
      })
      .map_err(Error::from_reason)?,
    );
    track(env, &inner)?;
    Ok(DynWin32Callback { inner })
  }
}
