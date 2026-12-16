// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::{
  apartment_owners::ApartmentOwner, create_direct_callback_resources,
  invoke_direct_js_callback_catching, managed_tsfn, DirectJsCallback, DynWinRTValue, WinGUID,
};
use napi::Env;
use napi_derive::napi;
#[cfg(feature = "test-hooks")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

type ElementFactoryGetFunction =
  napi::bindgen_prelude::Function<'static, DynWinRTValue, DynWinRTValue>;
type ElementFactoryRecycleFunction = napi::bindgen_prelude::Function<'static, DynWinRTValue, ()>;

#[cfg(feature = "test-hooks")]
pub(crate) static FINALIZED_ELEMENT_FACTORIES: AtomicU64 = AtomicU64::new(0);

struct ElementFactoryCallbacks {
  get_element: DirectJsCallback,
  recycle_element: DirectJsCallback,
  _cleanup: managed_tsfn::ManagedTsfn<()>,
}

type SharedElementFactoryCallbacks = Arc<Mutex<Option<Arc<ElementFactoryCallbacks>>>>;

impl ApartmentOwner for Mutex<Option<Arc<ElementFactoryCallbacks>>> {
  fn disconnect(&self) -> napi::Result<()> {
    let taken = self
      .lock()
      .map_err(|_| napi::Error::from_reason("IElementFactory callback state is poisoned"))?
      .take();
    drop(taken);
    Ok(())
  }
}

native_class! {
  pub struct DynWinRtElementFactory {
    value: DynWinRTValue,
    callbacks: SharedElementFactoryCallbacks,
  }
}

#[napi]
impl DynWinRtElementFactory {
  #[napi(factory)]
  pub fn create(
    env: Env,
    element_iid: &WinGUID,
    #[napi(ts_arg_type = "(args: DynWinRtValue) => DynWinRtValue")]
    get_element: ElementFactoryGetFunction,
    #[napi(ts_arg_type = "(args: DynWinRtValue) => void")]
    recycle_element: ElementFactoryRecycleFunction,
  ) -> napi::Result<DynWinRtElementFactory> {
    use napi::bindgen_prelude::ToNapiValue;
    use napi::JsValue;
    use windows::Win32::System::Threading::GetCurrentThreadId;

    const E_FAIL: windows::core::HRESULT = windows::core::HRESULT(0x80004005u32 as i32);
    const E_UNEXPECTED: windows::core::HRESULT = windows::core::HRESULT(0x8000FFFFu32 as i32);
    const RPC_E_WRONG_THREAD: windows::core::HRESULT = windows::core::HRESULT(0x8001010Eu32 as i32);
    const RO_E_CLOSED: windows::core::HRESULT = windows::core::HRESULT(0x80000013u32 as i32);

    let register_tid = unsafe { GetCurrentThreadId() };
    let element_iid = element_iid.0;
    let raw_env = env.raw();
    let raw_get = get_element.raw();
    let raw_recycle = recycle_element.raw();

    crate::winrt_implementation::reject_async_function(
      raw_env,
      raw_get,
      "IElementFactory getElement",
    )?;
    crate::winrt_implementation::reject_async_function(
      raw_env,
      raw_recycle,
      "IElementFactory recycleElement",
    )?;

    let (get_ref, get_async_context, get_finalizer) =
      create_direct_callback_resources(raw_env, raw_get, b"dynwinrt.elementFactory.getElement")?;
    let (recycle_ref, recycle_async_context, recycle_finalizer) =
      match create_direct_callback_resources(
        raw_env,
        raw_recycle,
        b"dynwinrt.elementFactory.recycleElement",
      ) {
        Ok(resources) => resources,
        Err(error) => {
          get_finalizer(raw_env);
          return Err(error);
        }
      };

    let callbacks: SharedElementFactoryCallbacks = Arc::new(Mutex::new(None));
    let weak_callbacks = Arc::downgrade(&callbacks);
    let combined_finalizer: Box<managed_tsfn::TsfnFinalizer> = Box::new(move |env| {
      if let Some(slot) = weak_callbacks.upgrade() {
        let taken = slot.lock().ok().and_then(|mut guard| guard.take());
        drop(taken);
      }
      get_finalizer(env);
      recycle_finalizer(env);
      #[cfg(feature = "test-hooks")]
      FINALIZED_ELEMENT_FACTORIES.fetch_add(1, Ordering::Relaxed);
    });

    // Weak TSFN acts as the env-cleanup / cross-thread finalizer bridge without
    // keeping an otherwise idle Node event loop alive.
    let cleanup =
      managed_tsfn::ManagedTsfn::<()>::create_cleanup(raw_env, raw_get, combined_finalizer)?;
    let lifecycle = cleanup.lifecycle();
    *callbacks
      .lock()
      .map_err(|_| napi::Error::from_reason("IElementFactory callback state is poisoned"))? =
      Some(Arc::new(ElementFactoryCallbacks {
        get_element: DirectJsCallback {
          env: raw_env,
          callback_ref: get_ref,
          async_context: get_async_context,
          lifecycle: lifecycle.clone(),
        },
        recycle_element: DirectJsCallback {
          env: raw_env,
          callback_ref: recycle_ref,
          async_context: recycle_async_context,
          lifecycle,
        },
        _cleanup: cleanup,
      }));

    let get_callbacks = callbacks.clone();
    let get_callback: dynwinrt::ElementFactoryGetCallback = Box::new(move |args| {
      if unsafe { GetCurrentThreadId() } != register_tid {
        return Err(RPC_E_WRONG_THREAD);
      }

      let active = match get_callbacks.lock() {
        Ok(guard) => match guard.as_ref() {
          Some(active) => active.clone(),
          None => return Err(RO_E_CLOSED),
        },
        Err(_) => return Err(E_FAIL),
      };
      if active.get_element.lifecycle.is_closing() {
        return Err(RO_E_CLOSED);
      }

      let js_arg = DynWinRTValue::new(args.clone());
      let result =
        dynwinrt::diagnostics::catch_ffi_unwind(|| -> napi::Result<dynwinrt::WinRTValue> {
          invoke_direct_js_callback_catching(
            &active.get_element,
            "IElementFactory getElement",
            |env| unsafe { Ok(vec![DynWinRTValue::to_napi_value(env, js_arg)?]) },
            |env, raw_result| unsafe {
              crate::native_class_ref::with_ref::<DynWinRTValue, _>(env, raw_result, |value| {
                value
                  .clone_checked_winrt_value()?
                  .cast(&element_iid)
                  .map_err(|error| napi::Error::from_reason(error.message()))
              })
            },
          )
        });

      match result {
        Some(Ok(value)) => Ok(value),
        Some(Err(error)) => {
          dynwinrt::diagnostics::stderr_ln!(
            "[dynwinrt] IElementFactory getElement dispatch error: {error}"
          );
          Err(E_FAIL)
        }
        None => Err(E_UNEXPECTED),
      }
    });

    let recycle_callbacks = callbacks.clone();
    let recycle_callback: dynwinrt::ElementFactoryRecycleCallback = Box::new(move |args| {
      if unsafe { GetCurrentThreadId() } != register_tid {
        return RPC_E_WRONG_THREAD;
      }

      let active = match recycle_callbacks.lock() {
        Ok(guard) => match guard.as_ref() {
          Some(active) => active.clone(),
          None => return RO_E_CLOSED,
        },
        Err(_) => return E_FAIL,
      };
      if active.recycle_element.lifecycle.is_closing() {
        return RO_E_CLOSED;
      }

      let js_arg = DynWinRTValue::new(args.clone());
      let result = dynwinrt::diagnostics::catch_ffi_unwind(|| -> napi::Result<()> {
        invoke_direct_js_callback_catching(
          &active.recycle_element,
          "IElementFactory recycleElement",
          |env| unsafe { Ok(vec![DynWinRTValue::to_napi_value(env, js_arg)?]) },
          |_env, _raw_result| Ok(()),
        )
      });

      match result {
        Some(Ok(())) => windows::core::HRESULT(0),
        Some(Err(error)) => {
          dynwinrt::diagnostics::stderr_ln!(
            "[dynwinrt] IElementFactory recycleElement dispatch error: {error}"
          );
          E_FAIL
        }
        None => E_UNEXPECTED,
      }
    });

    crate::apartment_owners::register_shared(&callbacks);
    Ok(DynWinRtElementFactory {
      value: DynWinRTValue::new(dynwinrt::create_element_factory_value(
        get_callback,
        recycle_callback,
      )),
      callbacks,
    })
  }

  #[napi]
  pub fn to_value(&self) -> napi::Result<DynWinRTValue> {
    self
      .value
      .clone_checked_winrt_value()
      .map(DynWinRTValue::new)
  }

  #[napi]
  pub fn release_callbacks(&self) -> napi::Result<()> {
    self.callbacks.disconnect()
  }
}
