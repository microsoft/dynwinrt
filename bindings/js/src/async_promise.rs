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

#[cfg(feature = "test-hooks")]
static LIVE_ASYNC_PROMISE_RESOURCES: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "test-hooks")]
pub(crate) fn live_async_promise_resource_count() -> usize {
  LIVE_ASYNC_PROMISE_RESOURCES.load(Ordering::Acquire)
}

const MAX_SAFE_TIMEOUT_MS: f64 = 9_007_199_254_740_991.0; // Number.MAX_SAFE_INTEGER
const MAX_CV_WAIT: Duration = Duration::from_secs(3600);

pub(crate) struct InFlightCounter {
  count: AtomicUsize,
  state: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
}

impl InFlightCounter {
  pub(crate) fn new() -> Self {
    Self {
      count: AtomicUsize::new(0),
      state: Mutex::new(Vec::new()),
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

#[derive(Clone)]
enum PendingCancelledKind {
  Observable {
    completion: dynwinrt::AsyncCompletion,
    progress_in_flight: Arc<InFlightCounter>,
  },
  Unobservable {
    shared: Arc<SharedJsAsyncState>,
  },
}

/// Pure-Rust entry tracking a cancelled WinRT async operation until it reaches
/// terminal completion and all native progress callbacks exit.
/// Holds NO COM pointers and NO JS objects.
#[derive(Clone)]
struct PendingCancelledEntry {
  kind: PendingCancelledKind,
  owner_thread: ThreadId,
}

fn is_completion_settled(
  completion: &dynwinrt::AsyncCompletion,
  progress_in_flight: &InFlightCounter,
) -> bool {
  completion.is_completed() && progress_in_flight.is_idle()
}

impl PendingCancelledEntry {
  fn is_settled(&self) -> bool {
    match &self.kind {
      PendingCancelledKind::Observable {
        completion,
        progress_in_flight,
      } => is_completion_settled(completion, progress_in_flight),
      PendingCancelledKind::Unobservable { shared } => shared.is_confirmed_settled(),
    }
  }

  fn same_operation(&self, other: &Self) -> bool {
    match (&self.kind, &other.kind) {
      (
        PendingCancelledKind::Observable { completion: a, .. },
        PendingCancelledKind::Observable { completion: b, .. },
      ) => Arc::ptr_eq(a.state(), b.state()),
      (
        PendingCancelledKind::Unobservable { shared: a },
        PendingCancelledKind::Unobservable { shared: b },
      ) => Arc::ptr_eq(a, b),
      _ => false,
    }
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
    .any(|existing| existing.same_operation(&entry))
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

struct WaiterEntry {
  state: Arc<AsyncPromiseState>,
  timer_id: Option<(Weak<EnvAsyncDispatcher>, u64)>,
}

struct WaiterTable {
  settled: bool,
  next_waiter_id: u64,
  waiters: HashMap<u64, WaiterEntry>,
}

impl WaiterTable {
  fn new() -> Self {
    Self {
      settled: false,
      next_waiter_id: 1,
      waiters: HashMap::new(),
    }
  }
}

pub(crate) struct SharedJsAsyncState {
  completion: Mutex<Option<dynwinrt::AsyncCompletion>>,
  confirmed_terminal: Arc<AtomicBool>,
  to_promise_claimed: AtomicBool,
  active_promise: Mutex<Option<Weak<AsyncPromiseState>>>,
  force_canceled: AtomicBool,
  progress_active: Arc<AtomicBool>,
  progress_in_flight: Arc<InFlightCounter>,
  progress_target: Arc<Mutex<Option<crate::managed_tsfn::ManagedTsfn<DynWinRTValue>>>>,
  progress_registered: AtomicBool,
  waiters: Arc<Mutex<WaiterTable>>,
  owner_dispatcher: Arc<Mutex<Option<Weak<EnvAsyncDispatcher>>>>,
  owner_env: AtomicUsize,
  owner_thread: ThreadId,
}

impl SharedJsAsyncState {
  pub(crate) fn new() -> Self {
    Self {
      completion: Mutex::new(None),
      confirmed_terminal: Arc::new(AtomicBool::new(false)),
      to_promise_claimed: AtomicBool::new(false),
      active_promise: Mutex::new(None),
      force_canceled: AtomicBool::new(false),
      progress_active: Arc::new(AtomicBool::new(true)),
      progress_in_flight: Arc::new(InFlightCounter::new()),
      progress_target: Arc::new(Mutex::new(None)),
      progress_registered: AtomicBool::new(false),
      waiters: Arc::new(Mutex::new(WaiterTable::new())),
      owner_dispatcher: Arc::new(Mutex::new(None)),
      owner_env: AtomicUsize::new(0),
      owner_thread: std::thread::current().id(),
    }
  }

  fn is_table_settled(&self) -> bool {
    self
      .waiters
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner())
      .settled
  }

  fn is_confirmed_settled(&self) -> bool {
    if self.confirmed_terminal.load(Ordering::Acquire) {
      return self.progress_in_flight.is_idle();
    }
    let completion = self
      .completion
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner())
      .clone();
    if let Some(completion) = completion {
      if is_completion_settled(&completion, &self.progress_in_flight) {
        self.confirmed_terminal.store(true, Ordering::Release);
        return true;
      }
      return false;
    }
    self.is_table_settled() && self.progress_in_flight.is_idle()
  }

  fn has_completion(&self) -> bool {
    self
      .completion
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner())
      .is_some()
  }

  #[cfg(feature = "test-hooks")]
  pub(crate) fn pending_waiter_count(&self) -> usize {
    self
      .waiters
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner())
      .waiters
      .len()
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

  fn register_waiter(
    &self,
    state: Arc<AsyncPromiseState>,
    timer_id: Option<(Weak<EnvAsyncDispatcher>, u64)>,
  ) -> Option<u64> {
    let mut table = self
      .waiters
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner());
    if table.settled {
      drop(table);
      if let Some((dispatcher, id)) = timer_id {
        if let Some(dispatcher) = dispatcher.upgrade() {
          dispatcher.cancel_timer(id);
        }
      }
      state.complete(Completion::Bool(true));
      return None;
    }
    let waiter_id = table.next_waiter_id;
    table.next_waiter_id = waiter_id.wrapping_add(1);
    table
      .waiters
      .insert(waiter_id, WaiterEntry { state, timer_id });
    Some(waiter_id)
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
      let confirmed_terminal = self.confirmed_terminal.clone();
      let progress_active = self.progress_active.clone();
      let progress_target = self.progress_target.clone();
      let progress_in_flight = self.progress_in_flight.clone();
      let waiters = self.waiters.clone();
      let owner_dispatcher = self.owner_dispatcher.clone();
      completion.on_complete(move |_status| {
        confirmed_terminal.store(true, Ordering::Release);
        progress_active.store(false, Ordering::Release);
        if let Ok(mut guard) = progress_target.lock() {
          guard.take();
        }
        progress_in_flight.on_idle(move || {
          let ready_waiters = {
            let mut table = waiters.lock().unwrap_or_else(|e| e.into_inner());
            table.settled = true;
            std::mem::take(&mut table.waiters)
          };
          prune_settled_cancelled();
          if let Some(dispatcher) = owner_dispatcher
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(Weak::upgrade)
          {
            dispatcher.request_prune_cancelled();
          }
          for (_, waiter) in ready_waiters {
            if let Some((dispatcher, timer_id)) = waiter.timer_id {
              if let Some(dispatcher) = dispatcher.upgrade() {
                dispatcher.cancel_timer(timer_id);
              }
            }
            waiter.state.complete(Completion::Bool(true));
          }
        });
      });
    }
    Ok(completion)
  }

  /// Check terminal completion FIRST, then progress-idle, so an in-flight
  /// progress producer cannot start between the two checks. Never fabricates
  /// `true` after `release()` if terminal state was never observed.
  pub(crate) fn is_settled(&self, info: Option<&dynwinrt::AsyncInfo>) -> dynwinrt::Result<bool> {
    let terminal = if self.confirmed_terminal.load(Ordering::Acquire) {
      true
    } else if let Some(completion) = self
      .completion
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner())
      .clone()
    {
      if completion.is_completed() {
        self.confirmed_terminal.store(true, Ordering::Release);
        true
      } else {
        false
      }
    } else if let Some(info) = info {
      if info.is_terminal()? {
        self.confirmed_terminal.store(true, Ordering::Release);
        prune_settled_cancelled();
        true
      } else {
        false
      }
    } else {
      return Ok(false);
    };
    if !terminal {
      return Ok(false);
    }
    Ok(self.progress_in_flight.is_idle())
  }

  pub(crate) fn has_observable_terminal(&self, info: Option<&dynwinrt::AsyncInfo>) -> bool {
    self.confirmed_terminal.load(Ordering::Acquire)
      || info.is_some()
      || self
        .completion
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_some()
  }

  pub(crate) fn cancel(
    self: &Arc<Self>,
    info: &dynwinrt::AsyncInfo,
    force: bool,
  ) -> dynwinrt::Result<()> {
    self.progress_active.store(false, Ordering::Release);
    if force {
      self.force_canceled.store(true, Ordering::Release);
    }
    // Attach completion before requesting cancel so PENDING_CANCELLED_OPS,
    // waitTerminal(), and native COM ownership stay intact even if toPromise()
    // was never called or JS releases the wrapper on force-cancel.
    let attach_result = self.ensure_completion(info);
    match &attach_result {
      Ok(completion) => {
        register_pending_cancelled(PendingCancelledEntry {
          kind: PendingCancelledKind::Observable {
            completion: completion.clone(),
            progress_in_flight: self.progress_in_flight.clone(),
          },
          owner_thread: self.owner_thread,
        });
      }
      Err(_) => {
        if info.is_terminal().unwrap_or(false) {
          self.confirmed_terminal.store(true, Ordering::Release);
          prune_settled_cancelled();
        } else {
          register_pending_cancelled(PendingCancelledEntry {
            kind: PendingCancelledKind::Unobservable {
              shared: self.clone(),
            },
            owner_thread: self.owner_thread,
          });
        }
      }
    }
    let cancel_result = info.cancel();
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
      if !self.confirmed_terminal.load(Ordering::Acquire) {
        return Err(attach_error);
      }
    }
    Ok(())
  }
}

fn trace_async(message: impl AsRef<str>) {
  if std::env::var_os("DYNWINRT_ASYNC_TRACE").is_some() {
    dynwinrt::diagnostics::stderr_ln!("[dynwinrt] async: {}", message.as_ref());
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

struct CapturedResolvers {
  sealed: bool,
  resolve_ref: napi::sys::napi_ref,
  reject_ref: napi::sys::napi_ref,
  status: napi::sys::napi_status,
}

unsafe impl Send for CapturedResolvers {}

unsafe extern "C" fn finalize_captured_resolvers(
  _env: napi::sys::napi_env,
  finalize_data: *mut c_void,
  _finalize_hint: *mut c_void,
) {
  if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
    if !finalize_data.is_null() {
      unsafe {
        drop(Arc::from_raw(
          finalize_data.cast::<Mutex<CapturedResolvers>>(),
        ))
      };
    }
  }))
  .is_err()
  {
    dynwinrt::diagnostics::stderr_ln!("[dynwinrt] panic in async promise resolver finalizer");
  }
}

unsafe extern "C" fn capture_promise_resolvers(
  env: napi::sys::napi_env,
  info: napi::sys::napi_callback_info,
) -> napi::sys::napi_value {
  std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
    let mut argc = 2usize;
    let mut argv = [ptr::null_mut(); 2];
    let mut data = ptr::null_mut();
    let status = unsafe {
      napi::sys::napi_get_cb_info(
        env,
        info,
        &mut argc,
        argv.as_mut_ptr(),
        ptr::null_mut(),
        &mut data,
      )
    };
    if !data.is_null() {
      let slot_mutex = unsafe { &*data.cast::<Mutex<CapturedResolvers>>() };
      let mut slot = slot_mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
      // Single-use & expiry-safe: ignore late or repeated invocations (e.g. from a
      // customized global Promise constructor that retained the executor function).
      if !slot.sealed && slot.resolve_ref.is_null() && slot.reject_ref.is_null() {
        slot.sealed = true;
        if status != napi::sys::Status::napi_ok {
          slot.status = status;
        } else if argc < 2 {
          slot.status = napi::sys::Status::napi_invalid_arg;
        } else {
          let mut t0 = napi::sys::ValueType::napi_undefined;
          let mut t1 = napi::sys::ValueType::napi_undefined;
          let ts0 = unsafe { napi::sys::napi_typeof(env, argv[0], &mut t0) };
          let ts1 = unsafe { napi::sys::napi_typeof(env, argv[1], &mut t1) };
          if ts0 != napi::sys::Status::napi_ok || ts1 != napi::sys::Status::napi_ok {
            slot.status = if ts0 != napi::sys::Status::napi_ok {
              ts0
            } else {
              ts1
            };
          } else if t0 != napi::sys::ValueType::napi_function
            || t1 != napi::sys::ValueType::napi_function
          {
            slot.status = napi::sys::Status::napi_function_expected;
          } else {
            // Must create napi_refs INSIDE this callback before V8 closes its
            // HandleScope and invalidates the local argv handles.
            let s0 =
              unsafe { napi::sys::napi_create_reference(env, argv[0], 1, &mut slot.resolve_ref) };
            if s0 != napi::sys::Status::napi_ok {
              slot.status = s0;
            } else {
              let s1 =
                unsafe { napi::sys::napi_create_reference(env, argv[1], 1, &mut slot.reject_ref) };
              slot.status = s1;
            }
          }
        }
      }
    }
    let mut undef = ptr::null_mut();
    let _ = unsafe { napi::sys::napi_get_undefined(env, &mut undef) };
    undef
  }))
  .unwrap_or_else(|_| {
    dynwinrt::diagnostics::stderr_ln!(
      "[dynwinrt] panic in async promise resolver capture callback"
    );
    ptr::null_mut()
  })
}

/// RAII rollback guard for N-API handles during Promise creation so any setup
/// error deletes all previously allocated references and async contexts.
struct PromiseResourceGuard {
  env: napi::sys::napi_env,
  resolve_ref: napi::sys::napi_ref,
  reject_ref: napi::sys::napi_ref,
  resource_ref: napi::sys::napi_ref,
  async_context: napi::sys::napi_async_context,
  armed: bool,
}

impl PromiseResourceGuard {
  fn new(env: napi::sys::napi_env) -> Self {
    Self {
      env,
      resolve_ref: ptr::null_mut(),
      reject_ref: ptr::null_mut(),
      resource_ref: ptr::null_mut(),
      async_context: ptr::null_mut(),
      armed: true,
    }
  }

  fn disarm(mut self) {
    self.armed = false;
  }
}

impl Drop for PromiseResourceGuard {
  fn drop(&mut self) {
    if !self.armed || self.env.is_null() {
      return;
    }
    if !self.async_context.is_null() {
      let _ = unsafe { napi::sys::napi_async_destroy(self.env, self.async_context) };
    }
    if !self.resource_ref.is_null() {
      let _ = unsafe { napi::sys::napi_delete_reference(self.env, self.resource_ref) };
    }
    if !self.resolve_ref.is_null() {
      let _ = unsafe { napi::sys::napi_delete_reference(self.env, self.resolve_ref) };
    }
    if !self.reject_ref.is_null() {
      let _ = unsafe { napi::sys::napi_delete_reference(self.env, self.reject_ref) };
    }
  }
}

struct AsyncPromiseState {
  id: u64,
  resolve_ref: napi::sys::napi_ref,
  reject_ref: napi::sys::napi_ref,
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
      dynwinrt::diagnostics::stderr_ln!(
        "[dynwinrt] async context destroy failed: {destroy_status:?}"
      );
    }
    for (label, reference) in [
      ("resource", self.resource_ref),
      ("resolve", self.resolve_ref),
      ("reject", self.reject_ref),
    ] {
      let delete_status = unsafe { napi::sys::napi_delete_reference(env, reference) };
      if delete_status != napi::sys::Status::napi_ok {
        dynwinrt::diagnostics::stderr_ln!(
          "[dynwinrt] async {label} reference delete failed: {delete_status:?}"
        );
      }
    }
    #[cfg(feature = "test-hooks")]
    LIVE_ASYNC_PROMISE_RESOURCES.fetch_sub(1, Ordering::AcqRel);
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

    match completion {
      Some(Completion::Bool(value)) => match unsafe { bool::to_napi_value(env, value) } {
        Ok(val) => self.invoke_resolver(env, true, val),
        Err(error) => self.reject_with_payload(
          env,
          WinRtErrorPayload::generic_async(format!("Async bool conversion failed: {error}")),
        ),
      },
      Some(Completion::Ready) => {
        let result = dispatcher
          .take_operation(self.id)
          .ok_or_else(|| WinRtErrorPayload::generic_async("Async operation was unavailable"))
          .and_then(|operation| collect_async_result(self, &operation))
          .and_then(|value| {
            unsafe { DynWinRTValue::to_napi_value(env, DynWinRTValue::new(value)) }.map_err(
              |error| {
                WinRtErrorPayload::generic_async(format!("Async result conversion failed: {error}"))
              },
            )
          });
        match result {
          Ok(val) => self.invoke_resolver(env, true, val),
          Err(payload) => self.reject_with_payload(env, payload),
        }
      }
      Some(Completion::Failed(error)) => {
        self.reject_with_payload(env, error);
      }
      None => {
        self.reject_with_payload(
          env,
          WinRtErrorPayload::generic_async("Async completion result was unavailable"),
        );
      }
    }

    self.cleanup_resources(env);
    dispatcher.finish_promise(self.id, env);
  }

  fn invoke_resolver(
    &self,
    env: napi::sys::napi_env,
    is_resolve: bool,
    arg: napi::sys::napi_value,
  ) {
    let reference = if is_resolve {
      self.resolve_ref
    } else {
      self.reject_ref
    };
    let mut fn_val = ptr::null_mut();
    let fn_status = unsafe { napi::sys::napi_get_reference_value(env, reference, &mut fn_val) };
    if fn_status != napi::sys::Status::napi_ok || fn_val.is_null() {
      dynwinrt::diagnostics::stderr_ln!(
        "[dynwinrt] async promise resolver lookup failed: {fn_status:?}"
      );
      return;
    }
    let mut global = ptr::null_mut();
    let global_status = unsafe { napi::sys::napi_get_global(env, &mut global) };
    if global_status != napi::sys::Status::napi_ok {
      dynwinrt::diagnostics::stderr_ln!(
        "[dynwinrt] async promise global lookup failed: {global_status:?}"
      );
      return;
    }
    let mut ignored = ptr::null_mut();
    let call_status = unsafe {
      napi::sys::napi_make_callback(
        env,
        self.async_context,
        global,
        fn_val,
        1,
        &arg,
        &mut ignored,
      )
    };
    if call_status != napi::sys::Status::napi_ok {
      dynwinrt::diagnostics::stderr_ln!(
        "[dynwinrt] async promise settlement callback failed: {call_status:?}"
      );
      let mut pending = false;
      if unsafe { napi::sys::napi_is_exception_pending(env, &mut pending) }
        == napi::sys::Status::napi_ok
        && pending
      {
        let mut exc = ptr::null_mut();
        let _ = unsafe { napi::sys::napi_get_and_clear_last_exception(env, &mut exc) };
      }
    }
  }

  fn reject_with_payload(&self, env: napi::sys::napi_env, payload: WinRtErrorPayload) {
    let rejection = match winrt_error::create_error_value(env, &payload) {
      Ok(error) => error,
      Err(error) => {
        dynwinrt::diagnostics::stderr_ln!(
          "[dynwinrt] async promise error creation failed: {error}"
        );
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
    self.invoke_resolver(env, false, rejection);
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
  // Direct weak link to WaiterTable (independent of JS wrapper survival) so
  // both timed and untimed waiters are removed on settle or env shutdown.
  waiter_cleanup: Option<(Weak<Mutex<WaiterTable>>, u64)>,
}

impl Drop for RegisteredPromise {
  fn drop(&mut self) {
    if let Some((waiters, waiter_id)) = self.waiter_cleanup.take() {
      if let Some(waiters) = waiters.upgrade() {
        let removed = waiters
          .lock()
          .unwrap_or_else(|poisoned| poisoned.into_inner())
          .waiters
          .remove(&waiter_id);
        if let Some(removed) = removed {
          if let Some((dispatcher, timer_id)) = removed.timer_id {
            if let Some(dispatcher) = dispatcher.upgrade() {
              dispatcher.cancel_timer(timer_id);
            }
          }
        }
      }
    }
  }
}

struct TimerEntry {
  id: u64,
  deadline_ms: u64,
  state: Arc<AsyncPromiseState>,
  waiters: Weak<Mutex<WaiterTable>>,
  waiter_id: u64,
}

struct TimerQueueState {
  shutdown: bool,
  next_timer_id: u64,
  entries: Vec<TimerEntry>,
}

/// Single lazily-started background timer thread per Node `Env` serving all
/// `waitTerminal(timeoutMs)` calls with chunked monotonic waits up to
/// `Number.MAX_SAFE_INTEGER` milliseconds.
struct EnvTimerScheduler {
  epoch: Instant,
  queue: Mutex<TimerQueueState>,
  condvar: Condvar,
  thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl EnvTimerScheduler {
  fn new() -> Self {
    Self {
      epoch: Instant::now(),
      queue: Mutex::new(TimerQueueState {
        shutdown: false,
        next_timer_id: 1,
        entries: Vec::new(),
      }),
      condvar: Condvar::new(),
      thread: Mutex::new(None),
    }
  }

  fn elapsed_ms(&self) -> u64 {
    self.epoch.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
  }

  fn ensure_started(self: &Arc<Self>) -> napi::Result<()> {
    let mut handle_slot = self
      .thread
      .lock()
      .unwrap_or_else(|error| error.into_inner());
    if handle_slot.is_some() {
      return Ok(());
    }
    let queue_shutdown = self
      .queue
      .lock()
      .unwrap_or_else(|error| error.into_inner())
      .shutdown;
    if queue_shutdown {
      return Err(napi::Error::from_reason(
        "Cannot start waitTerminal timer while the Node environment is closing",
      ));
    }
    let scheduler = self.clone();
    let handle = std::thread::Builder::new()
      .name("dynwinrt-async-timer".into())
      .spawn(move || scheduler.run_loop())
      .map_err(|error| {
        napi::Error::from_reason(format!(
          "Failed to start waitTerminal timer thread: {error}"
        ))
      })?;
    *handle_slot = Some(handle);
    Ok(())
  }

  fn run_loop(&self) {
    let mut guard = self.queue.lock().unwrap_or_else(|error| error.into_inner());
    loop {
      if guard.shutdown {
        return;
      }
      let now_ms = self.elapsed_ms();
      let mut expired = Vec::new();
      let mut next_deadline: Option<u64> = None;
      let mut idx = 0;
      while idx < guard.entries.len() {
        if guard.entries[idx].deadline_ms <= now_ms {
          expired.push(guard.entries.swap_remove(idx));
        } else {
          let deadline = guard.entries[idx].deadline_ms;
          next_deadline = Some(match next_deadline {
            Some(current) => current.min(deadline),
            None => deadline,
          });
          idx += 1;
        }
      }
      if !expired.is_empty() {
        drop(guard);
        for entry in expired {
          // Arbitrate timeout vs native terminal via WaiterTable removal: if
          // the table is still alive, only settle `false` when this timer
          // claims the waiter before native completion drains it; if the table
          // was already dropped (e.g. uncancelled op released/GC'd without
          // settling), still settle `false` (no-op if completion already won).
          let should_timeout = match entry.waiters.upgrade() {
            Some(waiters) => waiters
              .lock()
              .unwrap_or_else(|poisoned| poisoned.into_inner())
              .waiters
              .remove(&entry.waiter_id)
              .is_some(),
            None => true,
          };
          if should_timeout {
            entry.state.complete(Completion::Bool(false));
          }
        }
        guard = self.queue.lock().unwrap_or_else(|error| error.into_inner());
        continue;
      }
      match next_deadline {
        None => {
          guard = self
            .condvar
            .wait(guard)
            .unwrap_or_else(|error| error.into_inner());
        }
        Some(deadline_ms) => {
          let remaining_ms = deadline_ms.saturating_sub(now_ms);
          let wait_dur = Duration::from_millis(remaining_ms).min(MAX_CV_WAIT);
          let (next, _) = self
            .condvar
            .wait_timeout(guard, wait_dur)
            .unwrap_or_else(|error| error.into_inner());
          guard = next;
        }
      }
    }
  }

  fn schedule(
    &self,
    timeout_ms: u64,
    state: Arc<AsyncPromiseState>,
    waiters: Weak<Mutex<WaiterTable>>,
    waiter_id: u64,
  ) -> Option<u64> {
    let deadline_ms = self.elapsed_ms().saturating_add(timeout_ms);
    let mut guard = self.queue.lock().unwrap_or_else(|error| error.into_inner());
    if guard.shutdown {
      return None;
    }
    let id = guard.next_timer_id;
    guard.next_timer_id = id.wrapping_add(1);
    guard.entries.push(TimerEntry {
      id,
      deadline_ms,
      state,
      waiters,
      waiter_id,
    });
    self.condvar.notify_all();
    Some(id)
  }

  fn cancel(&self, timer_id: u64) {
    let mut guard = self.queue.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(pos) = guard.entries.iter().position(|entry| entry.id == timer_id) {
      guard.entries.swap_remove(pos);
      self.condvar.notify_all();
    }
  }

  fn shutdown(&self) {
    let drained = {
      let mut guard = self.queue.lock().unwrap_or_else(|error| error.into_inner());
      guard.shutdown = true;
      self.condvar.notify_all();
      std::mem::take(&mut guard.entries)
    };
    for entry in drained {
      if let Some(waiters) = entry.waiters.upgrade() {
        waiters
          .lock()
          .unwrap_or_else(|poisoned| poisoned.into_inner())
          .waiters
          .remove(&entry.waiter_id);
      }
    }
    let handle = self
      .thread
      .lock()
      .unwrap_or_else(|error| error.into_inner())
      .take();
    if let Some(handle) = handle {
      let _ = handle.join();
    }
  }
}

struct RetainedCancelledOp {
  // Owned and dropped ONLY on the originating JS thread (inside
  // `prune_retained_cancelled` or `cleanup_env`) so apartment affinity is preserved.
  operation: dynwinrt::WinRTValue,
  shared: Arc<SharedJsAsyncState>,
}

enum TsfnWork {
  Settle(Arc<AsyncPromiseState>),
  PruneCancelled(Weak<EnvAsyncDispatcher>),
}

struct EnvAsyncDispatcher {
  env: napi::sys::napi_env,
  js_thread_id: u32,
  promise_ctor_ref: AtomicPtr<napi::sys::napi_ref__>,
  tsfn: AtomicPtr<napi::sys::napi_threadsafe_function__>,
  tsfn_open: RwLock<bool>,
  closing: AtomicBool,
  next_id: AtomicU64,
  registry: Mutex<HashMap<u64, RegisteredPromise>>,
  retained_cancelled: Mutex<Vec<RetainedCancelledOp>>,
  tsfn_referenced: AtomicBool,
  queue: Mutex<Option<QueueRegistration>>,
  progress_gates: Mutex<Vec<Weak<AtomicBool>>>,
  timer_scheduler: Arc<EnvTimerScheduler>,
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

    let mut global = ptr::null_mut();
    status_result("Failed to fetch global for Promise constructor", unsafe {
      napi::sys::napi_get_global(raw_env, &mut global)
    })?;
    let mut promise_ctor = ptr::null_mut();
    status_result("Failed to fetch global Promise constructor", unsafe {
      napi::sys::napi_get_named_property(raw_env, global, c"Promise".as_ptr(), &mut promise_ctor)
    })?;
    let mut promise_ctor_ref = ptr::null_mut();
    status_result("Failed to retain Promise constructor reference", unsafe {
      napi::sys::napi_create_reference(raw_env, promise_ctor, 1, &mut promise_ctor_ref)
    })?;

    let mut tsfn = std::ptr::null_mut();
    let tsfn_status = unsafe {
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
    };
    if tsfn_status != napi::sys::Status::napi_ok {
      unsafe { napi::sys::napi_delete_reference(raw_env, promise_ctor_ref) };
      return Err(status_error(
        "Failed to create shared async dispatcher",
        tsfn_status,
      ));
    }
    let unref_status = unsafe { napi::sys::napi_unref_threadsafe_function(raw_env, tsfn) };
    if unref_status != napi::sys::Status::napi_ok {
      unsafe {
        napi::sys::napi_delete_reference(raw_env, promise_ctor_ref);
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
      promise_ctor_ref: AtomicPtr::new(promise_ctor_ref),
      tsfn: AtomicPtr::new(tsfn),
      tsfn_open: RwLock::new(true),
      closing: AtomicBool::new(false),
      next_id: AtomicU64::new(1),
      registry: Mutex::new(HashMap::new()),
      retained_cancelled: Mutex::new(Vec::new()),
      tsfn_referenced: AtomicBool::new(false),
      queue: Mutex::new(None),
      progress_gates: Mutex::new(Vec::new()),
      timer_scheduler: Arc::new(EnvTimerScheduler::new()),
    });

    trace_async(format!(
      "created shared Node dispatcher for env {raw_env:p}"
    ));
    Ok(dispatcher)
  }

  fn destroy_unregistered(&self) {
    let ctor_ref = self
      .promise_ctor_ref
      .swap(ptr::null_mut(), Ordering::AcqRel);
    if !ctor_ref.is_null() {
      let _ = unsafe { napi::sys::napi_delete_reference(self.env, ctor_ref) };
    }
    let raw_tsfn = self.tsfn.swap(ptr::null_mut(), Ordering::AcqRel);
    if !raw_tsfn.is_null() {
      unsafe {
        napi::sys::napi_release_threadsafe_function(
          raw_tsfn,
          napi::sys::ThreadsafeFunctionReleaseMode::abort,
        );
      }
    }
  }

  fn get_or_create(env: Env) -> napi::Result<Arc<Self>> {
    let key = env.raw() as usize;
    if let Some(dispatcher) = ENV_DISPATCHERS
      .lock()
      .unwrap_or_else(|error| error.into_inner())
      .get(&key)
      .cloned()
    {
      return Ok(dispatcher);
    }

    // Create OUTSIDE the process-wide ENV_DISPATCHERS lock so user-observable
    // JS property access (globalThis.Promise) cannot deadlock on re-entry.
    let created = Self::create(env)?;
    let mut dispatchers = ENV_DISPATCHERS
      .lock()
      .unwrap_or_else(|error| error.into_inner());
    if let Some(existing) = dispatchers.get(&key).cloned() {
      drop(dispatchers);
      created.destroy_unregistered();
      return Ok(existing);
    }
    let cleanup_dispatcher = created.clone();
    if let Err(error) = env.add_env_cleanup_hook(cleanup_dispatcher, |dispatcher| {
      dispatcher.cleanup_env();
    }) {
      drop(dispatchers);
      created.destroy_unregistered();
      return Err(error);
    }
    dispatchers.insert(key, created.clone());
    Ok(created)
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
      registry.insert(
        state.id,
        RegisteredPromise {
          state,
          operation,
          waiter_cleanup: None,
        },
      );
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
          dynwinrt::diagnostics::stderr_ln!(
            "[dynwinrt] shared async dispatcher unref failed: {status:?}"
          );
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
      dynwinrt::diagnostics::stderr_ln!(
        "[dynwinrt] DispatcherQueue async handle scope open failed: {open_status:?}"
      );
      state.abandon();
      return;
    }
    state.settle_on_js(self.env);
    self.prune_retained_cancelled();
    let close_status = unsafe { napi::sys::napi_close_handle_scope(self.env, scope) };
    if close_status != napi::sys::Status::napi_ok {
      dynwinrt::diagnostics::stderr_ln!(
        "[dynwinrt] DispatcherQueue async handle scope close failed: {close_status:?}"
      );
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

    let data = Box::into_raw(Box::new(TsfnWork::Settle(state.clone()))).cast();
    let status = unsafe {
      napi::sys::napi_call_threadsafe_function(
        raw_tsfn,
        data,
        napi::sys::ThreadsafeFunctionCallMode::nonblocking,
      )
    };
    drop(open);
    if status != napi::sys::Status::napi_ok {
      unsafe { drop(Box::from_raw(data.cast::<TsfnWork>())) };
      if status == napi::sys::Status::napi_closing {
        state.abandon();
      } else {
        dynwinrt::diagnostics::stderr_ln!(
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

  fn request_prune_cancelled(self: &Arc<Self>) {
    let open = self
      .tsfn_open
      .read()
      .unwrap_or_else(|error| error.into_inner());
    if !*open || self.closing.load(Ordering::Acquire) {
      return;
    }
    let raw_tsfn = self.tsfn.load(Ordering::Acquire);
    if raw_tsfn.is_null() {
      return;
    }
    let data = Box::into_raw(Box::new(TsfnWork::PruneCancelled(Arc::downgrade(self)))).cast();
    let status = unsafe {
      napi::sys::napi_call_threadsafe_function(
        raw_tsfn,
        data,
        napi::sys::ThreadsafeFunctionCallMode::nonblocking,
      )
    };
    drop(open);
    if status != napi::sys::Status::napi_ok {
      unsafe { drop(Box::from_raw(data.cast::<TsfnWork>())) };
    }
  }

  fn retain_cancelled_op(
    self: &Arc<Self>,
    operation: dynwinrt::WinRTValue,
    shared: Arc<SharedJsAsyncState>,
  ) -> napi::Result<()> {
    debug_assert_eq!(unsafe { GetCurrentThreadId() }, self.js_thread_id);
    if self.closing.load(Ordering::Acquire) {
      return Err(napi::Error::from_reason(
        "Cannot retain cancelled async operation while the Node environment is closing",
      ));
    }
    shared.owner_env.store(self.env as usize, Ordering::Release);
    if shared.is_confirmed_settled() {
      return Ok(());
    }
    *shared
      .owner_dispatcher
      .lock()
      .unwrap_or_else(|error| error.into_inner()) = Some(Arc::downgrade(self));
    let mut dropped = Vec::new();
    {
      let mut list = self
        .retained_cancelled
        .lock()
        .unwrap_or_else(|error| error.into_inner());
      let mut idx = 0;
      while idx < list.len() {
        if list[idx].shared.is_confirmed_settled() {
          dropped.push(list.swap_remove(idx));
        } else {
          idx += 1;
        }
      }
      if !shared.is_confirmed_settled()
        && !list.iter().any(|entry| Arc::ptr_eq(&entry.shared, &shared))
      {
        list.push(RetainedCancelledOp { operation, shared });
      }
    }
    drop(dropped);
    Ok(())
  }

  fn prune_retained_cancelled(&self) {
    debug_assert_eq!(unsafe { GetCurrentThreadId() }, self.js_thread_id);
    // Poll IAsyncInfo::Status strictly OUTSIDE the `retained_cancelled` lock
    // for retained unobservable cancelled operations so that even if a caller
    // released its JS handle after a put_Completed registration failure, late
    // native completion unblocks final apartment exit cleanly.
    let unobservable_probes: Vec<(dynwinrt::WinRTValue, Arc<SharedJsAsyncState>)> = {
      let list = self
        .retained_cancelled
        .lock()
        .unwrap_or_else(|error| error.into_inner());
      list
        .iter()
        .filter(|entry| !entry.shared.is_confirmed_settled() && !entry.shared.has_completion())
        .map(|entry| (entry.operation.clone(), entry.shared.clone()))
        .collect()
    };
    let mut newly_terminal = false;
    for (operation, shared) in unobservable_probes {
      if let dynwinrt::WinRTValue::Async(info) = &operation {
        if info.is_terminal().unwrap_or(false) {
          shared.confirmed_terminal.store(true, Ordering::Release);
          newly_terminal = true;
        }
      }
    }
    let mut dropped = Vec::new();
    {
      let mut list = self
        .retained_cancelled
        .lock()
        .unwrap_or_else(|error| error.into_inner());
      let mut idx = 0;
      while idx < list.len() {
        if list[idx].shared.is_confirmed_settled() {
          dropped.push(list.swap_remove(idx));
        } else {
          idx += 1;
        }
      }
    }
    drop(dropped);
    if newly_terminal {
      prune_settled_cancelled();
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

  fn unregister_queue(&self) -> Result<(), WinRtErrorPayload> {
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
        .map_err(WinRtErrorPayload::from_windows_async)?;
    }
    Ok(())
  }

  fn attach_waiter_cleanup(
    &self,
    promise_id: u64,
    waiters: Weak<Mutex<WaiterTable>>,
    waiter_id: u64,
  ) {
    let mut registry = self
      .registry
      .lock()
      .unwrap_or_else(|error| error.into_inner());
    if let Some(entry) = registry.get_mut(&promise_id) {
      entry.waiter_cleanup = Some((waiters, waiter_id));
    } else if let Some(waiters) = waiters.upgrade() {
      drop(registry);
      waiters
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .waiters
        .remove(&waiter_id);
    }
  }

  fn cancel_timer(&self, timer_id: u64) {
    self.timer_scheduler.cancel(timer_id);
  }

  fn promise_ctor(&self, env: napi::sys::napi_env) -> napi::Result<napi::sys::napi_value> {
    let ctor_ref = self.promise_ctor_ref.load(Ordering::Acquire);
    if ctor_ref.is_null() {
      return Err(napi::Error::from_reason(
        "Promise constructor reference unavailable during environment shutdown",
      ));
    }
    let mut ctor = ptr::null_mut();
    status_result("Failed to load Promise constructor reference", unsafe {
      napi::sys::napi_get_reference_value(env, ctor_ref, &mut ctor)
    })?;
    Ok(ctor)
  }

  fn cleanup_env(self: &Arc<Self>) {
    if self.closing.swap(true, Ordering::AcqRel) {
      return;
    }

    // Wake and join the shared waitTerminal timer thread before releasing the
    // TSFN or returning from env cleanup so no thread outlives Worker DLL unload.
    self.timer_scheduler.shutdown();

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

    let retained = {
      let mut list = self
        .retained_cancelled
        .lock()
        .unwrap_or_else(|error| error.into_inner());
      std::mem::take(&mut *list)
    };
    drop(retained);

    // Drop any unobservable pending-cancel entries tied to this torn-down env
    // so a dead Worker cannot permanently root SharedJsAsyncState process-wide.
    let env_key = self.env as usize;
    {
      let mut pending = PENDING_CANCELLED_OPS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
      pending.retain(|item| match &item.kind {
        PendingCancelledKind::Unobservable { shared } => {
          shared.owner_env.load(Ordering::Acquire) != env_key && !item.is_settled()
        }
        PendingCancelledKind::Observable { .. } => !item.is_settled(),
      });
    }

    let ctor_ref = self
      .promise_ctor_ref
      .swap(ptr::null_mut(), Ordering::AcqRel);
    if !ctor_ref.is_null() {
      let _ = unsafe { napi::sys::napi_delete_reference(self.env, ctor_ref) };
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
  if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
    if data.is_null() {
      return;
    }
    let work = unsafe { Box::from_raw(data.cast::<TsfnWork>()) };
    match *work {
      TsfnWork::Settle(state) => {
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
        dispatcher.prune_retained_cancelled();
      }
      TsfnWork::PruneCancelled(weak_dispatcher) => {
        if env.is_null() {
          return;
        }
        if let Some(dispatcher) = weak_dispatcher.upgrade() {
          if !dispatcher.closing.load(Ordering::Acquire) {
            dispatcher.prune_retained_cancelled();
          }
        }
      }
    }
  }))
  .is_err()
  {
    dynwinrt::diagnostics::stderr_ln!("[dynwinrt] panic in shared async dispatcher callback");
  }
}

fn collect_async_result(
  state: &AsyncPromiseState,
  operation: &dynwinrt::WinRTValue,
) -> Result<dynwinrt::WinRTValue, WinRtErrorPayload> {
  dynwinrt::get_async_results(operation)
    .map_err(WinRtErrorPayload::from_async_error)
    .and_then(|value| match value {
      dynwinrt::WinRTValue::RawPtr(_) | dynwinrt::WinRTValue::OutValue(_, _) => Err(
        WinRtErrorPayload::generic_async("Async GetResults returned an unresolved ABI pointer"),
      ),
      resolved => Ok(resolved),
    })
    .inspect_err(|error| {
      trace_async(format!(
        "promise {} GetResults failed: {}",
        state.id, error.message
      ));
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
  let promise_ctor = dispatcher.promise_ctor(raw_env)?;

  let mut guard = PromiseResourceGuard::new(raw_env);

  let captured = Arc::new(Mutex::new(CapturedResolvers {
    sealed: false,
    resolve_ref: ptr::null_mut(),
    reject_ref: ptr::null_mut(),
    status: napi::sys::Status::napi_ok,
  }));
  let raw_captured = Arc::into_raw(captured.clone());
  let mut executor = ptr::null_mut();
  let fn_status = unsafe {
    napi::sys::napi_create_function(
      raw_env,
      c"executor".as_ptr(),
      8,
      Some(capture_promise_resolvers),
      raw_captured.cast_mut().cast(),
      &mut executor,
    )
  };
  if fn_status != napi::sys::Status::napi_ok {
    unsafe { drop(Arc::from_raw(raw_captured)) };
    return Err(status_error("Failed to create Promise executor", fn_status));
  }
  let fin_status = unsafe {
    napi::sys::napi_add_finalizer(
      raw_env,
      executor,
      raw_captured.cast_mut().cast(),
      Some(finalize_captured_resolvers),
      ptr::null_mut(),
      ptr::null_mut(),
    )
  };
  if fin_status != napi::sys::Status::napi_ok {
    unsafe { drop(Arc::from_raw(raw_captured)) };
    return Err(status_error(
      "Failed to attach Promise executor finalizer",
      fin_status,
    ));
  }

  let mut promise = ptr::null_mut();
  let new_status =
    unsafe { napi::sys::napi_new_instance(raw_env, promise_ctor, 1, &executor, &mut promise) };
  // Seal the capture slot immediately so any customized Promise constructor
  // retaining the executor cannot write refs later, and hand captured refs to
  // the rollback guard immediately.
  let (resolve_ref, reject_ref, capture_status) = {
    let mut slot = captured
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner());
    slot.sealed = true;
    let r = slot.resolve_ref;
    let j = slot.reject_ref;
    let s = slot.status;
    slot.resolve_ref = ptr::null_mut();
    slot.reject_ref = ptr::null_mut();
    (r, j, s)
  };
  guard.resolve_ref = resolve_ref;
  guard.reject_ref = reject_ref;
  status_result("Failed to create async WinRT Promise", new_status)?;
  status_result(
    "Failed to retain Promise resolve/reject callbacks",
    capture_status,
  )?;
  let mut is_promise = false;
  status_result("Failed to validate created Promise", unsafe {
    napi::sys::napi_is_promise(raw_env, promise, &mut is_promise)
  })?;
  if !is_promise {
    return Err(napi::Error::from_reason(
      "Global Promise constructor did not return a native Promise",
    ));
  }
  if resolve_ref.is_null() || reject_ref.is_null() {
    return Err(napi::Error::from_reason(
      "Promise constructor did not supply resolve/reject callbacks",
    ));
  }

  let mut resource = ptr::null_mut();
  status_result("Failed to create async WinRT resource", unsafe {
    napi::sys::napi_create_object(raw_env, &mut resource)
  })?;
  let mut resource_ref = ptr::null_mut();
  status_result("Failed to retain async WinRT resource", unsafe {
    napi::sys::napi_create_reference(raw_env, resource, 1, &mut resource_ref)
  })?;
  guard.resource_ref = resource_ref;

  let mut resource_name = ptr::null_mut();
  status_result("Failed to create async WinRT resource name", unsafe {
    napi::sys::napi_create_string_utf8(
      raw_env,
      resource_name_bytes.as_ptr().cast(),
      resource_name_bytes.len() as isize,
      &mut resource_name,
    )
  })?;

  let mut async_context = ptr::null_mut();
  status_result("Failed to initialize async WinRT context", unsafe {
    napi::sys::napi_async_init(raw_env, resource, resource_name, &mut async_context)
  })?;
  guard.async_context = async_context;

  let id = dispatcher.next_id.fetch_add(1, Ordering::Relaxed);
  let state = Arc::new(AsyncPromiseState {
    id,
    resolve_ref,
    reject_ref,
    async_context,
    resource_ref,
    completion: Mutex::new(None),
    settled: AtomicBool::new(false),
    resources_cleaned: AtomicBool::new(false),
    fallback_queued: AtomicBool::new(false),
    dispatcher: Arc::downgrade(&dispatcher),
  });
  dispatcher.register_promise(state.clone(), operation, raw_env)?;
  guard.disarm();
  #[cfg(feature = "test-hooks")]
  LIVE_ASYNC_PROMISE_RESOURCES.fetch_add(1, Ordering::AcqRel);

  trace_async(format!("registered promise {id}"));
  Ok((promise, state, dispatcher))
}

pub(crate) fn register_env_progress_gate(env: Env, gate: &Arc<AtomicBool>) -> napi::Result<()> {
  let dispatcher = EnvAsyncDispatcher::get_or_create(env)?;
  dispatcher.register_progress_gate(gate);
  Ok(())
}

pub(crate) fn retain_cancelled_operation(
  env: Env,
  operation: dynwinrt::WinRTValue,
  shared: Arc<SharedJsAsyncState>,
) -> napi::Result<()> {
  let dispatcher = EnvAsyncDispatcher::get_or_create(env)?;
  dispatcher.retain_cancelled_op(operation, shared)
}

pub(crate) fn prune_retained_cancelled_for_env(env: Env) {
  if let Some(dispatcher) = EnvAsyncDispatcher::existing(env) {
    dispatcher.prune_retained_cancelled();
  }
}

pub(crate) fn prune_retained_cancelled_for_current_thread() {
  let current_tid = unsafe { GetCurrentThreadId() };
  let matching = ENV_DISPATCHERS
    .lock()
    .unwrap_or_else(|error| error.into_inner())
    .values()
    .filter(|dispatcher| dispatcher.js_thread_id == current_tid)
    .cloned()
    .collect::<Vec<_>>();
  for dispatcher in matching {
    dispatcher.prune_retained_cancelled();
  }
}

pub(crate) fn retained_cancelled_op_count_for_current_thread() -> usize {
  let current_tid = unsafe { GetCurrentThreadId() };
  let matching = ENV_DISPATCHERS
    .lock()
    .unwrap_or_else(|error| error.into_inner())
    .values()
    .filter(|dispatcher| dispatcher.js_thread_id == current_tid)
    .cloned()
    .collect::<Vec<_>>();
  matching
    .iter()
    .map(|dispatcher| {
      dispatcher
        .retained_cancelled
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .len()
    })
    .sum()
}

pub(crate) fn has_retained_cancelled_ops_for_current_thread() -> bool {
  retained_cancelled_op_count_for_current_thread() > 0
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
        let confirmed_terminal = shared.confirmed_terminal.clone();
        let callback_progress_active = shared.progress_active.clone();
        let in_flight = shared.progress_in_flight.clone();
        completion.on_complete(move |_status| {
          confirmed_terminal.store(true, Ordering::Release);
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
  // Convert the JS value BEFORE allocating the deferred so napi_resolve_deferred
  // always consumes and frees the deferred immediately, immune to mutable
  // globalThis.Promise.resolve.
  let js_value = unsafe { bool::to_napi_value(raw_env, value) }?;
  let mut deferred = ptr::null_mut();
  let mut promise = ptr::null_mut();
  status_result("Failed to create resolved bool Promise", unsafe {
    napi::sys::napi_create_promise(raw_env, &mut deferred, &mut promise)
  })?;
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
  let timeout_ms_u64 = match timeout_ms {
    None => None,
    Some(ms) => {
      if !ms.is_finite() || ms < 0.0 {
        return Err(napi::Error::from_reason(
          "waitTerminal: timeoutMs must be a non-negative finite number",
        ));
      }
      if ms > MAX_SAFE_TIMEOUT_MS {
        return Err(napi::Error::from_reason(
          "waitTerminal: timeoutMs exceeds Number.MAX_SAFE_INTEGER",
        ));
      }
      Some(ms.ceil() as u64)
    }
  };

  let dispatcher = EnvAsyncDispatcher::get_or_create(env)?;

  // Perform fallible status/completion checks BEFORE allocating and registering
  // a dispatcher Promise so no N-API resources can ever leak on error.
  if shared
    .is_settled(info)
    .map_err(|error| winrt_error::throw_dynwinrt(env, error))?
  {
    shared.deactivate_progress();
    prune_settled_cancelled();
    dispatcher.prune_retained_cancelled();
    return resolved_bool_promise(env, true);
  }

  if !shared.has_observable_terminal(info) {
    return Err(napi::Error::from_reason(
      "waitTerminal: async operation was released before a completion observer was attached",
    ));
  }

  if matches!(timeout_ms_u64, Some(0)) {
    return resolved_bool_promise(env, false);
  }

  // Ensure the single SharedJsAsyncState completion observer is attached.
  let has_completion = shared
    .completion
    .lock()
    .unwrap_or_else(|poisoned| poisoned.into_inner())
    .is_some();
  if !has_completion {
    let info = info.ok_or_else(|| {
      napi::Error::from_reason(
        "waitTerminal: async operation was released before a completion observer was attached",
      )
    })?;
    shared
      .ensure_completion(info)
      .map_err(|error| winrt_error::throw_dynwinrt(env, error))?;
  }

  // Start the shared timer thread BEFORE creating the JS Promise so thread
  // spawn failures cannot leave any pending Promise or N-API handle behind.
  if timeout_ms_u64.is_some() {
    dispatcher.timer_scheduler.ensure_started()?;
  }

  let (promise_raw, state, dispatcher) =
    create_async_promise_raw(env, None, b"dynwinrt.asyncWaitTerminal")?;
  let promise = PromiseRaw::new(env.raw(), promise_raw);

  let Some(waiter_id) = shared.register_waiter(state.clone(), None) else {
    // Already settled while attaching.
    return Ok(promise);
  };
  let weak_waiters = Arc::downgrade(&shared.waiters);
  dispatcher.attach_waiter_cleanup(state.id, weak_waiters.clone(), waiter_id);

  if let Some(ms) = timeout_ms_u64 {
    if let Some(timer_id) =
      dispatcher
        .timer_scheduler
        .schedule(ms, state.clone(), weak_waiters, waiter_id)
    {
      let attached_timer = {
        let mut table = shared
          .waiters
          .lock()
          .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = table.waiters.get_mut(&waiter_id) {
          entry.timer_id = Some((Arc::downgrade(&dispatcher), timer_id));
          true
        } else {
          false
        }
      };
      if !attached_timer {
        dispatcher.cancel_timer(timer_id);
      }
    }
  }

  Ok(promise)
}

#[napi]
/// Capture the current WinUI STA's system DispatcherQueue for Promise settlement.
pub fn register_winui_dispatcher_queue(env: Env) -> napi::Result<()> {
  EnvAsyncDispatcher::get_or_create(env)?.register_queue(env)
}

pub(crate) fn unregister_winui_dispatcher_queue_payload(env: Env) -> Result<(), WinRtErrorPayload> {
  if let Some(dispatcher) = EnvAsyncDispatcher::existing(env) {
    dispatcher.unregister_queue()
  } else {
    Ok(())
  }
}

#[napi]
/// Stop routing Promise settlements to the captured WinUI DispatcherQueue.
pub fn unregister_winui_dispatcher_queue(env: Env) -> napi::Result<()> {
  unregister_winui_dispatcher_queue_payload(env).map_err(|mut payload| {
    if payload.code.is_none() {
      payload.code = Some(winrt_error::CODE_GENERIC_FAILURE);
    }
    winrt_error::throw_payload(env, payload)
  })
}
