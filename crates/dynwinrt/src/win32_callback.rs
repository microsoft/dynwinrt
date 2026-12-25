// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Unsafe, owner-thread Win32 function pointers. Unlike COM callbacks these
//! have neither an implicit `this` argument nor a process-wide signature cache.

use crate::{diagnostics::catch_ffi_unwind, native_call::system_cif};
use libffi::middle::{Cif, Type};
use std::{
    ffi::c_void,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    thread::{self, ThreadId},
};

pub const MAX_CALLBACK_PARAMETERS: usize = 8;

macro_rules! scalars {
    ($($kind:ident: $ty:ty => $ffi:ident, $ret:ty);* $(;)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum CallbackType { Void, $($kind),* }
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub enum CallbackValue { Void, $($kind($ty)),* }

        impl CallbackType {
            pub fn parse(name: &str) -> Result<Self, String> {
                if name == "void" { return Ok(Self::Void); }
                $(if name == stringify!($kind).to_ascii_lowercase() { return Ok(Self::$kind); })*
                Err(format!("unsupported Win32 callback type: {name}"))
            }
            fn ffi(self) -> Type {
                match self { Self::Void => Type::void(), $(Self::$kind => Type::$ffi()),* }
            }
            pub fn zero(self) -> CallbackValue {
                match self { Self::Void => CallbackValue::Void, $(Self::$kind => CallbackValue::$kind(0 as $ty)),* }
            }
            unsafe fn read(self, arg: *const c_void) -> CallbackValue {
                match self {
                    Self::Void => unreachable!(),
                    $(Self::$kind => CallbackValue::$kind(unsafe { arg.cast::<$ty>().read_unaligned() })),*
                }
            }
        }
        impl CallbackValue {
            pub fn kind(self) -> CallbackType {
                match self { Self::Void => CallbackType::Void, $(Self::$kind(_) => CallbackType::$kind),* }
            }
            unsafe fn write(self, out: *mut c_void) {
                // libffi widens integral returns smaller than ffi_arg.
                unsafe {
                    match self {
                        Self::Void => (),
                        $(Self::$kind(v) => out.cast::<$ret>().write_unaligned(v as $ret)),*
                    }
                }
            }
        }
    }
}
scalars! {
    I8: i8 => i8, isize;
    U8: u8 => u8, usize;
    I16: i16 => i16, isize;
    U16: u16 => u16, usize;
    I32: i32 => i32, isize;
    U32: u32 => u32, usize;
    I64: i64 => i64, i64;
    U64: u64 => u64, u64;
    F32: f32 => f32, f32;
    F64: f64 => f64, f64;
    Bool32: i32 => i32, isize;
    Handle: usize => pointer, usize;
    Pointer: usize => pointer, usize;
}

type Handler = dyn Fn(&[CallbackValue]) -> Result<CallbackValue, String> + Send + Sync;

struct State {
    parameters: Vec<CallbackType>,
    fallback: CallbackValue,
    owner: ThreadId,
    closed: AtomicBool,
    active: AtomicUsize,
    handler: Mutex<Option<Arc<Handler>>>,
    retiring: Mutex<Option<Trampoline>>,
    error: Mutex<Option<String>>,
}

struct Trampoline {
    _live: crate::diagnostics::LiveGuard,
    cif: Box<Cif>,
    _state: Arc<State>,
    closure: *mut libffi_sys::ffi_closure,
    code: usize,
}

// The boxed CIF and executable bytes are immutable after publication.
// Ownership moves under a mutex; only the synchronized State is mutated.
unsafe impl Send for Trampoline {}

impl Drop for Trampoline {
    fn drop(&mut self) {
        unsafe { libffi_sys::ffi_closure_free(self.closure.cast()) };
    }
}

// The native libffi epilogue still uses its CIF after dispatch returns. A
// reentrant release must retire on a *later* owner-thread entry, not when
// the last Rust frame unwinds. No language roots are kept in this queue.
thread_local! {
    static RETIRED: std::cell::RefCell<Vec<Trampoline>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct Flight<'a>(&'a State);
impl Drop for Flight<'_> {
    fn drop(&mut self) {
        let mut retiring = self.0.retiring.lock().unwrap_or_else(|e| e.into_inner());
        if self.0.active.fetch_sub(1, SeqCst) == 1
            && let Some(t) = retiring.take()
        {
            // Only the returning thread can establish that its epilogue has
            // finished. In particular, the releasing thread may exit first.
            let mut pending = Some(t);
            if RETIRED
                .try_with(|q| q.borrow_mut().push(pending.take().unwrap()))
                .is_err()
            {
                // TLS has already shut down; freeing executable code here is unsafe.
                std::mem::forget(pending);
            }
        }
    }
}

unsafe extern "C" fn dispatch(
    _: *mut libffi_sys::ffi_cif,
    out: *mut c_void,
    args: *mut *mut c_void,
    data: *mut c_void,
) {
    let state = unsafe { &*data.cast::<State>() };
    state.active.fetch_add(1, SeqCst);
    let flight = Flight(state);
    unsafe { state.fallback.write(out) };
    let outcome = catch_ffi_unwind(|| {
        if state.closed.load(SeqCst) || thread::current().id() != state.owner {
            return Ok(());
        }
        let handler = state.handler.lock().unwrap().clone();
        if let Some(handler) = handler {
            let mut values = [CallbackValue::Void; MAX_CALLBACK_PARAMETERS];
            for (i, kind) in state.parameters.iter().enumerate() {
                values[i] = unsafe { kind.read(*args.add(i)) };
            }
            let value = handler(&values[..state.parameters.len()])?;
            drop(handler);
            if value.kind() != state.fallback.kind() {
                return Err("wrong Win32 callback return type".to_string());
            }
            unsafe { value.write(out) };
        }
        Ok(())
    });
    if !matches!(outcome, Some(Ok(()))) {
        catch_ffi_unwind(|| {
            let error = outcome
                .and_then(Result::err)
                .unwrap_or_else(|| "Win32 callback panicked".into());
            *state.error.lock().unwrap() = Some(error);
        });
    }
    catch_ffi_unwind(|| drop(flight));
}

pub struct Win32Callback {
    state: Arc<State>,
    trampoline: Mutex<Option<Trampoline>>,
}

impl Win32Callback {
    pub fn new(
        parameters: Vec<CallbackType>,
        result: CallbackType,
        fallback: Option<CallbackValue>,
        handler: impl Fn(&[CallbackValue]) -> Result<CallbackValue, String> + Send + Sync + 'static,
    ) -> Result<Self, String> {
        if parameters.len() > MAX_CALLBACK_PARAMETERS || parameters.contains(&CallbackType::Void) {
            return Err("expected at most 8 non-void Win32 callback parameters".into());
        }
        let fallback = fallback.unwrap_or_else(|| result.zero());
        if fallback.kind() != result {
            return Err("wrong Win32 callback fallback type".into());
        }
        RETIRED.with(|queue| queue.borrow_mut().clear());
        let cif = Box::new(system_cif(
            parameters.iter().map(|p| p.ffi()).collect(),
            result.ffi(),
        ));
        let state = Arc::new(State {
            parameters,
            fallback,
            owner: thread::current().id(),
            closed: AtomicBool::new(false),
            active: AtomicUsize::new(0),
            retiring: Mutex::new(None),
            handler: Mutex::new(Some(Arc::new(handler))),
            error: Mutex::new(None),
        });
        let mut code = std::ptr::null_mut();
        let closure = unsafe {
            libffi_sys::ffi_closure_alloc(size_of::<libffi_sys::ffi_closure>(), &mut code)
        };
        if closure.is_null() {
            return Err("libffi callback allocation failed".into());
        }
        let trampoline = Trampoline {
            _live: crate::diagnostics::LiveGuard::new(&crate::diagnostics::WIN32_CALLBACKS),
            cif,
            _state: state.clone(),
            closure: closure.cast(),
            code: code as usize,
        };
        if code.is_null()
            || unsafe {
                libffi_sys::ffi_prep_closure_loc(
                    trampoline.closure,
                    trampoline.cif.as_raw_ptr(),
                    Some(dispatch),
                    Arc::as_ptr(&state).cast_mut().cast(),
                    code,
                )
            } != libffi_sys::ffi_status_FFI_OK
        {
            return Err("libffi callback preparation failed".into());
        }
        Ok(Self {
            state,
            trampoline: Mutex::new(Some(trampoline)),
        })
    }

    /// The caller must match the exact system ABI, keep this object alive,
    /// unregister and drain native callers before release or drop. Only the
    /// current owner-thread invocation may still be on the stack at release.
    pub fn code_pointer(&self) -> usize {
        self.trampoline
            .lock()
            .unwrap()
            .as_ref()
            .map_or(0, |t| t.code)
    }
    pub fn is_closed(&self) -> bool {
        self.state.closed.load(SeqCst)
    }
    pub fn in_flight(&self) -> usize {
        self.state.active.load(SeqCst)
    }
    pub fn take_error(&self) -> Option<String> {
        self.state.error.lock().unwrap().take()
    }
    pub fn release(&self) {
        if self.state.closed.swap(true, SeqCst) {
            return;
        }
        let trampoline = self.trampoline.lock().unwrap().take().unwrap();
        let mut retiring = self.state.retiring.lock().unwrap();
        if self.in_flight() != 0 {
            *retiring = Some(trampoline);
        }
        drop(retiring);
        let handler = self.state.handler.lock().unwrap().take();
        drop(handler);
    }
}

impl Drop for Win32Callback {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CallbackType as T;
    use CallbackValue as V;
    use std::sync::OnceLock;

    type Proc = unsafe extern "system" fn(usize, usize) -> i32;
    fn proc(cb: &Win32Callback) -> Proc {
        unsafe { std::mem::transmute(cb.code_pointer()) }
    }
    fn callback(f: impl Fn(&[V]) -> Result<V, String> + Send + Sync + 'static) -> Win32Callback {
        Win32Callback::new(
            vec![T::Handle, T::Pointer],
            T::Bool32,
            Some(V::Bool32(-7)),
            f,
        )
        .unwrap()
    }

    #[test]
    fn owner_only_and_distinct() {
        let a = callback(|_| Ok(V::Bool32(4)));
        let b = callback(|_| Ok(V::Bool32(5)));
        assert_ne!(a.code_pointer(), b.code_pointer());
        let invoke = proc(&a);
        assert_eq!(unsafe { invoke(1, 2) }, 4);
        assert_eq!(
            thread::spawn(move || unsafe { invoke(1, 2) })
                .join()
                .unwrap(),
            -7
        );
        assert_eq!(unsafe { proc(&b)(1, 2) }, 5);
        assert!(a.take_error().is_none());
    }

    #[test]
    fn dropping_last_owner_inside_handler_retires_only_native_storage() {
        let slot = Arc::new(Mutex::new(None::<Win32Callback>));
        let owner = slot.clone();
        let root = Arc::new(());
        let weak = Arc::downgrade(&root);
        let cb = callback(move |_| {
            let _root = &root;
            drop(owner.lock().unwrap().take());
            // Creating another closure must not reclaim the current frame.
            let other = callback(|_| Ok(V::Bool32(9)));
            Ok(V::Bool32(unsafe { proc(&other)(0, 0) }))
        });
        let state = Arc::downgrade(&cb.state);
        let invoke = proc(&cb);
        *slot.lock().unwrap() = Some(cb);
        assert_eq!(unsafe { invoke(0, 0) }, 9);
        assert!(weak.upgrade().is_none());
        assert!(state.upgrade().is_some());
        let _next = callback(|_| Ok(V::Bool32(0)));
        assert!(state.upgrade().is_none());
    }

    #[test]
    fn enum_windows_reentrant_release() {
        let slot = Arc::new(OnceLock::<Win32Callback>::new());
        let weak = Arc::downgrade(&slot);
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let cb = slot.get_or_init(|| {
            callback(move |args| {
                assert!(matches!(args, [V::Handle(hwnd), V::Pointer(42)] if *hwnd != 0));
                count.fetch_add(1, SeqCst);
                let owner = weak.upgrade().unwrap();
                let cb = owner.get().unwrap();
                assert_eq!(cb.in_flight(), 1);
                cb.release();
                assert_eq!(cb.code_pointer(), 0);
                Ok(V::Bool32(0))
            })
        });
        let dll = unsafe { crate::win32::module::SystemModule::cached("user32.dll") }.unwrap();
        let enumerate: unsafe extern "system" fn(Proc, usize) -> i32 =
            unsafe { std::mem::transmute(dll.export(c"EnumWindows").unwrap()) };
        assert_eq!(unsafe { enumerate(proc(cb), 42) }, 0);
        assert_eq!(calls.load(SeqCst), 1);
        assert!(cb.is_closed());
        assert_eq!(cb.in_flight(), 0);
        assert_eq!(cb.take_error(), None);
        cb.release();
    }

    #[test]
    fn fails_closed() {
        for (cb, message) in [
            (callback(|_| panic!("panic")), "panicked"),
            (callback(|_| Err("oops".into())), "oops"),
            (callback(|_| Ok(V::Void)), "return type"),
        ] {
            assert_eq!(unsafe { proc(&cb)(1, 2) }, -7);
            assert!(cb.take_error().unwrap().contains(message));
            assert_eq!(cb.take_error(), None);
        }
        for (params, fallback) in [
            (vec![T::I32; 9], None),
            (vec![T::Void], None),
            (vec![], Some(V::I8(0))),
        ] {
            assert!(Win32Callback::new(params, T::Void, fallback, |_| Ok(V::Void)).is_err());
        }
    }

    #[test]
    fn mixed_scalars() {
        let cb = Win32Callback::new(vec![T::I8, T::F32, T::U64, T::F64], T::I16, None, |args| {
            assert_eq!(
                args,
                &[V::I8(-2), V::F32(3.5), V::U64(u64::MAX), V::F64(7.25)]
            );
            Ok(V::I16(-123))
        })
        .unwrap();
        let f: unsafe extern "system" fn(i8, f32, u64, f64) -> i16 =
            unsafe { std::mem::transmute(cb.code_pointer()) };
        assert_eq!(unsafe { f(-2, 3.5, u64::MAX, 7.25) }, -123);
    }
}
