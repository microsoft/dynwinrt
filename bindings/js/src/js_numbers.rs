// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use napi::bindgen_prelude::{BigInt, Either};

pub(crate) fn unsigned_size_number(value: f64, reason: &str) -> napi::Result<usize> {
  if !value.is_finite()
    || value < 0.0
    || value.fract() != 0.0
    || value > 9_007_199_254_740_991.0
    || value as u64 as usize as u64 != value as u64
  {
    return Err(napi::Error::from_reason(reason));
  }
  Ok(value as usize)
}

pub(crate) fn js_u64(value: Either<BigInt, f64>, context: &str) -> napi::Result<u64> {
  match value {
    Either::A(value) => {
      let (negative, value, lossless) = value.get_u64();
      if negative || !lossless {
        return Err(napi::Error::from_reason(format!(
          "{context}: bigint value must fit in an unsigned 64-bit integer",
        )));
      }
      Ok(value)
    }
    Either::B(value) => {
      if !value.is_finite()
        || value.fract() != 0.0
        || !(0.0..=9_007_199_254_740_991.0).contains(&value)
      {
        return Err(napi::Error::from_reason(format!(
          "{context}: number value must be a non-negative safe integer; use bigint for larger values",
        )));
      }
      Ok(value as u64)
    }
  }
}

pub(crate) fn js_i64(value: Either<BigInt, f64>, context: &str) -> napi::Result<i64> {
  match value {
    Either::A(value) => {
      let (value, lossless) = value.get_i64();
      if !lossless {
        return Err(napi::Error::from_reason(format!(
          "{context}: bigint value must fit in a signed 64-bit integer",
        )));
      }
      Ok(value)
    }
    Either::B(value) => {
      if !value.is_finite() || value.fract() != 0.0 || value.abs() > 9_007_199_254_740_991.0 {
        return Err(napi::Error::from_reason(format!(
          "{context}: number value must be a safe integer; use bigint for larger values",
        )));
      }
      Ok(value as i64)
    }
  }
}

pub(crate) fn js_i8(value: f64, context: &str) -> napi::Result<i8> {
  if !value.is_finite()
    || value.fract() != 0.0
    || value < f64::from(i8::MIN)
    || value > f64::from(i8::MAX)
  {
    return Err(napi::Error::from_reason(format!(
      "{context}: value must be an integer in the i8 range",
    )));
  }
  Ok(value as i8)
}

pub(crate) fn js_u8(value: f64, context: &str) -> napi::Result<u8> {
  if !value.is_finite() || value.fract() != 0.0 || !(0.0..=f64::from(u8::MAX)).contains(&value) {
    return Err(napi::Error::from_reason(format!(
      "{context}: value must be an integer in the u8 range",
    )));
  }
  Ok(value as u8)
}

pub(crate) fn js_i16(value: f64, context: &str) -> napi::Result<i16> {
  if !value.is_finite()
    || value.fract() != 0.0
    || value < f64::from(i16::MIN)
    || value > f64::from(i16::MAX)
  {
    return Err(napi::Error::from_reason(format!(
      "{context}: value must be an integer in the i16 range",
    )));
  }
  Ok(value as i16)
}

pub(crate) fn js_u16(value: f64, context: &str) -> napi::Result<u16> {
  if !value.is_finite() || value.fract() != 0.0 || !(0.0..=f64::from(u16::MAX)).contains(&value) {
    return Err(napi::Error::from_reason(format!(
      "{context}: value must be an integer in the u16 range",
    )));
  }
  Ok(value as u16)
}

pub(crate) fn js_i32(value: f64, context: &str) -> napi::Result<i32> {
  if !value.is_finite()
    || value.fract() != 0.0
    || value < f64::from(i32::MIN)
    || value > f64::from(i32::MAX)
  {
    return Err(napi::Error::from_reason(format!(
      "{context}: value must be an integer in the i32 range",
    )));
  }
  Ok(value as i32)
}

pub(crate) fn js_u32(value: f64, context: &str) -> napi::Result<u32> {
  if !value.is_finite() || value.fract() != 0.0 || !(0.0..=f64::from(u32::MAX)).contains(&value) {
    return Err(napi::Error::from_reason(format!(
      "{context}: value must be an integer in the u32 range",
    )));
  }
  Ok(value as u32)
}

pub(crate) fn js_f32(value: f64, context: &str) -> napi::Result<f32> {
  let converted = value as f32;
  if value.is_finite() && !converted.is_finite() {
    return Err(napi::Error::from_reason(format!(
      "{context}: finite value is outside the f32 range",
    )));
  }
  Ok(converted)
}

pub(crate) fn js_safe_i64(value: i64, context: &str) -> napi::Result<i64> {
  const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
  if !(-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&value) {
    return Err(napi::Error::from_reason(format!(
      "{context}: value is outside the JavaScript safe-integer range; use the bigint conversion instead",
    )));
  }

  Ok(value)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn unsigned_sizes_preserve_js_and_target_integer_bounds() {
    for value in [f64::NAN, f64::INFINITY, -1.0, 0.5, 9_007_199_254_740_992.0] {
      assert_eq!(
        unsigned_size_number(value, "size error")
          .unwrap_err()
          .reason,
        "size error"
      );
    }
    assert_eq!(unsigned_size_number(-0.0, "size error").unwrap(), 0);
    assert_eq!(
      unsigned_size_number(u32::MAX as f64, "size error").unwrap(),
      u32::MAX as usize
    );
    assert_eq!(
      unsigned_size_number(u32::MAX as f64 + 1.0, "size error").is_ok(),
      cfg!(target_pointer_width = "64"),
    );
  }

  #[test]
  fn strict_integer_helpers_reject_non_finite_fractional_and_out_of_range_values() {
    assert_eq!(js_i8(-128.0, "i8").unwrap(), i8::MIN);
    assert_eq!(js_i8(-0.0, "i8").unwrap(), 0);
    assert_eq!(js_i8(127.0, "i8").unwrap(), i8::MAX);
    for invalid in [
      -129.0,
      128.0,
      1.5,
      f64::NAN,
      f64::INFINITY,
      f64::NEG_INFINITY,
    ] {
      assert!(js_i8(invalid, "i8").is_err(), "i8 accepted {invalid}");
    }

    assert_eq!(js_u8(-0.0, "u8").unwrap(), 0);
    assert_eq!(js_u8(255.0, "u8").unwrap(), u8::MAX);
    for invalid in [-1.0, 256.0, 0.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
      assert!(js_u8(invalid, "u8").is_err(), "u8 accepted {invalid}");
    }

    assert_eq!(js_i16(-32768.0, "i16").unwrap(), i16::MIN);
    assert_eq!(js_i16(-0.0, "i16").unwrap(), 0);
    assert_eq!(js_i16(32767.0, "i16").unwrap(), i16::MAX);
    for invalid in [-32769.0, 32768.0, -0.25, f64::NAN, f64::INFINITY] {
      assert!(js_i16(invalid, "i16").is_err(), "i16 accepted {invalid}");
    }

    assert_eq!(js_u16(-0.0, "u16").unwrap(), 0);
    assert_eq!(js_u16(65535.0, "u16").unwrap(), u16::MAX);
    for invalid in [-1.0, 65536.0, 1.1, f64::NAN, f64::INFINITY] {
      assert!(js_u16(invalid, "u16").is_err(), "u16 accepted {invalid}");
    }

    assert_eq!(js_i32(f64::from(i32::MIN), "i32").unwrap(), i32::MIN);
    assert_eq!(js_i32(f64::from(i32::MAX), "i32").unwrap(), i32::MAX);
    for invalid in [
      f64::from(i32::MIN) - 1.0,
      f64::from(i32::MAX) + 1.0,
      1.5,
      f64::NAN,
      f64::INFINITY,
    ] {
      assert!(js_i32(invalid, "i32").is_err(), "i32 accepted {invalid}");
    }
  }

  #[test]
  fn strict_f32_rejects_finite_overflow_but_preserves_ieee_specials() {
    assert_eq!(js_f32(f64::from(f32::MAX), "f32").unwrap(), f32::MAX);
    assert_eq!(js_f32(f64::from(f32::MIN), "f32").unwrap(), f32::MIN);
    assert_eq!(js_f32(-0.0, "f32").unwrap().to_bits(), (-0.0_f32).to_bits());
    assert!(js_f32(f64::NAN, "f32").unwrap().is_nan());
    assert_eq!(js_f32(f64::INFINITY, "f32").unwrap(), f32::INFINITY);
    assert_eq!(js_f32(f64::NEG_INFINITY, "f32").unwrap(), f32::NEG_INFINITY);
    for overflow in [3.5e38, -3.5e38, 3.4028235677973366e38, f64::MAX, f64::MIN] {
      let error = js_f32(overflow, "f32").unwrap_err();
      assert!(error.reason.contains("f32 range"), "{error}");
    }
  }
}
