// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::ffi::c_void;
use std::{
    cell::Cell,
    ptr,
    thread::{self, ThreadId},
};

use windows_core::{GUID, HRESULT, IUnknown, Interface};

use crate::{
    MethodSignature, WinRTValue,
    native_callback::{CallbackAbiType, CallbackSignature},
    winrt_implementation::{MethodPlan, WinRtMethodDefinition},
};

use super::{DelegateCallback, E_FAIL, E_POINTER, validate_delegate_iid};

const RPC_E_WRONG_THREAD: HRESULT = HRESULT(0x8001010Eu32 as i32);

#[repr(C)]
struct DynamicDelegateVtbl {
    base: windows_core::IUnknown_Vtbl,
    invoke: *const c_void,
}

/// Whether native callers may synchronously enter a delegate from another thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DelegateThreadingPolicy {
    Agile,
    OwnerThread,
}

/// Owned outputs in signature order: explicit outputs, followed by the return.
pub type SignatureDelegateCallback =
    Box<dyn Fn(&[WinRTValue]) -> windows_core::Result<Vec<WinRTValue>> + Send + Sync>;

enum Callback {
    Legacy(DelegateCallback),
    Signature(SignatureDelegateCallback),
}

#[repr(C)]
struct SignatureDelegate {
    vtable: *const DynamicDelegateVtbl,
    ref_count: windows_core::imp::RefCount,
    iid: GUID,
    plan: MethodPlan,
    policy: DelegateThreadingPolicy,
    owner_thread: ThreadId,
    callback: Option<Callback>,
    _vtable: Box<DynamicDelegateVtbl>,
}

// The published plan/vtable are immutable, reference counts are atomic, and
// callbacks are Send + Sync. OwnerThread gates invocation, not native Release.
// The libffi signature is finalized before publication; invocations only read it
// and use call-local argument/output storage. Closure code lives in the shared cache.
unsafe impl Send for SignatureDelegate {}
unsafe impl Sync for SignatureDelegate {}

impl Drop for SignatureDelegate {
    fn drop(&mut self) {
        let callback = self.callback.take();
        crate::diagnostics::drop_ffi_unwind(
            callback,
            "[dynwinrt] panic while releasing a WinRT delegate callback",
        );
    }
}

impl SignatureDelegate {
    fn create(
        iid: GUID,
        signature: MethodSignature,
        policy: DelegateThreadingPolicy,
        callback: Callback,
    ) -> windows_core::Result<IUnknown> {
        validate_delegate_iid(iid)?;
        let plan = MethodPlan::new(WinRtMethodDefinition {
            name: "Invoke".into(),
            vtable_index: 3,
            signature,
        })?;
        let invoke = match plan.signature.parameters() {
            [] => Self::no_args as *const () as *const c_void,
            [CallbackAbiType::Pointer] => Self::one_pointer as *const () as *const c_void,
            [CallbackAbiType::Pointer, CallbackAbiType::Pointer] => {
                Self::two_pointers as *const () as *const c_void
            }
            _ => crate::native_callback::callback_code(
                3,
                plan.signature.clone(),
                Self::invoke_libffi,
            )
            .map_err(|message| {
                windows_core::Error::new(
                    E_FAIL,
                    format!("Cannot prepare WinRT delegate callback: {message}"),
                )
            })?,
        };
        let vtable = Box::new(DynamicDelegateVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::query_interface,
                AddRef: Self::add_ref,
                Release: Self::release,
            },
            invoke,
        });
        let delegate = Box::new(Self {
            vtable: ptr::from_ref(vtable.as_ref()),
            ref_count: windows_core::imp::RefCount::new(1),
            iid,
            plan,
            policy,
            owner_thread: thread::current().id(),
            callback: Some(callback),
            _vtable: vtable,
        });
        Ok(unsafe { IUnknown::from_raw(Box::into_raw(delegate).cast()) })
    }

    unsafe extern "system" fn query_interface(
        this: *mut c_void,
        iid: *const GUID,
        output: *mut *mut c_void,
    ) -> HRESULT {
        if output.is_null() {
            return E_POINTER;
        }
        unsafe { output.write(ptr::null_mut()) };
        if iid.is_null() {
            return E_POINTER;
        }
        let delegate = unsafe { &*this.cast::<Self>() };
        let iid = unsafe { *iid };
        if iid == IUnknown::IID
            || iid == delegate.iid
            || (delegate.policy == DelegateThreadingPolicy::Agile
                && iid == windows_core::imp::IAgileObject::IID)
        {
            unsafe {
                output.write(this);
                Self::add_ref(this);
            }
            HRESULT(0)
        } else if delegate.policy == DelegateThreadingPolicy::Agile
            && iid == windows_core::imp::IMarshal::IID
        {
            unsafe {
                delegate.ref_count.add_ref();
                windows_core::imp::marshaler(core::mem::transmute(this), output)
            }
        } else {
            HRESULT(0x80004002u32 as i32)
        }
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        unsafe { &*this.cast::<Self>() }.ref_count.add_ref()
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        let remaining = unsafe { &*this.cast::<Self>() }.ref_count.release();
        if remaining == 0 {
            crate::diagnostics::drop_ffi_unwind(
                unsafe { Box::from_raw(this.cast::<Self>()) },
                "[dynwinrt] panic while releasing a WinRT delegate callback",
            );
        }
        remaining
    }

    unsafe fn invoke(args: *const *const c_void) -> HRESULT {
        if args.is_null() || unsafe { (*args).is_null() } {
            return E_POINTER;
        }
        let this = unsafe { (*args).cast::<*mut c_void>().read_unaligned() };
        if this.is_null() {
            return E_POINTER;
        }
        unsafe { Self::add_ref(this) };
        let _pin = unsafe { IUnknown::from_raw(this) };
        let delegate = unsafe { &*this.cast::<Self>() };
        let status = Cell::new(HRESULT(0));
        let result = crate::diagnostics::catch_ffi_unwind(|| unsafe {
            delegate.plan.invoke(args, || {
                if delegate.policy == DelegateThreadingPolicy::OwnerThread
                    && delegate.owner_thread != thread::current().id()
                {
                    return Err(windows_core::Error::new(
                        RPC_E_WRONG_THREAD,
                        "A synchronous result delegate requires its creating thread",
                    ));
                }
                Ok(|inputs: &[WinRTValue]| {
                    match delegate
                        .callback
                        .as_ref()
                        .expect("pinned delegate callback")
                    {
                        Callback::Legacy(callback) => {
                            let hr = callback(inputs);
                            hr.ok()?;
                            status.set(hr);
                            Ok(Vec::new())
                        }
                        Callback::Signature(callback) => callback(inputs),
                    }
                })
            })
        });
        match result {
            Some(Ok(())) => status.get(),
            Some(Err(error)) => error.into(),
            None => {
                crate::diagnostics::stderr_ln!("[dynwinrt] panic in a WinRT delegate callback");
                E_FAIL
            }
        }
    }

    unsafe fn invoke_libffi(
        _slot: usize,
        _signature: &CallbackSignature,
        args: *const *const c_void,
        result: *mut c_void,
    ) {
        if !result.is_null() {
            unsafe { result.cast::<i32>().write(Self::invoke(args).0) };
        }
    }

    unsafe extern "system" fn no_args(this: *mut c_void) -> HRESULT {
        unsafe { Self::invoke([ptr::from_ref(&this).cast()].as_ptr()) }
    }

    unsafe extern "system" fn one_pointer(this: *mut c_void, value: *mut c_void) -> HRESULT {
        unsafe {
            Self::invoke([ptr::from_ref(&this).cast(), ptr::from_ref(&value).cast()].as_ptr())
        }
    }

    unsafe extern "system" fn two_pointers(
        this: *mut c_void,
        first: *mut c_void,
        second: *mut c_void,
    ) -> HRESULT {
        unsafe {
            Self::invoke(
                [
                    ptr::from_ref(&this).cast(),
                    ptr::from_ref(&first).cast(),
                    ptr::from_ref(&second).cast(),
                ]
                .as_ptr(),
            )
        }
    }
}

/// Create an IUnknown-rooted slot-3 delegate from a complete WinRT signature.
pub fn try_create_delegate_with_signature(
    iid: GUID,
    signature: MethodSignature,
    policy: DelegateThreadingPolicy,
    callback: SignatureDelegateCallback,
) -> crate::result::Result<IUnknown> {
    SignatureDelegate::create(iid, signature, policy, Callback::Signature(callback))
        .map_err(Into::into)
}

/// Create an IUnknown-rooted slot-3 delegate from a complete WinRT signature
/// and wrap it in a `WinRTValue::Object` with verified `(iid, is_inspectable = false)` provenance.
pub fn try_create_delegate_value_with_signature(
    iid: GUID,
    signature: MethodSignature,
    policy: DelegateThreadingPolicy,
    callback: SignatureDelegateCallback,
) -> crate::result::Result<WinRTValue> {
    try_create_delegate_with_signature(iid, signature, policy, callback).map(|delegate| {
        // Safety: `SignatureDelegate::create` validated `iid` and constructed a
        // delegate vtable implementing `iid` (`IUnknown`-rooted, not `IInspectable`).
        unsafe { WinRTValue::object_from_verified_abi(delegate, iid, false) }
    })
}

pub(super) fn create_legacy(
    iid: GUID,
    types: Vec<crate::TypeHandle>,
    callback: DelegateCallback,
) -> crate::result::Result<IUnknown> {
    let table = types
        .first()
        .map(|typ| typ.table().clone())
        .unwrap_or_else(crate::MetadataTable::new);
    let signature = types
        .into_iter()
        .fold(MethodSignature::new(&table), MethodSignature::add_in);
    SignatureDelegate::create(
        iid,
        signature,
        DelegateThreadingPolicy::Agile,
        Callback::Legacy(callback),
    )
    .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ArrayData, MetadataTable};
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows_core::{HSTRING, IUnknown_Vtbl};

    const IID: GUID = GUID::from_u128(0x2d687bc9_8072_4427_9e72_0ed043df65bc);

    #[repr(C)]
    struct MixedVtbl {
        base: IUnknown_Vtbl,
        invoke: unsafe extern "system" fn(
            *mut c_void,
            f32,
            f64,
            GUID,
            u64,
            *mut HSTRING,
            *mut f64,
        ) -> HRESULT,
    }

    #[test]
    fn full_delegate_preserves_mixed_register_inputs_and_all_outputs() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<SignatureDelegate>();
        let table = MetadataTable::new();
        let signature = MethodSignature::new(&table)
            .add_in(table.f32_type())
            .add_in(table.f64_type())
            .add_in(table.guid_type())
            .add_in(table.u64_type())
            .add_out(table.hstring())
            .add_out(table.f64_type());
        let delegate = try_create_delegate_with_signature(
            IID,
            signature,
            DelegateThreadingPolicy::Agile,
            Box::new(|values| {
                assert!(matches!(
                    values,
                    [
                        WinRTValue::F32(1.5),
                        WinRTValue::F64(2.5),
                        WinRTValue::Guid(IID),
                        WinRTValue::U64(u64::MAX),
                    ]
                ));
                Ok(vec![
                    WinRTValue::HString("owned result".into()),
                    WinRTValue::F64(4.0),
                ])
            }),
        )
        .unwrap();
        let vtable = unsafe { *delegate.as_raw().cast::<*const MixedVtbl>() };
        let mut text = HSTRING::new();
        let mut number = -1.0;
        unsafe {
            ((*vtable).invoke)(
                delegate.as_raw(),
                1.5,
                2.5,
                IID,
                u64::MAX,
                &mut text,
                &mut number,
            )
            .ok()
            .unwrap();
        }
        drop(delegate);
        assert_eq!(text, "owned result");
        assert_eq!(number, 4.0);
    }

    #[repr(C)]
    struct ArraysVtbl {
        base: IUnknown_Vtbl,
        invoke: unsafe extern "system" fn(
            *mut c_void,
            u32,
            *const i32,
            u32,
            *mut i32,
            *mut u32,
            *mut *mut HSTRING,
        ) -> HRESULT,
    }

    #[test]
    fn full_delegate_pass_fill_and_receive_arrays_publish_owned_outputs_atomically() {
        let table = MetadataTable::new();
        let integers = table.i32_type();
        let strings = table.hstring();
        let signature = MethodSignature::new(&table)
            .add_in(table.array(&integers))
            .add_out_fill(table.array(&integers))
            .add_out(table.array(&strings));
        for invalid in [false, true] {
            let integers = integers.clone();
            let strings = strings.clone();
            let delegate = try_create_delegate_with_signature(
                GUID::from_u128(0x128f3c07_7dbd_4c06_9890_e69944e036f1),
                signature.clone(),
                DelegateThreadingPolicy::Agile,
                Box::new(move |values| {
                    let [WinRTValue::Array(input), WinRTValue::U32(2)] = values else {
                        panic!("incorrect pass/fill callback inputs");
                    };
                    assert_eq!(input.len(), 3);
                    assert!(matches!(input.try_get(2).unwrap(), WinRTValue::I32(3)));
                    Ok(vec![
                        WinRTValue::Array(ArrayData::from_owned_values(
                            integers.clone(),
                            vec![WinRTValue::I32(7), WinRTValue::I32(8)],
                        )),
                        if invalid {
                            WinRTValue::I32(9)
                        } else {
                            WinRTValue::Array(ArrayData::from_owned_values(
                                strings.clone(),
                                vec![WinRTValue::HString("retained".into())],
                            ))
                        },
                    ])
                }),
            )
            .unwrap();
            let vtable = unsafe { *delegate.as_raw().cast::<*const ArraysVtbl>() };
            let input = [1, 2, 3];
            let mut filled = [-1; 2];
            let mut length = 99;
            let mut data = ptr::null_mut();
            let result = unsafe {
                ((*vtable).invoke)(
                    delegate.as_raw(),
                    3,
                    input.as_ptr(),
                    2,
                    filled.as_mut_ptr(),
                    &mut length,
                    &mut data,
                )
            };
            drop(delegate);
            if invalid {
                assert!(result.is_err());
                assert_eq!(filled, [0, 0]);
                assert_eq!(length, 0);
                assert!(data.is_null());
            } else {
                result.ok().unwrap();
                assert_eq!(filled, [7, 8]);
                assert_eq!(length, 1);
                unsafe {
                    assert_eq!(&*data, "retained");
                    ptr::drop_in_place(data);
                    CoTaskMemFree(Some(data.cast()));
                }
            }
        }
    }

    #[repr(C)]
    struct ResultVtbl {
        base: IUnknown_Vtbl,
        invoke: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
    }

    #[test]
    fn result_delegate_zeros_outputs_on_wrong_thread_and_rust_panic() {
        let table = MetadataTable::new();
        let delegate = try_create_delegate_with_signature(
            GUID::from_u128(0x2d8be91c_ac87_4a47_8376_17b9cc588fc9),
            MethodSignature::new(&table).add_out(table.i32_type()),
            DelegateThreadingPolicy::OwnerThread,
            Box::new(|_| panic!("callback panic")),
        )
        .unwrap();
        assert!(delegate.cast::<windows_core::imp::IAgileObject>().is_err());
        assert!(delegate.cast::<windows_core::IInspectable>().is_err());
        let raw = delegate.as_raw() as usize;
        let (hr, value) = std::thread::spawn(move || {
            let raw = raw as *mut c_void;
            let vtable = unsafe { *raw.cast::<*const ResultVtbl>() };
            let mut value = 99;
            let hr = unsafe { ((*vtable).invoke)(raw, &mut value) };
            (hr, value)
        })
        .join()
        .unwrap();
        assert_eq!(hr, RPC_E_WRONG_THREAD);
        assert_eq!(value, 0);
        let vtable = unsafe { *delegate.as_raw().cast::<*const ResultVtbl>() };
        let mut value = 99;
        assert_eq!(
            unsafe { ((*vtable).invoke)(delegate.as_raw(), &mut value) },
            E_FAIL
        );
        assert_eq!(value, 0);
    }

    #[test]
    fn result_delegate_pins_itself_until_outputs_survive_reentrant_final_release() {
        use std::sync::{Arc, Mutex};
        let table = MetadataTable::new();
        let retained = Arc::new(Mutex::new(None::<WinRTValue>));
        let captured = retained.clone();
        let delegate = try_create_delegate_with_signature(
            GUID::from_u128(0x2d8be91c_ac87_4a47_8376_17b9cc588fc9),
            MethodSignature::new(&table).add_out(table.i32_type()),
            DelegateThreadingPolicy::Agile,
            Box::new(move |_| {
                drop(captured.lock().unwrap().take());
                Ok(vec![WinRTValue::I32(42)])
            }),
        )
        .unwrap();
        let raw = delegate.as_raw();
        *retained.lock().unwrap() = Some(WinRTValue::object(delegate));
        let vtable = unsafe { *raw.cast::<*const ResultVtbl>() };
        let mut output = -1;
        unsafe { ((*vtable).invoke)(raw, &mut output) }
            .ok()
            .unwrap();
        assert_eq!(output, 42);
        assert!(retained.lock().unwrap().is_none());
        assert_eq!(Arc::strong_count(&retained), 1);
    }

    #[repr(C)]
    struct GuidProgressVtbl {
        base: IUnknown_Vtbl,
        invoke: unsafe extern "system" fn(*mut c_void, *mut c_void, GUID) -> HRESULT,
    }

    #[test]
    fn input_only_guid_progress_preserves_success_hresult() {
        let table = MetadataTable::new();
        let delegate = super::super::try_create_delegate(
            GUID::from_u128(0xd55b569e_d3e4_4c2b_a770_f22007489897),
            vec![table.object(), table.guid_type()],
            Box::new(|values| {
                assert!(matches!(values, [WinRTValue::Null, WinRTValue::Guid(IID)]));
                HRESULT(1)
            }),
        )
        .unwrap();
        let vtable = unsafe { *delegate.as_raw().cast::<*const GuidProgressVtbl>() };
        assert_eq!(
            unsafe { ((*vtable).invoke)(delegate.as_raw(), ptr::null_mut(), IID) },
            HRESULT(1),
        );
    }
}
