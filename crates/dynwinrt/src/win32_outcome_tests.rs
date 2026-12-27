// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use std::cell::{Cell, RefCell};

#[derive(Debug, PartialEq, Eq)]
struct CleanupCall {
    kind: Cleanup,
    value: usize,
    succeeded: bool,
}

#[derive(Default)]
struct Observations {
    cleanup: Vec<CleanupCall>,
    locks: Vec<usize>,
    fail_return_allocation: bool,
    decoded_outputs: Vec<usize>,
    fail_decode: Option<ResultTarget>,
}

thread_local! {
    static OBSERVED: RefCell<Observations> = RefCell::default();
    static ALLOCATED: Cell<[usize; 2]> = const { Cell::new([0; 2]) };
    static DISPATCHES: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn record_cleanup(kind: Cleanup, value: usize, succeeded: bool) {
    OBSERVED.with(|observed| {
        observed.borrow_mut().cleanup.push(CleanupCall {
            kind,
            value,
            succeeded,
        });
    });
}

pub(super) fn record_call_lock(value: usize) {
    OBSERVED.with(|observed| observed.borrow_mut().locks.push(value));
}

pub(super) fn call_lock_order() -> Vec<usize> {
    OBSERVED.with(|observed| observed.borrow().locks.clone())
}

pub(super) fn record_output_decode(index: usize) {
    OBSERVED.with(|observed| observed.borrow_mut().decoded_outputs.push(index));
}

pub(super) fn check_result_decode(target: ResultTarget) -> Result<()> {
    if OBSERVED.with(|observed| {
        let mut observed = observed.borrow_mut();
        if observed.fail_decode == Some(target) {
            observed.fail_decode = None;
            true
        } else {
            false
        }
    }) {
        return Err(invalid_argument(
            "Injected native result conversion failure",
        ));
    }
    Ok(())
}

pub(super) fn fail_decode(target: ResultTarget) {
    OBSERVED.with(|observed| observed.borrow_mut().fail_decode = Some(target));
}

pub(super) fn decoded_outputs() -> Vec<usize> {
    OBSERVED.with(|observed| observed.borrow().decoded_outputs.clone())
}

pub(super) fn cleanup_count_for(value: usize) -> usize {
    OBSERVED.with(|observed| {
        observed
            .borrow()
            .cleanup
            .iter()
            .filter(|call| call.value == value)
            .count()
    })
}

pub(super) fn successful_cleanup_count_for(value: usize) -> usize {
    OBSERVED.with(|observed| {
        observed
            .borrow()
            .cleanup
            .iter()
            .filter(|call| call.value == value && call.succeeded)
            .count()
    })
}

pub(super) fn check_aggregate_return_allocation() -> Result<()> {
    if OBSERVED.with(|observed| std::mem::take(&mut observed.borrow_mut().fail_return_allocation)) {
        Err(out_of_memory(
            "native aggregate return (injected allocation failure)",
        ))
    } else {
        Ok(())
    }
}

pub(super) fn reset() {
    OBSERVED.with(|observed| *observed.borrow_mut() = Observations::default());
    ALLOCATED.set([0; 2]);
    DISPATCHES.set(0);
}

fn cleanups() -> Vec<CleanupCall> {
    OBSERVED.with(|observed| std::mem::take(&mut observed.borrow_mut().cleanup))
}

#[cfg(target_pointer_width = "64")]
fn com_factory_descriptor(
    dll: &str,
    entry: &str,
    iid: u128,
    mut parameters: Vec<Parameter>,
) -> (CallPlanSpec, CallContract) {
    let index = parameters.len();
    parameters.push(Parameter::output(Type::Pointer, Cleanup::None));
    let spec = CallPlanSpec {
        dll: dll.into(),
        entry_point: entry.into(),
        parameter_aggregates: vec![None; parameters.len()],
        parameters,
        return_type: Some(Type::I32),
        return_cleanup: Cleanup::None,
        success_rule: SuccessRule::HResultSucceeded,
        capture_last_error: false,
        calling_convention: CallingConvention::System,
        return_aggregate: None,
    };
    let mut contract = contract::resolve(&spec, &CallContract::default()).unwrap();
    let output = contract
        .results
        .iter_mut()
        .find(|r| r.target == ResultTarget::Parameter { index })
        .unwrap();
    output.on_success = ResultPolicy::delivered(ResultOwnership::OwnedCom {
        iid: iid.to_be_bytes(),
    });
    output.on_failure = ResultPolicy::Undefined {};
    (spec, contract)
}

#[test]
#[cfg(target_pointer_width = "64")]
fn owned_com_rejects_unaudited_exports_and_factory_descriptor_drift() {
    let (spec, contract) = com_factory_descriptor(
        "DWrite.dll",
        "DWriteCreateFactory",
        0xb859ee5a_d838_4b5b_a2e8_1adc7d93db48,
        vec![
            Parameter::input(Type::I32, false),
            Parameter::input(Type::Pointer, false),
        ],
    );
    assert!(unsafe { CallPlan::new(spec.clone()) }.is_err());
    let reject = |spec, contract| {
        let error = unsafe { CallPlan::new_with_contract(spec, contract) }.unwrap_err();
        assert!(
            error.message().contains("audited Win32 factory"),
            "{error:?}"
        );
    };
    let mut altered = spec.clone();
    altered.dll = "kernel32.dll".into();
    reject(altered, contract.clone());
    let mut altered = spec.clone();
    altered.dll = "kernel32.dll".into();
    altered.entry_point = "GetLastError".into();
    reject(altered, contract.clone());
    let mut altered = spec.clone();
    altered.parameters[1].nullable = true;
    reject(altered, contract.clone());
    let mut altered = spec.clone();
    altered.parameters[0].typ = Type::U32;
    reject(altered, contract.clone());
    let mut altered = spec.clone();
    altered.calling_convention = CallingConvention::Cdecl;
    reject(altered, contract.clone());
    let (other, forged) = com_factory_descriptor("ole32.dll", "CreateAntiMoniker", 1, vec![]);
    reject(other, forged);
    let mut forged = contract;
    let output = forged
        .results
        .iter_mut()
        .find(|r| r.target == ResultTarget::Parameter { index: 2 })
        .unwrap();
    output.on_success = ResultPolicy::delivered(ResultOwnership::OwnedCom {
        iid: 0xc40a00f2_b93a_4d80_ae8c_5a1c634f58e4_u128.to_be_bytes(),
    });
    reject(spec, forged);
}

#[test]
#[cfg(target_pointer_width = "64")]
fn refiid_factory_dispatches_private_guid_and_ignores_poison_on_failure() {
    use windows_core::GUID;
    const IID: u128 = 0xb859ee5a_d838_4b5b_a2e8_1adc7d93db48;
    unsafe extern "system" fn fail(kind: i32, iid: *const GUID, out: *mut *mut c_void) -> i32 {
        DISPATCHES.set(DISPATCHES.get() + 1);
        unsafe { *out = std::ptr::dangling_mut() };
        if kind == 0 && iid.is_aligned() && unsafe { iid.read() }.to_u128() == IID {
            0x80004005u32 as i32
        } else {
            0x80070057u32 as i32
        }
    }
    crate::test_apartment::initialize_mta();
    let (spec, contract) = com_factory_descriptor(
        "DWrite.dll",
        "DWriteCreateFactory",
        IID,
        vec![
            Parameter::input(Type::I32, false),
            Parameter::input(Type::Pointer, false),
        ],
    );
    let mut plan =
        Arc::try_unwrap(unsafe { CallPlan::new_with_contract(spec, contract) }.unwrap()).unwrap();
    let mut spoofed = GUID::zeroed();
    let args = [
        Value::I32(0),
        Value::Pointer(std::ptr::from_mut(&mut spoofed).cast()),
    ];
    let mut result = unsafe { plan.invoke(&args) }.unwrap();
    let factory = result.take_com_object(0).unwrap();
    assert!(!factory.factory_origin());
    assert!(factory.subsystem_retention().is_none());
    drop(factory);
    plan.function = fail as *const () as usize;
    reset();
    assert!(unsafe { plan.invoke(&[Value::I32(0), Value::Null]) }.is_err());
    assert_eq!(DISPATCHES.get(), 0);
    let mut result = unsafe { plan.invoke(&args) }.unwrap();
    assert_eq!(DISPATCHES.get(), 1);
    assert!(
        matches!(result.return_value, Some(Value::I32(status)) if status == 0x80004005u32 as i32)
    );
    assert!(matches!(result.outputs[..], [Value::Unavailable]));
    assert!(result.take_com_object(0).is_none());
    assert!(decoded_outputs().is_empty());
}

#[test]
#[cfg(target_pointer_width = "64")]
fn com_factory_transfers_once_and_unwinds_before_delivery() {
    use windows_core::{GUID, IUnknown, IUnknown_Vtbl, Interface};
    #[repr(C)]
    struct Tracked {
        vtable: &'static IUnknown_Vtbl,
        adds: Cell<u32>,
        releases: Cell<u32>,
    }
    unsafe extern "system" fn query(
        this: *mut c_void,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT {
        unsafe {
            if *iid != IUnknown::IID {
                *out = std::ptr::null_mut();
                return HRESULT(0x80004002u32 as i32);
            }
            add(this);
            *out = this;
        }
        HRESULT(0)
    }
    unsafe extern "system" fn add(this: *mut c_void) -> u32 {
        let obj = unsafe { &*this.cast::<Tracked>() };
        obj.adds.set(obj.adds.get() + 1);
        1 + obj.adds.get() - obj.releases.get()
    }
    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        let obj = unsafe { &*this.cast::<Tracked>() };
        obj.releases.set(obj.releases.get() + 1);
        1 + obj.adds.get() - obj.releases.get()
    }
    static VTABLE: IUnknown_Vtbl = IUnknown_Vtbl {
        QueryInterface: query,
        AddRef: add,
        Release: release,
    };
    thread_local! {
        static OBJECT: Tracked = const { Tracked { vtable: &VTABLE, adds: Cell::new(0), releases: Cell::new(0) } };
        static STATUS: Cell<i32> = const { Cell::new(1) };
    }
    unsafe extern "system" fn produce(out: *mut *mut c_void, next: *mut u32) -> i32 {
        let status = STATUS.get();
        unsafe {
            *out = match status {
                0 => std::ptr::null_mut(),
                1 => OBJECT.with(|obj| {
                    let ptr = std::ptr::from_ref(obj).cast_mut().cast();
                    add(ptr);
                    ptr
                }),
                _ => std::ptr::dangling_mut(),
            };
            *next = 42;
        }
        status
    }
    let counts = || OBJECT.with(|obj| (obj.adds.get(), obj.releases.get()));
    crate::test_apartment::initialize_mta();
    let plan = super::tests::fake_plan(
        produce as *const () as usize,
        vec![
            Parameter::output(Type::Pointer, Cleanup::None),
            Parameter::output(Type::U32, Cleanup::None),
        ],
        Some(Type::I32),
        vec![None; 2],
        None,
    );
    let mut plan =
        Arc::try_unwrap(policy(plan, SuccessRule::HResultSucceeded, Cleanup::None)).unwrap();
    let output = plan
        .contract
        .results
        .iter_mut()
        .find(|r| r.target == ResultTarget::Parameter { index: 0 })
        .unwrap();
    output.on_success = ResultPolicy::delivered(ResultOwnership::OwnedCom {
        iid: IUnknown::IID.to_u128().to_be_bytes(),
    });
    output.on_failure = ResultPolicy::Undefined {};
    plan.recompute_fast_flags();
    let mut result = unsafe { plan.invoke(&[]) }.unwrap();
    assert!(matches!(
        result.outputs[..],
        [Value::ComObject, Value::U32(42)]
    ));
    let object = result.take_com_object(0).unwrap();
    assert!(result.take_com_object(0).is_none());
    drop(result);
    assert_eq!(counts(), (1, 0));
    drop(object);
    assert_eq!(counts(), (1, 1));
    for index in [0, 1] {
        fail_decode(ResultTarget::Parameter { index });
        assert!(unsafe { plan.invoke(&[]) }.is_err());
        assert_eq!(counts(), (2 + index as u32, 2 + index as u32));
    }
    STATUS.set(0);
    let mut result = unsafe { plan.invoke(&[]) }.unwrap();
    assert!(matches!(result.outputs[0], Value::Null));
    assert!(result.take_com_object(0).is_none());
    reset();
    STATUS.set(0x80004005u32 as i32);
    let mut result = unsafe { plan.invoke(&[]) }.unwrap();
    assert!(!result.succeeded);
    assert!(matches!(result.outputs[0], Value::Unavailable));
    assert!(!decoded_outputs().contains(&0));
    assert!(result.take_com_object(0).is_none());
    assert_eq!(counts(), (3, 3));
}

#[test]
#[cfg(target_pointer_width = "64")]
fn media_foundation_com_factories_retain_until_last_view_drops() {
    use subsystem::{SubsystemKind::MediaFoundation, lease_count};
    use windows::Win32::Media::MediaFoundation::{IMFMediaType, IMFSample};
    use windows_core::{IUnknown, Interface};
    crate::test_apartment::initialize_mta();
    let bind = |entry, iid| {
        let (spec, contract) = com_factory_descriptor("mfplat.dll", entry, iid, vec![]);
        unsafe { CallPlan::new_with_contract(spec, contract) }.unwrap()
    };
    let sample = bind("MFCreateSample", IMFSample::IID.to_u128());
    let media_type = bind("MFCreateMediaType", IMFMediaType::IID.to_u128());
    assert!(unsafe { sample.invoke(&[]) }.is_err());
    let context = subsystem::initialize("mediaFoundation").unwrap();
    let sample = unsafe { sample.invoke(&[]) }
        .unwrap()
        .take_com_object(0)
        .unwrap();
    let media_type = unsafe { media_type.invoke(&[]) }
        .unwrap()
        .take_com_object(0)
        .unwrap();
    context.close().unwrap();
    assert_eq!(lease_count(MediaFoundation), 2);
    let queried = crate::com::query_interface(&sample, &IUnknown::IID).unwrap();
    let direct = crate::ComObject::query_interface(&media_type, &IUnknown::IID).unwrap();
    assert!(queried.factory_origin() && direct.factory_origin());
    let inherited = crate::ComObject::new(queried.as_unknown().clone())
        .with_subsystem_retention(queried.subsystem_retention());
    let alias = crate::com::query_interface(&inherited, &IUnknown::IID).unwrap();
    assert!(!alias.factory_origin());
    assert!(alias.subsystem_retention().is_some());
    drop((inherited, alias));
    let sample = crate::WinRTValue::Object(sample);
    let view = sample.cast(&IUnknown::IID).unwrap();
    drop(sample);
    assert_eq!(lease_count(MediaFoundation), 2);
    drop(view);
    drop(media_type);
    assert_eq!(lease_count(MediaFoundation), 2);
    drop(queried);
    assert_eq!(lease_count(MediaFoundation), 1);
    drop(direct);
    assert_eq!(lease_count(MediaFoundation), 0);
}

#[cfg(target_pointer_width = "64")]
fn policy(plan: Arc<CallPlan>, rule: SuccessRule, cleanup: Cleanup) -> Arc<CallPlan> {
    let mut plan = Arc::try_unwrap(plan).unwrap();
    plan.success_rule = rule;
    let spec = CallPlanSpec {
        dll: plan.dll.clone(),
        entry_point: plan.entry_point.clone(),
        parameters: plan
            .parameters
            .iter()
            .map(|parameter| parameter.spec)
            .collect(),
        return_type: plan.return_type,
        return_cleanup: cleanup,
        success_rule: rule,
        capture_last_error: plan.capture_last_error,
        calling_convention: plan.calling_convention,
        parameter_aggregates: plan.parameter_aggregates.clone(),
        return_aggregate: plan.return_aggregate.clone(),
    };
    plan.contract = contract::resolve(&spec, &CallContract::default()).unwrap();
    plan.legacy_surface = contract::LegacySurface::new(&spec, &CallContract::default());
    plan.recompute_fast_flags();
    Arc::new(plan)
}

#[test]
#[cfg(target_pointer_width = "64")]
fn every_success_rule_classifies_native_results_without_erasing_them() {
    extern "system" fn integer(value: i32) -> i32 {
        value
    }
    extern "system" fn pointer(value: *mut c_void) -> *mut c_void {
        value
    }
    for rule in [
        SuccessRule::Always,
        SuccessRule::ReturnZero,
        SuccessRule::ReturnNonZero,
        SuccessRule::HResultSucceeded,
        SuccessRule::SignedNonNegative,
    ] {
        let plan = policy(
            super::tests::fake_plan(
                integer as *const () as usize,
                vec![Parameter::input(Type::I32, false)],
                Some(Type::I32),
                vec![None],
                None,
            ),
            rule,
            Cleanup::None,
        );
        for input in [i32::MIN, -1, 0, 1, i32::MAX] {
            let result = unsafe { plan.invoke(&[Value::I32(input)]) }.unwrap();
            let expected = match rule {
                SuccessRule::Always => true,
                SuccessRule::ReturnZero => input == 0,
                SuccessRule::ReturnNonZero => input != 0,
                SuccessRule::HResultSucceeded | SuccessRule::SignedNonNegative => input >= 0,
                _ => unreachable!(),
            };
            assert_eq!(result.succeeded, expected, "{rule:?}, {input}");
            assert!(matches!(result.return_value, Some(Value::I32(value)) if value == input));
            assert!(result.outputs.is_empty());
            assert_eq!(result.last_error, None);
        }
    }
    let mut byte = 0u8;
    let valid = (&mut byte as *mut u8) as usize;
    for rule in [
        SuccessRule::Always,
        SuccessRule::ReturnZero,
        SuccessRule::ReturnNonZero,
        SuccessRule::ReturnNonNull,
        SuccessRule::ReturnValidHandle,
        SuccessRule::ReturnValidSocket,
    ] {
        let plan = policy(
            super::tests::fake_plan(
                pointer as *const () as usize,
                vec![Parameter::input(Type::Handle, true)],
                Some(Type::Handle),
                vec![None],
                None,
            ),
            rule,
            Cleanup::None,
        );
        for input in [0, valid, usize::MAX] {
            let result = unsafe { plan.invoke(&[Value::Handle(input)]) }.unwrap();
            let expected = match rule {
                SuccessRule::Always => true,
                SuccessRule::ReturnZero => input == 0,
                SuccessRule::ReturnNonZero | SuccessRule::ReturnNonNull => input != 0,
                SuccessRule::ReturnValidHandle => input != 0 && input != usize::MAX,
                SuccessRule::ReturnValidSocket => input != usize::MAX,
                _ => unreachable!(),
            };
            assert_eq!(result.succeeded, expected, "{rule:?}, {input}");
            assert!(matches!(result.return_value, Some(Value::Handle(value)) if value == input));
        }
    }
}

#[test]
#[cfg(target_pointer_width = "64")]
fn mixed_directions_keep_native_output_order_and_original_inputs() {
    extern "system" fn mix(
        input: i32,
        byte: *mut u8,
        wide: u64,
        narrow: *mut i16,
        floating: *mut f64,
        pointer: *mut *mut c_void,
    ) -> i32 {
        DISPATCHES.set(DISPATCHES.get() + 1);
        unsafe {
            if *byte != 0 || *floating != 0.0 {
                return E_INVALIDARG.0;
            }
            *byte = wide as u8;
            *narrow += input as i16;
            *floating = 6.25;
            *pointer = std::ptr::null_mut();
        }
        1
    }
    reset();
    let plan = policy(
        super::tests::fake_plan(
            mix as *const () as usize,
            vec![
                Parameter::input(Type::I32, false),
                Parameter::output(Type::U8, Cleanup::None),
                Parameter::input(Type::U64, false),
                Parameter::input_output(Type::I16, false, Cleanup::None),
                Parameter::output(Type::F64, Cleanup::None),
                Parameter::input_output(Type::Pointer, true, Cleanup::None),
            ],
            Some(Type::I32),
            vec![None; 6],
            None,
        ),
        SuccessRule::HResultSucceeded,
        Cleanup::None,
    );
    let mut anchor = 0u8;
    let pointer = (&mut anchor as *mut u8).cast();
    let inputs = [
        Value::I32(23),
        Value::U64(7),
        Value::I16(-12),
        Value::Pointer(pointer),
    ];
    let result = unsafe { plan.invoke(&inputs) }.unwrap();
    assert!(result.succeeded);
    assert_eq!((plan.input_count(), plan.output_count()), (4, 4));
    assert!(matches!(result.return_value, Some(Value::I32(1))));
    assert!(matches!(result.outputs.as_slice(), [
        Value::U8(7), Value::I16(11), Value::F64(value), Value::Pointer(pointer),
    ] if *value == 6.25 && pointer.is_null()));
    assert!(matches!(inputs[2], Value::I16(-12)));
    assert!(matches!(inputs[3], Value::Pointer(value) if value == pointer));
    assert!(unsafe { plan.invoke(&inputs[..3]) }.is_err());
    let mut wrong = inputs.clone();
    wrong[1] = Value::U32(7);
    assert!(unsafe { plan.invoke(&wrong) }.is_err());
    assert_eq!(DISPATCHES.get(), 1);
}

#[cfg(target_pointer_width = "64")]
extern "system" fn allocate_outputs(
    first: *mut *mut c_void,
    scalar: *mut u32,
    status: i32,
    last: *mut *mut c_void,
) -> i32 {
    use windows::Win32::System::Com::{CoTaskMemAlloc, CoTaskMemFree};
    unsafe {
        if !(*first).is_null() || !(*last).is_null() || *scalar != 0 {
            return E_INVALIDARG.0;
        }
        let a = CoTaskMemAlloc(16);
        let b = CoTaskMemAlloc(16);
        if a.is_null() || b.is_null() {
            CoTaskMemFree(Some(a));
            CoTaskMemFree(Some(b));
            return 0x8007000eu32 as i32;
        }
        a.cast::<u32>().write(0x1122_3344);
        b.cast::<u32>().write(0x5566_7788);
        *first = a;
        *last = b;
        *scalar = 7;
        ALLOCATED.set([a as usize, b as usize]);
    }
    status
}

#[test]
#[cfg(target_pointer_width = "64")]
fn owning_multi_outputs_cleanup_on_failure_and_last_alias_drop() {
    let plan = policy(
        super::tests::fake_plan(
            allocate_outputs as *const () as usize,
            vec![
                Parameter::output(Type::Pointer, Cleanup::CoTaskMemFree),
                Parameter::output(Type::U32, Cleanup::None),
                Parameter::input(Type::I32, false),
                Parameter::output(Type::Pointer, Cleanup::CoTaskMemFree),
            ],
            Some(Type::I32),
            vec![None; 4],
            None,
        ),
        SuccessRule::HResultSucceeded,
        Cleanup::None,
    );
    for status in [0, 1, 0x80004005u32 as i32] {
        reset();
        let result = unsafe { plan.invoke(&[Value::I32(status)]) }.unwrap();
        let [first, last] = ALLOCATED.get();
        assert_ne!(first, 0);
        assert_ne!(last, 0);
        assert!(matches!(result.outputs[1], Value::U32(7)));
        assert_eq!(result.succeeded, status >= 0);
        if status < 0 {
            assert!(matches!(result.outputs[0], Value::Handle(0)));
            assert!(matches!(result.outputs[2], Value::Handle(0)));
            assert_eq!(
                cleanups(),
                vec![
                    CleanupCall {
                        kind: Cleanup::CoTaskMemFree,
                        value: first,
                        succeeded: true
                    },
                    CleanupCall {
                        kind: Cleanup::CoTaskMemFree,
                        value: last,
                        succeeded: true
                    },
                ]
            );
            drop(result);
            assert!(cleanups().is_empty());
        } else {
            assert!(cleanups().is_empty());
            let alias = Arc::clone(result.outputs[0].resource().unwrap());
            assert_eq!(unsafe { (alias.raw() as *const u32).read() }, 0x1122_3344);
            drop(result);
            assert_eq!(
                cleanups(),
                vec![CleanupCall {
                    kind: Cleanup::CoTaskMemFree,
                    value: last,
                    succeeded: true
                },]
            );
            alias.close().unwrap();
            alias.close().unwrap();
            drop(alias);
            assert_eq!(
                cleanups(),
                vec![CleanupCall {
                    kind: Cleanup::CoTaskMemFree,
                    value: first,
                    succeeded: true
                },]
            );
        }
    }
}

#[test]
#[cfg(target_pointer_width = "64")]
fn aggregate_conversion_failure_cleans_all_initialized_owned_outputs() {
    #[repr(C)]
    struct Summary {
        status: i32,
        count: u32,
    }
    extern "system" fn produce(first: *mut *mut c_void, last: *mut *mut c_void) -> Summary {
        let mut count = 0;
        let status = allocate_outputs(first, &mut count, 0, last);
        Summary { status, count }
    }
    let layout = NativeAggregateLayout::new(
        "Tests.Summary",
        8,
        4,
        FfiType::structure([FfiType::i32(), FfiType::u32()]),
    )
    .unwrap();
    let plan = super::tests::fake_plan(
        produce as *const () as usize,
        vec![Parameter::output(Type::Pointer, Cleanup::CoTaskMemFree); 2],
        None,
        vec![None; 2],
        Some(layout),
    );
    reset();
    OBSERVED.with(|observed| observed.borrow_mut().fail_return_allocation = true);
    let error = unsafe { plan.invoke(&[]) }.unwrap_err();
    assert!(error.message().contains("injected allocation failure"));
    let [first, last] = ALLOCATED.get();
    assert_ne!(first, 0);
    assert_ne!(last, 0);
    assert_eq!(
        cleanups(),
        vec![
            CleanupCall {
                kind: Cleanup::CoTaskMemFree,
                value: first,
                succeeded: true
            },
            CleanupCall {
                kind: Cleanup::CoTaskMemFree,
                value: last,
                succeeded: true
            },
        ]
    );
}

#[cfg(target_pointer_width = "64")]
extern "system" fn allocate_mixed(first: *mut HLOCAL, last: *mut *mut c_void, status: i32) -> i32 {
    use windows::Win32::System::Memory::{LMEM_FIXED, LocalAlloc};
    let local = match unsafe { LocalAlloc(LMEM_FIXED, 16) } {
        Ok(value) => value,
        Err(error) => return error.code().0,
    };
    let task = unsafe { windows::Win32::System::Com::CoTaskMemAlloc(16) };
    if task.is_null() {
        unsafe { LocalFree(Some(local)) };
        return 0x8007000eu32 as i32;
    }
    unsafe {
        first.write(local);
        last.write(task);
    }
    ALLOCATED.set([local.0 as usize, task as usize]);
    status
}

#[test]
#[cfg(target_pointer_width = "64")]
fn heterogeneous_output_cleanup_plans_do_not_share_allocator_policy() {
    let plan = policy(
        super::tests::fake_plan(
            allocate_mixed as *const () as usize,
            vec![
                Parameter::output(Type::Handle, Cleanup::LocalFree),
                Parameter::output(Type::Pointer, Cleanup::CoTaskMemFree),
                Parameter::input(Type::I32, false),
            ],
            Some(Type::I32),
            vec![None; 3],
            None,
        ),
        SuccessRule::HResultSucceeded,
        Cleanup::None,
    );
    for status in [0, 0x80004005u32 as i32] {
        reset();
        let result = unsafe { plan.invoke(&[Value::I32(status)]) }.unwrap();
        let [first, last] = ALLOCATED.get();
        assert_ne!(first, 0);
        assert_ne!(last, 0);
        if status == 0 {
            assert_eq!(
                result.outputs[0].resource().unwrap().cleanup(),
                Cleanup::LocalFree
            );
            assert_eq!(
                result.outputs[1].resource().unwrap().cleanup(),
                Cleanup::CoTaskMemFree
            );
            assert!(cleanups().is_empty());
        } else {
            assert!(matches!(
                result.outputs.as_slice(),
                [Value::Handle(0), Value::Handle(0)]
            ));
        }
        drop(result);
        assert_eq!(
            cleanups(),
            vec![
                CleanupCall {
                    kind: Cleanup::LocalFree,
                    value: first,
                    succeeded: true
                },
                CleanupCall {
                    kind: Cleanup::CoTaskMemFree,
                    value: last,
                    succeeded: true
                },
            ]
        );
    }
}

static WINSOCK_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static GDIPLUS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn allocated_resource(kind: Cleanup) -> Arc<OwnedResource> {
    let (resource, context) = allocated_resource_with_context(kind);
    assert!(
        context.is_none(),
        "use allocated_resource_with_context for subsystem-backed cleanups"
    );
    resource
}

struct TestResourceContext {
    _dependent_resources: Vec<Arc<OwnedResource>>,
    _subsystem: Option<subsystem::SubsystemContext>,
    _subsystem_lock: Option<std::sync::MutexGuard<'static, ()>>,
}

impl Drop for TestResourceContext {
    fn drop(&mut self) {
        while let Some(dep) = self._dependent_resources.pop() {
            drop(dep);
        }
    }
}

fn allocated_resource_with_context(
    kind: Cleanup,
) -> (Arc<OwnedResource>, Option<TestResourceContext>) {
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::Security::Credentials::{
        CredMarshalCredentialW, USERNAME_TARGET_CREDENTIAL_INFO, UsernameTargetCredential,
    };
    use windows::Win32::Storage::FileSystem::{FindFirstFileW, WIN32_FIND_DATAW};
    use windows::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, GMEM_FIXED, GlobalAlloc, LMEM_FIXED, LocalAlloc,
        MapViewOfFile, PAGE_READWRITE,
    };
    use windows::Win32::System::Services::{OpenSCManagerW, SC_MANAGER_CONNECT};
    use windows::Win32::System::Threading::CreateEventW;
    use windows::core::{HSTRING, PWSTR, w};
    let mut context = None;
    let raw = match kind {
        Cleanup::CloseHandle => {
            unsafe { CreateEventW(None, true, false, None) }.unwrap().0 as usize
        }
        Cleanup::RegCloseKey => {
            use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, KEY_READ, RegOpenKeyExW};
            let mut key = HKEY::default();
            unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, w!("SOFTWARE"), None, KEY_READ, &mut key) }
                .ok()
                .unwrap();
            key.0 as usize
        }
        Cleanup::LocalFree => unsafe { LocalAlloc(LMEM_FIXED, 16) }.unwrap().0 as usize,
        Cleanup::GlobalFree => unsafe { GlobalAlloc(GMEM_FIXED, 16) }.unwrap().0 as usize,
        Cleanup::FreeLibrary => {
            unsafe {
                windows::Win32::System::LibraryLoader::LoadLibraryExW(
                    w!("version.dll"),
                    None,
                    windows::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            }
            .unwrap()
            .0 as usize
        }
        Cleanup::CloseServiceHandle => {
            unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT) }
                .unwrap()
                .0 as usize
        }
        Cleanup::CoTaskMemFree => {
            (unsafe { windows::Win32::System::Com::CoTaskMemAlloc(16) }) as usize
        }
        Cleanup::CredFree => {
            let mut name: Vec<u16> = "dynwinrt-unit-test".encode_utf16().chain(Some(0)).collect();
            let info = USERNAME_TARGET_CREDENTIAL_INFO {
                UserName: PWSTR(name.as_mut_ptr()),
            };
            let mut text = PWSTR::null();
            unsafe {
                CredMarshalCredentialW(
                    UsernameTargetCredential,
                    std::ptr::from_ref(&info).cast(),
                    &mut text,
                )
            }
            .unwrap();
            text.0 as usize
        }
        Cleanup::CloseSocket => {
            let lock = WINSOCK_TEST_LOCK
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let ws =
                subsystem::SubsystemContext::initialize(subsystem::SubsystemKind::Winsock).unwrap();
            let module = unsafe { SystemModule::cached("ws2_32.dll") }.unwrap();
            let socket_fn: unsafe extern "system" fn(i32, i32, i32) -> usize =
                unsafe { std::mem::transmute(module.export(c"socket").unwrap()) };
            // AF_INET (2), SOCK_STREAM (1), IPPROTO_TCP (6)
            let s = unsafe { socket_fn(2, 1, 6) };
            assert_ne!(s, usize::MAX);
            context = Some(TestResourceContext {
                _dependent_resources: Vec::new(),
                _subsystem: Some(ws),
                _subsystem_lock: Some(lock),
            });
            s
        }
        Cleanup::FindClose => {
            let exe = HSTRING::from(std::env::current_exe().unwrap().as_os_str());
            let mut data = WIN32_FIND_DATAW::default();
            let handle = unsafe { FindFirstFileW(&exe, &mut data) }.unwrap();
            assert!(!handle.is_invalid());
            handle.0 as usize
        }
        Cleanup::DestroyWindow => {
            let module = unsafe { SystemModule::cached("user32.dll") }.unwrap();
            type CreateWindowExWFn = unsafe extern "system" fn(
                u32,
                *const u16,
                *const u16,
                u32,
                i32,
                i32,
                i32,
                i32,
                *mut c_void,
                *mut c_void,
                *mut c_void,
                *const c_void,
            ) -> *mut c_void;
            let create: CreateWindowExWFn =
                unsafe { std::mem::transmute(module.export(c"CreateWindowExW").unwrap()) };
            let hwnd = unsafe {
                create(
                    0,
                    w!("STATIC").as_ptr(),
                    w!("dynwinrt-test").as_ptr(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    (-3isize) as *mut c_void, // HWND_MESSAGE
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            };
            assert!(!hwnd.is_null());
            hwnd as usize
        }
        Cleanup::DestroyMenu => {
            let module = unsafe { SystemModule::cached("user32.dll") }.unwrap();
            let create: unsafe extern "system" fn() -> *mut c_void =
                unsafe { std::mem::transmute(module.export(c"CreatePopupMenu").unwrap()) };
            let menu = unsafe { create() };
            assert!(!menu.is_null());
            menu as usize
        }
        Cleanup::DestroyIcon => {
            let module = unsafe { SystemModule::cached("user32.dll") }.unwrap();
            type CreateIconFn = unsafe extern "system" fn(
                *mut c_void,
                i32,
                i32,
                u8,
                u8,
                *const u8,
                *const u8,
            ) -> *mut c_void;
            let create: CreateIconFn =
                unsafe { std::mem::transmute(module.export(c"CreateIcon").unwrap()) };
            let and_mask = [0xffu8; 4];
            let xor_mask = [0x00u8; 4];
            let icon = unsafe {
                create(
                    std::ptr::null_mut(),
                    1,
                    1,
                    1,
                    1,
                    and_mask.as_ptr(),
                    xor_mask.as_ptr(),
                )
            };
            assert!(!icon.is_null());
            icon as usize
        }
        Cleanup::DeleteObject => {
            let module = unsafe { SystemModule::cached("gdi32.dll") }.unwrap();
            type CreateBitmapFn =
                unsafe extern "system" fn(i32, i32, u32, u32, *const c_void) -> *mut c_void;
            let create: CreateBitmapFn =
                unsafe { std::mem::transmute(module.export(c"CreateBitmap").unwrap()) };
            let bmp = unsafe { create(2, 2, 1, 1, std::ptr::null()) };
            assert!(!bmp.is_null());
            bmp as usize
        }
        Cleanup::DeleteDC => {
            let module = unsafe { SystemModule::cached("gdi32.dll") }.unwrap();
            type CreateCompatibleDcFn = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
            let create: CreateCompatibleDcFn =
                unsafe { std::mem::transmute(module.export(c"CreateCompatibleDC").unwrap()) };
            let dc = unsafe { create(std::ptr::null_mut()) };
            assert!(!dc.is_null());
            dc as usize
        }
        Cleanup::CertCloseStore => {
            let module = unsafe { SystemModule::cached("crypt32.dll") }.unwrap();
            type CertOpenSystemStoreWFn =
                unsafe extern "system" fn(usize, *const u16) -> *mut c_void;
            let open: CertOpenSystemStoreWFn =
                unsafe { std::mem::transmute(module.export(c"CertOpenSystemStoreW").unwrap()) };
            let store = unsafe { open(0, w!("MY").as_ptr()) };
            assert!(!store.is_null());
            store as usize
        }
        Cleanup::UnmapViewOfFile => {
            let mapping = unsafe {
                CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, 4096, None)
            }
            .unwrap();
            let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 4096) };
            unsafe { CloseHandle(mapping) }.unwrap();
            assert!(!view.Value.is_null());
            view.Value as usize
        }
        Cleanup::NetApiBufferFree => {
            let module = unsafe { SystemModule::cached("netapi32.dll") }.unwrap();
            type NetApiBufferAllocateFn = unsafe extern "system" fn(u32, *mut *mut c_void) -> u32;
            let allocate: NetApiBufferAllocateFn =
                unsafe { std::mem::transmute(module.export(c"NetApiBufferAllocate").unwrap()) };
            let mut buffer = std::ptr::null_mut();
            let status = unsafe { allocate(64, &mut buffer) };
            assert_eq!(status, 0);
            assert!(!buffer.is_null());
            buffer as usize
        }
        gdiplus if gdiplus.requires_gdiplus_subsystem() => {
            let lock = GDIPLUS_TEST_LOCK
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let subsystem =
                subsystem::SubsystemContext::initialize(subsystem::SubsystemKind::GdiPlus).unwrap();
            let module = unsafe { SystemModule::cached("gdiplus.dll") }.unwrap();
            let mut deps = Vec::new();
            let mut out = std::ptr::null_mut::<c_void>();
            let create_bitmap = || -> *mut c_void {
                type Fn = unsafe extern "system" fn(
                    i32,
                    i32,
                    i32,
                    i32,
                    *const u8,
                    *mut *mut c_void,
                ) -> i32;
                let f: Fn = unsafe {
                    std::mem::transmute(module.export(c"GdipCreateBitmapFromScan0").unwrap())
                };
                let mut bmp = std::ptr::null_mut();
                assert_eq!(
                    unsafe { f(4, 4, 16, 0x0026_200A, std::ptr::null(), &mut bmp) },
                    0
                );
                assert!(!bmp.is_null());
                bmp
            };
            let create_font_family = || -> *mut c_void {
                type Fn =
                    unsafe extern "system" fn(*const u16, *mut c_void, *mut *mut c_void) -> i32;
                let f: Fn = unsafe {
                    std::mem::transmute(module.export(c"GdipCreateFontFamilyFromName").unwrap())
                };
                for name in [
                    w!("Segoe UI"),
                    w!("Arial"),
                    w!("Tahoma"),
                    w!("Microsoft Sans Serif"),
                ] {
                    let mut fam = std::ptr::null_mut();
                    if unsafe { f(name.as_ptr(), std::ptr::null_mut(), &mut fam) } == 0
                        && !fam.is_null()
                    {
                        return fam;
                    }
                }
                panic!("failed to create installed GDI+ font family for test")
            };
            let status = match gdiplus {
                Cleanup::GdipDeleteMatrix => {
                    type Fn = unsafe extern "system" fn(*mut *mut c_void) -> i32;
                    let f: Fn =
                        unsafe { std::mem::transmute(module.export(c"GdipCreateMatrix").unwrap()) };
                    unsafe { f(&mut out) }
                }
                Cleanup::GdipDeletePath => {
                    type Fn = unsafe extern "system" fn(i32, *mut *mut c_void) -> i32;
                    let f: Fn =
                        unsafe { std::mem::transmute(module.export(c"GdipCreatePath").unwrap()) };
                    unsafe { f(0, &mut out) }
                }
                Cleanup::GdipDeletePathIter => {
                    type CreatePathFn = unsafe extern "system" fn(i32, *mut *mut c_void) -> i32;
                    type DeletePathFn = unsafe extern "system" fn(*mut c_void) -> i32;
                    type CreateIterFn =
                        unsafe extern "system" fn(*mut *mut c_void, *mut c_void) -> i32;
                    let create_path: CreatePathFn =
                        unsafe { std::mem::transmute(module.export(c"GdipCreatePath").unwrap()) };
                    let delete_path: DeletePathFn =
                        unsafe { std::mem::transmute(module.export(c"GdipDeletePath").unwrap()) };
                    let create_iter: CreateIterFn = unsafe {
                        std::mem::transmute(module.export(c"GdipCreatePathIter").unwrap())
                    };
                    let mut path = std::ptr::null_mut();
                    assert_eq!(unsafe { create_path(0, &mut path) }, 0);
                    assert!(!path.is_null());
                    let st = unsafe { create_iter(&mut out, path) };
                    assert_eq!(unsafe { delete_path(path) }, 0);
                    st
                }
                Cleanup::GdipDeleteRegion => {
                    type Fn = unsafe extern "system" fn(*mut *mut c_void) -> i32;
                    let f: Fn =
                        unsafe { std::mem::transmute(module.export(c"GdipCreateRegion").unwrap()) };
                    unsafe { f(&mut out) }
                }
                Cleanup::GdipDeleteBrush => {
                    type Fn = unsafe extern "system" fn(u32, *mut *mut c_void) -> i32;
                    let f: Fn = unsafe {
                        std::mem::transmute(module.export(c"GdipCreateSolidFill").unwrap())
                    };
                    unsafe { f(0xFF00_00FF, &mut out) }
                }
                Cleanup::GdipDeletePen => {
                    type Fn = unsafe extern "system" fn(u32, f32, i32, *mut *mut c_void) -> i32;
                    let f: Fn =
                        unsafe { std::mem::transmute(module.export(c"GdipCreatePen1").unwrap()) };
                    unsafe { f(0xFF00_00FF, 1.0, 0, &mut out) }
                }
                Cleanup::GdipDisposeImage => {
                    out = create_bitmap();
                    0
                }
                Cleanup::GdipDisposeImageAttributes => {
                    type Fn = unsafe extern "system" fn(*mut *mut c_void) -> i32;
                    let f: Fn = unsafe {
                        std::mem::transmute(module.export(c"GdipCreateImageAttributes").unwrap())
                    };
                    unsafe { f(&mut out) }
                }
                Cleanup::GdipDeleteGraphics => {
                    let bmp = create_bitmap();
                    deps.push(
                        unsafe { OwnedResource::adopt(bmp as usize, Cleanup::GdipDisposeImage) }
                            .unwrap(),
                    );
                    type Fn = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
                    let f: Fn = unsafe {
                        std::mem::transmute(module.export(c"GdipGetImageGraphicsContext").unwrap())
                    };
                    unsafe { f(bmp, &mut out) }
                }
                Cleanup::GdipDeleteFontFamily => {
                    out = create_font_family();
                    0
                }
                Cleanup::GdipDeleteFont => {
                    let fam = create_font_family();
                    type FontFn = unsafe extern "system" fn(
                        *mut c_void,
                        f32,
                        i32,
                        i32,
                        *mut *mut c_void,
                    ) -> i32;
                    type DeleteFamFn = unsafe extern "system" fn(*mut c_void) -> i32;
                    let create_font: FontFn =
                        unsafe { std::mem::transmute(module.export(c"GdipCreateFont").unwrap()) };
                    let delete_fam: DeleteFamFn = unsafe {
                        std::mem::transmute(module.export(c"GdipDeleteFontFamily").unwrap())
                    };
                    let st = unsafe { create_font(fam, 12.0, 0, 0, &mut out) };
                    assert_eq!(unsafe { delete_fam(fam) }, 0);
                    st
                }
                Cleanup::GdipDeleteStringFormat => {
                    type Fn = unsafe extern "system" fn(i32, u16, *mut *mut c_void) -> i32;
                    let f: Fn = unsafe {
                        std::mem::transmute(module.export(c"GdipCreateStringFormat").unwrap())
                    };
                    unsafe { f(0, 0, &mut out) }
                }
                Cleanup::GdipDeleteCustomLineCap => {
                    type Fn = unsafe extern "system" fn(f32, f32, i32, *mut *mut c_void) -> i32;
                    let f: Fn = unsafe {
                        std::mem::transmute(module.export(c"GdipCreateAdjustableArrowCap").unwrap())
                    };
                    unsafe { f(4.0, 4.0, 1, &mut out) }
                }
                Cleanup::GdipDeleteCachedBitmap => {
                    let bmp = create_bitmap();
                    deps.push(
                        unsafe { OwnedResource::adopt(bmp as usize, Cleanup::GdipDisposeImage) }
                            .unwrap(),
                    );
                    type GfxFn = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
                    let get_gfx: GfxFn = unsafe {
                        std::mem::transmute(module.export(c"GdipGetImageGraphicsContext").unwrap())
                    };
                    let mut gfx = std::ptr::null_mut();
                    assert_eq!(unsafe { get_gfx(bmp, &mut gfx) }, 0);
                    deps.push(
                        unsafe { OwnedResource::adopt(gfx as usize, Cleanup::GdipDeleteGraphics) }
                            .unwrap(),
                    );
                    type CachedFn = unsafe extern "system" fn(
                        *mut c_void,
                        *mut c_void,
                        *mut *mut c_void,
                    ) -> i32;
                    let create_cached: CachedFn = unsafe {
                        std::mem::transmute(module.export(c"GdipCreateCachedBitmap").unwrap())
                    };
                    unsafe { create_cached(bmp, gfx, &mut out) }
                }
                Cleanup::GdipDeleteEffect => {
                    let blur_guid =
                        windows_core::GUID::from_u128(0x633C80A4_1843_482B_9EF2_BE2834C5FDD4);
                    type Fn =
                        unsafe extern "system" fn(windows_core::GUID, *mut *mut c_void) -> i32;
                    let f: Fn =
                        unsafe { std::mem::transmute(module.export(c"GdipCreateEffect").unwrap()) };
                    unsafe { f(blur_guid, &mut out) }
                }
                _ => unreachable!(),
            };
            assert_eq!(
                status, 0,
                "failed to create test GDI+ resource for {gdiplus:?}"
            );
            assert!(!out.is_null());
            context = Some(TestResourceContext {
                _dependent_resources: deps,
                _subsystem: Some(subsystem),
                _subsystem_lock: Some(lock),
            });
            out as usize
        }
        Cleanup::None => panic!("test resource must have a real cleanup"),
        _ => unreachable!(),
    };
    assert_ne!(raw, 0);
    (unsafe { OwnedResource::adopt(raw, kind) }.unwrap(), context)
}

#[test]
fn every_cleanup_kind_uses_its_real_allocator_once_on_close_and_drop() {
    for kind in [
        Cleanup::CloseHandle,
        Cleanup::RegCloseKey,
        Cleanup::LocalFree,
        Cleanup::GlobalFree,
        Cleanup::FreeLibrary,
        Cleanup::CloseServiceHandle,
        Cleanup::CoTaskMemFree,
        Cleanup::CredFree,
        Cleanup::CloseSocket,
        Cleanup::FindClose,
        Cleanup::DestroyWindow,
        Cleanup::DestroyIcon,
        Cleanup::DestroyMenu,
        Cleanup::DeleteObject,
        Cleanup::DeleteDC,
        Cleanup::CertCloseStore,
        Cleanup::UnmapViewOfFile,
        Cleanup::NetApiBufferFree,
        Cleanup::GdipDeleteGraphics,
        Cleanup::GdipDisposeImage,
        Cleanup::GdipDeletePen,
        Cleanup::GdipDeleteBrush,
        Cleanup::GdipDeletePath,
        Cleanup::GdipDeletePathIter,
        Cleanup::GdipDeleteMatrix,
        Cleanup::GdipDeleteRegion,
        Cleanup::GdipDeleteFont,
        Cleanup::GdipDeleteFontFamily,
        Cleanup::GdipDeleteStringFormat,
        Cleanup::GdipDisposeImageAttributes,
        Cleanup::GdipDeleteCustomLineCap,
        Cleanup::GdipDeleteCachedBitmap,
        Cleanup::GdipDeleteEffect,
    ] {
        for explicit in [false, true] {
            // Bind context before resource so dependent parent resources always
            // outlive the child resource even if an assertion unwinds early.
            let (_context, resource) = {
                let (resource, context) = allocated_resource_with_context(kind);
                (context, resource)
            };
            assert_eq!(resource.owner_thread().is_some(), kind.is_thread_affine());
            let raw = resource.raw();
            let alias = Arc::clone(&resource);
            reset();
            drop(resource);
            assert!(cleanups().is_empty());
            if explicit {
                alias.close().unwrap();
                assert!(alias.is_closed());
                alias.close().unwrap();
            }
            drop(alias);
            assert_eq!(
                cleanups(),
                vec![CleanupCall {
                    kind,
                    value: raw,
                    succeeded: true
                }]
            );
        }
        reset();
        let sentinel = if kind == Cleanup::CloseSocket {
            usize::MAX
        } else {
            0
        };
        unsafe { cleanup_owned_resource(sentinel, kind) }.unwrap();
        assert!(cleanups().is_empty());
    }
    let mut value = 123u32;
    unsafe { cleanup_owned_resource((&mut value as *mut u32) as usize, Cleanup::None) }.unwrap();
    assert_eq!(value, 123);
    assert!(cleanups().is_empty());
}

#[test]
fn sentinel_handle_values_cannot_be_adopted_or_cleaned_as_owned_resources() {
    for kind in [Cleanup::CloseHandle, Cleanup::FindClose] {
        assert!(kind.is_invalid_sentinel(0));
        assert!(kind.is_invalid_sentinel(usize::MAX));
        assert!(unsafe { OwnedResource::adopt(0, kind) }.is_err());
        assert!(unsafe { OwnedResource::adopt(usize::MAX, kind) }.is_err());
        reset();
        unsafe { cleanup_owned_resource(usize::MAX, kind) }.unwrap();
        assert!(cleanups().is_empty());
    }
    // Winsock: 0 is a valid socket descriptor; only INVALID_SOCKET (usize::MAX) is invalid.
    assert!(!Cleanup::CloseSocket.is_invalid_sentinel(0));
    assert!(Cleanup::CloseSocket.is_invalid_sentinel(usize::MAX));
    assert!(unsafe { OwnedResource::adopt(usize::MAX, Cleanup::CloseSocket) }.is_err());
    reset();
    unsafe { cleanup_owned_resource(usize::MAX, Cleanup::CloseSocket) }.unwrap();
    assert!(cleanups().is_empty());

    for kind in [
        Cleanup::DestroyWindow,
        Cleanup::DestroyIcon,
        Cleanup::DestroyMenu,
        Cleanup::DeleteObject,
        Cleanup::DeleteDC,
        Cleanup::CertCloseStore,
        Cleanup::UnmapViewOfFile,
        Cleanup::NetApiBufferFree,
    ] {
        assert!(kind.is_invalid_sentinel(0));
        assert!(unsafe { OwnedResource::adopt(0, kind) }.is_err());
    }

    #[cfg(target_pointer_width = "64")]
    {
        extern "system" fn invalid_sentinel() -> *mut c_void {
            usize::MAX as *mut c_void
        }
        for (kind, protocol_kind, success_rule) in [
            (
                Cleanup::CloseSocket,
                dynwinrt_win32_contracts::Cleanup::CloseSocket,
                SuccessRule::ReturnValidSocket,
            ),
            (
                Cleanup::FindClose,
                dynwinrt_win32_contracts::Cleanup::FindClose,
                SuccessRule::ReturnValidHandle,
            ),
            (
                Cleanup::CloseHandle,
                dynwinrt_win32_contracts::Cleanup::CloseHandle,
                SuccessRule::ReturnValidHandle,
            ),
        ] {
            // A buggy contract claiming Defined { Owned, Deliver } on INVALID_SOCKET /
            // INVALID_HANDLE_VALUE must fail closed rather than adopting the sentinel.
            let spec = CallPlanSpec {
                dll: "kernel32.dll".into(),
                entry_point: "GetLastError".into(),
                parameters: Vec::new(),
                return_type: Some(Type::Handle),
                return_cleanup: kind,
                success_rule: SuccessRule::Always,
                capture_last_error: false,
                calling_convention: CallingConvention::System,
                parameter_aggregates: Vec::new(),
                return_aggregate: None,
            };
            let contract = CallContract::current(
                vec![ResultContract {
                    target: ResultTarget::Return {},
                    on_success: ResultPolicy::delivered(ResultOwnership::Owned {
                        cleanup: protocol_kind,
                    }),
                    on_failure: ResultPolicy::Undefined {},
                    overrides: Vec::new(),
                }],
                Vec::new(),
            );
            let mut plan =
                Arc::try_unwrap(unsafe { CallPlan::new_with_contract(spec, contract) }.unwrap())
                    .unwrap();
            plan.function = invalid_sentinel as *const () as usize;
            reset();
            let err = unsafe { plan.invoke(&[]) }.unwrap_err();
            assert!(err.message().contains("non-sentinel"), "{}", err.message());
            assert!(cleanups().is_empty());

            // ReturnValidSocket / ReturnValidHandle treats INVALID_SOCKET /
            // INVALID_HANDLE_VALUE as failure and leaves Undefined as Value::Unavailable.
            let valid_spec = CallPlanSpec {
                dll: "kernel32.dll".into(),
                entry_point: "GetLastError".into(),
                parameters: Vec::new(),
                return_type: Some(Type::Handle),
                return_cleanup: kind,
                success_rule,
                capture_last_error: false,
                calling_convention: CallingConvention::System,
                parameter_aggregates: Vec::new(),
                return_aggregate: None,
            };
            let valid_contract = CallContract::current(
                vec![ResultContract {
                    target: ResultTarget::Return {},
                    on_success: ResultPolicy::delivered(ResultOwnership::Owned {
                        cleanup: protocol_kind,
                    }),
                    on_failure: ResultPolicy::Undefined {},
                    overrides: Vec::new(),
                }],
                Vec::new(),
            );
            let mut valid_plan = Arc::try_unwrap(
                unsafe { CallPlan::new_with_contract(valid_spec, valid_contract) }.unwrap(),
            )
            .unwrap();
            valid_plan.function = invalid_sentinel as *const () as usize;
            reset();
            let outcome = unsafe { valid_plan.invoke(&[]) }.unwrap();
            assert!(!outcome.succeeded);
            assert!(matches!(outcome.return_value, Some(Value::Unavailable)));
            assert!(cleanups().is_empty());
        }
    }
}

#[test]
fn winsock_zero_descriptor_is_valid_owned_resource_and_runs_cleanup() {
    let _ws_lock = WINSOCK_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let context =
        subsystem::SubsystemContext::initialize(subsystem::SubsystemKind::Winsock).unwrap();

    // Direct adoption of socket descriptor 0 succeeds and is distinguished from closed (None).
    let zero_socket = unsafe { OwnedResource::adopt(0, Cleanup::CloseSocket) }.unwrap();
    assert!(!zero_socket.is_closed());
    assert_eq!(zero_socket.raw_value(), Some(0));
    assert_eq!(zero_socket.raw(), 0);
    {
        let lease = zero_socket.lease(Cleanup::CloseSocket).unwrap();
        assert_eq!(lease.raw(), 0);
    }

    #[cfg(target_pointer_width = "64")]
    {
        extern "system" fn accept_socket(sock: *mut c_void) -> u32 {
            DISPATCHES.set(DISPATCHES.get() + 1);
            if sock.is_null() { 0xCAFE } else { 0 }
        }
        let mut borrow_param = Parameter::input(Type::Handle, false);
        borrow_param.resource_cleanup = Cleanup::CloseSocket;
        let borrow_plan = super::tests::fake_plan(
            accept_socket as *const () as usize,
            vec![borrow_param],
            Some(Type::U32),
            vec![None],
            None,
        );
        reset();
        let outcome =
            unsafe { borrow_plan.invoke(&[Value::Resource(Arc::clone(&zero_socket))]) }.unwrap();
        assert!(matches!(outcome.return_value, Some(Value::U32(0xCAFE))));
        assert_eq!(DISPATCHES.get(), 1);

        // ReturnValidSocket returning 0 adopts descriptor 0 as a live OwnedResource.
        extern "system" fn return_zero_socket() -> *mut c_void {
            std::ptr::null_mut()
        }
        let return_spec = CallPlanSpec {
            dll: "kernel32.dll".into(),
            entry_point: "GetLastError".into(),
            parameters: Vec::new(),
            return_type: Some(Type::Handle),
            return_cleanup: Cleanup::CloseSocket,
            success_rule: SuccessRule::ReturnValidSocket,
            capture_last_error: false,
            calling_convention: CallingConvention::System,
            parameter_aggregates: Vec::new(),
            return_aggregate: None,
        };
        let return_contract = CallContract::current(
            vec![ResultContract {
                target: ResultTarget::Return {},
                on_success: ResultPolicy::delivered(ResultOwnership::Owned {
                    cleanup: dynwinrt_win32_contracts::Cleanup::CloseSocket,
                }),
                on_failure: ResultPolicy::Undefined {},
                overrides: Vec::new(),
            }],
            Vec::new(),
        );
        let mut return_plan = Arc::try_unwrap(
            unsafe { CallPlan::new_with_contract(return_spec, return_contract) }.unwrap(),
        )
        .unwrap();
        return_plan.function = return_zero_socket as *const () as usize;
        let returned = unsafe { return_plan.invoke(&[]) }.unwrap();
        assert!(returned.succeeded);
        let adopted = returned
            .return_value
            .as_ref()
            .unwrap()
            .resource()
            .expect("socket 0 must be adopted as a live OwnedResource");
        assert!(!adopted.is_closed());
        assert_eq!(adopted.raw_value(), Some(0));
        assert_eq!(adopted.raw(), 0);
        // Consuming socket 0 through a contract marks it closed (None) and prevents reuse.
        extern "system" fn consume_zero_socket(sock: *mut c_void) -> i32 {
            if sock.is_null() { 0 } else { -1 }
        }
        let mut consume_param = Parameter::input(Type::Handle, false);
        consume_param.consumes_resource = true;
        consume_param.resource_cleanup = Cleanup::CloseSocket;
        let consume_plan = policy(
            super::tests::fake_plan(
                consume_zero_socket as *const () as usize,
                vec![consume_param],
                Some(Type::I32),
                vec![None],
                None,
            ),
            SuccessRule::ReturnZero,
            Cleanup::None,
        );
        let consumed =
            unsafe { consume_plan.invoke(&[Value::Resource(Arc::clone(adopted))]) }.unwrap();
        assert!(consumed.succeeded);
        assert!(adopted.is_closed());
        assert_eq!(adopted.raw_value(), None);
        assert!(
            unsafe { consume_plan.invoke(&[Value::Resource(Arc::clone(adopted))]) }
                .unwrap_err()
                .message()
                .contains("closed")
        );
    }

    // Calling close() on socket descriptor 0 dispatches closesocket(0) rather
    // than treating 0 as already closed.
    reset();
    let _ = zero_socket.close();
    let recorded = cleanups();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].kind, Cleanup::CloseSocket);
    assert_eq!(recorded[0].value, 0);
    drop(zero_socket);
    context.close().unwrap();
}

#[test]
fn popup_menu_can_be_closed_or_dropped_on_another_thread() {
    let module = unsafe { SystemModule::cached("user32.dll") }.unwrap();
    let is_menu: unsafe extern "system" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(module.export(c"IsMenu").unwrap()) };
    for explicit in [true, false] {
        let menu = allocated_resource(Cleanup::DestroyMenu);
        let raw = menu.raw() as *mut c_void;
        assert_ne!(unsafe { is_menu(raw) }, 0);
        std::thread::spawn(move || {
            if explicit {
                menu.close().unwrap();
            }
            drop(menu);
        })
        .join()
        .unwrap();
        assert_eq!(unsafe { is_menu(raw) }, 0);
    }
}

#[test]
fn destroy_window_enforces_owner_thread_and_retains_handle_for_owner_retry() {
    let (resource, _) = allocated_resource_with_context(Cleanup::DestroyWindow);
    let raw = resource.raw();
    assert_eq!(resource.owner_thread(), Some(std::thread::current().id()));

    let foreign = Arc::clone(&resource);
    std::thread::spawn(move || {
        let error = foreign.close().unwrap_err();
        assert_eq!(error.code(), HRESULT(0x8001010Eu32 as i32));
        assert_eq!(foreign.raw(), raw);
        assert!(!foreign.is_closed());
    })
    .join()
    .unwrap();

    #[cfg(target_pointer_width = "64")]
    {
        extern "system" fn destroy_stub(_: *mut c_void) -> i32 {
            DISPATCHES.set(DISPATCHES.get() + 1);
            1
        }
        let parameter = Parameter {
            consumes_resource: true,
            resource_cleanup: Cleanup::DestroyWindow,
            ..Parameter::input(Type::Handle, false)
        };
        let plan = policy(
            super::tests::fake_plan(
                destroy_stub as *const () as usize,
                vec![parameter],
                Some(Type::Bool32),
                vec![None],
                None,
            ),
            SuccessRule::ReturnNonZero,
            Cleanup::None,
        );
        let foreign = Arc::clone(&resource);
        let foreign_plan = Arc::clone(&plan);
        std::thread::spawn(move || {
            reset();
            let err = unsafe { foreign_plan.invoke(&[Value::Resource(foreign)]) }.unwrap_err();
            assert!(err.message().contains("thread-affine"), "{}", err.message());
            assert_eq!(DISPATCHES.get(), 0);
        })
        .join()
        .unwrap();
    }

    assert!(!resource.is_closed());
    assert_eq!(resource.raw(), raw);
    reset();
    resource.close().unwrap();
    assert!(resource.is_closed());
    assert_eq!(
        cleanups(),
        vec![CleanupCall {
            kind: Cleanup::DestroyWindow,
            value: raw,
            succeeded: true
        }]
    );
}

#[test]
fn destroy_window_close_and_exclusive_call_fail_fast_while_worker_holds_lease() {
    use std::sync::mpsc;
    use std::time::Duration;

    let (resource, _) = allocated_resource_with_context(Cleanup::DestroyWindow);
    let raw = resource.raw();
    let (leased_tx, leased_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let worker_resource = Arc::clone(&resource);
    let worker = std::thread::spawn(move || {
        let lease = worker_resource.lease(Cleanup::DestroyWindow).unwrap();
        assert_eq!(lease.raw(), raw);
        leased_tx.send(()).unwrap();
        let _ = release_rx.recv();
        drop(lease);
    });

    leased_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    // Owner thread must fail fast instead of blocking on the condvar while a
    // worker holds a shared lease (e.g., across synchronous SendMessageW).
    let close_err = resource.close().unwrap_err();
    assert_eq!(close_err.code(), HRESULT(0x800700AAu32 as i32));
    assert!(!resource.is_closed());
    assert_eq!(resource.raw(), raw);

    let consume_err = resource.lock_for_call(ResourceAccess::Consume).unwrap_err();
    assert!(
        consume_err.message().contains("borrow lease"),
        "{}",
        consume_err.message()
    );

    let _ = release_tx.send(());
    worker.join().unwrap();

    reset();
    resource.close().unwrap();
    assert!(resource.is_closed());
    assert_eq!(
        cleanups(),
        vec![CleanupCall {
            kind: Cleanup::DestroyWindow,
            value: raw,
            succeeded: true
        }]
    );
}

#[test]
fn fallible_new_cleanups_retain_handle_on_failure_for_retry() {
    let _ws_lock = WINSOCK_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let _ws = subsystem::SubsystemContext::initialize(subsystem::SubsystemKind::Winsock).unwrap();
    for kind in [
        Cleanup::CloseSocket,
        Cleanup::FindClose,
        Cleanup::DestroyWindow,
        Cleanup::DestroyIcon,
        Cleanup::DestroyMenu,
        Cleanup::DeleteObject,
        Cleanup::DeleteDC,
        Cleanup::UnmapViewOfFile,
    ] {
        // Deliberately invalid nonzero handle value; cleanup fails and must retain handle.
        let bogus = 0x0BAD_F00Dusize;
        let resource = unsafe { OwnedResource::adopt(bogus, kind) }.unwrap();
        reset();
        let err = resource.close().unwrap_err();
        assert!(err.code().is_err(), "{kind:?} returned non-error {err:?}");
        assert_eq!(resource.raw(), bogus, "{kind:?} lost handle on failure");
        assert!(!resource.is_closed());
        // Disarm Drop by manually clearing via a valid failure log check: Drop logs best-effort.
        drop(resource);
    }
}

#[test]
fn close_socket_resource_retains_winsock_until_closed_after_context_close() {
    let _ws_lock = WINSOCK_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert_eq!(subsystem::lease_count(subsystem::SubsystemKind::Winsock), 0);
    // Adopting an owned SOCKET without an active Winsock subsystem fails closed.
    assert!(
        unsafe { OwnedResource::adopt(0x1234, Cleanup::CloseSocket) }
            .unwrap_err()
            .message()
            .contains("Winsock")
    );

    let context =
        subsystem::SubsystemContext::initialize(subsystem::SubsystemKind::Winsock).unwrap();
    assert_eq!(subsystem::lease_count(subsystem::SubsystemKind::Winsock), 1);

    let module = unsafe { SystemModule::cached("ws2_32.dll") }.unwrap();
    let socket_fn: unsafe extern "system" fn(i32, i32, i32) -> usize =
        unsafe { std::mem::transmute(module.export(c"socket").unwrap()) };
    let raw = unsafe { socket_fn(2, 1, 6) };
    assert_ne!(raw, usize::MAX);
    let socket = unsafe { OwnedResource::adopt(raw, Cleanup::CloseSocket) }.unwrap();
    assert_eq!(subsystem::lease_count(subsystem::SubsystemKind::Winsock), 2);

    // Closing SubsystemContext while the owned socket is live keeps Winsock active.
    context.close().unwrap();
    assert!(context.closed());
    assert!(subsystem::is_active(subsystem::SubsystemKind::Winsock));
    assert_eq!(subsystem::lease_count(subsystem::SubsystemKind::Winsock), 1);

    // Closing the socket succeeds while Winsock is still retained, then runs WSACleanup.
    reset();
    socket.close().unwrap();
    assert!(socket.is_closed());
    assert_eq!(
        cleanups(),
        vec![CleanupCall {
            kind: Cleanup::CloseSocket,
            value: raw,
            succeeded: true,
        }]
    );
    assert!(!subsystem::is_active(subsystem::SubsystemKind::Winsock));
    assert_eq!(subsystem::lease_count(subsystem::SubsystemKind::Winsock), 0);
}

#[test]
fn destroy_window_close_releases_lock_before_synchronous_wm_destroy_callback() {
    use windows::Win32::UI::WindowsAndMessaging::{WM_DESTROY, WNDCLASSEXW};
    use windows::core::{PCWSTR, w};

    thread_local! {
        static ACTIVE_RESOURCE: RefCell<Option<Arc<OwnedResource>>> = const { RefCell::new(None) };
        static WM_DESTROY_OBSERVED: Cell<bool> = const { Cell::new(false) };
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        if msg == WM_DESTROY {
            ACTIVE_RESOURCE.with(|slot| {
                if let Some(resource) = slot.borrow().as_ref() {
                    // Synchronous callback during DestroyWindow must not deadlock on OwnedResource.
                    assert!(!resource.is_closed());
                    assert_eq!(resource.raw(), hwnd as usize);
                    let reentrant_close = resource.close().unwrap_err();
                    assert_eq!(reentrant_close.code(), HRESULT(0x800700AAu32 as i32));
                    assert!(resource.lease(Cleanup::DestroyWindow).is_err());

                    // Joining a worker thread that attempts close()/lease()/async_lease()
                    // while DestroyWindow is Closing must fail fast without deadlocking:
                    // close() must return RPC_E_WRONG_THREAD immediately.
                    let foreign = Arc::clone(resource);
                    std::thread::spawn(move || {
                        let wrong_thread = foreign.close().unwrap_err();
                        assert_eq!(wrong_thread.code(), HRESULT(0x8001010Eu32 as i32));
                        assert!(foreign.lease(Cleanup::DestroyWindow).is_err());
                        assert!(foreign.async_lease(Cleanup::DestroyWindow).is_err());
                    })
                    .join()
                    .unwrap();

                    WM_DESTROY_OBSERVED.set(true);
                }
            });
        }
        let module = unsafe { SystemModule::cached("user32.dll") }.unwrap();
        let def_proc: unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize =
            unsafe { std::mem::transmute(module.export(c"DefWindowProcW").unwrap()) };
        unsafe { def_proc(hwnd, msg, wparam, lparam) }
    }

    let user32 = unsafe { SystemModule::cached("user32.dll") }.unwrap();
    type RegisterClassExWFn = unsafe extern "system" fn(*const WNDCLASSEXW) -> u16;
    type UnregisterClassWFn = unsafe extern "system" fn(*const u16, *mut c_void) -> i32;
    type CreateWindowExWFn = unsafe extern "system" fn(
        u32,
        *const u16,
        *const u16,
        u32,
        i32,
        i32,
        i32,
        i32,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
    ) -> *mut c_void;
    let register: RegisterClassExWFn =
        unsafe { std::mem::transmute(user32.export(c"RegisterClassExW").unwrap()) };
    let unregister: UnregisterClassWFn =
        unsafe { std::mem::transmute(user32.export(c"UnregisterClassW").unwrap()) };
    let create: CreateWindowExWFn =
        unsafe { std::mem::transmute(user32.export(c"CreateWindowExW").unwrap()) };

    let class_name: Vec<u16> = format!(
        "DynWinRtDestroyReentry_{}_{:?}",
        std::process::id(),
        std::thread::current().id()
    )
    .encode_utf16()
    .chain(Some(0))
    .collect();
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(unsafe { std::mem::transmute(wnd_proc as *const ()) }),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    let atom = unsafe { register(&wc) };
    assert_ne!(atom, 0, "RegisterClassExW failed");

    let hwnd = unsafe {
        create(
            0,
            class_name.as_ptr(),
            w!("reentry-test").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            (-3isize) as *mut c_void, // HWND_MESSAGE
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    assert!(!hwnd.is_null());

    let resource = unsafe { OwnedResource::adopt(hwnd as usize, Cleanup::DestroyWindow) }.unwrap();
    WM_DESTROY_OBSERVED.set(false);
    ACTIVE_RESOURCE.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&resource)));

    resource.close().unwrap();

    ACTIVE_RESOURCE.with(|slot| *slot.borrow_mut() = None);
    unsafe { unregister(class_name.as_ptr(), std::ptr::null_mut()) };
    assert!(WM_DESTROY_OBSERVED.get(), "WM_DESTROY callback did not run");
    assert!(resource.is_closed());
    assert_eq!(resource.raw(), 0);
}

#[test]
fn aggregate_prepare_and_handle_replace_drop_retained_resources_outside_lock() {
    use windows::Win32::Foundation::{
        HANDLE, HANDLE_FLAG_PROTECT_FROM_CLOSE, SetHandleInformation,
    };
    use windows::Win32::UI::WindowsAndMessaging::{WM_DESTROY, WNDCLASSEXW};
    use windows::core::{PCWSTR, w};

    thread_local! {
        static ACTIVE_AGGREGATE: RefCell<Option<Arc<NativeAggregateBuffer>>> = const { RefCell::new(None) };
        static WM_DESTROY_COUNT: Cell<usize> = const { Cell::new(0) };
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        if msg == WM_DESTROY {
            ACTIVE_AGGREGATE.with(|slot| {
                if let Some(agg) = slot.borrow().as_ref() {
                    // Synchronous WM_DESTROY must observe the aggregate mutex unlocked.
                    assert!(
                        agg.try_lease().is_some(),
                        "NativeAggregateBuffer mutex must not be held while dropping retained resources"
                    );
                    let _ = agg.read::<4>(0).unwrap();
                    WM_DESTROY_COUNT.set(WM_DESTROY_COUNT.get() + 1);
                }
            });
        }
        let module = unsafe { SystemModule::cached("user32.dll") }.unwrap();
        let def_proc: unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize =
            unsafe { std::mem::transmute(module.export(c"DefWindowProcW").unwrap()) };
        unsafe { def_proc(hwnd, msg, wparam, lparam) }
    }

    let user32 = unsafe { SystemModule::cached("user32.dll") }.unwrap();
    type RegisterClassExWFn = unsafe extern "system" fn(*const WNDCLASSEXW) -> u16;
    type UnregisterClassWFn = unsafe extern "system" fn(*const u16, *mut c_void) -> i32;
    type CreateWindowExWFn = unsafe extern "system" fn(
        u32,
        *const u16,
        *const u16,
        u32,
        i32,
        i32,
        i32,
        i32,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
    ) -> *mut c_void;
    let register: RegisterClassExWFn =
        unsafe { std::mem::transmute(user32.export(c"RegisterClassExW").unwrap()) };
    let unregister: UnregisterClassWFn =
        unsafe { std::mem::transmute(user32.export(c"UnregisterClassW").unwrap()) };
    let create: CreateWindowExWFn =
        unsafe { std::mem::transmute(user32.export(c"CreateWindowExW").unwrap()) };

    let class_name: Vec<u16> = format!(
        "DynWinRtAggRetainedDrop_{}_{:?}",
        std::process::id(),
        std::thread::current().id()
    )
    .encode_utf16()
    .chain(Some(0))
    .collect();
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(unsafe { std::mem::transmute(wnd_proc as *const ()) }),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    assert_ne!(unsafe { register(&wc) }, 0, "RegisterClassExW failed");

    let make_window = || {
        let hwnd = unsafe {
            create(
                0,
                class_name.as_ptr(),
                w!("agg-drop-test").as_ptr(),
                0,
                0,
                0,
                0,
                0,
                (-3isize) as *mut c_void,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
        unsafe { OwnedResource::adopt(hwnd as usize, Cleanup::DestroyWindow) }.unwrap()
    };

    let width = size_of::<usize>();
    let layout = NativeAggregatePointerLayout::new(
        "RetainedWindowDropTest".into(),
        width * 2,
        width,
        vec![
            AggregateResultField {
                name: "hwndOut".into(),
                offset: 0,
                typ: Type::Handle,
                cleanup: Cleanup::None,
            },
            AggregateResultField {
                name: "eventOut".into(),
                offset: width,
                typ: Type::Handle,
                cleanup: Cleanup::CloseHandle,
            },
        ],
    )
    .unwrap();
    let agg = NativeAggregateBuffer::new(layout, None).unwrap();
    WM_DESTROY_COUNT.set(0);
    ACTIVE_AGGREGATE.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&agg)));

    // 1. Replacing a retained HWND via write_borrowed_handle drops the old owner outside the lock.
    let win1 = make_window();
    agg.write_borrowed_handle(0, win1.raw(), Some(win1))
        .unwrap();
    agg.write_borrowed_handle(0, 0, None).unwrap();
    assert_eq!(WM_DESTROY_COUNT.get(), 1);

    // 2. prepare() succeeding drops an overlapping retained HWND outside the lock.
    let win2 = make_window();
    agg.write_borrowed_handle(0, win2.raw(), Some(win2))
        .unwrap();
    agg.prepare().unwrap();
    assert_eq!(WM_DESTROY_COUNT.get(), 2);

    // 3. prepare() partial-error path (field 1 protected CloseHandle fails while field 0 clears
    //    its retained HWND) STILL drops the removed HWND outside the lock!
    let protected_event =
        unsafe { windows::Win32::System::Threading::CreateEventW(None, true, false, None) }
            .unwrap();
    unsafe {
        SetHandleInformation(
            protected_event,
            HANDLE_FLAG_PROTECT_FROM_CLOSE.0,
            HANDLE_FLAG_PROTECT_FROM_CLOSE,
        )
    }
    .unwrap();
    agg.write(width, &(protected_event.0 as usize).to_ne_bytes())
        .unwrap();
    unsafe { agg.mark_legacy(true) }.unwrap();
    let win3 = make_window();
    agg.write_borrowed_handle(0, win3.raw(), Some(win3))
        .unwrap();
    assert!(agg.prepare().is_err());
    assert_eq!(WM_DESTROY_COUNT.get(), 3);

    // Unprotect and cleanly retire field 1 so Drop doesn't log a cleanup failure.
    unsafe {
        SetHandleInformation(
            HANDLE(protected_event.0),
            HANDLE_FLAG_PROTECT_FROM_CLOSE.0,
            windows::Win32::Foundation::HANDLE_FLAGS(0),
        )
    }
    .unwrap();
    agg.prepare().unwrap();

    ACTIVE_AGGREGATE.with(|slot| *slot.borrow_mut() = None);
    drop(agg);
    unsafe { unregister(class_name.as_ptr(), std::ptr::null_mut()) };
}

struct CloseProtection(Arc<OwnedResource>);

impl Drop for CloseProtection {
    fn drop(&mut self) {
        use windows::Win32::Foundation::{
            HANDLE_FLAG_PROTECT_FROM_CLOSE, HANDLE_FLAGS, SetHandleInformation,
        };
        let raw = self.0.raw();
        if raw != 0 {
            let _ = unsafe {
                SetHandleInformation(
                    HANDLE(raw as *mut c_void),
                    HANDLE_FLAG_PROTECT_FROM_CLOSE.0,
                    HANDLE_FLAGS(0),
                )
            };
        }
    }
}

#[test]
fn protected_handle_close_failure_can_be_retried_without_losing_ownership() {
    use windows::Win32::Foundation::{
        HANDLE_FLAG_PROTECT_FROM_CLOSE, HANDLE_FLAGS, SetHandleInformation,
    };
    let resource = allocated_resource(Cleanup::CloseHandle);
    let protection = CloseProtection(Arc::clone(&resource));
    let raw = resource.raw();
    unsafe {
        SetHandleInformation(
            HANDLE(raw as *mut c_void),
            HANDLE_FLAG_PROTECT_FROM_CLOSE.0,
            HANDLE_FLAG_PROTECT_FROM_CLOSE,
        )
    }
    .unwrap();
    reset();
    assert!(resource.close().is_err());
    assert_eq!(resource.raw(), raw);
    assert!(!resource.is_closed());
    unsafe {
        SetHandleInformation(
            HANDLE(raw as *mut c_void),
            HANDLE_FLAG_PROTECT_FROM_CLOSE.0,
            HANDLE_FLAGS(0),
        )
    }
    .unwrap();
    resource.close().unwrap();
    resource.close().unwrap();
    drop(protection);
    drop(resource);
    assert_eq!(
        cleanups(),
        vec![
            CleanupCall {
                kind: Cleanup::CloseHandle,
                value: raw,
                succeeded: false
            },
            CleanupCall {
                kind: Cleanup::CloseHandle,
                value: raw,
                succeeded: true
            },
        ]
    );
}

#[test]
#[cfg(target_pointer_width = "64")]
fn graphics_retains_image_through_close_consumption_and_drop() {
    let context_plan = image_graphics_plan();
    let consume = |entry: &str, cleanup| {
        unsafe {
            CallPlan::new(CallPlanSpec {
                dll: "gdiplus.dll".into(),
                entry_point: entry.into(),
                parameters: vec![Parameter {
                    resource_cleanup: cleanup,
                    consumes_resource: true,
                    ..Parameter::input(Type::Handle, false)
                }],
                parameter_aggregates: vec![None],
                return_type: Some(Type::I32),
                return_cleanup: Cleanup::None,
                success_rule: SuccessRule::ReturnZero,
                capture_last_error: false,
                calling_convention: CallingConvention::System,
                return_aggregate: None,
            })
        }
        .unwrap()
    };
    let dispose = consume("GdipDisposeImage", Cleanup::GdipDisposeImage);
    let delete = consume("GdipDeleteGraphics", Cleanup::GdipDeleteGraphics);
    for close_by_call in [false, true] {
        let (image, _context) = allocated_resource_with_context(Cleanup::GdipDisposeImage);
        let input = Value::Resource(image.clone());
        let result = unsafe { context_plan.invoke(std::slice::from_ref(&input)) }.unwrap();
        let Value::Resource(graphics) = &result.outputs[0] else {
            panic!("expected graphics")
        };
        assert!(image.close().unwrap_err().message().contains("dependent"));
        assert!(
            unsafe { dispose.invoke(std::slice::from_ref(&input)) }
                .unwrap_err()
                .message()
                .contains("dependent")
        );
        assert_eq!(
            image.lease(Cleanup::GdipDisposeImage).unwrap().raw(),
            image.raw()
        );
        if close_by_call {
            assert!(
                unsafe { delete.invoke(&[Value::Resource(graphics.clone())]) }
                    .unwrap()
                    .succeeded
            );
        } else {
            graphics.close().unwrap();
        }
        image.close().unwrap();
        assert!(unsafe { context_plan.invoke(&[input]) }.is_err());
    }

    let (image, context) = allocated_resource_with_context(Cleanup::GdipDisposeImage);
    let image_raw = image.raw();
    let result = unsafe { context_plan.invoke(&[Value::Resource(image.clone())]) }.unwrap();
    let Value::Resource(graphics) = &result.outputs[0] else {
        panic!("expected graphics")
    };
    let graphics_raw = graphics.raw();
    context
        .as_ref()
        .unwrap()
        ._subsystem
        .as_ref()
        .unwrap()
        .close()
        .unwrap();
    reset();
    drop(image);
    assert!(cleanups().is_empty());
    assert_eq!(subsystem::lease_count(subsystem::SubsystemKind::GdiPlus), 2);
    drop(result);
    assert_eq!(
        cleanups(),
        vec![
            CleanupCall {
                kind: Cleanup::GdipDeleteGraphics,
                value: graphics_raw,
                succeeded: true
            },
            CleanupCall {
                kind: Cleanup::GdipDisposeImage,
                value: image_raw,
                succeeded: true
            },
        ]
    );
    assert_eq!(subsystem::lease_count(subsystem::SubsystemKind::GdiPlus), 0);
}

#[cfg(target_pointer_width = "64")]
fn image_graphics_plan() -> Arc<CallPlan> {
    let spec = CallPlanSpec {
        dll: "gdiplus.dll".into(),
        entry_point: "GdipGetImageGraphicsContext".into(),
        parameters: vec![
            Parameter {
                resource_cleanup: Cleanup::GdipDisposeImage,
                ..Parameter::input(Type::Handle, false)
            },
            Parameter::output(Type::Handle, Cleanup::GdipDeleteGraphics),
        ],
        parameter_aggregates: vec![None, None],
        return_type: Some(Type::I32),
        return_cleanup: Cleanup::None,
        success_rule: SuccessRule::ReturnZero,
        capture_last_error: false,
        calling_convention: CallingConvention::System,
        return_aggregate: None,
    };
    let mut contract = contract::resolve(&spec, &CallContract::default()).unwrap();
    contract
        .results
        .iter_mut()
        .find(|r| r.target == ResultTarget::Parameter { index: 1 })
        .unwrap()
        .on_failure = ResultPolicy::Undefined {};
    let contract = CallContract::current(
        contract.results,
        vec![ResourceEffect::RetainParent {
            output_parameter: 1,
            parent_parameter: 0,
        }],
    );
    unsafe { CallPlan::new_with_contract(spec, contract) }.unwrap()
}

#[test]
#[cfg(target_pointer_width = "64")]
fn failed_or_null_graphics_output_never_retains_parent() {
    unsafe extern "system" fn fail(_: *mut c_void, out: *mut *mut c_void) -> i32 {
        DISPATCHES.set(DISPATCHES.get() + 1);
        unsafe { *out = std::ptr::dangling_mut() };
        2
    }
    unsafe extern "system" fn null(_: *mut c_void, out: *mut *mut c_void) -> i32 {
        DISPATCHES.set(DISPATCHES.get() + 1);
        unsafe { *out = std::ptr::null_mut() };
        0
    }
    for function in [fail, null] {
        let mut plan = Arc::try_unwrap(image_graphics_plan()).unwrap();
        plan.function = function as *const () as usize;
        let (image, _context) = allocated_resource_with_context(Cleanup::GdipDisposeImage);
        DISPATCHES.set(0);
        assert!(unsafe { plan.invoke(&[Value::Handle(image.raw())]) }.is_err());
        let result = unsafe { plan.invoke(&[Value::Resource(image.clone())]) }.unwrap();
        assert!(!matches!(result.outputs[0], Value::Resource(_)));
        image.close().unwrap();
        assert!(unsafe { plan.invoke(&[Value::Resource(image)]) }.is_err());
        assert_eq!(DISPATCHES.get(), 1);
    }
}

#[test]
fn gdiplus_resource_retains_subsystem_until_closed_after_context_close() {
    let _gdip_lock = GDIPLUS_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert_eq!(subsystem::lease_count(subsystem::SubsystemKind::GdiPlus), 0);
    // Adopting a GDI+ resource without an active GDI+ subsystem fails closed.
    assert!(
        unsafe { OwnedResource::adopt(0x1234, Cleanup::GdipDeletePath) }
            .unwrap_err()
            .message()
            .contains("GDI+")
    );

    let context =
        subsystem::SubsystemContext::initialize(subsystem::SubsystemKind::GdiPlus).unwrap();
    assert_eq!(subsystem::lease_count(subsystem::SubsystemKind::GdiPlus), 1);
    let module = unsafe { SystemModule::cached("gdiplus.dll") }.unwrap();
    type CreatePathFn = unsafe extern "system" fn(i32, *mut *mut c_void) -> i32;
    let create_path: CreatePathFn =
        unsafe { std::mem::transmute(module.export(c"GdipCreatePath").unwrap()) };
    let mut raw_ptr = std::ptr::null_mut();
    assert_eq!(unsafe { create_path(0, &mut raw_ptr) }, 0);
    assert!(!raw_ptr.is_null());
    let raw = raw_ptr as usize;

    let path = unsafe { OwnedResource::adopt(raw, Cleanup::GdipDeletePath) }.unwrap();
    assert_eq!(subsystem::lease_count(subsystem::SubsystemKind::GdiPlus), 2);

    // Closing SubsystemContext while the owned GDI+ object is alive keeps GDI+ active.
    context.close().unwrap();
    assert!(context.closed());
    assert!(subsystem::is_active(subsystem::SubsystemKind::GdiPlus));
    assert_eq!(subsystem::lease_count(subsystem::SubsystemKind::GdiPlus), 1);

    // Closing the GDI+ resource executes GdipDeletePath while GDI+ is still retained,
    // then drops the final retention lease and runs GdiplusShutdown.
    reset();
    path.close().unwrap();
    assert!(path.is_closed());
    assert_eq!(
        cleanups(),
        vec![CleanupCall {
            kind: Cleanup::GdipDeletePath,
            value: raw,
            succeeded: true,
        }]
    );
    assert!(!subsystem::is_active(subsystem::SubsystemKind::GdiPlus));
    assert_eq!(subsystem::lease_count(subsystem::SubsystemKind::GdiPlus), 0);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn owned_string_outputs_decode_and_free_immediately_including_null_and_failure_cleanup() {
    use windows::Win32::System::Com::CoTaskMemAlloc;
    use windows::Win32::System::Memory::{LMEM_FIXED, LocalAlloc};

    unsafe extern "system" fn produce_cotask_wide(out: *mut *mut u16) -> i32 {
        let text: Vec<u16> = "C:\\Windows\\System32\0".encode_utf16().collect();
        let bytes = text.len() * 2;
        let ptr = unsafe { CoTaskMemAlloc(bytes) }.cast::<u16>();
        assert!(!ptr.is_null());
        unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), ptr, text.len()) };
        unsafe { *out = ptr };
        0
    }

    unsafe extern "system" fn produce_local_ansi(out: *mut *mut u8) -> i32 {
        let text = b"S-1-5-18\0";
        let ptr = unsafe { LocalAlloc(LMEM_FIXED, text.len()) }.unwrap().0 as *mut u8;
        unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), ptr, text.len()) };
        unsafe { *out = ptr };
        1
    }

    unsafe extern "system" fn produce_null(out: *mut *mut u16) -> i32 {
        unsafe { *out = std::ptr::null_mut() };
        1
    }

    unsafe extern "system" fn produce_invalid_utf16(out: *mut *mut u16) -> i32 {
        let bad = [0xD800u16, 0x0041u16, 0u16];
        let ptr = unsafe { LocalAlloc(LMEM_FIXED, bad.len() * 2) }.unwrap().0 as *mut u16;
        unsafe { std::ptr::copy_nonoverlapping(bad.as_ptr(), ptr, bad.len()) };
        unsafe { *out = ptr };
        1
    }

    unsafe extern "system" fn fail_with_dirty_local_wide(out: *mut *mut u16) -> i32 {
        let text: Vec<u16> = "dirty-on-failure\0".encode_utf16().collect();
        let ptr = unsafe { LocalAlloc(LMEM_FIXED, text.len() * 2) }.unwrap().0 as *mut u16;
        unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), ptr, text.len()) };
        unsafe { *out = ptr };
        0 // FALSE -> failure
    }

    unsafe extern "system" fn fail_with_hresult(out: *mut *mut u16) -> i32 {
        if !unsafe { *out }.is_null() {
            return 0x8000_FFFFu32 as i32;
        }
        // Decoding this allocation would mask the failing HRESULT.
        unsafe { produce_invalid_utf16(out) };
        0x8007_0006u32 as i32
    }

    let make_plan = |func: usize,
                     typ: Type,
                     cleanup: Cleanup,
                     nullable: bool,
                     success_rule: SuccessRule,
                     on_failure: ResultPolicy| {
        let mut p = Parameter::output(typ, cleanup);
        p.nullable = nullable;
        let contract = CallContract::current(
            vec![
                ResultContract {
                    target: ResultTarget::Return {},
                    on_success: ResultPolicy::delivered(ResultOwnership::Value {}),
                    on_failure: ResultPolicy::delivered(ResultOwnership::Value {}),
                    overrides: Vec::new(),
                },
                ResultContract {
                    target: ResultTarget::Parameter { index: 0 },
                    on_success: ResultPolicy::delivered(ResultOwnership::Owned {
                        cleanup: cleanup.into(),
                    }),
                    on_failure,
                    overrides: Vec::new(),
                },
            ],
            Vec::new(),
        );
        let mut plan = Arc::try_unwrap(
            unsafe {
                CallPlan::new_with_contract(
                    CallPlanSpec {
                        dll: "kernel32.dll".into(),
                        entry_point: "GetLastError".into(),
                        parameters: vec![p],
                        return_type: Some(Type::I32),
                        return_cleanup: Cleanup::None,
                        success_rule,
                        capture_last_error: false,
                        calling_convention: CallingConvention::System,
                        parameter_aggregates: vec![None],
                        return_aggregate: None,
                    },
                    contract,
                )
            }
            .unwrap(),
        )
        .unwrap();
        plan.function = func;
        plan.recompute_fast_flags();
        Arc::new(plan)
    };

    // 1. CoTaskMemFree wide string -> decoded + immediately freed once.
    let plan = make_plan(
        produce_cotask_wide as *const () as usize,
        Type::OwnedWideString,
        Cleanup::CoTaskMemFree,
        false,
        SuccessRule::ReturnZero,
        ResultPolicy::discarded(ResultOwnership::Owned {
            cleanup: dynwinrt_win32_contracts::Cleanup::CoTaskMemFree,
        }),
    );
    reset();
    let result = unsafe { plan.invoke(&[]) }.unwrap();
    assert!(result.succeeded);
    assert!(matches!(&result.outputs[0], Value::String(s) if s == "C:\\Windows\\System32"));
    let calls = cleanups();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].kind, Cleanup::CoTaskMemFree);
    assert!(calls[0].succeeded);

    // 2. LocalFree ANSI string -> decoded + immediately freed once.
    let plan = make_plan(
        produce_local_ansi as *const () as usize,
        Type::OwnedAnsiString,
        Cleanup::LocalFree,
        false,
        SuccessRule::ReturnNonZero,
        ResultPolicy::discarded(ResultOwnership::Owned {
            cleanup: dynwinrt_win32_contracts::Cleanup::LocalFree,
        }),
    );
    reset();
    let result = unsafe { plan.invoke(&[]) }.unwrap();
    assert!(matches!(&result.outputs[0], Value::String(s) if s == "S-1-5-18"));
    let calls = cleanups();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].kind, Cleanup::LocalFree);

    // 3. Nullable NULL -> Value::Null; non-nullable NULL -> fails closed.
    let nullable_plan = make_plan(
        produce_null as *const () as usize,
        Type::OwnedWideString,
        Cleanup::LocalFree,
        true,
        SuccessRule::ReturnNonZero,
        ResultPolicy::discarded(ResultOwnership::Owned {
            cleanup: dynwinrt_win32_contracts::Cleanup::LocalFree,
        }),
    );
    let result = unsafe { nullable_plan.invoke(&[]) }.unwrap();
    assert!(matches!(result.outputs[0], Value::Null));

    let required_plan = make_plan(
        produce_null as *const () as usize,
        Type::OwnedWideString,
        Cleanup::LocalFree,
        false,
        SuccessRule::ReturnNonZero,
        ResultPolicy::discarded(ResultOwnership::Owned {
            cleanup: dynwinrt_win32_contracts::Cleanup::LocalFree,
        }),
    );
    assert!(unsafe { required_plan.invoke(&[]) }.is_err());

    // 4. Decode failure (ill-formed UTF-16) still immediately frees native pointer!
    let bad_plan = make_plan(
        produce_invalid_utf16 as *const () as usize,
        Type::OwnedWideString,
        Cleanup::LocalFree,
        false,
        SuccessRule::ReturnNonZero,
        ResultPolicy::discarded(ResultOwnership::Owned {
            cleanup: dynwinrt_win32_contracts::Cleanup::LocalFree,
        }),
    );
    reset();
    let err = unsafe { bad_plan.invoke(&[]) }.unwrap_err();
    assert!(err.message().contains("UTF-16"));
    assert!(err.cleanup_failures().is_empty());
    let calls = cleanups();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].kind, Cleanup::LocalFree);
    assert!(calls[0].succeeded);

    // GetThreadDescription has a required success output but only a cleanup obligation on failure.
    let hresult_plan = make_plan(
        fail_with_hresult as *const () as usize,
        Type::OwnedWideString,
        Cleanup::LocalFree,
        false,
        SuccessRule::SignedNonNegative,
        ResultPolicy::discarded(ResultOwnership::Owned {
            cleanup: dynwinrt_win32_contracts::Cleanup::LocalFree,
        }),
    );
    reset();
    let result = unsafe { hresult_plan.invoke(&[]) }.unwrap();
    assert!(!result.succeeded);
    assert!(matches!(result.return_value, Some(Value::I32(hr)) if hr == 0x8007_0006u32 as i32));
    assert_eq!(result.last_error, None);
    assert!(matches!(result.outputs[0], Value::Discarded));
    let calls = cleanups();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].kind, Cleanup::LocalFree);
    assert!(calls[0].succeeded);

    unsafe extern "system" fn fail_with_sentinel_pointer(out: *mut *mut u16) -> i32 {
        // Non-zero sentinel pointer that is NOT a valid LocalAlloc heap block:
        // under ResultPolicy::Undefined, cleanup MUST NOT be invoked on it.
        unsafe { *out = 0xDEAD_BEEFusize as *mut u16 };
        0 // FALSE -> failure
    }

    // 5a. Explicit DiscardOwned failure policy frees a dirty allocated pointer on failure.
    let discard_plan = make_plan(
        fail_with_dirty_local_wide as *const () as usize,
        Type::OwnedWideString,
        Cleanup::LocalFree,
        true,
        SuccessRule::ReturnNonZero,
        ResultPolicy::discarded(ResultOwnership::Owned {
            cleanup: dynwinrt_win32_contracts::Cleanup::LocalFree,
        }),
    );
    reset();
    let result = unsafe { discard_plan.invoke(&[]) }.unwrap();
    assert!(!result.succeeded);
    assert!(matches!(result.outputs[0], Value::Discarded));
    let calls = cleanups();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].kind, Cleanup::LocalFree);
    assert!(calls[0].succeeded);

    // 5b. Undefined failure policy MUST NOT invoke allocator cleanup on an unverified slot!
    let undefined_plan = make_plan(
        fail_with_sentinel_pointer as *const () as usize,
        Type::OwnedWideString,
        Cleanup::LocalFree,
        true,
        SuccessRule::ReturnNonZero,
        ResultPolicy::Undefined {},
    );
    reset();
    let result = unsafe { undefined_plan.invoke(&[]) }.unwrap();
    assert!(!result.succeeded);
    assert!(matches!(result.outputs[0], Value::Unavailable));
    assert!(
        cleanups().is_empty(),
        "ResultPolicy::Undefined must never invoke LocalFree/CoTaskMemFree on failure"
    );
}

#[cfg(target_pointer_width = "64")]
#[test]
fn aggregate_retained_handles_and_owned_bytes_enforce_borrow_leases_and_single_cleanup() {
    use windows::Win32::System::Memory::{LMEM_FIXED, LocalAlloc};

    // 1. Aggregate with two borrowed handle fields sharing the same OwnedResource
    //    (e.g. STARTUPINFOW hStdOutput + hStdError = same pipe write handle).
    let two_handle_desc = r#"{"name":"TestStartup","kind":"struct","outputFields":[],"x64":{"size":16,"alignment":8,"fields":[{"name":"hOut","offset":0,"count":1,"type":{"kind":"handle","cleanup":"none"}},{"name":"hErr","offset":8,"count":1,"type":{"kind":"handle","cleanup":"none"}}]}}"#;
    let parsed = descriptor::AggregateDescriptor::parse(two_handle_desc).unwrap();
    let agg = parsed.create_buffer(None).unwrap();
    let event = allocated_resource(Cleanup::CloseHandle);
    let raw = event.raw();
    parsed
        .write_borrowed_handle(&agg, "hOut", raw, Some(Arc::clone(&event)))
        .unwrap();
    parsed
        .write_borrowed_handle(&agg, "hErr", raw, Some(Arc::clone(&event)))
        .unwrap();
    // Raw writes overlapping a retained borrowed handle slot fail closed.
    assert!(agg.write(0, &0usize.to_le_bytes()).is_err());

    unsafe extern "system" fn read_two_handles(ptr: *const usize) -> i32 {
        let a = unsafe { *ptr };
        let b = unsafe { *ptr.add(1) };
        i32::from(a != 0 && a == b)
    }

    let mut plan = Arc::try_unwrap(
        unsafe {
            CallPlan::new(CallPlanSpec {
                dll: "kernel32.dll".into(),
                entry_point: "GetLastError".into(),
                parameters: vec![Parameter::input(Type::Pointer, false)],
                return_type: Some(Type::Bool32),
                return_cleanup: Cleanup::None,
                success_rule: SuccessRule::ReturnNonZero,
                capture_last_error: false,
                calling_convention: CallingConvention::System,
                parameter_aggregates: vec![None],
                return_aggregate: None,
            })
        }
        .unwrap(),
    )
    .unwrap();
    plan.function = read_two_handles as *const () as usize;
    plan.recompute_fast_flags();
    let plan = Arc::new(plan);

    let res = unsafe { plan.invoke(&[Value::AggregatePointer(Arc::clone(&agg))]) }.unwrap();
    assert!(matches!(res.return_value, Some(Value::Bool(true))));

    // Simultaneous borrow (via aggregate) + consume (direct arg) fails closed before dispatch.
    let mut consume_param = Parameter::input(Type::Handle, false);
    consume_param.consumes_resource = true;
    consume_param.resource_cleanup = Cleanup::CloseHandle;
    let conflict_plan = unsafe {
        CallPlan::new(CallPlanSpec {
            dll: "kernel32.dll".into(),
            entry_point: "GetLastError".into(),
            parameters: vec![Parameter::input(Type::Pointer, false), consume_param],
            return_type: Some(Type::U32),
            return_cleanup: Cleanup::None,
            success_rule: SuccessRule::Always,
            capture_last_error: false,
            calling_convention: CallingConvention::System,
            parameter_aggregates: vec![None, None],
            return_aggregate: None,
        })
    }
    .unwrap();
    let conflict = unsafe {
        conflict_plan.invoke(&[
            Value::AggregatePointer(Arc::clone(&agg)),
            Value::Resource(Arc::clone(&event)),
        ])
    }
    .unwrap_err();
    assert!(
        conflict.message().contains("borrowed"),
        "{}",
        conflict.message()
    );

    // Closing the borrowed handle before invoking fails closed before dispatch!
    event.close().unwrap();
    let closed_err =
        unsafe { plan.invoke(&[Value::AggregatePointer(Arc::clone(&agg))]) }.unwrap_err();
    assert!(
        closed_err.message().contains("closed"),
        "{}",
        closed_err.message()
    );

    // 2. Owned byte buffer output field (CRYPT_INTEGER_BLOB-shaped: cbData + pbData LocalFree).
    let blob_desc = r#"{"name":"TestBlob","kind":"struct","outputFields":["cbData","pbData"],"x64":{"size":16,"alignment":8,"fields":[{"name":"cbData","offset":0,"count":1,"type":{"kind":"u32"}},{"name":"pbData","offset":8,"count":1,"type":{"kind":"pointer","cleanup":"localFree"}}]}}"#;
    let blob_parsed = descriptor::AggregateDescriptor::parse(blob_desc).unwrap();

    #[repr(C)]
    struct TestBlob {
        cb: u32,
        pb: *mut u8,
    }
    unsafe extern "system" fn fill_blob(out: *mut TestBlob) -> i32 {
        let payload = b"dpapi-payload-123";
        let mem = unsafe { LocalAlloc(LMEM_FIXED, payload.len()) }.unwrap().0 as *mut u8;
        unsafe { std::ptr::copy_nonoverlapping(payload.as_ptr(), mem, payload.len()) };
        unsafe {
            (*out).cb = payload.len() as u32;
            (*out).pb = mem;
        }
        1
    }

    let blob_contract = CallContract::current(
        vec![
            ResultContract {
                target: ResultTarget::Return {},
                on_success: ResultPolicy::delivered(ResultOwnership::Value {}),
                on_failure: ResultPolicy::delivered(ResultOwnership::Value {}),
                overrides: Vec::new(),
            },
            ResultContract {
                target: ResultTarget::AggregateField {
                    parameter: 0,
                    field: 0,
                },
                on_success: ResultPolicy::delivered(ResultOwnership::Value {}),
                on_failure: ResultPolicy::Undefined {},
                overrides: Vec::new(),
            },
            ResultContract {
                target: ResultTarget::AggregateField {
                    parameter: 0,
                    field: 1,
                },
                on_success: ResultPolicy::delivered(ResultOwnership::Owned {
                    cleanup: dynwinrt_win32_contracts::Cleanup::LocalFree,
                }),
                on_failure: ResultPolicy::Undefined {},
                overrides: Vec::new(),
            },
        ],
        Vec::new(),
    );
    let mut blob_plan = Arc::try_unwrap(
        unsafe {
            CallPlan::new_with_contract_and_pointees(
                CallPlanSpec {
                    dll: "kernel32.dll".into(),
                    entry_point: "GetLastError".into(),
                    parameters: vec![Parameter::input(Type::Pointer, false)],
                    return_type: Some(Type::Bool32),
                    return_cleanup: Cleanup::None,
                    success_rule: SuccessRule::ReturnNonZero,
                    capture_last_error: false,
                    calling_convention: CallingConvention::System,
                    parameter_aggregates: vec![None],
                    return_aggregate: None,
                },
                blob_contract,
                vec![Some(Arc::clone(blob_parsed.pointer_layout()))],
            )
        }
        .unwrap(),
    )
    .unwrap();
    blob_plan.function = fill_blob as *const () as usize;
    blob_plan.recompute_fast_flags();
    let blob_plan = Arc::new(blob_plan);

    let blob = blob_parsed.create_buffer(None).unwrap();
    reset();
    let call = unsafe { blob_plan.invoke(&[Value::AggregatePointer(Arc::clone(&blob))]) }.unwrap();
    assert!(call.succeeded);
    let extracted = blob_parsed
        .take_result_owned_bytes(&blob, "pbData", "cbData", "localFree")
        .unwrap()
        .expect("owned bytes");
    assert_eq!(extracted, b"dpapi-payload-123");
    let calls = cleanups();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].kind, Cleanup::LocalFree);
    // Second take returns None (fields zeroed, no double-free).
    assert_eq!(
        blob_parsed
            .take_result_owned_bytes(&blob, "pbData", "cbData", "localFree")
            .unwrap(),
        None
    );

    // Dropping an untaken blob automatically frees pbData via LocalFree once.
    let untaken = blob_parsed.create_buffer(None).unwrap();
    reset();
    unsafe { blob_plan.invoke(&[Value::AggregatePointer(Arc::clone(&untaken))]) }.unwrap();
    assert!(cleanups().is_empty());
    drop(untaken);
    let calls = cleanups();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].kind, Cleanup::LocalFree);
}

#[test]
#[cfg(target_pointer_width = "64")]
fn duplicate_aliases_reject_before_dispatch_and_distinct_handles_lock_in_one_order() {
    extern "system" fn compare(first: *mut c_void, second: *mut c_void) -> i32 {
        DISPATCHES.set(DISPATCHES.get() + 1);
        i32::from(first != second)
    }
    let a = allocated_resource(Cleanup::CloseHandle);
    let b = allocated_resource(Cleanup::CloseHandle);
    let mut parameter = Parameter::input(Type::Handle, false);
    parameter.resource_cleanup = Cleanup::CloseHandle;
    let plan = super::tests::fake_plan(
        compare as *const () as usize,
        vec![parameter; 2],
        Some(Type::Bool32),
        vec![None; 2],
        None,
    );
    reset();
    assert!(
        unsafe {
            plan.invoke(&[
                Value::Resource(Arc::clone(&a)),
                Value::Resource(Arc::clone(&a)),
            ])
        }
        .unwrap_err()
        .message()
        .contains("multiple parameters")
    );
    assert_eq!(DISPATCHES.get(), 0);
    assert!(OBSERVED.with(|observed| observed.borrow().locks.is_empty()));
    let mut expected = vec![Arc::as_ptr(&a) as usize, Arc::as_ptr(&b) as usize];
    expected.sort_unstable();
    for (first, second) in [(&a, &b), (&b, &a)] {
        OBSERVED.with(|observed| observed.borrow_mut().locks.clear());
        let result = unsafe {
            plan.invoke(&[
                Value::Resource(Arc::clone(first)),
                Value::Resource(Arc::clone(second)),
            ])
        }
        .unwrap();
        assert!(matches!(result.return_value, Some(Value::Bool(true))));
        assert_eq!(
            OBSERVED.with(|observed| observed.borrow().locks.clone()),
            expected
        );
    }
    assert_eq!(DISPATCHES.get(), 2);
    a.close().unwrap();
    b.close().unwrap();
}

#[test]
fn async_leases_keep_resources_open_and_active_counts_balance_once() {
    let resource = allocated_resource(Cleanup::CloseHandle);
    let weak = Arc::downgrade(&resource);
    reset();
    assert!(resource.async_lease(Cleanup::GlobalFree).is_err());
    assert!(!resource.has_async_leases());
    let mut first = resource.async_lease(Cleanup::CloseHandle).unwrap();
    let mut second = resource.async_lease(Cleanup::CloseHandle).unwrap();
    first.mark_active();
    first.mark_active();
    second.mark_active();
    assert_eq!(resource.active_async_io_count(), 2);
    assert_eq!(resource.async_lease_count(), 2);
    assert!(resource.close().is_err());
    first.mark_inactive();
    first.mark_inactive();
    assert_eq!(resource.active_async_io_count(), 1);
    drop(first);
    assert_eq!(resource.async_lease_count(), 1);
    let raw = resource.raw();
    drop(resource);
    assert!(weak.upgrade().is_some());
    assert!(cleanups().is_empty());
    second.mark_inactive();
    drop(second);
    assert!(weak.upgrade().is_none());
    assert_eq!(
        cleanups(),
        vec![CleanupCall {
            kind: Cleanup::CloseHandle,
            value: raw,
            succeeded: true
        },]
    );
}

#[test]
#[cfg(target_pointer_width = "64")]
fn consumption_requires_ownership_and_native_success_and_rejects_reuse() {
    use windows::Win32::Foundation::{
        HANDLE_FLAG_PROTECT_FROM_CLOSE, HANDLE_FLAGS, SetHandleInformation,
    };
    extern "system" fn close(handle: *mut c_void) -> i32 {
        DISPATCHES.set(DISPATCHES.get() + 1);
        i32::from(unsafe { CloseHandle(HANDLE(handle)) }.is_ok())
    }
    let resource = allocated_resource(Cleanup::CloseHandle);
    let protection = CloseProtection(Arc::clone(&resource));
    let raw = resource.raw();
    let parameter = Parameter {
        consumes_resource: true,
        resource_cleanup: Cleanup::CloseHandle,
        ..Parameter::input(Type::Handle, false)
    };
    let plan = policy(
        super::tests::fake_plan(
            close as *const () as usize,
            vec![parameter],
            Some(Type::Bool32),
            vec![None],
            None,
        ),
        SuccessRule::ReturnNonZero,
        Cleanup::None,
    );
    reset();
    assert!(
        unsafe { plan.invoke(&[Value::Handle(raw)]) }
            .unwrap_err()
            .message()
            .contains("managed resource")
    );
    assert_eq!(DISPATCHES.get(), 0);
    unsafe {
        SetHandleInformation(
            HANDLE(raw as *mut c_void),
            HANDLE_FLAG_PROTECT_FROM_CLOSE.0,
            HANDLE_FLAG_PROTECT_FROM_CLOSE,
        )
    }
    .unwrap();
    let failed = unsafe { plan.invoke(&[Value::Resource(Arc::clone(&resource))]) }.unwrap();
    assert!(!failed.succeeded);
    assert!(matches!(failed.return_value, Some(Value::Bool(false))));
    assert_eq!(resource.raw(), raw);
    unsafe {
        SetHandleInformation(
            HANDLE(raw as *mut c_void),
            HANDLE_FLAG_PROTECT_FROM_CLOSE.0,
            HANDLE_FLAGS(0),
        )
    }
    .unwrap();
    let closed = unsafe { plan.invoke(&[Value::Resource(Arc::clone(&resource))]) }.unwrap();
    assert!(closed.succeeded);
    assert!(resource.is_closed());
    assert!(
        unsafe { plan.invoke(&[Value::Resource(Arc::clone(&resource))]) }
            .unwrap_err()
            .message()
            .contains("closed")
    );
    assert_eq!(DISPATCHES.get(), 2);
    resource.close().unwrap();
    drop(protection);
    drop(resource);
    assert!(cleanups().is_empty());
}

#[test]
fn required_pointer_categories_reject_null_bits_without_rejecting_handle_sentinels() {
    for (typ, null) in [
        (Type::Pointer, Value::Pointer(std::ptr::null_mut())),
        (Type::FunctionPointer, Value::FunctionPointer(0)),
    ] {
        assert!(
            value_to_abi(typ, &null, false, Cleanup::None, None, None).is_err(),
            "{typ:?}"
        );
        assert!(value_to_abi(typ, &Value::Null, false, Cleanup::None, None, None).is_err());
        assert!(matches!(
            value_to_abi(typ, &null, true, Cleanup::None, None, None).unwrap(),
            AbiValue::Pointer(pointer) if pointer.is_null()
        ));
        assert!(value_to_abi(typ, &Value::Null, true, Cleanup::None, None, None).is_ok());
    }
    assert!(
        value_to_abi(
            Type::Handle,
            &Value::Handle(0),
            false,
            Cleanup::None,
            None,
            None
        )
        .is_ok()
    );
    assert!(
        value_to_abi(
            Type::Handle,
            &Value::Handle(usize::MAX),
            false,
            Cleanup::None,
            None,
            None
        )
        .is_ok()
    );
    let layout = NativeAggregatePointerLayout::new("Tests.LockedPtr".into(), 8, 8, vec![]).unwrap();
    let buffer = NativeAggregateBuffer::new(layout, None).unwrap();
    assert!(
        value_to_abi(
            Type::Pointer,
            &Value::AggregatePointer(Arc::clone(&buffer)),
            false,
            Cleanup::None,
            None,
            None
        )
        .unwrap_err()
        .message()
        .contains("no active storage lock")
    );
}

#[test]
#[cfg(target_pointer_width = "64")]
fn invalid_plan_contracts_fail_before_module_loading_or_native_dispatch() {
    let base = || CallPlanSpec {
        dll: "kernel32.dll".into(),
        entry_point: "GetLastError".into(),
        parameters: Vec::new(),
        return_type: Some(Type::U32),
        return_cleanup: Cleanup::None,
        success_rule: SuccessRule::Always,
        capture_last_error: false,
        calling_convention: CallingConvention::System,
        parameter_aggregates: Vec::new(),
        return_aggregate: None,
    };
    let mutations: &[fn(&mut CallPlanSpec)] = &[
        |spec| spec.dll = r"..\kernel32.dll".into(),
        |spec| spec.entry_point = "GetLastError\0other".into(),
        |spec| spec.parameter_aggregates.push(None),
        |spec| {
            spec.parameters = vec![Parameter::input(Type::U32, false); 1025];
            spec.parameter_aggregates = vec![None; 1025];
        },
        |spec| spec.return_cleanup = Cleanup::CoTaskMemFree,
        |spec| {
            spec.return_type = None;
            spec.success_rule = SuccessRule::ReturnZero;
        },
        |spec| spec.success_rule = SuccessRule::HResultSucceeded,
        |spec| spec.success_rule = SuccessRule::ReturnValidHandle,
        |spec| spec.success_rule = SuccessRule::ReturnValidSocket,
        |spec| {
            spec.return_type = Some(Type::F64);
            spec.success_rule = SuccessRule::ReturnNonZero;
        },
        |spec| {
            spec.parameters.push(Parameter::input(Type::I32, true));
            spec.parameter_aggregates.push(None);
        },
        |spec| {
            let mut parameter = Parameter::input(Type::Pointer, false);
            parameter.cleanup = Cleanup::CoTaskMemFree;
            spec.parameters.push(parameter);
            spec.parameter_aggregates.push(None);
        },
        |spec| {
            let mut parameter = Parameter::input(Type::Handle, false);
            parameter.consumes_resource = true;
            spec.parameters.push(parameter);
            spec.parameter_aggregates.push(None);
        },
        |spec| {
            let mut parameter = Parameter::output(Type::Handle, Cleanup::None);
            parameter.resource_cleanup = Cleanup::CloseHandle;
            spec.parameters.push(parameter);
            spec.parameter_aggregates.push(None);
        },
    ];
    for (index, mutate) in mutations.iter().enumerate() {
        let mut spec = base();
        mutate(&mut spec);
        assert!(
            validate_spec(&spec).is_err(),
            "invalid contract case {index}"
        );
    }
}

#[test]
fn bounded_native_layout_rejects_invalid_identity_extent_and_alignment() {
    for (identity, size, alignment) in [
        ("", 8, 8),
        ("  ", 8, 8),
        ("Tests.Empty", 0, 8),
        ("Tests.Unaligned", 8, 0),
        ("Tests.NonPower", 12, 3),
        ("Tests.BadExtent", 12, 8),
        ("Tests.OverAligned", 16, 16),
    ] {
        assert!(
            NativeAggregateLayout::new(
                identity,
                size,
                alignment,
                FfiType::structure([FfiType::u64()]),
            )
            .is_err()
        );
    }
}

#[test]
fn simultaneous_close_and_lease_have_one_complete_ownership_outcome() {
    use std::sync::{Barrier, mpsc};
    use std::time::Duration;
    let resource = allocated_resource(Cleanup::CloseHandle);
    let start = Arc::new(Barrier::new(3));
    let (close_tx, close_rx) = mpsc::channel();
    let (lease_tx, lease_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let closer = Arc::clone(&resource);
    let close_start = Arc::clone(&start);
    let close_thread = std::thread::spawn(move || {
        close_start.wait();
        close_tx.send(closer.close().is_ok()).unwrap();
    });
    let borrower = Arc::clone(&resource);
    let lease_start = Arc::clone(&start);
    let lease_thread = std::thread::spawn(move || {
        lease_start.wait();
        let lease = borrower.async_lease(Cleanup::CloseHandle);
        lease_tx.send(lease.is_ok()).unwrap();
        let _ = release_rx.recv();
        drop(lease);
    });
    start.wait();
    let leased = lease_rx.recv_timeout(Duration::from_secs(5));
    let closed = close_rx.recv_timeout(Duration::from_secs(5));
    let still_owned = if leased.is_ok() && closed.is_ok() {
        Some(!resource.is_closed())
    } else {
        None
    };
    let _ = release_tx.send(());
    close_thread.join().unwrap();
    lease_thread.join().unwrap();
    let (leased, closed) = (leased.unwrap(), closed.unwrap());
    assert_ne!(leased, closed);
    assert_eq!(still_owned, Some(leased));
    assert!(!resource.has_async_leases());
    resource.close().unwrap();
    assert!(resource.is_closed());
}

#[test]
#[cfg(target_pointer_width = "64")]
fn direct_owned_returns_adopt_only_valid_success_and_borrowed_returns_never_cleanup() {
    extern "system" fn create(which: u32) -> *mut c_void {
        match which {
            0 => std::ptr::null_mut(),
            1 => usize::MAX as *mut c_void,
            _ => match unsafe {
                windows::Win32::System::Threading::CreateEventW(None, true, false, None)
            } {
                Ok(handle) => handle.0,
                Err(_) => std::ptr::null_mut(),
            },
        }
    }
    let plan = policy(
        super::tests::fake_plan(
            create as *const () as usize,
            vec![Parameter::input(Type::U32, false)],
            Some(Type::Handle),
            vec![None],
            None,
        ),
        SuccessRule::ReturnValidHandle,
        Cleanup::CloseHandle,
    );
    reset();
    for sentinel in [0, 1] {
        let failed = unsafe { plan.invoke(&[Value::U32(sentinel)]) }.unwrap();
        assert!(!failed.succeeded);
        assert!(matches!(failed.return_value, Some(Value::Handle(0))));
        drop(failed);
        assert!(cleanups().is_empty());
    }
    let result = unsafe { plan.invoke(&[Value::U32(2)]) }.unwrap();
    assert!(result.succeeded);
    let raw = result
        .return_value
        .as_ref()
        .unwrap()
        .resource()
        .unwrap()
        .raw();
    assert_ne!(raw, 0);
    drop(result);
    assert_eq!(
        cleanups(),
        vec![CleanupCall {
            kind: Cleanup::CloseHandle,
            value: raw,
            succeeded: true
        },]
    );

    extern "system" fn borrow(handle: *mut c_void) -> *mut c_void {
        handle
    }
    let owner = allocated_resource(Cleanup::CloseHandle);
    let raw = owner.raw();
    let borrowed = super::tests::fake_plan(
        borrow as *const () as usize,
        vec![Parameter::input(Type::Handle, false)],
        Some(Type::Handle),
        vec![None],
        None,
    );
    reset();
    let result = unsafe { borrowed.invoke(&[Value::Handle(raw)]) }.unwrap();
    assert!(matches!(result.return_value, Some(Value::Handle(value)) if value == raw));
    drop(result);
    assert!(cleanups().is_empty());
    assert_eq!(owner.raw(), raw);
    owner.close().unwrap();
    assert_eq!(
        cleanups(),
        vec![CleanupCall {
            kind: Cleanup::CloseHandle,
            value: raw,
            succeeded: true
        },]
    );
}
