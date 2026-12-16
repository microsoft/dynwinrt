// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::ptr;

use napi::{
  bindgen_prelude::{JsObjectValue, Object},
  sys, Env, Property, PropertyAttributes,
};

pub(crate) const CODE_GENERIC_FAILURE: &str = "GenericFailure";
pub(crate) const CODE_WINRT_CANCELED: &str = "ERR_WINRT_CANCELED";

#[derive(Clone, Debug)]
pub(crate) struct WinRtErrorPayload {
  pub(crate) message: String,
  pub(crate) hresult: Option<i32>,
  pub(crate) code: Option<&'static str>,
}

impl WinRtErrorPayload {
  pub(crate) fn generic(message: impl Into<String>) -> Self {
    Self {
      message: message.into(),
      hresult: None,
      code: Some(CODE_GENERIC_FAILURE),
    }
  }

  pub(crate) fn generic_async(message: impl Into<String>) -> Self {
    Self {
      message: message.into(),
      hresult: None,
      code: None,
    }
  }

  pub(crate) fn canceled(message: impl Into<String>) -> Self {
    Self {
      message: message.into(),
      hresult: None,
      code: Some(CODE_WINRT_CANCELED),
    }
  }

  pub(crate) fn from_hresult(hresult: i32, message: impl Into<String>) -> Self {
    Self {
      message: message.into(),
      hresult: Some(hresult),
      code: Some(CODE_GENERIC_FAILURE),
    }
  }

  pub(crate) fn from_hresult_async(hresult: i32, message: impl Into<String>) -> Self {
    Self {
      message: message.into(),
      hresult: Some(hresult),
      code: None,
    }
  }

  pub(crate) fn from_windows(error: windows::core::Error) -> Self {
    Self::from_hresult(error.code().0, error.message())
  }

  pub(crate) fn from_windows_async(error: windows::core::Error) -> Self {
    Self::from_hresult_async(error.code().0, error.message())
  }

  pub(crate) fn from_windows_with_message(
    error: &windows::core::Error,
    message: impl Into<String>,
  ) -> Self {
    Self::from_hresult(error.code().0, message)
  }

  pub(crate) fn from_dynwinrt(error: dynwinrt::Error) -> Self {
    match error {
      dynwinrt::Error::WindowsError(err) => {
        let hresult = err.code().0;
        let message = dynwinrt::Error::WindowsError(err).message();
        Self::from_hresult(hresult, message)
      }
      dynwinrt::Error::Canceled => Self::canceled(dynwinrt::Error::Canceled.message()),
      dynwinrt::Error::MemoryBufferInUse { .. } => Self {
        code: Some("ERR_WINRT_MEMORY_BUFFER_IN_USE"),
        ..Self::generic(error.message())
      },
      other => Self::generic(other.message()),
    }
  }

  pub(crate) fn from_dynwinrt_async(error: dynwinrt::Error) -> Self {
    match error {
      dynwinrt::Error::WindowsError(err) => {
        let hresult = err.code().0;
        let message = dynwinrt::Error::WindowsError(err).message();
        Self::from_hresult_async(hresult, message)
      }
      dynwinrt::Error::Canceled => Self::canceled(dynwinrt::Error::Canceled.message()),
      other => Self::generic_async(other.message()),
    }
  }

  pub(crate) fn from_dynwinrt_with_context(error: dynwinrt::Error, prefix: &str) -> Self {
    match error {
      dynwinrt::Error::WindowsError(err) => {
        let hresult = err.code().0;
        let message = dynwinrt::Error::WindowsError(err).message();
        Self::from_hresult(hresult, format!("{prefix}: {message}"))
      }
      dynwinrt::Error::Canceled => {
        Self::canceled(format!("{prefix}: {}", dynwinrt::Error::Canceled.message()))
      }
      other => Self::generic(format!("{prefix}: {}", other.message())),
    }
  }

  pub(crate) fn from_async_error(error: dynwinrt::Error) -> Self {
    match error {
      dynwinrt::Error::Canceled => Self::canceled("Async operation was canceled"),
      dynwinrt::Error::WindowsError(err) => {
        let hresult = err.code().0;
        let message = dynwinrt::Error::WindowsError(err).message();
        Self::from_hresult_async(hresult, format!("Async operation failed: {message}"))
      }
      other => Self::generic_async(format!("Async operation failed: {}", other.message())),
    }
  }
}

pub(crate) fn create_error_value(
  env: sys::napi_env,
  payload: &WinRtErrorPayload,
) -> napi::Result<sys::napi_value> {
  let mut code_val = ptr::null_mut();
  if let Some(code) = payload.code {
    napi::check_status!(unsafe {
      sys::napi_create_string_utf8(
        env,
        code.as_ptr().cast(),
        code.len() as isize,
        &mut code_val,
      )
    })?;
  }
  let mut msg_val = ptr::null_mut();
  napi::check_status!(unsafe {
    sys::napi_create_string_utf8(
      env,
      payload.message.as_ptr().cast(),
      payload.message.len() as isize,
      &mut msg_val,
    )
  })?;
  let mut error = ptr::null_mut();
  napi::check_status!(unsafe { sys::napi_create_error(env, code_val, msg_val, &mut error) })?;
  if let Some(hresult) = payload.hresult {
    let env_wrap = Env::from_raw(env);
    let mut obj = Object::from_raw(env, error);
    obj.define_properties(&[Property::new()
      .with_utf8_name("hresult")?
      .with_napi_value(&env_wrap, hresult)?
      .with_property_attributes(
        PropertyAttributes::Writable
          | PropertyAttributes::Enumerable
          | PropertyAttributes::Configurable,
      )])?;
  }
  Ok(error)
}

pub(crate) fn throw_payload(env: Env, payload: WinRtErrorPayload) -> napi::Error {
  let mut pending = false;
  if unsafe { sys::napi_is_exception_pending(env.raw(), &mut pending) } == sys::Status::napi_ok
    && pending
  {
    return napi::Error::new(napi::Status::PendingException, String::new());
  }
  if payload.hresult.is_none() && payload.code == Some(CODE_GENERIC_FAILURE) {
    return napi::Error::from_reason(payload.message);
  }
  match create_error_value(env.raw(), &payload) {
    Ok(error) => {
      let status = unsafe { sys::napi_throw(env.raw(), error) };
      if status == sys::Status::napi_ok {
        napi::Error::new(napi::Status::PendingException, String::new())
      } else {
        napi::Error::from_reason(payload.message)
      }
    }
    Err(_) => {
      let mut pending = false;
      if unsafe { sys::napi_is_exception_pending(env.raw(), &mut pending) } == sys::Status::napi_ok
        && pending
      {
        return napi::Error::new(napi::Status::PendingException, String::new());
      }
      napi::Error::from_reason(payload.message)
    }
  }
}

pub(crate) fn throw_dynwinrt(env: Env, error: dynwinrt::Error) -> napi::Error {
  throw_payload(env, WinRtErrorPayload::from_dynwinrt(error))
}

pub(crate) fn throw_dynwinrt_context(
  env: Env,
  error: dynwinrt::Error,
  prefix: &str,
) -> napi::Error {
  throw_payload(
    env,
    WinRtErrorPayload::from_dynwinrt_with_context(error, prefix),
  )
}

pub(crate) fn throw_windows(env: Env, error: windows::core::Error) -> napi::Error {
  throw_payload(env, WinRtErrorPayload::from_windows(error))
}

pub(crate) fn throw_windows_with_message(
  env: Env,
  error: &windows::core::Error,
  message: impl Into<String>,
) -> napi::Error {
  throw_payload(
    env,
    WinRtErrorPayload::from_windows_with_message(error, message),
  )
}

pub(crate) fn throw_type_error(env: Env, message: impl Into<String>) -> napi::Error {
  let message = message.into();
  let mut pending = false;
  if unsafe { sys::napi_is_exception_pending(env.raw(), &mut pending) } == sys::Status::napi_ok
    && pending
  {
    return napi::Error::new(napi::Status::PendingException, String::new());
  }
  if env.throw_type_error(&message, None).is_ok() {
    napi::Error::new(napi::Status::PendingException, String::new())
  } else {
    napi::Error::new(napi::Status::InvalidArg, message)
  }
}
