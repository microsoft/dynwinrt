// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::{ffi::c_void, mem::size_of};
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, LazyLock, Mutex},
};

use libffi::{low, middle::Type};
use windows_core::HRESULT;

const E_FAIL: HRESULT = HRESULT(0x80004005u32 as i32);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum CallbackAbiType {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
    Pointer,
    Guid,
    NativeStruct(String, usize),
}

impl CallbackAbiType {
    pub(crate) fn size(&self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::I64 | Self::U64 | Self::F64 => 8,
            Self::Pointer => size_of::<*mut c_void>(),
            Self::Guid => 16,
            Self::NativeStruct(_, size) => *size,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum CallbackReturnAbi {
    HResult,
    Void,
    Value(CallbackAbiType),
}

#[derive(Debug, Clone)]
pub(crate) struct CallbackSignature {
    parameters: Vec<CallbackAbiType>,
    libffi_parameters: Vec<Type>,
    return_abi: CallbackReturnAbi,
    libffi_return: Type,
}

// libffi Type graphs are immutable after construction. CallbackSignature owns
// every graph and only shares it through immutable references while preparing
// cached CIFs.
unsafe impl Send for CallbackSignature {}
unsafe impl Sync for CallbackSignature {}

impl PartialEq for CallbackSignature {
    fn eq(&self, other: &Self) -> bool {
        self.parameters == other.parameters && self.return_abi == other.return_abi
    }
}

impl Eq for CallbackSignature {}

impl Hash for CallbackSignature {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parameters.hash(state);
        self.return_abi.hash(state);
    }
}

impl CallbackSignature {
    pub(crate) fn hresult(parameters: Vec<(CallbackAbiType, Type)>) -> Self {
        let (parameters, libffi_parameters) = parameters.into_iter().unzip();
        Self {
            parameters,
            libffi_parameters,
            return_abi: CallbackReturnAbi::HResult,
            libffi_return: Type::i32(),
        }
    }

    pub(crate) fn void(parameters: Vec<(CallbackAbiType, Type)>) -> Self {
        let (parameters, libffi_parameters) = parameters.into_iter().unzip();
        Self {
            parameters,
            libffi_parameters,
            return_abi: CallbackReturnAbi::Void,
            libffi_return: Type::void(),
        }
    }

    pub(crate) fn direct(
        parameters: Vec<(CallbackAbiType, Type)>,
        result: (CallbackAbiType, Type),
    ) -> Self {
        let (parameters, libffi_parameters) = parameters.into_iter().unzip();
        Self {
            parameters,
            libffi_parameters,
            return_abi: CallbackReturnAbi::Value(result.0),
            libffi_return: result.1,
        }
    }

    pub(crate) fn parameters(&self) -> &[CallbackAbiType] {
        &self.parameters
    }

    pub(crate) fn return_abi(&self) -> &CallbackReturnAbi {
        &self.return_abi
    }

    fn validate(&self) -> Result<(), String> {
        let zero_sized_parameter = self
            .parameters
            .iter()
            .any(|parameter| matches!(parameter, CallbackAbiType::NativeStruct(_, 0)));
        let zero_sized_result = matches!(
            &self.return_abi,
            CallbackReturnAbi::Value(CallbackAbiType::NativeStruct(_, 0))
        );
        if zero_sized_parameter || zero_sized_result {
            return Err("libffi callbacks do not support zero-sized native structs".into());
        }
        Ok(())
    }

    pub(crate) unsafe fn initialize_failure_result(&self, result: *mut c_void, error: HRESULT) {
        if result.is_null() {
            return;
        }
        unsafe {
            match self.return_abi() {
                CallbackReturnAbi::HResult => result.cast::<i32>().write(error.0),
                CallbackReturnAbi::Void => {}
                CallbackReturnAbi::Value(value) if value.size() != 0 => {
                    std::ptr::write_bytes(result, 0, value.size())
                }
                CallbackReturnAbi::Value(_) => {}
            }
        }
    }

    fn argument_types(&self) -> Vec<Type> {
        let mut types = vec![Type::pointer()];
        types.extend(self.libffi_parameters.iter().cloned());
        types
    }

    fn result_type(&self) -> Type {
        self.libffi_return.clone()
    }
}

pub(crate) type CallbackDispatch = unsafe fn(
    slot: usize,
    signature: &CallbackSignature,
    args: *const *const c_void,
    result: *mut c_void,
);

pub(crate) type CallbackForwardDispatch = unsafe fn(
    cif: *mut libffi_sys::ffi_cif,
    slot: usize,
    signature: &CallbackSignature,
    args: *const *const c_void,
    result: *mut c_void,
);

#[derive(Clone, Copy)]
enum DispatchFn {
    Standard(CallbackDispatch),
    WithCif(CallbackForwardDispatch),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ClosureKey {
    slot: usize,
    signature: CallbackSignature,
    kind: u8,
    dispatch: usize,
}

struct CallbackContext {
    slot: usize,
    signature: CallbackSignature,
    dispatch: DispatchFn,
}

struct PreparedCallbackCif {
    cif: Box<low::ffi_cif>,
    _argument_types: Vec<Type>,
    _argument_type_ptrs: Vec<*mut low::ffi_type>,
    _result_type: Type,
}

impl PreparedCallbackCif {
    fn new(argument_types: Vec<Type>, result_type: Type) -> Result<Self, String> {
        #[cfg(all(windows, target_arch = "x86"))]
        let abi = libffi_sys::ffi_abi_FFI_STDCALL;
        #[cfg(not(all(windows, target_arch = "x86")))]
        let abi = libffi_sys::ffi_abi_FFI_DEFAULT_ABI;

        Self::new_with_abi(argument_types, result_type, abi)
    }

    fn new_with_abi(
        argument_types: Vec<Type>,
        result_type: Type,
        abi: libffi_sys::ffi_abi,
    ) -> Result<Self, String> {
        let mut argument_type_ptrs = argument_types
            .iter()
            .map(Type::as_raw_ptr)
            .collect::<Vec<_>>();
        let mut cif = Box::new(low::ffi_cif::default());
        unsafe {
            low::prep_cif(
                cif.as_mut(),
                abi,
                argument_type_ptrs.len(),
                result_type.as_raw_ptr(),
                argument_type_ptrs.as_mut_ptr(),
            )
        }
        .map_err(|error| format!("libffi could not prepare callback CIF: {error:?}"))?;
        Ok(Self {
            cif,
            _argument_types: argument_types,
            _argument_type_ptrs: argument_type_ptrs,
            _result_type: result_type,
        })
    }

    fn as_raw_ptr(&self) -> *mut low::ffi_cif {
        self.cif.as_ref() as *const low::ffi_cif as *mut low::ffi_cif
    }
}

struct OwnedCallbackClosure {
    _cif: PreparedCallbackCif,
    closure: *mut low::ffi_closure,
    code: *const c_void,
    _context: Box<CallbackContext>,
}

// The CIF, context, and executable closure are fully initialized before they
// enter the global cache and remain immutable for the process lifetime.
unsafe impl Send for OwnedCallbackClosure {}
unsafe impl Sync for OwnedCallbackClosure {}

impl OwnedCallbackClosure {
    fn new(
        slot: usize,
        signature: CallbackSignature,
        dispatch: DispatchFn,
    ) -> Result<Self, String> {
        Self::new_with_allocator(slot, signature, dispatch, |code| unsafe {
            libffi_sys::ffi_closure_alloc(size_of::<low::ffi_closure>(), code).cast()
        })
    }

    fn new_with_allocator(
        slot: usize,
        signature: CallbackSignature,
        dispatch: DispatchFn,
        allocate: impl FnOnce(*mut *mut c_void) -> *mut low::ffi_closure,
    ) -> Result<Self, String> {
        let cif = PreparedCallbackCif::new(signature.argument_types(), signature.result_type())?;
        let context = Box::new(CallbackContext {
            slot,
            signature,
            dispatch,
        });
        let mut code = std::ptr::null_mut();
        let closure = allocate(&mut code);
        if closure.is_null() || code.is_null() {
            if !closure.is_null() {
                unsafe { low::closure_free(closure) };
            }
            return Err("libffi could not allocate executable callback memory".into());
        }
        let status = unsafe {
            libffi_sys::ffi_prep_closure_loc(
                closure,
                cif.as_raw_ptr(),
                Some(invoke_callback),
                context.as_ref() as *const CallbackContext as *mut c_void,
                code,
            )
        };
        if status != libffi_sys::ffi_status_FFI_OK {
            unsafe { low::closure_free(closure) };
            return Err(format!(
                "libffi could not prepare callback closure: {status}"
            ));
        }
        Ok(Self {
            _cif: cif,
            closure,
            code,
            _context: context,
        })
    }
}

impl Drop for OwnedCallbackClosure {
    fn drop(&mut self) {
        if !self.closure.is_null() {
            unsafe { low::closure_free(self.closure) };
            self.closure = std::ptr::null_mut();
        }
    }
}

unsafe extern "C" fn invoke_callback(
    cif: *mut libffi_sys::ffi_cif,
    result: *mut c_void,
    args: *mut *mut c_void,
    userdata: *mut c_void,
) {
    let context = unsafe { &*userdata.cast::<CallbackContext>() };
    let dispatch = catch_unwind(AssertUnwindSafe(|| unsafe {
        match context.dispatch {
            DispatchFn::Standard(func) => func(
                context.slot,
                &context.signature,
                args.cast_const().cast(),
                result,
            ),
            DispatchFn::WithCif(func) => func(
                cif,
                context.slot,
                &context.signature,
                args.cast_const().cast(),
                result,
            ),
        }
    }));
    if dispatch.is_err() {
        unsafe { context.signature.initialize_failure_result(result, E_FAIL) };
    }
}

static CLOSURES: LazyLock<Mutex<HashMap<ClosureKey, Arc<OwnedCallbackClosure>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cached_callback_code(
    slot: usize,
    signature: CallbackSignature,
    kind: u8,
    dispatch_addr: usize,
    dispatch: DispatchFn,
) -> Result<*const c_void, String> {
    signature.validate()?;
    let key = ClosureKey {
        slot,
        signature: signature.clone(),
        kind,
        dispatch: dispatch_addr,
    };
    let mut closures = CLOSURES
        .lock()
        .map_err(|_| "libffi callback cache is poisoned".to_string())?;
    if let Some(closure) = closures.get(&key) {
        return Ok(closure.code);
    }
    let closure = Arc::new(OwnedCallbackClosure::new(slot, signature, dispatch)?);
    let code = closure.code;
    closures.insert(key, closure);
    Ok(code)
}

pub(crate) fn callback_code(
    slot: usize,
    signature: CallbackSignature,
    dispatch: CallbackDispatch,
) -> Result<*const c_void, String> {
    cached_callback_code(
        slot,
        signature,
        0,
        dispatch as usize,
        DispatchFn::Standard(dispatch),
    )
}

pub(crate) fn callback_code_with_cif(
    slot: usize,
    signature: CallbackSignature,
    dispatch: CallbackForwardDispatch,
) -> Result<*const c_void, String> {
    cached_callback_code(
        slot,
        signature,
        1,
        dispatch as usize,
        DispatchFn::WithCif(dispatch),
    )
}

/// Forward an incoming libffi closure call verbatim to another COM receiver
/// with the same vtable method ABI, replacing only argument 0 (`this`).
pub(crate) unsafe fn forward_com_call(
    cif: *mut libffi_sys::ffi_cif,
    fn_ptr: *const c_void,
    mut receiver: *mut c_void,
    args: *const *const c_void,
    param_count: usize,
) -> HRESULT {
    let nargs = 1 + param_count;
    let mut hr_out: libffi_sys::ffi_sarg = 0;
    let code: unsafe extern "C" fn() = unsafe { std::mem::transmute(fn_ptr) };
    if nargs <= 16 {
        let mut forward_args = [std::ptr::null_mut::<c_void>(); 16];
        forward_args[0] = std::ptr::from_mut(&mut receiver).cast();
        for (index, slot) in forward_args[1..nargs].iter_mut().enumerate() {
            *slot = unsafe { (*args.add(1 + index)).cast_mut() };
        }
        unsafe {
            libffi_sys::ffi_call(
                cif,
                Some(code),
                std::ptr::from_mut(&mut hr_out).cast(),
                forward_args.as_mut_ptr(),
            );
        }
    } else {
        let mut forward_args = Vec::with_capacity(nargs);
        forward_args.push(std::ptr::from_mut(&mut receiver).cast());
        for index in 0..param_count {
            forward_args.push(unsafe { (*args.add(1 + index)).cast_mut() });
        }
        unsafe {
            libffi_sys::ffi_call(
                cif,
                Some(code),
                std::ptr::from_mut(&mut hr_out).cast(),
                forward_args.as_mut_ptr(),
            );
        }
    }
    HRESULT(hr_out as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe fn test_dispatch(
        slot: usize,
        signature: &CallbackSignature,
        args: *const *const c_void,
        result: *mut c_void,
    ) {
        assert_eq!(slot, 3);
        assert_eq!(signature.parameters(), &[CallbackAbiType::I32]);
        let value = unsafe { *(*args.add(1)).cast::<i32>() };
        unsafe { *result.cast::<i32>() = value };
    }

    #[test]
    fn libffi_callback_closures_are_callable_and_cached() {
        let signature = CallbackSignature::hresult(vec![(CallbackAbiType::I32, Type::i32())]);
        let first = callback_code(3, signature.clone(), test_dispatch).unwrap();
        let second = callback_code(3, signature, test_dispatch).unwrap();
        assert_eq!(first, second);
        let callback: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT =
            unsafe { std::mem::transmute(first) };
        assert_eq!(unsafe { callback(std::ptr::null_mut(), 27) }, HRESULT(27));
    }

    #[test]
    fn struct_callback_panic_returns_hresult_and_allows_another_call() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use windows::Devices::Geolocation::BasicGeoposition;

        unsafe fn dispatch(
            _slot: usize,
            _signature: &CallbackSignature,
            args: *const *const c_void,
            result: *mut c_void,
        ) {
            let calls = unsafe { &**(*args).cast::<*const AtomicUsize>() };
            let value = unsafe { (*args.add(1)).cast::<BasicGeoposition>().read_unaligned() };
            assert_eq!(value.Latitude, 1.25);
            assert_eq!(value.Longitude, -2.5);
            assert_eq!(value.Altitude, 300.0);
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("struct callback failure");
            }
            unsafe { result.cast::<i32>().write(0) };
        }

        let table = crate::MetadataTable::new();
        let typ = table.struct_type(
            "Windows.Devices.Geolocation.BasicGeoposition",
            &vec![table.f64_type(); 3],
        );
        let signature = CallbackSignature::hresult(vec![(
            CallbackAbiType::NativeStruct(typ.signature_string(), typ.size_of()),
            typ.libffi_type(),
        )]);
        let code = callback_code(13, signature.clone(), dispatch).unwrap();
        let callback: unsafe extern "system" fn(*mut c_void, BasicGeoposition) -> HRESULT =
            unsafe { std::mem::transmute(code) };
        let calls = AtomicUsize::new(0);
        let this = std::ptr::from_ref(&calls).cast_mut().cast();
        let value = BasicGeoposition {
            Latitude: 1.25,
            Longitude: -2.5,
            Altitude: 300.0,
        };
        assert_eq!(unsafe { callback(this, value) }, E_FAIL);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        drop(typ);
        drop(table);
        assert_eq!(callback_code(13, signature, dispatch).unwrap(), code);
        assert_eq!(unsafe { callback(this, value) }, HRESULT(0));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn callback_cif_preparation_failure_is_returned() {
        let result = PreparedCallbackCif::new_with_abi(
            vec![Type::pointer()],
            Type::i32(),
            u32::MAX as libffi_sys::ffi_abi,
        );
        let error = match result {
            Ok(_) => panic!("invalid callback ABI unexpectedly prepared a CIF"),
            Err(error) => error,
        };
        assert!(error.contains("could not prepare callback CIF"));
    }

    #[test]
    fn zero_sized_callback_struct_is_rejected_before_cif_preparation() {
        let signature = CallbackSignature {
            parameters: vec![CallbackAbiType::NativeStruct("Test.Empty".into(), 0)],
            libffi_parameters: vec![Type::void()],
            return_abi: CallbackReturnAbi::HResult,
            libffi_return: Type::i32(),
        };
        let result = callback_code(3, signature, test_dispatch);
        let error = match result {
            Ok(_) => panic!("zero-sized callback struct unexpectedly created a closure"),
            Err(error) => error,
        };
        assert!(error.contains("zero-sized native structs"));
    }

    #[test]
    fn callback_closure_allocation_failure_is_returned() {
        let signature = CallbackSignature::hresult(vec![(CallbackAbiType::I32, Type::i32())]);
        let result = OwnedCallbackClosure::new_with_allocator(
            3,
            signature,
            DispatchFn::Standard(test_dispatch),
            |_code| std::ptr::null_mut(),
        );
        let error = match result {
            Ok(_) => panic!("failed callback allocation unexpectedly succeeded"),
            Err(error) => error,
        };
        assert!(error.contains("could not allocate executable callback memory"));
    }

    #[test]
    fn callback_storage_is_safe_to_share_after_initialization() {
        fn assert_send_sync<T: Send + Sync>() {}

        assert_send_sync::<CallbackSignature>();
        assert_send_sync::<OwnedCallbackClosure>();
    }
}
