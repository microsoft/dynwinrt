// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{
  collections::HashMap,
  ffi::c_void,
  ptr,
  sync::{
    atomic::{AtomicPtr, AtomicU64, Ordering},
    Arc, LazyLock, Mutex, RwLock, Weak,
  },
};

use napi::{sys, Env, JsError, Status};

static NEXT_TSFN_ID: AtomicU64 = AtomicU64::new(1);
static ENV_LIFECYCLES: LazyLock<Mutex<HashMap<usize, Weak<TsfnLifecycle>>>> =
  LazyLock::new(|| Mutex::new(HashMap::new()));
#[cfg(feature = "test-hooks")]
static TEST_PAUSE_CALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "test-hooks")]
static TEST_CALL_PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "test-hooks")]
static TEST_CLEANUP_WAITING: std::sync::atomic::AtomicBool =
  std::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "test-hooks")]
static TEST_CLEANUP_ACQUIRED: std::sync::atomic::AtomicBool =
  std::sync::atomic::AtomicBool::new(false);

struct RegisteredHandle {
  id: u64,
  native: Arc<NativeTsfn>,
}

pub(crate) struct TsfnLifecycle {
  open: RwLock<bool>,
  handles: Mutex<Vec<RegisteredHandle>>,
}

impl TsfnLifecycle {
  fn get_or_create(env: Env) -> napi::Result<Arc<Self>> {
    let env_key = env.raw() as usize;
    let mut lifecycles = ENV_LIFECYCLES
      .lock()
      .map_err(|_| napi::Error::from_reason("TSFN environment registry is poisoned"))?;
    if let Some(lifecycle) = lifecycles.get(&env_key).and_then(Weak::upgrade) {
      return Ok(lifecycle);
    }

    let lifecycle = Arc::new(Self {
      open: RwLock::new(true),
      handles: Mutex::new(Vec::new()),
    });
    let cleanup_lifecycle = lifecycle.clone();
    let _hook =
      env.add_env_cleanup_hook((env_key, cleanup_lifecycle), |(env_key, lifecycle)| {
        lifecycle.close_and_abort();
        ENV_LIFECYCLES
          .lock()
          .unwrap_or_else(|error| error.into_inner())
          .remove(&env_key);
      })?;
    lifecycles.insert(env_key, Arc::downgrade(&lifecycle));
    Ok(lifecycle)
  }

  pub(crate) fn is_closing(&self) -> bool {
    !*self.open.read().unwrap_or_else(|error| error.into_inner())
  }

  fn with_open<R>(&self, closed: R, callback: impl FnOnce() -> R) -> R {
    let open = self.open.read().unwrap_or_else(|error| error.into_inner());
    if *open {
      callback()
    } else {
      closed
    }
  }

  fn register(&self, id: u64, native: Arc<NativeTsfn>) {
    let mut handles = self
      .handles
      .lock()
      .unwrap_or_else(|error| error.into_inner());
    handles.push(RegisteredHandle { id, native });
  }

  fn unregister(&self, id: u64) -> Option<Arc<NativeTsfn>> {
    let mut handles = self
      .handles
      .lock()
      .unwrap_or_else(|error| error.into_inner());
    handles
      .iter()
      .position(|handle| handle.id == id)
      .map(|index| handles.swap_remove(index).native)
  }

  fn close_and_abort(&self) {
    #[cfg(feature = "test-hooks")]
    TEST_CLEANUP_WAITING.store(true, Ordering::SeqCst);
    let mut open = self.open.write().unwrap_or_else(|error| error.into_inner());
    #[cfg(feature = "test-hooks")]
    TEST_CLEANUP_ACQUIRED.store(true, Ordering::SeqCst);
    if !*open {
      return;
    }
    *open = false;
    drop(open);

    let handles = self
      .handles
      .lock()
      .unwrap_or_else(|error| error.into_inner())
      .drain(..)
      .map(|handle| handle.native)
      .collect::<Vec<_>>();
    for native in handles {
      native.release(sys::ThreadsafeFunctionReleaseMode::abort);
    }
  }
}

type Mapper<T> = dyn Fn(T, sys::napi_env) -> napi::Result<Vec<sys::napi_value>> + Send + Sync;
type NativeDispatch<T> = dyn Fn(T, sys::napi_env) -> napi::Result<()> + Send + Sync;
pub(crate) type TsfnFinalizer = dyn FnOnce(sys::napi_env);

struct TsfnAsyncContext {
  async_context: sys::napi_async_context,
  resource_ref: sys::napi_ref,
}

impl TsfnAsyncContext {
  fn create(env: sys::napi_env, resource_name: sys::napi_value) -> napi::Result<Self> {
    let mut resource = ptr::null_mut();
    let status = unsafe { sys::napi_create_object(env, &mut resource) };
    if status != sys::Status::napi_ok {
      return Err(napi::Error::from_reason(format!(
        "Failed to create managed TSFN async resource: {}",
        Status::from(status),
      )));
    }
    let mut resource_ref = ptr::null_mut();
    let ref_status = unsafe { sys::napi_create_reference(env, resource, 1, &mut resource_ref) };
    if ref_status != sys::Status::napi_ok {
      return Err(napi::Error::from_reason(format!(
        "Failed to retain managed TSFN async resource: {}",
        Status::from(ref_status),
      )));
    }
    let mut async_context = ptr::null_mut();
    let init_status =
      unsafe { sys::napi_async_init(env, resource, resource_name, &mut async_context) };
    if init_status != sys::Status::napi_ok {
      unsafe {
        let _ = sys::napi_delete_reference(env, resource_ref);
      }
      return Err(napi::Error::from_reason(format!(
        "Failed to initialize managed TSFN async context: {}",
        Status::from(init_status),
      )));
    }
    Ok(Self {
      async_context,
      resource_ref,
    })
  }

  fn destroy(self, env: sys::napi_env) {
    if env.is_null() {
      return;
    }
    let async_status = unsafe { sys::napi_async_destroy(env, self.async_context) };
    if async_status != sys::Status::napi_ok {
      dynwinrt::diagnostics::stderr_ln!(
        "[dynwinrt] managed TSFN async context cleanup failed: {}",
        Status::from(async_status),
      );
    }
    let ref_status = unsafe { sys::napi_delete_reference(env, self.resource_ref) };
    if ref_status != sys::Status::napi_ok {
      dynwinrt::diagnostics::stderr_ln!(
        "[dynwinrt] managed TSFN async resource cleanup failed: {}",
        Status::from(ref_status),
      );
    }
  }
}

enum Dispatch<T> {
  JavaScript {
    mapper: Box<Mapper<T>>,
    reject_thenable: Option<&'static str>,
  },
  Native(Box<NativeDispatch<T>>),
  Cleanup,
}

struct TsfnContext<T> {
  dispatch: Dispatch<T>,
  async_context: Option<TsfnAsyncContext>,
  finalizer: Option<Box<TsfnFinalizer>>,
  fallback_env: sys::napi_env,
}

impl<T> TsfnContext<T> {
  fn finalize(&mut self, env: sys::napi_env) {
    if let Some(async_ctx) = self.async_context.take() {
      async_ctx.destroy(env);
    }
    if let Some(finalizer) = self.finalizer.take() {
      finalizer(env);
    }
  }
}

impl<T> Drop for TsfnContext<T> {
  fn drop(&mut self) {
    if let Some(async_ctx) = self.async_context.take() {
      async_ctx.destroy(self.fallback_env);
    }
    if let Some(finalizer) = self.finalizer.take() {
      finalizer(self.fallback_env);
    }
  }
}

struct NativeTsfn {
  raw: AtomicPtr<sys::napi_threadsafe_function__>,
}

unsafe impl Send for NativeTsfn {}
unsafe impl Sync for NativeTsfn {}

impl NativeTsfn {
  fn release(&self, mode: sys::napi_threadsafe_function_release_mode) {
    let raw = self.raw.swap(ptr::null_mut(), Ordering::AcqRel);
    if raw.is_null() {
      return;
    }
    let status = unsafe { sys::napi_release_threadsafe_function(raw, mode) };
    if status != sys::Status::napi_ok && status != sys::Status::napi_closing {
      dynwinrt::diagnostics::stderr_ln!(
        "[dynwinrt] managed TSFN release failed: {}",
        Status::from(status)
      );
    }
  }
}

struct TsfnHandle {
  id: u64,
  native: Arc<NativeTsfn>,
  lifecycle: Arc<TsfnLifecycle>,
}

unsafe impl Send for TsfnHandle {}
unsafe impl Sync for TsfnHandle {}

impl Drop for TsfnHandle {
  fn drop(&mut self) {
    self.lifecycle.with_open((), || {
      if let Some(native) = self.lifecycle.unregister(self.id) {
        debug_assert!(Arc::ptr_eq(&native, &self.native));
        native.release(sys::ThreadsafeFunctionReleaseMode::release);
      }
    });
  }
}

pub(crate) struct ManagedTsfn<T: Send + 'static> {
  handle: Arc<TsfnHandle>,
  _payload: std::marker::PhantomData<fn(T)>,
}

unsafe impl<T: Send + 'static> Send for ManagedTsfn<T> {}
unsafe impl<T: Send + 'static> Sync for ManagedTsfn<T> {}

impl<T: Send + 'static> Clone for ManagedTsfn<T> {
  fn clone(&self) -> Self {
    Self {
      handle: self.handle.clone(),
      _payload: std::marker::PhantomData,
    }
  }
}

impl<T: Send + 'static> ManagedTsfn<T> {
  pub(crate) fn create(
    env: sys::napi_env,
    callback: sys::napi_value,
    max_queue_size: usize,
    weak: bool,
    mapper: impl Fn(T, sys::napi_env) -> napi::Result<Vec<sys::napi_value>> + Send + Sync + 'static,
    finalizer: Option<Box<TsfnFinalizer>>,
  ) -> napi::Result<Self> {
    Self::create_with_dispatch(
      env,
      callback,
      max_queue_size,
      weak,
      Dispatch::JavaScript {
        mapper: Box::new(mapper),
        reject_thenable: None,
      },
      finalizer,
    )
  }

  /// Create a JS-dispatched TSFN whose callback is required to return
  /// synchronously (not a Promise/thenable) while preserving AsyncLocalStorage.
  pub(crate) fn create_with_thenable_guard(
    env: sys::napi_env,
    callback: sys::napi_value,
    max_queue_size: usize,
    weak: bool,
    label: &'static str,
    mapper: impl Fn(T, sys::napi_env) -> napi::Result<Vec<sys::napi_value>> + Send + Sync + 'static,
    finalizer: Option<Box<TsfnFinalizer>>,
  ) -> napi::Result<Self> {
    Self::create_with_dispatch(
      env,
      callback,
      max_queue_size,
      weak,
      Dispatch::JavaScript {
        mapper: Box::new(mapper),
        reject_thenable: Some(label),
      },
      finalizer,
    )
  }

  /// Weak lifecycle/finalizer bridge for callbacks dispatched synchronously via
  /// `DirectJsCallback` (never queued through this TSFN).
  pub(crate) fn create_cleanup(
    env: sys::napi_env,
    callback: sys::napi_value,
    finalizer: Box<TsfnFinalizer>,
  ) -> napi::Result<Self> {
    Self::create_with_dispatch(env, callback, 1, true, Dispatch::Cleanup, Some(finalizer))
  }

  // No napi_value callback and no arbitrary JS execution on the producer.
  // The payload is a token; apartment-bound state lives only in the consumer.
  pub(crate) fn create_native_dispatch(
    env: sys::napi_env,
    dispatch: impl Fn(T, sys::napi_env) -> napi::Result<()> + Send + Sync + 'static,
    finalizer: Option<Box<TsfnFinalizer>>,
  ) -> napi::Result<Self> {
    Self::create_with_dispatch(
      env,
      ptr::null_mut(),
      1,
      false,
      Dispatch::Native(Box::new(dispatch)),
      finalizer,
    )
  }

  fn create_with_dispatch(
    env: sys::napi_env,
    callback: sys::napi_value,
    max_queue_size: usize,
    weak: bool,
    dispatch: Dispatch<T>,
    finalizer: Option<Box<TsfnFinalizer>>,
  ) -> napi::Result<Self> {
    let lifecycle = match TsfnLifecycle::get_or_create(Env::from_raw(env)) {
      Ok(lifecycle) => lifecycle,
      Err(error) => {
        if let Some(finalizer) = finalizer {
          finalizer(env);
        }
        return Err(error);
      }
    };
    let open = lifecycle
      .open
      .read()
      .unwrap_or_else(|error| error.into_inner());
    if !*open {
      drop(open);
      if let Some(finalizer) = finalizer {
        finalizer(env);
      }
      return Err(napi::Error::from_reason(
        "Cannot create a TSFN while the Node environment is closing",
      ));
    }

    let mut resource_name = ptr::null_mut();
    let name = b"dynwinrt.managedTsfn";
    let name_status = unsafe {
      sys::napi_create_string_utf8(
        env,
        name.as_ptr().cast(),
        name.len() as isize,
        &mut resource_name,
      )
    };
    if name_status != sys::Status::napi_ok {
      drop(open);
      if let Some(finalizer) = finalizer {
        finalizer(env);
      }
      return Err(napi::Error::from_reason(format!(
        "Failed to create managed TSFN resource name: {}",
        Status::from(name_status),
      )));
    }

    let async_context = if matches!(dispatch, Dispatch::JavaScript { .. }) {
      match TsfnAsyncContext::create(env, resource_name) {
        Ok(ctx) => Some(ctx),
        Err(error) => {
          drop(open);
          if let Some(finalizer) = finalizer {
            finalizer(env);
          }
          return Err(error);
        }
      }
    } else {
      None
    };

    let context = Box::new(TsfnContext {
      dispatch,
      async_context,
      finalizer,
      fallback_env: env,
    });
    let context_ptr = Box::into_raw(context);
    let native = Arc::new(NativeTsfn {
      raw: AtomicPtr::new(ptr::null_mut()),
    });
    let handle = Arc::new(TsfnHandle {
      id: NEXT_TSFN_ID.fetch_add(1, Ordering::Relaxed),
      native: native.clone(),
      lifecycle: lifecycle.clone(),
    });
    let finalize_native = Weak::into_raw(Arc::downgrade(&native));

    let mut raw = ptr::null_mut();
    let create_status = unsafe {
      sys::napi_create_threadsafe_function(
        env,
        callback,
        ptr::null_mut(),
        resource_name,
        max_queue_size,
        1,
        finalize_native.cast_mut().cast(),
        Some(finalize_tsfn::<T>),
        context_ptr.cast(),
        Some(call_js::<T>),
        &mut raw,
      )
    };
    if create_status != sys::Status::napi_ok {
      unsafe {
        drop(Box::from_raw(context_ptr));
        drop(Weak::from_raw(finalize_native));
      }
      return Err(napi::Error::from_reason(format!(
        "Failed to create managed TSFN: {}",
        Status::from(create_status),
      )));
    }
    native.raw.store(raw, Ordering::Release);

    if weak {
      let status = unsafe { sys::napi_unref_threadsafe_function(env, raw) };
      if status != sys::Status::napi_ok {
        native.release(sys::ThreadsafeFunctionReleaseMode::abort);
        return Err(napi::Error::from_reason(format!(
          "Failed to unref managed TSFN: {}",
          Status::from(status),
        )));
      }
    }

    handle.lifecycle.register(handle.id, native);
    drop(open);
    Ok(Self {
      handle,
      _payload: std::marker::PhantomData,
    })
  }

  pub(crate) fn ensure_env_lifecycle(env: Env) -> napi::Result<()> {
    let lifecycle = TsfnLifecycle::get_or_create(env)?;
    if lifecycle.is_closing() {
      return Err(napi::Error::from_reason(
        "Cannot create a TSFN while the Node environment is closing",
      ));
    }
    Ok(())
  }

  pub(crate) fn lifecycle(&self) -> Arc<TsfnLifecycle> {
    self.handle.lifecycle.clone()
  }

  pub(crate) fn call(&self, value: T) -> Status {
    self.handle.lifecycle.with_open(Status::Closing, || {
      #[cfg(feature = "test-hooks")]
      {
        if TEST_PAUSE_CALL.load(Ordering::SeqCst) {
          TEST_CALL_PAUSED.store(true, Ordering::SeqCst);
          while TEST_PAUSE_CALL.load(Ordering::SeqCst) {
            std::thread::yield_now();
          }
        }
      }
      let raw = self.handle.native.raw.load(Ordering::Acquire);
      if raw.is_null() {
        return Status::Closing;
      }

      let payload = Box::into_raw(Box::new(value));
      let status = unsafe {
        sys::napi_call_threadsafe_function(
          raw,
          payload.cast(),
          sys::ThreadsafeFunctionCallMode::nonblocking,
        )
      };
      if status != sys::Status::napi_ok {
        unsafe { drop(Box::from_raw(payload)) };
        if status == sys::Status::napi_closing {
          self
            .handle
            .native
            .raw
            .store(ptr::null_mut(), Ordering::Release);
        }
      }
      Status::from(status)
    })
  }
}

#[cfg(feature = "test-hooks")]
pub(crate) fn test_arm_call_pause() {
  TEST_CALL_PAUSED.store(false, Ordering::SeqCst);
  TEST_CLEANUP_WAITING.store(false, Ordering::SeqCst);
  TEST_CLEANUP_ACQUIRED.store(false, Ordering::SeqCst);
  TEST_PAUSE_CALL.store(true, Ordering::SeqCst);
}

#[cfg(feature = "test-hooks")]
pub(crate) fn test_call_paused() -> bool {
  TEST_CALL_PAUSED.load(Ordering::SeqCst)
}

#[cfg(feature = "test-hooks")]
pub(crate) fn test_cleanup_waiting() -> bool {
  TEST_CLEANUP_WAITING.load(Ordering::SeqCst)
}

#[cfg(feature = "test-hooks")]
pub(crate) fn test_cleanup_acquired() -> bool {
  TEST_CLEANUP_ACQUIRED.load(Ordering::SeqCst)
}

#[cfg(feature = "test-hooks")]
pub(crate) fn test_release_call_pause() {
  TEST_PAUSE_CALL.store(false, Ordering::SeqCst);
}

#[cfg(feature = "test-hooks")]
pub(crate) fn test_registered_handle_count(env: sys::napi_env) -> usize {
  ENV_LIFECYCLES
    .lock()
    .unwrap_or_else(|error| error.into_inner())
    .get(&(env as usize))
    .and_then(Weak::upgrade)
    .map(|lifecycle| {
      lifecycle
        .handles
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .len()
    })
    .unwrap_or(0)
}

unsafe extern "C" fn finalize_tsfn<T: Send + 'static>(
  env: sys::napi_env,
  finalize_data: *mut c_void,
  finalize_hint: *mut c_void,
) {
  if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
    let native = unsafe { Weak::<NativeTsfn>::from_raw(finalize_data.cast()) };
    if let Some(native) = native.upgrade() {
      native.raw.store(ptr::null_mut(), Ordering::Release);
    }
    let mut context = unsafe { Box::<TsfnContext<T>>::from_raw(finalize_hint.cast()) };
    context.finalize(env);
  }))
  .is_err()
  {
    dynwinrt::diagnostics::stderr_ln!("[dynwinrt] panic in managed TSFN finalizer");
  }
}

unsafe extern "C" fn invoke_with_undefined_receiver(
  env: sys::napi_env,
  info: sys::napi_callback_info,
) -> sys::napi_value {
  std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
    let mut argc = 0usize;
    if unsafe {
      sys::napi_get_cb_info(
        env,
        info,
        &mut argc,
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
      )
    } != sys::Status::napi_ok
      || argc == 0
    {
      return ptr::null_mut();
    }
    let mut stack_buf = [ptr::null_mut(); 16];
    let mut heap_buf = Vec::new();
    let argv_slice: &mut [sys::napi_value] = if argc <= stack_buf.len() {
      &mut stack_buf[..argc]
    } else {
      heap_buf.resize(argc, ptr::null_mut());
      &mut heap_buf[..argc]
    };
    let mut actual_argc = argc;
    if unsafe {
      sys::napi_get_cb_info(
        env,
        info,
        &mut actual_argc,
        argv_slice.as_mut_ptr(),
        ptr::null_mut(),
        ptr::null_mut(),
      )
    } != sys::Status::napi_ok
      || actual_argc == 0
    {
      return ptr::null_mut();
    }
    let mut undefined = ptr::null_mut();
    if unsafe { sys::napi_get_undefined(env, &mut undefined) } != sys::Status::napi_ok {
      return ptr::null_mut();
    }
    let callback = argv_slice[0];
    let call_args = &argv_slice[1..actual_argc];
    let mut result = ptr::null_mut();
    let status = unsafe {
      sys::napi_call_function(
        env,
        undefined,
        callback,
        call_args.len(),
        call_args.as_ptr(),
        &mut result,
      )
    };
    if status != sys::Status::napi_ok {
      return ptr::null_mut();
    }
    result
  }))
  .unwrap_or_else(|_| {
    dynwinrt::diagnostics::stderr_ln!(
      "[dynwinrt] panic in managed TSFN undefined-receiver trampoline"
    );
    ptr::null_mut()
  })
}

unsafe extern "C" fn call_js<T: Send + 'static>(
  env: sys::napi_env,
  callback: sys::napi_value,
  context: *mut c_void,
  data: *mut c_void,
) {
  if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
    if data.is_null() {
      return;
    }
    let value = unsafe { *Box::<T>::from_raw(data.cast()) };
    if env.is_null() {
      return;
    }

    let context = unsafe { &*context.cast::<TsfnContext<T>>() };
    let (mapper, reject_thenable) = match &context.dispatch {
      Dispatch::Native(dispatch) => {
        if let Err(error) = dispatch(value, env) {
          let error = unsafe { JsError::from(error).into_value(env) };
          unsafe {
            sys::napi_fatal_exception(env, error);
          }
        }
        return;
      }
      Dispatch::Cleanup => return,
      Dispatch::JavaScript {
        mapper,
        reject_thenable,
      } if !callback.is_null() => (mapper, *reject_thenable),
      Dispatch::JavaScript { .. } => return,
    };

    let args = match mapper(value, env) {
      Ok(args) => args,
      Err(error) => {
        let error = unsafe { JsError::from(error).into_value(env) };
        unsafe {
          sys::napi_fatal_exception(env, error);
        }
        return;
      }
    };

    let mut result = ptr::null_mut();
    let status = if let Some(async_ctx) = &context.async_context {
      let mut receiver = ptr::null_mut();
      let receiver_status =
        unsafe { sys::napi_get_reference_value(env, async_ctx.resource_ref, &mut receiver) };
      let receiver_status = if receiver_status == sys::Status::napi_ok {
        receiver_status
      } else {
        unsafe { sys::napi_get_global(env, &mut receiver) }
      };
      if receiver_status != sys::Status::napi_ok {
        report_callback_status(env, receiver_status);
        return;
      }
      let mut trampoline = ptr::null_mut();
      let fn_status = unsafe {
        sys::napi_create_function(
          env,
          ptr::null(),
          0,
          Some(invoke_with_undefined_receiver),
          ptr::null_mut(),
          &mut trampoline,
        )
      };
      if fn_status != sys::Status::napi_ok {
        report_callback_status(env, fn_status);
        return;
      }
      let mut wrapped_args = Vec::with_capacity(args.len() + 1);
      wrapped_args.push(callback);
      wrapped_args.extend(args);
      unsafe {
        sys::napi_make_callback(
          env,
          async_ctx.async_context,
          receiver,
          trampoline,
          wrapped_args.len(),
          wrapped_args.as_ptr(),
          &mut result,
        )
      }
    } else {
      let mut receiver = ptr::null_mut();
      let receiver_status = unsafe { sys::napi_get_undefined(env, &mut receiver) };
      if receiver_status != sys::Status::napi_ok {
        report_callback_status(env, receiver_status);
        return;
      }
      unsafe {
        sys::napi_call_function(
          env,
          receiver,
          callback,
          args.len(),
          args.as_ptr(),
          &mut result,
        )
      }
    };
    if status != sys::Status::napi_ok {
      report_callback_status(env, status);
    } else if let Some(label) = reject_thenable {
      if let Err(error) = crate::winrt_implementation::reject_promise_or_thenable(
        env,
        result,
        &format!("{label} handlers"),
        "synchronously",
      ) {
        let mut pending = false;
        if unsafe { sys::napi_is_exception_pending(env, &mut pending) } == sys::Status::napi_ok
          && pending
        {
          let mut exception = ptr::null_mut();
          if unsafe { sys::napi_get_and_clear_last_exception(env, &mut exception) }
            == sys::Status::napi_ok
          {
            unsafe {
              sys::napi_fatal_exception(env, exception);
            }
          }
        } else {
          let js_error = unsafe { JsError::from(error).into_value(env) };
          unsafe {
            sys::napi_fatal_exception(env, js_error);
          }
        }
      }
    }
  }))
  .is_err()
  {
    dynwinrt::diagnostics::stderr_ln!("[dynwinrt] panic in managed TSFN call_js callback");
  }
}

fn report_callback_status(env: sys::napi_env, status: sys::napi_status) {
  if status == sys::Status::napi_ok {
    return;
  }
  let mut pending = false;
  if unsafe { sys::napi_is_exception_pending(env, &mut pending) } == sys::Status::napi_ok && pending
  {
    let mut error = ptr::null_mut();
    let clear = unsafe { sys::napi_get_and_clear_last_exception(env, &mut error) };
    if clear == sys::Status::napi_ok {
      unsafe {
        sys::napi_fatal_exception(env, error);
      }
    }
    return;
  }
  if status == sys::Status::napi_pending_exception {
    return;
  }
  dynwinrt::diagnostics::stderr_ln!(
    "[dynwinrt] managed TSFN callback failed: {}",
    Status::from(status)
  );
}
