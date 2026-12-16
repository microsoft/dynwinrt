// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::{
  direct_callback::*, managed_tsfn, DynWinRTMethodSig, DynWinRTType, DynWinRTValue, WinGUID,
};
use napi::Env;
use napi_derive::napi;
use std::sync::Arc;

native_class! {
  pub struct DynWinRtDelegate(crate::apartment_owners::Storage<std::cell::RefCell<dynwinrt::WinRTValue>>);
}

impl crate::apartment_owners::ApartmentOwner for std::cell::RefCell<dynwinrt::WinRTValue> {
  fn check(&self) -> napi::Result<()> {
    self
      .try_borrow_mut()
      .map(drop)
      .map_err(|_| napi::Error::from_reason("Active WinRT delegate borrow"))
  }

  fn release(&self) -> napi::Result<()> {
    drop(self.replace(dynwinrt::WinRTValue::Null));
    Ok(())
  }
}

impl DynWinRtDelegate {
  fn new(value: dynwinrt::WinRTValue) -> Self {
    Self(crate::apartment_owners::Storage::new(
      std::cell::RefCell::new(value),
    ))
  }
}

#[napi]
impl DynWinRtDelegate {
  /// Create a synchronous owner-thread delegate with a complete Invoke contract.
  /// Return native outputs in signature order; array and struct slots also accept
  /// recursive lists of native element/field handles.
  /// Use create() for queued void notifications.
  #[napi(factory, strict)]
  pub fn create_with_signature(
    env: Env,
    #[napi(ts_arg_type = "WinGuid")] iid: napi::bindgen_prelude::Unknown<'_>,
    #[napi(ts_arg_type = "DynWinRtMethodSig")] signature: napi::bindgen_prelude::Unknown<'_>,
    #[napi(
      ts_arg_type = "(...args: DynWinRtValue[]) => (DynWinRtValue | readonly DynWinRtValue[])[]"
    )]
    callback: napi::bindgen_prelude::Function<'_, (), napi::bindgen_prelude::Unknown<'_>>,
  ) -> napi::Result<Self> {
    use napi::{bindgen_prelude::ToNapiValue, JsValue};

    crate::winrt_implementation::require_instance::<WinGUID>(&iid, "WinGuid")?;
    crate::winrt_implementation::require_instance::<DynWinRTMethodSig>(
      &signature,
      "DynWinRtMethodSig",
    )?;
    let iid = unsafe {
      crate::native_class_ref::with_ref::<WinGUID, _>(env.raw(), iid.raw(), |value| Ok(value.0))
    }?;
    let signature = unsafe {
      crate::native_class_ref::with_ref::<DynWinRTMethodSig, _>(
        env.raw(),
        signature.raw(),
        |value| Ok(value.0.clone()),
      )
    }?;
    crate::winrt_implementation::reject_async_function(
      env.raw(),
      callback.raw(),
      "WinRT delegate",
    )?;
    let (callback_ref, async_context, finalizer) =
      create_direct_callback_resources(env.raw(), callback.raw(), b"dynwinrt.delegateSignature")?;
    let cleanup =
      managed_tsfn::ManagedTsfn::<()>::create_cleanup(env.raw(), callback.raw(), finalizer)?;
    let direct = DirectJsCallback {
      env: env.raw(),
      callback_ref,
      async_context,
      lifecycle: cleanup.lifecycle(),
    };
    let output_types = crate::winrt_array::delegate_slots(signature.output_types());
    let native_callback: dynwinrt::delegate::SignatureDelegateCallback = Box::new(move |values| {
      let _resources = &cleanup;
      crate::winrt_implementation::invoke_signature_callback(
        &direct,
        "WinRT delegate",
        &output_types,
        |env| {
          values
            .iter()
            .cloned()
            .map(DynWinRTValue::new)
            .map(|value| unsafe { DynWinRTValue::to_napi_value(env, value) })
            .collect()
        },
      )
      .map_err(|error| {
        windows::core::Error::new(
          windows::core::HRESULT(0x80004005u32 as i32),
          format!("WinRT delegate callback failed: {}", error.reason),
        )
      })
    });
    dynwinrt::delegate::try_create_delegate_value_with_signature(
      iid,
      signature,
      dynwinrt::delegate::DelegateThreadingPolicy::OwnerThread,
      native_callback,
    )
    .map(Self::new)
    .map_err(|error| {
      crate::winrt_error::throw_dynwinrt_context(env, error, "DynWinRtDelegate.createWithSignature")
    })
  }

  /// Create a delegate COM object from a JS callback function.
  ///
  /// - `iid`: delegate interface IID
  /// - `param_types`: Invoke parameter types
  /// - `callback`: JS function called when WinRT fires the event
  #[napi(factory)]
  pub fn create(
    env: Env,
    iid: &WinGUID,
    #[napi(ts_arg_type = "Array<DynWinRtType>")] param_types: napi::bindgen_prelude::Array<'_>,
    #[napi(ts_arg_type = "(...args: DynWinRTValue[]) => void")]
    callback: napi::bindgen_prelude::Function<'static, Vec<DynWinRTValue>, ()>,
  ) -> napi::Result<DynWinRtDelegate> {
    use napi::bindgen_prelude::ToNapiValue;
    use windows::Win32::System::Threading::GetCurrentThreadId;

    let _call = crate::initialization::NativeCallGuard::enter();
    let param_types = crate::winrt_array::read_items::<&DynWinRTType>(param_types)?;
    // Track the thread we were registered on. WinRT delegate callbacks that
    // fire on this same thread are dispatched synchronously (see closure below),
    // which is required when the JS thread is running a WinUI/DispatcherQueue
    // message pump: in that state libuv is starved and the TSFN uv_async_send
    // path never wakes up. Any other thread falls back to the TSFN.
    //
    let register_tid = unsafe { GetCurrentThreadId() };
    let raw_env = env.raw();
    let raw_callback = napi::JsValue::raw(&callback);
    crate::winrt_implementation::reject_async_function(raw_env, raw_callback, "WinRT delegate")?;
    let (callback_ref, async_context, finalizer) =
      create_direct_callback_resources(raw_env, raw_callback, b"dynwinrt.delegate")?;
    let tsfn = managed_tsfn::ManagedTsfn::create_with_thenable_guard(
      raw_env,
      raw_callback,
      1024,
      false,
      "WinRT delegate",
      |values: Vec<dynwinrt::WinRTValue>, env| {
        values
          .into_iter()
          .map(DynWinRTValue::new)
          .map(|value| unsafe { DynWinRTValue::to_napi_value(env, value) })
          .collect()
      },
      Some(finalizer),
    )?;
    let lifecycle = tsfn.lifecycle();
    let direct = Arc::new(DirectJsCallback {
      env: raw_env,
      callback_ref,
      async_context,
      lifecycle,
    });

    let type_handles: Vec<dynwinrt::TypeHandle> = param_types.iter().map(|t| t.0.clone()).collect();

    let delegate_callback: dynwinrt::delegate::DelegateCallback =
      Box::new(move |args: &[dynwinrt::WinRTValue]| {
        // Well-known HRESULTs used below to signal failure to the WinRT event
        // source (rather than silently returning S_OK, which would look like
        // the delegate ran).
        const E_FAIL: windows::core::HRESULT = windows::core::HRESULT(0x80004005u32 as i32);
        const E_UNEXPECTED: windows::core::HRESULT = windows::core::HRESULT(0x8000FFFFu32 as i32);

        let current_tid = unsafe { GetCurrentThreadId() };
        if current_tid == register_tid {
          // Same-thread synchronous direct invocation. Bypass the TSFN because
          // libuv may be blocked (e.g. DispatcherQueue.runEventLoop), so
          // uv_async_send would queue the callback but never fire it.
          //
          // The entire body is wrapped in `catch_unwind`: this closure is
          // ultimately called by an `extern "system"` COM stub, and letting a
          // Rust panic unwind through the FFI boundary is UB. On panic we
          // convert to E_UNEXPECTED so the WinRT caller sees a clean failure.
          let unwind_result =
            dynwinrt::diagnostics::catch_ffi_unwind(|| -> windows::core::HRESULT {
              let call_result = invoke_direct_js_callback_catching(
                &direct,
                "WinRT delegate",
                |env| {
                  args
                    .iter()
                    .cloned()
                    .map(DynWinRTValue::new)
                    .map(|value| unsafe { DynWinRTValue::to_napi_value(env, value) })
                    .collect()
                },
                |env, result| {
                  crate::winrt_implementation::reject_promise_or_thenable(
                    env,
                    result,
                    "WinRT delegate handlers",
                    "synchronously",
                  )
                },
              );
              if let Err(error) = call_result {
                dynwinrt::diagnostics::stderr_ln!("[dynwinrt] delegate dispatch error: {error}");
                let _ = windows::core::Error::new(
                  E_FAIL,
                  format!("WinRT delegate callback failed: {}", error.reason),
                );
                return E_FAIL;
              }
              windows::core::HRESULT(0)
            });
          return match unwind_result {
            Some(hr) => hr,
            None => {
              dynwinrt::diagnostics::stderr_ln!(
                "[dynwinrt] delegate: panic caught at FFI boundary"
              );
              E_UNEXPECTED
            }
          };
        }

        // Cross-thread fallback: schedule via the TSFN. This requires libuv to
        // be pumping on the JS thread, which is fine for classic Node.js work
        // but not for a JS thread stuck inside a foreign message pump.
        let status = tsfn.call(args.to_vec());
        if status == napi::Status::Ok {
          windows::core::HRESULT(0)
        } else {
          if !matches!(status, napi::Status::QueueFull | napi::Status::Closing) {
            dynwinrt::diagnostics::stderr_ln!(
              "[dynwinrt] delegate callback queue failed: {status}"
            );
          }
          E_FAIL
        }
      });

    let value =
      dynwinrt::delegate::try_create_delegate_value(iid.0, type_handles, delegate_callback)
        .map_err(|error| {
          crate::winrt_error::throw_dynwinrt_context(env, error, "DynWinRtDelegate.create")
        })?;
    Ok(Self::new(value))
  }

  /// Drop this owner's native reference without disconnecting native holders.
  /// Event registration code should release both this owner and its temporary
  /// toValue() result after the native event source has retained the delegate.
  #[napi]
  pub fn release(&mut self) {
    drop(self.0.replace(dynwinrt::WinRTValue::Null));
  }

  /// Get an independently owned value for passing the delegate to WinRT.
  #[napi]
  pub fn to_value(&self) -> napi::Result<DynWinRTValue> {
    let value = self.0.borrow();
    if matches!(*value, dynwinrt::WinRTValue::Null) {
      return Err(napi::Error::from_reason(
        "WinRT delegate owner has been released",
      ));
    }
    Ok(DynWinRTValue::new(value.clone()))
  }
}
