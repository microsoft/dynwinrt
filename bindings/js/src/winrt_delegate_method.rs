// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use napi::{
  bindgen_prelude::{Array, Unknown},
  Env, JsValue,
};
use napi_derive::napi;
use windows::core::{IInspectable, IUnknown, Interface, GUID};

use crate::{winrt_implementation::require_instance, DynWinRTMethodSig, DynWinRTValue, WinGUID};

type DelegateCall =
  dyn Fn(&IUnknown, &[dynwinrt::WinRTValue]) -> windows::core::Result<Vec<dynwinrt::WinRTValue>>;

native_class! {
  /// A prepared caller for a metadata-described WinRT delegate's Invoke method.
  /// Delegates derive from IUnknown, so Invoke is slot 3, not IInspectable slot 6.
  /// Supply the full delegate signature and its concrete IID (including generic
  /// type arguments). This does not register an interface or use the COM planner.
  pub struct DynWinRtDelegateMethod {
    iid: GUID,
    call: Box<DelegateCall>,
    input_types: Vec<dynwinrt::TypeHandle>,
  }
}

pub(crate) fn invoke_delegate_value(
  env: Env,
  target: dynwinrt::WinRTValue,
  iid: Unknown<'_>,
  signature: Unknown<'_>,
  args: Vec<Unknown<'_>>,
) -> napi::Result<Vec<DynWinRTValue>> {
  let caller = DynWinRtDelegateMethod::create(iid, signature)?;
  let args = caller.arguments(args)?;
  caller.invoke_native(env, target, &args)
}

impl DynWinRtDelegateMethod {
  fn arguments(&self, args: Vec<Unknown<'_>>) -> napi::Result<Vec<dynwinrt::WinRTValue>> {
    args
      .into_iter()
      .enumerate()
      .map(|(i, value)| crate::winrt_array::read_delegate_slot(value, self.input_types.get(i)))
      .collect()
  }

  fn invoke_native(
    &self,
    env: Env,
    target: dynwinrt::WinRTValue,
    args: &[dynwinrt::WinRTValue],
  ) -> napi::Result<Vec<DynWinRTValue>> {
    if target.as_object().is_none() {
      return Err(napi::Error::from_reason(
        "Delegate invocation requires a live managed Object value",
      ));
    }
    let view = target.cast(&self.iid).map_err(|error| {
      crate::winrt_error::throw_dynwinrt_context(env, error, "Delegate QueryInterface failed")
    })?;
    let object = view.as_object().ok_or_else(|| {
      napi::Error::from_reason("Delegate QueryInterface did not return a managed Object")
    })?;
    (self.call)(&object, args)
      .map(|values| values.into_iter().map(DynWinRTValue::new).collect())
      .map_err(|error| crate::winrt_error::throw_windows(env, error))
  }
}

#[napi]
impl DynWinRtDelegateMethod {
  #[napi(factory, strict)]
  pub fn create(
    #[napi(ts_arg_type = "WinGuid")] iid: Unknown<'_>,
    #[napi(ts_arg_type = "DynWinRtMethodSig")] signature: Unknown<'_>,
  ) -> napi::Result<Self> {
    require_instance::<WinGUID>(&iid, "WinGuid")?;
    require_instance::<DynWinRTMethodSig>(&signature, "DynWinRtMethodSig")?;
    let iid = unsafe {
      crate::native_class_ref::with_ref::<WinGUID, _>(iid.value().env, iid.raw(), |iid| Ok(iid.0))
    }?;
    if [
      GUID::zeroed(),
      IUnknown::IID,
      IInspectable::IID,
      windows::core::imp::IAgileObject::IID,
      windows::core::imp::IMarshal::IID,
      windows::core::imp::IWeakReference::IID,
      windows::core::imp::IWeakReferenceSource::IID,
    ]
    .contains(&iid)
    {
      return Err(napi::Error::from_reason(
        "A WinRT delegate caller requires a delegate IID, not an infrastructure IID",
      ));
    }
    let signature = unsafe {
      crate::native_class_ref::with_ref::<DynWinRTMethodSig, _>(
        signature.value().env,
        signature.raw(),
        |signature| Ok(signature.0.clone()),
      )
    }?;
    let input_types = crate::winrt_array::delegate_slots(signature.input_types());
    let method = signature.build(3);
    Ok(Self {
      iid,
      input_types,
      // Keep the native facade's unnameable prepared Method type opaque.
      call: Box::new(move |object, args| method.call_dynamic(object.as_raw(), args)),
    })
  }

  /// Query the delegate IID and synchronously invoke its native Invoke method.
  /// Returns all outputs in signature order; void delegates return [].
  /// Target and arguments are retained across QI and reentrant native calls.
  /// Array and struct slots accept a native value or recursive JS lists of handles.
  /// A fill input has the requested length; it is not a U32 capacity.
  #[napi(strict)]
  pub fn invoke(
    &self,
    env: Env,
    #[napi(ts_arg_type = "DynWinRtValue")] value: Unknown<'_>,
    #[napi(ts_arg_type = "(DynWinRtValue | readonly DynWinRtValue[])[]")] args: Array<'_>,
  ) -> napi::Result<Vec<DynWinRTValue>> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let args = crate::winrt_array::read_items(args)?;
    require_instance::<DynWinRTValue>(&value, "DynWinRtValue")?;
    unsafe {
      crate::native_class_ref::with_ref::<DynWinRTValue, _>(
        value.value().env,
        value.raw(),
        |value| {
          let target = value.borrow_checked_winrt_value()?;
          let args = self.arguments(args)?;
          self.invoke_native(env, target.clone(), &args)
        },
      )
    }
  }
}
