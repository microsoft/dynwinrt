// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Focused Core Rust microbenchmarks for dynwinrt hot paths.
//!
//! Groups:
//!   1. handle_bind      — `TypeHandle::method(slot)` rebinding cost
//!   2. fast_getters     — zero-alloc `call_getter_{i32,bool,hstring,object}`
//!   3. metadata_iid     — parameterized `TypeHandle::iid()` (`IVector<HSTRING>`)
//!   4. value_type_data  — 24-byte `BasicGeoposition` alloc + 3×set + drop
//!   5. property_value   — `CreateString`, `CreateInt32`, `CreateInspectable`
//!   6. uri_methods      — `Uri::CreateUri` and `Uri::Equals`
//!   7. geopoint         — `Geopoint::Create(BasicGeoposition)`
//!   8. win32_call_plan  — `win32::CallPlan::invoke(GetCurrentProcessId)`
//!
//! Every benchmark asserts exact WinRT/Win32 return values before its timing loop.
//!
//! Run:  cargo bench -p dynwinrt --bench core_micro

use std::sync::Arc;

use criterion::{Criterion, black_box, criterion_group, criterion_main};
use windows::Devices::Geolocation::{Geopoint, IGeopointFactory};
use windows::Foundation::{PropertyValue, Uri, WwwFormUrlDecoder};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::{GUID, HSTRING, Interface};

use dynwinrt::metadata_table::{IVECTOR, MetadataTable, TypeHandle};
use dynwinrt::{
    MethodSignature, PropertyValueData, PropertyValueUnboxResult, WinRTValue, unbox_property_value,
};

fn ensure_init() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.ok();
    });
}

struct UriApi {
    factory_iid: GUID,
    uri_iid: GUID,
    factory_type: TypeHandle,
    uri_type: TypeHandle,
}

fn setup_uri(table: &Arc<MetadataTable>) -> UriApi {
    let uri_iid = GUID::try_from("9e365e57-48b2-4160-956f-c7385120bbfc").unwrap();
    let factory_iid = GUID::try_from("44a9796f-723e-4fdf-a218-033e75b0c084").unwrap();
    let factory_type = table
        .register_interface("IUriRuntimeClassFactory", factory_iid)
        .add_method(
            "CreateUri",
            MethodSignature::new(table)
                .add_in(table.hstring())
                .add_out(table.interface(uri_iid)),
        ) // 6
        .add_method(
            "CreateWithRelativeUri",
            MethodSignature::new(table)
                .add_in(table.hstring())
                .add_in(table.hstring())
                .add_out(table.interface(uri_iid)),
        ); // 7

    let hstring_out = || MethodSignature::new(table).add_out(table.hstring());
    // Exact WinMD vtable order for Windows.Foundation.IUriRuntimeClass (slots 6..=22).
    let uri_type = table
        .register_interface("IUriRuntimeClass", uri_iid)
        .add_method("get_AbsoluteUri", hstring_out()) // 6
        .add_method("get_DisplayUri", hstring_out()) // 7
        .add_method("get_Domain", hstring_out()) // 8
        .add_method("get_Extension", hstring_out()) // 9
        .add_method("get_Fragment", hstring_out()) // 10
        .add_method("get_Host", hstring_out()) // 11
        .add_method("get_Password", hstring_out()) // 12
        .add_method("get_Path", hstring_out()) // 13
        .add_method("get_Query", hstring_out()) // 14
        .add_method(
            "get_QueryParsed",
            MethodSignature::new(table).add_out(table.object()),
        ) // 15
        .add_method("get_RawUri", hstring_out()) // 16
        .add_method("get_SchemeName", hstring_out()) // 17
        .add_method("get_UserName", hstring_out()) // 18
        .add_method(
            "get_Port",
            MethodSignature::new(table).add_out(table.i32_type()),
        ) // 19
        .add_method(
            "get_Suspicious",
            MethodSignature::new(table).add_out(table.bool_type()),
        ) // 20
        .add_method(
            "Equals",
            MethodSignature::new(table)
                .add_in(table.interface(uri_iid))
                .add_out(table.bool_type()),
        ) // 21
        .add_method(
            "CombineUri",
            MethodSignature::new(table)
                .add_in(table.hstring())
                .add_out(table.interface(uri_iid)),
        ); // 22

    UriApi {
        factory_iid,
        uri_iid,
        factory_type,
        uri_type,
    }
}

fn get_uri_factory(api: &UriApi) -> (WinRTValue, *mut std::ffi::c_void) {
    let factory =
        dynwinrt::ro_get_activation_factory_2(&HSTRING::from("Windows.Foundation.Uri")).unwrap();
    let casted = factory.cast(&api.factory_iid).unwrap();
    let raw = casted.as_object().unwrap().as_raw();
    (casted, raw)
}

fn create_uri(
    api: &UriApi,
    fac_raw: *mut std::ffi::c_void,
    url: &str,
) -> (WinRTValue, *mut std::ffi::c_void) {
    let create = api.factory_type.method(6).unwrap();
    let out = create
        .invoke(fac_raw, &[WinRTValue::HString(HSTRING::from(url))])
        .unwrap();
    let casted = out.into_iter().next().unwrap().cast(&api.uri_iid).unwrap();
    let raw = casted.as_object().unwrap().as_raw();
    (casted, raw)
}

fn setup_property_value_statics(table: &Arc<MetadataTable>) -> (GUID, TypeHandle) {
    let iid = GUID::try_from("629bdbc8-d932-4ff4-96b9-8d96c5c1e858").unwrap();
    let statics_type = table
        .register_interface("IPropertyValueStatics", iid)
        .add_method(
            "CreateEmpty",
            MethodSignature::new(table).add_out(table.object()),
        ) // 6
        .add_method(
            "CreateUInt8",
            MethodSignature::new(table)
                .add_in(table.u8_type())
                .add_out(table.object()),
        ) // 7
        .add_method(
            "CreateInt16",
            MethodSignature::new(table)
                .add_in(table.i16_type())
                .add_out(table.object()),
        ) // 8
        .add_method(
            "CreateUInt16",
            MethodSignature::new(table)
                .add_in(table.u16_type())
                .add_out(table.object()),
        ) // 9
        .add_method(
            "CreateInt32",
            MethodSignature::new(table)
                .add_in(table.i32_type())
                .add_out(table.object()),
        ) // 10
        .add_method(
            "CreateUInt32",
            MethodSignature::new(table)
                .add_in(table.u32_type())
                .add_out(table.object()),
        ) // 11
        .add_method(
            "CreateInt64",
            MethodSignature::new(table)
                .add_in(table.i64_type())
                .add_out(table.object()),
        ) // 12
        .add_method(
            "CreateUInt64",
            MethodSignature::new(table)
                .add_in(table.u64_type())
                .add_out(table.object()),
        ) // 13
        .add_method(
            "CreateSingle",
            MethodSignature::new(table)
                .add_in(table.f32_type())
                .add_out(table.object()),
        ) // 14
        .add_method(
            "CreateDouble",
            MethodSignature::new(table)
                .add_in(table.f64_type())
                .add_out(table.object()),
        ) // 15
        .add_method(
            "CreateChar16",
            MethodSignature::new(table)
                .add_in(table.u16_type())
                .add_out(table.object()),
        ) // 16
        .add_method(
            "CreateBoolean",
            MethodSignature::new(table)
                .add_in(table.bool_type())
                .add_out(table.object()),
        ) // 17
        .add_method(
            "CreateString",
            MethodSignature::new(table)
                .add_in(table.hstring())
                .add_out(table.object()),
        ) // 18
        .add_method(
            "CreateInspectable",
            MethodSignature::new(table)
                .add_in(table.object())
                .add_out(table.object()),
        ); // 19
    (iid, statics_type)
}

// ======================================================================
// 1. MethodHandle rebinding via iface.method(slot)
// ======================================================================

fn bench_handle_bind(c: &mut Criterion) {
    ensure_init();
    let table = MetadataTable::new();
    let uri_api = setup_uri(&table);
    let (_fac_owner, fac_raw) = get_uri_factory(&uri_api);
    let (_uri_owner, uri_raw) = create_uri(&uri_api, fac_raw, "https://example.com:8080/path?q=1");

    // Verify slots 19 (get_Port) and 22 (CombineUri) produce exact WinRT results.
    let port_handle = uri_api.uri_type.method(19).unwrap();
    assert_eq!(port_handle.vtable_index(), 19);
    assert_eq!(port_handle.call_getter_i32(uri_raw).unwrap(), 8080);

    let combine_handle = uri_api.uri_type.method(22).unwrap();
    assert_eq!(combine_handle.vtable_index(), 22);
    let combined_out = combine_handle
        .invoke(uri_raw, &[WinRTValue::HString(HSTRING::from("/sub"))])
        .unwrap();
    let combined_uri: Uri = combined_out[0].as_object().unwrap().cast().unwrap();
    assert_eq!(
        combined_uri.AbsoluteUri().unwrap(),
        "https://example.com:8080/sub"
    );

    let mut g = c.benchmark_group("handle_bind");
    g.bench_function("i_uri_method_slot_19_get_port", |b| {
        b.iter(|| black_box(uri_api.uri_type.method(black_box(19)).unwrap()));
    });
    g.bench_function("i_uri_method_slot_22_combine_uri", |b| {
        b.iter(|| black_box(uri_api.uri_type.method(black_box(22)).unwrap()));
    });
    g.finish();
}

// ======================================================================
// 2. Fast getters: call_getter_{i32,bool,hstring,object}
// ======================================================================

fn bench_fast_getters(c: &mut Criterion) {
    ensure_init();
    let table = MetadataTable::new();
    let uri_api = setup_uri(&table);
    let (_fac_owner, fac_raw) = get_uri_factory(&uri_api);
    let (_uri_owner, uri_raw) = create_uri(&uri_api, fac_raw, "https://example.com:8080/path?q=1");

    let get_port = uri_api.uri_type.method(19).unwrap();
    let get_suspicious = uri_api.uri_type.method(20).unwrap();
    let get_host = uri_api.uri_type.method(11).unwrap();
    let get_query_parsed = uri_api.uri_type.method(15).unwrap();

    assert_eq!(get_port.call_getter_i32(uri_raw).unwrap(), 8080);
    assert!(!get_suspicious.call_getter_bool(uri_raw).unwrap());
    assert_eq!(
        get_host.call_getter_hstring(uri_raw).unwrap(),
        "example.com"
    );
    {
        let qp_val = get_query_parsed.call_getter_object(uri_raw).unwrap();
        let decoder: WwwFormUrlDecoder = qp_val.as_object().unwrap().cast().unwrap();
        assert_eq!(
            decoder.GetFirstValueByName(&HSTRING::from("q")).unwrap(),
            "1"
        );
    }

    let mut g = c.benchmark_group("fast_getters");
    g.bench_function("call_getter_i32/get_Port", |b| {
        b.iter(|| black_box(get_port.call_getter_i32(uri_raw).unwrap()));
    });
    g.bench_function("call_getter_bool/get_Suspicious", |b| {
        b.iter(|| black_box(get_suspicious.call_getter_bool(uri_raw).unwrap()));
    });
    g.bench_function("call_getter_hstring/get_Host", |b| {
        b.iter(|| black_box(get_host.call_getter_hstring(uri_raw).unwrap()));
    });
    g.bench_function("call_getter_object/get_QueryParsed", |b| {
        b.iter(|| black_box(get_query_parsed.call_getter_object(uri_raw).unwrap()));
    });
    g.finish();
}

// ======================================================================
// 3. Parameterized TypeHandle::iid() (IVector<HSTRING>)
// ======================================================================

fn bench_metadata_iid(c: &mut Criterion) {
    let table = MetadataTable::new();
    let ivector_generic = table.generic(IVECTOR, 1);
    let ivector_hstring = table.parameterized(&ivector_generic, &[table.hstring()]);

    let expected_iid = <windows_collections::IVector<HSTRING> as Interface>::IID;
    assert_eq!(ivector_hstring.iid().unwrap(), expected_iid);

    let mut g = c.benchmark_group("metadata_iid");
    g.bench_function("ivector_hstring_iid", |b| {
        b.iter(|| black_box(ivector_hstring.iid().unwrap()));
    });
    g.finish();
}

// ======================================================================
// 4. ValueTypeData (24B BasicGeoposition alloc + 3×set + drop)
// ======================================================================

fn bench_value_type_data(c: &mut Criterion) {
    let table = MetadataTable::new();
    let f64_t = table.f64_type();
    let geo_type = table.struct_type(
        "Windows.Devices.Geolocation.BasicGeoposition",
        &[f64_t.clone(), f64_t.clone(), f64_t],
    );
    assert_eq!(geo_type.size_of(), 24);
    {
        let mut val = geo_type.default_value();
        val.set_field(0, 47.643f64);
        val.set_field(1, -122.131f64);
        val.set_field(2, 100.0f64);
        assert_eq!(val.get_field::<f64>(0), 47.643);
        assert_eq!(val.get_field::<f64>(1), -122.131);
        assert_eq!(val.get_field::<f64>(2), 100.0);
    }

    let mut g = c.benchmark_group("value_type_data");
    g.bench_function("basic_geoposition_24b_alloc_set3_drop", |b| {
        b.iter(|| {
            let mut val = geo_type.default_value();
            val.set_field(0, 47.643f64);
            val.set_field(1, -122.131f64);
            val.set_field(2, 100.0f64);
            black_box(val);
        });
    });
    g.finish();
}

// ======================================================================
// 5. PropertyValue::CreateString / CreateInt32 / CreateInspectable
// ======================================================================

fn bench_property_value(c: &mut Criterion) {
    ensure_init();
    let table = MetadataTable::new();
    let (pv_iid, pv_type) = setup_property_value_statics(&table);
    let pv_fac =
        dynwinrt::ro_get_activation_factory_2(&HSTRING::from("Windows.Foundation.PropertyValue"))
            .unwrap();
    let pv_casted = pv_fac.cast(&pv_iid).unwrap();
    let pv_raw = pv_casted.as_object().unwrap().as_raw();

    let create_string = pv_type.method(18).unwrap();
    let create_int32 = pv_type.method(10).unwrap();
    let create_inspectable = pv_type.method(19).unwrap();

    let str_arg = WinRTValue::HString(HSTRING::from("hello world"));
    let str_out = create_string.invoke(pv_raw, &[str_arg.clone()]).unwrap();
    assert_eq!(str_out.len(), 1);
    assert_eq!(
        unbox_property_value(&str_out[0]).unwrap(),
        PropertyValueUnboxResult::Value(PropertyValueData::String("hello world".into()))
    );

    let i32_out = create_int32.invoke(pv_raw, &[WinRTValue::I32(42)]).unwrap();
    assert_eq!(i32_out.len(), 1);
    assert_eq!(
        unbox_property_value(&i32_out[0]).unwrap(),
        PropertyValueUnboxResult::Value(PropertyValueData::Int32(42))
    );

    let dummy_obj = PropertyValue::CreateInt32(7).unwrap();
    let obj_arg = WinRTValue::query_interface(
        &dummy_obj.cast::<windows::core::IUnknown>().unwrap(),
        &windows::core::IInspectable::IID,
    )
    .unwrap();
    let obj_out = create_inspectable
        .invoke(pv_raw, &[obj_arg.clone()])
        .unwrap();
    assert_eq!(obj_out.len(), 1);
    assert_eq!(
        unbox_property_value(&obj_out[0]).unwrap(),
        PropertyValueUnboxResult::Value(PropertyValueData::Int32(7))
    );

    let mut g = c.benchmark_group("property_value");
    g.bench_function("create_string", |b| {
        b.iter(|| black_box(create_string.invoke(pv_raw, &[str_arg.clone()]).unwrap()));
    });
    g.bench_function("create_int32", |b| {
        b.iter(|| black_box(create_int32.invoke(pv_raw, &[WinRTValue::I32(42)]).unwrap()));
    });
    g.bench_function("create_inspectable", |b| {
        b.iter(|| {
            black_box(
                create_inspectable
                    .invoke(pv_raw, &[obj_arg.clone()])
                    .unwrap(),
            )
        });
    });
    g.finish();
}

// ======================================================================
// 6. Uri::CreateUri and Uri::Equals
// ======================================================================

fn bench_uri_methods(c: &mut Criterion) {
    ensure_init();
    let table = MetadataTable::new();
    let uri_api = setup_uri(&table);
    let (_fac_owner, fac_raw) = get_uri_factory(&uri_api);
    let create_uri_method = uri_api.factory_type.method(6).unwrap();
    let equals_method = uri_api.uri_type.method(21).unwrap();

    let url_arg = WinRTValue::HString(HSTRING::from("https://example.com:8080/path?q=1"));
    {
        let out = create_uri_method
            .invoke(fac_raw, &[url_arg.clone()])
            .unwrap();
        let created: Uri = out[0].as_object().unwrap().cast().unwrap();
        assert_eq!(created.Host().unwrap(), "example.com");
        assert_eq!(created.Port().unwrap(), 8080);
    }

    let (_uri1_owner, uri1_raw) =
        create_uri(&uri_api, fac_raw, "https://example.com:8080/path?q=1");
    let (uri2_val, _) = create_uri(&uri_api, fac_raw, "https://example.com:8080/path?q=1");
    let (uri_other_val, _) = create_uri(&uri_api, fac_raw, "https://other.example.com/");

    let eq_true = equals_method.invoke(uri1_raw, &[uri2_val.clone()]).unwrap();
    assert_eq!(eq_true.len(), 1);
    match &eq_true[0] {
        WinRTValue::Bool(actual) => assert!(*actual),
        other => panic!("expected Bool(true), got {other:?}"),
    }

    let eq_false = equals_method.invoke(uri1_raw, &[uri_other_val]).unwrap();
    assert_eq!(eq_false.len(), 1);
    match &eq_false[0] {
        WinRTValue::Bool(actual) => assert!(!*actual),
        other => panic!("expected Bool(false), got {other:?}"),
    }

    let mut g = c.benchmark_group("uri_methods");
    g.bench_function("create_uri", |b| {
        b.iter(|| {
            black_box(
                create_uri_method
                    .invoke(fac_raw, &[url_arg.clone()])
                    .unwrap(),
            )
        });
    });
    g.bench_function("equals", |b| {
        b.iter(|| black_box(equals_method.invoke(uri1_raw, &[uri2_val.clone()]).unwrap()));
    });
    g.finish();
}

// ======================================================================
// 7. Geopoint::Create
// ======================================================================

fn bench_geopoint(c: &mut Criterion) {
    ensure_init();
    let table = MetadataTable::new();
    let f64_t = table.f64_type();
    let geo_type = table.struct_type(
        "Windows.Devices.Geolocation.BasicGeoposition",
        &[f64_t.clone(), f64_t.clone(), f64_t],
    );
    let geo_factory_iid = IGeopointFactory::IID;
    let geo_factory_type = table
        .register_interface("IGeopointFactory", geo_factory_iid)
        .add_method(
            "Create",
            MethodSignature::new(&table)
                .add_in(geo_type.clone())
                .add_out(table.object()),
        );
    let geo_fac = dynwinrt::ro_get_activation_factory_2(&HSTRING::from(
        "Windows.Devices.Geolocation.Geopoint",
    ))
    .unwrap();
    let geo_fac_casted = geo_fac.cast(&geo_factory_iid).unwrap();
    let geo_fac_raw = geo_fac_casted.as_object().unwrap().as_raw();
    let geo_create = geo_factory_type.method(6).unwrap();

    {
        let mut val = geo_type.default_value();
        val.set_field(0, 47.643f64);
        val.set_field(1, -122.131f64);
        val.set_field(2, 100.0f64);
        let out = geo_create
            .invoke(geo_fac_raw, &[WinRTValue::Struct(val)])
            .unwrap();
        let gp: Geopoint = out[0].as_object().unwrap().cast().unwrap();
        let pos = gp.Position().unwrap();
        assert_eq!(pos.Latitude, 47.643);
        assert_eq!(pos.Longitude, -122.131);
        assert_eq!(pos.Altitude, 100.0);
    }

    let mut g = c.benchmark_group("geopoint");
    g.bench_function("create", |b| {
        b.iter(|| {
            let mut val = geo_type.default_value();
            val.set_field(0, 47.643f64);
            val.set_field(1, -122.131f64);
            val.set_field(2, 100.0f64);
            black_box(
                geo_create
                    .invoke(geo_fac_raw, &[WinRTValue::Struct(val)])
                    .unwrap(),
            );
        });
    });
    g.finish();
}

// ======================================================================
// 8. Flat Win32 CallPlan::invoke(GetCurrentProcessId)
// ======================================================================

#[cfg(not(all(windows, target_pointer_width = "32")))]
fn bench_win32_call_plan(c: &mut Criterion) {
    use dynwinrt::win32::{
        CallPlan, CallPlanSpec, CallingConvention, Cleanup, SuccessRule, Type, Value,
    };

    let plan = unsafe {
        CallPlan::new(CallPlanSpec {
            dll: "kernel32.dll".into(),
            entry_point: "GetCurrentProcessId".into(),
            parameters: vec![],
            return_type: Some(Type::U32),
            return_cleanup: Cleanup::None,
            success_rule: SuccessRule::Always,
            capture_last_error: false,
            calling_convention: CallingConvention::System,
            parameter_aggregates: vec![],
            return_aggregate: None,
        })
    }
    .unwrap();

    let expected_pid = std::process::id();
    let check = unsafe { plan.invoke(&[]) }.unwrap();
    assert!(check.succeeded);
    match check.return_value {
        Some(Value::U32(actual_pid)) => assert_eq!(actual_pid, expected_pid),
        other => panic!("expected Some(Value::U32({expected_pid})), got {other:?}"),
    }
    assert!(check.outputs.is_empty());

    let mut g = c.benchmark_group("win32_call_plan");
    g.bench_function("get_current_process_id", |b| {
        b.iter(|| black_box(unsafe { plan.invoke(&[]) }.unwrap()));
    });
    g.finish();
}

#[cfg(all(windows, target_pointer_width = "32"))]
fn bench_win32_call_plan(_c: &mut Criterion) {}

criterion_group!(
    benches,
    bench_handle_bind,
    bench_fast_getters,
    bench_metadata_iid,
    bench_value_type_data,
    bench_property_value,
    bench_uri_methods,
    bench_geopoint,
    bench_win32_call_plan,
);
criterion_main!(benches);
