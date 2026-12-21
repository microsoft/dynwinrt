// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::{
  specification, storage, DynWin32, DynWin32CallResult, DynWin32Function, DynWin32Value,
};
use crate::js_numbers::{js_i64, js_u64};
use dynwinrt::win32::{descriptor::ParsedFunctionSpec, Direction, Type, Value};
use napi::{
  bindgen_prelude::{Either, FromNapiValue, Unknown},
  Env, JsValue, ValueType,
};

pub(super) struct Slot {
  typ: Type,
  nullable: bool,
}

pub(super) fn slots(spec: &ParsedFunctionSpec) -> Vec<Option<Slot>> {
  spec
    .plan_spec
    .parameters
    .iter()
    .enumerate()
    .filter(|(_, p)| p.direction != Direction::Out)
    .map(|(i, p)| {
      // Aggregate values and described pointees also lower to Pointer.
      (spec.plan_spec.parameter_aggregates[i].is_none()
        && spec.parameter_pointees[i].is_none()
        && !p.consumes_resource
        && p.resource_cleanup == dynwinrt::win32::Cleanup::None)
        .then_some(Slot {
          typ: p.typ,
          nullable: p.nullable,
        })
    })
    .collect()
}

enum Input<'a> {
  Wrapped(&'a DynWin32Value),
  Plain(DynWin32Value),
}

pub(super) fn invoke(
  env: Env,
  function: &DynWin32Function,
  args: &Unknown,
) -> napi::Result<DynWin32CallResult> {
  let inputs = specification::map_arguments(args, |index, item| {
    let kind = item.get_type()?;
    if kind == ValueType::Object && !item.is_typedarray()? {
      return <&DynWin32Value>::from_unknown(item).map(Input::Wrapped);
    }
    let Some(Some(slot)) = function.inputs.get(index) else {
      return Err(crate::winrt_error::throw_type_error(
        env,
        format!("argument {index}: expected a native DynWin32Value carrier"),
      ));
    };
    plain(slot, item, kind).map(Input::Plain).map_err(|e| {
      crate::winrt_error::throw_type_error(
        env,
        format!("argument {index}: expected {:?}: {}", slot.typ, e.reason),
      )
    })
  })?;
  function.invoke(
    env,
    inputs
      .iter()
      .map(|arg| match arg {
        Input::Wrapped(value) => *value,
        Input::Plain(value) => value,
      })
      .collect(),
  )
}

fn plain(slot: &Slot, item: Unknown, kind: ValueType) -> napi::Result<DynWin32Value> {
  use Type::*;
  use ValueType as Js;
  let invalid = || napi::Error::from_reason("incompatible input; use an explicit DynWin32Value");
  match (slot.typ, kind) {
    (Bool32, Js::Boolean) => Ok(DynWin32::bool32(bool::from_unknown(item)?)),
    (I64, Js::BigInt) => DynWin32::i64(item),
    (U64, Js::BigInt) => DynWin32::u64(item),
    (Handle, Js::BigInt | Js::Number) => {
      let bits = js_u64(Either::from_unknown(item)?, "handle")?;
      let bits = usize::try_from(bits)
        .map_err(|_| napi::Error::from_reason("handle exceeds pointer width"))?;
      Ok(DynWin32Value::new(Value::Handle(bits)))
    }
    (Handle, Js::Null | Js::Undefined) if slot.nullable => Ok(DynWin32Value::new(Value::Null)),
    (Pointer, Js::Object | Js::Null) => {
      super::pointer_value(storage::data_pointer(item, slot.nullable)?)
    }
    (typ, Js::Number) => {
      let n = f64::from_unknown(item)?;
      match typ {
        I8 => DynWin32::i8(n),
        U8 => DynWin32::u8(n),
        I16 => DynWin32::i16(n),
        U16 => DynWin32::u16(n),
        I32 => DynWin32::i32(n),
        U32 => DynWin32::u32(n),
        I64 => Ok(DynWin32Value::new(Value::I64(js_i64(Either::B(n), "i64")?))),
        U64 => Ok(DynWin32Value::new(Value::U64(js_u64(Either::B(n), "u64")?))),
        F32 => Ok(DynWin32::f32(n)),
        F64 => Ok(DynWin32::f64(n)),
        _ => Err(invalid()),
      }
    }
    _ => Err(invalid()),
  }
}
