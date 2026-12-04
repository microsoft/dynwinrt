// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
#![cfg(windows)]

use std::process::Command;
use std::sync::mpsc;

use dynwinrt::{
    MetadataTable, PropertyValueData, PropertyValueUnboxResult, WinRTValue, box_ireference,
    box_property_value, copy_from_ibuffer, copy_to_ibuffer, ro_get_activation_factory_2,
    unbox_property_value,
};
use windows::Win32::Foundation::CO_E_NOTINITIALIZED;
use windows::Win32::System::Com::{
    APTTYPE, APTTYPE_MAINSTA, APTTYPE_MTA, APTTYPE_STA, APTTYPEQUALIFIER,
    APTTYPEQUALIFIER_IMPLICIT_MTA, CoGetApartmentType,
};
use windows::Win32::System::WinRT::{
    RO_INIT_MULTITHREADED, RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize,
};
use windows_core::h;

fn current_apartment() -> windows_core::Result<(APTTYPE, APTTYPEQUALIFIER)> {
    let mut apartment_type = APTTYPE::default();
    let mut qualifier = APTTYPEQUALIFIER::default();
    unsafe { CoGetApartmentType(&mut apartment_type, &mut qualifier) }?;
    Ok((apartment_type, qualifier))
}

fn assert_uninitialized() {
    let error = current_apartment().unwrap_err();
    assert_eq!(error.code(), CO_E_NOTINITIALIZED);
}

fn assert_implicit_mta() {
    let (apartment_type, qualifier) = current_apartment().expect("implicit MTA");
    assert_eq!(apartment_type, APTTYPE_MTA);
    assert_eq!(qualifier, APTTYPEQUALIFIER_IMPLICIT_MTA);
}

fn run_in_child(test_name: &str, env_key: &str) -> bool {
    if std::env::var(env_key).as_deref() == Ok("1") {
        return true;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test_name, "--nocapture"])
        .env(env_key, "1")
        .output()
        .expect("spawn isolated implicit MTA test child");
    assert!(
        output.status.success(),
        "{test_name} child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

#[test]
fn activation_factory_initializes_implicit_mta_and_allows_later_sta() {
    if !run_in_child(
        "activation_factory_initializes_implicit_mta_and_allows_later_sta",
        "DYNWINRT_IMPLICIT_MTA_ACTIVATION_CHILD",
    ) {
        return;
    }

    assert_uninitialized();
    let factory = ro_get_activation_factory_2(h!("Windows.Foundation.Uri")).unwrap();
    assert!(!factory.is_null_object());
    assert_implicit_mta();

    // Uninitialized worker threads immediately participate in the implicit MTA.
    std::thread::spawn(|| {
        assert_implicit_mta();
        let worker_factory = ro_get_activation_factory_2(h!("Windows.Foundation.Uri")).unwrap();
        assert!(!worker_factory.is_null_object());
    })
    .join()
    .unwrap();

    // The same thread can still enter STA without RPC_E_CHANGED_MODE.
    unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.unwrap();
    let (apt, _) = current_apartment().unwrap();
    assert!(apt == APTTYPE_STA || apt == APTTYPE_MAINSTA, "{apt:?}");
    let sta_factory = ro_get_activation_factory_2(h!("Windows.Foundation.Uri")).unwrap();
    assert!(!sta_factory.is_null_object());
    drop(sta_factory);
    unsafe { RoUninitialize() };
    assert_implicit_mta();
    drop(factory);
}

#[test]
fn explicit_mta_exit_preserves_worker_implicit_mta() {
    if !run_in_child(
        "explicit_mta_exit_preserves_worker_implicit_mta",
        "DYNWINRT_IMPLICIT_MTA_MIXED_CHILD",
    ) {
        return;
    }

    assert_uninitialized();
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.unwrap();

    let (ready_tx, ready_rx) = mpsc::channel();
    let (continue_tx, continue_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        // Rides Thread 1's MTA until ensure_winrt_apartment promotes it to the
        // process-wide CoIncrementMTAUsage cookie.
        let factory = ro_get_activation_factory_2(h!("Windows.Foundation.Uri")).unwrap();
        assert!(!factory.is_null_object());
        ready_tx.send(()).unwrap();
        continue_rx.recv().unwrap();
        assert_implicit_mta();
        let second = ro_get_activation_factory_2(h!("Windows.Foundation.Uri")).unwrap();
        assert!(!second.is_null_object());
        drop(second);
        drop(factory);
    });

    ready_rx.recv().unwrap();
    unsafe { RoUninitialize() };
    // Thread 1 can still enter STA after leaving its explicit MTA.
    unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.unwrap();
    let (apt, _) = current_apartment().unwrap();
    assert!(apt == APTTYPE_STA || apt == APTTYPE_MAINSTA, "{apt:?}");
    unsafe { RoUninitialize() };

    continue_tx.send(()).unwrap();
    worker.join().unwrap();
}

#[test]
fn explicit_apartment_callers_do_not_trigger_implicit_mta() {
    if !run_in_child(
        "explicit_apartment_callers_do_not_trigger_implicit_mta",
        "DYNWINRT_IMPLICIT_MTA_EXPLICIT_ONLY_CHILD",
    ) {
        return;
    }

    assert_uninitialized();
    let table = MetadataTable::new();
    for model in [RO_INIT_SINGLETHREADED, RO_INIT_MULTITHREADED] {
        unsafe { RoInitialize(model) }.unwrap();
        let factory = ro_get_activation_factory_2(h!("Windows.Foundation.Uri")).unwrap();
        assert!(!factory.is_null_object());
        drop(factory);
        let buffer = copy_to_ibuffer(b"explicit").unwrap();
        assert_eq!(copy_from_ibuffer(&buffer).unwrap(), b"explicit");
        drop(buffer);
        let i32_t = table.i32_type();
        let vector = dynwinrt::vector::create_vector_from_values(
            &[WinRTValue::I32(1)],
            &i32_t,
            table.vector_iids(&i32_t),
        )
        .unwrap();
        drop(vector);
        let hstring_t = table.hstring();
        let map = dynwinrt::map::create_map_from_values(
            &[(WinRTValue::HString(h!("k").clone()), WinRTValue::I32(2))],
            &hstring_t,
            &i32_t,
            table.map_iids(&hstring_t, &i32_t),
        )
        .unwrap();
        drop(map);
        let boxed = box_ireference(WinRTValue::I32(3), i32_t).unwrap();
        drop(boxed);
        unsafe { RoUninitialize() };
        assert_uninitialized();
    }
}

#[test]
fn ibuffer_lazily_initializes_implicit_mta() {
    if !run_in_child(
        "ibuffer_lazily_initializes_implicit_mta",
        "DYNWINRT_IMPLICIT_MTA_IBUFFER_CHILD",
    ) {
        return;
    }

    assert_uninitialized();
    let buffer = copy_to_ibuffer(b"hello").unwrap();
    assert_implicit_mta();
    assert_eq!(copy_from_ibuffer(&buffer).unwrap(), b"hello");
}

#[test]
fn property_value_lazily_initializes_implicit_mta() {
    if !run_in_child(
        "property_value_lazily_initializes_implicit_mta",
        "DYNWINRT_IMPLICIT_MTA_PROPERTY_VALUE_CHILD",
    ) {
        return;
    }

    assert_uninitialized();
    let boxed = box_property_value(&PropertyValueData::Int32(42)).unwrap();
    assert_implicit_mta();
    assert_eq!(
        unbox_property_value(&boxed).unwrap(),
        PropertyValueUnboxResult::Value(PropertyValueData::Int32(42))
    );
}

#[test]
fn value_from_activation_factory_lazily_initializes_implicit_mta() {
    if !run_in_child(
        "value_from_activation_factory_lazily_initializes_implicit_mta",
        "DYNWINRT_IMPLICIT_MTA_VALUE_FACTORY_CHILD",
    ) {
        return;
    }

    assert_uninitialized();
    let factory = WinRTValue::from_activation_factory(h!("Windows.Foundation.Uri")).unwrap();
    assert!(!factory.is_null_object());
    assert_implicit_mta();
}

#[test]
fn create_vector_lazily_initializes_implicit_mta() {
    if !run_in_child(
        "create_vector_lazily_initializes_implicit_mta",
        "DYNWINRT_IMPLICIT_MTA_VECTOR_CHILD",
    ) {
        return;
    }

    assert_uninitialized();
    let table = MetadataTable::new();
    let i32_t = table.i32_type();
    // Invalid input fails before initializing COM.
    assert!(
        dynwinrt::vector::create_vector_from_values(
            &[WinRTValue::HString(h!("bad").clone())],
            &i32_t,
            table.vector_iids(&i32_t),
        )
        .is_err()
    );
    assert_uninitialized();

    let vector = dynwinrt::vector::create_vector_from_values(
        &[WinRTValue::I32(1)],
        &i32_t,
        table.vector_iids(&i32_t),
    )
    .unwrap();
    assert_implicit_mta();
    drop(vector);
}

#[test]
fn create_map_lazily_initializes_implicit_mta() {
    if !run_in_child(
        "create_map_lazily_initializes_implicit_mta",
        "DYNWINRT_IMPLICIT_MTA_MAP_CHILD",
    ) {
        return;
    }

    assert_uninitialized();
    let table = MetadataTable::new();
    let hstring_t = table.hstring();
    let i32_t = table.i32_type();
    // Invalid input fails before initializing COM.
    assert!(
        dynwinrt::map::create_map_from_values(
            &[(WinRTValue::I32(1), WinRTValue::I32(2))],
            &hstring_t,
            &i32_t,
            table.map_iids(&hstring_t, &i32_t),
        )
        .is_err()
    );
    assert_uninitialized();

    let map = dynwinrt::map::create_map_from_values(
        &[(WinRTValue::HString(h!("k").clone()), WinRTValue::I32(2))],
        &hstring_t,
        &i32_t,
        table.map_iids(&hstring_t, &i32_t),
    )
    .unwrap();
    assert_implicit_mta();
    drop(map);
}

#[test]
fn box_ireference_lazily_initializes_implicit_mta() {
    if !run_in_child(
        "box_ireference_lazily_initializes_implicit_mta",
        "DYNWINRT_IMPLICIT_MTA_IREFERENCE_CHILD",
    ) {
        return;
    }

    assert_uninitialized();
    let table = MetadataTable::new();
    let i32_t = table.i32_type();
    // Null passthrough and type errors do not initialize COM.
    assert!(box_ireference(WinRTValue::Null, i32_t.clone()).is_ok());
    assert!(box_ireference(WinRTValue::HString(h!("bad").clone()), i32_t.clone()).is_err());
    assert_uninitialized();

    let boxed = box_ireference(WinRTValue::I32(7), i32_t).unwrap();
    assert!(!boxed.is_null_object());
    assert_implicit_mta();
    drop(boxed);
}
