// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::apartment_owners::{ApartmentOwner, Storage};
use crate::{com_input, js_numbers::*, js_storage, DynWinRTType, DynWinRTValue, TABLE};
use napi::{
  bindgen_prelude::{Array, BigInt, Either, FromNapiValue, Unknown},
  sys, Env, JsValue,
};
use napi_derive::napi;
use std::{
  cell::{Cell, Ref, RefCell},
  mem, ptr,
};
use windows::core::HSTRING;

// napi-rs caches all argument lengths before entering the native call. Earlier
// getters can resize a later array, so snapshot its length when its turn starts.
fn current_array(array: Array<'_>) -> napi::Result<Array<'_>> {
  Array::from_unknown(array.to_unknown())
}

pub(crate) fn read_values<'env>(array: Array<'env>) -> napi::Result<Vec<&'env DynWinRTValue>> {
  let array = current_array(array)?;
  (0..array.len())
    .map(|i| {
      array
        .get_ref::<DynWinRTValue>(i)?
        .ok_or_else(|| napi::Error::from_reason("Missing WinRT value"))
    })
    .collect()
}

pub(crate) fn read_items<T: FromNapiValue>(array: Array<'_>) -> napi::Result<Vec<T>> {
  let array = current_array(array)?;
  (0..array.len())
    .map(|i| {
      array
        .get::<T>(i)?
        .ok_or_else(|| napi::Error::from_reason("Missing WinRT array element"))
    })
    .collect()
}

pub(crate) fn delegate_slots<'a>(
  types: impl Iterator<Item = &'a dynwinrt::TypeHandle>,
) -> Vec<dynwinrt::TypeHandle> {
  types.cloned().collect()
}

fn clone_value(value: Unknown<'_>) -> napi::Result<dynwinrt::WinRTValue> {
  crate::winrt_implementation::require_instance::<DynWinRTValue>(&value, "DynWinRtValue")?;
  unsafe {
    crate::native_class_ref::with_ref::<DynWinRTValue, _>(value.value().env, value.raw(), |v| {
      v.clone_checked_winrt_value()
    })
  }
}

/// A projected JS array or struct-field list creates no intermediate owning
/// native container in JS. Snapshot it recursively in Rust, under the
/// signature's type contract, so partial conversion, failed calls, and
/// successful calls all drop the same RAII owners.
pub(crate) fn read_delegate_slot(
  value: Unknown<'_>,
  expected: Option<&dynwinrt::TypeHandle>,
) -> napi::Result<dynwinrt::WinRTValue> {
  read_delegate_slot_depth(value, expected, 0)
}

fn read_delegate_slot_depth(
  value: Unknown<'_>,
  expected: Option<&dynwinrt::TypeHandle>,
  depth: usize,
) -> napi::Result<dynwinrt::WinRTValue> {
  if depth > 64 {
    return Err(napi::Error::from_reason(
      "WinRT delegate value nesting exceeds 64 levels",
    ));
  }
  let Some(expected) = expected else {
    return clone_value(value);
  };
  if !value.is_array()? {
    return clone_value(value);
  }
  if expected.is_array() {
    let element = expected.array_element_type();
    let items = unsafe { Array::from_napi_value(value.value().env, value.raw()) }?;
    let mut values = Vec::with_capacity(items.len() as usize);
    for i in 0..items.len() {
      let item = items
        .get::<Unknown>(i)?
        .ok_or_else(|| napi::Error::from_reason("Missing WinRT array element"))?;
      values.push(read_delegate_slot_depth(item, Some(&element), depth + 1)?);
    }
    return dynwinrt::ArrayData::try_from_values(element, &values)
      .map(dynwinrt::WinRTValue::Array)
      .map_err(|error| napi::Error::from_reason(error.message()));
  }
  if matches!(expected.kind(), dynwinrt::TypeKind::Struct(_)) {
    let items = unsafe { Array::from_napi_value(value.value().env, value.raw()) }?;
    let field_count = expected.field_count();
    if items.len() as usize != field_count {
      return Err(napi::Error::from_reason(format!(
        "Struct {} requires {field_count} field(s), received {}",
        expected.signature_string(),
        items.len()
      )));
    }
    let mut values = Vec::with_capacity(field_count);
    for i in 0..field_count {
      let item = items
        .get::<Unknown>(i as u32)?
        .ok_or_else(|| napi::Error::from_reason("Missing WinRT struct field"))?;
      let field_type = expected.field_type(i);
      values.push(read_delegate_slot_depth(
        item,
        Some(&field_type),
        depth + 1,
      )?);
    }
    return dynwinrt::ValueTypeData::try_from_fields(expected, &values)
      .map(dynwinrt::WinRTValue::Struct)
      .map_err(|error| napi::Error::from_reason(error.message()));
  }
  clone_value(value)
}

pub(crate) fn array_values(
  data: &dynwinrt::ArrayData,
  inputs: Option<&com_input::InputBindings>,
) -> napi::Result<Vec<DynWinRTValue>> {
  (0..data.len())
    .map(|i| {
      let value = DynWinRTValue::new(
        data
          .try_get(i)
          .map_err(|e| napi::Error::from_reason(e.message()))?,
      );
      if let Some(inputs) = inputs {
        value.set_input_bindings(Some(inputs.element_bookkeeping(i)));
      }
      Ok(value)
    })
    .collect()
}

pub(crate) fn slice_to_typed_array<'env, T: Copy>(
  env: Env,
  slice: &[T],
  typed_kind: i32,
  context: &str,
) -> napi::Result<Unknown<'env>> {
  let byte_len = slice
    .len()
    .checked_mul(mem::size_of::<T>())
    .filter(|&bytes| isize::try_from(bytes).is_ok())
    .ok_or_else(|| napi::Error::from_reason(format!("{context}: array byte length overflows")))?;
  let mut raw_data = ptr::null_mut();
  let mut ab = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_create_arraybuffer(env.raw(), byte_len, &mut raw_data, &mut ab) },
    "{context}: failed to allocate ArrayBuffer"
  )?;
  if byte_len > 0 {
    if raw_data.is_null() {
      return Err(napi::Error::from_reason(format!(
        "{context}: ArrayBuffer allocation returned null pointer"
      )));
    }
    unsafe {
      ptr::copy_nonoverlapping(slice.as_ptr().cast::<u8>(), raw_data.cast::<u8>(), byte_len);
    }
  }
  let mut typed = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_create_typedarray(env.raw(), typed_kind, slice.len(), ab, 0, &mut typed) },
    "{context}: failed to create TypedArray view"
  )?;
  unsafe { Unknown::from_napi_value(env.raw(), typed) }
}

fn export_typed_array<'env, T: Copy>(
  env: Env,
  array: &dynwinrt::ArrayData,
  typed_kind: i32,
  method: &str,
  expected: impl Fn(dynwinrt::TypeKind) -> bool,
  from_value: impl Fn(dynwinrt::WinRTValue) -> Option<T>,
) -> napi::Result<Unknown<'env>> {
  let actual = array.element_type.kind();
  if !expected(array.element_type.underlying_kind()) {
    return Err(napi::Error::from_reason(format!(
      "{method} cannot read an array with element type {actual:?}",
    )));
  }

  if let Some(slice) = unsafe { array.try_as_typed_slice::<T>() } {
    return slice_to_typed_array(env, slice, typed_kind, method);
  }

  let count = array.len();
  let byte_len = count
    .checked_mul(mem::size_of::<T>())
    .filter(|&bytes| isize::try_from(bytes).is_ok())
    .ok_or_else(|| napi::Error::from_reason(format!("{method}: array byte length overflows")))?;
  let mut raw_data = ptr::null_mut();
  let mut ab = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_create_arraybuffer(env.raw(), byte_len, &mut raw_data, &mut ab) },
    "{method}: failed to allocate ArrayBuffer"
  )?;
  if byte_len > 0 && raw_data.is_null() {
    return Err(napi::Error::from_reason(format!(
      "{method}: ArrayBuffer allocation returned null pointer"
    )));
  }
  let dst = raw_data.cast::<T>();
  for index in 0..count {
    let value = array.get(index);
    let actual_val = value.get_type_kind();
    let elem = from_value(value).ok_or_else(|| {
      napi::Error::from_reason(format!(
        "{method} found incompatible stored value {actual_val:?} at index {index}",
      ))
    })?;
    unsafe { ptr::write_unaligned(dst.add(index), elem) };
  }
  let mut typed = ptr::null_mut();
  napi::check_status!(
    unsafe { sys::napi_create_typedarray(env.raw(), typed_kind, count, ab, 0, &mut typed) },
    "{method}: failed to create TypedArray view"
  )?;
  unsafe { Unknown::from_napi_value(env.raw(), typed) }
}

pub(crate) fn read_typed_array_bytes<T: Copy, R>(
  value: Unknown<'_>,
  expected_kind: i32,
  expected_name: &str,
  method: &str,
  consume: impl FnOnce(&[T]) -> napi::Result<R>,
) -> napi::Result<R> {
  let raw_env = value.value().env;
  let raw_val = value.raw();
  if !js_storage::is_typed_array(raw_env, raw_val, Some("Failed to inspect TypedArray value"))? {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!("{method}: expected a {expected_name}"),
    ));
  }
  let info = js_storage::TypedArrayView::inspect(
    raw_env,
    raw_val,
    Some("Failed to inspect TypedArray backing storage"),
  )?;
  if info.kind != expected_kind {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!("{method}: expected a {expected_name}"),
    ));
  }
  info.require_unshared(
    raw_env,
    Some("Failed to inspect TypedArray backing storage"),
    &format!("{method}: SharedArrayBuffer-backed views are not supported"),
  )?;
  info.require_attached(
    raw_env,
    Some("Failed to inspect TypedArray backing storage"),
    &format!("{method}: cannot use a detached {expected_name}"),
  )?;
  let bytes = info.bytes(
    mem::size_of::<T>(),
    &format!("{method}: {expected_name} byte length overflows"),
  )?;
  let checked = info.checked_extent(
    raw_env,
    bytes,
    isize::MAX as usize,
    &format!("{method}: {expected_name} exceeds its backing ArrayBuffer"),
  )?;
  if info.elements == 0 {
    return consume(&[]);
  }
  if checked.pointer.is_null() || !checked.is_aligned(mem::align_of::<T>()) {
    return Err(napi::Error::from_reason(format!(
      "{method}: {expected_name} backing storage is null or misaligned"
    )));
  }
  let slice = unsafe { std::slice::from_raw_parts(checked.pointer.cast::<T>(), info.elements) };
  consume(slice)
}

fn from_typed_array<T: Copy>(
  value: Unknown<'_>,
  expected_kind: i32,
  expected_name: &str,
  method: &str,
  build: impl FnOnce(&[T]) -> dynwinrt::Result<dynwinrt::ArrayData>,
) -> napi::Result<DynWinRTArray> {
  read_typed_array_bytes(value, expected_kind, expected_name, method, |slice| {
    build(slice)
      .map(DynWinRTArray::new)
      .map_err(|error| napi::Error::from_reason(error.message()))
  })
}

fn collect_typed_array<T, U>(
  array: &dynwinrt::ArrayData,
  method: &str,
  expected: impl Fn(dynwinrt::TypeKind) -> bool,
  from_raw: impl Fn(T) -> U,
  from_value: impl Fn(dynwinrt::WinRTValue) -> Option<U>,
) -> napi::Result<Vec<U>>
where
  T: Copy,
{
  let actual = array.element_type.kind();
  if !expected(array.element_type.underlying_kind()) {
    return Err(napi::Error::from_reason(format!(
      "{method} cannot read an array with element type {actual:?}",
    )));
  }

  if let Some(values) = unsafe { array.try_as_typed_slice::<T>() } {
    return Ok(values.iter().copied().map(from_raw).collect());
  }

  (0..array.len())
    .map(|index| {
      let value = array.get(index);
      let actual = value.get_type_kind();
      from_value(value).ok_or_else(|| {
        napi::Error::from_reason(format!(
          "{method} found incompatible stored value {actual:?} at index {index}",
        ))
      })
    })
    .collect()
}

native_class! {
  pub struct DynWinRTArray(Storage<ArrayOwner>);
}

struct ArrayOwner {
  live: Cell<Option<dynwinrt::diagnostics::LiveGuard>>,
  data: RefCell<Option<dynwinrt::ArrayData>>,
  inputs: RefCell<Option<com_input::InputBindings>>,
}

impl ApartmentOwner for ArrayOwner {
  fn check(&self) -> napi::Result<()> {
    self
      .data
      .try_borrow_mut()
      .map_err(|_| napi::Error::from_reason("Active WinRT array borrow"))?;
    if let Some(inputs) = self.inputs.borrow().as_ref() {
      inputs.ensure_owner()?;
    }
    Ok(())
  }

  fn release(&self) -> napi::Result<()> {
    let data = self.data.take();
    let inputs = self.inputs.take();
    self.live.take();
    drop((data, inputs));
    Ok(())
  }
}

impl DynWinRTArray {
  pub(crate) fn new(data: dynwinrt::ArrayData) -> Self {
    Self::with_inputs(data, None)
  }

  pub(crate) fn with_inputs(
    data: dynwinrt::ArrayData,
    inputs: Option<com_input::InputBindings>,
  ) -> Self {
    let element = data.element_type.clone();
    let owner = ArrayOwner {
      live: Cell::new(Some(dynwinrt::diagnostics::LiveGuard::new(
        &crate::diagnostics::ARRAYS,
      ))),
      data: RefCell::new(Some(data)),
      inputs: RefCell::new(inputs),
    };
    Self(Storage::container(owner, &element))
  }

  fn data(&self) -> napi::Result<Ref<'_, dynwinrt::ArrayData>> {
    Ref::filter_map(self.0.data.borrow(), Option::as_ref)
      .map_err(|_| napi::Error::from_reason("DynWinRtArray has been released"))
  }

  fn element_value(&self, index: usize) -> napi::Result<DynWinRTValue> {
    let value = DynWinRTValue::new(self.data()?.get(index));
    if let Some(inputs) = self.0.inputs.borrow().as_ref() {
      value.set_input_bindings(Some(inputs.element_bookkeeping(index)));
    }
    Ok(value)
  }

  fn ensure_existing_com_apartment(&self) -> napi::Result<()> {
    if let Some(inputs) = self.0.inputs.borrow().as_ref() {
      if inputs.is_apartment_bound() {
        inputs.ensure_owner()?;
      }
    }
    Ok(())
  }
}
impl Drop for ArrayOwner {
  fn drop(&mut self) {
    if self
      .inputs
      .get_mut()
      .as_ref()
      .is_some_and(|inputs| inputs.is_apartment_bound() && !inputs.is_owner())
    {
      mem::forget(self.data.take());
    }
  }
}

#[napi]
impl DynWinRTArray {
  /// Release the backing storage, leaving an empty array of the same element type.
  /// Values previously returned by toValue() retain their own copy.
  #[napi]
  pub fn release(&mut self) -> napi::Result<()> {
    self.ensure_existing_com_apartment()?;
    let old = self.0.data.borrow_mut().as_mut().map(|data| {
      let empty = dynwinrt::ArrayData::empty(data.element_type.clone());
      mem::replace(data, empty)
    });
    let inputs = self.0.inputs.take();
    self.0.live.take();
    drop((old, inputs));
    Ok(())
  }

  #[napi]
  pub fn len(&self) -> u32 {
    self
      .0
      .data
      .borrow()
      .as_ref()
      .map_or(0, |data| data.len() as u32)
  }

  /// Per-element access (works for all element types).
  #[napi]
  pub fn get(&self, index: f64) -> napi::Result<DynWinRTValue> {
    self.ensure_existing_com_apartment()?;
    let index = js_u32(index, "get")? as usize;
    if index >= self.data()?.len() {
      return Err(napi::Error::from_reason(format!(
        "Array index {index} is out of bounds for length {}",
        self.len(),
      )));
    }
    self.element_value(index)
  }

  /// Convert all elements to DynWinRTValue array.
  #[napi]
  pub fn to_values(&self) -> napi::Result<Vec<DynWinRTValue>> {
    self.ensure_existing_com_apartment()?;
    array_values(&*self.data()?, self.0.inputs.borrow().as_ref())
  }

  // -- Typed batch conversions --

  #[napi]
  pub fn to_i8_vec(&self) -> napi::Result<Vec<i32>> {
    collect_typed_array(
      &*self.data()?,
      "toI8Vec",
      |kind| kind == dynwinrt::TypeKind::I8,
      |value: i8| i32::from(value),
      |value| match value {
        dynwinrt::WinRTValue::I8(value) => Some(i32::from(value)),
        _ => None,
      },
    )
  }

  #[napi]
  pub fn to_u8_vec(&self) -> napi::Result<Vec<u8>> {
    collect_typed_array(
      &*self.data()?,
      "toU8Vec",
      |kind| matches!(kind, dynwinrt::TypeKind::U8 | dynwinrt::TypeKind::Bool),
      |value: u8| value,
      |value| match value {
        dynwinrt::WinRTValue::U8(value) => Some(value),
        dynwinrt::WinRTValue::Bool(value) => Some(u8::from(value)),
        _ => None,
      },
    )
  }

  /// Copy the u8 array data into a new Node.js Buffer (single-copy when
  /// stored contiguously, much more memory-efficient than `toU8Vec()` for
  /// large byte arrays).
  #[napi]
  pub fn to_buffer(&self) -> napi::Result<napi::bindgen_prelude::Buffer> {
    let data = self.data()?;
    let actual = data.element_type.kind();
    if !matches!(
      data.element_type.underlying_kind(),
      dynwinrt::TypeKind::U8 | dynwinrt::TypeKind::Bool
    ) {
      return Err(napi::Error::from_reason(format!(
        "toBuffer cannot read an array with element type {actual:?}",
      )));
    }
    if let Some(slice) = unsafe { data.try_as_typed_slice::<u8>() } {
      return Ok(napi::bindgen_prelude::Buffer::from(slice));
    }
    self.to_u8_vec().map(Into::into)
  }

  // -- Single-memcpy TypedArray exports --

  #[napi(ts_return_type = "Int8Array")]
  pub fn to_int8_array<'env>(&self, env: Env) -> napi::Result<Unknown<'env>> {
    export_typed_array(
      env,
      &*self.data()?,
      sys::TypedarrayType::int8_array,
      "toInt8Array",
      |kind| kind == dynwinrt::TypeKind::I8,
      |value| match value {
        dynwinrt::WinRTValue::I8(v) => Some(v),
        _ => None,
      },
    )
  }

  #[napi(ts_return_type = "Uint8Array")]
  pub fn to_uint8_array<'env>(&self, env: Env) -> napi::Result<Unknown<'env>> {
    export_typed_array(
      env,
      &*self.data()?,
      sys::TypedarrayType::uint8_array,
      "toUint8Array",
      |kind| matches!(kind, dynwinrt::TypeKind::U8 | dynwinrt::TypeKind::Bool),
      |value| match value {
        dynwinrt::WinRTValue::U8(v) => Some(v),
        dynwinrt::WinRTValue::Bool(v) => Some(u8::from(v)),
        _ => None,
      },
    )
  }

  #[napi(ts_return_type = "Int16Array")]
  pub fn to_int16_array<'env>(&self, env: Env) -> napi::Result<Unknown<'env>> {
    export_typed_array(
      env,
      &*self.data()?,
      sys::TypedarrayType::int16_array,
      "toInt16Array",
      |kind| kind == dynwinrt::TypeKind::I16,
      |value| match value {
        dynwinrt::WinRTValue::I16(v) => Some(v),
        _ => None,
      },
    )
  }

  #[napi(ts_return_type = "Uint16Array")]
  pub fn to_uint16_array<'env>(&self, env: Env) -> napi::Result<Unknown<'env>> {
    export_typed_array(
      env,
      &*self.data()?,
      sys::TypedarrayType::uint16_array,
      "toUint16Array",
      |kind| matches!(kind, dynwinrt::TypeKind::U16 | dynwinrt::TypeKind::Char16),
      |value| match value {
        dynwinrt::WinRTValue::U16(v) => Some(v),
        _ => None,
      },
    )
  }

  #[napi(ts_return_type = "Int32Array")]
  pub fn to_int32_array<'env>(&self, env: Env) -> napi::Result<Unknown<'env>> {
    export_typed_array(
      env,
      &*self.data()?,
      sys::TypedarrayType::int32_array,
      "toInt32Array",
      |kind| matches!(kind, dynwinrt::TypeKind::I32 | dynwinrt::TypeKind::HResult),
      |value| match value {
        dynwinrt::WinRTValue::I32(v) | dynwinrt::WinRTValue::Enum { value: v, .. } => Some(v),
        dynwinrt::WinRTValue::HResult(v) => Some(v.0),
        _ => None,
      },
    )
  }

  #[napi(ts_return_type = "Uint32Array")]
  pub fn to_uint32_array<'env>(&self, env: Env) -> napi::Result<Unknown<'env>> {
    export_typed_array(
      env,
      &*self.data()?,
      sys::TypedarrayType::uint32_array,
      "toUint32Array",
      |kind| kind == dynwinrt::TypeKind::U32,
      |value| match value {
        dynwinrt::WinRTValue::U32(v) => Some(v),
        dynwinrt::WinRTValue::Enum { value, type_handle }
          if type_handle.underlying_kind() == dynwinrt::TypeKind::U32 =>
        {
          Some(value as u32)
        }
        _ => None,
      },
    )
  }

  #[napi(ts_return_type = "Float32Array")]
  pub fn to_float32_array<'env>(&self, env: Env) -> napi::Result<Unknown<'env>> {
    export_typed_array(
      env,
      &*self.data()?,
      sys::TypedarrayType::float32_array,
      "toFloat32Array",
      |kind| kind == dynwinrt::TypeKind::F32,
      |value| match value {
        dynwinrt::WinRTValue::F32(v) => Some(v),
        _ => None,
      },
    )
  }

  #[napi(ts_return_type = "Float64Array")]
  pub fn to_float64_array<'env>(&self, env: Env) -> napi::Result<Unknown<'env>> {
    export_typed_array(
      env,
      &*self.data()?,
      sys::TypedarrayType::float64_array,
      "toFloat64Array",
      |kind| kind == dynwinrt::TypeKind::F64,
      |value| match value {
        dynwinrt::WinRTValue::F64(v) => Some(v),
        _ => None,
      },
    )
  }

  #[napi(ts_return_type = "BigInt64Array")]
  pub fn to_big_int64_array<'env>(&self, env: Env) -> napi::Result<Unknown<'env>> {
    export_typed_array(
      env,
      &*self.data()?,
      sys::TypedarrayType::bigint64_array,
      "toBigInt64Array",
      |kind| kind == dynwinrt::TypeKind::I64,
      |value| match value {
        dynwinrt::WinRTValue::I64(v) => Some(v),
        _ => None,
      },
    )
  }

  #[napi(ts_return_type = "BigUint64Array")]
  pub fn to_big_uint64_array<'env>(&self, env: Env) -> napi::Result<Unknown<'env>> {
    export_typed_array(
      env,
      &*self.data()?,
      sys::TypedarrayType::biguint64_array,
      "toBigUint64Array",
      |kind| kind == dynwinrt::TypeKind::U64,
      |value| match value {
        dynwinrt::WinRTValue::U64(v) => Some(v),
        _ => None,
      },
    )
  }

  #[napi]
  pub fn to_i16_vec(&self) -> napi::Result<Vec<i32>> {
    collect_typed_array(
      &*self.data()?,
      "toI16Vec",
      |kind| kind == dynwinrt::TypeKind::I16,
      |value: i16| i32::from(value),
      |value| match value {
        dynwinrt::WinRTValue::I16(value) => Some(i32::from(value)),
        _ => None,
      },
    )
  }

  #[napi]
  pub fn to_u16_vec(&self) -> napi::Result<Vec<u32>> {
    collect_typed_array(
      &*self.data()?,
      "toU16Vec",
      |kind| matches!(kind, dynwinrt::TypeKind::U16 | dynwinrt::TypeKind::Char16),
      |value: u16| u32::from(value),
      |value| match value {
        dynwinrt::WinRTValue::U16(value) => Some(u32::from(value)),
        _ => None,
      },
    )
  }

  #[napi]
  pub fn to_i32_vec(&self) -> napi::Result<Vec<i32>> {
    collect_typed_array(
      &*self.data()?,
      "toI32Vec",
      |kind| matches!(kind, dynwinrt::TypeKind::I32 | dynwinrt::TypeKind::HResult),
      |value: i32| value,
      |value| match value {
        dynwinrt::WinRTValue::I32(value) | dynwinrt::WinRTValue::Enum { value, .. } => Some(value),
        dynwinrt::WinRTValue::HResult(value) => Some(value.0),
        _ => None,
      },
    )
  }

  #[napi]
  pub fn to_u32_vec(&self) -> napi::Result<Vec<u32>> {
    collect_typed_array(
      &*self.data()?,
      "toU32Vec",
      |kind| kind == dynwinrt::TypeKind::U32,
      |value: u32| value,
      |value| match value {
        dynwinrt::WinRTValue::U32(value) => Some(value),
        dynwinrt::WinRTValue::Enum { value, type_handle }
          if type_handle.underlying_kind() == dynwinrt::TypeKind::U32 =>
        {
          Some(value as u32)
        }
        _ => None,
      },
    )
  }

  #[napi]
  pub fn to_f32_vec(&self) -> napi::Result<Vec<f32>> {
    collect_typed_array(
      &*self.data()?,
      "toF32Vec",
      |kind| kind == dynwinrt::TypeKind::F32,
      |value: f32| value,
      |value| match value {
        dynwinrt::WinRTValue::F32(value) => Some(value),
        _ => None,
      },
    )
  }

  #[napi]
  pub fn to_f64_vec(&self) -> napi::Result<Vec<f64>> {
    collect_typed_array(
      &*self.data()?,
      "toF64Vec",
      |kind| kind == dynwinrt::TypeKind::F64,
      |value: f64| value,
      |value| match value {
        dynwinrt::WinRTValue::F64(value) => Some(value),
        _ => None,
      },
    )
  }

  #[napi]
  pub fn to_i64_vec(&self) -> napi::Result<Vec<BigInt>> {
    collect_typed_array(
      &*self.data()?,
      "toI64Vec",
      |kind| kind == dynwinrt::TypeKind::I64,
      |value: i64| BigInt::from(value),
      |value| match value {
        dynwinrt::WinRTValue::I64(value) => Some(BigInt::from(value)),
        _ => None,
      },
    )
  }

  #[napi]
  pub fn to_u64_vec(&self) -> napi::Result<Vec<BigInt>> {
    collect_typed_array(
      &*self.data()?,
      "toU64Vec",
      |kind| kind == dynwinrt::TypeKind::U64,
      |value: u64| BigInt::from(value),
      |value| match value {
        dynwinrt::WinRTValue::U64(value) => Some(BigInt::from(value)),
        _ => None,
      },
    )
  }

  // -- Batch string conversion --

  #[napi(ts_return_type = "Array<string>")]
  pub fn to_string_vec(&self) -> napi::Result<Vec<crate::utf16::JsHString>> {
    let data = self.data()?;
    Ok(
      (0..data.len())
        .map(|i| match data.get(i) {
          dynwinrt::WinRTValue::HString(s) => crate::utf16::JsHString(s),
          other => crate::utf16::JsHString(HSTRING::from(format!("{:?}", other))),
        })
        .collect(),
    )
  }

  // -- Construction from JS typed arrays --

  #[napi]
  pub fn from_i8_values(
    #[napi(ts_arg_type = "Array<number>")] values: Array<'_>,
  ) -> napi::Result<DynWinRTArray> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let values = read_items::<f64>(values)?;
    let raw = values
      .into_iter()
      .map(|v| js_i8(v, "fromI8Values"))
      .collect::<napi::Result<Vec<_>>>()?;
    Ok(DynWinRTArray::new(
      dynwinrt::ArrayData::from_i8_slice(TABLE.i8_type(), &raw).expect("matching i8 type"),
    ))
  }

  #[napi]
  pub fn from_u8_values(
    #[napi(ts_arg_type = "Array<number>")] values: Array<'_>,
  ) -> napi::Result<DynWinRTArray> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let values = read_items::<f64>(values)?;
    let raw = values
      .into_iter()
      .map(|v| js_u8(v, "fromU8Values"))
      .collect::<napi::Result<Vec<_>>>()?;
    Ok(DynWinRTArray::new(
      dynwinrt::ArrayData::from_u8_slice(TABLE.u8_type(), &raw).expect("matching u8 type"),
    ))
  }

  /// Build an i8 DynWinRtArray from a JS `Int8Array` via single-memcpy.
  #[napi]
  pub fn from_int8_array(
    #[napi(ts_arg_type = "Int8Array")] values: Unknown<'_>,
  ) -> napi::Result<DynWinRTArray> {
    from_typed_array(
      values,
      sys::TypedarrayType::int8_array,
      "Int8Array",
      "fromInt8Array",
      |slice| dynwinrt::ArrayData::from_i8_slice(TABLE.i8_type(), slice),
    )
  }

  /// Build a u8 DynWinRtArray from a JS `Uint8Array` (or Node `Buffer`) via single-memcpy.
  #[napi]
  pub fn from_uint8_array(
    #[napi(ts_arg_type = "Uint8Array")] values: Unknown<'_>,
  ) -> napi::Result<DynWinRTArray> {
    from_typed_array(
      values,
      sys::TypedarrayType::uint8_array,
      "Uint8Array",
      "fromUint8Array",
      |slice| dynwinrt::ArrayData::from_u8_slice(TABLE.u8_type(), slice),
    )
  }

  /// Build an i16 DynWinRtArray from a JS `Int16Array` via single-memcpy.
  #[napi]
  pub fn from_int16_array(
    #[napi(ts_arg_type = "Int16Array")] values: Unknown<'_>,
  ) -> napi::Result<DynWinRTArray> {
    from_typed_array(
      values,
      sys::TypedarrayType::int16_array,
      "Int16Array",
      "fromInt16Array",
      |slice| dynwinrt::ArrayData::from_i16_slice(TABLE.i16_type(), slice),
    )
  }

  /// Build a u16 DynWinRtArray from a JS `Uint16Array` via single-memcpy.
  #[napi]
  pub fn from_uint16_array(
    #[napi(ts_arg_type = "Uint16Array")] values: Unknown<'_>,
  ) -> napi::Result<DynWinRTArray> {
    from_typed_array(
      values,
      sys::TypedarrayType::uint16_array,
      "Uint16Array",
      "fromUint16Array",
      |slice| dynwinrt::ArrayData::from_u16_slice(TABLE.u16_type(), slice),
    )
  }

  /// Build an i32 DynWinRtArray from a JS `Int32Array` via single-memcpy.
  #[napi]
  pub fn from_int32_array(
    #[napi(ts_arg_type = "Int32Array")] values: Unknown<'_>,
  ) -> napi::Result<DynWinRTArray> {
    from_typed_array(
      values,
      sys::TypedarrayType::int32_array,
      "Int32Array",
      "fromInt32Array",
      |slice| dynwinrt::ArrayData::from_i32_slice(TABLE.i32_type(), slice),
    )
  }

  /// Build a u32 DynWinRtArray from a JS `Uint32Array` via single-memcpy.
  #[napi]
  pub fn from_uint32_array(
    #[napi(ts_arg_type = "Uint32Array")] values: Unknown<'_>,
  ) -> napi::Result<DynWinRTArray> {
    from_typed_array(
      values,
      sys::TypedarrayType::uint32_array,
      "Uint32Array",
      "fromUint32Array",
      |slice| dynwinrt::ArrayData::from_u32_slice(TABLE.u32_type(), slice),
    )
  }

  /// Build an f32 DynWinRtArray from a JS `Float32Array` via single-memcpy.
  #[napi]
  pub fn from_float32_array(
    #[napi(ts_arg_type = "Float32Array")] values: Unknown<'_>,
  ) -> napi::Result<DynWinRTArray> {
    from_typed_array(
      values,
      sys::TypedarrayType::float32_array,
      "Float32Array",
      "fromFloat32Array",
      |slice| dynwinrt::ArrayData::from_f32_slice(TABLE.f32_type(), slice),
    )
  }

  /// Build an f64 DynWinRtArray from a JS `Float64Array` via single-memcpy.
  #[napi]
  pub fn from_float64_array(
    #[napi(ts_arg_type = "Float64Array")] values: Unknown<'_>,
  ) -> napi::Result<DynWinRTArray> {
    from_typed_array(
      values,
      sys::TypedarrayType::float64_array,
      "Float64Array",
      "fromFloat64Array",
      |slice| dynwinrt::ArrayData::from_f64_slice(TABLE.f64_type(), slice),
    )
  }

  /// Build an i64 DynWinRtArray from a JS `BigInt64Array` via single-memcpy.
  #[napi]
  pub fn from_big_int64_array(
    #[napi(ts_arg_type = "BigInt64Array")] values: Unknown<'_>,
  ) -> napi::Result<DynWinRTArray> {
    from_typed_array(
      values,
      sys::TypedarrayType::bigint64_array,
      "BigInt64Array",
      "fromBigInt64Array",
      |slice| dynwinrt::ArrayData::from_i64_slice(TABLE.i64_type(), slice),
    )
  }

  /// Build a u64 DynWinRtArray from a JS `BigUint64Array` via single-memcpy.
  #[napi]
  pub fn from_big_uint64_array(
    #[napi(ts_arg_type = "BigUint64Array")] values: Unknown<'_>,
  ) -> napi::Result<DynWinRTArray> {
    from_typed_array(
      values,
      sys::TypedarrayType::biguint64_array,
      "BigUint64Array",
      "fromBigUint64Array",
      |slice| dynwinrt::ArrayData::from_u64_slice(TABLE.u64_type(), slice),
    )
  }

  #[napi]
  pub fn from_i16_values(
    #[napi(ts_arg_type = "Array<number>")] values: Array<'_>,
  ) -> napi::Result<DynWinRTArray> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let values = read_items::<f64>(values)?;
    let raw = values
      .into_iter()
      .map(|v| js_i16(v, "fromI16Values"))
      .collect::<napi::Result<Vec<_>>>()?;
    Ok(DynWinRTArray::new(
      dynwinrt::ArrayData::from_i16_slice(TABLE.i16_type(), &raw).expect("matching i16 type"),
    ))
  }

  #[napi]
  pub fn from_u16_values(
    #[napi(ts_arg_type = "Array<number>")] values: Array<'_>,
  ) -> napi::Result<DynWinRTArray> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let values = read_items::<f64>(values)?;
    let raw = values
      .into_iter()
      .map(|v| js_u16(v, "fromU16Values"))
      .collect::<napi::Result<Vec<_>>>()?;
    Ok(DynWinRTArray::new(
      dynwinrt::ArrayData::from_u16_slice(TABLE.u16_type(), &raw).expect("matching u16 type"),
    ))
  }

  #[napi]
  pub fn from_i32_values(
    #[napi(ts_arg_type = "Array<number>")] values: Array<'_>,
  ) -> napi::Result<DynWinRTArray> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let values = read_items::<f64>(values)?;
    let raw = values
      .into_iter()
      .map(|v| js_i32(v, "fromI32Values"))
      .collect::<napi::Result<Vec<_>>>()?;
    Ok(DynWinRTArray::new(
      dynwinrt::ArrayData::from_i32_slice(TABLE.i32_type(), &raw).expect("matching i32 type"),
    ))
  }

  /// Build an array whose native element type is HRESULT, not I32.
  #[napi]
  pub fn from_hresult_values(
    #[napi(ts_arg_type = "Array<number>")] values: Array<'_>,
  ) -> napi::Result<DynWinRTArray> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let values = read_items::<f64>(values)?;
    let raw = values
      .into_iter()
      .map(|value| js_i32(value, "fromHresultValues"))
      .collect::<napi::Result<Vec<_>>>()?;
    Ok(DynWinRTArray::new(
      dynwinrt::ArrayData::from_i32_slice(TABLE.hresult(), &raw).expect("matching HRESULT type"),
    ))
  }

  #[napi]
  pub fn from_u32_values(
    #[napi(ts_arg_type = "Array<number>")] values: Array<'_>,
  ) -> napi::Result<DynWinRTArray> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let values = read_items::<f64>(values)?;
    let raw = values
      .into_iter()
      .map(|value| js_u32(value, "fromU32Values"))
      .collect::<napi::Result<Vec<_>>>()?;
    Ok(DynWinRTArray::new(
      dynwinrt::ArrayData::from_u32_slice(TABLE.u32_type(), &raw).expect("matching u32 type"),
    ))
  }

  #[napi]
  pub fn from_f32_values(
    #[napi(ts_arg_type = "Array<number>")] values: Array<'_>,
  ) -> napi::Result<DynWinRTArray> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let values = read_items::<f64>(values)?;
    let raw = values
      .into_iter()
      .map(|v| js_f32(v, "fromF32Values"))
      .collect::<napi::Result<Vec<_>>>()?;
    Ok(DynWinRTArray::new(
      dynwinrt::ArrayData::from_f32_slice(TABLE.f32_type(), &raw).expect("matching f32 type"),
    ))
  }

  #[napi]
  pub fn from_f64_values(
    #[napi(ts_arg_type = "Array<number>")] values: Array<'_>,
  ) -> napi::Result<DynWinRTArray> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let values = read_items::<f64>(values)?;
    Ok(DynWinRTArray::new(
      dynwinrt::ArrayData::from_f64_slice(TABLE.f64_type(), &values).expect("matching f64 type"),
    ))
  }

  #[napi]
  pub fn from_i64_values(
    #[napi(ts_arg_type = "Array<bigint | number>")] values: Array<'_>,
  ) -> napi::Result<DynWinRTArray> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let values = read_items::<Either<BigInt, f64>>(values)?;
    let raw = values
      .into_iter()
      .enumerate()
      .map(|(index, value)| js_i64(value, &format!("fromI64Values[{index}]")))
      .collect::<napi::Result<Vec<_>>>()?;
    Ok(DynWinRTArray::new(
      dynwinrt::ArrayData::from_i64_slice(TABLE.i64_type(), &raw).expect("matching i64 type"),
    ))
  }

  #[napi]
  pub fn from_u64_values(
    #[napi(ts_arg_type = "Array<bigint | number>")] values: Array<'_>,
  ) -> napi::Result<DynWinRTArray> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let values = read_items::<Either<BigInt, f64>>(values)?;
    let raw = values
      .into_iter()
      .enumerate()
      .map(|(index, value)| js_u64(value, &format!("fromU64Values[{index}]")))
      .collect::<napi::Result<Vec<_>>>()?;
    Ok(DynWinRTArray::new(
      dynwinrt::ArrayData::from_u64_slice(TABLE.u64_type(), &raw).expect("matching u64 type"),
    ))
  }

  #[napi]
  pub fn from_string_values(
    #[napi(ts_arg_type = "Array<string>")] values: Array<'_>,
  ) -> napi::Result<DynWinRTArray> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let values = read_items::<crate::utf16::JsHString>(values)?;
    let wvals: Vec<dynwinrt::WinRTValue> = values
      .into_iter()
      .map(|s| dynwinrt::WinRTValue::HString(s.0))
      .collect();
    Ok(DynWinRTArray::new(dynwinrt::ArrayData::from_values(
      TABLE.make(dynwinrt::TypeKind::HString),
      &wvals,
    )))
  }

  /// Build a DynWinRtArray of WinRT object/interface elements.
  ///
  /// Use for `T[]` ABI in-parameters where `T` is a runtime class or
  /// interface — for example, `ModelCatalog(ModelCatalogSource[] sources)`.
  /// Items are passed as DynWinRTValue handles (typically Object-wrapped),
  /// and the element type drives ABI size and IID computation.
  #[napi(js_name = "fromObjectValues")]
  pub fn from_object_values_js(
    #[napi(ts_arg_type = "Array<DynWinRtValue>")] values: Array<'_>,
    element_type: &DynWinRTType,
  ) -> napi::Result<DynWinRTArray> {
    let _call = crate::initialization::NativeCallGuard::enter();
    Self::from_object_values(read_values(values)?, element_type)
  }

  pub(crate) fn from_object_values(
    values: Vec<&DynWinRTValue>,
    element_type: &DynWinRTType,
  ) -> napi::Result<DynWinRTArray> {
    let wvals = values
      .iter()
      .map(|v| v.clone_checked_winrt_value())
      .collect::<napi::Result<Vec<_>>>()?;
    let inputs = com_input::InputBindings::inherit(&values);
    Ok(DynWinRTArray::with_inputs(
      dynwinrt::ArrayData::from_values(element_type.0.clone(), &wvals),
      Some(inputs),
    ))
  }

  /// Wrap as DynWinRTValue::Array for passing to call().
  #[napi]
  pub fn to_value(&self) -> napi::Result<DynWinRTValue> {
    self.ensure_existing_com_apartment()?;
    let value = DynWinRTValue::new(dynwinrt::WinRTValue::Array(self.data()?.clone()));
    if let Some(inputs) = self.0.inputs.borrow().as_ref() {
      value.set_input_bindings(Some(inputs.copy_bookkeeping()));
    }
    Ok(value)
  }
}
