// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{
  collections::HashMap,
  ffi::c_void,
  sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, LazyLock, Mutex, Weak,
  },
};

use napi::{
  bindgen_prelude::{PromiseRaw, ToNapiValue},
  Env,
};
use napi_derive::napi;
use windows::Win32::System::Threading::GetCurrentThreadId;

use super::DynWinRTValue;

static ENV_DISPATCHERS: LazyLock<Mutex<HashMap<usize, Arc<EnvAsyncDispatcher>>>> =
  LazyLock::new(|| Mutex::new(HashMap::new()));

fn trace_async(message: impl AsRef<str>) {
  if std::env::var_os("DYNWINRT_ASYNC_TRACE").is_some() {
    eprintln!("[dynwinrt] async: {}", message.as_ref());
  }
}

fn async_error_message(error: dynwinrt::Error) -> String {
  match error {
    dynwinrt::Error::Canceled => "Async operation was canceled".to_string(),
    other => format!("Async operation failed: {}", other.message()),
  }
}

fn status_error(context: &str, status: napi::sys::napi_status) -> napi::Error {
  napi::Error::from_reason(format!("{context}: {status:?}"))
}

fn status_result(context: &str, status: napi::sys::napi_status) -> napi::Result<()> {
  if status == napi::sys::Status::napi_ok {
    Ok(())
  } else {
    Err(status_error(context, status))
  }
}

enum Completion {
  Ready,
  Failed(String),
}

struct AsyncPromiseState {
  id: u64,
  deferred: napi::sys::napi_deferred,
  async_context: napi::sys::napi_async_context,
  resource_ref: napi::sys::napi_ref,
  completion: Mutex<Option<Completion>>,
  settled: AtomicBool,
  fallback_queued: AtomicBool,
  dispatcher: Weak<EnvAsyncDispatcher>,
}

unsafe impl Send for AsyncPromiseState {}
unsafe impl Sync for AsyncPromiseState {}

impl AsyncPromiseState {
  fn complete(self: &Arc<Self>, completion: Completion) {
    let Some(dispatcher) = self.dispatcher.upgrade() else {
      self.abandon();
      return;
    };
    if dispatcher.closing.load(Ordering::Acquire) {
      self.abandon();
      return;
    }

    let mut stored = self
      .completion
      .lock()
      .unwrap_or_else(|error| error.into_inner());
    if stored.is_some() || self.settled.load(Ordering::Acquire) {
      return;
    }
    *stored = Some(completion);
    drop(stored);
    dispatcher.route_completion(self.clone());
  }

  fn abandon(&self) {
    if !self.settled.swap(true, Ordering::AcqRel) {
      self
        .completion
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    }
  }

  fn settle_on_js(self: &Arc<Self>, env: napi::sys::napi_env) {
    let Some(dispatcher) = self.dispatcher.upgrade() else {
      self.abandon();
      return;
    };
    if dispatcher.closing.load(Ordering::Acquire) {
      self.abandon();
      return;
    }
    if self.settled.swap(true, Ordering::AcqRel) {
      return;
    }

    let completion = self
      .completion
      .lock()
      .unwrap_or_else(|error| error.into_inner())
      .take();

    let mut resource = std::ptr::null_mut();
    let get_resource_status =
      unsafe { napi::sys::napi_get_reference_value(env, self.resource_ref, &mut resource) };
    let mut callback_scope = std::ptr::null_mut();
    let open_scope_status = if get_resource_status == napi::sys::Status::napi_ok {
      unsafe {
        napi::sys::napi_open_callback_scope(env, resource, self.async_context, &mut callback_scope)
      }
    } else {
      get_resource_status
    };
    if open_scope_status == napi::sys::Status::napi_ok {
      let result = match completion {
        Some(Completion::Ready) => dispatcher
          .take_operation(self.id)
          .ok_or_else(|| "Async operation was unavailable".to_string())
          .and_then(|operation| collect_async_result(self, &operation)),
        Some(Completion::Failed(error)) => Err(error),
        None => Err("Async completion result was unavailable".to_string()),
      };
      self.settle_deferred(env, result);
      let close_status = unsafe { napi::sys::napi_close_callback_scope(env, callback_scope) };
      if close_status != napi::sys::Status::napi_ok {
        eprintln!("[dynwinrt] async callback scope close failed: {close_status:?}");
      }
    } else {
      eprintln!("[dynwinrt] async callback scope open failed: {open_scope_status:?}");
      self.settle_deferred(
        env,
        Err(format!(
          "Failed to open async callback scope: {open_scope_status:?}"
        )),
      );
    }

    let destroy_status = unsafe { napi::sys::napi_async_destroy(env, self.async_context) };
    if destroy_status != napi::sys::Status::napi_ok {
      eprintln!("[dynwinrt] async context destroy failed: {destroy_status:?}");
    }
    let delete_status = unsafe { napi::sys::napi_delete_reference(env, self.resource_ref) };
    if delete_status != napi::sys::Status::napi_ok {
      eprintln!("[dynwinrt] async resource reference delete failed: {delete_status:?}");
    }
    dispatcher.finish_promise(self.id, env);
  }

  fn settle_deferred(
    &self,
    env: napi::sys::napi_env,
    result: Result<dynwinrt::WinRTValue, String>,
  ) {
    let result = result.and_then(|value| {
      unsafe { DynWinRTValue::to_napi_value(env, DynWinRTValue::new(value)) }
        .map_err(|error| format!("Async result conversion failed: {error}"))
    });

    match result {
      Ok(value) => {
        let status = unsafe { napi::sys::napi_resolve_deferred(env, self.deferred, value) };
        if status != napi::sys::Status::napi_ok {
          eprintln!("[dynwinrt] async Promise resolution failed: {status:?}");
        }
      }
      Err(reason) => {
        let mut message = std::ptr::null_mut();
        let mut error = std::ptr::null_mut();
        let string_status = unsafe {
          napi::sys::napi_create_string_utf8(
            env,
            reason.as_ptr().cast(),
            reason.len() as isize,
            &mut message,
          )
        };
        let error_status = if string_status == napi::sys::Status::napi_ok {
          unsafe { napi::sys::napi_create_error(env, std::ptr::null_mut(), message, &mut error) }
        } else {
          string_status
        };
        if error_status == napi::sys::Status::napi_ok {
          let reject_status = unsafe { napi::sys::napi_reject_deferred(env, self.deferred, error) };
          if reject_status != napi::sys::Status::napi_ok {
            eprintln!("[dynwinrt] async Promise rejection failed: {reject_status:?}");
          }
        } else {
          eprintln!("[dynwinrt] async promise error creation failed: {error_status:?}");
        }
      }
    }
  }
}

struct QueueRegistration {
  owner: dynwinrt::SystemDispatcherQueue,
  handle: dynwinrt::SystemDispatcherQueueHandle,
  accepting: bool,
  pending: HashMap<u64, Arc<AsyncPromiseState>>,
}

struct RegisteredPromise {
  state: Arc<AsyncPromiseState>,
  // Only the owning JS thread takes or drops this WinRT async handle, including
  // at environment cleanup. Completion callbacks can run on foreign threads or
  // outlive the apartment; they retain only `state`.
  operation: Option<dynwinrt::WinRTValue>,
}

struct EnvAsyncDispatcher {
  env: napi::sys::napi_env,
  js_thread_id: u32,
  tsfn: napi::sys::napi_threadsafe_function,
  closing: AtomicBool,
  next_id: AtomicU64,
  registry: Mutex<HashMap<u64, RegisteredPromise>>,
  tsfn_referenced: AtomicBool,
  queue: Mutex<Option<QueueRegistration>>,
}

unsafe impl Send for EnvAsyncDispatcher {}
unsafe impl Sync for EnvAsyncDispatcher {}

impl EnvAsyncDispatcher {
  fn create(env: Env) -> napi::Result<Arc<Self>> {
    let raw_env = env.raw();
    let mut resource_name = std::ptr::null_mut();
    let resource = b"dynwinrt.asyncPromise.dispatcher";
    status_result("Failed to create shared async dispatcher name", unsafe {
      napi::sys::napi_create_string_utf8(
        raw_env,
        resource.as_ptr().cast(),
        resource.len() as isize,
        &mut resource_name,
      )
    })?;

    let mut tsfn = std::ptr::null_mut();
    status_result("Failed to create shared async dispatcher", unsafe {
      napi::sys::napi_create_threadsafe_function(
        raw_env,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        resource_name,
        0,
        1,
        std::ptr::null_mut(),
        None,
        std::ptr::null_mut(),
        Some(shared_tsfn_callback),
        &mut tsfn,
      )
    })?;
    let unref_status = unsafe { napi::sys::napi_unref_threadsafe_function(raw_env, tsfn) };
    if unref_status != napi::sys::Status::napi_ok {
      unsafe {
        napi::sys::napi_release_threadsafe_function(
          tsfn,
          napi::sys::ThreadsafeFunctionReleaseMode::abort,
        );
      }
      return Err(status_error(
        "Failed to unref shared async dispatcher",
        unref_status,
      ));
    }

    let dispatcher = Arc::new(Self {
      env: raw_env,
      js_thread_id: unsafe { GetCurrentThreadId() },
      tsfn,
      closing: AtomicBool::new(false),
      next_id: AtomicU64::new(1),
      registry: Mutex::new(HashMap::new()),
      tsfn_referenced: AtomicBool::new(false),
      queue: Mutex::new(None),
    });
    let cleanup_dispatcher = dispatcher.clone();
    if let Err(error) = env.add_env_cleanup_hook(cleanup_dispatcher, |dispatcher| {
      dispatcher.cleanup_env();
    }) {
      unsafe {
        napi::sys::napi_release_threadsafe_function(
          tsfn,
          napi::sys::ThreadsafeFunctionReleaseMode::abort,
        );
      }
      return Err(error);
    }

    trace_async(format!(
      "created shared Node dispatcher for env {raw_env:p}"
    ));
    Ok(dispatcher)
  }

  fn get_or_create(env: Env) -> napi::Result<Arc<Self>> {
    let key = env.raw() as usize;
    let mut dispatchers = ENV_DISPATCHERS
      .lock()
      .unwrap_or_else(|error| error.into_inner());
    if let Some(dispatcher) = dispatchers.get(&key) {
      return Ok(dispatcher.clone());
    }

    let dispatcher = Self::create(env)?;
    dispatchers.insert(key, dispatcher.clone());
    Ok(dispatcher)
  }

  fn existing(env: Env) -> Option<Arc<Self>> {
    ENV_DISPATCHERS
      .lock()
      .unwrap_or_else(|error| error.into_inner())
      .get(&(env.raw() as usize))
      .cloned()
  }

  fn register_promise(
    self: &Arc<Self>,
    state: Arc<AsyncPromiseState>,
    operation: dynwinrt::WinRTValue,
    env: napi::sys::napi_env,
  ) -> napi::Result<()> {
    if self.closing.load(Ordering::Acquire) {
      return Err(napi::Error::from_reason(
        "Cannot create a Promise while the Node environment is closing",
      ));
    }

    let state_id = state.id;
    let should_ref = {
      let mut registry = self
        .registry
        .lock()
        .unwrap_or_else(|error| error.into_inner());
      let should_ref = registry.is_empty();
      registry.insert(
        state.id,
        RegisteredPromise {
          state,
          operation: Some(operation),
        },
      );
      should_ref
    };

    if should_ref {
      let status = unsafe { napi::sys::napi_ref_threadsafe_function(env, self.tsfn) };
      if status != napi::sys::Status::napi_ok {
        let removed = self
          .registry
          .lock()
          .unwrap_or_else(|error| error.into_inner())
          .remove(&state_id);
        drop(removed);
        return Err(status_error(
          "Failed to keep the shared async dispatcher alive",
          status,
        ));
      }
      self.tsfn_referenced.store(true, Ordering::Release);
    }
    Ok(())
  }

  fn take_operation(&self, id: u64) -> Option<dynwinrt::WinRTValue> {
    debug_assert_eq!(unsafe { GetCurrentThreadId() }, self.js_thread_id);
    self
      .registry
      .lock()
      .unwrap_or_else(|error| error.into_inner())
      .get_mut(&id)?
      .operation
      .take()
  }

  fn finish_promise(&self, id: u64, env: napi::sys::napi_env) {
    let (removed, should_unref) = {
      let mut registry = self
        .registry
        .lock()
        .unwrap_or_else(|error| error.into_inner());
      let removed = registry.remove(&id);
      let should_unref = removed.is_some()
        && registry.is_empty()
        && self.tsfn_referenced.swap(false, Ordering::AcqRel);
      (removed, should_unref)
    };
    drop(removed);
    if should_unref && !self.closing.load(Ordering::Acquire) {
      let status = unsafe { napi::sys::napi_unref_threadsafe_function(env, self.tsfn) };
      if status != napi::sys::Status::napi_ok {
        eprintln!("[dynwinrt] shared async dispatcher unref failed: {status:?}");
      }
    }
  }

  fn route_completion(self: &Arc<Self>, state: Arc<AsyncPromiseState>) {
    if self.closing.load(Ordering::Acquire) {
      state.abandon();
      return;
    }

    let handle = {
      let mut queue = self.queue.lock().unwrap_or_else(|error| error.into_inner());
      match queue.as_mut() {
        Some(queue) if queue.accepting => {
          queue.pending.insert(state.id, state.clone());
          Some(queue.handle.clone())
        }
        _ => None,
      }
    };

    let Some(handle) = handle else {
      self.queue_fallback(state);
      return;
    };

    let weak_dispatcher = Arc::downgrade(self);
    let queue_state = state.clone();
    match handle.try_enqueue(move || {
      if let Some(dispatcher) = weak_dispatcher.upgrade() {
        dispatcher.run_queue_callback(queue_state.clone());
      } else {
        queue_state.abandon();
      }
      Ok(())
    }) {
      Ok(true) => trace_async(format!("promise {} routed to DispatcherQueue", state.id)),
      Ok(false) => {
        self.remove_queue_pending(state.id);
        self.queue_fallback(state);
      }
      Err(error) => {
        self.remove_queue_pending(state.id);
        trace_async(format!(
          "promise {} DispatcherQueue route failed: {error}",
          state.id
        ));
        self.queue_fallback(state);
      }
    }
  }

  fn run_queue_callback(&self, state: Arc<AsyncPromiseState>) {
    self.remove_queue_pending(state.id);
    if self.closing.load(Ordering::Acquire) {
      state.abandon();
      return;
    }
    self.settle_queue_state_on_js(state);
  }

  fn settle_queue_state_on_js(&self, state: Arc<AsyncPromiseState>) {
    let mut scope = std::ptr::null_mut();
    let open_status = unsafe { napi::sys::napi_open_handle_scope(self.env, &mut scope) };
    if open_status != napi::sys::Status::napi_ok {
      eprintln!("[dynwinrt] DispatcherQueue async handle scope open failed: {open_status:?}");
      state.abandon();
      return;
    }
    state.settle_on_js(self.env);
    let close_status = unsafe { napi::sys::napi_close_handle_scope(self.env, scope) };
    if close_status != napi::sys::Status::napi_ok {
      eprintln!("[dynwinrt] DispatcherQueue async handle scope close failed: {close_status:?}");
    }
  }

  fn remove_queue_pending(&self, id: u64) {
    if let Some(queue) = self
      .queue
      .lock()
      .unwrap_or_else(|error| error.into_inner())
      .as_mut()
    {
      queue.pending.remove(&id);
    }
  }

  fn queue_fallback(&self, state: Arc<AsyncPromiseState>) {
    if self.closing.load(Ordering::Acquire) {
      state.abandon();
      return;
    }
    if state.fallback_queued.swap(true, Ordering::AcqRel) {
      return;
    }

    let data = Box::into_raw(Box::new(state.clone())).cast();
    let status = unsafe {
      napi::sys::napi_call_threadsafe_function(
        self.tsfn,
        data,
        napi::sys::ThreadsafeFunctionCallMode::nonblocking,
      )
    };
    if status != napi::sys::Status::napi_ok {
      unsafe { drop(Box::from_raw(data.cast::<Arc<AsyncPromiseState>>())) };
      if status == napi::sys::Status::napi_closing {
        state.abandon();
      } else {
        eprintln!(
          "[dynwinrt] shared async dispatcher call failed for promise {}: {status:?}",
          state.id
        );
      }
    } else {
      trace_async(format!(
        "promise {} routed to shared Node dispatcher",
        state.id
      ));
    }
  }

  fn register_queue(self: &Arc<Self>) -> napi::Result<()> {
    if self.closing.load(Ordering::Acquire) {
      return Err(napi::Error::from_reason(
        "Cannot register a DispatcherQueue while the Node environment is closing",
      ));
    }

    {
      let queue = self.queue.lock().unwrap_or_else(|error| error.into_inner());
      if queue.is_some() {
        return Ok(());
      }
    }

    let mut owner =
      dynwinrt::SystemDispatcherQueue::ensure_for_current_thread().map_err(map_win_error)?;
    if !owner.has_thread_access().map_err(map_win_error)? {
      return Err(napi::Error::from_reason(
        "The system DispatcherQueue was not captured on its owning thread",
      ));
    }
    let handle = owner.handle();
    let weak_dispatcher = Arc::downgrade(self);
    owner
      .observe_shutdown(
        move || {
          if let Some(dispatcher) = weak_dispatcher.upgrade() {
            dispatcher.settle_queue_pending_on_ui();
          }
        },
        || {},
      )
      .map_err(map_win_error)?;

    let mut queue = self.queue.lock().unwrap_or_else(|error| error.into_inner());
    if queue.is_none() {
      *queue = Some(QueueRegistration {
        owner,
        handle,
        accepting: true,
        pending: HashMap::new(),
      });
      trace_async("registered WinUI system DispatcherQueue");
    }
    Ok(())
  }

  fn drain_queue_pending(&self) -> Vec<Arc<AsyncPromiseState>> {
    {
      let mut queue = self.queue.lock().unwrap_or_else(|error| error.into_inner());
      let Some(queue) = queue.as_mut() else {
        return Vec::new();
      };
      queue.accepting = false;
      queue
        .pending
        .drain()
        .map(|(_, state)| state)
        .collect::<Vec<_>>()
    }
  }

  fn settle_queue_pending_on_ui(&self) {
    let pending = self.drain_queue_pending();
    if !pending.is_empty() {
      trace_async(format!(
        "DispatcherQueue shutdown claimed {} pending promise(s)",
        pending.len()
      ));
    }
    let can_settle_directly =
      !self.closing.load(Ordering::Acquire) && unsafe { GetCurrentThreadId() } == self.js_thread_id;
    for state in pending {
      if can_settle_directly {
        self.settle_queue_state_on_js(state);
      } else {
        self.queue_fallback(state);
      }
    }
  }

  fn unregister_queue(&self) -> napi::Result<()> {
    self.settle_queue_pending_on_ui();
    let owner = self
      .queue
      .lock()
      .unwrap_or_else(|error| error.into_inner())
      .take()
      .map(|queue| queue.owner);
    if let Some(mut owner) = owner {
      owner.request_shutdown().map_err(map_win_error)?;
    }
    Ok(())
  }

  fn cleanup_env(self: &Arc<Self>) {
    if self.closing.swap(true, Ordering::AcqRel) {
      return;
    }

    for state in self.drain_queue_pending() {
      state.abandon();
    }
    self
      .queue
      .lock()
      .unwrap_or_else(|error| error.into_inner())
      .take();
    let pending = self
      .registry
      .lock()
      .unwrap_or_else(|error| error.into_inner())
      .drain()
      .map(|(_, promise)| promise)
      .collect::<Vec<_>>();
    for promise in pending {
      promise.state.abandon();
    }

    ENV_DISPATCHERS
      .lock()
      .unwrap_or_else(|error| error.into_inner())
      .remove(&(self.env as usize));
    unsafe {
      napi::sys::napi_release_threadsafe_function(
        self.tsfn,
        napi::sys::ThreadsafeFunctionReleaseMode::abort,
      );
    }
    trace_async(format!(
      "cleaned shared Node dispatcher for env {:p}",
      self.env
    ));
  }
}

fn map_win_error(error: windows::core::Error) -> napi::Error {
  napi::Error::from_reason(error.message())
}

extern "C" fn shared_tsfn_callback(
  env: napi::sys::napi_env,
  _callback: napi::sys::napi_value,
  _context: *mut c_void,
  data: *mut c_void,
) {
  if data.is_null() {
    return;
  }
  let state = unsafe { Box::from_raw(data.cast::<Arc<AsyncPromiseState>>()) };
  if env.is_null() {
    state.abandon();
    return;
  }
  let Some(dispatcher) = state.dispatcher.upgrade() else {
    state.abandon();
    return;
  };
  if dispatcher.closing.load(Ordering::Acquire) {
    state.abandon();
    return;
  }
  state.settle_on_js(env);
}

fn collect_async_result(
  state: &AsyncPromiseState,
  operation: &dynwinrt::WinRTValue,
) -> Result<dynwinrt::WinRTValue, String> {
  dynwinrt::get_async_results(operation)
    .map_err(async_error_message)
    .and_then(|value| match value {
      dynwinrt::WinRTValue::RawPtr(_) | dynwinrt::WinRTValue::OutValue(_, _) => {
        Err("Async GetResults returned an unresolved ABI pointer".to_string())
      }
      resolved => Ok(resolved),
    })
    .map_err(|error| {
      trace_async(format!("promise {} GetResults failed: {error}", state.id));
      error
    })
}

fn create_async_promise<'env>(
  env: Env,
  operation: dynwinrt::WinRTValue,
) -> napi::Result<(PromiseRaw<'env, DynWinRTValue>, Arc<AsyncPromiseState>)> {
  let raw_env = env.raw();
  let dispatcher = EnvAsyncDispatcher::get_or_create(env)?;
  let mut deferred = std::ptr::null_mut();
  let mut promise = std::ptr::null_mut();
  status_result("Failed to create async WinRT Promise", unsafe {
    napi::sys::napi_create_promise(raw_env, &mut deferred, &mut promise)
  })?;

  let mut resource = std::ptr::null_mut();
  status_result("Failed to create async WinRT resource", unsafe {
    napi::sys::napi_create_object(raw_env, &mut resource)
  })?;
  let mut resource_ref = std::ptr::null_mut();
  status_result("Failed to retain async WinRT resource", unsafe {
    napi::sys::napi_create_reference(raw_env, resource, 1, &mut resource_ref)
  })?;

  let mut resource_name = std::ptr::null_mut();
  let resource_name_bytes = b"dynwinrt.asyncPromise";
  let name_status = unsafe {
    napi::sys::napi_create_string_utf8(
      raw_env,
      resource_name_bytes.as_ptr().cast(),
      resource_name_bytes.len() as isize,
      &mut resource_name,
    )
  };
  if name_status != napi::sys::Status::napi_ok {
    unsafe {
      napi::sys::napi_delete_reference(raw_env, resource_ref);
    }
    return Err(status_error(
      "Failed to create async WinRT resource name",
      name_status,
    ));
  }

  let mut async_context = std::ptr::null_mut();
  let async_status =
    unsafe { napi::sys::napi_async_init(raw_env, resource, resource_name, &mut async_context) };
  if async_status != napi::sys::Status::napi_ok {
    unsafe {
      napi::sys::napi_delete_reference(raw_env, resource_ref);
    }
    return Err(status_error(
      "Failed to initialize async WinRT context",
      async_status,
    ));
  }

  let id = dispatcher.next_id.fetch_add(1, Ordering::Relaxed);
  let state = Arc::new(AsyncPromiseState {
    id,
    deferred,
    async_context,
    resource_ref,
    completion: Mutex::new(None),
    settled: AtomicBool::new(false),
    fallback_queued: AtomicBool::new(false),
    dispatcher: Arc::downgrade(&dispatcher),
  });
  if let Err(error) = dispatcher.register_promise(state.clone(), operation, raw_env) {
    unsafe {
      napi::sys::napi_async_destroy(raw_env, async_context);
      napi::sys::napi_delete_reference(raw_env, resource_ref);
    }
    return Err(error);
  }

  trace_async(format!("registered promise {id}"));
  Ok((PromiseRaw::new(raw_env, promise), state))
}

pub fn to_promise<'env>(
  env: Env,
  operation: dynwinrt::WinRTValue,
  progress_active: Option<Arc<AtomicBool>>,
) -> napi::Result<PromiseRaw<'env, DynWinRTValue>> {
  let (promise, state) = create_async_promise(env, operation.clone())?;
  let completion_state = state.clone();
  let callback_progress_active = progress_active.clone();
  let registration = dynwinrt::set_async_completed_handler(
    &operation,
    Box::new(move || {
      if let Some(active) = &callback_progress_active {
        active.store(false, Ordering::Release);
      }
      completion_state.complete(Completion::Ready);
    }),
  );
  if let Err(error) = registration {
    let still_started = matches!(
      &operation,
      dynwinrt::WinRTValue::Async(info) if info.is_started().unwrap_or(false)
    );
    if !still_started {
      if let Some(active) = &progress_active {
        active.store(false, Ordering::Release);
      }
    }
    state.complete(Completion::Failed(async_error_message(error)));
  }

  Ok(promise)
}

#[napi]
/// Capture the current WinUI STA's system DispatcherQueue for Promise settlement.
pub fn register_winui_dispatcher_queue(env: Env) -> napi::Result<()> {
  EnvAsyncDispatcher::get_or_create(env)?.register_queue()
}

#[napi]
/// Stop routing Promise settlements to the captured WinUI DispatcherQueue.
pub fn unregister_winui_dispatcher_queue(env: Env) -> napi::Result<()> {
  if let Some(dispatcher) = EnvAsyncDispatcher::existing(env) {
    dispatcher.unregister_queue()
  } else {
    Ok(())
  }
}
