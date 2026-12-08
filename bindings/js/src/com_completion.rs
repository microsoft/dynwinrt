// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{
  cell::RefCell,
  collections::HashMap,
  ffi::c_void,
  ptr,
  sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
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
  managed_tsfn::ManagedTsfn,
  winrt_error::{self, WinRtErrorPayload},
  DynWinRTValue, WinGUID,
};

const MAX_PENDING: usize = 256;
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

// These maps contain COM pointers and N-API Promise resolver refs, and are NEVER
// shared with workers. Tokens are process-unique, so a recycled napi_env cannot
// revive one.
thread_local! {
  static OWNERS: RefCell<HashMap<usize, OwnerEnv>> = RefCell::new(HashMap::new());
}

struct OwnerEnv {
  env: sys::napi_env,
  promise_ctor_ref: sys::napi_ref,
  records: HashMap<u64, OwnerRecord>,
}

impl Drop for OwnerEnv {
  fn drop(&mut self) {
    // Close all signals before any owner references or N-API refs are released.
    // Windows may still hold the handler; this does not cancel the native op.
    for record in self.records.values() {
      if let OwnerRecord::Pending(record) = record {
        record.signal.close();
      }
    }
    self.records.clear();
    if !self.env.is_null() && !self.promise_ctor_ref.is_null() {
      let _ = unsafe { sys::napi_delete_reference(self.env, self.promise_ctor_ref) };
      self.promise_ctor_ref = ptr::null_mut();
    }
  }
}

/// Obtain a retained reference to the intrinsic `%Promise%` constructor without
/// reading mutable `globalThis.Promise`.
///
/// Allocates a probe Promise via `napi_create_promise`, immediately concludes
/// its `napi_deferred` with `undefined` so zero deferreds ever leak, and reads
/// `%Promise.prototype%.constructor`.
fn resolve_intrinsic_promise_ctor_ref(env: sys::napi_env) -> napi::Result<sys::napi_ref> {
  let mut undef = ptr::null_mut();
  status("Read undefined for probe Promise", unsafe {
    sys::napi_get_undefined(env, &mut undef)
  })?;
  let mut probe_deferred = ptr::null_mut();
  let mut probe_promise = ptr::null_mut();
  status("Create probe Promise for intrinsic constructor", unsafe {
    sys::napi_create_promise(env, &mut probe_deferred, &mut probe_promise)
  })?;
  // Always conclude the probe deferred immediately before any subsequent fallible step.
  status("Conclude probe Promise for intrinsic constructor", unsafe {
    sys::napi_resolve_deferred(env, probe_deferred, undef)
  })?;
  let mut proto = ptr::null_mut();
  status("Read intrinsic Promise prototype", unsafe {
    sys::napi_get_prototype(env, probe_promise, &mut proto)
  })?;
  let mut ctor = ptr::null_mut();
  status("Read intrinsic Promise constructor", unsafe {
    sys::napi_get_named_property(env, proto, c"constructor".as_ptr(), &mut ctor)
  })?;
  let mut ctor_type = sys::ValueType::napi_undefined;
  status("Inspect intrinsic Promise constructor", unsafe {
    sys::napi_typeof(env, ctor, &mut ctor_type)
  })?;
  if ctor_type != sys::ValueType::napi_function {
    return Err(napi::Error::from_reason(
      "Intrinsic Promise prototype constructor is not a function",
    ));
  }
  let mut ctor_ref = ptr::null_mut();
  status("Retain intrinsic Promise constructor", unsafe {
    sys::napi_create_reference(env, ctor, 1, &mut ctor_ref)
  })?;
  Ok(ctor_ref)
}

struct CapturedResolvers {
  sealed: bool,
  resolve_ref: sys::napi_ref,
  reject_ref: sys::napi_ref,
  status: sys::napi_status,
}

unsafe impl Send for CapturedResolvers {}

unsafe extern "C" fn finalize_captured_resolvers(
  _env: sys::napi_env,
  finalize_data: *mut c_void,
  _finalize_hint: *mut c_void,
) {
  if !finalize_data.is_null() {
    unsafe {
      drop(Arc::from_raw(
        finalize_data.cast::<Mutex<CapturedResolvers>>(),
      ))
    };
  }
}

unsafe extern "C" fn capture_promise_resolvers(
  env: sys::napi_env,
  info: sys::napi_callback_info,
) -> sys::napi_value {
  let mut argc = 2usize;
  let mut argv = [ptr::null_mut(); 2];
  let mut data = ptr::null_mut();
  let cb_status = unsafe {
    sys::napi_get_cb_info(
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
    if !slot.sealed && slot.resolve_ref.is_null() && slot.reject_ref.is_null() {
      slot.sealed = true;
      if cb_status != sys::Status::napi_ok {
        slot.status = cb_status;
      } else if argc < 2 {
        slot.status = sys::Status::napi_invalid_arg;
      } else {
        let mut t0 = sys::ValueType::napi_undefined;
        let mut t1 = sys::ValueType::napi_undefined;
        let ts0 = unsafe { sys::napi_typeof(env, argv[0], &mut t0) };
        let ts1 = unsafe { sys::napi_typeof(env, argv[1], &mut t1) };
        if ts0 != sys::Status::napi_ok || ts1 != sys::Status::napi_ok {
          slot.status = if ts0 != sys::Status::napi_ok {
            ts0
          } else {
            ts1
          };
        } else if t0 != sys::ValueType::napi_function || t1 != sys::ValueType::napi_function {
          slot.status = sys::Status::napi_function_expected;
        } else {
          let s0 = unsafe { sys::napi_create_reference(env, argv[0], 1, &mut slot.resolve_ref) };
          if s0 != sys::Status::napi_ok {
            slot.status = s0;
          } else {
            slot.status =
              unsafe { sys::napi_create_reference(env, argv[1], 1, &mut slot.reject_ref) };
          }
        }
      }
    }
  }
  let mut undef = ptr::null_mut();
  let _ = unsafe { sys::napi_get_undefined(env, &mut undef) };
  undef
}

/// RAII wrapper around `napi_ref`s to a native Promise's `(resolve, reject)`
/// functions plus its `napi_async_context`.
///
/// Constructed via the cached intrinsic `%Promise%` (never `globalThis.Promise`)
/// so host overrides cannot break it, and never holds an unsettled
/// `napi_deferred` so stale-token / owner-close / Worker teardown frees every
/// reference via `napi_delete_reference` with zero JS execution and zero leaks.
struct OwnedPromiseResolver {
  env: sys::napi_env,
  resolve_ref: sys::napi_ref,
  reject_ref: sys::napi_ref,
  resource_ref: sys::napi_ref,
  async_context: sys::napi_async_context,
}

impl OwnedPromiseResolver {
  fn create(
    env: sys::napi_env,
    promise_ctor_ref: sys::napi_ref,
  ) -> napi::Result<(sys::napi_value, Self)> {
    let mut resolver = Self {
      env,
      resolve_ref: ptr::null_mut(),
      reject_ref: ptr::null_mut(),
      resource_ref: ptr::null_mut(),
      async_context: ptr::null_mut(),
    };

    let mut promise_ctor = ptr::null_mut();
    status("Read cached intrinsic Promise constructor", unsafe {
      sys::napi_get_reference_value(env, promise_ctor_ref, &mut promise_ctor)
    })?;

    let captured = Arc::new(Mutex::new(CapturedResolvers {
      sealed: false,
      resolve_ref: ptr::null_mut(),
      reject_ref: ptr::null_mut(),
      status: sys::Status::napi_generic_failure,
    }));
    let raw_captured = Arc::into_raw(captured.clone());
    let mut executor = ptr::null_mut();
    let fn_status = unsafe {
      sys::napi_create_function(
        env,
        c"dynwinrtComCompletionExecutor".as_ptr(),
        29,
        Some(capture_promise_resolvers),
        raw_captured.cast_mut().cast(),
        &mut executor,
      )
    };
    if fn_status != sys::Status::napi_ok {
      unsafe { drop(Arc::from_raw(raw_captured)) };
      return Err(napi::Error::from_reason(format!(
        "Create COM completion promise executor: {}",
        Status::from(fn_status)
      )));
    }
    let fin_status = unsafe {
      sys::napi_add_finalizer(
        env,
        executor,
        raw_captured.cast_mut().cast(),
        Some(finalize_captured_resolvers),
        ptr::null_mut(),
        ptr::null_mut(),
      )
    };
    if fin_status != sys::Status::napi_ok {
      unsafe { drop(Arc::from_raw(raw_captured)) };
      return Err(napi::Error::from_reason(format!(
        "Attach COM completion executor finalizer: {}",
        Status::from(fin_status)
      )));
    }

    let mut promise = ptr::null_mut();
    let new_status =
      unsafe { sys::napi_new_instance(env, promise_ctor, 1, &executor, &mut promise) };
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
    resolver.resolve_ref = resolve_ref;
    resolver.reject_ref = reject_ref;
    status("Create native completion promise", new_status)?;
    status("Retain native completion promise callbacks", capture_status)?;
    let mut is_promise = false;
    status("Validate native completion promise", unsafe {
      sys::napi_is_promise(env, promise, &mut is_promise)
    })?;
    if !is_promise {
      return Err(napi::Error::from_reason(
        "Intrinsic Promise constructor did not return a native Promise",
      ));
    }

    let mut resource = ptr::null_mut();
    status("Create native completion async resource", unsafe {
      sys::napi_create_object(env, &mut resource)
    })?;
    status("Retain native completion async resource", unsafe {
      sys::napi_create_reference(env, resource, 1, &mut resolver.resource_ref)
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
      sys::napi_async_init(env, resource, resource_name, &mut resolver.async_context)
    })?;

    Ok((promise, resolver))
  }

  fn cleanup(&mut self) {
    if self.env.is_null() {
      return;
    }
    if !self.async_context.is_null() {
      let _ = unsafe { sys::napi_async_destroy(self.env, self.async_context) };
      self.async_context = ptr::null_mut();
    }
    for reference in [
      &mut self.resource_ref,
      &mut self.resolve_ref,
      &mut self.reject_ref,
    ] {
      if !reference.is_null() {
        let _ = unsafe { sys::napi_delete_reference(self.env, *reference) };
        *reference = ptr::null_mut();
      }
    }
    self.env = ptr::null_mut();
  }

  fn invoke(&mut self, is_resolve: bool, arg: sys::napi_value) -> napi::Result<()> {
    let env = self.env;
    if env.is_null() {
      return Ok(());
    }
    let reference = if is_resolve {
      self.resolve_ref
    } else {
      self.reject_ref
    };
    let result = (|| {
      let mut fn_val = ptr::null_mut();
      status("Read native completion promise callback", unsafe {
        sys::napi_get_reference_value(env, reference, &mut fn_val)
      })?;
      let mut global = ptr::null_mut();
      status("Read global object for native completion", unsafe {
        sys::napi_get_global(env, &mut global)
      })?;
      let mut ignored = ptr::null_mut();
      let call_status = unsafe {
        sys::napi_make_callback(
          env,
          self.async_context,
          global,
          fn_val,
          1,
          &arg,
          &mut ignored,
        )
      };
      if call_status != sys::Status::napi_ok {
        let mut pending = false;
        if unsafe { sys::napi_is_exception_pending(env, &mut pending) } == sys::Status::napi_ok
          && pending
        {
          let mut exc = ptr::null_mut();
          let _ = unsafe { sys::napi_get_and_clear_last_exception(env, &mut exc) };
        }
        return Err(napi::Error::from_reason(format!(
          "Settle native completion promise: {}",
          Status::from(call_status)
        )));
      }
      Ok(())
    })();
    self.cleanup();
    result
  }

  fn resolve(&mut self, value: sys::napi_value) -> napi::Result<()> {
    self.invoke(true, value)
  }

  fn reject_error(&mut self, error: CompletionError) -> napi::Result<()> {
    let env = self.env;
    if env.is_null() {
      return Ok(());
    }
    let value = create_completion_error_value(env, &error)?;
    self.invoke(false, value)
  }
}

impl Drop for OwnedPromiseResolver {
  fn drop(&mut self) {
    self.cleanup();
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
  resolver: OwnedPromiseResolver,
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
      let owner = owners
        .get_mut(&key)
        .ok_or_else(|| napi::Error::from_reason("Native COM completion environment is closing"))?;
      if owner.records.len() >= MAX_PENDING {
        return Err(napi::Error::from_reason(
          "Native COM completion limit (256) reached",
        ));
      }
      owner.records.insert(token, OwnerRecord::Starting);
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
        .and_then(|owner| owner.records.get_mut(&self.token))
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
        if let Some(owner) = owners.borrow_mut().get_mut(&self.env) {
          owner.records.remove(&self.token);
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

fn ensure_owner_environment(env: Env) -> napi::Result<sys::napi_ref> {
  let key = env.raw() as usize;
  if let Some(ctor_ref) = OWNERS.with(|owners| {
    owners
      .borrow()
      .get(&key)
      .map(|owner| owner.promise_ctor_ref)
  }) {
    return Ok(ctor_ref);
  }
  let promise_ctor_ref = resolve_intrinsic_promise_ctor_ref(env.raw())?;
  if let Err(error) = env.add_env_cleanup_hook(key, |key| {
    close_owner_environment(key);
  }) {
    let _ = unsafe { sys::napi_delete_reference(env.raw(), promise_ctor_ref) };
    return Err(error);
  }
  OWNERS.with(|owners| {
    owners.borrow_mut().insert(
      key,
      OwnerEnv {
        env: env.raw(),
        promise_ctor_ref,
        records: HashMap::new(),
      },
    );
  });
  Ok(promise_ctor_ref)
}

fn close_owner_environment(key: usize) {
  let pending = OWNERS.with(|owners| owners.borrow_mut().remove(&key));
  drop(pending);
}

fn take_pending(env: sys::napi_env, token: u64) -> Option<PendingCompletion> {
  let record = OWNERS.with(|owners| {
    owners
      .borrow_mut()
      .get_mut(&(env as usize))
      .and_then(|owner| owner.records.remove(&token))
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
    Ok(value) => pending.resolver.resolve(value),
    Err(error) => pending.resolver.reject_error(error),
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
    if let Err(error) = pending.resolver.reject_error(error) {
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
  let promise_ctor_ref = ensure_owner_environment(env)?;
  let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
  // Reserve before entering COM, which can reenter the caller's apartment.
  let reservation = StartReservation::reserve(env, token)?;
  let tsfn = ManagedTsfn::create_native_dispatch(
    env.raw(),
    dispatch,
    Some(Box::new(move |env| finalized(token, env))),
  )?;
  let (promise, mut resolver) = OwnedPromiseResolver::create(env.raw(), promise_ctor_ref)?;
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
        resolver,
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
      resolver.reject_error(error)?;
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
      .map_or(0, |owner| owner.records.len())
  })
}

#[cfg(feature = "test-hooks")]
#[napi]
pub fn com_completion_test_close_owner(env: Env) {
  close_owner_environment(env.raw() as usize);
}
