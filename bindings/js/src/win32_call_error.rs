// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{ptr, sync::Arc};

use crate::winrt_error::{diagnostic_fields, error_hresult, throw_payload, WinRtErrorPayload};
use dynwinrt::error_catalog::{self as catalog, ErrorLanguage::JavaScript, ErrorSurface};
use dynwinrt::win32::{CallError, ResultTarget};
use napi::{
  bindgen_prelude::{JsObjectValue, Object, ToNapiValue},
  sys, Env, Property, PropertyAttributes,
};
use napi_derive::napi;

use super::{boundary, DynWin32Resource};

pub struct DynWin32CallError {
  context: String,
  error: Option<CallError>,
}
boundary::carrier!(DynWin32CallError, 8, "DynWin32CallError");

impl DynWin32CallError {
  fn error(&self) -> napi::Result<&CallError> {
    self
      .error
      .as_ref()
      .ok_or_else(|| napi::Error::from_reason("Win32 call error has not been installed"))
  }

  fn message(&self) -> napi::Result<String> {
    Ok(format!("{}{}", self.context, self.error()?.message()))
  }
}

pub(super) struct PreparedCallError {
  env: Env,
  object: sys::napi_value,
  state: *mut DynWin32CallError,
}

impl PreparedCallError {
  /// Prepare all JS storage before native dispatch can produce an owned result.
  pub(super) fn new(env: Env, context: String) -> napi::Result<Self> {
    let message = unsafe { String::to_napi_value(env.raw(), String::new()) }?;
    let mut object = ptr::null_mut();
    napi::check_status!(unsafe {
      sys::napi_create_error(env.raw(), ptr::null_mut(), message, &mut object)
    })?;
    let state = unsafe {
      boundary::wrap_existing(
        env.raw(),
        object,
        DynWin32CallError {
          context,
          error: None,
        },
      )
    }?;
    let mut fields = diagnostic_fields(
      &env,
      catalog::classify_code("ERR_WIN32_CLEANUP_FAILED", JavaScript),
      ErrorSurface::Win32,
      "dynwinrtCode",
    )?;
    fields.extend([
      Property::new()
        .with_utf8_name("message")?
        .with_getter(error_getter::<MESSAGE>)
        .with_property_attributes(PropertyAttributes::Configurable),
      Property::new()
        .with_utf8_name("hresult")?
        .with_getter(error_getter::<HRESULT>)
        .with_property_attributes(PropertyAttributes::Enumerable),
      Property::new()
        .with_utf8_name("hresultHex")?
        .with_getter(error_getter::<HEX>)
        .with_property_attributes(PropertyAttributes::Enumerable),
      Property::new()
        .with_utf8_name("win32Error")?
        .with_getter(error_getter::<LAST_ERROR>)
        .with_property_attributes(PropertyAttributes::Enumerable),
      Property::new()
        .with_utf8_name("name")?
        .with_napi_value(&env, "DynWin32CallError")?
        .with_property_attributes(PropertyAttributes::Configurable | PropertyAttributes::Writable),
      Property::new()
        .with_utf8_name("code")?
        .with_napi_value(&env, "GenericFailure")?
        .with_property_attributes(PropertyAttributes::Configurable | PropertyAttributes::Writable),
    ]);
    Object::from_raw(env.raw(), object).define_properties(&fields)?;
    Ok(Self { env, object, state })
  }

  pub(super) fn raise(self, error: CallError) -> napi::Error {
    // The callback's handle scope roots this object until napi_throw takes over.
    let state = unsafe { &mut *self.state };
    if error.cleanup_failures().is_empty() {
      return throw_payload(
        self.env,
        WinRtErrorPayload::win32(
          error.source_error(),
          format!("{}{}", state.context, error.message()),
        ),
      );
    }
    state.error = Some(error);
    // No allocation, coercion, or user-controlled toString/cause access occurs
    // between installing the native owner and throwing the existing Error.
    let status = unsafe { sys::napi_throw(self.env.raw(), self.object) };
    if status != sys::Status::napi_ok {
      return napi::Error::new(
        napi::Status::from(status),
        "Unable to throw the retained Win32 cleanup error",
      );
    }
    napi::Error::new(napi::Status::PendingException, String::new())
  }
}

const MESSAGE: u8 = 0;
const HRESULT: u8 = 1;
const HEX: u8 = 2;
const LAST_ERROR: u8 = 3;

unsafe extern "C" fn error_getter<const FIELD: u8>(
  env: sys::napi_env,
  info: sys::napi_callback_info,
) -> sys::napi_value {
  dynwinrt::diagnostics::catch_ffi_unwind(|| {
    let result = (|| {
      let mut receiver = ptr::null_mut();
      napi::check_status!(unsafe {
        sys::napi_get_cb_info(
          env,
          info,
          ptr::null_mut(),
          ptr::null_mut(),
          &mut receiver,
          ptr::null_mut(),
        )
      })?;
      let value = unsafe { &*boundary::unwrap::<DynWin32CallError>(env, receiver)? };
      if FIELD == MESSAGE {
        return unsafe { String::to_napi_value(env, value.message()?) };
      }
      let error = value.error()?;
      let hr = error_hresult(error.source_error()).or_else(|| {
        error
          .cleanup_failures()
          .first()
          .map(|failure| failure.error().code().0)
      });
      if let Some(hr) = hr {
        match FIELD {
          HRESULT => return unsafe { i32::to_napi_value(env, hr) },
          HEX => return unsafe { String::to_napi_value(env, catalog::format_hresult_hex(hr)) },
          LAST_ERROR => {
            if let Some(last) = catalog::extract_win32_error(hr) {
              return unsafe { u32::to_napi_value(env, last) };
            }
          }
          _ => unreachable!(),
        }
      }
      unsafe { <()>::to_napi_value(env, ()) }
    })();
    match result {
      Ok(value) => value,
      Err(error) => {
        unsafe { napi::JsError::from(error).throw_into(env) };
        ptr::null_mut()
      }
    }
  })
  .unwrap_or_else(|| {
    dynwinrt::diagnostics::stderr_ln!("[dynwinrt] panic in Win32 call error getter");
    ptr::null_mut()
  })
}

fn field<T: ToNapiValue>(env: &Env, name: &str, value: T) -> napi::Result<Property> {
  // Define own data fields without invoking inherited setters during recovery.
  Ok(
    Property::new()
      .with_utf8_name(name)?
      .with_napi_value(env, value)?
      .with_property_attributes(PropertyAttributes::Enumerable),
  )
}

#[napi(ts_return_type = "DynWin32CleanupFailure[]")]
pub fn win32_call_error_cleanup_failures<'env>(
  env: Env,
  value: &DynWin32CallError,
) -> napi::Result<Vec<Object<'env>>> {
  value
    .error()?
    .cleanup_failures()
    .iter()
    .map(|failure| {
      let mut target = Object::new(&env)?;
      let indices = match failure.target() {
        ResultTarget::Return {} => {
          target.define_properties(&[field(&env, "kind", "return")?])?;
          Vec::new()
        }
        ResultTarget::Parameter { index } => {
          target.define_properties(&[field(&env, "kind", "parameter")?])?;
          vec![("index", index)]
        }
        ResultTarget::AggregateField {
          parameter,
          field: index,
        } => {
          target.define_properties(&[field(&env, "kind", "aggregate-field")?])?;
          vec![("parameter", parameter), ("field", index)]
        }
      };
      for (name, index) in indices {
        let index = u32::try_from(index)
          .map_err(|_| napi::Error::from_reason("Win32 cleanup target index exceeds u32"))?;
        target.define_properties(&[field(&env, name, index)?])?;
      }
      let mut error = Object::new(&env)?;
      error.define_properties(&[
        field(&env, "code", failure.error().code().0)?,
        field(&env, "message", failure.error().to_string())?,
      ])?;
      let mut record = Object::new(&env)?;
      record.define_properties(&[
        field(&env, "target", target)?,
        field(&env, "error", error)?,
        field(
          &env,
          "resource",
          DynWin32Resource(Arc::clone(failure.resource())),
        )?,
      ])?;
      Ok(record)
    })
    .collect()
}

#[napi]
pub fn win32_call_error_retry_cleanup(env: Env, value: &DynWin32CallError) -> napi::Result<()> {
  value
    .error()?
    .retry_cleanup()
    .map_err(|error| super::throw_win32_windows(env, error))
}

#[cfg(feature = "test-hooks")]
#[napi]
pub fn win32_test_cleanup_failure(env: Env, no_cleanup: Option<bool>) -> napi::Result<()> {
  if no_cleanup == Some(true) {
    let error = windows::core::Error::from_hresult(windows::Win32::Foundation::E_ACCESSDENIED);
    return Err(
      PreparedCallError::new(env, "DynWin32Function test!noCleanup: ".into())?
        .raise(CallError::from(dynwinrt::Error::WindowsError(error))),
    );
  }
  let plan = dynwinrt::win32::test_cleanup_failure_plan()
    .map_err(|error| napi::Error::from_reason(error.message()))?;
  super::DynWin32Function::from_test_plan(plan)
    .invoke(env, Vec::new())
    .map(|_| ())
}
