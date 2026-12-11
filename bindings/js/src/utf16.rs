// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::mem::MaybeUninit;
use std::ptr;

use napi::{
  bindgen_prelude::{FromNapiValue, ToNapiValue, TypeName, Unknown, ValidateNapiValue},
  sys, Env, ValueType,
};
use windows::core::HSTRING;

const STACK_UTF16_CAP: usize = 256;
// Reserve 3 extra u16 slots (NUL terminator + 2 code units of slack so even a
// runtime that avoids splitting a surrogate pair at bufsize - 2 cannot mask
// truncation when `written <= STACK_UTF16_CAP`).
const STACK_UTF16_BUF_LEN: usize = STACK_UTF16_CAP + 3;

/// Direct UTF-16 N-API carrier for WinRT `HSTRING`, bypassing UTF-8 transcoding.
#[repr(transparent)]
pub struct JsHString(pub(crate) HSTRING);

impl TypeName for JsHString {
  fn type_name() -> &'static str {
    "String"
  }

  fn value_type() -> ValueType {
    ValueType::String
  }
}

impl ValidateNapiValue for JsHString {}

impl FromNapiValue for JsHString {
  unsafe fn from_napi_value(env: sys::napi_env, raw: sys::napi_value) -> napi::Result<Self> {
    unsafe { raw_js_to_hstring(env, raw) }.map(Self)
  }
}

impl ToNapiValue for JsHString {
  unsafe fn to_napi_value(env: sys::napi_env, value: Self) -> napi::Result<sys::napi_value> {
    unsafe { wide_to_raw_js(env, &value.0) }
  }
}

pub(crate) unsafe fn wide_to_raw_js(
  env: sys::napi_env,
  wide: &[u16],
) -> napi::Result<sys::napi_value> {
  let len = isize::try_from(wide.len())
    .map_err(|_| napi::Error::from_reason("UTF-16 string length exceeds N-API isize limit"))?;
  // Node-API requires a non-null pointer even when length == 0.
  let data_ptr = if wide.is_empty() {
    static EMPTY: u16 = 0;
    ptr::addr_of!(EMPTY)
  } else {
    wide.as_ptr()
  };
  let mut out = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_create_string_utf16(env, data_ptr, len, &mut out) },
    "Failed to create UTF-16 JavaScript string"
  )?;
  Ok(out)
}

pub(crate) fn hstring_to_js<'env>(env: Env, value: &HSTRING) -> napi::Result<Unknown<'env>> {
  let raw = unsafe { wide_to_raw_js(env.raw(), value) }?;
  unsafe { Unknown::from_napi_value(env.raw(), raw) }
}

pub(crate) fn str_to_js<'env>(env: Env, value: &str) -> napi::Result<Unknown<'env>> {
  let len = isize::try_from(value.len())
    .map_err(|_| napi::Error::from_reason("UTF-8 string length exceeds N-API isize limit"))?;
  let data_ptr = if value.is_empty() {
    static EMPTY: u8 = 0;
    ptr::addr_of!(EMPTY).cast()
  } else {
    value.as_ptr().cast()
  };
  let mut out = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_create_string_utf8(env.raw(), data_ptr, len, &mut out) },
    "Failed to create UTF-8 JavaScript string"
  )?;
  unsafe { Unknown::from_napi_value(env.raw(), out) }
}

pub(crate) unsafe fn raw_js_to_hstring(
  env: sys::napi_env,
  raw: sys::napi_value,
) -> napi::Result<HSTRING> {
  let mut value_type = sys::ValueType::napi_undefined;
  napi::check_status!(
    unsafe { sys::napi_typeof(env, raw, &mut value_type) },
    "Failed to inspect JavaScript value type for UTF-16 string"
  )?;
  if value_type != sys::ValueType::napi_string {
    return Err(crate::winrt_error::throw_type_error(
      Env::from_raw(env),
      "Expected a JavaScript string",
    ));
  }
  let mut stack = [MaybeUninit::<u16>::uninit(); STACK_UTF16_BUF_LEN];
  let mut written = 0usize;
  napi::check_status!(
    unsafe {
      sys::napi_get_value_string_utf16(
        env,
        raw,
        stack.as_mut_ptr().cast::<u16>(),
        STACK_UTF16_BUF_LEN,
        &mut written,
      )
    },
    "Failed to read UTF-16 JavaScript string"
  )?;
  if written == 0 {
    return Ok(HSTRING::new());
  }
  if written <= STACK_UTF16_CAP {
    let slice = unsafe { std::slice::from_raw_parts(stack.as_ptr().cast::<u16>(), written) };
    return Ok(HSTRING::from_wide(slice));
  }

  let mut total_len = 0usize;
  napi::check_status!(
    unsafe { sys::napi_get_value_string_utf16(env, raw, ptr::null_mut(), 0, &mut total_len) },
    "Failed to query UTF-16 JavaScript string length"
  )?;
  if total_len == 0 {
    return Ok(HSTRING::new());
  }
  if total_len <= written && written < STACK_UTF16_BUF_LEN {
    let slice = unsafe { std::slice::from_raw_parts(stack.as_ptr().cast::<u16>(), total_len) };
    return Ok(HSTRING::from_wide(slice));
  }
  if u32::try_from(total_len).is_err() {
    return Err(napi::Error::from_reason(
      "UTF-16 string length exceeds WinRT HSTRING u32 limit",
    ));
  }
  let buf_len = total_len
    .checked_add(1)
    .ok_or_else(|| napi::Error::from_reason("UTF-16 string buffer length overflow"))?;
  let mut heap = Vec::<u16>::new();
  heap
    .try_reserve_exact(buf_len)
    .map_err(|_| napi::Error::from_reason("Failed to allocate UTF-16 string buffer"))?;
  let mut heap_written = 0usize;
  napi::check_status!(
    unsafe {
      sys::napi_get_value_string_utf16(env, raw, heap.as_mut_ptr(), buf_len, &mut heap_written)
    },
    "Failed to read long UTF-16 JavaScript string"
  )?;
  if heap_written != total_len {
    return Err(napi::Error::from_reason(
      "UTF-16 JavaScript string length changed during copy",
    ));
  }
  unsafe { heap.set_len(total_len) };
  Ok(HSTRING::from_wide(&heap))
}
