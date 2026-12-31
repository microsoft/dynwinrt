// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::{
  specification, storage, DynWin32, DynWin32CallResult, DynWin32Function, DynWin32Value,
};
use crate::js_numbers::{js_i64, js_u64};
use dynwinrt::win32::{descriptor::ParsedFunctionSpec, Direction, Type, Value};
use napi::{
  bindgen_prelude::{BigInt, Either, FromNapiValue, Unknown},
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

pub(super) fn invoke_scalar<'env>(
  env: Env,
  function: &DynWin32Function,
  count: f64,
  first: Unknown<'env>,
  second: Unknown<'env>,
) -> napi::Result<Unknown<'env>> {
  function.validate_direct_scalar_plan(
    "invokeScalar",
    &[
      None,
      Some(Type::I32),
      Some(Type::U32),
      Some(Type::Bool32),
      Some(Type::I64),
      Some(Type::U64),
      Some(Type::Handle),
    ],
    "scalar, borrowed handle or void",
  )?;
  if count != function.inputs.len() as f64 {
    return Err(napi::Error::from_reason(
      "invokeScalar argument count does not match the Win32 plan",
    ));
  }
  let read = |index, slot: &Option<Slot>, item: Unknown| {
    let Some(slot) = slot else {
      return Err(napi::Error::from_reason(
        "invokeScalar expected a scalar input slot",
      ));
    };
    let kind = item.get_type()?;
    // Unlike generic invoke(), generated i64/u64 inputs require lossless BigInts.
    if slot.nullable
      || !matches!(
        (slot.typ, kind),
        (Type::I32 | Type::U32, ValueType::Number)
          | (Type::I64 | Type::U64, ValueType::BigInt)
          | (Type::Bool32, ValueType::Boolean)
      )
    {
      return Err(napi::Error::from_reason(format!(
        "invokeScalar argument {index}: expected a non-nullable scalar input matching {:?}",
        slot.typ
      )));
    }
    Ok(plain(slot, item, kind)?.value)
  };
  // Keep the short argument list on the stack; no JS carriers or native Vec.
  let result = match function.inputs.as_slice() {
    [] => function.dispatch_plan(env, &[]),
    [a] => function.dispatch_plan(env, &[read(0, a, first)?]),
    [a, b] => function.dispatch_plan(env, &[read(0, a, first)?, read(1, b, second)?]),
    _ => {
      return Err(napi::Error::from_reason(
        "invokeScalar accepts at most two scalar inputs",
      ))
    }
  }?;
  match result.return_value {
    None => super::to_unknown(env, ()),
    Some(Value::I32(v)) => super::to_unknown(env, v),
    Some(Value::U32(v)) => super::to_unknown(env, v),
    Some(Value::Bool(v)) => super::to_unknown(env, v),
    Some(Value::I64(v)) => super::to_unknown(env, BigInt::from(v)),
    Some(Value::U64(v)) => super::to_unknown(env, BigInt::from(v)),
    Some(Value::Handle(v)) => super::to_unknown(env, BigInt::from(v as u64)),
    other => Err(napi::Error::from_reason(format!(
      "invokeScalar received an unexpected result: {other:?}"
    ))),
  }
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
