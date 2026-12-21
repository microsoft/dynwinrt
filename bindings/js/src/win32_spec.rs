// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{ffi::CStr, ops::Deref, ptr};

use dynwinrt::win32::descriptor::{
  FUNCTION_SPEC_KEYS, MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH, MAX_WIN32_NAME_LENGTH,
  MAX_WIN32_PARAMETERS, PARAMETER_SPEC_KEYS,
};
use napi::{
  bindgen_prelude::{FromNapiValue, TypeName, Unknown, ValidateNapiValue},
  sys, JsValue,
};

use super::{DynWin32FunctionSpec, DynWin32ParameterSpec, DynWin32Value};

pub struct Descriptor(String);

pub struct Name(String);

impl Name {
  pub fn into_string(self) -> String {
    self.0
  }
}

impl Deref for Name {
  type Target = String;
  fn deref(&self) -> &Self::Target {
    &self.0
  }
}

impl std::fmt::Display for Name {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    std::fmt::Display::fmt(&self.0, formatter)
  }
}

impl TypeName for Name {
  fn type_name() -> &'static str {
    "string"
  }
  fn value_type() -> napi::ValueType {
    napi::ValueType::String
  }
}

impl ValidateNapiValue for Name {}

impl FromNapiValue for Name {
  unsafe fn from_napi_value(env: sys::napi_env, raw: sys::napi_value) -> napi::Result<Self> {
    Ok(Self(string(
      env,
      raw,
      MAX_WIN32_NAME_LENGTH,
      "Win32 contract name",
    )?))
  }
}

impl Descriptor {
  pub fn into_string(self) -> String {
    self.0
  }
}

impl Deref for Descriptor {
  type Target = String;
  fn deref(&self) -> &Self::Target {
    &self.0
  }
}

impl TypeName for Descriptor {
  fn type_name() -> &'static str {
    "string"
  }
  fn value_type() -> napi::ValueType {
    napi::ValueType::String
  }
}

impl ValidateNapiValue for Descriptor {}

impl FromNapiValue for Descriptor {
  unsafe fn from_napi_value(env: sys::napi_env, raw: sys::napi_value) -> napi::Result<Self> {
    Ok(Self(string(
      env,
      raw,
      MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH,
      "native aggregate descriptor",
    )?))
  }
}

fn string(
  env: sys::napi_env,
  raw: sys::napi_value,
  limit: usize,
  description: &str,
) -> napi::Result<String> {
  let mut length = 0;
  napi::check_status!(unsafe {
    sys::napi_get_value_string_utf8(env, raw, ptr::null_mut(), 0, &mut length)
  })?;
  if length > limit {
    return Err(napi::Error::from_reason(format!(
      "{description} exceeds the {limit} byte safety limit"
    )));
  }
  let mut bytes = Vec::new();
  bytes
    .try_reserve_exact(length + 1)
    .map_err(|_| napi::Error::from_reason(format!("Unable to allocate {description}")))?;
  bytes.resize(length + 1, 0);
  let mut written = 0;
  napi::check_status!(unsafe {
    sys::napi_get_value_string_utf8(
      env,
      raw,
      bytes.as_mut_ptr().cast(),
      bytes.len(),
      &mut written,
    )
  })?;
  if written != length {
    return Err(napi::Error::from_reason(format!(
      "{description} length changed"
    )));
  }
  bytes.truncate(length);
  String::from_utf8(bytes)
    .map_err(|_| napi::Error::from_reason(format!("{description} is not valid UTF-8")))
}

fn property(
  env: sys::napi_env,
  object: sys::napi_value,
  name: &CStr,
) -> napi::Result<sys::napi_value> {
  let mut value = ptr::null_mut();
  napi::check_status!(unsafe {
    sys::napi_get_named_property(env, object, name.as_ptr(), &mut value)
  })?;
  Ok(value)
}

fn optional(env: sys::napi_env, raw: sys::napi_value) -> napi::Result<bool> {
  let mut kind = sys::ValueType::napi_undefined;
  napi::check_status!(unsafe { sys::napi_typeof(env, raw, &mut kind) })?;
  Ok(matches!(
    kind,
    sys::ValueType::napi_null | sys::ValueType::napi_undefined
  ))
}

fn optional_string(
  env: sys::napi_env,
  object: sys::napi_value,
  name: &CStr,
  limit: usize,
) -> napi::Result<Option<String>> {
  let value = property(env, object, name)?;
  if optional(env, value)? {
    Ok(None)
  } else {
    Ok(Some(string(env, value, limit, &name.to_string_lossy())?))
  }
}

fn optional_bool(
  env: sys::napi_env,
  object: sys::napi_value,
  name: &CStr,
) -> napi::Result<Option<bool>> {
  let value = property(env, object, name)?;
  if optional(env, value)? {
    return Ok(None);
  }
  let mut boolean = false;
  napi::check_status!(unsafe { sys::napi_get_value_bool(env, value, &mut boolean) })?;
  Ok(Some(boolean))
}

pub(super) fn closed_object(
  env: sys::napi_env,
  object: sys::napi_value,
  keys: &[&str],
) -> napi::Result<()> {
  let mut kind = sys::ValueType::napi_undefined;
  napi::check_status!(unsafe { sys::napi_typeof(env, object, &mut kind) })?;
  if kind != sys::ValueType::napi_object {
    return Err(napi::Error::from_reason(
      "Win32 native specification must be an object",
    ));
  }
  let mut properties = ptr::null_mut();
  napi::check_status!(unsafe {
    sys::napi_get_all_property_names(
      env,
      object,
      sys::KeyCollectionMode::own_only,
      sys::KeyFilter::all_properties,
      sys::KeyConversion::numbers_to_strings,
      &mut properties,
    )
  })?;
  validate_property_names(env, properties, keys)?;
  napi::check_status!(unsafe { sys::napi_get_property_names(env, object, &mut properties) })?;
  validate_property_names(env, properties, keys)
}

fn validate_property_names(
  env: sys::napi_env,
  properties: sys::napi_value,
  keys: &[&str],
) -> napi::Result<()> {
  let mut count = 0;
  napi::check_status!(unsafe { sys::napi_get_array_length(env, properties, &mut count) })?;
  if count as usize > keys.len() {
    return Err(napi::Error::from_reason(
      "Win32 native specification has unknown fields",
    ));
  }
  for index in 0..count {
    let mut key = ptr::null_mut();
    napi::check_status!(unsafe { sys::napi_get_element(env, properties, index, &mut key) })?;
    let mut kind = sys::ValueType::napi_undefined;
    napi::check_status!(unsafe { sys::napi_typeof(env, key, &mut kind) })?;
    if kind != sys::ValueType::napi_string {
      return Err(napi::Error::from_reason(
        "Unknown Win32 native specification symbol field",
      ));
    }
    let key = string(env, key, 128, "Win32 specification field")?;
    if !keys.contains(&key.as_str()) {
      return Err(napi::Error::from_reason(format!(
        "Unknown Win32 native specification field `{key}`"
      )));
    }
  }
  Ok(())
}

pub(super) fn function_spec(value: Unknown) -> napi::Result<DynWin32FunctionSpec> {
  let env = value.value().env;
  let raw = value.raw();
  closed_object(env, raw, FUNCTION_SPEC_KEYS)?;
  let dll = string(
    env,
    property(env, raw, c"dll")?,
    MAX_WIN32_NAME_LENGTH,
    "Win32 DLL name",
  )?;
  let entry_point = string(
    env,
    property(env, raw, c"entryPoint")?,
    MAX_WIN32_NAME_LENGTH,
    "Win32 export name",
  )?;
  let array = property(env, raw, c"parameters")?;
  let mut is_array = false;
  napi::check_status!(unsafe { sys::napi_is_array(env, array, &mut is_array) })?;
  if !is_array {
    return Err(napi::Error::from_reason(
      "Win32 parameters must be an array",
    ));
  }
  let mut count = 0;
  napi::check_status!(unsafe { sys::napi_get_array_length(env, array, &mut count) })?;
  if count as usize > MAX_WIN32_PARAMETERS {
    return Err(napi::Error::from_reason(format!(
      "Win32 parameter count exceeds the {MAX_WIN32_PARAMETERS} limit"
    )));
  }
  let mut parameters = Vec::new();
  parameters
    .try_reserve_exact(count as usize)
    .map_err(|_| napi::Error::from_reason("Unable to allocate Win32 parameters"))?;
  for index in 0..count {
    let mut parameter = ptr::null_mut();
    napi::check_status!(unsafe { sys::napi_get_element(env, array, index, &mut parameter) })?;
    closed_object(env, parameter, PARAMETER_SPEC_KEYS)?;
    parameters.push(DynWin32ParameterSpec {
      typ: string(
        env,
        property(env, parameter, c"type")?,
        MAX_WIN32_NAME_LENGTH,
        "Win32 parameter type",
      )?,
      direction: string(
        env,
        property(env, parameter, c"direction")?,
        MAX_WIN32_NAME_LENGTH,
        "Win32 parameter direction",
      )?,
      nullable: optional_bool(env, parameter, c"nullable")?,
      cleanup: optional_string(env, parameter, c"cleanup", MAX_WIN32_NAME_LENGTH)?,
      consumes_resource: optional_bool(env, parameter, c"consumesResource")?,
      resource_cleanup: optional_string(env, parameter, c"resourceCleanup", MAX_WIN32_NAME_LENGTH)?,
      aggregate_descriptor: optional_string(
        env,
        parameter,
        c"aggregateDescriptor",
        MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH,
      )?,
      pointee_descriptor: optional_string(
        env,
        parameter,
        c"pointeeDescriptor",
        MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH,
      )?,
    });
  }
  Ok(DynWin32FunctionSpec {
    dll,
    entry_point,
    parameters,
    return_type: optional_string(env, raw, c"returnType", MAX_WIN32_NAME_LENGTH)?,
    return_cleanup: optional_string(env, raw, c"returnCleanup", MAX_WIN32_NAME_LENGTH)?,
    success_rule: optional_string(env, raw, c"successRule", MAX_WIN32_NAME_LENGTH)?,
    capture_last_error: optional_bool(env, raw, c"captureLastError")?,
    calling_convention: optional_string(env, raw, c"callingConvention", MAX_WIN32_NAME_LENGTH)?,
    return_aggregate_descriptor: optional_string(
      env,
      raw,
      c"returnAggregateDescriptor",
      MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH,
    )?,
    call_contract_descriptor: optional_string(
      env,
      raw,
      c"callContractDescriptor",
      MAX_NATIVE_AGGREGATE_DESCRIPTOR_LENGTH,
    )?,
  })
}

pub(super) fn arguments<'a>(value: &'a Unknown) -> napi::Result<Vec<&'a DynWin32Value>> {
  map_arguments(value, |_, item| <&DynWin32Value>::from_unknown(item))
}

pub(super) fn map_arguments<'a, T>(
  value: &'a Unknown,
  mut read: impl FnMut(usize, Unknown<'a>) -> napi::Result<T>,
) -> napi::Result<Vec<T>> {
  let env = value.value().env;
  let raw = value.raw();
  let mut is_array = false;
  napi::check_status!(unsafe { sys::napi_is_array(env, raw, &mut is_array) })?;
  if !is_array {
    return Err(napi::Error::from_reason(
      "Win32 invocation arguments must be an array",
    ));
  }
  let mut count = 0;
  napi::check_status!(unsafe { sys::napi_get_array_length(env, raw, &mut count) })?;
  if count == 0 {
    return Ok(Vec::new());
  }
  if count as usize > MAX_WIN32_PARAMETERS {
    return Err(napi::Error::from_reason(format!(
      "Win32 argument count exceeds the {MAX_WIN32_PARAMETERS} limit"
    )));
  }
  let mut arguments = Vec::new();
  arguments
    .try_reserve_exact(count as usize)
    .map_err(|_| napi::Error::from_reason("Unable to allocate Win32 invocation arguments"))?;
  for index in 0..count {
    let mut element = ptr::null_mut();
    napi::check_status!(unsafe { sys::napi_get_element(env, raw, index, &mut element) })?;
    arguments.push(read(index as usize, unsafe {
      Unknown::from_napi_value(env, element)
    }?)?);
  }
  Ok(arguments)
}
