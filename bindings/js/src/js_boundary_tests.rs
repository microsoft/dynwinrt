// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::value::ensure_progress_type_supported;

use super::*;

#[test]
fn native_class_tags_include_the_build_brand_and_actual_rust_class() {
  use napi::bindgen_prelude::{type_tag_from_ident, TypeTag};

  let value = DynWinRTValue::type_tag();
  assert_eq!(
    value,
    type_tag_from_ident(concat!(
      env!("DYNWINRT_NATIVE_CLASS_SALT"),
      "::jswinrt_rs::value::DynWinRTValue"
    ))
  );
  for other in [
    DynWinRTType::type_tag(),
    DynWinRTMethodSig::type_tag(),
    WinGUID::type_tag(),
    DynComType::type_tag(),
    DynComVariant::type_tag(),
  ] {
    assert_ne!(value, other);
  }
  assert_ne!(
    value,
    type_tag_from_ident("other-build::jswinrt_rs::value::DynWinRTValue")
  );
}

#[test]
fn hresult_arrays_use_the_i32_projection() {
  let array = DynWinRTArray::new(dynwinrt::ArrayData::from_values(
    TABLE.hresult(),
    &[dynwinrt::WinRTValue::HResult(windows::core::HRESULT(
      0x80004005u32 as i32,
    ))],
  ));

  assert_eq!(
    array.to_i32_vec().expect("HRESULT array conversion"),
    [0x80004005u32 as i32],
  );
}

#[test]
fn progress_type_validation_allows_structs_and_rejects_unsupported_shapes() {
  let progress = TABLE.struct_type("Test.JsStructProgress", &[TABLE.u64_type()]);
  assert!(ensure_progress_type_supported(&progress).is_ok());
  assert!(ensure_progress_type_supported(&TABLE.guid_type()).is_ok());

  let value_type = TABLE.u32_type();
  for unsupported in [
    TABLE.array_of_iunknown(),
    TABLE.generic(
      windows::core::GUID::from_u128(0x11111111_2222_3333_4444_555555555555),
      1,
    ),
    TABLE.out_value(&value_type),
    TABLE.array(&value_type),
  ] {
    assert!(ensure_progress_type_supported(&unsupported).is_err());
  }
}

#[test]
fn failed_explicit_bitmap_release_preserves_owner_for_retry() {
  dynwinrt::system_helpers::GdiObjectDeleter::resolve().unwrap();
  let bitmap = unsafe { windows::Win32::Graphics::Gdi::CreateBitmap(1, 1, 1, 1, None) };
  assert!(!bitmap.is_invalid());
  let pointer = bitmap.0;

  let mut value = DynWinRTValue::from_com_result(
    dynwinrt::WinRTValue::RawPtr(pointer),
    dynwinrt::com::PointerOutputKind::OwnedHandle(dynwinrt::com::OwnedHandleCleanup::DeleteObject),
  );
  com::DynComOwnedHandle::force_next_delete_object_failure_for_test();
  let error = value.release().unwrap_err();
  assert!(error.reason.contains("DeleteObject failed"));
  assert!(matches!(
    &*value.winrt(),
    dynwinrt::WinRTValue::RawPtr(raw) if *raw == pointer
  ));
  assert_eq!(
    value.pointer_provenance(),
    crate::com_value::PointerProvenance::OwnedHandleOutput(
      dynwinrt::com::OwnedHandleCleanup::DeleteObject
    )
  );

  value.release().unwrap();
  assert!(matches!(&*value.winrt(), dynwinrt::WinRTValue::Null));
  assert_eq!(
    value.pointer_provenance(),
    crate::com_value::PointerProvenance::None
  );
  assert!(!unsafe {
    windows::Win32::Graphics::Gdi::DeleteObject(windows::Win32::Graphics::Gdi::HGDIOBJ(pointer))
  }
  .as_bool());
}

#[test]
fn actual_delete_object_failure_preserves_generic_owner() {
  dynwinrt::system_helpers::GdiObjectDeleter::resolve().unwrap();
  let pointer = std::ptr::with_exposed_provenance_mut(1);
  let mut value = DynWinRTValue::from_com_result(
    dynwinrt::WinRTValue::RawPtr(pointer),
    dynwinrt::com::PointerOutputKind::OwnedHandle(dynwinrt::com::OwnedHandleCleanup::DeleteObject),
  );

  let error = value.release().unwrap_err();
  assert!(error.reason.contains("DeleteObject failed"));
  assert!(matches!(
    &*value.winrt(),
    dynwinrt::WinRTValue::RawPtr(raw) if *raw == pointer
  ));
  assert_eq!(
    value.pointer_provenance(),
    crate::com_value::PointerProvenance::OwnedHandleOutput(
      dynwinrt::com::OwnedHandleCleanup::DeleteObject
    )
  );

  let _ = value.replace_winrt(dynwinrt::WinRTValue::Null).unwrap();
  value.clear_pointer_provenance();
}

#[test]
fn guid_string_formatting_is_canonical_lowercase_across_surfaces() {
  let guid = WinGUID::parse("9E365E57-48B2-4160-956F-C7385120BBFC".to_string()).unwrap();
  let expected = "9e365e57-48b2-4160-956f-c7385120bbfc";
  assert_eq!(guid.to_string(), expected);
  assert_eq!(DynWinRTValue::guid(&guid).to_string(), expected);
  assert_eq!(crate::winrt_types::format_guid(&guid.0), expected);
}

#[test]
fn to_number_supports_floats_without_float_truncation_in_to_i64_or_to_bool() {
  let single = DynWinRTValue::f32(1.5).unwrap();
  let double = DynWinRTValue::f64(-2.25);
  assert_eq!(single.to_number().unwrap(), 1.5);
  assert_eq!(single.to_f64().unwrap(), 1.5);
  assert_eq!(double.to_number().unwrap(), -2.25);
  assert_eq!(double.to_f64().unwrap(), -2.25);
  assert!(DynWinRTValue::f32(f64::NAN)
    .unwrap()
    .to_number()
    .unwrap()
    .is_nan());
  assert!(DynWinRTValue::f64(f64::INFINITY)
    .to_number()
    .unwrap()
    .is_infinite());

  for float_val in [&single, &double] {
    assert!(float_val.to_i64().is_err());
    assert!(float_val.to_bool().is_err());
  }
}

#[test]
fn checked_winrt_value_rejects_classic_com_payloads_across_value_methods() {
  let bstr = DynWinRTValue::from_com_value(
    dynwinrt::com::Value::Bstr(dynwinrt::com::BstrValue::new("com-only")),
    dynwinrt::com::PointerOutputKind::None,
  );
  assert!(!bstr.is_null());
  assert_eq!(bstr.to_string(), "com-only");
  assert!(bstr.checked_winrt_value().is_err());
  let assert_rejected = |error: Option<napi::Error>| {
    assert!(error
      .expect("expected Classic COM payload rejection")
      .reason
      .contains("Classic COM payload"));
  };
  assert_rejected(bstr.to_number().err());
  assert_rejected(bstr.to_bool().err());
  assert_rejected(bstr.to_i64().err());
  assert_rejected(bstr.to_i64_bigint().err());
  assert_rejected(bstr.to_u64_bigint().err());
  assert_rejected(bstr.to_f64().err());
  assert_rejected(bstr.to_guid().err());
  assert_rejected(bstr.to_buffer_native().err());
  assert_rejected(bstr.as_raw().err());
  assert_rejected(bstr.identity_raw_native().err());
  assert_rejected(bstr.as_array().err());
  assert_rejected(bstr.as_struct().err());
  assert_rejected(bstr.get_enum_int().err());
  assert_rejected(bstr.get_enum_name().err());
  assert_rejected(bstr.cancel_native(false).err());
  assert_rejected(DynWinRTValue::box_reference_native(&bstr, &DynWinRTType::hstring()).err());
  assert_rejected(DynWinRTValue::create_xaml_application_native(&bstr, None).err());
}
