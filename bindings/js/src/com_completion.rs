// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{
  cell::RefCell,
  collections::HashMap,
  ffi::c_void,
  ptr,
  rc::{Rc, Weak},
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
  promise_factory_ref: Option<sys::napi_ref>,
  records: HashMap<u64, OwnerRecord>,
  delivering_microtasks: HashMap<u64, Rc<RefCell<ResolverState>>>,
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
    for state in self.delivering_microtasks.drain().map(|(_, state)| state) {
      state.borrow_mut().abandon();
    }
    if !self.env.is_null() {
      if let Some(factory_ref) = self.promise_factory_ref.take() {
        if !factory_ref.is_null() {
          let _ = unsafe { sys::napi_delete_reference(self.env, factory_ref) };
        }
      }
    }
  }
}

/// Compile the pure async arrow function `(async (t) => t)` once per env.
///
/// Invoking it runs ECMA-262 `AsyncFunctionStart` -> `NewPromiseCapability(%Promise%)`,
/// allocating a genuine intrinsic `%Promise%` with zero `napi_deferred` handles and
/// 100% immunity to `globalThis.Promise`, `Promise.prototype.constructor`, and
/// `Promise.prototype.then` tampering. Compiling a pure function literal via
/// `napi_run_script` executes zero user code and works even under
/// `--disallow-code-generation-from-strings`.
fn create_intrinsic_promise_factory_ref(env: sys::napi_env) -> napi::Result<sys::napi_ref> {
  const SOURCE: &[u8] = b"(async (t) => t)";
  let mut script = ptr::null_mut();
  status("Create intrinsic Promise factory script", unsafe {
    sys::napi_create_string_utf8(
      env,
      SOURCE.as_ptr().cast(),
      SOURCE.len() as isize,
      &mut script,
    )
  })?;
  let mut factory = ptr::null_mut();
  status("Compile intrinsic Promise factory", unsafe {
    sys::napi_run_script(env, script, &mut factory)
  })?;
  let mut factory_type = sys::ValueType::napi_undefined;
  status("Inspect intrinsic Promise factory", unsafe {
    sys::napi_typeof(env, factory, &mut factory_type)
  })?;
  if factory_type != sys::ValueType::napi_function {
    return Err(napi::Error::from_reason(
      "Intrinsic Promise factory did not evaluate to a function",
    ));
  }
  let mut factory_ref = ptr::null_mut();
  status("Retain intrinsic Promise factory", unsafe {
    sys::napi_create_reference(env, factory, 1, &mut factory_ref)
  })?;
  Ok(factory_ref)
}

struct PendingOutcome {
  is_resolve: bool,
  value_ref: sys::napi_ref,
}

enum ResolverPhase {
  WaitingForCapture {
    pending: Option<PendingOutcome>,
  },
  Captured {
    resolve_ref: sys::napi_ref,
    reject_ref: sys::napi_ref,
  },
  Done,
}

struct ResolverState {
  delivery: Option<Arc<crate::apartment_owners::PendingDelivery>>,
  env: sys::napi_env,
  resource_ref: sys::napi_ref,
  async_context: sys::napi_async_context,
  phase: ResolverPhase,
}

struct DetachedResolverResources {
  delivery: Option<Arc<crate::apartment_owners::PendingDelivery>>,
  env: sys::napi_env,
  resource_ref: sys::napi_ref,
  async_context: sys::napi_async_context,
  refs: [sys::napi_ref; 2],
}

impl Drop for DetachedResolverResources {
  fn drop(&mut self) {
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
    for reference in &mut self.refs {
      if !reference.is_null() {
        let _ = unsafe { sys::napi_delete_reference(self.env, *reference) };
        *reference = ptr::null_mut();
      }
    }
    self.env = ptr::null_mut();
  }
}

impl ResolverState {
  fn abandon(&mut self) {
    let phase = std::mem::replace(&mut self.phase, ResolverPhase::Done);
    let env = std::mem::replace(&mut self.env, ptr::null_mut());
    let resource_ref = std::mem::replace(&mut self.resource_ref, ptr::null_mut());
    let async_context = std::mem::replace(&mut self.async_context, ptr::null_mut());
    let refs = match phase {
      ResolverPhase::WaitingForCapture {
        pending: Some(outcome),
      } => [outcome.value_ref, ptr::null_mut()],
      ResolverPhase::Captured {
        resolve_ref,
        reject_ref,
      } => [resolve_ref, reject_ref],
      ResolverPhase::WaitingForCapture { pending: None } | ResolverPhase::Done => {
        [ptr::null_mut(), ptr::null_mut()]
      }
    };
    drop(DetachedResolverResources {
      delivery: self.delivery.take(),
      env,
      resource_ref,
      async_context,
      refs,
    });
  }
}

impl Drop for ResolverState {
  fn drop(&mut self) {
    self.abandon();
  }
}

struct ThenCallbackData {
  token: u64,
  state: Weak<RefCell<ResolverState>>,
}

unsafe extern "C" fn finalize_then_callback_data(
  _env: sys::napi_env,
  finalize_data: *mut c_void,
  _finalize_hint: *mut c_void,
) {
  if dynwinrt::diagnostics::catch_ffi_unwind(|| {
    if !finalize_data.is_null() {
      unsafe { drop(Box::from_raw(finalize_data.cast::<ThenCallbackData>())) };
    }
  })
  .is_none()
  {
    dynwinrt::diagnostics::stderr_ln!("[dynwinrt] panic in native completion callback finalizer");
  }
}

struct CallbackScopeGuard {
  env: sys::napi_env,
  scope: sys::napi_callback_scope,
}

impl Drop for CallbackScopeGuard {
  fn drop(&mut self) {
    if !self.env.is_null() && !self.scope.is_null() {
      let _ = unsafe { sys::napi_close_callback_scope(self.env, self.scope) };
    }
  }
}

fn invoke_resolver_fn(
  env: sys::napi_env,
  resources: &mut DetachedResolverResources,
  fn_val: sys::napi_value,
  arg: sys::napi_value,
) -> napi::Result<()> {
  let mut resource = ptr::null_mut();
  status("Read async resource for native completion", unsafe {
    sys::napi_get_reference_value(env, resources.resource_ref, &mut resource)
  })?;
  let mut scope = ptr::null_mut();
  status("Open callback scope for native completion", unsafe {
    sys::napi_open_callback_scope(env, resource, resources.async_context, &mut scope)
  })?;
  let _guard = CallbackScopeGuard { env, scope };

  let mut global = ptr::null_mut();
  status("Read global object for native completion", unsafe {
    sys::napi_get_global(env, &mut global)
  })?;
  let mut ignored = ptr::null_mut();
  // Scope entry runs async_hooks.before; only the resolver may leave the apartment.
  resources.delivery.take();
  let call_status = unsafe { sys::napi_call_function(env, global, fn_val, 1, &arg, &mut ignored) };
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
}

unsafe extern "C" fn then_capture_callback(
  env: sys::napi_env,
  info: sys::napi_callback_info,
) -> sys::napi_value {
  dynwinrt::diagnostics::catch_ffi_unwind(|| {
    let mut undef = ptr::null_mut();
    let _ = unsafe { sys::napi_get_undefined(env, &mut undef) };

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
    if cb_status != sys::Status::napi_ok || argc < 2 || data.is_null() {
      return undef;
    }
    let mut t0 = sys::ValueType::napi_undefined;
    let mut t1 = sys::ValueType::napi_undefined;
    if unsafe { sys::napi_typeof(env, argv[0], &mut t0) } != sys::Status::napi_ok
      || unsafe { sys::napi_typeof(env, argv[1], &mut t1) } != sys::Status::napi_ok
      || t0 != sys::ValueType::napi_function
      || t1 != sys::ValueType::napi_function
    {
      return undef;
    }

    let cb_data = unsafe { &*data.cast::<ThenCallbackData>() };
    let Some(state_rc) = cb_data.state.upgrade() else {
      return undef;
    };
    let token = cb_data.token;

    enum Action {
      None,
      Deliver {
        is_resolve: bool,
        value_ref: sys::napi_ref,
        resources: DetachedResolverResources,
      },
    }

    let action = {
      let mut state = state_rc.borrow_mut();
      match std::mem::replace(&mut state.phase, ResolverPhase::Done) {
        ResolverPhase::WaitingForCapture {
          pending: Some(outcome),
        } => {
          let state_env = std::mem::replace(&mut state.env, ptr::null_mut());
          let resource_ref = std::mem::replace(&mut state.resource_ref, ptr::null_mut());
          let async_context = std::mem::replace(&mut state.async_context, ptr::null_mut());
          Action::Deliver {
            is_resolve: outcome.is_resolve,
            value_ref: outcome.value_ref,
            resources: DetachedResolverResources {
              delivery: state.delivery.take(),
              env: state_env,
              resource_ref,
              async_context,
              refs: [outcome.value_ref, ptr::null_mut()],
            },
          }
        }
        ResolverPhase::WaitingForCapture { pending: None } => {
          let mut resolve_ref = ptr::null_mut();
          let mut reject_ref = ptr::null_mut();
          let s0 = unsafe { sys::napi_create_reference(env, argv[0], 1, &mut resolve_ref) };
          let s1 = if s0 == sys::Status::napi_ok {
            unsafe { sys::napi_create_reference(env, argv[1], 1, &mut reject_ref) }
          } else {
            s0
          };
          if s0 == sys::Status::napi_ok && s1 == sys::Status::napi_ok {
            state.phase = ResolverPhase::Captured {
              resolve_ref,
              reject_ref,
            };
          } else {
            if !resolve_ref.is_null() {
              let _ = unsafe { sys::napi_delete_reference(env, resolve_ref) };
            }
            if !reject_ref.is_null() {
              let _ = unsafe { sys::napi_delete_reference(env, reject_ref) };
            }
            state.abandon();
          }
          Action::None
        }
        other => {
          state.phase = other;
          Action::None
        }
      }
    };

    if let Action::Deliver {
      is_resolve,
      value_ref,
      mut resources,
    } = action
    {
      // Remove from OwnerEnv before invoking JS so continuations can reenter OWNERS.
      OWNERS.with(|owners| {
        if let Some(owner) = owners.borrow_mut().get_mut(&(env as usize)) {
          owner.delivering_microtasks.remove(&token);
        }
      });
      let mut val = ptr::null_mut();
      if unsafe { sys::napi_get_reference_value(env, value_ref, &mut val) } == sys::Status::napi_ok
      {
        let resolver_fn = if is_resolve { argv[0] } else { argv[1] };
        if let Err(error) = invoke_resolver_fn(env, &mut resources, resolver_fn, val) {
          dynwinrt::diagnostics::stderr_ln!(
            "[dynwinrt] native completion microtask settlement failed: {error}"
          );
        }
      }
      drop(resources);
    }

    undef
  })
  .unwrap_or_else(|| {
    dynwinrt::diagnostics::stderr_ln!(
      "[dynwinrt] panic in native completion then-capture callback"
    );
    ptr::null_mut()
  })
}

/// RAII handle to a genuine intrinsic `%Promise%` created via `(async (t) => t)`
/// with zero `napi_deferred` handles allocated.
///
/// Dropping an unsettled `OwnedPromiseResolver` (stale-token, owner-close,
/// `reservation.publish()` error, or Worker `env_cleanup_hook` teardown)
/// transitions the shared `ResolverState` to `Done` and deletes every `napi_ref`
/// and `napi_async_context` with zero JS execution and zero leaks.
struct OwnedPromiseResolver {
  token: u64,
  state: Rc<RefCell<ResolverState>>,
  settled: bool,
}

impl OwnedPromiseResolver {
  fn create(
    env: sys::napi_env,
    token: u64,
    promise_factory_ref: sys::napi_ref,
    delivery: Option<Arc<crate::apartment_owners::PendingDelivery>>,
  ) -> napi::Result<(sys::napi_value, Self)> {
    let mut resource = ptr::null_mut();
    status("Create native completion async resource", unsafe {
      sys::napi_create_object(env, &mut resource)
    })?;
    let mut resource_ref = ptr::null_mut();
    status("Retain native completion async resource", unsafe {
      sys::napi_create_reference(env, resource, 1, &mut resource_ref)
    })?;

    let state = Rc::new(RefCell::new(ResolverState {
      delivery,
      env,
      resource_ref,
      async_context: ptr::null_mut(),
      phase: ResolverPhase::WaitingForCapture { pending: None },
    }));
    let resolver = Self {
      token,
      state: state.clone(),
      settled: false,
    };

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
    let mut async_context = ptr::null_mut();
    status("Initialize native completion async context", unsafe {
      sys::napi_async_init(env, resource, resource_name, &mut async_context)
    })?;
    state.borrow_mut().async_context = async_context;

    // Build a fresh thenable whose own `then` property is installed via
    // `napi_define_properties` (bypassing any `Object.prototype.then` setter).
    let cb_data = Box::into_raw(Box::new(ThenCallbackData {
      token,
      state: Rc::downgrade(&state),
    }));
    let mut then_fn = ptr::null_mut();
    let fn_status = unsafe {
      sys::napi_create_function(
        env,
        c"then".as_ptr(),
        4,
        Some(then_capture_callback),
        cb_data.cast(),
        &mut then_fn,
      )
    };
    if fn_status != sys::Status::napi_ok {
      unsafe { drop(Box::from_raw(cb_data)) };
      return Err(napi::Error::from_reason(format!(
        "Create native completion thenable callback: {}",
        Status::from(fn_status)
      )));
    }
    let fin_status = unsafe {
      sys::napi_add_finalizer(
        env,
        then_fn,
        cb_data.cast(),
        Some(finalize_then_callback_data),
        ptr::null_mut(),
        ptr::null_mut(),
      )
    };
    if fin_status != sys::Status::napi_ok {
      unsafe { drop(Box::from_raw(cb_data)) };
      return Err(napi::Error::from_reason(format!(
        "Attach native completion thenable finalizer: {}",
        Status::from(fin_status)
      )));
    }

    let mut thenable = ptr::null_mut();
    status("Create native completion thenable", unsafe {
      sys::napi_create_object(env, &mut thenable)
    })?;
    let descriptor = sys::napi_property_descriptor {
      utf8name: c"then".as_ptr(),
      name: ptr::null_mut(),
      method: None,
      getter: None,
      setter: None,
      value: then_fn,
      attributes: sys::PropertyAttributes::default,
      data: ptr::null_mut(),
    };
    status("Define native completion thenable property", unsafe {
      sys::napi_define_properties(env, thenable, 1, &descriptor)
    })?;

    let mut factory_fn = ptr::null_mut();
    status("Read cached intrinsic Promise factory", unsafe {
      sys::napi_get_reference_value(env, promise_factory_ref, &mut factory_fn)
    })?;
    let mut undef = ptr::null_mut();
    status(
      "Read undefined receiver for intrinsic Promise factory",
      unsafe { sys::napi_get_undefined(env, &mut undef) },
    )?;
    let mut promise = ptr::null_mut();
    status("Create native completion promise", unsafe {
      sys::napi_call_function(env, undef, factory_fn, 1, &thenable, &mut promise)
    })?;
    let mut is_promise = false;
    status("Validate native completion promise", unsafe {
      sys::napi_is_promise(env, promise, &mut is_promise)
    })?;
    if !is_promise {
      return Err(napi::Error::from_reason(
        "Intrinsic Promise factory did not return a native Promise",
      ));
    }

    Ok((promise, resolver))
  }

  fn settle(&mut self, is_resolve: bool, arg: sys::napi_value) -> napi::Result<()> {
    enum Delivery {
      Done,
      Immediate {
        env: sys::napi_env,
        fn_ref: sys::napi_ref,
        resources: DetachedResolverResources,
      },
      QueuedForMicrotask {
        env: sys::napi_env,
      },
    }

    let delivery = {
      let mut state = self.state.borrow_mut();
      let env = state.env;
      if env.is_null() {
        return Ok(());
      }
      match std::mem::replace(&mut state.phase, ResolverPhase::Done) {
        ResolverPhase::Captured {
          resolve_ref,
          reject_ref,
        } => {
          state.env = ptr::null_mut();
          let resource_ref = std::mem::replace(&mut state.resource_ref, ptr::null_mut());
          let async_context = std::mem::replace(&mut state.async_context, ptr::null_mut());
          let fn_ref = if is_resolve { resolve_ref } else { reject_ref };
          Delivery::Immediate {
            env,
            fn_ref,
            resources: DetachedResolverResources {
              delivery: state.delivery.take(),
              env,
              resource_ref,
              async_context,
              refs: [resolve_ref, reject_ref],
            },
          }
        }
        ResolverPhase::WaitingForCapture { pending: None } => {
          let mut value_ref = ptr::null_mut();
          let ref_status = unsafe { sys::napi_create_reference(env, arg, 1, &mut value_ref) };
          if ref_status != sys::Status::napi_ok {
            state.abandon();
            return Err(napi::Error::from_reason(format!(
              "Retain native completion outcome: {}",
              Status::from(ref_status)
            )));
          }
          state.phase = ResolverPhase::WaitingForCapture {
            pending: Some(PendingOutcome {
              is_resolve,
              value_ref,
            }),
          };
          Delivery::QueuedForMicrotask { env }
        }
        other => {
          state.phase = other;
          Delivery::Done
        }
      }
    };

    match delivery {
      Delivery::Done => Ok(()),
      Delivery::Immediate {
        env,
        fn_ref,
        mut resources,
      } => {
        self.settled = true;
        let mut fn_val = ptr::null_mut();
        status("Read native completion promise callback", unsafe {
          sys::napi_get_reference_value(env, fn_ref, &mut fn_val)
        })?;
        invoke_resolver_fn(env, &mut resources, fn_val, arg)
      }
      Delivery::QueuedForMicrotask { env } => {
        // Keep `ResolverState` alive in `OwnerEnv.delivering_microtasks` until
        // the `then` microtask delivers the outcome or env teardown abandons it.
        let stored = OWNERS.with(|owners| {
          if let Some(owner) = owners.borrow_mut().get_mut(&(env as usize)) {
            owner
              .delivering_microtasks
              .insert(self.token, self.state.clone());
            true
          } else {
            false
          }
        });
        if stored {
          self.settled = true;
          Ok(())
        } else {
          self.state.borrow_mut().abandon();
          Err(napi::Error::from_reason(
            "Native COM completion environment closed during settlement",
          ))
        }
      }
    }
  }

  fn resolve(&mut self, value: sys::napi_value) -> napi::Result<()> {
    self.settle(true, value)
  }

  fn reject_error(&mut self, error: CompletionError) -> napi::Result<()> {
    let env = self.state.borrow().env;
    if env.is_null() {
      return Ok(());
    }
    let value = create_completion_error_value(env, &error)?;
    self.settle(false, value)
  }
}

impl Drop for OwnedPromiseResolver {
  fn drop(&mut self) {
    if !self.settled {
      self.state.borrow_mut().abandon();
    }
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
  resolver: Option<OwnedPromiseResolver>,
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
  if let Some(factory_ref) = OWNERS.with(|owners| {
    owners
      .borrow()
      .get(&key)
      .and_then(|owner| owner.promise_factory_ref)
  }) {
    return Ok(factory_ref);
  }
  // Insert OwnerEnv and register env cleanup BEFORE compiling the script so
  // reentrant callers cannot overwrite an already-inserted OwnerEnv.
  let already_registered = OWNERS.with(|owners| owners.borrow().contains_key(&key));
  if !already_registered {
    env.add_env_cleanup_hook(key, |key| {
      close_owner_environment(key);
    })?;
    OWNERS.with(|owners| {
      owners.borrow_mut().entry(key).or_insert_with(|| OwnerEnv {
        env: env.raw(),
        promise_factory_ref: None,
        records: HashMap::new(),
        delivering_microtasks: HashMap::new(),
      });
    });
  }
  let factory_ref = create_intrinsic_promise_factory_ref(env.raw())?;
  let chosen = OWNERS.with(|owners| {
    let mut owners = owners.borrow_mut();
    let Some(owner) = owners.get_mut(&key) else {
      return None;
    };
    match owner.promise_factory_ref {
      Some(existing) => Some((existing, true)),
      None => {
        owner.promise_factory_ref = Some(factory_ref);
        Some((factory_ref, false))
      }
    }
  });
  match chosen {
    Some((existing, true)) => {
      let _ = unsafe { sys::napi_delete_reference(env.raw(), factory_ref) };
      Ok(existing)
    }
    Some((stored, false)) => Ok(stored),
    None => {
      let _ = unsafe { sys::napi_delete_reference(env.raw(), factory_ref) };
      Err(napi::Error::from_reason(
        "Native COM completion environment closed during initialization",
      ))
    }
  }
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
  let value = winrt_error::create_error_value(env, &payload.com())?;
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
        DynWinRTValue::to_napi_value(
          env,
          DynWinRTValue::tracked_classic(dynwinrt::WinRTValue::Null),
        )
      }
      .map_err(|error| CompletionError::contract("projection", error.to_string()))?;
      unsafe {
        crate::native_class_ref::with_ref::<DynWinRTValue, _>(env, value, |wrapped| {
          let _ = wrapped.replace_winrt(dynwinrt::WinRTValue::object(object))?;
          wrapped.bind_current_com_apartment()
        })
      }
      .map_err(|error| CompletionError::contract("projection", error.to_string()))?;
      Ok(value)
    });
  // Promise continuations may leave the apartment synchronously.
  let mut resolver = pending.resolver.take().expect("pending resolver");
  drop(pending);
  match result {
    Ok(value) => resolver.resolve(value),
    Err(error) => resolver.reject_error(error),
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
    let mut resolver = pending.resolver.take().expect("pending resolver");
    drop(pending);
    if let Err(error) = resolver.reject_error(error) {
      dynwinrt::diagnostics::stderr_ln!(
        "[dynwinrt] native completion finalization failed: {error}"
      );
    }
  }
}

pub(crate) fn start_with_plan<'env>(
  env: Env,
  plan: OneShotPlan,
  path: &str,
  target: GUID,
) -> napi::Result<PromiseRaw<'env, DynWinRTValue>> {
  let delivery = crate::apartment_owners::PendingDelivery::start("Classic COM completion delivery");
  let promise_factory_ref = ensure_owner_environment(env)?;
  let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
  // Reserve before entering COM or creating the Promise (which triggers
  // async_hooks PROMISE/init), since either can reenter start_with_plan.
  let reservation = StartReservation::reserve(env, token)?;
  let tsfn = ManagedTsfn::create_native_dispatch(
    env.raw(),
    dispatch,
    Some(Box::new(move |env| finalized(token, env))),
  )?;
  let (promise, mut resolver) =
    OwnedPromiseResolver::create(env.raw(), token, promise_factory_ref, delivery)?;
  let signal = CompletionSignal::new(move || {
    let result = tsfn.call(token);
    if result != Status::Ok && result != Status::Closing {
      // Releasing this last handle schedules owner-side finalization, which
      // rejects any still-pending promise rather than leaking a live TSFN.
      dynwinrt::diagnostics::stderr_ln!("[dynwinrt] native completion enqueue failed: {result}");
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
        resolver: Some(resolver),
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

pub(crate) fn pending_count(env: Env) -> usize {
  OWNERS.with(|owners| {
    owners
      .borrow()
      .get(&(env.raw() as usize))
      .map_or(0, |owner| {
        owner.records.len() + owner.delivering_microtasks.len()
      })
  })
}

#[cfg(feature = "test-hooks")]
#[napi]
pub fn com_completion_test_close_owner(env: Env) {
  close_owner_environment(env.raw() as usize);
}
