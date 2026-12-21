// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::ptr;

use napi::{
  bindgen_prelude::{JsObjectValue, Object},
  sys, Env, Property, PropertyAttributes,
};
use windows::core::HRESULT;
use windows::Win32::Foundation::{
  CO_E_NOTINITIALIZED, REGDB_E_CLASSNOTREG, RPC_E_CHANGED_MODE, RPC_E_WRONG_THREAD,
};

const NO_PACKAGE: HRESULT = HRESULT(0x80073D54u32 as i32);

fn with_hint(code: i32, mut message: String) -> String {
  let hint = match HRESULT(code) {
    CO_E_NOTINITIALIZED => "Initialize COM/WinRT on this thread with enterRoApartment() (use RO_INIT_SINGLETHREADED for UI threads).",
    RPC_E_CHANGED_MODE => "Do not mix STA and MTA on one thread; use a dedicated worker thread for a different apartment model.",
    RPC_E_WRONG_THREAD => "Dispatch the call back to the object's owning UI/STA thread.",
    NO_PACKAGE => "Provide package identity with MSIX or sparse package registration, or use an unpackaged alternative such as GetForWindow where supported.",
    REGDB_E_CLASSNOTREG => "For an unregistered class, initialize the Windows App SDK with initWinappsdk() or register the component directory with addComponentDllDirectory().",
    _ => return message,
  };
  if !message.contains(hint) {
    message.truncate(message.trim_end().len());
    if !message.is_empty() {
      message.push(' ');
    }
    message.push_str(hint);
  }
  message
}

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
      message: with_hint(hresult, message.into()),
      hresult: Some(hresult),
      code: Some(CODE_GENERIC_FAILURE),
    }
  }

  pub(crate) fn from_hresult_async(hresult: i32, message: impl Into<String>) -> Self {
    Self {
      message: with_hint(hresult, message.into()),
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

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn hresult_guidance_preserves_signed_code_and_description_once() {
    for (code, action) in [
      (0x800401F0u32, "enterRoApartment"),
      (0x80010106, "dedicated worker"),
      (0x8001010E, "owning UI/STA"),
      (0x80073D54, "sparse package"),
      (0x80040154, "addComponentDllDirectory"),
    ] {
      let hr = code as i32;
      let error = windows::core::Error::from_hresult(HRESULT(hr));
      let sync = WinRtErrorPayload::from_windows(error.clone());
      let queued = WinRtErrorPayload::from_windows_async(error.clone());
      assert_eq!(sync.hresult, Some(hr));
      assert_eq!(queued.hresult, Some(hr));
      assert!(sync.message.starts_with(&error.message()));
      assert!(sync.message.contains(action));
      assert_eq!(queued.message, sync.message);
      assert_eq!(with_hint(hr, sync.message.clone()), sync.message);
    }
    assert_eq!(with_hint(-1, "original".into()), "original");
    let hr = RPC_E_CHANGED_MODE.0;
    let hint = with_hint(hr, String::new());
    assert_eq!(with_hint(hr, " \r\n".into()), hint);
    assert_eq!(
      with_hint(hr, "original \r\n".into()),
      format!("original {hint}")
    );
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
