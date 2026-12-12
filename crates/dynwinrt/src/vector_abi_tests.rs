// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use crate::{MetadataTable, TypeHandle, WinRTValue};
use windows::Devices::Geolocation::BasicGeoposition;
use windows::Foundation::{Point, Rect, Size};
use windows::Graphics::{PointInt32, RectInt32};
use windows::UI::Input::{ManipulationDelta, ManipulationVelocities};
use windows_collections::{IMap, IVector, IVectorView};
use windows_core::HSTRING;

macro_rules! exercise_vector {
    ($native:ty, $element:expr, $item:expr, $values:expr) => {{
        let element = $element;
        assert_eq!(element.size_of(), size_of::<$native>());
        let values: [$native; 3] = $values;
        let object =
            create_vector_from_values(&[$item], &element, element.table().vector_iids(&element))
                .unwrap();
        let vector: IVector<$native> = object.cast().unwrap();
        let live: IVectorView<$native> = object.cast().unwrap();
        let snapshot = vector.GetView().unwrap();
        assert_eq!(vector.GetAt(0).unwrap(), values[0]);
        let mut index = u32::MAX;
        assert!(vector.IndexOf(values[0], &mut index).unwrap());
        assert_eq!(index, 0);
        vector.Append(values[1]).unwrap();
        vector.SetAt(0, values[2]).unwrap();
        vector.InsertAt(1, values[0]).unwrap();
        assert_eq!(live.GetAt(0).unwrap(), values[2]);
        assert_eq!(vector.GetAt(1).unwrap(), values[0]);
        assert_eq!(snapshot.GetAt(0).unwrap(), values[0]);
        assert!(live.IndexOf(values[0], &mut index).unwrap());
        assert_eq!(index, if values[2] == values[0] { 0 } else { 1 });
        assert!(snapshot.IndexOf(values[0], &mut index).unwrap());
        assert_eq!(index, 0);
        vector.ReplaceAll(&values).unwrap();
        let mut output = [values[2]; 4];
        assert_eq!(vector.GetMany(0, &mut output[..3]).unwrap(), 3);
        assert_eq!(&output[..3], &values);
        assert_eq!(output[3], values[2]);
        let iterator = vector.First().unwrap();
        vector.Clear().unwrap();
        assert_eq!(iterator.GetMany(&mut output[..3]).unwrap(), 3);
        assert_eq!(&output[..3], &values);
    }};
}

macro_rules! exercise_map {
    ($k_native:ty, $v_native:ty, $k_type:expr, $v_type:expr, $init_k:expr, $init_v:expr, $keys:expr, $vals:expr) => {{
        let k_type = $k_type;
        let v_type = $v_type;
        assert_eq!(k_type.size_of(), size_of::<$k_native>());
        assert_eq!(v_type.size_of(), size_of::<$v_native>());
        let keys: [$k_native; 3] = $keys;
        let vals: [$v_native; 3] = $vals;
        let object = crate::map::create_map_from_values(
            &[($init_k, $init_v)],
            &k_type,
            &v_type,
            k_type.table().map_iids(&k_type, &v_type),
        )
        .unwrap();
        let map: IMap<$k_native, $v_native> = object.cast().unwrap();
        assert_eq!(map.Size().unwrap(), 1);
        assert!(map.HasKey(keys[0]).unwrap());
        assert!(!map.HasKey(keys[1]).unwrap());
        assert_eq!(map.Lookup(keys[0]).unwrap(), vals[0]);
        assert_eq!(map.Lookup(keys[1]).unwrap_err().code(), E_BOUNDS);

        let initial_snapshot = map.GetView().unwrap();
        assert!(!map.Insert(keys[1], vals[1]).unwrap());
        assert_eq!(map.Size().unwrap(), 2);
        assert!(map.Insert(keys[0], vals[2]).unwrap());
        assert_eq!(map.Size().unwrap(), 2);
        assert_eq!(map.Lookup(keys[0]).unwrap(), vals[2]);
        assert_eq!(map.Lookup(keys[1]).unwrap(), vals[1]);

        // Snapshot remains isolated from later mutations.
        assert_eq!(initial_snapshot.Size().unwrap(), 1);
        assert_eq!(initial_snapshot.Lookup(keys[0]).unwrap(), vals[0]);
        assert!(!initial_snapshot.HasKey(keys[1]).unwrap());

        // Iteration yields IKeyValuePair<K, V> with exact keys & values in insertion order.
        let iterator = map.First().unwrap();
        assert!(iterator.HasCurrent().unwrap());
        let p0 = iterator.Current().unwrap();
        assert_eq!(p0.Key().unwrap(), keys[0]);
        assert_eq!(p0.Value().unwrap(), vals[2]);
        assert!(iterator.MoveNext().unwrap());
        let p1 = iterator.Current().unwrap();
        assert_eq!(p1.Key().unwrap(), keys[1]);
        assert_eq!(p1.Value().unwrap(), vals[1]);
        assert!(!iterator.MoveNext().unwrap());

        let snapshot2 = map.GetView().unwrap();
        map.Remove(keys[0]).unwrap();
        assert!(!map.HasKey(keys[0]).unwrap());
        assert_eq!(map.Remove(keys[0]).unwrap_err().code(), E_BOUNDS);
        assert_eq!(map.Size().unwrap(), 1);
        assert_eq!(map.Lookup(keys[1]).unwrap(), vals[1]);
        map.Clear().unwrap();
        assert_eq!(map.Size().unwrap(), 0);
        drop(map);
        drop(object);

        assert_eq!(snapshot2.Size().unwrap(), 2);
        assert!(snapshot2.HasKey(keys[0]).unwrap());
        assert_eq!(snapshot2.Lookup(keys[0]).unwrap(), vals[2]);
        assert_eq!(snapshot2.Lookup(keys[1]).unwrap(), vals[1]);
        let (mut first_half, mut second_half) = (None, None);
        snapshot2.Split(&mut first_half, &mut second_half).unwrap();
        assert!(first_half.is_none());
        assert!(second_half.is_none());
    }};
}

macro_rules! exercise_empty_raw {
    ($native:ty, $element:expr, $value:expr, $supported:expr) => {{
        let element = $element;
        assert_eq!(element.size_of(), size_of::<$native>());
        if $supported {
            let object = unsafe {
                create_value_vector(
                    Vec::new(),
                    element.size_of(),
                    element.table().vector_iids(&element),
                )
            };
            let vector: IVector<$native> = object.cast().unwrap();
            let live: IVectorView<$native> = object.cast().unwrap();
            let snapshot = vector.GetView().unwrap();
            let value: $native = $value;
            let mut index = 123;
            assert_eq!(
                vector.IndexOf(value, &mut index).unwrap_err().code(),
                E_NOTIMPL
            );
            assert_eq!(index, 123);
            for view in [live, snapshot] {
                assert_eq!(
                    view.IndexOf(value, &mut index).unwrap_err().code(),
                    E_NOTIMPL
                );
                assert_eq!(index, 123);
                let mut out = [value; 2];
                assert_eq!(view.GetMany(0, &mut out).unwrap(), 0);
                assert_eq!(out, [value; 2]);
            }
            assert_eq!(vector.Append(value).unwrap_err().code(), E_NOTIMPL);
            assert_eq!(vector.SetAt(0, value).unwrap_err().code(), E_BOUNDS);
            assert_eq!(vector.InsertAt(0, value).unwrap_err().code(), E_NOTIMPL);
            assert_eq!(vector.InsertAt(1, value).unwrap_err().code(), E_BOUNDS);
            assert_eq!(vector.ReplaceAll(&[value]).unwrap_err().code(), E_NOTIMPL);
            vector.ReplaceAll(&[]).unwrap();
            assert_eq!(vector.Size().unwrap(), 0);
            let mut out = [value; 2];
            assert_eq!(vector.GetMany(0, &mut out).unwrap(), 0);
            assert_eq!(out, [value; 2]);
            assert_eq!(vector.GetAt(0).unwrap_err().code(), E_BOUNDS);
            let iterator = vector.First().unwrap();
            assert!(!iterator.HasCurrent().unwrap());
            assert_eq!(iterator.GetMany(&mut out).unwrap(), 0);
            assert_eq!(out, [value; 2]);
            assert_eq!(iterator.Current().unwrap_err().code(), E_BOUNDS);
            vector.Clear().unwrap();
        } else {
            let result = std::panic::catch_unwind(|| unsafe {
                create_value_vector(
                    Vec::new(),
                    element.size_of(),
                    element.table().vector_iids(&element),
                )
            });
            assert!(result.is_err());
        }
    }};
}

fn pair(typ: &TypeHandle, x: i32, y: i32) -> WinRTValue {
    let mut value = typ.default_value();
    value.set_field(0, x);
    value.set_field(1, y);
    WinRTValue::Struct(value)
}

#[test]
fn typed_scalar_and_enum_vector_operations() {
    let table = MetadataTable::new();
    exercise_vector!(
        bool,
        table.bool_type(),
        WinRTValue::Bool(false),
        [false, true, false]
    );
    exercise_vector!(i8, table.i8_type(), WinRTValue::I32(-8), [-8, 7, -1]);
    exercise_vector!(u8, table.u8_type(), WinRTValue::I32(255), [255, 7, 1]);
    exercise_vector!(i16, table.i16_type(), WinRTValue::I16(-8), [-8, 7, -1]);
    exercise_vector!(u16, table.u16_type(), WinRTValue::U16(65535), [65535, 7, 1]);
    exercise_vector!(i32, table.i32_type(), WinRTValue::I32(-8), [-8, 7, -1]);
    exercise_vector!(
        i32,
        table.hresult(),
        WinRTValue::HResult(HRESULT(-8)),
        [-8, 7, -1]
    );
    exercise_vector!(
        u32,
        table.u32_type(),
        WinRTValue::U32(u32::MAX),
        [u32::MAX, 7, 1]
    );
    // i64/u64 work across all targets (WordFastPath on 64-bit, LibffiByValue on i686).
    exercise_vector!(
        i64,
        table.i64_type(),
        WinRTValue::I64(i64::MIN),
        [i64::MIN, i64::MAX, -1]
    );
    exercise_vector!(
        u64,
        table.u64_type(),
        WinRTValue::U64(u64::MAX),
        [u64::MAX, 7, 1]
    );
    // Top-level f32, f64, GUID work across all targets via LibffiByValue.
    exercise_vector!(
        f32,
        table.f32_type(),
        WinRTValue::F32(1.25),
        [1.25, -2.5, 42.0]
    );
    exercise_vector!(
        f64,
        table.f64_type(),
        WinRTValue::F64(1.25),
        [1.25, -2.5, 1e100]
    );
    let g1 = GUID::from_u128(0x11111111_2222_3333_4444_555555555555);
    let g2 = GUID::from_u128(0xaaaaaaaa_bbbb_cccc_dddd_eeeeeeeeeeee);
    let g3 = GUID::from_u128(0x01234567_89ab_cdef_0123_456789abcdef);
    exercise_vector!(GUID, table.guid_type(), WinRTValue::Guid(g1), [g1, g2, g3]);
    use windows_future::AsyncStatus;
    exercise_vector!(
        AsyncStatus,
        table.enum_type("Windows.Foundation.AsyncStatus", vec![]),
        WinRTValue::I32(1),
        [AsyncStatus(1), AsyncStatus(2), AsyncStatus(99)]
    );
}

#[test]
fn typed_floating_scalars_enforce_signed_zero_and_nan_equality() {
    let table = MetadataTable::new();
    // f32 vector & map
    let f32_t = table.f32_type();
    let v_obj = create_vector_from_values(
        &[WinRTValue::F32(0.0), WinRTValue::F32(f32::NAN)],
        &f32_t,
        table.vector_iids(&f32_t),
    )
    .unwrap();
    let v: IVector<f32> = v_obj.cast().unwrap();
    let mut idx = u32::MAX;
    assert!(v.IndexOf(-0.0f32, &mut idx).unwrap());
    assert_eq!(idx, 0);
    assert!(!v.IndexOf(f32::NAN, &mut idx).unwrap());
    assert_eq!(v.GetAt(0).unwrap().to_bits(), 0.0f32.to_bits());

    let m_obj = crate::map::create_map_from_values(
        &[
            (WinRTValue::F32(0.0), WinRTValue::I32(1)),
            (WinRTValue::F32(-0.0), WinRTValue::I32(2)),
            (WinRTValue::F32(f32::NAN), WinRTValue::I32(3)),
        ],
        &f32_t,
        &table.i32_type(),
        table.map_iids(&f32_t, &table.i32_type()),
    )
    .unwrap();
    let m: IMap<f32, i32> = m_obj.cast().unwrap();
    assert_eq!(m.Size().unwrap(), 2);
    assert_eq!(m.Lookup(-0.0f32).unwrap(), 2);
    assert_eq!(m.Lookup(0.0f32).unwrap(), 2);
    assert!(!m.HasKey(f32::NAN).unwrap());
    assert_eq!(
        m.First()
            .unwrap()
            .Current()
            .unwrap()
            .Key()
            .unwrap()
            .to_bits(),
        0.0f32.to_bits()
    );

    // f64 vector & map
    let f64_t = table.f64_type();
    let v_obj = create_vector_from_values(
        &[WinRTValue::F64(-0.0), WinRTValue::F64(f64::NAN)],
        &f64_t,
        table.vector_iids(&f64_t),
    )
    .unwrap();
    let v: IVector<f64> = v_obj.cast().unwrap();
    assert!(v.IndexOf(0.0f64, &mut idx).unwrap());
    assert_eq!(idx, 0);
    assert!(!v.IndexOf(f64::NAN, &mut idx).unwrap());
    assert_eq!(v.GetAt(0).unwrap().to_bits(), (-0.0f64).to_bits());

    let m_obj = crate::map::create_map_from_values(
        &[
            (WinRTValue::F64(-0.0), WinRTValue::I32(10)),
            (WinRTValue::F64(0.0), WinRTValue::I32(20)),
        ],
        &f64_t,
        &table.i32_type(),
        table.map_iids(&f64_t, &table.i32_type()),
    )
    .unwrap();
    let m: IMap<f64, i32> = m_obj.cast().unwrap();
    assert_eq!(m.Size().unwrap(), 1);
    assert_eq!(m.Lookup(0.0f64).unwrap(), 20);
    assert_eq!(
        m.First()
            .unwrap()
            .Current()
            .unwrap()
            .Key()
            .unwrap()
            .to_bits(),
        (-0.0f64).to_bits()
    );
}

#[test]
fn typed_point_size_and_integer_pair_work_on_every_target() {
    let table = MetadataTable::new();
    let color = table.struct_type("Windows.UI.Color", &vec![table.u8_type(); 4]);
    let mut data = color.default_value();
    for index in 0..4 {
        data.set_field(index, (index + 1) as u8);
    }
    exercise_vector!(
        windows::UI::Color,
        color,
        WinRTValue::Struct(data),
        [
            windows::UI::Color {
                A: 1,
                R: 2,
                G: 3,
                B: 4
            },
            windows::UI::Color {
                A: 5,
                R: 6,
                G: 7,
                B: 8
            },
            windows::UI::Color {
                A: 9,
                R: 10,
                G: 11,
                B: 12
            }
        ]
    );
    let point = table.struct_type(
        "Windows.Foundation.Point",
        &[table.f32_type(), table.f32_type()],
    );
    let size = table.struct_type(
        "Windows.Foundation.Size",
        &[table.f32_type(), table.f32_type()],
    );
    let point_int = table.struct_type(
        "Windows.Graphics.PointInt32",
        &[table.i32_type(), table.i32_type()],
    );
    let mut p_data = point.default_value();
    p_data.set_field(0, 1.0f32);
    p_data.set_field(1, 2.0f32);
    exercise_vector!(
        Point,
        point.clone(),
        WinRTValue::Struct(p_data),
        [
            Point { X: 1.0, Y: 2.0 },
            Point { X: 3.0, Y: 4.0 },
            Point { X: 5.0, Y: 6.0 }
        ]
    );
    let mut s_data = size.default_value();
    s_data.set_field(0, 1.0f32);
    s_data.set_field(1, 2.0f32);
    exercise_vector!(
        Size,
        size.clone(),
        WinRTValue::Struct(s_data),
        [
            Size {
                Width: 1.0,
                Height: 2.0
            },
            Size {
                Width: 3.0,
                Height: 4.0
            },
            Size {
                Width: 5.0,
                Height: 6.0
            }
        ]
    );
    exercise_vector!(
        PointInt32,
        point_int.clone(),
        pair(&point_int, 1, 2),
        [
            PointInt32 { X: 1, Y: 2 },
            PointInt32 { X: 3, Y: 4 },
            PointInt32 { X: 5, Y: 6 }
        ]
    );
}

fn point_value(typ: &TypeHandle, point: Point) -> WinRTValue {
    let mut value = typ.default_value();
    value.set_field(0, point.X);
    value.set_field(1, point.Y);
    WinRTValue::Struct(value)
}

#[test]
fn struct_equality_point_signed_zero_matches_all_views() {
    let table = MetadataTable::new();
    let typ = table.struct_type(
        "Windows.Foundation.Point",
        &[table.f32_type(), table.f32_type()],
    );
    for zero in [0.0f32, -0.0] {
        let stored = Point { X: zero, Y: 1.0 };
        let opposite = Point { X: -zero, Y: 1.0 };
        assert_eq!(stored, opposite);
        assert_ne!(stored.X.to_bits(), opposite.X.to_bits());
        let object =
            create_vector_from_values(&[point_value(&typ, stored)], &typ, table.vector_iids(&typ))
                .unwrap();
        let vector: IVector<Point> = object.cast().unwrap();
        let live: IVectorView<Point> = object.cast().unwrap();
        let snapshot = vector.GetView().unwrap();
        for (query, expected) in [
            (stored, true),
            (opposite, true),
            (Point { X: 2.0, Y: 1.0 }, false),
            (Point { X: zero, Y: 2.0 }, false),
        ] {
            let mut index = u32::MAX;
            assert_eq!(vector.IndexOf(query, &mut index).unwrap(), expected);
            assert_eq!(index, 0);
            for view in [&live, &snapshot] {
                index = u32::MAX;
                assert_eq!(view.IndexOf(query, &mut index).unwrap(), expected);
                assert_eq!(index, 0);
            }
        }
        assert_eq!(vector.GetAt(0).unwrap().X.to_bits(), zero.to_bits());
    }
}

#[test]
fn struct_equality_point_nan_never_matches_even_identical_bits() {
    let table = MetadataTable::new();
    let typ = table.struct_type(
        "Windows.Foundation.Point",
        &[table.f32_type(), table.f32_type()],
    );
    let nan = f32::from_bits(0x7fc0_0001);
    let other_nan = f32::from_bits(0x7fc0_0002);
    for (stored, other) in [
        (
            Point { X: nan, Y: 1.0 },
            Point {
                X: other_nan,
                Y: 1.0,
            },
        ),
        (
            Point { X: 1.0, Y: nan },
            Point {
                X: 1.0,
                Y: other_nan,
            },
        ),
    ] {
        assert_ne!(stored, stored);
        let object =
            create_vector_from_values(&[point_value(&typ, stored)], &typ, table.vector_iids(&typ))
                .unwrap();
        let vector: IVector<Point> = object.cast().unwrap();
        let live: IVectorView<Point> = object.cast().unwrap();
        let snapshot = vector.GetView().unwrap();
        for query in [stored, other] {
            let mut index = u32::MAX;
            assert!(!vector.IndexOf(query, &mut index).unwrap());
            assert_eq!(index, 0);
            for view in [&live, &snapshot] {
                assert!(!view.IndexOf(query, &mut index).unwrap());
                assert_eq!(index, 0);
            }
        }
        let output = vector.GetAt(0).unwrap();
        assert_eq!(output.X.to_bits(), stored.X.to_bits());
        assert_eq!(output.Y.to_bits(), stored.Y.to_bits());
    }
}

#[test]
fn struct_equality_survives_mutation_snapshots_and_metadata_drop() {
    let (object, weak) = {
        let table = MetadataTable::new();
        let typ = table.struct_type(
            "Windows.Foundation.Point",
            &[table.f32_type(), table.f32_type()],
        );
        (
            create_vector_from_values(&[], &typ, table.vector_iids(&typ)).unwrap(),
            std::sync::Arc::downgrade(&table),
        )
    };
    assert!(weak.upgrade().is_none());
    let vector: IVector<Point> = object.cast().unwrap();
    let live: IVectorView<Point> = object.cast().unwrap();
    let positive = Point { X: 0.0, Y: 1.0 };
    let negative = Point { X: -0.0, Y: 1.0 };
    let different = Point { X: 2.0, Y: 3.0 };
    let mut index = u32::MAX;
    vector.Append(positive).unwrap();
    assert!(vector.IndexOf(negative, &mut index).unwrap());
    assert!(live.IndexOf(negative, &mut index).unwrap());
    let snapshot = vector.GetView().unwrap();
    vector.SetAt(0, different).unwrap();
    assert!(!live.IndexOf(negative, &mut index).unwrap());
    assert!(snapshot.IndexOf(negative, &mut index).unwrap());
    vector.InsertAt(0, negative).unwrap();
    assert!(live.IndexOf(positive, &mut index).unwrap());
    assert_eq!(index, 0);
    assert_eq!(vector.GetAt(0).unwrap().X.to_bits(), (-0.0f32).to_bits());
    vector.ReplaceAll(&[different, positive]).unwrap();
    assert!(vector.IndexOf(negative, &mut index).unwrap());
    assert_eq!(index, 1);
    assert!(live.IndexOf(negative, &mut index).unwrap());
    assert_eq!(index, 1);
    vector.Clear().unwrap();
    drop(live);
    drop(vector);
    drop(object);
    assert!(snapshot.IndexOf(negative, &mut index).unwrap());
    assert_eq!(index, 0);
    assert_eq!(snapshot.GetAt(0).unwrap().X.to_bits(), 0);
}

#[test]
fn struct_equality_point_map_duplicate_constructor_agrees_with_mutators_and_snapshot() {
    use windows_collections::IMap;

    let positive = Point { X: 0.0, Y: 1.0 };
    let negative = Point { X: -0.0, Y: 1.0 };
    let different = Point { X: 2.0, Y: 3.0 };
    let (object, weak) = {
        let table = MetadataTable::new();
        let typ = table.struct_type(
            "Windows.Foundation.Point",
            &[table.f32_type(), table.f32_type()],
        );
        (
            crate::map::create_map_from_values(
                &[
                    (point_value(&typ, positive), WinRTValue::I32(5)),
                    (point_value(&typ, different), WinRTValue::I32(11)),
                    (point_value(&typ, negative), WinRTValue::I32(7)),
                ],
                &typ,
                &table.i32_type(),
                table.map_iids(&typ, &table.i32_type()),
            )
            .unwrap(),
            std::sync::Arc::downgrade(&table),
        )
    };
    assert!(weak.upgrade().is_none());
    let map: IMap<Point, i32> = object.cast().unwrap();
    assert_eq!(map.Size().unwrap(), 2);
    assert_eq!(map.Lookup(positive).unwrap(), 7);
    assert_eq!(map.Lookup(negative).unwrap(), 7);
    assert!(map.HasKey(negative).unwrap());
    assert!(!map.HasKey(Point { X: 1.0, Y: 1.0 }).unwrap());
    let snapshot = map.GetView().unwrap();
    let iterator = map.First().unwrap();
    for (expected_key, expected_value) in [(positive, 7), (different, 11)] {
        let pair = iterator.Current().unwrap();
        let key = pair.Key().unwrap();
        assert_eq!(key.X.to_bits(), expected_key.X.to_bits());
        assert_eq!(key.Y.to_bits(), expected_key.Y.to_bits());
        assert_eq!(pair.Value().unwrap(), expected_value);
        iterator.MoveNext().unwrap();
    }
    assert!(!iterator.HasCurrent().unwrap());
    drop(iterator);
    assert!(map.Insert(negative, 9).unwrap());
    assert_eq!(map.Size().unwrap(), 2);
    assert_eq!(map.Lookup(positive).unwrap(), 9);
    assert_eq!(map.Lookup(negative).unwrap(), 9);
    assert_eq!(
        map.First()
            .unwrap()
            .Current()
            .unwrap()
            .Key()
            .unwrap()
            .X
            .to_bits(),
        0
    );
    map.Remove(negative).unwrap();
    assert_eq!(map.Size().unwrap(), 1);
    assert!(!map.HasKey(positive).unwrap());
    assert_eq!(map.Lookup(different).unwrap(), 11);
    drop(map);
    drop(object);
    assert_eq!(snapshot.Size().unwrap(), 2);
    assert!(snapshot.HasKey(negative).unwrap());
    assert_eq!(snapshot.Lookup(negative).unwrap(), 7);
    assert_eq!(snapshot.Lookup(different).unwrap(), 11);
}

#[test]
fn struct_equality_point_nan_map_key_is_not_found() {
    use windows_collections::IMap;

    let table = MetadataTable::new();
    let typ = table.struct_type(
        "Windows.Foundation.Point",
        &[table.f32_type(), table.f32_type()],
    );
    let point = Point {
        X: f32::from_bits(0x7fc0_0001),
        Y: 1.0,
    };
    let object = crate::map::create_map_from_values(
        &[
            (point_value(&typ, point), WinRTValue::I32(7)),
            (point_value(&typ, point), WinRTValue::I32(9)),
        ],
        &typ,
        &table.i32_type(),
        table.map_iids(&typ, &table.i32_type()),
    )
    .unwrap();
    let map: IMap<Point, i32> = object.cast().unwrap();
    let snapshot = map.GetView().unwrap();
    assert_eq!(snapshot.Size().unwrap(), 2);
    assert!(!map.HasKey(point).unwrap());
    assert_eq!(map.Lookup(point).unwrap_err().code(), E_BOUNDS);
    assert_eq!(map.Remove(point).unwrap_err().code(), E_BOUNDS);
    assert!(!snapshot.HasKey(point).unwrap());
    assert_eq!(snapshot.Lookup(point).unwrap_err().code(), E_BOUNDS);
    assert_eq!(map.Size().unwrap(), 2);
    map.Clear().unwrap();
    assert_eq!(map.Size().unwrap(), 0);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn struct_equality_raw_constructor_preserves_packed_byte_comparison() {
    let table = MetadataTable::new();
    let typ = table.struct_type(
        "Windows.Foundation.Point",
        &[table.f32_type(), table.f32_type()],
    );
    for x in [0.0f32, f32::from_bits(0x7fc0_0001)] {
        let bytes = [x.to_ne_bytes(), 1.0f32.to_ne_bytes()].concat();
        let object = unsafe { create_value_vector(vec![bytes], 8, table.vector_iids(&typ)) };
        let vector: IVector<Point> = object.cast().unwrap();
        let mut index = u32::MAX;
        assert!(vector.IndexOf(Point { X: x, Y: 1.0 }, &mut index).unwrap());
        assert_eq!(index, 0);
        if x == 0.0 {
            assert!(
                !vector
                    .IndexOf(Point { X: -0.0, Y: 1.0 }, &mut index)
                    .unwrap()
            );
        }
    }
}

#[test]
fn typed_large_and_nested_pod_vectors_and_maps_work_on_every_target() {
    let table = MetadataTable::new();
    let rect_int = table.struct_type("Windows.Graphics.RectInt32", &vec![table.i32_type(); 4]);
    let mut ri = rect_int.default_value();
    ri.set_field(0, 1i32);
    ri.set_field(1, 2i32);
    ri.set_field(2, 3i32);
    ri.set_field(3, 4i32);
    let ri_vals = [
        RectInt32 {
            X: 1,
            Y: 2,
            Width: 3,
            Height: 4,
        },
        RectInt32 {
            X: 5,
            Y: 6,
            Width: 7,
            Height: 8,
        },
        RectInt32 {
            X: -9,
            Y: 10,
            Width: 11,
            Height: 12,
        },
    ];
    exercise_vector!(
        RectInt32,
        rect_int.clone(),
        WinRTValue::Struct(ri.clone()),
        ri_vals
    );
    exercise_map!(
        RectInt32,
        i32,
        rect_int.clone(),
        table.i32_type(),
        WinRTValue::Struct(ri.clone()),
        WinRTValue::I32(100),
        ri_vals,
        [100, 200, 300]
    );
    exercise_map!(
        i32,
        RectInt32,
        table.i32_type(),
        rect_int.clone(),
        WinRTValue::I32(1),
        WinRTValue::Struct(ri),
        [1, 2, 3],
        ri_vals
    );

    let rect = table.struct_type("Windows.Foundation.Rect", &vec![table.f32_type(); 4]);
    let mut r = rect.default_value();
    r.set_field(0, 1.0f32);
    r.set_field(1, 2.0f32);
    r.set_field(2, 3.0f32);
    r.set_field(3, 4.0f32);
    let r_vals = [
        Rect {
            X: 1.0,
            Y: 2.0,
            Width: 3.0,
            Height: 4.0,
        },
        Rect {
            X: 5.5,
            Y: 6.5,
            Width: 7.5,
            Height: 8.5,
        },
        Rect {
            X: -1.0,
            Y: 0.0,
            Width: 10.0,
            Height: 20.0,
        },
    ];
    exercise_vector!(Rect, rect.clone(), WinRTValue::Struct(r.clone()), r_vals);
    exercise_map!(
        Rect,
        i32,
        rect.clone(),
        table.i32_type(),
        WinRTValue::Struct(r.clone()),
        WinRTValue::I32(10),
        r_vals,
        [10, 20, 30]
    );

    let position = table.struct_type(
        "Windows.Devices.Geolocation.BasicGeoposition",
        &vec![table.f64_type(); 3],
    );
    let mut pos = position.default_value();
    pos.set_field(0, 1.25f64);
    pos.set_field(1, -2.5f64);
    pos.set_field(2, 300.0f64);
    let pos_vals = [
        BasicGeoposition {
            Latitude: 1.25,
            Longitude: -2.5,
            Altitude: 300.0,
        },
        BasicGeoposition {
            Latitude: 47.64,
            Longitude: -122.13,
            Altitude: 50.0,
        },
        BasicGeoposition {
            Latitude: -33.86,
            Longitude: 151.21,
            Altitude: 0.0,
        },
    ];
    exercise_vector!(
        BasicGeoposition,
        position.clone(),
        WinRTValue::Struct(pos.clone()),
        pos_vals
    );
    exercise_map!(
        BasicGeoposition,
        Rect,
        position.clone(),
        rect.clone(),
        WinRTValue::Struct(pos.clone()),
        WinRTValue::Struct(r.clone()),
        pos_vals,
        r_vals
    );
    exercise_map!(
        i32,
        BasicGeoposition,
        table.i32_type(),
        position.clone(),
        WinRTValue::I32(7),
        WinRTValue::Struct(pos),
        [7, 8, 9],
        pos_vals
    );

    let point = table.struct_type(
        "Windows.Foundation.Point",
        &[table.f32_type(), table.f32_type()],
    );
    let delta = table.struct_type(
        "Windows.UI.Input.ManipulationDelta",
        &[
            point.clone(),
            table.f32_type(),
            table.f32_type(),
            table.f32_type(),
        ],
    );
    let mut d = delta.default_value();
    let mut dp = point.default_value();
    dp.set_field(0, 1.0f32);
    dp.set_field(1, 2.0f32);
    d.set_field_struct(0, &dp);
    d.set_field(1, 3.0f32);
    d.set_field(2, 4.0f32);
    d.set_field(3, 5.0f32);
    let d_vals = [
        ManipulationDelta {
            Translation: Point { X: 1.0, Y: 2.0 },
            Scale: 3.0,
            Rotation: 4.0,
            Expansion: 5.0,
        },
        ManipulationDelta {
            Translation: Point { X: -1.5, Y: 2.5 },
            Scale: 1.25,
            Rotation: 90.0,
            Expansion: -0.5,
        },
        ManipulationDelta {
            Translation: Point { X: 0.0, Y: 0.0 },
            Scale: 1.0,
            Rotation: 0.0,
            Expansion: 0.0,
        },
    ];
    exercise_vector!(
        ManipulationDelta,
        delta.clone(),
        WinRTValue::Struct(d.clone()),
        d_vals
    );
    exercise_map!(
        ManipulationDelta,
        Rect,
        delta,
        rect,
        WinRTValue::Struct(d),
        WinRTValue::Struct(r),
        d_vals,
        r_vals
    );

    // Nested 4-float HFA (ManipulationVelocities: Point + f32 + f32 = 16 bytes)
    let velocities = table.struct_type(
        "Windows.UI.Input.ManipulationVelocities",
        &[point.clone(), table.f32_type(), table.f32_type()],
    );
    let mut vel = velocities.default_value();
    vel.set_field_struct(0, &dp);
    vel.set_field(1, 7.5f32);
    vel.set_field(2, -3.25f32);
    let vel_vals = [
        ManipulationVelocities {
            Linear: Point { X: 1.0, Y: 2.0 },
            Angular: 7.5,
            Expansion: -3.25,
        },
        ManipulationVelocities {
            Linear: Point { X: 3.0, Y: 4.0 },
            Angular: -1.0,
            Expansion: 0.5,
        },
        ManipulationVelocities {
            Linear: Point { X: 0.0, Y: 0.0 },
            Angular: 0.0,
            Expansion: 0.0,
        },
    ];
    exercise_vector!(
        ManipulationVelocities,
        velocities.clone(),
        WinRTValue::Struct(vel.clone()),
        vel_vals
    );
    exercise_map!(
        ManipulationVelocities,
        i32,
        velocities,
        table.i32_type(),
        WinRTValue::Struct(vel),
        WinRTValue::I32(11),
        vel_vals,
        [11, 22, 33]
    );
}

#[test]
fn typed_scalar_and_guid_maps_work_across_word_and_libffi_combinations() {
    let table = MetadataTable::new();
    let g1 = GUID::from_u128(0x11111111_2222_3333_4444_555555555555);
    let g2 = GUID::from_u128(0xaaaaaaaa_bbbb_cccc_dddd_eeeeeeeeeeee);
    let g3 = GUID::from_u128(0x01234567_89ab_cdef_0123_456789abcdef);

    // Word key x Libffi value (only IMap::Insert uses libffi closure)
    exercise_map!(
        i32,
        GUID,
        table.i32_type(),
        table.guid_type(),
        WinRTValue::I32(1),
        WinRTValue::Guid(g1),
        [1, 2, 3],
        [g1, g2, g3]
    );
    exercise_map!(
        i32,
        f32,
        table.i32_type(),
        table.f32_type(),
        WinRTValue::I32(1),
        WinRTValue::F32(1.5),
        [1, 2, 3],
        [1.5, -2.5, 3.75]
    );
    exercise_map!(
        i32,
        f64,
        table.i32_type(),
        table.f64_type(),
        WinRTValue::I32(1),
        WinRTValue::F64(1.5),
        [1, 2, 3],
        [1.5, -2.5, 1e40]
    );
    // i64/u64: Word on 64-bit, Libffi on i686!
    exercise_map!(
        i32,
        i64,
        table.i32_type(),
        table.i64_type(),
        WinRTValue::I32(1),
        WinRTValue::I64(i64::MIN),
        [1, 2, 3],
        [i64::MIN, 0, i64::MAX]
    );
    exercise_map!(
        i64,
        i32,
        table.i64_type(),
        table.i32_type(),
        WinRTValue::I64(i64::MIN),
        WinRTValue::I32(1),
        [i64::MIN, 42, i64::MAX],
        [1, 2, 3]
    );
    exercise_map!(
        u64,
        i32,
        table.u64_type(),
        table.i32_type(),
        WinRTValue::U64(u64::MAX),
        WinRTValue::I32(1),
        [u64::MAX, 42, 0],
        [1, 2, 3]
    );

    // Libffi key x Word value
    exercise_map!(
        GUID,
        i32,
        table.guid_type(),
        table.i32_type(),
        WinRTValue::Guid(g1),
        WinRTValue::I32(10),
        [g1, g2, g3],
        [10, 20, 30]
    );
    exercise_map!(
        f32,
        i32,
        table.f32_type(),
        table.i32_type(),
        WinRTValue::F32(1.25),
        WinRTValue::I32(10),
        [1.25, -2.5, 9.0],
        [10, 20, 30]
    );
    exercise_map!(
        f64,
        i32,
        table.f64_type(),
        table.i32_type(),
        WinRTValue::F64(1.25),
        WinRTValue::I32(10),
        [1.25, -2.5, 9.0],
        [10, 20, 30]
    );

    // Libffi key x Libffi value
    exercise_map!(
        GUID,
        f64,
        table.guid_type(),
        table.f64_type(),
        WinRTValue::Guid(g1),
        WinRTValue::F64(1.5),
        [g1, g2, g3],
        [1.5, -2.5, 3.25]
    );
}

#[test]
fn raw_value_vector_empty_only_preserves_legacy_indirect_contract() {
    let table = MetadataTable::new();
    let rect_int = table.struct_type("Windows.Graphics.RectInt32", &vec![table.i32_type(); 4]);
    exercise_empty_raw!(
        RectInt32,
        rect_int,
        RectInt32 {
            X: 1,
            Y: 2,
            Width: 3,
            Height: 4
        },
        cfg!(target_arch = "x86_64")
    );
    let point = table.struct_type(
        "Windows.Foundation.Point",
        &[table.f32_type(), table.f32_type()],
    );
    let delta = table.struct_type(
        "Windows.UI.Input.ManipulationDelta",
        &[point, table.f32_type(), table.f32_type(), table.f32_type()],
    );
    exercise_empty_raw!(
        ManipulationDelta,
        delta,
        ManipulationDelta {
            Translation: Point { X: 1.0, Y: 2.0 },
            Scale: 3.0,
            Rotation: 4.0,
            Expansion: 5.0
        },
        cfg!(any(target_arch = "x86_64", target_arch = "aarch64"))
    );
}

#[test]
fn observable_libffi_vector_retains_owner_across_final_release_in_callback() {
    use std::sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
    };
    crate::test_apartment::initialize_mta();
    let table = MetadataTable::new();
    let position = table.struct_type(
        "Windows.Devices.Geolocation.BasicGeoposition",
        &vec![table.f64_type(); 3],
    );
    let iids = table.vector_iids(&position);
    let p1 = BasicGeoposition {
        Latitude: 1.0,
        Longitude: 2.0,
        Altitude: 3.0,
    };
    let p2 = BasicGeoposition {
        Latitude: 4.0,
        Longitude: 5.0,
        Altitude: 6.0,
    };

    // Test every mutating entrypoint releasing the last caller reference inside VectorChanged.
    for op in 0..7 {
        let mut init = position.default_value();
        init.set_field(0, p1.Latitude);
        init.set_field(1, p1.Longitude);
        init.set_field(2, p1.Altitude);
        let obj = create_vector_from_values(&[WinRTValue::Struct(init)], &position, iids.clone())
            .unwrap();
        let vector: IVector<BasicGeoposition> = obj.cast().unwrap();
        let raw_vec = vector.as_raw();
        let mut obs_ptr = std::ptr::null_mut();
        unsafe {
            obj.query(&iids.observable_vector, &mut obs_ptr)
                .ok()
                .unwrap();
        }
        let obs = unsafe { IUnknown::from_raw(obs_ptr) };

        let holder: Arc<StdMutex<Option<(usize, usize)>>> = Arc::new(StdMutex::new(Some((
            obj.into_raw() as usize,
            vector.into_raw() as usize,
        ))));
        let callback_holder = holder.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let callback_calls = calls.clone();
        let handler = crate::delegate::create_delegate(
            iids.vector_changed_handler,
            vec![
                table.object(),
                table.interface(IID_IVECTOR_CHANGED_EVENT_ARGS),
            ],
            Box::new(move |_args| {
                callback_calls.fetch_add(1, Ordering::SeqCst);
                // Drop the caller's remaining strong references while inside VectorChanged.
                if let Some((a, b)) = callback_holder.lock().unwrap().take() {
                    unsafe {
                        drop(IUnknown::from_raw(a as *mut c_void));
                        drop(IUnknown::from_raw(b as *mut c_void));
                    }
                }
                S_OK
            }),
        );
        let obs_vtbl = unsafe { *(obs.as_raw() as *const *const ObservableVectorVtbl) };
        let mut token = 0i64;
        assert_eq!(
            unsafe { ((*obs_vtbl).add_vector_changed)(obs.as_raw(), handler.as_raw(), &mut token) },
            S_OK
        );
        drop(obs);

        // Execute mutation using a raw pointer so `holder` owns the last COM refs.
        let vec_ref: &IVector<BasicGeoposition> = unsafe { std::mem::transmute(&raw_vec) };
        match op {
            0 => vec_ref.Append(p2).unwrap(),
            1 => vec_ref.SetAt(0, p2).unwrap(),
            2 => vec_ref.InsertAt(0, p2).unwrap(),
            3 => vec_ref.RemoveAt(0).unwrap(),
            4 => vec_ref.RemoveAtEnd().unwrap(),
            5 => vec_ref.Clear().unwrap(),
            6 => vec_ref.ReplaceAll(&[p2]).unwrap(),
            _ => unreachable!(),
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(holder.lock().unwrap().is_none());
    }
}

#[test]
fn collection_entrypoints_reject_null_out_pointers_with_e_pointer() {
    let table = MetadataTable::new();
    let i32_t = table.i32_type();
    let v_iids = table.vector_iids(&i32_t);
    let v_obj = create_vector_from_values(&[WinRTValue::I32(1)], &i32_t, v_iids.clone()).unwrap();
    let mut vec_ptr = std::ptr::null_mut();
    unsafe { v_obj.query(&v_iids.vector, &mut vec_ptr) }
        .ok()
        .unwrap();
    let vec_vtbl = unsafe { &**(vec_ptr as *const *const VectorVtbl) };
    let mut u32_out = 0u32;
    let mut bool_out = false;
    assert_eq!(
        unsafe { (vec_vtbl.get_at)(vec_ptr, 0, std::ptr::null_mut()) },
        E_POINTER
    );
    assert_eq!(
        unsafe { (vec_vtbl.get_size)(vec_ptr, std::ptr::null_mut()) },
        E_POINTER
    );
    assert_eq!(
        unsafe { (vec_vtbl.get_view)(vec_ptr, std::ptr::null_mut()) },
        E_POINTER
    );
    assert_eq!(
        unsafe {
            (vec_vtbl.index_of)(
                vec_ptr,
                1 as *mut c_void,
                std::ptr::null_mut(),
                &mut bool_out,
            )
        },
        E_POINTER
    );
    assert_eq!(
        unsafe {
            (vec_vtbl.index_of)(
                vec_ptr,
                1 as *mut c_void,
                &mut u32_out,
                std::ptr::null_mut(),
            )
        },
        E_POINTER
    );
    assert_eq!(
        unsafe { (vec_vtbl.get_many)(vec_ptr, 0, 1, std::ptr::null_mut(), &mut u32_out) },
        E_POINTER
    );
    assert_eq!(
        unsafe { (vec_vtbl.get_many)(vec_ptr, 0, 0, std::ptr::null_mut(), std::ptr::null_mut()) },
        E_POINTER
    );
    assert_eq!(
        unsafe { (vec_vtbl.replace_all)(vec_ptr, 1, std::ptr::null()) },
        E_POINTER
    );
    let _ = unsafe { IUnknown::from_raw(vec_ptr) };

    let m_iids = table.map_iids(&i32_t, &i32_t);
    let m_obj = crate::map::create_map_from_values(
        &[(WinRTValue::I32(1), WinRTValue::I32(2))],
        &i32_t,
        &i32_t,
        m_iids.clone(),
    )
    .unwrap();
    let mut map_ptr = std::ptr::null_mut();
    unsafe { m_obj.query(&m_iids.map, &mut map_ptr) }
        .ok()
        .unwrap();
    let map_vtbl = unsafe { &**(map_ptr as *const *const crate::map::MapVtbl) };
    assert_eq!(
        unsafe { (map_vtbl.lookup)(map_ptr, 1 as *mut c_void, std::ptr::null_mut()) },
        E_POINTER
    );
    assert_eq!(
        unsafe { (map_vtbl.get_size)(map_ptr, std::ptr::null_mut()) },
        E_POINTER
    );
    assert_eq!(
        unsafe { (map_vtbl.has_key)(map_ptr, 1 as *mut c_void, std::ptr::null_mut()) },
        E_POINTER
    );
    assert_eq!(
        unsafe { (map_vtbl.get_view)(map_ptr, std::ptr::null_mut()) },
        E_POINTER
    );
    assert_eq!(
        unsafe {
            (map_vtbl.insert)(
                map_ptr,
                1 as *mut c_void,
                2 as *mut c_void,
                std::ptr::null_mut(),
            )
        },
        E_POINTER
    );
    let _ = unsafe { IUnknown::from_raw(map_ptr) };
}

#[test]
fn poisoned_mutex_drop_still_releases_contained_elements() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use windows::Foundation::IStringable;

    let table = MetadataTable::new();
    let typ = table.interface(IStringable::IID);
    let dropped = Arc::new(AtomicUsize::new(0));
    let input = tracked_value(&dropped);
    let v_obj = create_vector_from_values(&[input], &typ, table.vector_iids(&typ)).unwrap();
    // Poison SingleThreadedVector.items directly, then drop and verify cleanup runs.
    let raw = v_obj.as_raw() as *const SingleThreadedVector;
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = unsafe { (*raw).items.lock().unwrap() };
        panic!("intentional poison");
    }));
    assert!(unsafe { (*raw).items.is_poisoned() });
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    drop(v_obj);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[test]
fn typed_constructors_reject_mismatched_iids_before_publication() {
    let table = MetadataTable::new();
    let element = table.i32_type();
    let expected = table.vector_iids(&element);
    for field in 0..6 {
        let mut iids = expected.clone();
        let fields = [
            &mut iids.iterable,
            &mut iids.vector,
            &mut iids.vector_view,
            &mut iids.observable_vector,
            &mut iids.vector_changed_handler,
            &mut iids.iterator,
        ];
        *fields.into_iter().nth(field).unwrap() = GUID::zeroed();
        assert!(create_vector_from_values(&[], &element, iids).is_err());
    }
}

#[test]
fn raw_byte_constructor_checks_lengths_and_target_sizes() {
    let table = MetadataTable::new();
    for bytes in [vec![1], vec![1; 5]] {
        let result = std::panic::catch_unwind(|| unsafe {
            create_value_vector(vec![bytes], 4, table.vector_iids(&table.i32_type()))
        });
        assert!(result.is_err());
    }

    assert!(std::panic::catch_unwind(|| ElementSpec::raw_value(0, true)).is_err());
    if cfg!(any(target_arch = "x86", target_arch = "aarch64")) {
        assert!(std::panic::catch_unwind(|| ElementSpec::raw_value(16, true)).is_err());
    }
}

#[windows_core::implement(windows::Foundation::IStringable, windows::Foundation::IClosable)]
struct Tracked(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl windows::Foundation::IStringable_Impl for Tracked_Impl {
    fn ToString(&self) -> windows_core::Result<HSTRING> {
        Ok(HSTRING::from("retained"))
    }
}

impl windows::Foundation::IClosable_Impl for Tracked_Impl {
    fn Close(&self) -> windows_core::Result<()> {
        Ok(())
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn tracked_value(dropped: &std::sync::Arc<std::sync::atomic::AtomicUsize>) -> WinRTValue {
    let source: windows::Foundation::IClosable = Tracked(dropped.clone()).into();
    // This owns the real IClosable view; collection preparation must QI to IStringable.
    WinRTValue::object(unsafe { IUnknown::from_raw(source.into_raw()) })
}

#[test]
fn nonstruct_collection_comparison_preserves_content_and_identity() {
    use windows::Foundation::IStringable;
    use windows_collections::IMap;

    let table = MetadataTable::new();
    let strings = create_vector_from_values(
        &[WinRTValue::HString(HSTRING::from("same content"))],
        &table.hstring(),
        table.vector_iids(&table.hstring()),
    )
    .unwrap();
    let vector: IVector<HSTRING> = strings.cast().unwrap();
    let mut index = u32::MAX;
    assert!(
        vector
            .IndexOf(&HSTRING::from("same content"), &mut index)
            .unwrap()
    );
    assert_eq!(index, 0);
    assert!(
        !vector
            .IndexOf(&HSTRING::from("different"), &mut index)
            .unwrap()
    );

    let dropped = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let first: IStringable = Tracked(dropped.clone()).into();
    let other: IStringable = Tracked(dropped.clone()).into();
    assert_eq!(first.ToString().unwrap(), other.ToString().unwrap());
    let typ = table.interface(IStringable::IID);
    let value = WinRTValue::object(first.cast().unwrap());
    let object =
        create_vector_from_values(std::slice::from_ref(&value), &typ, table.vector_iids(&typ))
            .unwrap();
    let vector: IVector<IStringable> = object.cast().unwrap();
    assert!(vector.IndexOf(&first, &mut index).unwrap());
    assert_eq!(index, 0);
    assert!(!vector.IndexOf(&other, &mut index).unwrap());
    let mapping = crate::map::create_map_from_values(
        &[(value, WinRTValue::I32(7))],
        &typ,
        &table.i32_type(),
        table.map_iids(&typ, &table.i32_type()),
    )
    .unwrap();
    let map: IMap<IStringable, i32> = mapping.cast().unwrap();
    assert_eq!(map.Lookup(&first).unwrap(), 7);
    assert!(!map.HasKey(&other).unwrap());
    vector.Clear().unwrap();
    map.Clear().unwrap();
    drop(first);
    drop(other);
    assert_eq!(dropped.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[test]
fn typed_interface_preparation_adjusts_and_retains_the_expected_view() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use windows::Foundation::IStringable;
    let table = MetadataTable::new();
    let element = table.interface(IStringable::IID);
    let dropped = Arc::new(AtomicUsize::new(0));
    let input = tracked_value(&dropped);
    let object = create_vector_from_values(
        &[input.clone(), WinRTValue::Null],
        &element,
        table.vector_iids(&element),
    )
    .unwrap();
    let vector: IVector<IStringable> = object.cast().unwrap();
    let output = vector.GetAt(0).unwrap();
    drop(input);
    vector.Clear().unwrap();
    drop(vector);
    drop(object);
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    assert_eq!(output.ToString().unwrap(), HSTRING::from("retained"));
    drop(output);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[test]
fn failed_preparation_releases_earlier_vector_and_map_items() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use windows::Foundation::IStringable;
    let table = MetadataTable::new();
    let element = table.interface(IStringable::IID);
    let dropped = Arc::new(AtomicUsize::new(0));
    let input = tracked_value(&dropped);
    assert!(
        create_vector_from_values(
            &[input.clone(), WinRTValue::I32(2)],
            &element,
            table.vector_iids(&element)
        )
        .is_err()
    );
    let wrong = table.interface(windows::Devices::Geolocation::IGeopoint::IID);
    assert!(
        create_vector_from_values(
            std::slice::from_ref(&input),
            &wrong,
            table.vector_iids(&wrong)
        )
        .is_err()
    );
    assert!(
        create_vector_from_values(
            &[WinRTValue::RawPtr(std::ptr::null_mut())],
            &element,
            table.vector_iids(&element)
        )
        .is_err()
    );
    let key = table.hstring();
    assert!(
        crate::map::create_map_from_values(
            &[
                (WinRTValue::HString(HSTRING::from("first")), input.clone()),
                (WinRTValue::I32(2), input.clone())
            ],
            &key,
            &element,
            table.map_iids(&key, &element),
        )
        .is_err()
    );
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    drop(input);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[test]
fn typed_maps_preserve_hstring_and_interface_outputs() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use windows::Foundation::IStringable;
    use windows_collections::IMap;
    let table = MetadataTable::new();
    let key = table.hstring();
    let value = table.interface(IStringable::IID);
    let dropped = Arc::new(AtomicUsize::new(0));
    let input = tracked_value(&dropped);
    let object = crate::map::create_map_from_values(
        &[(WinRTValue::HString(HSTRING::from("key")), input.clone())],
        &key,
        &value,
        table.map_iids(&key, &value),
    )
    .unwrap();
    let map: IMap<HSTRING, IStringable> = object.cast().unwrap();
    drop(input);
    let view = map.GetView().unwrap();
    let pair = map.First().unwrap().Current().unwrap();
    let output = map.Lookup(windows_core::h!("key")).unwrap();
    assert!(map.HasKey(windows_core::h!("key")).unwrap());
    assert!(map.Insert(windows_core::h!("key"), &output).unwrap());
    map.Remove(windows_core::h!("key")).unwrap();
    assert!(!map.HasKey(windows_core::h!("key")).unwrap());
    drop(map);
    drop(object);
    assert_eq!(pair.Key().unwrap(), HSTRING::from("key"));
    assert_eq!(
        pair.Value().unwrap().ToString().unwrap(),
        HSTRING::from("retained")
    );
    assert_eq!(
        view.Lookup(windows_core::h!("key"))
            .unwrap()
            .ToString()
            .unwrap(),
        HSTRING::from("retained")
    );
    drop(view);
    drop(pair);
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    drop(output);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[test]
fn typed_maps_handle_struct_keys_and_values() {
    let table = MetadataTable::new();
    let point = table.struct_type(
        "Windows.Graphics.PointInt32",
        &[table.i32_type(), table.i32_type()],
    );
    let object = crate::map::create_map_from_values(
        &[(WinRTValue::I32(7), pair(&point, 1, 2))],
        &table.i32_type(),
        &point,
        table.map_iids(&table.i32_type(), &point),
    )
    .unwrap();
    let map: IMap<i32, PointInt32> = object.cast().unwrap();
    assert_eq!(map.Lookup(7).unwrap(), PointInt32 { X: 1, Y: 2 });
    assert!(!map.Insert(8, PointInt32 { X: 3, Y: 4 }).unwrap());
    let view = map.GetView().unwrap();
    assert_eq!(view.Lookup(8).unwrap(), PointInt32 { X: 3, Y: 4 });
    assert_eq!(
        map.First().unwrap().Current().unwrap().Value().unwrap(),
        PointInt32 { X: 1, Y: 2 }
    );
    let object = crate::map::create_map_from_values(
        &[(pair(&point, 1, 2), WinRTValue::I32(7))],
        &point,
        &table.i32_type(),
        table.map_iids(&point, &table.i32_type()),
    )
    .unwrap();
    let map: IMap<PointInt32, i32> = object.cast().unwrap();
    let key = PointInt32 { X: 1, Y: 2 };
    assert_eq!(map.Lookup(key).unwrap(), 7);
    assert!(map.HasKey(key).unwrap());
    assert!(map.Insert(key, 9).unwrap());
    assert_eq!(map.GetView().unwrap().Lookup(key).unwrap(), 9);
    assert_eq!(map.First().unwrap().Current().unwrap().Key().unwrap(), key);
    map.Remove(key).unwrap();
    assert!(!map.HasKey(key).unwrap());
}

#[test]
fn maps_support_all_pod_shapes_and_reject_invalid_iids_and_cross_table_handles() {
    let table = MetadataTable::new();
    let scalar = table.i32_type();
    let point = table.struct_type(
        "Windows.Foundation.Point",
        &[table.f32_type(), table.f32_type()],
    );
    let large = table.struct_type("Windows.Graphics.RectInt32", &vec![scalar.clone(); 4]);
    let odd = table.struct_type("Test.Odd", &vec![table.u8_type(); 3]);
    let with_guid = table.struct_type("Test.WithGuid", &[table.guid_type(), table.u8_type()]);
    for element in [point, large, odd, with_guid] {
        for (key, value) in [(&element, &scalar), (&scalar, &element)] {
            assert!(
                crate::map::create_map_from_values(&[], key, value, table.map_iids(key, value))
                    .is_ok()
            );
        }
    }
    let expected = table.map_iids(&scalar, &scalar);
    for field in 0..5 {
        let mut iids = expected.clone();
        let fields = [
            &mut iids.iterable,
            &mut iids.map,
            &mut iids.map_view,
            &mut iids.kvp,
            &mut iids.iterator,
        ];
        *fields.into_iter().nth(field).unwrap() = GUID::zeroed();
        assert!(crate::map::create_map_from_values(&[], &scalar, &scalar, iids).is_err());
    }
    let other_table = MetadataTable::new();
    assert!(
        crate::map::create_map_from_values(&[], &scalar, &other_table.i32_type(), expected)
            .is_err()
    );
}
