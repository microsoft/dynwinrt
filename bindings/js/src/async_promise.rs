// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{
  collections::HashMap,
  ffi::c_void,
  ptr,
  sync::{
    atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering},
    Arc, Condvar, LazyLock, Mutex, RwLock, Weak,
  },
  thread::ThreadId,
  time::{Duration, Instant},
};

use napi::{
  bindgen_prelude::{PromiseRaw, ToNapiValue},
  Env,
};
use napi_derive::napi;
use windows::Win32::System::Threading::GetCurrentThreadId;

use super::DynWinRTValue;
use crate::winrt_error::{self, WinRtErrorPayload};

static ENV_DISPATCHERS: LazyLock<Mutex<HashMap<usize, Arc<EnvAsyncDispatcher>>>> =
  LazyLock::new(|| Mutex::new(HashMap::new()));

static PENDING_CANCELLED_OPS: LazyLock<Mutex<Vec<PendingCancelledEntry>>> =
  LazyLock::new(|| Mutex::new(Vec::new()));

pub(crate) struct InFlightCounter {
  count: AtomicUsize,
  state: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
  condvar: Condvar,
}

impl InFlightCounter {
  pub(crate) fn new() -> Self {
    Self {
      count: AtomicUsize::new(0),
      state: Mutex::new(Vec::new()),
      condvar: Condvar::new(),
    }
  }

  pub(crate) fn enter(self: &Arc<Self>) -> InFlightGuard {
    self.count.fetch_add(1, Ordering::AcqRel);
    InFlightGuard {
      counter: self.clone(),
    }
  }

  pub(crate) fn is_idle(&self) -> bool {
    self.count.load(Ordering::Acquire) == 0
  }

  pub(crate) fn on_idle(&self, callback: impl FnOnce() + Send + 'static) {
    let immediate = {
      let mut callbacks = self
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
      if self.count.load(Ordering::Acquire) == 0 {
        true
      } else {
        callbacks.push(Box::new(callback));
        return;
      }
    };
    if immediate {
      callback();
    }
  }

  pub(crate) fn wait_idle_until(&self, deadline: Instant) -> bool {
    if self.count.load(Ordering::Acquire) == 0 {
      return true;
    }
    let mut guard = self
      .state
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner());
    loop {
      if self.count.load(Ordering::Acquire) == 0 {
        return true;
      }
      let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
        return self.count.load(Ordering::Acquire) == 0;
      };
      if remaining.is_zero() {
        return self.count.load(Ordering::Acquire) == 0;
      }
      let (next, res) = self
        .condvar
        .wait_timeout(guard, remaining)
        .unwrap_or_else(|poisoned| poisoned.into_inner());
      guard = next;
      if self.count.load(Ordering::Acquire) == 0 {
        return true;
      }
      if res.timed_out() {
        return false;
      }
    }
  }
}

pub(crate) struct InFlightGuard {
  counter: Arc<InFlightCounter>,
}

impl Drop for InFlightGuard {
  fn drop(&mut self) {
    if self.counter.count.fetch_sub(1, Ordering::AcqRel) == 1 {
      let callbacks = {
        let mut guard = self
          .counter
          .state
          .lock()
          .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.counter.count.load(Ordering::Acquire) == 0 {
          self.counter.condvar.notify_all();
          std::mem::take(&mut *guard)
        } else {
          Vec::new()
        }
      };
      for callback in callbacks {
        callback();
      }
    }
  }
}

/// Pure-Rust entry tracking a cancelled WinRT async operation until it reaches
/// terminal completion and all native progress callbacks exit.
/// Holds NO COM pointers and NO JS objects.
#[derive(Clone)]
struct PendingCancelledEntry {
  completion: dynwinrt::AsyncCompletion,
  progress_in_flight: Arc<InFlightCounter>,
  owner_thread: ThreadId,
}

impl PendingCancelledEntry {
  fn is_settled(&self) -> bool {
    self.completion.is_completed() && self.progress_in_flight.is_idle()
  }
}

fn register_pending_cancelled(entry: PendingCancelledEntry) {
  if entry.is_settled() {
    return;
  }
  let mut pending = PENDING_CANCELLED_OPS
    .lock()
    .unwrap_or_else(|poisoned| poisoned.into_inner());
  pending.retain(|item| !item.is_settled());
  if !pending
    .iter()
    .any(|existing| Arc::ptr_eq(existing.completion.state(), entry.completion.state()))
  {
    pending.push(entry);
  }
}

pub(crate) fn prune_settled_cancelled() {
  let mut pending = PENDING_CANCELLED_OPS
    .lock()
    .unwrap_or_else(|poisoned| poisoned.into_inner());
  pending.retain(|item| !item.is_settled());
}

pub(crate) fn has_unsettled_cancelled_ops_for_thread(thread_id: ThreadId) -> bool {
  let mut pending = PENDING_CANCELLED_OPS
    .lock()
    .unwrap_or_else(|poisoned| poisoned.into_inner());
  pending.retain(|item| !item.is_settled());
  pending
    .iter()
    .any(|item| item.owner_thread == thread_id && !item.is_settled())
}

pub(crate) struct SharedJsAsyncState {
  completion: Mutex<Option<dynwinrt::AsyncCompletion>>,
  to_promise_claimed: AtomicBool,
  active_promise: Mutex<Option<Weak<AsyncPromiseState>>>,
  cancel_requested: AtomicBool,
  force_canceled: AtomicBool,
  progress_active: Arc<AtomicBool>,
  progress_in_flight: Arc<InFlightCounter>,
  progress_target: Arc<Mutex<Option<crate::managed_tsfn::ManagedTsfn<DynWinRTValue>>>>,
  progress_registered: AtomicBool,
  owner_thread: ThreadId,
}

impl SharedJsAsyncState {
  pub(crate) fn new() -> Self {
    Self {
      completion: Mutex::new(None),
      to_promise_claimed: AtomicBool::new(false),
      active_promise: Mutex::new(None),
      cancel_requested: AtomicBool::new(false),
      force_canceled: AtomicBool::new(false),
      progress_active: Arc::new(AtomicBool::new(true)),
      progress_in_flight: Arc::new(InFlightCounter::new()),
      progress_target: Arc::new(Mutex::new(None)),
      progress_registered: AtomicBool::new(false),
      owner_thread: std::thread::current().id(),
    }
  }

  pub(crate) fn progress_active(&self) -> &Arc<AtomicBool> {
    &self.progress_active
  }

  pub(crate) fn progress_in_flight(&self) -> &Arc<InFlightCounter> {
    &self.progress_in_flight
  }

  pub(crate) fn progress_target(
    &self,
  ) -> &Arc<Mutex<Option<crate::managed_tsfn::ManagedTsfn<DynWinRTValue>>>> {
    &self.progress_target
  }

  pub(crate) fn claim_progress_registration(&self) -> bool {
    !self.progress_registered.swap(true, Ordering::AcqRel)
  }

  pub(crate) fn reset_progress_registration(&self) {
    self.progress_registered.store(false, Ordering::Release);
  }

  pub(crate) fn deactivate_progress(&self) {
    self.progress_active.store(false, Ordering::Release);
  }

  pub(crate) fn ensure_completion(
    &self,
    info: &dynwinrt::AsyncInfo,
  ) -> dynwinrt::Result<dynwinrt::AsyncCompletion> {
    {
      let slot = self
        .completion
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
      if let Some(existing) = slot.as_ref() {
        return Ok(existing.clone());
      }
    }
    let attached = dynwinrt::AsyncCompletion::attach(info)?;
    let (completion, installed) = {
      let mut slot = self
        .completion
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
      if let Some(existing) = slot.as_ref() {
        (existing.clone(), false)
      } else {
        *slot = Some(attached.clone());
        (attached, true)
      }
    };
    if installed {
      let progress_active = self.progress_active.clone();
      let progress_target = self.progress_target.clone();
      completion.on_complete(move |_status| {
        progress_active.store(false, Ordering::Release);
        if let Ok(mut guard) = progress_target.lock() {
          guard.take();
        }
        prune_settled_cancelled();
      });
    }
    Ok(completion)
  }

  pub(crate) fn is_settled(&self, info: Option<&dynwinrt::AsyncInfo>) -> dynwinrt::Result<bool> {
    if !self.progress_in_flight.is_idle() {
      return Ok(false);
    }
    {
      let slot = self
        .completion
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
      if let Some(completion) = slot.as_ref() {
        return Ok(completion.is_completed());
      }
    }
    if let Some(info) = info {
      info.is_terminal()
    } else if self.cancel_requested.load(Ordering::Acquire) {
      // Released without a confirmed completion observer after cancel: fail closed.
      Ok(false)
    } else {
      Ok(true)
    }
  }

  pub(crate) fn cancel(&self, info: &dynwinrt::AsyncInfo, force: bool) -> dynwinrt::Result<()> {
    self.cancel_requested.store(true, Ordering::Release);
    self.progress_active.store(false, Ordering::Release);
    if force {
      self.force_canceled.store(true, Ordering::Release);
    }
    // Attach completion before requesting cancel so PENDING_CANCELLED_OPS and
    // waitTerminal() can observe terminal completion even if toPromise() was
    // never called or was detached.
    let attach_result = self.ensure_completion(info);
    let cancel_result = info.cancel();
    match &attach_result {
      Ok(completion) => {
        register_pending_cancelled(PendingCancelledEntry {
          completion: completion.clone(),
          progress_in_flight: self.progress_in_flight.clone(),
          owner_thread: self.owner_thread,
        });
      }
      Err(_) => {}
    }
    if force {
      let pending = self
        .active_promise
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .and_then(Weak::upgrade);
      if let Some(state) = pending {
        state.complete(Completion::Failed(WinRtErrorPayload::canceled(
          "Async operation was canceled (detached before native terminal completion)",
        )));
      }
    }
    cancel_result?;
    if let Err(attach_error) = attach_result {
      if !info.is_terminal().unwrap_or(false) {
        return Err(attach_error);
      }
    }
    Ok(())
  }
}

fn trace_async(message: impl AsRef<str>) {
  if std::env::var_os("DYNWINRT_ASYNC_TRACE").is_some() {
    eprintln!("[dynwinrt] async: {}", message.as_ref());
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
  Bool(bool),
  Failed(WinRtErrorPayload),
}

struct AsyncPromiseState {
  id: u64,
  deferred: napi::sys::napi_deferred,
  async_context: napi::sys::napi_async_context,
  resource_ref: napi::sys::napi_ref,
  completion: Mutex<Option<Completion>>,
  settled: AtomicBool,
  resources_cleaned: AtomicBool,
  fallback_queued: AtomicBool,
  dispatcher: Weak<EnvAsyncDispatcher>,
}

unsafe impl Send for AsyncPromiseState {}
unsafe impl Sync for AsyncPromiseState {}

impl AsyncPromiseState {
  fn cleanup_resources(&self, env: napi::sys::napi_env) {
    if env.is_null() || self.resources_cleaned.swap(true, Ordering::AcqRel) {
      return;
    }
    let destroy_status = unsafe { napi::sys::napi_async_destroy(env, self.async_context) };
    if destroy_status != napi::sys::Status::napi_ok {
      eprintln!("[dynwinrt] async context destroy failed: {destroy_status:?}");
    }
    let delete_status = unsafe { napi::sys::napi_delete_reference(env, self.resource_ref) };
    if delete_status != napi::sys::Status::napi_ok {
      eprintln!("[dynwinrt] async resource reference delete failed: {delete_status:?}");
    }
  }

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
      match completion {
        Some(Completion::Bool(value)) => {
          let js_value = unsafe { bool::to_napi_value(env, value) };
          match js_value {
            Ok(val) => {
              let status = unsafe { napi::sys::napi_resolve_deferred(env, self.deferred, val) };
              if status != napi::sys::Status::napi_ok {
                eprintln!("[dynwinrt] async bool Promise resolution failed: {status:?}");
              }
            }
            Err(error) => {
              self.reject_deferred(
                env,
                WinRtErrorPayload::generic(format!("Async bool conversion failed: {error}")),
              );
            }
          }
        }
        Some(Completion::Ready) => {
          let result = dispatcher
            .take_operation(self.id)
            .ok_or_else(|| WinRtErrorPayload::generic("Async operation was unavailable"))
            .and_then(|operation| collect_async_result(self, &operation));
          self.settle_deferred(env, result);
        }
        Some(Completion::Failed(error)) => {
          self.reject_deferred(env, error);
        }
        None => {
          self.reject_deferred(
            env,
            WinRtErrorPayload::generic("Async completion result was unavailable"),
          );
        }
      }
      let close_status = unsafe { napi::sys::napi_close_callback_scope(env, callback_scope) };
      if close_status != napi::sys::Status::napi_ok {
        eprintln!("[dynwinrt] async callback scope close failed: {close_status:?}");
      }
    } else {
      eprintln!("[dynwinrt] async callback scope open failed: {open_scope_status:?}");
      self.reject_deferred(
        env,
        WinRtErrorPayload::generic(format!(
          "Failed to open async callback scope: {open_scope_status:?}"
        )),
      );
    }

    self.cleanup_resources(env);
    dispatcher.finish_promise(self.id, env);
  }

  fn settle_deferred(
    &self,
    env: napi::sys::napi_env,
    result: Result<dynwinrt::WinRTValue, WinRtErrorPayload>,
  ) {
    let result = result.and_then(|value| {
      unsafe { DynWinRTValue::to_napi_value(env, DynWinRTValue::new(value)) }.map_err(|error| {
        WinRtErrorPayload::generic(format!("Async result conversion failed: {error}"))
      })
    });

    match result {
      Ok(value) => {
        let status = unsafe { napi::sys::napi_resolve_deferred(env, self.deferred, value) };
        if status != napi::sys::Status::napi_ok {
          eprintln!("[dynwinrt] async Promise resolution failed: {status:?}");
        }
      }
      Err(payload) => self.reject_deferred(env, payload),
    }
  }

  fn reject_deferred(&self, env: napi::sys::napi_env, payload: WinRtErrorPayload) {
    let rejection = match winrt_error::create_error_value(env, &payload) {
      Ok(error) => error,
      Err(error) => {
        eprintln!("[dynwinrt] async promise error creation failed: {error}");
        let mut pending = false;
        if unsafe { napi::sys::napi_is_exception_pending(env, &mut pending) }
          == napi::sys::Status::napi_ok
          && pending
        {
          let mut ignored = ptr::null_mut();
          let _ = unsafe { napi::sys::napi_get_and_clear_last_exception(env, &mut ignored) };
        }
        let mut msg = ptr::null_mut();
        let fallback_text = b"Async operation failed";
        let mut err_obj = ptr::null_mut();
        if unsafe {
          napi::sys::napi_create_string_utf8(
            env,
            fallback_text.as_ptr().cast(),
            fallback_text.len() as isize,
            &mut msg,
          )
        } == napi::sys::Status::napi_ok
          && unsafe { napi::sys::napi_create_error(env, ptr::null_mut(), msg, &mut err_obj) }
            == napi::sys::Status::napi_ok
        {
          err_obj
        } else {
          let mut undef = ptr::null_mut();
          let _ = unsafe { napi::sys::napi_get_undefined(env, &mut undef) };
          undef
        }
      }
    };
    let reject_status = unsafe { napi::sys::napi_reject_deferred(env, self.deferred, rejection) };
    if reject_status != napi::sys::Status::napi_ok {
      eprintln!("[dynwinrt] async Promise rejection failed: {reject_status:?}");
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

struct WaitTimer {
  signal: Arc<(Mutex<bool>, Condvar)>,
  join: Option<std::thread::JoinHandle<()>>,
}

struct EnvAsyncDispatcher {
  env: napi::sys::napi_env,
  js_thread_id: u32,
  tsfn: AtomicPtr<napi::sys::napi_threadsafe_function__>,
  tsfn_open: RwLock<bool>,
  closing: AtomicBool,
  next_id: AtomicU64,
  registry: Mutex<HashMap<u64, RegisteredPromise>>,
  tsfn_referenced: AtomicBool,
  queue: Mutex<Option<QueueRegistration>>,
  progress_gates: Mutex<Vec<Weak<AtomicBool>>>,
  wait_timers: Mutex<Vec<WaitTimer>>,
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
      tsfn: AtomicPtr::new(tsfn),
      tsfn_open: RwLock::new(true),
      closing: AtomicBool::new(false),
      next_id: AtomicU64::new(1),
      registry: Mutex::new(HashMap::new()),
      tsfn_referenced: AtomicBool::new(false),
      queue: Mutex::new(None),
      progress_gates: Mutex::new(Vec::new()),
      wait_timers: Mutex::new(Vec::new()),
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

  fn register_progress_gate(&self, gate: &Arc<AtomicBool>) {
    if self.closing.load(Ordering::Acquire) {
      gate.store(false, Ordering::Release);
      return;
    }
    let mut gates = self
      .progress_gates
      .lock()
      .unwrap_or_else(|error| error.into_inner());
    gates.retain(|entry| entry.strong_count() > 0);
    if !gates
      .iter()
      .any(|existing| existing.as_ptr() == Arc::as_ptr(gate))
    {
      gates.push(Arc::downgrade(gate));
    }
  }

  fn register_promise(
    self: &Arc<Self>,
    state: Arc<AsyncPromiseState>,
    operation: Option<dynwinrt::WinRTValue>,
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
      registry.insert(state.id, RegisteredPromise { state, operation });
      should_ref
    };

    if should_ref {
      let raw_tsfn = self.tsfn.load(Ordering::Acquire);
      let status = if raw_tsfn.is_null() {
        napi::sys::Status::napi_closing
      } else {
        unsafe { napi::sys::napi_ref_threadsafe_function(env, raw_tsfn) }
      };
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
      let raw_tsfn = self.tsfn.load(Ordering::Acquire);
      if !raw_tsfn.is_null() {
        let status = unsafe { napi::sys::napi_unref_threadsafe_function(env, raw_tsfn) };
        if status != napi::sys::Status::napi_ok {
          eprintln!("[dynwinrt] shared async dispatcher unref failed: {status:?}");
        }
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
    let open = self
      .tsfn_open
      .read()
      .unwrap_or_else(|error| error.into_inner());
    if !*open || self.closing.load(Ordering::Acquire) {
      state.abandon();
      return;
    }
    let raw_tsfn = self.tsfn.load(Ordering::Acquire);
    if raw_tsfn.is_null() {
      state.abandon();
      return;
    }
    if state.fallback_queued.swap(true, Ordering::AcqRel) {
      return;
    }

    let data = Box::into_raw(Box::new(state.clone())).cast();
    let status = unsafe {
      napi::sys::napi_call_threadsafe_function(
        raw_tsfn,
        data,
        napi::sys::ThreadsafeFunctionCallMode::nonblocking,
      )
    };
    drop(open);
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

  fn register_queue(self: &Arc<Self>, env: Env) -> napi::Result<()> {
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

    let mut owner = dynwinrt::SystemDispatcherQueue::ensure_for_current_thread()
      .map_err(|error| winrt_error::throw_windows(env, error))?;
    if !owner
      .has_thread_access()
      .map_err(|error| winrt_error::throw_windows(env, error))?
    {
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
      .map_err(|error| winrt_error::throw_windows(env, error))?;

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

  fn unregister_queue(&self, env: Env) -> napi::Result<()> {
    self.settle_queue_pending_on_ui();
    let owner = self
      .queue
      .lock()
      .unwrap_or_else(|error| error.into_inner())
      .take()
      .map(|queue| queue.owner);
    if let Some(mut owner) = owner {
      owner
        .request_shutdown()
        .map_err(|error| winrt_error::throw_windows(env, error))?;
    }
    Ok(())
  }

  fn register_wait_timer(&self, timer: WaitTimer) {
    if self.closing.load(Ordering::Acquire) {
      let (lock, cv) = &*timer.signal;
      *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
      cv.notify_all();
      if let Some(handle) = timer.join {
        let _ = handle.join();
      }
      return;
    }
    let mut timers = self
      .wait_timers
      .lock()
      .unwrap_or_else(|error| error.into_inner());
    timers.retain(|entry| {
      entry
        .join
        .as_ref()
        .is_some_and(|handle| !handle.is_finished())
    });
    timers.push(timer);
  }

  fn cleanup_env(self: &Arc<Self>) {
    if self.closing.swap(true, Ordering::AcqRel) {
      return;
    }

    // Wake and join all waitTerminal timeout threads before releasing the TSFN
    // or returning from env cleanup (so no thread outlives Worker DLL unload).
    let timers = {
      let mut guard = self
        .wait_timers
        .lock()
        .unwrap_or_else(|error| error.into_inner());
      std::mem::take(&mut *guard)
    };
    for timer in &timers {
      let (lock, cv) = &*timer.signal;
      *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
      cv.notify_all();
    }
    for mut timer in timers {
      if let Some(handle) = timer.join.take() {
        let _ = handle.join();
      }
    }

    // Barrier: wait for any in-flight producer inside `queue_fallback` to exit
    // before aborting and invalidating the raw TSFN handle.
    let raw_tsfn = {
      let mut open = self
        .tsfn_open
        .write()
        .unwrap_or_else(|error| error.into_inner());
      *open = false;
      self.tsfn.swap(ptr::null_mut(), Ordering::AcqRel)
    };

    let gates = {
      let mut guard = self
        .progress_gates
        .lock()
        .unwrap_or_else(|error| error.into_inner());
      std::mem::take(&mut *guard)
    };
    for gate in gates {
      if let Some(gate) = gate.upgrade() {
        gate.store(false, Ordering::Release);
      }
    }

    for state in self.drain_queue_pending() {
      state.abandon();
      state.cleanup_resources(self.env);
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
      promise.state.cleanup_resources(self.env);
    }

    ENV_DISPATCHERS
      .lock()
      .unwrap_or_else(|error| error.into_inner())
      .remove(&(self.env as usize));
    if !raw_tsfn.is_null() {
      unsafe {
        napi::sys::napi_release_threadsafe_function(
          raw_tsfn,
          napi::sys::ThreadsafeFunctionReleaseMode::abort,
        );
      }
    }
    trace_async(format!(
      "cleaned shared Node dispatcher for env {:p}",
      self.env
    ));
  }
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
) -> Result<dynwinrt::WinRTValue, WinRtErrorPayload> {
  dynwinrt::get_async_results(operation)
    .map_err(WinRtErrorPayload::from_async_error)
    .and_then(|value| match value {
      dynwinrt::WinRTValue::RawPtr(_) | dynwinrt::WinRTValue::OutValue(_, _) => Err(
        WinRtErrorPayload::generic("Async GetResults returned an unresolved ABI pointer"),
      ),
      resolved => Ok(resolved),
    })
    .map_err(|error| {
      trace_async(format!(
        "promise {} GetResults failed: {}",
        state.id, error.message
      ));
      error
    })
}

fn create_async_promise_raw(
  env: Env,
  operation: Option<dynwinrt::WinRTValue>,
  resource_name_bytes: &[u8],
) -> napi::Result<(
  napi::sys::napi_value,
  Arc<AsyncPromiseState>,
  Arc<EnvAsyncDispatcher>,
)> {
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
    resources_cleaned: AtomicBool::new(false),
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
  Ok((promise, state, dispatcher))
}

pub(crate) fn register_env_progress_gate(env: Env, gate: &Arc<AtomicBool>) -> napi::Result<()> {
  let dispatcher = EnvAsyncDispatcher::get_or_create(env)?;
  dispatcher.register_progress_gate(gate);
  Ok(())
}

pub fn to_promise<'env>(
  env: Env,
  operation: dynwinrt::WinRTValue,
  shared: Option<Arc<SharedJsAsyncState>>,
) -> napi::Result<PromiseRaw<'env, DynWinRTValue>> {
  let (promise_raw, state, dispatcher) =
    create_async_promise_raw(env, Some(operation.clone()), b"dynwinrt.asyncPromise")?;
  let promise = PromiseRaw::new(env.raw(), promise_raw);

  if let Some(shared) = shared {
    dispatcher.register_progress_gate(&shared.progress_active);
    let already_claimed = shared.to_promise_claimed.swap(true, Ordering::AcqRel);
    if already_claimed {
      let still_started = matches!(
        &operation,
        dynwinrt::WinRTValue::Async(info) if info.is_started().unwrap_or(false)
      );
      if !still_started {
        shared.deactivate_progress();
      }
      const E_ILLEGAL_DELEGATE_ASSIGNMENT: windows::core::HRESULT =
        windows::core::HRESULT(0x80000018u32 as i32);
      state.complete(Completion::Failed(WinRtErrorPayload::from_async_error(
        dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(
          E_ILLEGAL_DELEGATE_ASSIGNMENT,
        )),
      )));
      return Ok(promise);
    }

    *shared
      .active_promise
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::downgrade(&state));

    let async_info = match &operation {
      dynwinrt::WinRTValue::Async(info) => info,
      other => {
        state.complete(Completion::Failed(WinRtErrorPayload::from_async_error(
          dynwinrt::Error::ExpectedAsync(other.get_type_kind()),
        )));
        return Ok(promise);
      }
    };

    match shared.ensure_completion(async_info) {
      Ok(completion) => {
        if shared.force_canceled.load(Ordering::Acquire) {
          state.complete(Completion::Failed(WinRtErrorPayload::canceled(
            "Async operation was canceled (detached before native terminal completion)",
          )));
          return Ok(promise);
        }
        let completion_state = state.clone();
        let callback_progress_active = shared.progress_active.clone();
        let in_flight = shared.progress_in_flight.clone();
        completion.on_complete(move |_status| {
          callback_progress_active.store(false, Ordering::Release);
          in_flight.on_idle(move || {
            prune_settled_cancelled();
            completion_state.complete(Completion::Ready);
          });
        });
      }
      Err(error) => {
        let still_started = async_info.is_started().unwrap_or(false);
        if !still_started {
          shared.deactivate_progress();
        }
        state.complete(Completion::Failed(WinRtErrorPayload::from_async_error(
          error,
        )));
      }
    }
    return Ok(promise);
  }

  let completion_state = state.clone();
  let registration = dynwinrt::set_async_completed_handler(
    &operation,
    Box::new(move || {
      completion_state.complete(Completion::Ready);
    }),
  );
  if let Err(error) = registration {
    state.complete(Completion::Failed(WinRtErrorPayload::from_async_error(
      error,
    )));
  }

  Ok(promise)
}

fn resolved_bool_promise<'env>(env: Env, value: bool) -> napi::Result<PromiseRaw<'env, bool>> {
  let raw_env = env.raw();
  let mut deferred = ptr::null_mut();
  let mut promise = ptr::null_mut();
  status_result("Failed to create resolved bool Promise", unsafe {
    napi::sys::napi_create_promise(raw_env, &mut deferred, &mut promise)
  })?;
  let js_value = unsafe { bool::to_napi_value(raw_env, value) }?;
  status_result("Failed to resolve bool Promise", unsafe {
    napi::sys::napi_resolve_deferred(raw_env, deferred, js_value)
  })?;
  Ok(PromiseRaw::new(raw_env, promise))
}

pub fn wait_terminal<'env>(
  env: Env,
  info: Option<&dynwinrt::AsyncInfo>,
  shared: &Arc<SharedJsAsyncState>,
  timeout_ms: Option<f64>,
) -> napi::Result<PromiseRaw<'env, bool>> {
  let timeout = match timeout_ms {
    None => None,
    Some(ms) => {
      if !ms.is_finite() || ms < 0.0 {
        return Err(napi::Error::from_reason(
          "waitTerminal: timeoutMs must be a non-negative finite number",
        ));
      }
      let secs = ms / 1000.0;
      let duration = Duration::try_from_secs_f64(secs)
        .map_err(|_| napi::Error::from_reason("waitTerminal: timeoutMs exceeds supported range"))?;
      Some(duration)
    }
  };

  // Perform fallible status/completion checks BEFORE allocating and registering
  // a dispatcher Promise so no deferred or async context can ever leak on error.
  if shared
    .is_settled(info)
    .map_err(|error| winrt_error::throw_dynwinrt(env, error))?
  {
    shared.deactivate_progress();
    prune_settled_cancelled();
    return resolved_bool_promise(env, true);
  }

  if matches!(timeout, Some(duration) if duration.is_zero()) {
    return resolved_bool_promise(env, false);
  }

  let completion = {
    let existing = shared
      .completion
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner())
      .clone();
    match existing {
      Some(completion) => completion,
      None => match info {
        Some(info) => shared
          .ensure_completion(info)
          .map_err(|error| winrt_error::throw_dynwinrt(env, error))?,
        None => {
          return Err(napi::Error::from_reason(
            "waitTerminal: async operation was released before a completion observer was attached",
          ));
        }
      },
    }
  };

  let (promise_raw, state, dispatcher) =
    create_async_promise_raw(env, None, b"dynwinrt.asyncWaitTerminal")?;
  let promise = PromiseRaw::new(env.raw(), promise_raw);

  let timer_signal = timeout.map(|_| Arc::new((Mutex::new(false), Condvar::new())));

  let on_complete_state = state.clone();
  let in_flight = shared.progress_in_flight.clone();
  let progress_active = shared.progress_active.clone();
  let complete_signal = timer_signal.clone();
  completion.on_complete(move |_status| {
    progress_active.store(false, Ordering::Release);
    in_flight.on_idle(move || {
      prune_settled_cancelled();
      if let Some(sig) = complete_signal {
        let (lock, cv) = &*sig;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
      }
      on_complete_state.complete(Completion::Bool(true));
    });
  });

  if let (Some(duration), Some(signal)) = (timeout, timer_signal) {
    let timer_state = state.clone();
    let thread_signal = signal.clone();
    let handle = std::thread::spawn(move || {
      let Some(deadline) = Instant::now().checked_add(duration) else {
        return;
      };
      let (lock, cv) = &*thread_signal;
      let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
      loop {
        if *guard {
          return;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
          break;
        };
        if remaining.is_zero() {
          break;
        }
        let (next, res) = cv
          .wait_timeout(guard, remaining)
          .unwrap_or_else(|e| e.into_inner());
        guard = next;
        if *guard {
          return;
        }
        if res.timed_out() {
          break;
        }
      }
      drop(guard);
      timer_state.complete(Completion::Bool(false));
    });
    dispatcher.register_wait_timer(WaitTimer {
      signal,
      join: Some(handle),
    });
  }

  Ok(promise)
}

#[napi]
/// Capture the current WinUI STA's system DispatcherQueue for Promise settlement.
pub fn register_winui_dispatcher_queue(env: Env) -> napi::Result<()> {
  EnvAsyncDispatcher::get_or_create(env)?.register_queue(env)
}

#[napi]
/// Stop routing Promise settlements to the captured WinUI DispatcherQueue.
pub fn unregister_winui_dispatcher_queue(env: Env) -> napi::Result<()> {
  if let Some(dispatcher) = EnvAsyncDispatcher::existing(env) {
    dispatcher.unregister_queue(env)
  } else {
    Ok(())
  }
}
