// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JavaScript/TypeScript bindings for desktop & WinUI interop (`IInitializeWithWindow`
//! and `Microsoft.UI.Interop` handle ↔ ID conversions).

use std::ptr;

use napi::{
  bindgen_prelude::{BigInt, FromNapiValue, ToNapiValue, Unknown},
  sys, Env, JsValue, ValueType,
};
use napi_derive::napi;
use windows::core::{IUnknown, Interface};

use crate::{js_storage, DynWinRTValue, WinGUID};

const SHARED_STORAGE_ERROR: &str = "SharedArrayBuffer is not supported for HWND input";

fn parse_numeric_handle(
  env: sys::napi_env,
  raw: sys::napi_value,
  label: &str,
) -> napi::Result<Option<usize>> {
  let mut value_type = sys::ValueType::napi_undefined;
  napi::check_status!(
    unsafe { sys::napi_typeof(env, raw, &mut value_type) },
    "{label}: failed to inspect handle type"
  )?;
  if value_type == sys::ValueType::napi_bigint {
    let bigint = unsafe { BigInt::from_napi_value(env, raw) }?;
    let (negative, bits, lossless) = bigint.get_u64();
    if negative || !lossless || bits as usize as u64 != bits {
      return Err(napi::Error::new(
        napi::Status::InvalidArg,
        format!("{label}: bigint must fit in an unsigned pointer on this target"),
      ));
    }
    return Ok(Some(bits as usize));
  }
  if value_type == sys::ValueType::napi_number {
    let mut number = 0.0;
    napi::check_status!(
      unsafe { sys::napi_get_value_double(env, raw, &mut number) },
      "{label}: failed to read numeric handle"
    )?;
    if !number.is_finite()
      || number < 0.0
      || number.fract() != 0.0
      || number > 9_007_199_254_740_991.0
      || number as u64 as usize as u64 != number as u64
    {
      return Err(napi::Error::new(
        napi::Status::InvalidArg,
        format!("{label}: number must be a non-negative safe integer that fits in a pointer"),
      ));
    }
    return Ok(Some(number as usize));
  }
  Ok(None)
}

pub(crate) fn parse_hwnd(value: &Unknown<'_>, label: &str) -> napi::Result<usize> {
  let env = value.value().env;
  let raw = value.value().value;
  if let Some(handle) = parse_numeric_handle(env, raw, label)? {
    return Ok(handle);
  }
  if let Some(array) = js_storage::uint8_array_info(env, raw, SHARED_STORAGE_ERROR)? {
    let expected = std::mem::size_of::<usize>();
    if array.length != expected {
      return Err(napi::Error::new(
        napi::Status::InvalidArg,
        format!("{label}: Buffer/Uint8Array must contain exactly {expected} bytes on this target"),
      ));
    }
    if array.pointer.is_null() {
      return Err(napi::Error::new(
        napi::Status::InvalidArg,
        format!("{label}: Buffer/Uint8Array backing storage is null"),
      ));
    }
    let bytes = unsafe { array.bytes() };
    #[cfg(target_pointer_width = "64")]
    let handle =
      u64::from_le_bytes(bytes.try_into().expect("validated handle byte length")) as usize;
    #[cfg(target_pointer_width = "32")]
    let handle =
      u32::from_le_bytes(bytes.try_into().expect("validated handle byte length")) as usize;
    return Ok(handle);
  }
  Err(napi::Error::new(
    napi::Status::InvalidArg,
    format!("{label}: expected bigint, number, Buffer, or Uint8Array"),
  ))
}

fn parse_handle_numeric_only(value: &Unknown<'_>, label: &str) -> napi::Result<usize> {
  let env = value.value().env;
  let raw = value.value().value;
  if let Some(handle) = parse_numeric_handle(env, raw, label)? {
    return Ok(handle);
  }
  Err(napi::Error::new(
    napi::Status::InvalidArg,
    format!("{label}: expected bigint or non-negative safe integer"),
  ))
}

fn parse_u64_scalar(
  env: sys::napi_env,
  raw: sys::napi_value,
  label: &str,
) -> napi::Result<Option<u64>> {
  let mut value_type = sys::ValueType::napi_undefined;
  napi::check_status!(
    unsafe { sys::napi_typeof(env, raw, &mut value_type) },
    "{label}: failed to inspect ID type"
  )?;
  if value_type == sys::ValueType::napi_bigint {
    let bigint = unsafe { BigInt::from_napi_value(env, raw) }?;
    let (negative, bits, lossless) = bigint.get_u64();
    if negative || !lossless {
      return Err(napi::Error::new(
        napi::Status::InvalidArg,
        format!("{label}: bigint must fit in an unsigned 64-bit integer"),
      ));
    }
    return Ok(Some(bits));
  }
  if value_type == sys::ValueType::napi_number {
    let mut number = 0.0;
    napi::check_status!(
      unsafe { sys::napi_get_value_double(env, raw, &mut number) },
      "{label}: failed to read numeric ID"
    )?;
    if !number.is_finite()
      || number < 0.0
      || number.fract() != 0.0
      || number > 9_007_199_254_740_991.0
    {
      return Err(napi::Error::new(
        napi::Status::InvalidArg,
        format!(
          "{label}: number must be a non-negative safe integer; use bigint for larger values"
        ),
      ));
    }
    return Ok(Some(number as u64));
  }
  Ok(None)
}

fn parse_u64_id(value: &Unknown<'_>, label: &str) -> napi::Result<u64> {
  let env = value.value().env;
  let raw = value.value().value;
  if let Some(id) = parse_u64_scalar(env, raw, label)? {
    return Ok(id);
  }
  if value.get_type()? == ValueType::Object {
    let mut is_array = false;
    napi::check_status!(
      unsafe { sys::napi_is_array(env, raw, &mut is_array) },
      "{label}: failed to inspect array"
    )?;
    let is_typed_array = js_storage::is_typed_array(env, raw, None)?;
    if !is_array && !is_typed_array {
      let mut has_value = false;
      napi::check_status!(
        unsafe { sys::napi_has_named_property(env, raw, c"value".as_ptr(), &mut has_value) },
        "{label}: failed to inspect ID object"
      )?;
      if has_value {
        let mut field = ptr::null_mut();
        napi::check_status!(
          unsafe { sys::napi_get_named_property(env, raw, c"value".as_ptr(), &mut field) },
          "{label}: failed to read .value property"
        )?;
        let field_label = format!("{label}.value");
        if let Some(id) = parse_u64_scalar(env, field, &field_label)? {
          return Ok(id);
        }
        return Err(napi::Error::new(
          napi::Status::InvalidArg,
          format!("{field_label}: expected bigint or non-negative safe integer"),
        ));
      }
    }
  }
  Err(napi::Error::new(
    napi::Status::InvalidArg,
    format!("{label}: expected {{ value: bigint }}, bigint, or non-negative safe integer"),
  ))
}

fn create_id_object<'env>(env: Env, value: u64) -> napi::Result<Unknown<'env>> {
  let raw_env = env.raw();
  let mut obj = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_create_object(raw_env, &mut obj) },
    "Failed to create interop ID object"
  )?;
  let val = unsafe { BigInt::to_napi_value(raw_env, BigInt::from(value)) }?;
  napi::check_status!(
    unsafe { sys::napi_set_named_property(raw_env, obj, c"value".as_ptr(), val) },
    "Failed to set .value on interop ID object"
  )?;
  unsafe { Unknown::from_napi_value(raw_env, obj) }
}

fn is_dynwinrt_value(value: &Unknown<'_>) -> bool {
  matches!(value.get_type(), Ok(ValueType::Object))
    && crate::winrt_implementation::require_instance::<DynWinRTValue>(value, "").is_ok()
}

pub(crate) fn with_native_value<T>(
  env: Env,
  value: &Unknown<'_>,
  operation: &str,
  use_value: impl FnOnce(&DynWinRTValue) -> napi::Result<T>,
) -> napi::Result<T> {
  let raw_env = env.raw();
  let native_raw = if is_dynwinrt_value(value) {
    value.raw()
  } else if matches!(value.get_type()?, ValueType::Object | ValueType::Function) {
    let mut has_obj = false;
    napi::check_status!(
      unsafe { sys::napi_has_named_property(raw_env, value.raw(), c"_obj".as_ptr(), &mut has_obj) },
      "{operation}: failed to inspect wrapper _obj"
    )?;
    if !has_obj {
      return Err(napi::Error::new(
        napi::Status::InvalidArg,
        format!("{operation}: expected a DynWinRtValue or projected WinRT object"),
      ));
    }
    let mut inner = ptr::null_mut();
    napi::check_status!(
      unsafe { sys::napi_get_named_property(raw_env, value.raw(), c"_obj".as_ptr(), &mut inner) },
      "{operation}: failed to read wrapper _obj"
    )?;
    let inner_unknown = unsafe { Unknown::from_napi_value(raw_env, inner) }?;
    if !is_dynwinrt_value(&inner_unknown) {
      return Err(napi::Error::new(
        napi::Status::InvalidArg,
        format!("{operation}: wrapper '_obj' property must be a DynWinRtValue"),
      ));
    }
    inner_unknown.raw()
  } else {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!("{operation}: expected a DynWinRtValue or projected WinRT object"),
    ));
  };

  unsafe { crate::native_class_ref::with_ref::<DynWinRTValue, _>(raw_env, native_raw, use_value) }
}

fn extract_winrt_receiver(
  env: Env,
  value: &Unknown<'_>,
  operation: &str,
) -> napi::Result<IUnknown> {
  with_native_value(env, value, operation, |native| {
    let is_async = {
      let winrt = native.checked_winrt_value()?;
      match &*winrt {
        dynwinrt::WinRTValue::Object(object) if !object.as_raw().is_null() => false,
        dynwinrt::WinRTValue::Async(_) => true,
        dynwinrt::WinRTValue::Null => {
          return Err(napi::Error::new(
            napi::Status::InvalidArg,
            format!("{operation}: receiver is null"),
          ));
        }
        other => {
          return Err(napi::Error::new(
            napi::Status::InvalidArg,
            format!(
              "{operation}: expected a WinRT object, got {:?}",
              other.get_type_kind()
            ),
          ));
        }
      }
    };
    native.checked_as_object()?.ok_or_else(|| {
      napi::Error::new(
        napi::Status::InvalidArg,
        if is_async {
          format!("{operation}: async receiver has no COM object")
        } else {
          format!("{operation}: receiver is null")
        },
      )
    })
  })
}

/// Return an independently releasable copy of a raw or projected WinRT value.
#[napi(ts_args_type = "value: DynWinRtValue | { readonly _obj: DynWinRtValue }")]
pub fn unwrap_native_value(env: Env, value: Unknown) -> napi::Result<DynWinRTValue> {
  let _call = crate::initialization::NativeCallGuard::enter();
  with_native_value(env, &value, "unwrapNativeValue()", |native| {
    native.clone_owned()
  })
}

#[napi(ts_args_type = "window: DynWinRtValue | { readonly _obj: DynWinRtValue }")]
pub fn get_window_native_handle(env: Env, window: Unknown) -> napi::Result<BigInt> {
  let _call = crate::initialization::NativeCallGuard::enter();
  with_native_value(env, &window, "getWindowNativeHandle()", |native| {
    let value = native.borrow_checked_winrt_value()?;
    dynwinrt::get_window_native_handle(&value)
      .map(|hwnd| BigInt::from(hwnd as u64))
      .map_err(|error| crate::winrt_error::throw_windows(env, error))
  })
}

fn window_result(
  env: Env,
  result: dynwinrt::Result<dynwinrt::WinRTValue>,
) -> napi::Result<DynWinRTValue> {
  result
    .map(DynWinRTValue::new)
    .map_err(|error| crate::winrt_error::throw_dynwinrt(env, error))
}

#[napi(
  ts_args_type = "className: string, interopIid: WinGuid, hwnd: bigint | number | Buffer | Uint8Array, targetIid: WinGuid, vtableSlot: number"
)]
pub fn get_for_window(
  env: Env,
  class_name: String,
  interop_iid: &WinGUID,
  hwnd: Unknown,
  target_iid: &WinGUID,
  vtable_slot: Unknown,
) -> napi::Result<DynWinRTValue> {
  let hwnd = parse_hwnd(&hwnd, "getForWindow() hwnd")?;
  if vtable_slot.get_type()? != ValueType::Number {
    return Err(napi::Error::from_reason("vtableSlot must be a number"));
  }
  let slot = parse_handle_numeric_only(&vtable_slot, "vtableSlot")?;
  let _call = crate::initialization::NativeCallGuard::enter();
  window_result(
    env,
    dynwinrt::get_for_window(&class_name, interop_iid.0, hwnd, target_iid.0, slot),
  )
}

#[napi(ts_args_type = "hwnd: bigint | number | Buffer | Uint8Array")]
pub fn create_graphics_capture_item_for_window(
  env: Env,
  hwnd: Unknown,
) -> napi::Result<DynWinRTValue> {
  let _call = crate::initialization::NativeCallGuard::enter();
  window_result(
    env,
    dynwinrt::create_graphics_capture_item_for_window(parse_hwnd(&hwnd, "hwnd")?),
  )
}

#[napi(ts_args_type = "hmonitor: bigint | number | Buffer | Uint8Array")]
pub fn create_graphics_capture_item_for_monitor(
  env: Env,
  hmonitor: Unknown,
) -> napi::Result<DynWinRTValue> {
  let _call = crate::initialization::NativeCallGuard::enter();
  window_result(
    env,
    dynwinrt::create_graphics_capture_item_for_monitor(parse_hwnd(&hmonitor, "hmonitor")?),
  )
}

#[napi(ts_args_type = "hwnd: bigint | number | Buffer | Uint8Array")]
pub fn get_data_transfer_manager_for_window(
  env: Env,
  hwnd: Unknown,
) -> napi::Result<DynWinRTValue> {
  let _call = crate::initialization::NativeCallGuard::enter();
  window_result(
    env,
    dynwinrt::get_data_transfer_manager_for_window(parse_hwnd(&hwnd, "hwnd")?),
  )
}

#[napi(ts_args_type = "hwnd: bigint | number | Buffer | Uint8Array")]
pub fn show_share_ui_for_window(env: Env, hwnd: Unknown) -> napi::Result<()> {
  let _call = crate::initialization::NativeCallGuard::enter();
  dynwinrt::show_share_ui_for_window(parse_hwnd(&hwnd, "hwnd")?)
    .map_err(|error| crate::winrt_error::throw_dynwinrt(env, error))
}

#[napi(ts_args_type = "hwnd: bigint | number | Buffer | Uint8Array")]
pub fn get_system_media_transport_controls_for_window(
  env: Env,
  hwnd: Unknown,
) -> napi::Result<DynWinRTValue> {
  let _call = crate::initialization::NativeCallGuard::enter();
  window_result(
    env,
    dynwinrt::get_system_media_transport_controls_for_window(parse_hwnd(&hwnd, "hwnd")?),
  )
}

/// Bind a WinRT desktop UI object (such as `FileOpenPicker`, `FolderPicker`, or
/// `MessageDialog`) to an owner `HWND` via `IInitializeWithWindow::Initialize`.
///
/// Accepts either a raw `DynWinRtValue` or a projected wrapper (`{ _obj }`),
/// and an `HWND` as `bigint`, safe `number`, or Electron `Buffer`/`Uint8Array`
/// of pointer width (`4` bytes on x86, `8` bytes on x64/ARM64).
#[napi(
  ts_args_type = "obj: DynWinRtValue | { readonly _obj: DynWinRtValue }, hwnd: bigint | number | Buffer | Uint8Array"
)]
pub fn initialize_with_window(env: Env, obj: Unknown, hwnd: Unknown) -> napi::Result<()> {
  let receiver = extract_winrt_receiver(env, &obj, "initializeWithWindow()")?;
  let hwnd = parse_hwnd(&hwnd, "initializeWithWindow() hwnd")?;
  dynwinrt::initialize_with_window(&receiver, hwnd)
    .map_err(|error| crate::winrt_error::throw_windows(env, error))
}

/// Convert a Win32 `HWND` (`bigint`, safe `number`, or Electron `Buffer`/`Uint8Array`)
/// to a `Microsoft.UI.WindowId` (`{ value: bigint }`).
#[napi(
  ts_args_type = "hwnd: bigint | number | Buffer | Uint8Array",
  ts_return_type = "{ value: bigint }"
)]
pub fn get_window_id_from_window<'env>(
  env: Env,
  hwnd: Unknown<'env>,
) -> napi::Result<Unknown<'env>> {
  let hwnd = parse_hwnd(&hwnd, "getWindowIdFromWindow() hwnd")?;
  let id = dynwinrt::get_window_id_from_window(hwnd)
    .map_err(|error| crate::winrt_error::throw_windows(env, error))?;
  create_id_object(env, id)
}

/// Convert a `Microsoft.UI.WindowId` (`{ value: bigint }`, `bigint`, or safe `number`)
/// to a Win32 `HWND` (`bigint`).
#[napi(ts_args_type = "windowId: { readonly value: bigint } | bigint | number")]
pub fn get_window_from_window_id(env: Env, window_id: Unknown) -> napi::Result<BigInt> {
  let id = parse_u64_id(&window_id, "getWindowFromWindowId() windowId")?;
  let hwnd = dynwinrt::get_window_from_window_id(id)
    .map_err(|error| crate::winrt_error::throw_windows(env, error))?;
  Ok(BigInt::from(hwnd as u64))
}

/// Convert a Win32 `HMONITOR` (`bigint` or safe `number`) to a
/// `Microsoft.UI.DisplayId` (`{ value: bigint }`).
#[napi(
  ts_args_type = "hmonitor: bigint | number",
  ts_return_type = "{ value: bigint }"
)]
pub fn get_display_id_from_monitor<'env>(
  env: Env,
  hmonitor: Unknown<'env>,
) -> napi::Result<Unknown<'env>> {
  let hmonitor = parse_handle_numeric_only(&hmonitor, "getDisplayIdFromMonitor() hmonitor")?;
  let id = dynwinrt::get_display_id_from_monitor(hmonitor)
    .map_err(|error| crate::winrt_error::throw_windows(env, error))?;
  create_id_object(env, id)
}

/// Convert a `Microsoft.UI.DisplayId` (`{ value: bigint }`, `bigint`, or safe `number`)
/// to a Win32 `HMONITOR` (`bigint`).
#[napi(ts_args_type = "displayId: { readonly value: bigint } | bigint | number")]
pub fn get_monitor_from_display_id(env: Env, display_id: Unknown) -> napi::Result<BigInt> {
  let id = parse_u64_id(&display_id, "getMonitorFromDisplayId() displayId")?;
  let hmonitor = dynwinrt::get_monitor_from_display_id(id)
    .map_err(|error| crate::winrt_error::throw_windows(env, error))?;
  Ok(BigInt::from(hmonitor as u64))
}

/// Convert a Win32 `HICON` (`bigint` or safe `number`) to a
/// `Microsoft.UI.IconId` (`{ value: bigint }`).
#[napi(
  ts_args_type = "hicon: bigint | number",
  ts_return_type = "{ value: bigint }"
)]
pub fn get_icon_id_from_icon<'env>(env: Env, hicon: Unknown<'env>) -> napi::Result<Unknown<'env>> {
  let hicon = parse_handle_numeric_only(&hicon, "getIconIdFromIcon() hicon")?;
  let id = dynwinrt::get_icon_id_from_icon(hicon)
    .map_err(|error| crate::winrt_error::throw_windows(env, error))?;
  create_id_object(env, id)
}

/// Convert a `Microsoft.UI.IconId` (`{ value: bigint }`, `bigint`, or safe `number`)
/// to a Win32 `HICON` (`bigint`).
#[napi(ts_args_type = "iconId: { readonly value: bigint } | bigint | number")]
pub fn get_icon_from_icon_id(env: Env, icon_id: Unknown) -> napi::Result<BigInt> {
  let id = parse_u64_id(&icon_id, "getIconFromIconId() iconId")?;
  let hicon = dynwinrt::get_icon_from_icon_id(id)
    .map_err(|error| crate::winrt_error::throw_windows(env, error))?;
  Ok(BigInt::from(hicon as u64))
}
