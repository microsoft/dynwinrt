// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{
  cell::RefCell,
  collections::HashMap,
  ptr,
  sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
  },
};

use dynwinrt::com::completion::{
  CompletionError, CompletionSignal, NativeSignalSink, OneShotContract, OneShotPlan,
  OwnerOperation, ResultArgument, StartArgument,
};
use napi::{
  bindgen_prelude::{PromiseRaw, ToNapiValue},
  sys, Env, Status,
};
use napi_derive::napi;
use serde::Deserialize;
use windows::core::GUID;

use super::{
  managed_tsfn::{ManagedTsfn, TsfnLifecycle},
  winrt_error::{self, WinRtErrorPayload},
  DynWinRTValue, WinGUID,
};

const MAX_PENDING: usize = 256;
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

// These maps contain COM pointers and guarded napi_deferred handles, and are
// NEVER shared with workers. Tokens are process-unique, so a recycled napi_env
// cannot revive one.
thread_local! {
  static OWNERS: RefCell<HashMap<usize, HashMap<u64, OwnerRecord>>> =
    RefCell::new(HashMap::new());
}

/// RAII wrapper around an N-API `napi_deferred` + `napi_async_context`.
///
/// Uses `napi_create_promise` directly (immune to mutable `globalThis.Promise`),
/// settles inside `napi_open_callback_scope` to preserve `AsyncLocalStorage`,
/// and consumes any still-live deferred on early drop while the environment is
/// alive so raw `napi_deferred` handles never leak.
struct OwnedPromiseDeferred {
  env: sys::napi_env,
  deferred: sys::napi_deferred,
  resource_ref: sys::napi_ref,
  async_context: sys::napi_async_context,
  lifecycle: Arc<TsfnLifecycle>,
  env_closing: bool,
}

impl OwnedPromiseDeferred {
  fn create(
    env: sys::napi_env,
    lifecycle: Arc<TsfnLifecycle>,
  ) -> napi::Result<(sys::napi_value, Self)> {
    let mut owned = Self {
      env,
      deferred: ptr::null_mut(),
      resource_ref: ptr::null_mut(),
      async_context: ptr::null_mut(),
      lifecycle,
      env_closing: false,
    };

    // Allocate async tracking resources BEFORE creating the napi_deferred so
    // any failure here never leaves an unsettled deferred handle behind.
    let mut resource = ptr::null_mut();
    status("Create native completion async resource", unsafe {
      sys::napi_create_object(env, &mut resource)
    })?;
    status("Retain native completion async resource", unsafe {
      sys::napi_create_reference(env, resource, 1, &mut owned.resource_ref)
    })?;
    let mut resource_name = ptr::null_mut();
    let name = b"dynwinrt.comCompletion";
    status("Create native completion resource name", unsafe {
      sys::napi_create_string_utf8(
        env,
        name.as_ptr().cast(),
        name.len() as isize,
        &mut resource_name,
      )
    })?;
    status("Initialize native completion async context", unsafe {
      sys::napi_async_init(env, resource, resource_name, &mut owned.async_context)
    })?;

    let mut promise = ptr::null_mut();
    status("Create native completion promise", unsafe {
      sys::napi_create_promise(env, &mut owned.deferred, &mut promise)
    })?;

    Ok((promise, owned))
  }

  fn mark_env_closing(&mut self) {
    self.env_closing = true;
  }

  fn cleanup_async_resources(&mut self) {
    if self.env.is_null() {
      return;
    }
    if !self.async_context.is_null() {
      let _ = unsafe { sys::napi_async_destroy(self.env, self.async_context) };
      self.async_context = ptr::null_mut();
    }
    if !self.resource_ref.is_null() {
      let _ = unsafe { sys::napi_delete_reference(self.env, self.resource_ref) };
      self.resource_ref = ptr::null_mut();
    }
    self.env = ptr::null_mut();
  }

  fn settle(
    &mut self,
    is_resolve: bool,
    value: sys::napi_value,
    use_callback_scope: bool,
  ) -> napi::Result<()> {
    let deferred = std::mem::replace(&mut self.deferred, ptr::null_mut());
    let env = self.env;
    if deferred.is_null() || env.is_null() {
      self.cleanup_async_resources();
      return Ok(());
    }

    let mut callback_scope = ptr::null_mut();
    if use_callback_scope && !self.resource_ref.is_null() && !self.async_context.is_null() {
      let mut resource = ptr::null_mut();
      if unsafe { sys::napi_get_reference_value(env, self.resource_ref, &mut resource) }
        == sys::Status::napi_ok
        && !resource.is_null()
      {
        let open_status = unsafe {
          sys::napi_open_callback_scope(env, resource, self.async_context, &mut callback_scope)
        };
        if open_status != sys::Status::napi_ok {
          callback_scope = ptr::null_mut();
        }
      }
    }

    let settle_status = if is_resolve {
      unsafe { sys::napi_resolve_deferred(env, deferred, value) }
    } else {
      unsafe { sys::napi_reject_deferred(env, deferred, value) }
    };

    if !callback_scope.is_null() {
      let _ = unsafe { sys::napi_close_callback_scope(env, callback_scope) };
    }
    self.cleanup_async_resources();
    status(
      if is_resolve {
        "Resolve native completion"
      } else {
        "Reject native completion"
      },
      settle_status,
    )
  }

  fn resolve(&mut self, value: sys::napi_value, use_callback_scope: bool) -> napi::Result<()> {
    self.settle(true, value, use_callback_scope)
  }

  fn reject_error(&mut self, error: CompletionError, use_callback_scope: bool) -> napi::Result<()> {
    let env = self.env;
    if self.deferred.is_null() || env.is_null() {
      self.cleanup_async_resources();
      return Ok(());
    }
    let value = match create_completion_error_value(env, &error) {
      Ok(value) => value,
      Err(build_error) => {
        // Still consume the deferred so a failure building the error object
        // never leaks a persistent napi_deferred handle.
        let mut pending = false;
        if unsafe { sys::napi_is_exception_pending(env, &mut pending) } == sys::Status::napi_ok
          && pending
        {
          let mut ignored = ptr::null_mut();
          let _ = unsafe { sys::napi_get_and_clear_last_exception(env, &mut ignored) };
        }
        let mut undef = ptr::null_mut();
        let _ = unsafe { sys::napi_get_undefined(env, &mut undef) };
        let _ = self.settle(false, undef, use_callback_scope);
        return Err(build_error);
      }
    };
    self.settle(false, value, use_callback_scope)
  }
}

impl Drop for OwnedPromiseDeferred {
  fn drop(&mut self) {
    let deferred = std::mem::replace(&mut self.deferred, ptr::null_mut());
    if !deferred.is_null() && !self.env.is_null() {
      // Only settle while the Node environment is still live; during actual env
      // teardown, V8 execution is terminating and Node reclaims pending
      // deferreds itself. Resolve with `undefined` rather than rejecting so an
      // unreturned or abandoned Promise never triggers UnhandledPromiseRejection.
      if !self.env_closing && !self.lifecycle.is_closing() {
        let mut scope = crate::direct_callback::CallbackHandleScope::open(self.env).ok();
        let mut undef = ptr::null_mut();
        if unsafe { sys::napi_get_undefined(self.env, &mut undef) } == sys::Status::napi_ok {
          let _ = unsafe { sys::napi_resolve_deferred(self.env, deferred, undef) };
        }
        if let Some(mut scope) = scope.take() {
          let _ = scope.close();
        }
      }
    }
    self.cleanup_async_resources();
  }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Descriptor {
  version: u32,
  kind: String,
  library: String,
  export: String,
  calling_convention: String,
  has_this: bool,
  start_parameters: Vec<StartParameter>,
  handler: HandlerDescriptor,
  result: ResultDescriptor,
  allowed_targets: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StartParameter {
  Utf16Path,
  RefIid,
  NullPropVariant,
  NativeSignal,
  OwnedOperation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HandlerDescriptor {
  iid: String,
  root: String,
  slot: usize,
  input: String,
  return_type: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultDescriptor {
  iid: String,
  root: String,
  slot: usize,
  outputs: Vec<ResultParameter>,
  return_type: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ResultParameter {
  Hresult,
  NullableOwnedInterface,
}

fn parse_contract(descriptor: &str) -> napi::Result<OneShotContract> {
  let descriptor: Descriptor = serde_json::from_str(descriptor).map_err(|error| {
    napi::Error::from_reason(format!("Invalid native completion descriptor: {error}"))
  })?;
  if descriptor.version != 1
    || descriptor.kind != "audio-activation"
    || descriptor.calling_convention != "system"
    || descriptor.has_this
    || descriptor.handler.root != "IUnknown"
    || descriptor.handler.input != "borrowed-operation"
    || descriptor.handler.return_type != "hresult"
    || descriptor.result.root != "IUnknown"
    || descriptor.result.return_type != "hresult"
  {
    return Err(napi::Error::from_reason(
      "Unsupported native completion descriptor",
    ));
  }
  fn guid(text: &str) -> napi::Result<GUID> {
    GUID::try_from(text).map_err(|_| napi::Error::from_reason("Invalid native completion IID"))
  }
  Ok(OneShotContract {
    library: descriptor.library,
    export: descriptor.export,
    start_arguments: descriptor
      .start_parameters
      .into_iter()
      .map(|parameter| match parameter {
        StartParameter::Utf16Path => StartArgument::Utf16Path,
        StartParameter::RefIid => StartArgument::RefIid,
        StartParameter::NullPropVariant => StartArgument::NullPropVariant,
        StartParameter::NativeSignal => StartArgument::NativeSignal,
        StartParameter::OwnedOperation => StartArgument::OwnedOperation,
      })
      .collect(),
    handler_iid: guid(&descriptor.handler.iid)?,
    handler_slot: descriptor.handler.slot,
    operation_iid: guid(&descriptor.result.iid)?,
    result_slot: descriptor.result.slot,
    result_arguments: descriptor
      .result
      .outputs
      .into_iter()
      .map(|parameter| match parameter {
        ResultParameter::Hresult => ResultArgument::HResult,
        ResultParameter::NullableOwnedInterface => ResultArgument::NullableOwnedInterface,
      })
      .collect(),
    allowed_targets: descriptor
      .allowed_targets
      .iter()
      .map(|iid| guid(iid))
      .collect::<napi::Result<_>>()?,
  })
}

struct PendingCompletion {
  deferred: OwnedPromiseDeferred,
  signal: Arc<CompletionSignal>,
  operation: OwnerOperation,
  _handler: NativeSignalSink,
  plan: OneShotPlan,
  target: GUID,
}

enum OwnerRecord {
  Starting,
  Pending(Box<PendingCompletion>),
}

struct StartReservation {
  env: usize,
  token: u64,
  armed: bool,
}

impl StartReservation {
  fn reserve(env: Env, token: u64) -> napi::Result<Self> {
    let key = env.raw() as usize;
    OWNERS.with(|owners| {
      let mut owners = owners.borrow_mut();
      let pending = owners
        .get_mut(&key)
        .ok_or_else(|| napi::Error::from_reason("Native COM completion environment is closing"))?;
      if pending.len() >= MAX_PENDING {
        return Err(napi::Error::from_reason(
          "Native COM completion limit (256) reached",
        ));
      }
      pending.insert(token, OwnerRecord::Starting);
      Ok(Self {
        env: key,
        token,
        armed: true,
      })
    })
  }

  fn publish(mut self, pending: PendingCompletion) -> napi::Result<()> {
    let mut pending = Some(pending);
    let published = OWNERS.with(|owners| {
      let mut owners = owners.borrow_mut();
      if let Some(record @ OwnerRecord::Starting) = owners
        .get_mut(&self.env)
        .and_then(|records| records.get_mut(&self.token))
      {
        *record = OwnerRecord::Pending(Box::new(pending.take().expect("unpublished completion")));
        true
      } else {
        false
      }
    });
    if !published {
      return Err(napi::Error::from_reason(
        "Native COM completion environment closed during start",
      ));
    }
    self.armed = false;
    Ok(())
  }
}

impl Drop for StartReservation {
  fn drop(&mut self) {
    if self.armed {
      OWNERS.with(|owners| {
        if let Some(records) = owners.borrow_mut().get_mut(&self.env) {
          records.remove(&self.token);
        }
      });
    }
  }
}

impl Drop for PendingCompletion {
  fn drop(&mut self) {
    self.signal.close();
  }
}

fn ensure_owner_environment(env: Env) -> napi::Result<()> {
  let key = env.raw() as usize;
  if OWNERS.with(|owners| owners.borrow().contains_key(&key)) {
    return Ok(());
  }
  env.add_env_cleanup_hook(key, |key| {
    close_owner_environment(key);
  })?;
  OWNERS.with(|owners| owners.borrow_mut().insert(key, HashMap::new()));
  Ok(())
}

fn close_owner_environment(key: usize) {
  let pending = OWNERS.with(|owners| owners.borrow_mut().remove(&key));
  // Close all signals before any owner references are released. Windows may
  // still hold the handler; this does not cancel the native operation.
  // Mark every already-published deferred as closing so teardown never wakes
  // returned JS Promises with `undefined` or emits UnhandledPromiseRejection.
  if let Some(mut pending) = pending {
    for record in pending.values_mut() {
      if let OwnerRecord::Pending(record) = record {
        record.signal.close();
        record.deferred.mark_env_closing();
      }
    }
    drop(pending);
  }
}

fn take_pending(env: sys::napi_env, token: u64) -> Option<PendingCompletion> {
  let record = OWNERS.with(|owners| {
    owners
      .borrow_mut()
      .get_mut(&(env as usize))
      .and_then(|pending| pending.remove(&token))
  });
  match record {
    Some(OwnerRecord::Pending(record)) => Some(*record),
    Some(OwnerRecord::Starting) | None => None,
  }
}

fn status(context: &str, result: sys::napi_status) -> napi::Result<()> {
  if result == sys::Status::napi_ok {
    Ok(())
  } else {
    Err(napi::Error::from_reason(format!(
      "{context}: {}",
      Status::from(result)
    )))
  }
}

fn create_completion_error_value(
  env: sys::napi_env,
  error: &CompletionError,
) -> napi::Result<sys::napi_value> {
  let payload = match error.hresult {
    Some(hr) => WinRtErrorPayload::from_hresult(hr.0, error.message.clone()),
    None => WinRtErrorPayload::generic(error.message.clone()),
  };
  let value = winrt_error::create_error_value(env, &payload)?;
  let stage = unsafe { String::to_napi_value(env, error.stage.to_owned()) }?;
  status("Set native completion stage", unsafe {
    sys::napi_set_named_property(env, value, c"stage".as_ptr(), stage)
  })?;
  Ok(value)
}

fn throw_completion_error(env: Env, error: CompletionError) -> napi::Error {
  match create_completion_error_value(env.raw(), &error) {
    Ok(value) => {
      if unsafe { sys::napi_throw(env.raw(), value) } == sys::Status::napi_ok {
        napi::Error::new(Status::PendingException, String::new())
      } else {
        napi::Error::from_reason(error.to_string())
      }
    }
    Err(_) => napi::Error::from_reason(error.to_string()),
  }
}

fn dispatch(token: u64, env: sys::napi_env) -> napi::Result<()> {
  let Some(mut pending) = take_pending(env, token) else {
    return Ok(());
  };
  pending.signal.close();
  let result = pending
    .plan
    .collect(&pending.operation, pending.target)
    .and_then(|object| {
      // napi-rs class construction can fail during worker termination before
      // installing its native finalizer. Keep the owned COM result in Rust
      // until an empty, finalizer-backed JS value has actually been created.
      let value = unsafe {
        DynWinRTValue::to_napi_value(env, DynWinRTValue::new(dynwinrt::WinRTValue::Null))
      }
      .map_err(|error| CompletionError::contract("projection", error.to_string()))?;
      unsafe {
        crate::native_class_ref::with_mut::<DynWinRTValue, _>(env, value, |wrapped| {
          *wrapped.winrt_mut() = dynwinrt::WinRTValue::Object(object);
          wrapped.bind_current_com_apartment()
        })
      }
      .map_err(|error| CompletionError::contract("projection", error.to_string()))?;
      Ok(value)
    });
  match result {
    Ok(value) => pending.deferred.resolve(value, true),
    Err(error) => pending.deferred.reject_error(error, true),
  }
}

fn finalized(token: u64, env: sys::napi_env) {
  if env.is_null() {
    return;
  }
  if let Some(mut pending) = take_pending(env, token) {
    let error = CompletionError::contract(
      "dispatch",
      "Native completion dispatcher closed before delivery",
    );
    if let Err(error) = pending.deferred.reject_error(error, true) {
      eprintln!("[dynwinrt] native completion finalization failed: {error}");
    }
  }
}

pub(crate) fn start_with_plan<'env>(
  env: Env,
  plan: OneShotPlan,
  path: &str,
  target: GUID,
) -> napi::Result<PromiseRaw<'env, DynWinRTValue>> {
  ensure_owner_environment(env)?;
  let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
  // Reserve before entering COM, which can reenter the caller's apartment.
  let reservation = StartReservation::reserve(env, token)?;
  let tsfn = ManagedTsfn::create_native_dispatch(
    env.raw(),
    dispatch,
    Some(Box::new(move |env| finalized(token, env))),
  )?;
  let lifecycle = tsfn.lifecycle();
  let (promise, mut deferred) = OwnedPromiseDeferred::create(env.raw(), lifecycle)?;
  let signal = CompletionSignal::new(move || {
    let result = tsfn.call(token);
    if result != Status::Ok && result != Status::Closing {
      // Releasing this last handle schedules owner-side finalization, which
      // rejects any still-pending promise rather than leaking a live TSFN.
      eprintln!("[dynwinrt] native completion enqueue failed: {result}");
    }
  });
  #[cfg(feature = "test-hooks")]
  super::com_completion_test_hooks::observe_signal(Arc::downgrade(&signal));
  let started = plan.create_signal_sink(signal.clone()).and_then(|handler| {
    plan
      .start(path, target, &handler)
      .map(|operation| (handler, operation))
  });
  match started {
    Ok((handler, operation)) => {
      reservation.publish(PendingCompletion {
        deferred,
        signal: signal.clone(),
        operation,
        _handler: handler,
        plan,
        target,
      })?;
      signal.publish();
    }
    Err(error) => {
      signal.close();
      deferred.reject_error(error, false)?;
    }
  }
  Ok(PromiseRaw::new(env.raw(), promise))
}

native_class! {
  pub struct DynComAsync;
}

#[napi]
impl DynComAsync {
  #[napi]
  pub fn activate_audio_interface<'env>(
    env: Env,
    descriptor: String,
    path: String,
    target: &WinGUID,
  ) -> napi::Result<PromiseRaw<'env, DynWinRTValue>> {
    let contract = parse_contract(&descriptor)?;
    #[cfg(feature = "test-hooks")]
    let plan = super::com_completion_test_hooks::prepare_plan(contract)
      .map_err(|error| throw_completion_error(env, error))?;
    #[cfg(not(feature = "test-hooks"))]
    let plan =
      OneShotPlan::prepare(contract).map_err(|error| throw_completion_error(env, error))?;
    start_with_plan(env, plan, &path, target.0)
  }
}

#[cfg(feature = "test-hooks")]
pub(crate) fn pending_count(env: Env) -> usize {
  OWNERS.with(|owners| {
    owners
      .borrow()
      .get(&(env.raw() as usize))
      .map_or(0, HashMap::len)
  })
}

#[cfg(feature = "test-hooks")]
#[napi]
pub fn com_completion_test_close_owner(env: Env) {
  close_owner_environment(env.raw() as usize);
}
