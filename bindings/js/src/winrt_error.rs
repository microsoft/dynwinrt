// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{borrow::Cow, ptr};

use dynwinrt::error_catalog::{
  self as catalog, ErrorClassification, ErrorLanguage::JavaScript, ErrorSurface,
};
use napi::{
  bindgen_prelude::{JsObjectValue, Object, ToNapiValue},
  sys, Env, Property, PropertyAttributes,
};

pub(crate) const CODE_GENERIC_FAILURE: &str = "GenericFailure";
pub(crate) const CODE_WINRT_CANCELED: &str = "ERR_WINRT_CANCELED";

#[derive(Clone, Debug)]
pub(crate) struct WinRtErrorPayload {
  pub(crate) message: String,
  pub(crate) hresult: Option<i32>,
  pub(crate) code: Option<&'static str>,
  surface: ErrorSurface,
  classification: ErrorClassification,
  win32_error: Option<u32>,
}

impl WinRtErrorPayload {
  pub(crate) fn generic(message: impl Into<String>) -> Self {
    Self {
      message: message.into(),
      hresult: None,
      code: Some(CODE_GENERIC_FAILURE),
      surface: ErrorSurface::WinRt,
      classification: catalog::classify_code("", JavaScript),
      win32_error: None,
    }
  }

  pub(crate) fn generic_async(message: impl Into<String>) -> Self {
    Self {
      code: None,
      ..Self::generic(message)
    }
  }

  pub(crate) fn canceled(message: impl Into<String>) -> Self {
    Self {
      code: Some(CODE_WINRT_CANCELED),
      classification: catalog::classify_code(CODE_WINRT_CANCELED, JavaScript),
      ..Self::generic(message)
    }
  }

  pub(crate) fn from_hresult(hresult: i32, message: impl Into<String>) -> Self {
    Self {
      message: message.into(),
      hresult: Some(hresult),
      code: Some(CODE_GENERIC_FAILURE),
      surface: ErrorSurface::WinRt,
      classification: catalog::classify_hresult(hresult, JavaScript),
      win32_error: catalog::extract_win32_error(hresult),
    }
  }

  pub(crate) fn from_hresult_async(hresult: i32, message: impl Into<String>) -> Self {
    Self {
      code: None,
      ..Self::from_hresult(hresult, message)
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

  pub(crate) fn com(mut self) -> Self {
    self.surface = ErrorSurface::Com;
    self.classification = self.classification.for_surface(self.surface);
    self
  }

  // A shared payload can be marked as COM after construction.
  pub(crate) fn message(&self) -> Cow<'_, str> {
    if let Some(hint) = self
      .hresult
      .filter(|_| matches!(self.surface, ErrorSurface::WinRt | ErrorSurface::Com))
      .and_then(|hr| self.classification.desktop_hint(hr))
      .filter(|hint| !self.message.contains(hint))
    {
      return match self.message.trim_end() {
        "" => Cow::Borrowed(hint),
        text => Cow::Owned(format!("{text} {hint}")),
      };
    }
    Cow::Borrowed(&self.message)
  }

  pub(crate) fn win32(error: &dynwinrt::Error, message: String) -> Self {
    let hresult = error_hresult(error);
    Self {
      message,
      hresult,
      code: Some(CODE_GENERIC_FAILURE),
      surface: ErrorSurface::Win32,
      classification: catalog::classify_dynwinrt_error(error, JavaScript),
      win32_error: hresult.and_then(catalog::extract_win32_error),
    }
  }

  pub(crate) fn win32_io(win32_error: Option<u32>, message: String) -> Self {
    Self {
      surface: ErrorSurface::Win32,
      hresult: win32_error.map(catalog::hresult_from_win32),
      win32_error,
      classification: win32_error.map_or_else(
        || catalog::classify_code("", JavaScript),
        |code| catalog::classify_win32_error(code, JavaScript),
      ),
      ..Self::generic(message)
    }
  }

  pub(crate) fn from_dynwinrt(error: dynwinrt::Error) -> Self {
    let classification = catalog::classify_dynwinrt_error(&error, JavaScript);
    let hresult = error_hresult(&error);
    Self {
      message: error.message(),
      hresult,
      code: Some(match error {
        dynwinrt::Error::Canceled | dynwinrt::Error::MemoryBufferInUse { .. } => {
          classification.code
        }
        _ => CODE_GENERIC_FAILURE,
      }),
      surface: ErrorSurface::WinRt,
      classification,
      win32_error: hresult.and_then(catalog::extract_win32_error),
    }
  }

  pub(crate) fn from_dynwinrt_async(error: dynwinrt::Error) -> Self {
    let mut payload = Self::from_dynwinrt(error);
    if payload.code != Some(CODE_WINRT_CANCELED) {
      payload.code = None;
    }
    payload
  }

  pub(crate) fn from_dynwinrt_with_context(error: dynwinrt::Error, prefix: &str) -> Self {
    let mut payload = Self::from_dynwinrt(error);
    payload.message = format!("{prefix}: {}", payload.message);
    if payload.code != Some(CODE_WINRT_CANCELED) {
      payload.code = Some(CODE_GENERIC_FAILURE);
    }
    payload
  }

  pub(crate) fn from_async_error(error: dynwinrt::Error) -> Self {
    let mut payload = Self::from_dynwinrt_async(error);
    payload.message = if payload.code == Some(CODE_WINRT_CANCELED) {
      "Async operation was canceled".into()
    } else {
      format!("Async operation failed: {}", payload.message)
    };
    payload
  }
}

pub(crate) fn error_hresult(error: &dynwinrt::Error) -> Option<i32> {
  match error {
    dynwinrt::Error::WindowsError(err) => Some(err.code().0),
    _ => None,
  }
}

fn field<T: ToNapiValue>(env: &Env, name: &str, value: T) -> napi::Result<Property> {
  Ok(
    Property::new()
      .with_utf8_name(name)?
      .with_napi_value(env, value)?
      .with_property_attributes(
        PropertyAttributes::Writable
          | PropertyAttributes::Enumerable
          | PropertyAttributes::Configurable,
      ),
  )
}

pub(crate) fn diagnostic_fields(
  env: &Env,
  classification: ErrorClassification,
  surface: ErrorSurface,
  code_field: &str,
) -> napi::Result<Vec<Property>> {
  let mut fields = vec![
    field(env, code_field, classification.code)?,
    field(env, "surface", surface.as_str())?,
    field(env, "retryable", classification.retryable)?,
  ];
  if let Some(hint) = classification.remediation {
    fields.push(field(env, "remediation", hint)?);
  }
  Ok(fields)
}

fn add_numbers(
  env: &Env,
  fields: &mut Vec<Property>,
  hresult: Option<i32>,
  win32_error: Option<u32>,
) -> napi::Result<()> {
  if let Some(hr) = hresult {
    fields.push(field(env, "hresult", hr)?);
    fields.push(field(env, "hresultHex", catalog::format_hresult_hex(hr))?);
  }
  if let Some(code) = win32_error {
    fields.push(field(env, "win32Error", code)?);
  }
  Ok(())
}

// The facade forwards only primitive diagnostic fields, never the original
// object, its localized message, or any cleanup resources.
#[napi_derive::napi]
pub fn inspect_error<'env>(
  env: Env,
  hresult: Option<i32>,
  win32_error: Option<u32>,
  surface: Option<String>,
  code: Option<String>,
  stage: Option<String>,
) -> napi::Result<Object<'env>> {
  let mut surface = match surface.as_deref() {
    Some("winrt") => ErrorSurface::WinRt,
    Some("com") => ErrorSurface::Com,
    Some("win32") => ErrorSurface::Win32,
    _ => ErrorSurface::Unknown,
  };
  let mut classification = catalog::classify_code(code.as_deref().unwrap_or_default(), JavaScript);
  if classification.code == "ERR_UNKNOWN" {
    if let Some(last) =
      win32_error.filter(|_| hresult.is_none() || code.as_deref() == Some("ERR_WIN32_LAST_ERROR"))
    {
      classification = catalog::classify_win32_error(last, JavaScript);
    } else if let Some(hr) = hresult {
      classification = catalog::classify_hresult(hr, JavaScript);
    }
  } else if surface == ErrorSurface::Unknown {
    surface = if classification.code == "ERR_WIN32_CLEANUP_FAILED" {
      ErrorSurface::Win32
    } else {
      ErrorSurface::WinRt
    };
  }
  let mut fields = diagnostic_fields(&env, classification.for_surface(surface), surface, "code")?;
  add_numbers(
    &env,
    &mut fields,
    hresult.or_else(|| win32_error.map(catalog::hresult_from_win32)),
    win32_error.or_else(|| hresult.and_then(catalog::extract_win32_error)),
  )?;
  if let Some(stage) = stage.filter(|_| surface != ErrorSurface::Unknown) {
    fields.push(field(&env, "stage", stage)?);
  }
  let mut info = Object::new(&env)?;
  info.define_properties(&fields)?;
  Ok(info)
}

#[cfg(test)]
mod tests {
  use super::*;
  use windows::{core::HRESULT, Win32::Foundation::RPC_E_CHANGED_MODE};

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
      assert!(sync.message().starts_with(&error.message()));
      assert!(sync.message().contains(action));
      assert_eq!(queued.message(), sync.message());
      assert_eq!(
        WinRtErrorPayload::from_hresult(hr, sync.message()).message(),
        sync.message()
      );
    }
    assert_eq!(
      WinRtErrorPayload::from_hresult(-1, "original").message(),
      "original"
    );
    let hr = RPC_E_CHANGED_MODE.0;
    let hint = WinRtErrorPayload::from_hresult(hr, "")
      .message()
      .into_owned();
    assert_eq!(WinRtErrorPayload::from_hresult(hr, " \r\n").message(), hint);
    assert_eq!(
      WinRtErrorPayload::from_hresult(hr, "original \r\n").message(),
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
  let message = payload.message();
  napi::check_status!(unsafe {
    sys::napi_create_string_utf8(
      env,
      message.as_ptr().cast(),
      message.len() as isize,
      &mut msg_val,
    )
  })?;
  let mut error = ptr::null_mut();
  napi::check_status!(unsafe { sys::napi_create_error(env, code_val, msg_val, &mut error) })?;
  let env_wrap = Env::from_raw(env);
  let mut fields = diagnostic_fields(
    &env_wrap,
    payload.classification,
    payload.surface,
    "dynwinrtCode",
  )?;
  add_numbers(&env_wrap, &mut fields, payload.hresult, payload.win32_error)?;
  Object::from_raw(env, error).define_properties(&fields)?;
  Ok(error)
}

pub(crate) fn throw_payload(env: Env, payload: WinRtErrorPayload) -> napi::Error {
  let mut pending = false;
  if unsafe { sys::napi_is_exception_pending(env.raw(), &mut pending) } == sys::Status::napi_ok
    && pending
  {
    return napi::Error::new(napi::Status::PendingException, String::new());
  }
  match create_error_value(env.raw(), &payload) {
    Ok(error) => {
      let status = unsafe { sys::napi_throw(env.raw(), error) };
      if status == sys::Status::napi_ok {
        napi::Error::new(napi::Status::PendingException, String::new())
      } else {
        napi::Error::from_reason(payload.message().into_owned())
      }
    }
    Err(_) => {
      let mut pending = false;
      if unsafe { sys::napi_is_exception_pending(env.raw(), &mut pending) } == sys::Status::napi_ok
        && pending
      {
        return napi::Error::new(napi::Status::PendingException, String::new());
      }
      napi::Error::from_reason(payload.message().into_owned())
    }
  }
}

pub(crate) fn throw_dynwinrt(env: Env, error: dynwinrt::Error) -> napi::Error {
  throw_payload(env, WinRtErrorPayload::from_dynwinrt(error))
}

pub(crate) fn throw_com(env: Env, error: dynwinrt::Error) -> napi::Error {
  throw_payload(env, WinRtErrorPayload::from_dynwinrt(error).com())
}

pub(crate) fn throw_com_windows(
  env: Env,
  error: &windows::core::Error,
  message: impl Into<String>,
) -> napi::Error {
  throw_payload(
    env,
    WinRtErrorPayload::from_windows_with_message(error, message).com(),
  )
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
