// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::{
  async_promise, com_input, js_numbers::*, js_storage, managed_tsfn, winrt_delegate_method,
  DynWinRTArray, DynWinRTStruct, DynWinRTType, WinGUID, TABLE,
};
use napi::{
  bindgen_prelude::{BigInt, Either, PromiseRaw, Unknown},
  Env,
};
use napi_derive::napi;
use windows::core::{IUnknown, Interface, HSTRING};

#[path = "com_value.rs"]
pub(crate) mod com_value;

pub(crate) fn ensure_progress_type_supported(
  progress_type: &dynwinrt::TypeHandle,
) -> napi::Result<()> {
  match progress_type.kind() {
    dynwinrt::TypeKind::ArrayOfIUnknown
    | dynwinrt::TypeKind::Generic { .. }
    | dynwinrt::TypeKind::OutValue(_)
    | dynwinrt::TypeKind::Array(_) => Err(napi::Error::from_reason(format!(
      "onProgress: progress callbacks do not support {:?} values",
      progress_type.kind()
    ))),
    dynwinrt::TypeKind::Bool
    | dynwinrt::TypeKind::I8
    | dynwinrt::TypeKind::U8
    | dynwinrt::TypeKind::I16
    | dynwinrt::TypeKind::U16
    | dynwinrt::TypeKind::Char16
    | dynwinrt::TypeKind::I32
    | dynwinrt::TypeKind::U32
    | dynwinrt::TypeKind::I64
    | dynwinrt::TypeKind::U64
    | dynwinrt::TypeKind::F32
    | dynwinrt::TypeKind::F64
    | dynwinrt::TypeKind::Guid
    | dynwinrt::TypeKind::HString
    | dynwinrt::TypeKind::Object
    | dynwinrt::TypeKind::HResult
    | dynwinrt::TypeKind::Interface(_)
    | dynwinrt::TypeKind::Delegate(_)
    | dynwinrt::TypeKind::IAsyncAction
    | dynwinrt::TypeKind::IAsyncActionWithProgress(_)
    | dynwinrt::TypeKind::IAsyncOperation(_)
    | dynwinrt::TypeKind::IAsyncOperationWithProgress(_)
    | dynwinrt::TypeKind::RuntimeClass(_)
    | dynwinrt::TypeKind::Parameterized(_)
    | dynwinrt::TypeKind::Enum(_)
    | dynwinrt::TypeKind::Struct(_) => Ok(()),
  }
}

native_class! {
  pub struct DynWinRTValue {
    winrt: dynwinrt::WinRTValue,
    storage: Option<js_storage::CallStorage>,
    com: com_value::ComValueState,
    async_progress_active: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
  }
}
// Unbound WinRT bookkeeping is thread-safe. Once COM ownership is established,
// owner checks protect apartment-local Rc state; foreign destruction leaks only
// that bound state and its native owners instead of releasing them off-thread.
unsafe impl Send for DynWinRTValue {}
unsafe impl Sync for DynWinRTValue {}

impl DynWinRTValue {
  /// Borrow the WinRT carrier before pinning it in a typed native call. A
  /// Classic COM sidecar has no WinRT representation; its placeholder is not NULL.
  pub(crate) fn checked_winrt_value(&self) -> napi::Result<&dynwinrt::WinRTValue> {
    self.ensure_existing_com_apartment()?;
    if self.has_com_payload() {
      return Err(napi::Error::from_reason(
        "Expected a WinRT value, not a Classic COM payload",
      ));
    }
    Ok(self.winrt())
  }

  fn checked_int_value(&self) -> napi::Result<i64> {
    Ok(match self.checked_winrt_value()? {
      dynwinrt::WinRTValue::Bool(b) => i64::from(*b),
      dynwinrt::WinRTValue::I8(i) => i64::from(*i),
      dynwinrt::WinRTValue::U8(i) => i64::from(*i),
      dynwinrt::WinRTValue::I16(i) => i64::from(*i),
      dynwinrt::WinRTValue::U16(i) => i64::from(*i),
      dynwinrt::WinRTValue::I32(i) => i64::from(*i),
      dynwinrt::WinRTValue::U32(i) => i64::from(*i),
      dynwinrt::WinRTValue::HResult(hr) => i64::from(hr.0),
      dynwinrt::WinRTValue::Enum { value, type_handle } => {
        if type_handle.underlying_kind() == dynwinrt::TypeKind::U32 {
          i64::from(*value as u32)
        } else {
          i64::from(*value)
        }
      }
      other => {
        return Err(napi::Error::from_reason(format!(
          "Cannot convert {:?} to number",
          other.get_type_kind(),
        )));
      }
    })
  }
}

#[napi]
impl DynWinRTValue {
  #[napi]
  pub fn release(&mut self) -> napi::Result<()> {
    self.release_value()
  }

  #[napi]
  pub fn activation_factory(name: String) -> napi::Result<DynWinRTValue> {
    let factory = dynwinrt::ro_get_activation_factory_2(&HSTRING::from(&name)).map_err(|e| {
      napi::Error::from_reason(format!("ActivationFactory '{}': {}", name, e.message()))
    })?;
    Ok(DynWinRTValue::new(factory))
  }

  /// Create an owned WinRT IBuffer by copying a Node.js Buffer or Uint8Array.
  #[napi]
  pub fn from_buffer(
    #[napi(ts_arg_type = "Buffer | Uint8Array")] data: napi::bindgen_prelude::Uint8Array,
  ) -> napi::Result<DynWinRTValue> {
    dynwinrt::copy_to_ibuffer(&data)
      .map(DynWinRTValue::new)
      .map_err(|error| napi::Error::from_reason(error.message()))
  }

  /// Create a composed WinUI Application that forwards IXamlMetadataProvider
  /// calls to the supplied provider.
  #[napi]
  pub fn create_xaml_application(
    metadata_provider: &DynWinRTValue,
    launched_callback: Option<&DynWinRTValue>,
  ) -> napi::Result<DynWinRTValue> {
    let provider = metadata_provider
      .checked_winrt_value()?
      .as_object()
      .ok_or_else(|| {
        napi::Error::from_reason("createXamlApplication: metadataProvider must be an Object")
      })?;
    let callback = launched_callback
      .map(|value| {
        value.checked_winrt_value()?.as_object().ok_or_else(|| {
          napi::Error::from_reason("createXamlApplication: launchedCallback must be an Object")
        })
      })
      .transpose()?;
    dynwinrt::create_xaml_application(&provider, callback.as_ref())
      .map(DynWinRTValue::new)
      .map_err(|e| {
        napi::Error::from_reason(format!("createXamlApplication failed: {}", e.message()))
      })
  }

  #[napi]
  pub fn bool_value(value: bool) -> DynWinRTValue {
    DynWinRTValue::new(dynwinrt::WinRTValue::Bool(value))
  }
  #[napi]
  pub fn i8_value(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::I8(js_i8(
      value, "i8Value",
    )?)))
  }
  #[napi]
  pub fn u8_value(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::U8(js_u8(
      value, "u8Value",
    )?)))
  }
  #[napi]
  pub fn i16(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::I16(js_i16(
      value, "i16",
    )?)))
  }
  #[napi]
  pub fn u16(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::U16(js_u16(
      value, "u16",
    )?)))
  }
  #[napi]
  pub fn i32(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::I32(js_i32(
      value, "i32",
    )?)))
  }
  /// Create a semantic HRESULT value from a signed 32-bit status code.
  #[napi]
  pub fn hresult(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::HResult(
      windows::core::HRESULT(js_i32(value, "hresult")?),
    )))
  }
  /// Alias for hresult(), preserving the exact native HRESULT value type.
  #[napi(js_name = "fromHResult")]
  pub fn from_hresult(value: f64) -> napi::Result<DynWinRTValue> {
    Self::hresult(value)
  }
  #[napi]
  pub fn u32(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::U32(js_u32(
      value, "u32",
    )?)))
  }
  #[napi]
  pub fn i64(value: Either<BigInt, f64>) -> napi::Result<DynWinRTValue> {
    let value = js_i64(value, "i64")?;
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::I64(value)))
  }
  #[napi]
  pub fn u64(value: Either<BigInt, f64>) -> napi::Result<DynWinRTValue> {
    let value = js_u64(value, "u64")?;
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::U64(value)))
  }
  #[napi]
  pub fn f32(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::F32(js_f32(
      value, "f32",
    )?)))
  }
  #[napi]
  pub fn f64(value: f64) -> DynWinRTValue {
    DynWinRTValue::new(dynwinrt::WinRTValue::F64(value))
  }
  /// Create an enum value within the enum's declared i32 or u32 range.
  #[napi]
  pub fn enum_value(enum_type: &DynWinRTType, value: f64) -> napi::Result<DynWinRTValue> {
    let value = if enum_type.0.underlying_kind() == dynwinrt::TypeKind::U32 {
      i64::from(js_u32(value, "enumValue")?)
    } else {
      i64::from(js_i32(value, "enumValue")?)
    };
    enum_type
      .0
      .enum_value(value)
      .map(DynWinRTValue::new)
      .map_err(|error| napi::Error::from_reason(error.message()))
  }

  #[napi]
  pub fn box_reference(
    value: &DynWinRTValue,
    value_type: &DynWinRTType,
  ) -> napi::Result<DynWinRTValue> {
    dynwinrt::box_ireference(value.checked_winrt_value()?.clone(), value_type.0.clone())
      .map(DynWinRTValue::new)
      .map_err(|e| napi::Error::from_reason(e.message()))
  }

  /// Get the signed or unsigned numeric value of an enum. Returns None if not an enum.
  #[napi]
  pub fn get_enum_int(&self) -> napi::Result<Option<f64>> {
    Ok(
      self
        .checked_winrt_value()?
        .as_enum_number()
        .map(|value| value as f64),
    )
  }

  /// Get the member name of an enum value. Returns None if not an enum or no matching member.
  #[napi]
  pub fn get_enum_name(&self) -> napi::Result<Option<String>> {
    Ok(match self.checked_winrt_value()? {
      dynwinrt::WinRTValue::Enum { value, type_handle } => type_handle.enum_member_name(*value),
      _ => None,
    })
  }

  #[napi]
  pub fn hstring(value: String) -> DynWinRTValue {
    DynWinRTValue::new(dynwinrt::WinRTValue::HString(HSTRING::from(value)))
  }
  #[napi]
  pub fn guid(value: &WinGUID) -> DynWinRTValue {
    DynWinRTValue::new(dynwinrt::WinRTValue::Guid(value.0))
  }
  #[napi]
  pub fn null_value() -> DynWinRTValue {
    DynWinRTValue::new(dynwinrt::WinRTValue::Null)
  }

  /// Create an IVector<T> from items. The element_type is used for IID computation.
  /// Items are passed as DynWinRTValue objects (Object or Struct-wrapped values).
  #[napi]
  pub fn create_vector(
    items: Vec<&DynWinRTValue>,
    element_type: &DynWinRTType,
  ) -> napi::Result<DynWinRTValue> {
    let iids = TABLE.vector_iids(&element_type.0);
    let mut wrt_items = Vec::with_capacity(items.len());
    for item in &items {
      wrt_items.push(item.checked_winrt_value()?.clone());
    }
    let inherited = com_input::InputBindings::inherit(&items);
    let vector = dynwinrt::vector::create_vector_from_values(&wrt_items, &element_type.0, iids)
      .map_err(|error| napi::Error::from_reason(error.message()))?;
    let mut result = DynWinRTValue::new(dynwinrt::WinRTValue::Object(vector));
    if result.input_bindings().is_some() {
      result.set_input_bindings(Some(inherited));
    }
    Ok(result)
  }

  /// Create an IMap<K,V> from parallel key/value arrays.
  /// Keys and values must match the declared key_type and value_type.
  #[napi]
  pub fn create_map(
    keys: Vec<&DynWinRTValue>,
    values: Vec<&DynWinRTValue>,
    key_type: &DynWinRTType,
    value_type: &DynWinRTType,
  ) -> napi::Result<DynWinRTValue> {
    if keys.len() != values.len() {
      return Err(napi::Error::from_reason(
        "createMap: keys and values must have the same length",
      ));
    }
    let iids = TABLE.map_iids(&key_type.0, &value_type.0);
    let mut all_inputs = Vec::with_capacity(keys.len() + values.len());
    let mut entries = Vec::with_capacity(keys.len());
    for (key, value) in keys.iter().zip(values.iter()) {
      all_inputs.push(*key);
      all_inputs.push(*value);
      entries.push((
        key.checked_winrt_value()?.clone(),
        value.checked_winrt_value()?.clone(),
      ));
    }
    let inherited = com_input::InputBindings::inherit(&all_inputs);
    let map = dynwinrt::map::create_map_from_values(&entries, &key_type.0, &value_type.0, iids)
      .map_err(|error| napi::Error::from_reason(error.message()))?;
    let mut result = DynWinRTValue::new(dynwinrt::WinRTValue::Object(map));
    if result.input_bindings().is_some() {
      result.set_input_bindings(Some(inherited));
    }
    Ok(result)
  }

  #[napi]
  pub fn to_promise<'env>(&self, env: Env) -> napi::Result<PromiseRaw<'env, DynWinRTValue>> {
    let operation = match self.checked_winrt_value()? {
      value @ dynwinrt::WinRTValue::Async(_) => value.clone(),
      _ => return Err(napi::Error::from_reason("toPromise: not an async value")),
    };
    async_promise::to_promise(env, operation, self.async_progress_active.clone())
  }

  /// Cancel the underlying WinRT async operation (calls `IAsyncInfo::Cancel`).
  /// Safe to call multiple times or on already-completed operations.
  ///
  /// Throws if this value is not an async operation.
  #[napi]
  pub fn cancel(&self) -> napi::Result<()> {
    let async_info = match self.checked_winrt_value()? {
      dynwinrt::WinRTValue::Async(a) => a,
      _ => return Err(napi::Error::from_reason("cancel: not an async value")),
    };
    if let Some(active) = &self.async_progress_active {
      active.store(false, std::sync::atomic::Ordering::Release);
    }
    async_info
      .cancel()
      .map_err(|e| napi::Error::from_reason(format!("Cancel failed: {}", e.message())))
  }

  #[napi]
  pub fn on_progress(
    &self,
    #[napi(ts_arg_type = "(progress: DynWinRtValue) => void")]
    callback: napi::bindgen_prelude::Function<'static, DynWinRTValue, ()>,
  ) -> napi::Result<()> {
    let async_info = match self.checked_winrt_value()? {
      dynwinrt::WinRTValue::Async(a) => a,
      _ => return Err(napi::Error::from_reason("onProgress: not an async value")),
    };

    let progress_type = async_info
      .progress_type()
      .ok_or_else(|| napi::Error::from_reason("onProgress: not a WithProgress async type"))?;
    ensure_progress_type_supported(&progress_type)?;

    let progress_active = self.async_progress_active.clone();
    if progress_active
      .as_ref()
      .is_some_and(|active| !active.load(std::sync::atomic::Ordering::Acquire))
    {
      return Ok(());
    }
    if !async_info
      .is_started()
      .map_err(|e| napi::Error::from_reason(format!("onProgress: {}", e.message())))?
    {
      return Ok(());
    }

    let handler_iid = async_info
      .progress_handler_iid()
      .ok_or_else(|| napi::Error::from_reason("onProgress: cannot compute progress handler IID"))?;

    use napi::bindgen_prelude::ToNapiValue;
    use napi::JsValue;

    // Progress callbacks must not keep an otherwise idle Node process alive.
    let raw_env = callback.value().env;
    let raw_callback = napi::JsValue::raw(&callback);
    let tsfn = managed_tsfn::ManagedTsfn::create(
      raw_env,
      raw_callback,
      1024,
      true,
      |value: DynWinRTValue, env| {
        unsafe { DynWinRTValue::to_napi_value(env, value) }.map(|value| vec![value])
      },
      None,
    )?;
    let progress_cb: dynwinrt::ProgressResultCallback =
      Box::new(move |val: dynwinrt::WinRTValue| {
        if progress_active
          .as_ref()
          .is_some_and(|active| !active.load(std::sync::atomic::Ordering::Acquire))
        {
          return windows::core::HRESULT(0);
        }
        let status = tsfn.call(DynWinRTValue::new(val));
        if status == napi::Status::Ok {
          windows::core::HRESULT(0)
        } else {
          if status != napi::Status::QueueFull {
            eprintln!("[dynwinrt] progress callback queue failed: {status}");
          }
          windows::core::HRESULT(0x80004005u32 as i32)
        }
      });
    let handler =
      dynwinrt::try_create_progress_handler_with_result(handler_iid, progress_type, progress_cb)
        .map_err(|error| {
          napi::Error::from_reason(format!(
            "onProgress: failed to create progress handler: {}",
            error.message()
          ))
        })?;

    if let Err(error) = async_info.set_progress_handler(&handler) {
      let still_started = async_info.is_started().unwrap_or(true);
      if still_started {
        return Err(napi::Error::from_reason(format!(
          "SetProgress failed: {}",
          error.message()
        )));
      }
    }

    Ok(())
  }

  #[napi]
  pub fn to_string(&self) -> String {
    if let Some(automation) = self.automation() {
      if let Ok(dynwinrt::com::Value::Bstr(value)) = automation.to_com_value() {
        return value.as_deref().unwrap_or_default().to_string();
      }
    }
    match &self.winrt {
      dynwinrt::WinRTValue::HString(s) => s.to_string(),
      dynwinrt::WinRTValue::I32(i) => i.to_string(),
      dynwinrt::WinRTValue::I64(i) => i.to_string(),
      dynwinrt::WinRTValue::Guid(g) => crate::winrt_types::format_guid(g),
      dynwinrt::WinRTValue::Object(o) => format!("Object: {:?}", o),
      _ => "Unsupported type".to_string(),
    }
  }

  #[napi]
  pub fn cast(&self, iid: &WinGUID) -> napi::Result<DynWinRTValue> {
    let result = self
      .checked_winrt_value()?
      .cast(&iid.0)
      .map_err(|e| napi::Error::from_reason(format!("QueryInterface failed: {}", e.message())))?;
    let mut result = DynWinRTValue::new(result);
    result.copy_com_bookkeeping_from(self);
    Ok(result)
  }

  /// Invoke a metadata-described WinRT delegate at IUnknown slot 3.
  /// Returns every output in signature order ([] for void), retaining the target
  /// and arguments across native calls. Array slots also accept JS lists of native
  /// elements. Fill inputs provide storage of the requested length, not a U32 capacity.
  #[napi(strict)]
  pub fn invoke_delegate(
    &self,
    #[napi(ts_arg_type = "WinGuid")] iid: Unknown<'_>,
    #[napi(ts_arg_type = "DynWinRtMethodSig")] signature: Unknown<'_>,
    #[napi(ts_arg_type = "(DynWinRtValue | readonly DynWinRtValue[])[]")] args: Vec<Unknown<'_>>,
  ) -> napi::Result<Vec<DynWinRTValue>> {
    let target = self.checked_winrt_value()?.clone();
    winrt_delegate_method::invoke_delegate_value(target, iid, signature, args)
  }

  #[napi]
  pub fn to_number(&self) -> napi::Result<f64> {
    match self.checked_winrt_value()? {
      dynwinrt::WinRTValue::F32(f) => Ok(f64::from(*f)),
      dynwinrt::WinRTValue::F64(f) => Ok(*f),
      _ => self.checked_int_value().map(|value| value as f64),
    }
  }

  #[napi]
  pub fn to_bool(&self) -> napi::Result<bool> {
    match self.checked_winrt_value()? {
      dynwinrt::WinRTValue::Bool(b) => Ok(*b),
      _ => self.checked_int_value().map(|value| value != 0),
    }
  }

  #[napi]
  pub fn to_i64(&self) -> napi::Result<i64> {
    let value = match self.checked_winrt_value()? {
      dynwinrt::WinRTValue::I64(i) => *i,
      dynwinrt::WinRTValue::U64(i) => i64::try_from(*i).map_err(|_| {
        napi::Error::from_reason("Cannot convert u64 value greater than i64::MAX to i64")
      })?,
      _ => self.checked_int_value()?,
    };
    js_safe_i64(value, "toI64")
  }

  #[napi]
  pub fn to_i64_bigint(&self) -> napi::Result<BigInt> {
    match self.checked_winrt_value()? {
      dynwinrt::WinRTValue::I64(value) => Ok(BigInt::from(*value)),
      _ => Err(napi::Error::from_reason(
        "toI64Bigint requires a signed 64-bit value",
      )),
    }
  }

  #[napi]
  pub fn to_u64_bigint(&self) -> napi::Result<BigInt> {
    match self.checked_winrt_value()? {
      dynwinrt::WinRTValue::U64(value) => Ok(BigInt::from(*value)),
      _ => Err(napi::Error::from_reason(
        "toU64Bigint requires an unsigned 64-bit value",
      )),
    }
  }

  #[napi]
  pub fn to_f64(&self) -> napi::Result<f64> {
    self.to_number()
  }

  #[napi]
  pub fn to_guid(&self) -> napi::Result<WinGUID> {
    match self.checked_winrt_value()? {
      dynwinrt::WinRTValue::Guid(g) => Ok(WinGUID(*g)),
      _ => Err(napi::Error::from_reason("Value is not a GUID")),
    }
  }

  /// Copy the initialized bytes from a WinRT IBuffer into a Node.js Buffer.
  #[napi]
  pub fn to_buffer(&self) -> napi::Result<napi::bindgen_prelude::Buffer> {
    dynwinrt::copy_from_ibuffer(self.checked_winrt_value()?)
      .map(Into::into)
      .map_err(|error| napi::Error::from_reason(error.message()))
  }

  #[napi]
  pub fn is_null(&self) -> bool {
    !self.has_com_payload() && self.winrt.is_null_object()
  }

  #[napi]
  pub fn as_raw(&self) -> napi::Result<i64> {
    match self.checked_winrt_value()? {
      dynwinrt::WinRTValue::Object(o) => Ok(o.as_raw() as i64),
      _ => Err(napi::Error::from_reason(
        "Cannot get raw pointer from non-object",
      )),
    }
  }

  #[napi]
  pub fn identity_raw(&self) -> napi::Result<i64> {
    match self.checked_winrt_value()? {
      dynwinrt::WinRTValue::Object(object) => object
        .cast::<IUnknown>()
        .map(|identity| identity.as_raw() as i64)
        .map_err(|error| napi::Error::from_reason(error.message())),
      _ => Err(napi::Error::from_reason(
        "Cannot get COM identity from a non-object value",
      )),
    }
  }

  // -- Array / Struct extraction --

  #[napi]
  pub fn is_array(&self) -> bool {
    self.winrt.as_array().is_some()
  }

  /// Borrow the array and return independent element handles, without an
  /// intermediate array wrapper. The caller retains ownership of this value.
  #[napi]
  pub fn array_values(&self) -> napi::Result<Vec<DynWinRTValue>> {
    let data = self
      .checked_winrt_value()?
      .as_array()
      .ok_or_else(|| napi::Error::from_reason("Value is not an Array"))?;
    crate::winrt_array::array_values(data, self.input_bindings())
  }

  #[napi]
  pub fn as_array(&self) -> napi::Result<DynWinRTArray> {
    match self.checked_winrt_value()? {
      dynwinrt::WinRTValue::Array(data) => Ok(DynWinRTArray(
        data.clone(),
        self
          .input_bindings()
          .map(com_input::InputBindings::copy_bookkeeping),
      )),
      _ => Err(napi::Error::from_reason("Value is not an Array")),
    }
  }

  #[napi]
  pub fn is_struct(&self) -> bool {
    self.winrt.as_struct().is_some()
  }

  #[napi]
  pub fn as_struct(&self) -> napi::Result<DynWinRTStruct> {
    match self.checked_winrt_value()? {
      dynwinrt::WinRTValue::Struct(data) => Ok(DynWinRTStruct::from_data(
        data.clone(),
        self.input_bindings(),
      )),
      _ => Err(napi::Error::from_reason("Value is not a Struct")),
    }
  }
}
