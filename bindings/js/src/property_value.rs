// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Explicit conversion between JavaScript values and WinRT `Object`
//! (`IInspectable`) values via `Windows.Foundation.PropertyValue`.
//!
//! Generated bindings keep `Object` values native (`DynWinRtValue | null`).
//! Applications convert explicitly:
//! - [`unbox_object`] reads a boxed `IPropertyValue` payload (all 37
//!   language-neutral `PropertyType` variants);
//! - [`to_winrt_object`] boxes a JavaScript value as a system
//!   `Windows.Foundation.PropertyValue`, never guessing ambiguous WinRT
//!   numeric types (`number` / `bigint` require an explicit `propertyType`
//!   or `typedPropertyValue(...)`).

use std::ptr;

use dynwinrt::{PropertyValueData as Data, PropertyValueUnboxResult, WinRTValue};
use napi::{
  bindgen_prelude::{Array, BigInt, Either, FromNapiValue, ToNapiValue, Unknown},
  sys, Env, JsValue, ValueType,
};
use napi_derive::napi;
use windows::core::{IUnknown, GUID, HRESULT};
use windows::Foundation::{DateTime, Point, PropertyType, Rect, Size, TimeSpan};

use crate::{js_numbers::*, js_storage, winrt_array, DynWinRTValue, WinGUID};

/// Maximum nesting depth for recursive `InspectableArray` boxing/unboxing.
const MAX_NESTING: usize = 64;

/// Unix epoch (1970-01-01T00:00:00Z) relative to WinRT epoch (1601-01-01T00:00:00Z)
/// in 100-nanosecond ticks.
const WINRT_EPOCH_OFFSET_TICKS: i128 = 116_444_736_000_000_000;
const TICKS_PER_MILLISECOND: i128 = 10_000;

const SUPPORTED_INPUTS: &str = "null, a DynWinRtValue or projected WinRT object, boolean, \
string, WinGuid, Date, a TypedArray (Buffer/Uint8Array, Int16Array, Uint16Array, Int32Array, \
Uint32Array, BigInt64Array, BigUint64Array, Float32Array, Float64Array), typedPropertyValue(...), \
or a non-empty homogeneous Array of boolean, string, WinGuid, or Date";

fn property_value_guid(value: GUID) -> String {
  crate::winrt_types::format_guid(&value)
}

fn to_unknown<'env, T: ToNapiValue>(env: Env, value: T) -> napi::Result<Unknown<'env>> {
  let value = unsafe { T::to_napi_value(env.raw(), value) }?;
  unsafe { Unknown::from_napi_value(env.raw(), value) }
}

fn null_unknown<'env>(env: Env) -> napi::Result<Unknown<'env>> {
  let mut value = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_get_null(env.raw(), &mut value) },
    "Failed to create JavaScript null"
  )?;
  unsafe { Unknown::from_napi_value(env.raw(), value) }
}

fn symbol_for(env: sys::napi_env, key: &str) -> napi::Result<sys::napi_value> {
  let mut global = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_get_global(env, &mut global) },
    "Failed to read global object"
  )?;
  let mut symbol_ctor = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_get_named_property(env, global, c"Symbol".as_ptr(), &mut symbol_ctor) },
    "Failed to read global Symbol"
  )?;
  let mut for_fn = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_get_named_property(env, symbol_ctor, c"for".as_ptr(), &mut for_fn) },
    "Failed to read Symbol.for"
  )?;
  let mut key_val = ptr::null_mut();
  napi::check_status!(
    unsafe {
      sys::napi_create_string_utf8(env, key.as_ptr().cast(), key.len() as isize, &mut key_val)
    },
    "Failed to create Symbol.for key"
  )?;
  let mut sym = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_call_function(env, symbol_ctor, for_fn, 1, &key_val, &mut sym) },
    "Failed to invoke Symbol.for"
  )?;
  Ok(sym)
}

fn set_named(
  env: sys::napi_env,
  obj: sys::napi_value,
  name: &std::ffi::CStr,
  value: sys::napi_value,
) -> napi::Result<()> {
  napi::check_status!(
    unsafe { sys::napi_set_named_property(env, obj, name.as_ptr(), value) },
    "Failed to set object property"
  )
}

fn freeze_object(env: sys::napi_env, obj: sys::napi_value) -> napi::Result<()> {
  napi::check_status!(
    unsafe { sys::napi_object_freeze(env, obj) },
    "Failed to freeze object"
  )
}

fn create_js_object(env: sys::napi_env) -> napi::Result<sys::napi_value> {
  let mut obj = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_create_object(env, &mut obj) },
    "Failed to create JavaScript object"
  )?;
  Ok(obj)
}

fn create_tagged_value<'env>(
  env: Env,
  property_type: PropertyType,
  inner: Unknown<'env>,
) -> napi::Result<Unknown<'env>> {
  let raw_env = env.raw();
  let obj = create_js_object(raw_env)?;
  let brand = symbol_for(raw_env, "dynwinrt.propertyValue")?;
  let true_val = unsafe { bool::to_napi_value(raw_env, true) }?;
  napi::check_status!(
    unsafe { sys::napi_set_property(raw_env, obj, brand, true_val) },
    "Failed to attach property value brand"
  )?;
  let pt_val = unsafe { i32::to_napi_value(raw_env, property_type.0) }?;
  set_named(raw_env, obj, c"propertyType", pt_val)?;
  set_named(raw_env, obj, c"value", inner.raw())?;
  freeze_object(raw_env, obj)?;
  unsafe { Unknown::from_napi_value(raw_env, obj) }
}

fn create_datetime_object<'env>(env: Env, value: DateTime) -> napi::Result<Unknown<'env>> {
  let raw_env = env.raw();
  let obj = create_js_object(raw_env)?;
  let ticks = unsafe { BigInt::to_napi_value(raw_env, BigInt::from(value.UniversalTime)) }?;
  set_named(raw_env, obj, c"universalTime", ticks)?;
  unsafe { Unknown::from_napi_value(raw_env, obj) }
}

fn create_timespan_object<'env>(env: Env, value: TimeSpan) -> napi::Result<Unknown<'env>> {
  let raw_env = env.raw();
  let obj = create_js_object(raw_env)?;
  let duration = unsafe { BigInt::to_napi_value(raw_env, BigInt::from(value.Duration)) }?;
  set_named(raw_env, obj, c"duration", duration)?;
  unsafe { Unknown::from_napi_value(raw_env, obj) }
}

fn create_point_object<'env>(env: Env, value: Point) -> napi::Result<Unknown<'env>> {
  let raw_env = env.raw();
  let obj = create_js_object(raw_env)?;
  let x = unsafe { f64::to_napi_value(raw_env, f64::from(value.X)) }?;
  let y = unsafe { f64::to_napi_value(raw_env, f64::from(value.Y)) }?;
  set_named(raw_env, obj, c"x", x)?;
  set_named(raw_env, obj, c"y", y)?;
  unsafe { Unknown::from_napi_value(raw_env, obj) }
}

fn create_size_object<'env>(env: Env, value: Size) -> napi::Result<Unknown<'env>> {
  let raw_env = env.raw();
  let obj = create_js_object(raw_env)?;
  let w = unsafe { f64::to_napi_value(raw_env, f64::from(value.Width)) }?;
  let h = unsafe { f64::to_napi_value(raw_env, f64::from(value.Height)) }?;
  set_named(raw_env, obj, c"width", w)?;
  set_named(raw_env, obj, c"height", h)?;
  unsafe { Unknown::from_napi_value(raw_env, obj) }
}

fn create_rect_object<'env>(env: Env, value: Rect) -> napi::Result<Unknown<'env>> {
  let raw_env = env.raw();
  let obj = create_js_object(raw_env)?;
  let x = unsafe { f64::to_napi_value(raw_env, f64::from(value.X)) }?;
  let y = unsafe { f64::to_napi_value(raw_env, f64::from(value.Y)) }?;
  let w = unsafe { f64::to_napi_value(raw_env, f64::from(value.Width)) }?;
  let h = unsafe { f64::to_napi_value(raw_env, f64::from(value.Height)) }?;
  set_named(raw_env, obj, c"x", x)?;
  set_named(raw_env, obj, c"y", y)?;
  set_named(raw_env, obj, c"width", w)?;
  set_named(raw_env, obj, c"height", h)?;
  unsafe { Unknown::from_napi_value(raw_env, obj) }
}

fn create_array_from_unknowns<'env>(
  env: Env,
  items: impl ExactSizeIterator<Item = napi::Result<Unknown<'env>>>,
) -> napi::Result<Unknown<'env>> {
  let raw_env = env.raw();
  let mut result = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_create_array_with_length(raw_env, items.len(), &mut result) },
    "Failed to create JavaScript array"
  )?;
  for (index, item) in items.enumerate() {
    let item = item?;
    napi::check_status!(
      unsafe { sys::napi_set_element(raw_env, result, index as u32, item.raw()) },
      "Failed to populate JavaScript array"
    )?;
  }
  unsafe { Unknown::from_napi_value(raw_env, result) }
}

fn utf16_unknown<'env>(env: Env, value: &[u16]) -> napi::Result<Unknown<'env>> {
  let length = isize::try_from(value.len())
    .map_err(|_| napi::Error::from_reason("WinRT Char16 string is too large for JavaScript"))?;
  let mut result = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_create_string_utf16(env.raw(), value.as_ptr(), length, &mut result) },
    "Failed to create JavaScript UTF-16 string"
  )?;
  unsafe { Unknown::from_napi_value(env.raw(), result) }
}

fn utf16_array_unknown<'env>(env: Env, values: Vec<u16>) -> napi::Result<Unknown<'env>> {
  create_array_from_unknowns(
    env,
    values.into_iter().map(|value| utf16_unknown(env, &[value])),
  )
}

/// Throw an Error for payloadless `IPropertyValue` kinds (`Empty`,
/// `Inspectable`, `OtherType`, `OtherTypeArray`, or unknown enum values),
/// attaching `Symbol.for('dynwinrt.unsupportedPropertyType')` so
/// `objectValueView` can distinguish unsupported kinds from real getter errors.
fn throw_unsupported_property_type(env: Env, property_type: PropertyType) -> napi::Error {
  let error = dynwinrt::Error::WindowsError(windows::core::Error::new(
    HRESULT(0x80004001_u32 as i32),
    format!("Unsupported WinRT IPropertyValue type: {}", property_type.0),
  ));
  let message = error.message();
  let raw_env = env.raw();
  let mut msg_val = ptr::null_mut();
  let mut err_obj = ptr::null_mut();
  if unsafe {
    sys::napi_create_string_utf8(
      raw_env,
      message.as_ptr().cast(),
      message.len() as isize,
      &mut msg_val,
    ) == sys::Status::napi_ok
      && sys::napi_create_error(raw_env, ptr::null_mut(), msg_val, &mut err_obj)
        == sys::Status::napi_ok
  } {
    if let (Ok(sym), Ok(pt_val)) = (
      symbol_for(raw_env, "dynwinrt.unsupportedPropertyType"),
      unsafe { i32::to_napi_value(raw_env, property_type.0) },
    ) {
      let _ = unsafe { sys::napi_set_property(raw_env, err_obj, sym, pt_val) };
    }
    if unsafe { sys::napi_throw(raw_env, err_obj) } == sys::Status::napi_ok {
      return napi::Error::new(napi::Status::PendingException, String::new());
    }
  }
  napi::Error::from_reason(message)
}

fn parse_unbox_options(options: Option<Unknown<'_>>) -> napi::Result<bool> {
  let Some(options) = options else {
    return Ok(false);
  };
  match options.get_type()? {
    ValueType::Undefined => Ok(false),
    ValueType::Object => {
      let raw_env = options.value().env;
      let mut prop = ptr::null_mut();
      napi::check_status!(
        unsafe {
          sys::napi_get_named_property(raw_env, options.raw(), c"preserveType".as_ptr(), &mut prop)
        },
        "unboxObject: failed to read options.preserveType"
      )?;
      let prop = unsafe { Unknown::from_napi_value(raw_env, prop) }?;
      match prop.get_type()? {
        ValueType::Undefined => Ok(false),
        ValueType::Boolean => unsafe { bool::from_napi_value(raw_env, prop.raw()) },
        _ => Err(napi::Error::new(
          napi::Status::InvalidArg,
          "unboxObject: options.preserveType must be a boolean",
        )),
      }
    }
    _ => Err(napi::Error::new(
      napi::Status::InvalidArg,
      "unboxObject: options must be an object",
    )),
  }
}

/// Pure-Rust representation of a recursively unboxed WinRT `IPropertyValue`.
///
/// Extracting the full tree in Rust before creating any JavaScript objects
/// ensures that a failure on any later element (unsupported `PropertyType`,
/// getter error, or nesting overflow) drops all previously extracted `IUnknown`
/// handles deterministically without leaking JS `DynWinRtValue` wrappers.
enum UnboxedNode {
  Null,
  Object(IUnknown),
  /// Any `PropertyValueData` variant other than `InspectableArray`.
  Leaf(Data),
  InspectableArray(Vec<UnboxedNode>),
}

enum UnboxExtractError {
  Unsupported(PropertyType),
  Message(String),
}

fn extract_unboxed_iunknown(
  object: IUnknown,
  depth: usize,
) -> Result<UnboxedNode, UnboxExtractError> {
  let winrt = WinRTValue::object(object);
  match dynwinrt::unbox_property_value(&winrt)
    .map_err(|error| UnboxExtractError::Message(error.message()))?
  {
    PropertyValueUnboxResult::Null => Ok(UnboxedNode::Null),
    PropertyValueUnboxResult::NotPropertyValue => match winrt {
      WinRTValue::Object(object) => Ok(UnboxedNode::Object(object.into_unknown())),
      _ => Ok(UnboxedNode::Null),
    },
    PropertyValueUnboxResult::Unsupported(pt) => Err(UnboxExtractError::Unsupported(pt)),
    PropertyValueUnboxResult::Value(data) => extract_unboxed_data(data, depth),
  }
}

fn extract_unboxed_data(value: Data, depth: usize) -> Result<UnboxedNode, UnboxExtractError> {
  match value {
    Data::InspectableArray(items) => {
      if depth >= MAX_NESTING {
        return Err(UnboxExtractError::Message(format!(
          "WinRT InspectableArray values nest more than {MAX_NESTING} levels"
        )));
      }
      let mut nodes = Vec::with_capacity(items.len());
      for item in items {
        match item {
          None => nodes.push(UnboxedNode::Null),
          Some(object) => nodes.push(extract_unboxed_iunknown(object, depth + 1)?),
        }
      }
      Ok(UnboxedNode::InspectableArray(nodes))
    }
    other => Ok(UnboxedNode::Leaf(other)),
  }
}

fn rollback_created_wrappers(env: sys::napi_env, wrappers: &[sys::napi_value]) {
  for &raw in wrappers.iter().rev() {
    let _ = unsafe {
      crate::native_class_ref::with_ref::<DynWinRTValue, _>(env, raw, |value| {
        let _ = value.release();
        Ok(())
      })
    };
  }
}

fn materialize_unboxed_node<'env>(
  env: Env,
  node: UnboxedNode,
  preserve_type: bool,
  created_wrappers: &mut Vec<sys::napi_value>,
) -> napi::Result<Unknown<'env>> {
  match node {
    UnboxedNode::Null => null_unknown(env),
    UnboxedNode::Object(object) => {
      let wrapped = to_unknown(env, DynWinRTValue::new(WinRTValue::object(object)))?;
      created_wrappers.push(wrapped.raw());
      Ok(wrapped)
    }
    UnboxedNode::Leaf(data) => leaf_property_value_to_javascript(env, data, preserve_type),
    UnboxedNode::InspectableArray(nodes) => {
      let raw_env = env.raw();
      let mut array = ptr::null_mut();
      napi::check_status!(
        unsafe { sys::napi_create_array_with_length(raw_env, nodes.len(), &mut array) },
        "Failed to create JavaScript InspectableArray"
      )?;
      for (index, child) in nodes.into_iter().enumerate() {
        let item = materialize_unboxed_node(env, child, preserve_type, created_wrappers)?;
        napi::check_status!(
          unsafe { sys::napi_set_element(raw_env, array, index as u32, item.raw()) },
          "Failed to populate JavaScript InspectableArray"
        )?;
      }
      let arr_unknown = unsafe { Unknown::from_napi_value(raw_env, array) }?;
      if preserve_type {
        create_tagged_value(env, PropertyType::InspectableArray, arr_unknown)
      } else {
        Ok(arr_unknown)
      }
    }
  }
}

fn property_value_to_javascript<'env>(
  env: Env,
  value: Data,
  preserve_type: bool,
) -> napi::Result<Unknown<'env>> {
  let tree = match extract_unboxed_data(value, 0) {
    Ok(node) => node,
    Err(UnboxExtractError::Unsupported(pt)) => {
      return Err(throw_unsupported_property_type(env, pt));
    }
    Err(UnboxExtractError::Message(message)) => {
      return Err(napi::Error::from_reason(message));
    }
  };
  let mut created_wrappers = Vec::new();
  match materialize_unboxed_node(env, tree, preserve_type, &mut created_wrappers) {
    Ok(result) => Ok(result),
    Err(error) => {
      rollback_created_wrappers(env.raw(), &created_wrappers);
      Err(error)
    }
  }
}

fn leaf_property_value_to_javascript<'env>(
  env: Env,
  value: Data,
  preserve_type: bool,
) -> napi::Result<Unknown<'env>> {
  let pt = value.property_type();
  let tag_if_needed = |val: Unknown<'env>| -> napi::Result<Unknown<'env>> {
    if preserve_type {
      create_tagged_value(env, pt, val)
    } else {
      Ok(val)
    }
  };

  match value {
    Data::UInt8(v) => tag_if_needed(to_unknown(env, u32::from(v))?),
    Data::Int16(v) => tag_if_needed(to_unknown(env, i32::from(v))?),
    Data::UInt16(v) => tag_if_needed(to_unknown(env, u32::from(v))?),
    Data::Int32(v) => tag_if_needed(to_unknown(env, v)?),
    Data::UInt32(v) => tag_if_needed(to_unknown(env, v)?),
    Data::Int64(v) => tag_if_needed(to_unknown(env, BigInt::from(v))?),
    Data::UInt64(v) => tag_if_needed(to_unknown(env, BigInt::from(v))?),
    Data::Single(v) => tag_if_needed(to_unknown(env, v)?),
    Data::Double(v) => tag_if_needed(to_unknown(env, v)?),
    Data::Char16(v) => tag_if_needed(utf16_unknown(env, &[v])?),
    Data::Boolean(v) => to_unknown(env, v),
    Data::String(v) => crate::utf16::hstring_to_js(env, &v),
    Data::Guid(v) => tag_if_needed(to_unknown(env, property_value_guid(v))?),
    Data::DateTime(v) => tag_if_needed(create_datetime_object(env, v)?),
    Data::TimeSpan(v) => tag_if_needed(create_timespan_object(env, v)?),
    Data::Point(v) => tag_if_needed(create_point_object(env, v)?),
    Data::Size(v) => tag_if_needed(create_size_object(env, v)?),
    Data::Rect(v) => tag_if_needed(create_rect_object(env, v)?),
    Data::UInt8Array(v) => to_unknown(env, napi::bindgen_prelude::Buffer::from(v)),
    Data::Int16Array(v) => {
      if preserve_type {
        winrt_array::slice_to_typed_array(env, &v, sys::TypedarrayType::int16_array, "unboxObject")
      } else {
        to_unknown(env, v.into_iter().map(i32::from).collect::<Vec<_>>())
      }
    }
    Data::UInt16Array(v) => {
      if preserve_type {
        winrt_array::slice_to_typed_array(env, &v, sys::TypedarrayType::uint16_array, "unboxObject")
      } else {
        to_unknown(env, v.into_iter().map(u32::from).collect::<Vec<_>>())
      }
    }
    Data::Int32Array(v) => {
      if preserve_type {
        winrt_array::slice_to_typed_array(env, &v, sys::TypedarrayType::int32_array, "unboxObject")
      } else {
        to_unknown(env, v)
      }
    }
    Data::UInt32Array(v) => {
      if preserve_type {
        winrt_array::slice_to_typed_array(env, &v, sys::TypedarrayType::uint32_array, "unboxObject")
      } else {
        to_unknown(env, v)
      }
    }
    Data::Int64Array(v) => {
      if preserve_type {
        winrt_array::slice_to_typed_array(
          env,
          &v,
          sys::TypedarrayType::bigint64_array,
          "unboxObject",
        )
      } else {
        to_unknown(env, v.into_iter().map(BigInt::from).collect::<Vec<_>>())
      }
    }
    Data::UInt64Array(v) => {
      if preserve_type {
        winrt_array::slice_to_typed_array(
          env,
          &v,
          sys::TypedarrayType::biguint64_array,
          "unboxObject",
        )
      } else {
        to_unknown(env, v.into_iter().map(BigInt::from).collect::<Vec<_>>())
      }
    }
    Data::SingleArray(v) => {
      if preserve_type {
        winrt_array::slice_to_typed_array(
          env,
          &v,
          sys::TypedarrayType::float32_array,
          "unboxObject",
        )
      } else {
        to_unknown(env, v)
      }
    }
    Data::DoubleArray(v) => {
      if preserve_type {
        winrt_array::slice_to_typed_array(
          env,
          &v,
          sys::TypedarrayType::float64_array,
          "unboxObject",
        )
      } else {
        to_unknown(env, v)
      }
    }
    Data::Char16Array(v) => tag_if_needed(utf16_array_unknown(env, v)?),
    Data::BooleanArray(v) => tag_if_needed(to_unknown(env, v)?),
    Data::StringArray(v) => tag_if_needed(create_array_from_unknowns(
      env,
      v.iter().map(|item| crate::utf16::hstring_to_js(env, item)),
    )?),
    Data::GuidArray(v) => tag_if_needed(to_unknown(
      env,
      v.into_iter().map(property_value_guid).collect::<Vec<_>>(),
    )?),
    Data::DateTimeArray(v) => tag_if_needed(create_array_from_unknowns(
      env,
      v.into_iter().map(|item| create_datetime_object(env, item)),
    )?),
    Data::TimeSpanArray(v) => tag_if_needed(create_array_from_unknowns(
      env,
      v.into_iter().map(|item| create_timespan_object(env, item)),
    )?),
    Data::PointArray(v) => tag_if_needed(create_array_from_unknowns(
      env,
      v.into_iter().map(|item| create_point_object(env, item)),
    )?),
    Data::SizeArray(v) => tag_if_needed(create_array_from_unknowns(
      env,
      v.into_iter().map(|item| create_size_object(env, item)),
    )?),
    Data::RectArray(v) => tag_if_needed(create_array_from_unknowns(
      env,
      v.into_iter().map(|item| create_rect_object(env, item)),
    )?),
    Data::InspectableArray(_) => unreachable!("InspectableArray extracted into UnboxedNode"),
  }
}

/// Explicitly unbox a supported WinRT `IPropertyValue`.
///
/// JavaScript `null` and WinRT null are returned as `null`. A non-`IPropertyValue`
/// `DynWinRtValue` or projected `WinRtObject` is returned unchanged, preserving
/// JavaScript and COM identity.
/// With `{ preserveType: true }`, numeric arrays become exact TypedArrays and
/// ambiguous scalar/geometry/non-numeric-array values become frozen
/// `WinRtPropertyValue` tags so `toWinrtObject` restores the exact `PropertyType`.
#[napi(
  ts_args_type = "value: unknown, options?: { preserveType?: boolean }",
  ts_return_type = "unknown"
)]
pub fn unbox_object<'env>(
  env: Env,
  value: Unknown<'env>,
  options: Option<Unknown<'env>>,
) -> napi::Result<Unknown<'env>> {
  let _call = crate::initialization::NativeCallGuard::enter();
  let preserve_type = parse_unbox_options(options)?;
  if value.get_type()? == ValueType::Null {
    return Ok(value);
  }

  let raw_env = env.raw();
  let mut native_target = value.raw();
  if !try_is_instance::<DynWinRTValue>(&value) {
    let ty = value.get_type()?;
    if ty == ValueType::Object || ty == ValueType::Function {
      let mut has_obj = false;
      napi::check_status!(
        unsafe {
          sys::napi_has_named_property(raw_env, value.raw(), c"_obj".as_ptr(), &mut has_obj)
        },
        "unboxObject: failed to inspect wrapper _obj"
      )?;
      if has_obj {
        let mut inner = ptr::null_mut();
        napi::check_status!(
          unsafe {
            sys::napi_get_named_property(raw_env, value.raw(), c"_obj".as_ptr(), &mut inner)
          },
          "unboxObject: failed to read wrapper _obj"
        )?;
        let inner_unknown = unsafe { Unknown::from_napi_value(raw_env, inner) }?;
        if try_is_instance::<DynWinRTValue>(&inner_unknown) {
          native_target = inner;
        }
      }
    }
  }

  let unbox_result = unsafe {
    crate::native_class_ref::with_ref::<DynWinRTValue, _>(raw_env, native_target, |raw| {
      let winrt = raw.clone_checked_winrt_value()?;
      dynwinrt::unbox_property_value(&winrt)
        .map_err(|error| napi::Error::from_reason(error.message()))
    })
  }?;

  match unbox_result {
    PropertyValueUnboxResult::Null => null_unknown(env),
    PropertyValueUnboxResult::NotPropertyValue => Ok(value),
    PropertyValueUnboxResult::Unsupported(property_type) => {
      Err(throw_unsupported_property_type(env, property_type))
    }
    PropertyValueUnboxResult::Value(data) => property_value_to_javascript(env, data, preserve_type),
  }
}

// ======================================================================
// toWinrtObject: JavaScript value -> DynWinRtValue
// ======================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoxTarget {
  UInt8,
  Int16,
  UInt16,
  Int32,
  UInt32,
  Int64,
  UInt64,
  Single,
  Double,
  Char16,
  Boolean,
  String,
  Guid,
  DateTime,
  TimeSpan,
  Point,
  Size,
  Rect,
  UInt8Array,
  Int16Array,
  UInt16Array,
  Int32Array,
  UInt32Array,
  Int64Array,
  UInt64Array,
  SingleArray,
  DoubleArray,
  Char16Array,
  BooleanArray,
  StringArray,
  InspectableArray,
  DateTimeArray,
  TimeSpanArray,
  GuidArray,
  PointArray,
  SizeArray,
  RectArray,
}

impl BoxTarget {
  fn from_property_type(pt: PropertyType) -> Result<Self, String> {
    match pt {
      PropertyType::UInt8 => Ok(Self::UInt8),
      PropertyType::Int16 => Ok(Self::Int16),
      PropertyType::UInt16 => Ok(Self::UInt16),
      PropertyType::Int32 => Ok(Self::Int32),
      PropertyType::UInt32 => Ok(Self::UInt32),
      PropertyType::Int64 => Ok(Self::Int64),
      PropertyType::UInt64 => Ok(Self::UInt64),
      PropertyType::Single => Ok(Self::Single),
      PropertyType::Double => Ok(Self::Double),
      PropertyType::Char16 => Ok(Self::Char16),
      PropertyType::Boolean => Ok(Self::Boolean),
      PropertyType::String => Ok(Self::String),
      PropertyType::Guid => Ok(Self::Guid),
      PropertyType::DateTime => Ok(Self::DateTime),
      PropertyType::TimeSpan => Ok(Self::TimeSpan),
      PropertyType::Point => Ok(Self::Point),
      PropertyType::Size => Ok(Self::Size),
      PropertyType::Rect => Ok(Self::Rect),
      PropertyType::UInt8Array => Ok(Self::UInt8Array),
      PropertyType::Int16Array => Ok(Self::Int16Array),
      PropertyType::UInt16Array => Ok(Self::UInt16Array),
      PropertyType::Int32Array => Ok(Self::Int32Array),
      PropertyType::UInt32Array => Ok(Self::UInt32Array),
      PropertyType::Int64Array => Ok(Self::Int64Array),
      PropertyType::UInt64Array => Ok(Self::UInt64Array),
      PropertyType::SingleArray => Ok(Self::SingleArray),
      PropertyType::DoubleArray => Ok(Self::DoubleArray),
      PropertyType::Char16Array => Ok(Self::Char16Array),
      PropertyType::BooleanArray => Ok(Self::BooleanArray),
      PropertyType::StringArray => Ok(Self::StringArray),
      PropertyType::InspectableArray => Ok(Self::InspectableArray),
      PropertyType::DateTimeArray => Ok(Self::DateTimeArray),
      PropertyType::TimeSpanArray => Ok(Self::TimeSpanArray),
      PropertyType::GuidArray => Ok(Self::GuidArray),
      PropertyType::PointArray => Ok(Self::PointArray),
      PropertyType::SizeArray => Ok(Self::SizeArray),
      PropertyType::RectArray => Ok(Self::RectArray),
      PropertyType::Empty => Err(
        "PropertyType.Empty is WinRT null; pass null without propertyType".into(),
      ),
      PropertyType::Inspectable => Err(
        "PropertyType.Inspectable is not a boxed value; pass the WinRT object without propertyType"
          .into(),
      ),
      PropertyType::OtherType => Err(
        "PropertyType.OtherType has no language-neutral payload and cannot be created by toWinrtObject()"
          .into(),
      ),
      PropertyType::OtherTypeArray => Err(
        "PropertyType.OtherTypeArray has no language-neutral payload and cannot be created by toWinrtObject()"
          .into(),
      ),
      other => Err(format!(
        "{} is not a Windows.Foundation.PropertyType value",
        other.0
      )),
    }
  }
}

fn parse_property_type_arg(value: &Unknown<'_>) -> napi::Result<BoxTarget> {
  if value.get_type()? != ValueType::Number {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      "toWinrtObject: propertyType must be a PropertyType integer",
    ));
  }
  let number = unsafe { f64::from_napi_value(value.value().env, value.raw()) }?;
  let code = js_i32(number, "toWinrtObject(propertyType)")?;
  BoxTarget::from_property_type(PropertyType(code)).map_err(|reason| {
    napi::Error::new(napi::Status::InvalidArg, format!("toWinrtObject: {reason}"))
  })
}

fn is_winrt_object_value(value: &WinRTValue) -> bool {
  matches!(
    value,
    WinRTValue::Object(_) | WinRTValue::Null | WinRTValue::Async(_)
  )
}

fn try_is_instance<T: napi::bindgen_prelude::TypeTag>(value: &Unknown<'_>) -> bool {
  if !matches!(value.get_type(), Ok(ValueType::Object)) {
    return false;
  }
  crate::winrt_implementation::require_instance::<T>(value, "").is_ok()
}

/// Extract an existing `DynWinRTValue` from either a direct `DynWinRTValue` or
/// a projected wrapper's `_obj`. Distinguishes "not a native value" (`Ok(None)`)
/// from "invalid / non-object / Classic COM native value" (`Err(...)`).
///
/// Always returns the exact original JS `DynWinRTValue` carrier so async
/// single-shot state, `memory_buffer_parent` links, COM bookkeeping, and JS
/// identity are preserved intact.
fn extract_native_object<'env>(
  env: Env,
  value: &Unknown<'env>,
) -> napi::Result<Option<Unknown<'env>>> {
  let raw_env = env.raw();
  let check_native = |candidate: Unknown<'env>| -> napi::Result<Unknown<'env>> {
    unsafe {
      crate::native_class_ref::with_ref::<DynWinRTValue, _>(raw_env, candidate.raw(), |native| {
        let winrt = native.checked_winrt_value()?;
        if !is_winrt_object_value(&winrt) {
          return Err(napi::Error::new(
            napi::Status::InvalidArg,
            format!(
              "toWinrtObject: received a DynWinRtValue holding a non-object {:?} value; \
               pass the JavaScript value with an explicit propertyType instead",
              winrt.get_type_kind()
            ),
          ));
        }
        Ok(candidate)
      })
    }
  };

  if try_is_instance::<DynWinRTValue>(value) {
    let clone = unsafe { Unknown::from_napi_value(raw_env, value.raw()) }?;
    return check_native(clone).map(Some);
  }

  let ty = value.get_type()?;
  if ty == ValueType::Object || ty == ValueType::Function {
    let mut has_obj = false;
    napi::check_status!(
      unsafe { sys::napi_has_named_property(raw_env, value.raw(), c"_obj".as_ptr(), &mut has_obj) },
      "toWinrtObject: failed to inspect wrapper _obj"
    )?;
    if has_obj {
      let mut inner = ptr::null_mut();
      napi::check_status!(
        unsafe { sys::napi_get_named_property(raw_env, value.raw(), c"_obj".as_ptr(), &mut inner) },
        "toWinrtObject: failed to read wrapper _obj"
      )?;
      let inner = unsafe { Unknown::from_napi_value(raw_env, inner) }?;
      if try_is_instance::<DynWinRTValue>(&inner) {
        return check_native(inner).map(Some);
      }
    }
  }

  Ok(None)
}

fn try_extract_tagged<'env>(
  env: Env,
  value: &Unknown<'env>,
) -> napi::Result<Option<(BoxTarget, Unknown<'env>)>> {
  if value.get_type()? != ValueType::Object {
    return Ok(None);
  }
  let raw_env = env.raw();
  let brand = symbol_for(raw_env, "dynwinrt.propertyValue")?;
  let mut has_brand = false;
  napi::check_status!(
    unsafe { sys::napi_has_property(raw_env, value.raw(), brand, &mut has_brand) },
    "toWinrtObject: failed to inspect property value brand"
  )?;
  if !has_brand {
    return Ok(None);
  }
  let mut flag = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_get_property(raw_env, value.raw(), brand, &mut flag) },
    "toWinrtObject: failed to read property value brand"
  )?;
  let flag = unsafe { Unknown::from_napi_value(raw_env, flag) }?;
  if flag.get_type()? != ValueType::Boolean
    || !unsafe { bool::from_napi_value(raw_env, flag.raw()) }?
  {
    return Ok(None);
  }

  let mut pt_raw = ptr::null_mut();
  napi::check_status!(
    unsafe {
      sys::napi_get_named_property(raw_env, value.raw(), c"propertyType".as_ptr(), &mut pt_raw)
    },
    "toWinrtObject: failed to read tagged propertyType"
  )?;
  let pt = unsafe { Unknown::from_napi_value(raw_env, pt_raw) }?;
  let target = parse_property_type_arg(&pt)?;

  let mut inner_raw = ptr::null_mut();
  napi::check_status!(
    unsafe {
      sys::napi_get_named_property(raw_env, value.raw(), c"value".as_ptr(), &mut inner_raw)
    },
    "toWinrtObject: failed to read tagged value"
  )?;
  let inner = unsafe { Unknown::from_napi_value(raw_env, inner_raw) }?;
  Ok(Some((target, inner)))
}

fn is_js_date(env: sys::napi_env, value: sys::napi_value) -> napi::Result<bool> {
  let mut is_date = false;
  napi::check_status!(
    unsafe { sys::napi_is_date(env, value, &mut is_date) },
    "Failed to inspect JavaScript Date"
  )?;
  Ok(is_date)
}

fn read_js_date_ticks(
  env: sys::napi_env,
  value: sys::napi_value,
  context: &str,
) -> napi::Result<DateTime> {
  let mut ms = 0.0_f64;
  napi::check_status!(
    unsafe { sys::napi_get_date_value(env, value, &mut ms) },
    "{context}: failed to read Date value"
  )?;
  if !ms.is_finite() {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!("{context}: Date must be valid (not NaN/Infinity)"),
    ));
  }
  let ms_int = ms as i128;
  let ticks = ms_int
    .checked_mul(TICKS_PER_MILLISECOND)
    .and_then(|t| t.checked_add(WINRT_EPOCH_OFFSET_TICKS))
    .and_then(|t| i64::try_from(t).ok())
    .ok_or_else(|| {
      napi::Error::from_reason(format!(
        "{context}: Date is outside the signed 64-bit WinRT DateTime range"
      ))
    })?;
  Ok(DateTime {
    UniversalTime: ticks,
  })
}

fn read_number(value: &Unknown<'_>, context: &str) -> napi::Result<f64> {
  if value.get_type()? != ValueType::Number {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!("{context}: expected a number"),
    ));
  }
  unsafe { f64::from_napi_value(value.value().env, value.raw()) }
}

fn read_i64_or_safe_number(value: &Unknown<'_>, context: &str) -> napi::Result<i64> {
  match value.get_type()? {
    ValueType::BigInt => {
      let bi = unsafe { BigInt::from_napi_value(value.value().env, value.raw()) }?;
      js_i64(Either::A(bi), context)
    }
    ValueType::Number => {
      let n = unsafe { f64::from_napi_value(value.value().env, value.raw()) }?;
      js_i64(Either::B(n), context)
    }
    _ => Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!("{context}: expected a bigint or safe integer number"),
    )),
  }
}

fn read_u64_or_safe_number(value: &Unknown<'_>, context: &str) -> napi::Result<u64> {
  match value.get_type()? {
    ValueType::BigInt => {
      let bi = unsafe { BigInt::from_napi_value(value.value().env, value.raw()) }?;
      js_u64(Either::A(bi), context)
    }
    ValueType::Number => {
      let n = unsafe { f64::from_napi_value(value.value().env, value.raw()) }?;
      js_u64(Either::B(n), context)
    }
    _ => Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!("{context}: expected a bigint or non-negative safe integer number"),
    )),
  }
}

fn read_char16(value: &Unknown<'_>, context: &str) -> napi::Result<u16> {
  if value.get_type()? != ValueType::String {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!("{context}: Char16 requires a single UTF-16 code unit string"),
    ));
  }
  let raw_env = value.value().env;
  let mut length = 0usize;
  napi::check_status!(
    unsafe {
      sys::napi_get_value_string_utf16(raw_env, value.raw(), ptr::null_mut(), 0, &mut length)
    },
    "{context}: failed to measure UTF-16 string"
  )?;
  if length != 1 {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!("{context}: Char16 requires exactly 1 UTF-16 code unit, received {length}"),
    ));
  }
  let mut buf = [0u16; 2];
  let mut written = 0usize;
  napi::check_status!(
    unsafe {
      sys::napi_get_value_string_utf16(
        raw_env,
        value.raw(),
        buf.as_mut_ptr(),
        buf.len(),
        &mut written,
      )
    },
    "{context}: failed to read UTF-16 string"
  )?;
  Ok(buf[0])
}

fn read_guid(value: &Unknown<'_>, context: &str) -> napi::Result<GUID> {
  if try_is_instance::<WinGUID>(value) {
    return unsafe {
      crate::native_class_ref::with_ref::<WinGUID, _>(value.value().env, value.raw(), |g| Ok(g.0))
    };
  }
  if value.get_type()? == ValueType::String {
    let text = unsafe { String::from_napi_value(value.value().env, value.raw()) }?;
    return GUID::try_from(text.as_str()).map_err(|_| {
      napi::Error::new(
        napi::Status::InvalidArg,
        format!("{context}: invalid GUID string '{text}'"),
      )
    });
  }
  Err(napi::Error::new(
    napi::Status::InvalidArg,
    format!("{context}: expected a WinGuid or GUID string"),
  ))
}

fn read_named_prop<'env>(
  env: sys::napi_env,
  obj: &Unknown<'env>,
  name: &std::ffi::CStr,
  label: &str,
) -> napi::Result<Unknown<'env>> {
  if obj.get_type()? != ValueType::Object {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!("{label}: expected an object"),
    ));
  }
  let mut has = false;
  napi::check_status!(
    unsafe { sys::napi_has_named_property(env, obj.raw(), name.as_ptr(), &mut has) },
    "{label}: failed to inspect field"
  )?;
  if !has {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!(
        "{label}: missing required field '{}'",
        name.to_string_lossy()
      ),
    ));
  }
  let mut val = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_get_named_property(env, obj.raw(), name.as_ptr(), &mut val) },
    "{label}: failed to read field"
  )?;
  unsafe { Unknown::from_napi_value(env, val) }
}

fn read_datetime(value: &Unknown<'_>, context: &str) -> napi::Result<DateTime> {
  let raw_env = value.value().env;
  if value.get_type()? == ValueType::BigInt {
    return Ok(DateTime {
      UniversalTime: read_i64_or_safe_number(value, context)?,
    });
  }
  if value.get_type()? == ValueType::Object {
    if is_js_date(raw_env, value.raw())? {
      return read_js_date_ticks(raw_env, value.raw(), context);
    }
    let field = read_named_prop(raw_env, value, c"universalTime", context)?;
    let ticks = read_i64_or_safe_number(&field, &format!("{context}.universalTime"))?;
    return Ok(DateTime {
      UniversalTime: ticks,
    });
  }
  Err(napi::Error::new(
    napi::Status::InvalidArg,
    format!("{context}: expected a Date, {{ universalTime: bigint }}, or bigint ticks"),
  ))
}

fn read_timespan(value: &Unknown<'_>, context: &str) -> napi::Result<TimeSpan> {
  let raw_env = value.value().env;
  if value.get_type()? == ValueType::BigInt {
    return Ok(TimeSpan {
      Duration: read_i64_or_safe_number(value, context)?,
    });
  }
  if value.get_type()? == ValueType::Object {
    let field = read_named_prop(raw_env, value, c"duration", context)?;
    let duration = read_i64_or_safe_number(&field, &format!("{context}.duration"))?;
    return Ok(TimeSpan { Duration: duration });
  }
  Err(napi::Error::new(
    napi::Status::InvalidArg,
    format!("{context}: expected {{ duration: bigint }} or bigint ticks"),
  ))
}

fn read_point(value: &Unknown<'_>, context: &str) -> napi::Result<Point> {
  let raw_env = value.value().env;
  let x = js_f32(
    read_number(
      &read_named_prop(raw_env, value, c"x", context)?,
      &format!("{context}.x"),
    )?,
    &format!("{context}.x"),
  )?;
  let y = js_f32(
    read_number(
      &read_named_prop(raw_env, value, c"y", context)?,
      &format!("{context}.y"),
    )?,
    &format!("{context}.y"),
  )?;
  Ok(Point { X: x, Y: y })
}

fn read_size(value: &Unknown<'_>, context: &str) -> napi::Result<Size> {
  let raw_env = value.value().env;
  let width = js_f32(
    read_number(
      &read_named_prop(raw_env, value, c"width", context)?,
      &format!("{context}.width"),
    )?,
    &format!("{context}.width"),
  )?;
  let height = js_f32(
    read_number(
      &read_named_prop(raw_env, value, c"height", context)?,
      &format!("{context}.height"),
    )?,
    &format!("{context}.height"),
  )?;
  Ok(Size {
    Width: width,
    Height: height,
  })
}

fn read_rect(value: &Unknown<'_>, context: &str) -> napi::Result<Rect> {
  let raw_env = value.value().env;
  let x = js_f32(
    read_number(
      &read_named_prop(raw_env, value, c"x", context)?,
      &format!("{context}.x"),
    )?,
    &format!("{context}.x"),
  )?;
  let y = js_f32(
    read_number(
      &read_named_prop(raw_env, value, c"y", context)?,
      &format!("{context}.y"),
    )?,
    &format!("{context}.y"),
  )?;
  let width = js_f32(
    read_number(
      &read_named_prop(raw_env, value, c"width", context)?,
      &format!("{context}.width"),
    )?,
    &format!("{context}.width"),
  )?;
  let height = js_f32(
    read_number(
      &read_named_prop(raw_env, value, c"height", context)?,
      &format!("{context}.height"),
    )?,
    &format!("{context}.height"),
  )?;
  Ok(Rect {
    X: x,
    Y: y,
    Width: width,
    Height: height,
  })
}

fn read_js_array<'env>(value: &Unknown<'env>, context: &str) -> napi::Result<Vec<Unknown<'env>>> {
  if !value.is_array()? {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!("{context}: expected an Array"),
    ));
  }
  let raw_env = value.value().env;
  let array = unsafe { Array::from_napi_value(raw_env, value.raw()) }?;
  let mut items = Vec::with_capacity(array.len() as usize);
  for i in 0..array.len() {
    let item = array.get::<Unknown>(i)?.ok_or_else(|| {
      napi::Error::from_reason(format!("{context}: missing element at index {i}"))
    })?;
    items.push(item);
  }
  Ok(items)
}

fn read_numeric_array_or_typed<T: Copy>(
  value: &Unknown<'_>,
  typed_kind: i32,
  typed_name: &str,
  context: &str,
  convert_item: impl Fn(&Unknown<'_>, &str) -> napi::Result<T>,
) -> napi::Result<Vec<T>> {
  let raw_env = value.value().env;
  if js_storage::is_typed_array(raw_env, value.raw(), None)? {
    let clone = unsafe { Unknown::from_napi_value(raw_env, value.raw()) }?;
    return winrt_array::read_typed_array_bytes(clone, typed_kind, typed_name, context, |slice| {
      Ok(slice.to_vec())
    });
  }
  if !value.is_array()? {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!("{context}: expected a {typed_name} or Array"),
    ));
  }
  let items = read_js_array(value, context)?;
  items
    .iter()
    .enumerate()
    .map(|(i, item)| convert_item(item, &format!("{context}[{i}]")))
    .collect()
}

fn box_typed_array(value: &Unknown<'_>) -> napi::Result<Data> {
  let raw_env = value.value().env;
  let info = js_storage::TypedArrayView::inspect(
    raw_env,
    value.raw(),
    Some("toWinrtObject: failed to inspect TypedArray"),
  )?;
  let clone = unsafe { Unknown::from_napi_value(raw_env, value.raw()) }?;
  match info.kind {
    k if k == sys::TypedarrayType::uint8_array => {
      winrt_array::read_typed_array_bytes::<u8, _>(clone, k, "Uint8Array", "toWinrtObject", |s| {
        Ok(Data::UInt8Array(s.to_vec()))
      })
    }
    k if k == sys::TypedarrayType::int16_array => {
      winrt_array::read_typed_array_bytes::<i16, _>(clone, k, "Int16Array", "toWinrtObject", |s| {
        Ok(Data::Int16Array(s.to_vec()))
      })
    }
    k if k == sys::TypedarrayType::uint16_array => {
      winrt_array::read_typed_array_bytes::<u16, _>(clone, k, "Uint16Array", "toWinrtObject", |s| {
        Ok(Data::UInt16Array(s.to_vec()))
      })
    }
    k if k == sys::TypedarrayType::int32_array => {
      winrt_array::read_typed_array_bytes::<i32, _>(clone, k, "Int32Array", "toWinrtObject", |s| {
        Ok(Data::Int32Array(s.to_vec()))
      })
    }
    k if k == sys::TypedarrayType::uint32_array => {
      winrt_array::read_typed_array_bytes::<u32, _>(clone, k, "Uint32Array", "toWinrtObject", |s| {
        Ok(Data::UInt32Array(s.to_vec()))
      })
    }
    k if k == sys::TypedarrayType::bigint64_array => winrt_array::read_typed_array_bytes::<i64, _>(
      clone,
      k,
      "BigInt64Array",
      "toWinrtObject",
      |s| Ok(Data::Int64Array(s.to_vec())),
    ),
    k if k == sys::TypedarrayType::biguint64_array => {
      winrt_array::read_typed_array_bytes::<u64, _>(
        clone,
        k,
        "BigUint64Array",
        "toWinrtObject",
        |s| Ok(Data::UInt64Array(s.to_vec())),
      )
    }
    k if k == sys::TypedarrayType::float32_array => winrt_array::read_typed_array_bytes::<f32, _>(
      clone,
      k,
      "Float32Array",
      "toWinrtObject",
      |s| Ok(Data::SingleArray(s.to_vec())),
    ),
    k if k == sys::TypedarrayType::float64_array => winrt_array::read_typed_array_bytes::<f64, _>(
      clone,
      k,
      "Float64Array",
      "toWinrtObject",
      |s| Ok(Data::DoubleArray(s.to_vec())),
    ),
    k if k == sys::TypedarrayType::int8_array => Err(napi::Error::new(
      napi::Status::InvalidArg,
      "toWinrtObject: Windows.Foundation.PropertyType does not support Int8Array",
    )),
    _ => Err(napi::Error::new(
      napi::Status::InvalidArg,
      "toWinrtObject: unsupported TypedArray kind; pass Uint8Array/Int16Array/Uint16Array/\
       Int32Array/Uint32Array/BigInt64Array/BigUint64Array/Float32Array/Float64Array or pass \
       propertyType explicitly",
    )),
  }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UnambiguousArrayKind {
  Boolean,
  String,
  Guid,
  DateTime,
}

fn infer_plain_array(value: &Unknown<'_>) -> napi::Result<Data> {
  let items = read_js_array(value, "toWinrtObject")?;
  if items.is_empty() {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      "toWinrtObject: cannot infer the WinRT array type of an empty array; pass propertyType \
       (for example PropertyType.StringArray) or typedPropertyValue(PropertyType.StringArray, [])",
    ));
  }
  let raw_env = value.value().env;
  let mut kind: Option<UnambiguousArrayKind> = None;
  for (index, item) in items.iter().enumerate() {
    let item_kind = match item.get_type()? {
      ValueType::Boolean => Some(UnambiguousArrayKind::Boolean),
      ValueType::String => Some(UnambiguousArrayKind::String),
      ValueType::Object if try_is_instance::<WinGUID>(item) => Some(UnambiguousArrayKind::Guid),
      ValueType::Object if is_js_date(raw_env, item.raw())? => Some(UnambiguousArrayKind::DateTime),
      _ => None,
    };
    let Some(item_kind) = item_kind else {
      return Err(napi::Error::new(
        napi::Status::InvalidArg,
        format!(
          "toWinrtObject: cannot infer a WinRT array type for an array containing an ambiguous \
           element at index {index}; pass propertyType (for example PropertyType.Int32Array, \
           PropertyType.DoubleArray, or PropertyType.InspectableArray) or use a TypedArray"
        ),
      ));
    };
    match kind {
      None => kind = Some(item_kind),
      Some(existing) if existing == item_kind => {}
      Some(_) => {
        return Err(napi::Error::new(
          napi::Status::InvalidArg,
          format!(
            "toWinrtObject: cannot infer a WinRT array type for a mixed array (element {index}); \
             pass propertyType (for example PropertyType.InspectableArray) or typedPropertyValue(...)"
          ),
        ));
      }
    }
  }

  match kind.expect("non-empty array has inferred kind") {
    UnambiguousArrayKind::Boolean => items
      .iter()
      .map(|item| unsafe { bool::from_napi_value(raw_env, item.raw()) })
      .collect::<napi::Result<Vec<_>>>()
      .map(Data::BooleanArray),
    UnambiguousArrayKind::String => items
      .iter()
      .map(|item| unsafe { crate::utf16::raw_js_to_hstring(raw_env, item.raw()) })
      .collect::<napi::Result<Vec<_>>>()
      .map(Data::StringArray),
    UnambiguousArrayKind::Guid => items
      .iter()
      .enumerate()
      .map(|(i, item)| read_guid(item, &format!("toWinrtObject[{i}]")))
      .collect::<napi::Result<Vec<_>>>()
      .map(Data::GuidArray),
    UnambiguousArrayKind::DateTime => items
      .iter()
      .enumerate()
      .map(|(i, item)| read_js_date_ticks(raw_env, item.raw(), &format!("toWinrtObject[{i}]")))
      .collect::<napi::Result<Vec<_>>>()
      .map(Data::DateTimeArray),
  }
}

fn box_as_data(
  env: Env,
  value: &Unknown<'_>,
  target: BoxTarget,
  depth: usize,
) -> napi::Result<Data> {
  let raw_env = env.raw();
  match value.get_type()? {
    ValueType::Null | ValueType::Undefined => {
      return Err(napi::Error::new(
        napi::Status::InvalidArg,
        "toWinrtObject: propertyType converts a JavaScript value; pass null without propertyType for WinRT null",
      ));
    }
    _ => {}
  }
  if extract_native_object(env, value)?.is_some() {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      "toWinrtObject: value is already a WinRT object; pass it without propertyType",
    ));
  }

  match target {
    BoxTarget::UInt8 => Ok(Data::UInt8(js_u8(
      read_number(value, "PropertyType.UInt8")?,
      "PropertyType.UInt8",
    )?)),
    BoxTarget::Int16 => Ok(Data::Int16(js_i16(
      read_number(value, "PropertyType.Int16")?,
      "PropertyType.Int16",
    )?)),
    BoxTarget::UInt16 => Ok(Data::UInt16(js_u16(
      read_number(value, "PropertyType.UInt16")?,
      "PropertyType.UInt16",
    )?)),
    BoxTarget::Int32 => Ok(Data::Int32(js_i32(
      read_number(value, "PropertyType.Int32")?,
      "PropertyType.Int32",
    )?)),
    BoxTarget::UInt32 => Ok(Data::UInt32(js_u32(
      read_number(value, "PropertyType.UInt32")?,
      "PropertyType.UInt32",
    )?)),
    BoxTarget::Int64 => Ok(Data::Int64(read_i64_or_safe_number(
      value,
      "PropertyType.Int64",
    )?)),
    BoxTarget::UInt64 => Ok(Data::UInt64(read_u64_or_safe_number(
      value,
      "PropertyType.UInt64",
    )?)),
    BoxTarget::Single => Ok(Data::Single(js_f32(
      read_number(value, "PropertyType.Single")?,
      "PropertyType.Single",
    )?)),
    BoxTarget::Double => Ok(Data::Double(read_number(value, "PropertyType.Double")?)),
    BoxTarget::Char16 => Ok(Data::Char16(read_char16(value, "PropertyType.Char16")?)),
    BoxTarget::Boolean => {
      if value.get_type()? != ValueType::Boolean {
        return Err(napi::Error::new(
          napi::Status::InvalidArg,
          "PropertyType.Boolean: expected a boolean",
        ));
      }
      Ok(Data::Boolean(unsafe {
        bool::from_napi_value(raw_env, value.raw())
      }?))
    }
    BoxTarget::String => {
      if value.get_type()? != ValueType::String {
        return Err(napi::Error::new(
          napi::Status::InvalidArg,
          "PropertyType.String: expected a string",
        ));
      }
      Ok(Data::String(unsafe {
        crate::utf16::raw_js_to_hstring(raw_env, value.raw())
      }?))
    }
    BoxTarget::Guid => Ok(Data::Guid(read_guid(value, "PropertyType.Guid")?)),
    BoxTarget::DateTime => Ok(Data::DateTime(read_datetime(
      value,
      "PropertyType.DateTime",
    )?)),
    BoxTarget::TimeSpan => Ok(Data::TimeSpan(read_timespan(
      value,
      "PropertyType.TimeSpan",
    )?)),
    BoxTarget::Point => Ok(Data::Point(read_point(value, "PropertyType.Point")?)),
    BoxTarget::Size => Ok(Data::Size(read_size(value, "PropertyType.Size")?)),
    BoxTarget::Rect => Ok(Data::Rect(read_rect(value, "PropertyType.Rect")?)),
    BoxTarget::UInt8Array => read_numeric_array_or_typed(
      value,
      sys::TypedarrayType::uint8_array,
      "Uint8Array",
      "PropertyType.UInt8Array",
      |item, ctx| js_u8(read_number(item, ctx)?, ctx),
    )
    .map(Data::UInt8Array),
    BoxTarget::Int16Array => read_numeric_array_or_typed(
      value,
      sys::TypedarrayType::int16_array,
      "Int16Array",
      "PropertyType.Int16Array",
      |item, ctx| js_i16(read_number(item, ctx)?, ctx),
    )
    .map(Data::Int16Array),
    BoxTarget::UInt16Array => read_numeric_array_or_typed(
      value,
      sys::TypedarrayType::uint16_array,
      "Uint16Array",
      "PropertyType.UInt16Array",
      |item, ctx| js_u16(read_number(item, ctx)?, ctx),
    )
    .map(Data::UInt16Array),
    BoxTarget::Int32Array => read_numeric_array_or_typed(
      value,
      sys::TypedarrayType::int32_array,
      "Int32Array",
      "PropertyType.Int32Array",
      |item, ctx| js_i32(read_number(item, ctx)?, ctx),
    )
    .map(Data::Int32Array),
    BoxTarget::UInt32Array => read_numeric_array_or_typed(
      value,
      sys::TypedarrayType::uint32_array,
      "Uint32Array",
      "PropertyType.UInt32Array",
      |item, ctx| js_u32(read_number(item, ctx)?, ctx),
    )
    .map(Data::UInt32Array),
    BoxTarget::Int64Array => read_numeric_array_or_typed(
      value,
      sys::TypedarrayType::bigint64_array,
      "BigInt64Array",
      "PropertyType.Int64Array",
      read_i64_or_safe_number,
    )
    .map(Data::Int64Array),
    BoxTarget::UInt64Array => read_numeric_array_or_typed(
      value,
      sys::TypedarrayType::biguint64_array,
      "BigUint64Array",
      "PropertyType.UInt64Array",
      read_u64_or_safe_number,
    )
    .map(Data::UInt64Array),
    BoxTarget::SingleArray => read_numeric_array_or_typed(
      value,
      sys::TypedarrayType::float32_array,
      "Float32Array",
      "PropertyType.SingleArray",
      |item, ctx| js_f32(read_number(item, ctx)?, ctx),
    )
    .map(Data::SingleArray),
    BoxTarget::DoubleArray => read_numeric_array_or_typed(
      value,
      sys::TypedarrayType::float64_array,
      "Float64Array",
      "PropertyType.DoubleArray",
      read_number,
    )
    .map(Data::DoubleArray),
    BoxTarget::Char16Array => read_js_array(value, "PropertyType.Char16Array")?
      .iter()
      .enumerate()
      .map(|(i, item)| read_char16(item, &format!("PropertyType.Char16Array[{i}]")))
      .collect::<napi::Result<Vec<_>>>()
      .map(Data::Char16Array),
    BoxTarget::BooleanArray => read_js_array(value, "PropertyType.BooleanArray")?
      .iter()
      .enumerate()
      .map(|(i, item)| {
        if item.get_type()? != ValueType::Boolean {
          return Err(napi::Error::new(
            napi::Status::InvalidArg,
            format!("PropertyType.BooleanArray[{i}]: expected a boolean"),
          ));
        }
        unsafe { bool::from_napi_value(raw_env, item.raw()) }
      })
      .collect::<napi::Result<Vec<_>>>()
      .map(Data::BooleanArray),
    BoxTarget::StringArray => read_js_array(value, "PropertyType.StringArray")?
      .iter()
      .enumerate()
      .map(|(i, item)| {
        if item.get_type()? != ValueType::String {
          return Err(napi::Error::new(
            napi::Status::InvalidArg,
            format!("PropertyType.StringArray[{i}]: expected a string"),
          ));
        }
        unsafe { crate::utf16::raw_js_to_hstring(raw_env, item.raw()) }
      })
      .collect::<napi::Result<Vec<_>>>()
      .map(Data::StringArray),
    BoxTarget::GuidArray => read_js_array(value, "PropertyType.GuidArray")?
      .iter()
      .enumerate()
      .map(|(i, item)| read_guid(item, &format!("PropertyType.GuidArray[{i}]")))
      .collect::<napi::Result<Vec<_>>>()
      .map(Data::GuidArray),
    BoxTarget::DateTimeArray => read_js_array(value, "PropertyType.DateTimeArray")?
      .iter()
      .enumerate()
      .map(|(i, item)| read_datetime(item, &format!("PropertyType.DateTimeArray[{i}]")))
      .collect::<napi::Result<Vec<_>>>()
      .map(Data::DateTimeArray),
    BoxTarget::TimeSpanArray => read_js_array(value, "PropertyType.TimeSpanArray")?
      .iter()
      .enumerate()
      .map(|(i, item)| read_timespan(item, &format!("PropertyType.TimeSpanArray[{i}]")))
      .collect::<napi::Result<Vec<_>>>()
      .map(Data::TimeSpanArray),
    BoxTarget::PointArray => read_js_array(value, "PropertyType.PointArray")?
      .iter()
      .enumerate()
      .map(|(i, item)| read_point(item, &format!("PropertyType.PointArray[{i}]")))
      .collect::<napi::Result<Vec<_>>>()
      .map(Data::PointArray),
    BoxTarget::SizeArray => read_js_array(value, "PropertyType.SizeArray")?
      .iter()
      .enumerate()
      .map(|(i, item)| read_size(item, &format!("PropertyType.SizeArray[{i}]")))
      .collect::<napi::Result<Vec<_>>>()
      .map(Data::SizeArray),
    BoxTarget::RectArray => read_js_array(value, "PropertyType.RectArray")?
      .iter()
      .enumerate()
      .map(|(i, item)| read_rect(item, &format!("PropertyType.RectArray[{i}]")))
      .collect::<napi::Result<Vec<_>>>()
      .map(Data::RectArray),
    BoxTarget::InspectableArray => {
      if depth >= MAX_NESTING {
        return Err(napi::Error::from_reason(format!(
          "WinRT InspectableArray values nest more than {MAX_NESTING} levels"
        )));
      }
      let items = read_js_array(value, "PropertyType.InspectableArray")?;
      let mut objects = Vec::with_capacity(items.len());
      for item in items {
        objects.push(box_element_to_iunknown(env, &item, depth + 1)?);
      }
      Ok(Data::InspectableArray(objects))
    }
  }
}

fn box_element_to_iunknown(
  env: Env,
  value: &Unknown<'_>,
  depth: usize,
) -> napi::Result<Option<IUnknown>> {
  if value.get_type()? == ValueType::Null {
    return Ok(None);
  }
  if let Some(native) = extract_native_object(env, value)? {
    return unsafe {
      crate::native_class_ref::with_ref::<DynWinRTValue, _>(env.raw(), native.raw(), |v| {
        v.checked_as_object()
      })
    };
  }
  let data = default_box_data(env, value, depth)?;
  let boxed = dynwinrt::box_property_value(&data)
    .map_err(|error| napi::Error::from_reason(error.message()))?;
  Ok(boxed.as_object())
}

fn default_box_data(env: Env, value: &Unknown<'_>, depth: usize) -> napi::Result<Data> {
  let raw_env = env.raw();
  match value.get_type()? {
    ValueType::Boolean => Ok(Data::Boolean(unsafe {
      bool::from_napi_value(raw_env, value.raw())
    }?)),
    ValueType::String => Ok(Data::String(unsafe {
      crate::utf16::raw_js_to_hstring(raw_env, value.raw())
    }?)),
    ValueType::Number => Err(napi::Error::new(
      napi::Status::InvalidArg,
      "toWinrtObject: cannot infer WinRT numeric PropertyType from JavaScript number; \
       pass an explicit propertyType (for example PropertyType.Int32 or PropertyType.Double) \
       or typedPropertyValue(PropertyType.Int32, value)",
    )),
    ValueType::BigInt => Err(napi::Error::new(
      napi::Status::InvalidArg,
      "toWinrtObject: cannot infer WinRT 64-bit integer PropertyType from JavaScript bigint; \
       pass PropertyType.Int64 or PropertyType.UInt64 or typedPropertyValue(...)",
    )),
    ValueType::Undefined => Err(napi::Error::new(
      napi::Status::InvalidArg,
      "toWinrtObject: cannot convert undefined to a WinRT Object; pass null for WinRT null",
    )),
    ValueType::Object => {
      if let Some((target, inner)) = try_extract_tagged(env, value)? {
        return box_as_data(env, &inner, target, depth);
      }
      if try_is_instance::<WinGUID>(value) {
        return Ok(Data::Guid(read_guid(value, "toWinrtObject")?));
      }
      if is_js_date(raw_env, value.raw())? {
        return Ok(Data::DateTime(read_js_date_ticks(
          raw_env,
          value.raw(),
          "toWinrtObject",
        )?));
      }
      if js_storage::is_typed_array(raw_env, value.raw(), None)? {
        return box_typed_array(value);
      }
      if value.is_array()? {
        return infer_plain_array(value);
      }
      Err(napi::Error::new(
        napi::Status::InvalidArg,
        format!(
          "toWinrtObject: cannot convert object to a WinRT Object without propertyType; \
           expected {SUPPORTED_INPUTS}"
        ),
      ))
    }
    _ => Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!("toWinrtObject: cannot convert value to a WinRT Object; expected {SUPPORTED_INPUTS}"),
    )),
  }
}

/// Explicitly box a JavaScript value as a WinRT `Object` (`IInspectable`).
///
/// `null` becomes WinRT null, and an existing `DynWinRtValue` object or
/// projected WinRT wrapper is returned as its existing `DynWinRtValue`.
/// Unambiguous JS values (`boolean`, `string`, `WinGuid`, `Date`, supported
/// numeric TypedArrays, homogeneous arrays of `boolean`/`string`/`WinGuid`/`Date`,
/// and `typedPropertyValue(...)` boxes) box without `propertyType`. Ambiguous
fn to_winrt_object_with_ownership_impl<'env>(
  env: Env,
  value: Unknown<'env>,
  property_type: Option<Unknown<'env>>,
) -> napi::Result<(Unknown<'env>, bool)> {
  let _call = crate::initialization::NativeCallGuard::enter();
  let explicit_target = match property_type {
    None => None,
    Some(pt) if pt.get_type()? == ValueType::Undefined => None,
    Some(pt) => Some(parse_property_type_arg(&pt)?),
  };

  if let Some(target) = explicit_target {
    if try_extract_tagged(env, &value)?.is_some() {
      return Err(napi::Error::new(
        napi::Status::InvalidArg,
        "toWinrtObject: do not pass both a typedPropertyValue() box and an explicit propertyType",
      ));
    }
    let data = box_as_data(env, &value, target, 0)?;
    let boxed = dynwinrt::box_property_value(&data)
      .map_err(|error| napi::Error::from_reason(error.message()))?;
    return Ok((to_unknown(env, DynWinRTValue::new(boxed))?, true));
  }

  if value.get_type()? == ValueType::Null {
    return Ok((to_unknown(env, DynWinRTValue::new(WinRTValue::Null))?, true));
  }
  if let Some(existing) = extract_native_object(env, &value)? {
    return Ok((existing, false));
  }
  let data = default_box_data(env, &value, 0)?;
  let boxed = dynwinrt::box_property_value(&data)
    .map_err(|error| napi::Error::from_reason(error.message()))?;
  Ok((to_unknown(env, DynWinRTValue::new(boxed))?, true))
}

/// `number` and `bigint` values require an explicit `propertyType` or
/// `typedPropertyValue(...)`.
#[napi(
  ts_args_type = "value: unknown, propertyType?: number",
  ts_return_type = "DynWinRtValue"
)]
pub fn to_winrt_object<'env>(
  env: Env,
  value: Unknown<'env>,
  property_type: Option<Unknown<'env>>,
) -> napi::Result<Unknown<'env>> {
  to_winrt_object_with_ownership_impl(env, value, property_type).map(|(boxed, _)| boxed)
}

#[napi(
  ts_args_type = "value: unknown, propertyType?: number",
  ts_return_type = "[DynWinRtValue, boolean]"
)]
pub fn to_winrt_object_with_ownership<'env>(
  env: Env,
  value: Unknown<'env>,
  property_type: Option<Unknown<'env>>,
) -> napi::Result<(Unknown<'env>, bool)> {
  to_winrt_object_with_ownership_impl(env, value, property_type)
}
