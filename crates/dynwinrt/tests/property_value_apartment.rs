// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use dynwinrt::{
    MetadataTable, PropertyValueData, PropertyValueUnboxResult, WinRTValue, box_ireference,
    box_property_value, unbox_property_value,
};
use windows::Foundation::{IPropertyValue, IReference, Point, PropertyType};
use windows::Win32::Foundation::CO_E_NOTINITIALIZED;
use windows::Win32::System::Com::{APTTYPE, APTTYPEQUALIFIER, CoGetApartmentType};
use windows::Win32::System::WinRT::{
    RO_INIT_MULTITHREADED, RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize,
};
use windows_core::{HSTRING, Interface};

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

fn assert_uninitialized() {
    let mut apartment = APTTYPE::default();
    let mut qualifier = APTTYPEQUALIFIER::default();
    let error = unsafe { CoGetApartmentType(&mut apartment, &mut qualifier) }.unwrap_err();
    assert_eq!(error.code(), CO_E_NOTINITIALIZED);
}

// This executable must not share the unit tests' process-lifetime MTA.
#[test]
fn boxed_property_values_survive_complete_apartment_teardown() -> dynwinrt::Result<()> {
    assert_uninitialized();
    let table = MetadataTable::new();
    let point_type = table.struct_type(
        "Windows.Foundation.Point",
        &[table.f32_type(), table.f32_type()],
    );
    let custom_struct_type = table.struct_type("Test.ApartmentPair", &[table.i32_type()]);

    for model in [
        RO_INIT_MULTITHREADED,
        RO_INIT_MULTITHREADED,
        RO_INIT_SINGLETHREADED,
        RO_INIT_SINGLETHREADED,
        RO_INIT_MULTITHREADED,
    ] {
        {
            unsafe { RoInitialize(model) }?;
            let _apartment = Apartment;

            let samples = [
                PropertyValueData::UInt32(42),
                PropertyValueData::String("survives teardown".into()),
                PropertyValueData::Point(Point { X: 1.5, Y: -2.5 }),
                PropertyValueData::Int32Array(vec![1, -2, 3]),
                PropertyValueData::StringArray(vec!["a".into(), "b".into()]),
            ];
            for sample in samples {
                let boxed = box_property_value(&sample)?;
                let pv: IPropertyValue = boxed.as_object().unwrap().cast()?;
                assert_eq!(pv.Type()?, sample.property_type());
                assert_eq!(
                    unbox_property_value(&boxed)?,
                    PropertyValueUnboxResult::Value(sample)
                );
                drop(pv);
                drop(boxed);
            }

            // Built-in IReference<T> values use the same call-local PropertyValue factory.
            let ref_u32 = box_ireference(WinRTValue::U32(99), table.u32_type())?;
            let iref: IReference<u32> = ref_u32.as_object().unwrap().cast()?;
            assert_eq!(iref.Value()?, 99);
            assert_eq!(
                unbox_property_value(&ref_u32)?,
                PropertyValueUnboxResult::Value(PropertyValueData::UInt32(99))
            );
            drop(iref);
            drop(ref_u32);

            let ref_str =
                box_ireference(WinRTValue::HString(HSTRING::from("ref")), table.hstring())?;
            let iref_str: IReference<HSTRING> = ref_str.as_object().unwrap().cast()?;
            assert_eq!(iref_str.Value()?, "ref");
            drop(iref_str);
            drop(ref_str);

            let mut point_data = point_type.default_value();
            point_data.set_field(0, 3.0f32);
            point_data.set_field(1, 4.0f32);
            let ref_point = box_ireference(WinRTValue::Struct(point_data), point_type.clone())?;
            let iref_point: IReference<Point> = ref_point.as_object().unwrap().cast()?;
            assert_eq!(iref_point.Value()?, Point { X: 3.0, Y: 4.0 });
            drop(iref_point);
            drop(ref_point);

            // Custom structs remain DynamicReference and still implement IPropertyValue.
            let mut custom_data = custom_struct_type.default_value();
            custom_data.set_field(0, 7i32);
            let ref_custom =
                box_ireference(WinRTValue::Struct(custom_data), custom_struct_type.clone())?;
            let custom_pv: IPropertyValue = ref_custom.as_object().unwrap().cast()?;
            assert_eq!(custom_pv.Type()?, PropertyType::OtherType);
            drop(custom_pv);
            drop(ref_custom);
        }
        assert_uninitialized();
    }
    Ok(())
}
