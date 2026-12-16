// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::apartment_owners::{ApartmentOwner, Storage};
use crate::{com_input, js_numbers::*, utf16::JsHString, DynWinRTType, DynWinRTValue, WinGUID};
use napi::bindgen_prelude::{BigInt, Either};
use napi_derive::napi;
use std::{
  cell::{Cell, Ref, RefCell, RefMut},
  mem,
  rc::Rc,
};

native_class! {
  pub struct DynWinRTStruct(Storage<StructOwner>);
}

struct StructOwner {
  generation: Cell<Option<u64>>,
  data: RefCell<Option<dynwinrt::ValueTypeData>>,
  fields: RefCell<Vec<Option<com_input::InputBindings>>>,
}

impl ApartmentOwner for StructOwner {
  fn check(&self) -> napi::Result<()> {
    self
      .data
      .try_borrow_mut()
      .map_err(|_| napi::Error::from_reason("Active WinRT struct borrow"))?;
    for input in self.fields.borrow().iter().flatten() {
      input.ensure_owner()?;
    }
    Ok(())
  }
  fn release(&self) -> napi::Result<()> {
    let data = self.data.take();
    let fields = self.fields.take();
    drop((data, fields));
    Ok(())
  }
}

impl DynWinRTStruct {
  pub(crate) fn from_data(
    data: dynwinrt::ValueTypeData,
    inputs: Option<&com_input::InputBindings>,
  ) -> Self {
    let typ = data.type_handle().clone();
    let fields = (0..typ.field_count())
      .map(|index| inputs.map(|inputs| inputs.element_bookkeeping(index)))
      .collect();
    let owner = StructOwner {
      generation: Cell::new(None),
      data: RefCell::new(Some(data)),
      fields: RefCell::new(fields),
    };
    if !crate::apartment_owners::owns_references(&typ) {
      return Self(Storage::Inline(owner));
    }
    let result = Self(Storage::Tracked(Rc::new(owner)));
    result.enroll();
    result
  }

  fn enroll(&self) {
    if let (Storage::Tracked(owner), Some(generation)) =
      (&self.0, crate::initialization::apartment_generation())
    {
      if owner.generation.replace(Some(generation)) != Some(generation) {
        crate::apartment_owners::register(owner);
      }
    }
  }

  fn data(&self) -> napi::Result<Ref<'_, dynwinrt::ValueTypeData>> {
    Ref::filter_map(self.0.data.borrow(), Option::as_ref)
      .map_err(|_| napi::Error::from_reason("DynWinRtStruct has been released"))
  }

  fn data_mut(&mut self) -> napi::Result<RefMut<'_, dynwinrt::ValueTypeData>> {
    RefMut::filter_map(self.0.data.borrow_mut(), Option::as_mut)
      .map_err(|_| napi::Error::from_reason("DynWinRtStruct has been released"))
  }

  fn ensure_existing_com_apartment(&self) -> napi::Result<()> {
    for input in self.0.fields.borrow().iter().flatten() {
      if input.is_apartment_bound() {
        input.ensure_owner()?;
      }
    }
    Ok(())
  }

  fn checked_field_index(
    &self,
    index: f64,
    method: &str,
    expected: &str,
    accepts: impl Fn(dynwinrt::TypeKind) -> bool,
  ) -> napi::Result<usize> {
    self.ensure_existing_com_apartment()?;
    let data = self.data()?;
    let index = js_u32(index, method)? as usize;
    let handle = data.type_handle();
    if index >= handle.field_count() {
      return Err(napi::Error::from_reason(format!(
        "{method}: field index {index} is out of bounds for {} fields",
        handle.field_count(),
      )));
    }
    let actual = handle.field_type(index).underlying_kind();
    if !accepts(actual) {
      return Err(napi::Error::from_reason(format!(
        "{method}: field {index} has type {actual:?}, expected {expected}",
      )));
    }
    Ok(index)
  }
}

impl Drop for StructOwner {
  fn drop(&mut self) {
    if self.data.get_mut().is_some()
      && self
        .fields
        .get_mut()
        .iter()
        .flatten()
        .any(|input| input.is_apartment_bound() && !input.is_owner())
    {
      mem::forget(self.data.take());
    }
  }
}

#[napi]
impl DynWinRTStruct {
  /// Create a zero-initialized struct of the given type.
  #[napi]
  pub fn create(typ: &DynWinRTType) -> napi::Result<DynWinRTStruct> {
    if !matches!(typ.0.kind(), dynwinrt::TypeKind::Struct(_)) {
      return Err(napi::Error::from_reason(format!(
        "DynWinRtStruct.create requires a struct type, found {:?}",
        typ.0.kind(),
      )));
    }
    Ok(DynWinRTStruct::from_data(typ.0.default_value(), None))
  }

  #[napi]
  pub fn is_released(&self) -> bool {
    self.0.data.borrow().is_none()
  }

  #[napi]
  pub fn release(&mut self) -> napi::Result<()> {
    self.ensure_existing_com_apartment()?;
    self.0.release()
  }

  #[napi]
  pub fn get_i8(&self, index: f64) -> napi::Result<i32> {
    let index =
      self.checked_field_index(index, "getI8", "i8", |kind| kind == dynwinrt::TypeKind::I8)?;
    Ok(i32::from(self.data()?.get_field::<i8>(index)))
  }
  #[napi]
  pub fn set_i8(&mut self, index: f64, value: f64) -> napi::Result<()> {
    let index =
      self.checked_field_index(index, "setI8", "i8", |kind| kind == dynwinrt::TypeKind::I8)?;
    let value = js_i8(value, "setI8")?;
    self.data_mut()?.set_field(index, value);
    Ok(())
  }

  #[napi]
  pub fn get_u8(&self, index: f64) -> napi::Result<u32> {
    let index = self.checked_field_index(index, "getU8", "u8 or bool", |kind| {
      matches!(kind, dynwinrt::TypeKind::U8 | dynwinrt::TypeKind::Bool)
    })?;
    Ok(u32::from(self.data()?.get_field::<u8>(index)))
  }
  #[napi]
  pub fn set_u8(&mut self, index: f64, value: f64) -> napi::Result<()> {
    let index = self.checked_field_index(index, "setU8", "u8 or bool", |kind| {
      matches!(kind, dynwinrt::TypeKind::U8 | dynwinrt::TypeKind::Bool)
    })?;
    let value = js_u8(value, "setU8")?;
    self.data_mut()?.set_field(index, value);
    Ok(())
  }

  #[napi]
  pub fn get_i16(&self, index: f64) -> napi::Result<i32> {
    let index = self.checked_field_index(index, "getI16", "i16", |kind| {
      kind == dynwinrt::TypeKind::I16
    })?;
    Ok(i32::from(self.data()?.get_field::<i16>(index)))
  }
  #[napi]
  pub fn set_i16(&mut self, index: f64, value: f64) -> napi::Result<()> {
    let index = self.checked_field_index(index, "setI16", "i16", |kind| {
      kind == dynwinrt::TypeKind::I16
    })?;
    let value = js_i16(value, "setI16")?;
    self.data_mut()?.set_field(index, value);
    Ok(())
  }

  #[napi]
  pub fn get_u16(&self, index: f64) -> napi::Result<u32> {
    let index = self.checked_field_index(index, "getU16", "u16 or char16", |kind| {
      matches!(kind, dynwinrt::TypeKind::U16 | dynwinrt::TypeKind::Char16)
    })?;
    Ok(u32::from(self.data()?.get_field::<u16>(index)))
  }
  #[napi]
  pub fn set_u16(&mut self, index: f64, value: f64) -> napi::Result<()> {
    let index = self.checked_field_index(index, "setU16", "u16 or char16", |kind| {
      matches!(kind, dynwinrt::TypeKind::U16 | dynwinrt::TypeKind::Char16)
    })?;
    let value = js_u16(value, "setU16")?;
    self.data_mut()?.set_field(index, value);
    Ok(())
  }

  #[napi]
  pub fn get_i32(&self, index: f64) -> napi::Result<i32> {
    let index = self.checked_field_index(index, "getI32", "i32, enum, or HRESULT", |kind| {
      matches!(kind, dynwinrt::TypeKind::I32 | dynwinrt::TypeKind::HResult)
    })?;
    Ok(self.data()?.get_field::<i32>(index))
  }
  #[napi]
  pub fn set_i32(&mut self, index: f64, value: f64) -> napi::Result<()> {
    let index = self.checked_field_index(index, "setI32", "i32, enum, or HRESULT", |kind| {
      matches!(kind, dynwinrt::TypeKind::I32 | dynwinrt::TypeKind::HResult)
    })?;
    self.data_mut()?.set_field(index, js_i32(value, "setI32")?);
    Ok(())
  }

  #[napi]
  pub fn get_u32(&self, index: f64) -> napi::Result<u32> {
    let index = self.checked_field_index(index, "getU32", "u32", |kind| {
      kind == dynwinrt::TypeKind::U32
    })?;
    Ok(self.data()?.get_field::<u32>(index))
  }
  #[napi]
  pub fn set_u32(&mut self, index: f64, value: f64) -> napi::Result<()> {
    let index = self.checked_field_index(index, "setU32", "u32", |kind| {
      kind == dynwinrt::TypeKind::U32
    })?;
    self.data_mut()?.set_field(index, js_u32(value, "setU32")?);
    Ok(())
  }

  #[napi]
  pub fn get_f32(&self, index: f64) -> napi::Result<f64> {
    let index = self.checked_field_index(index, "getF32", "f32", |kind| {
      kind == dynwinrt::TypeKind::F32
    })?;
    Ok(f64::from(self.data()?.get_field::<f32>(index)))
  }
  #[napi]
  pub fn set_f32(&mut self, index: f64, value: f64) -> napi::Result<()> {
    let index = self.checked_field_index(index, "setF32", "f32", |kind| {
      kind == dynwinrt::TypeKind::F32
    })?;
    let converted = js_f32(value, "setF32")?;
    self.data_mut()?.set_field(index, converted);
    Ok(())
  }

  #[napi]
  pub fn get_f64(&self, index: f64) -> napi::Result<f64> {
    let index = self.checked_field_index(index, "getF64", "f64", |kind| {
      kind == dynwinrt::TypeKind::F64
    })?;
    Ok(self.data()?.get_field::<f64>(index))
  }
  #[napi]
  pub fn set_f64(&mut self, index: f64, value: f64) -> napi::Result<()> {
    let index = self.checked_field_index(index, "setF64", "f64", |kind| {
      kind == dynwinrt::TypeKind::F64
    })?;
    self.data_mut()?.set_field(index, value);
    Ok(())
  }

  #[napi]
  pub fn get_i64(&self, index: f64) -> napi::Result<BigInt> {
    let index = self.checked_field_index(index, "getI64", "i64", |kind| {
      kind == dynwinrt::TypeKind::I64
    })?;
    Ok(BigInt::from(self.data()?.get_field::<i64>(index)))
  }
  #[napi]
  pub fn set_i64(&mut self, index: f64, value: Either<BigInt, f64>) -> napi::Result<()> {
    let index = self.checked_field_index(index, "setI64", "i64", |kind| {
      kind == dynwinrt::TypeKind::I64
    })?;
    let n = js_i64(value, "setI64")?;
    self.data_mut()?.set_field(index, n);
    Ok(())
  }

  #[napi]
  pub fn get_u64(&self, index: f64) -> napi::Result<BigInt> {
    let index = self.checked_field_index(index, "getU64", "u64", |kind| {
      kind == dynwinrt::TypeKind::U64
    })?;
    Ok(BigInt::from(self.data()?.get_field::<u64>(index)))
  }
  #[napi]
  pub fn set_u64(&mut self, index: f64, value: Either<BigInt, f64>) -> napi::Result<()> {
    let index = self.checked_field_index(index, "setU64", "u64", |kind| {
      kind == dynwinrt::TypeKind::U64
    })?;
    let n = js_u64(value, "setU64")?;
    self.data_mut()?.set_field(index, n);
    Ok(())
  }

  // -- Non-blittable field access --

  #[napi(ts_return_type = "string")]
  pub fn get_hstring(&self, index: f64) -> napi::Result<JsHString> {
    let index = self.checked_field_index(index, "getHstring", "HSTRING", |kind| {
      kind == dynwinrt::TypeKind::HString
    })?;
    self
      .data()?
      .get_field_hstring(index)
      .map(JsHString)
      .map_err(|error| napi::Error::from_reason(error.message()))
  }

  #[napi]
  pub fn set_hstring(
    &mut self,
    index: f64,
    #[napi(ts_arg_type = "string")] value: JsHString,
  ) -> napi::Result<()> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let index = self.checked_field_index(index, "setHstring", "HSTRING", |kind| {
      kind == dynwinrt::TypeKind::HString
    })?;
    self
      .data_mut()?
      .set_field_hstring(index, value.0)
      .map_err(|error| napi::Error::from_reason(error.message()))?;
    self.enroll();
    Ok(())
  }

  #[napi]
  pub fn get_guid(&self, index: f64) -> napi::Result<WinGUID> {
    let index = self.checked_field_index(index, "getGuid", "GUID", |kind| {
      kind == dynwinrt::TypeKind::Guid
    })?;
    let guid = self.data()?.get_field::<windows::core::GUID>(index);
    Ok(WinGUID(guid))
  }

  #[napi]
  pub fn set_guid(&mut self, index: f64, value: &WinGUID) -> napi::Result<()> {
    let index = self.checked_field_index(index, "setGuid", "GUID", |kind| {
      kind == dynwinrt::TypeKind::Guid
    })?;
    self.data_mut()?.set_field(index, value.0);
    Ok(())
  }

  #[napi]
  pub fn get_struct(&self, index: f64) -> napi::Result<DynWinRTStruct> {
    let index = self.checked_field_index(index, "getStruct", "struct", |kind| {
      matches!(kind, dynwinrt::TypeKind::Struct(_))
    })?;
    Ok(DynWinRTStruct::from_data(
      self.data()?.get_field_struct(index),
      self.0.fields.borrow()[index].as_ref(),
    ))
  }

  #[napi]
  pub fn set_struct(&mut self, index: f64, value: &DynWinRTStruct) -> napi::Result<()> {
    let _call = crate::initialization::NativeCallGuard::enter();
    value.ensure_existing_com_apartment()?;
    let nested = value.data()?;
    let index = self.checked_field_index(index, "setStruct", "struct", |kind| {
      matches!(kind, dynwinrt::TypeKind::Struct(_))
    })?;
    let expected = self.data()?.type_handle().field_type(index).kind();
    let actual = nested.type_handle().kind();
    if expected != actual {
      return Err(napi::Error::from_reason(format!(
        "setStruct: field {index} requires {expected:?}, found {actual:?}",
      )));
    }
    let inputs = com_input::InputBindings::fields(&value.0.fields.borrow());
    self.data_mut()?.set_field_struct(index, &nested);
    if matches!(value.0, Storage::Tracked(_)) {
      self.enroll();
    }
    self.0.fields.borrow_mut()[index] = Some(inputs);
    Ok(())
  }

  #[napi]
  pub fn get_object(&self, index: f64) -> napi::Result<DynWinRTValue> {
    let index = self.checked_field_index(index, "getObject", "WinRT object", |kind| {
      kind.is_com_pointer()
    })?;
    match self
      .data()?
      .get_field_object(index)
      .map_err(|error| napi::Error::from_reason(error.message()))?
    {
      Some(object) => {
        let value = DynWinRTValue::new(dynwinrt::WinRTValue::object(object));
        if let Some(inputs) = &self.0.fields.borrow()[index] {
          value.set_input_bindings(Some(inputs.copy_bookkeeping()));
        }
        Ok(value)
      }
      None => Ok(DynWinRTValue::new(dynwinrt::WinRTValue::Null)),
    }
  }

  #[napi]
  pub fn set_object(&mut self, index: f64, value: &DynWinRTValue) -> napi::Result<()> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let is_null = value.checked_winrt_value()?.is_null_object();
    let index = self.checked_field_index(index, "setObject", "WinRT object", |kind| {
      kind.is_com_pointer()
    })?;
    let inputs = com_input::InputBindings::inherit(&[value]);
    let object = if is_null {
      None
    } else {
      Some(value.checked_as_object()?.ok_or_else(|| {
        napi::Error::from_reason("setObject requires a WinRT object or null value")
      })?)
    };
    self
      .data_mut()?
      .set_field_object(index, object.as_ref())
      .map_err(|error| napi::Error::from_reason(error.message()))?;
    if object.is_some() {
      self.enroll();
    }
    self.0.fields.borrow_mut()[index] = Some(inputs.element_bookkeeping(0));
    Ok(())
  }

  /// Wrap as DynWinRTValue::Struct for passing to call().
  #[napi]
  pub fn to_value(&self) -> napi::Result<DynWinRTValue> {
    self.ensure_existing_com_apartment()?;
    let value = DynWinRTValue::new(dynwinrt::WinRTValue::Struct(self.data()?.clone()));
    if value.has_input_bindings() {
      value.set_input_bindings(Some(com_input::InputBindings::fields(
        &self.0.fields.borrow(),
      )));
    }
    Ok(value)
  }
}
