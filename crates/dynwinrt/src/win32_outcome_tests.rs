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

fn allocated_resource(kind: Cleanup) -> Arc<OwnedResource> {
    let (resource, context) = allocated_resource_with_context(kind);
    assert!(
        context.is_none(),
        "use allocated_resource_with_context for subsystem-backed cleanups"
    );
    resource
}

struct TestResourceContext {
    _subsystem: Option<subsystem::SubsystemContext>,
    _winsock_lock: Option<std::sync::MutexGuard<'static, ()>>,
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
                _subsystem: Some(ws),
                _winsock_lock: Some(lock),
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
        Cleanup::None => panic!("test resource must have a real cleanup"),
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
        Cleanup::DeleteObject,
        Cleanup::DeleteDC,
        Cleanup::CertCloseStore,
        Cleanup::UnmapViewOfFile,
        Cleanup::NetApiBufferFree,
    ] {
        for explicit in [false, true] {
            let (resource, _context) = allocated_resource_with_context(kind);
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
