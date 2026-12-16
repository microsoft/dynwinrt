// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{
  cell::{Cell, RefCell},
  collections::HashMap,
  ptr,
  rc::Rc,
  sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
  },
};

use dynwinrt::{ComposedOuterController, ComposedOverrideInterface, ComposedOverridePlan};
use napi::{
  bindgen_prelude::{
    ClassInstance, Either, FromNapiValue, Function, JavaScriptClassExt, Null, ToNapiValue, Unknown,
  },
  sys, Env, JsValue,
};
use napi_derive::napi;
use windows::core::HRESULT;

use crate::{
  managed_tsfn::ManagedTsfn,
  winrt_implementation::{
    parse_outputs, reject_async_function, require_instance, CallbackHandleScope,
    DynWinRtInterfacePlan,
  },
  DynWinRTValue,
};

static NEXT_COMPOSITION_ID: AtomicU64 = AtomicU64::new(1);
#[cfg(feature = "test-hooks")]
pub(crate) static FINALIZED_CALLBACKS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "test-hooks")]
pub(crate) static ENV_DISCONNECTS: AtomicU64 = AtomicU64::new(0);

thread_local! {
  // N-API owns these controllers on the environment thread. Callback closures
  // never capture them: foreign native destruction only releases a cleanup TSFN.
  static ENVIRONMENTS: RefCell<HashMap<usize, Rc<Environment>>> = RefCell::new(HashMap::new());
}

struct Environment {
  closed: Cell<bool>,
  compositions: RefCell<HashMap<u64, Rc<CompositionState>>>,
}

struct CompositionState {
  env_key: usize,
  id: u64,
  controller: ComposedOuterController,
}

impl crate::apartment_owners::ApartmentOwner for CompositionState {
  fn disconnect(&self) -> napi::Result<()> {
    self
      .controller
      .disconnect()
      .map_err(|error| napi::Error::from_reason(error.to_string()))?;
    forget_composition(self.env_key, self.id);
    Ok(())
  }
}

fn env_is_closing(env: Env) -> bool {
  let key = env.raw() as usize;
  ENVIRONMENTS.with(|entries| {
    entries
      .borrow()
      .get(&key)
      .is_some_and(|environment| environment.closed.get())
  })
}

fn environment(env: Env) -> napi::Result<Rc<Environment>> {
  let key = env.raw() as usize;
  if let Some(environment) = ENVIRONMENTS.with(|entries| entries.borrow().get(&key).cloned()) {
    if environment.closed.get() {
      return Err(napi::Error::from_reason(
        "Cannot create a composed WinRT subclass while the Node environment is closing",
      ));
    }
    return Ok(environment);
  }
  let environment = Rc::new(Environment {
    closed: Cell::new(false),
    compositions: RefCell::new(HashMap::new()),
  });
  // Installed after ManagedTsfn's hook. Node runs cleanup hooks in reverse
  // registration order, so native override controls disconnect before TSFN teardown.
  let _hook = env.add_env_cleanup_hook((key, environment.clone()), |(key, environment)| {
    environment.closed.set(true);
    ENVIRONMENTS.with(|entries| entries.borrow_mut().remove(&key));
    let states = environment
      .compositions
      .borrow_mut()
      .drain()
      .map(|(_, state)| state)
      .collect::<Vec<_>>();
    for state in states {
      if let Err(error) = state.controller.disconnect() {
        dynwinrt::diagnostics::stderr_ln!(
          "[dynwinrt] WinRT composition environment cleanup: {error}"
        );
      }
      #[cfg(feature = "test-hooks")]
      ENV_DISCONNECTS.fetch_add(1, Ordering::Relaxed);
    }
  })?;
  ENVIRONMENTS.with(|entries| entries.borrow_mut().insert(key, environment.clone()));
  Ok(environment)
}

fn forget_composition(env_key: usize, id: u64) {
  let environment = ENVIRONMENTS.with(|entries| entries.borrow().get(&env_key).cloned());
  if let Some(environment) = environment {
    let removed = environment.compositions.borrow_mut().remove(&id);
    drop(removed);
  }
}

/// One `[Overridable]` interface plan and the vtable slots overridden by a subclass.
#[napi(object, object_to_js = false)]
pub struct DynWinRtOverrideInterfaceSpec<'env> {
  #[napi(ts_type = "DynWinRtInterfacePlan")]
  pub plan: Unknown<'env>,
  pub overridden_slots: Vec<f64>,
}

native_class! {
  /// Non-owning lifecycle and diagnostics controller for a composed WinRT subclass
  /// with JavaScript native overrides.
  ///
  /// Dropping this handle does NOT disconnect native overrides: active native COM
  /// references keep overrides callable until `dispose()`/`disconnect()` is called,
  /// all native COM references drop, or the Node environment exits.
  ///
  /// Call `dispose()` (or use `using`) explicitly when override closures capture the
  /// subclass wrapper; cross-runtime JS <-> COM cycles are not visible to V8's GC.
  pub struct DynWinRtCompositionOwner {
    state: Rc<CompositionState>,
  }
}

#[napi]
impl DynWinRtCompositionOwner {
  /// Disconnect override callbacks immediately and release JS callback roots.
  /// Subsequent native virtual calls return `RO_E_CLOSED`. Idempotent.
  #[napi]
  pub fn disconnect(&self, env: Env) -> napi::Result<()> {
    forget_composition(self.state.env_key, self.state.id);
    self
      .state
      .controller
      .disconnect()
      .map_err(|error| crate::winrt_error::throw_windows(env, error))
  }

  /// Idempotent alias for `disconnect()`, also wired to `[Symbol.dispose]()`.
  #[napi]
  pub fn dispose(&self, env: Env) -> napi::Result<()> {
    self.disconnect(env)
  }

  /// True once override callbacks have been disconnected.
  #[napi(getter)]
  pub fn is_closed(&self) -> bool {
    self.state.controller.is_closed()
  }

  /// True while the composed native `DynamicOuter` still has at least one strong COM reference.
  #[napi(getter)]
  pub fn is_alive(&self) -> bool {
    self.state.controller.is_alive()
  }

  /// Returns and clears the latest native override dispatch/validation error.
  #[napi]
  pub fn take_error(&self) -> Option<String> {
    self.state.controller.take_error()
  }
}

/// Result returned by `DynWinRtMethodHandle.invokeComposed()`.
#[napi(object)]
pub struct DynWinRtCompositionResult<'env> {
  #[napi(ts_type = "DynWinRtValue")]
  pub value: ClassInstance<'env, DynWinRTValue>,
  #[napi(ts_type = "DynWinRtCompositionOwner | null")]
  pub owner: Either<ClassInstance<'env, DynWinRtCompositionOwner>, Null>,
}

fn clear_secondary_exception(env: sys::napi_env) {
  let mut pending = false;
  if unsafe { sys::napi_is_exception_pending(env, &mut pending) } == sys::Status::napi_ok && pending
  {
    let mut ignored = ptr::null_mut();
    unsafe { sys::napi_get_and_clear_last_exception(env, &mut ignored) };
  }
}

fn extract_override_exception(env: sys::napi_env, fallback: napi::Error) -> windows::core::Error {
  const E_FAIL: HRESULT = HRESULT(0x80004005u32 as i32);

  let mut pending = false;
  if unsafe { sys::napi_is_exception_pending(env, &mut pending) } != sys::Status::napi_ok
    || !pending
  {
    return windows::core::Error::new(
      E_FAIL,
      format!("WinRT override callback failed: {}", fallback.reason),
    );
  }
  let mut exception = ptr::null_mut();
  if unsafe { sys::napi_get_and_clear_last_exception(env, &mut exception) } != sys::Status::napi_ok
  {
    return windows::core::Error::new(
      E_FAIL,
      format!("WinRT override callback failed: {}", fallback.reason),
    );
  }

  let mut hresult = E_FAIL;
  let mut exc_type = sys::ValueType::napi_undefined;
  if unsafe { sys::napi_typeof(env, exception, &mut exc_type) } == sys::Status::napi_ok
    && matches!(
      exc_type,
      sys::ValueType::napi_object | sys::ValueType::napi_function
    )
  {
    let mut hr_val = ptr::null_mut();
    if unsafe { sys::napi_get_named_property(env, exception, c"hresult".as_ptr(), &mut hr_val) }
      == sys::Status::napi_ok
    {
      let mut hr_type = sys::ValueType::napi_undefined;
      if unsafe { sys::napi_typeof(env, hr_val, &mut hr_type) } == sys::Status::napi_ok
        && hr_type == sys::ValueType::napi_number
      {
        let mut num = 0.0f64;
        if unsafe { sys::napi_get_value_double(env, hr_val, &mut num) } == sys::Status::napi_ok
          && num.is_finite()
          && num.fract() == 0.0
          && num >= f64::from(i32::MIN)
          && num < 0.0
        {
          let candidate = HRESULT(num as i32);
          if candidate.is_err() {
            hresult = candidate;
          }
        }
      }
    }
    clear_secondary_exception(env);
  }

  let mut message = ptr::null_mut();
  let reason = if unsafe { sys::napi_coerce_to_string(env, exception, &mut message) }
    == sys::Status::napi_ok
  {
    unsafe { String::from_napi_value(env, message) }.unwrap_or_else(|_| {
      clear_secondary_exception(env);
      format!(
        "JavaScript handler threw an exception (message unavailable): {}",
        fallback.reason
      )
    })
  } else {
    clear_secondary_exception(env);
    format!(
      "JavaScript handler threw an exception (message unavailable): {}",
      fallback.reason
    )
  };
  clear_secondary_exception(env);
  windows::core::Error::new(hresult, format!("WinRT override callback failed: {reason}"))
}

fn invoke_override_callback(
  direct: &crate::DirectJsCallback,
  interface_index: usize,
  vtable_index: usize,
  values: &[dynwinrt::WinRTValue],
) -> windows::core::Result<Vec<dynwinrt::WinRTValue>> {
  const E_FAIL: HRESULT = HRESULT(0x80004005u32 as i32);

  if dynwinrt::com::borrowed::callbacks_suppressed() {
    return Err(windows::core::Error::new(
      E_FAIL,
      "WinRT override callbacks are forbidden during a native borrowed-copy transaction",
    ));
  }
  if direct.lifecycle.is_closing() {
    return Err(windows::core::Error::new(
      HRESULT(0x80000013u32 as i32), // RO_E_CLOSED
      "WinRT override callback's Node environment is closing",
    ));
  }

  let env = direct.env;
  let _callback = crate::initialization::SyncCallbackGuard::enter();
  let mut scope = CallbackHandleScope::open(env).map_err(|error| {
    windows::core::Error::new(
      E_FAIL,
      format!("WinRT override handle scope failed: {}", error.reason),
    )
  })?;
  let result = (|| -> napi::Result<Vec<dynwinrt::WinRTValue>> {
    let mut function = ptr::null_mut();
    crate::napi_status("napi_get_reference_value(WinRT override)", unsafe {
      sys::napi_get_reference_value(env, direct.callback_ref, &mut function)
    })?;
    let js_values = values
      .iter()
      .cloned()
      .map(DynWinRTValue::new)
      .collect::<Vec<_>>();
    let args = unsafe {
      vec![
        u32::to_napi_value(env, interface_index as u32)?,
        u32::to_napi_value(env, vtable_index as u32)?,
        Vec::<DynWinRTValue>::to_napi_value(env, js_values)?,
      ]
    };
    let mut receiver = ptr::null_mut();
    crate::napi_status("napi_get_global(WinRT override)", unsafe {
      sys::napi_get_global(env, &mut receiver)
    })?;
    let mut result = ptr::null_mut();
    crate::napi_status("napi_make_callback(WinRT override)", unsafe {
      sys::napi_make_callback(
        env,
        direct.async_context,
        receiver,
        function,
        args.len(),
        args.as_ptr(),
        &mut result,
      )
    })?;
    parse_outputs(env, result, "WinRT override", &[])
  })()
  .map_err(|error| extract_override_exception(env, error));
  let close = scope.close();
  match result {
    Err(error) => Err(error),
    Ok(outputs) => close.map(|()| outputs).map_err(|error| {
      windows::core::Error::new(
        E_FAIL,
        format!(
          "WinRT override handle scope cleanup failed: {}",
          error.reason
        ),
      )
    }),
  }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn invoke_composed<'env>(
  env: &'env Env,
  method: &dynwinrt::MethodHandle,
  factory: &DynWinRTValue,
  args: Vec<&DynWinRTValue>,
  outer_index: f64,
  inner_output_index: f64,
  instance_output_index: f64,
  agile: Option<bool>,
  overrides: Option<Vec<DynWinRtOverrideInterfaceSpec<'_>>>,
  callback: Option<Function<'_, (), Unknown<'_>>>,
) -> napi::Result<DynWinRtCompositionResult<'env>> {
  let _guard = factory.acquire_borrow_guard()?;
  let factory_obj = factory.checked_as_object()?.ok_or_else(|| {
    napi::Error::from_reason("invokeComposed() requires a non-null Object factory")
  })?;
  let _leases = crate::com_value::collect_invocation_leases(&args)?;
  let wrt_args = args
    .iter()
    .map(|arg| arg.clone_checked_winrt_value())
    .collect::<napi::Result<Vec<_>>>()?;
  let outer_index = crate::js_numbers::js_u32(outer_index, "outerIndex")? as usize;
  let inner_output_index =
    crate::js_numbers::js_u32(inner_output_index, "innerOutputIndex")? as usize;
  let instance_output_index =
    crate::js_numbers::js_u32(instance_output_index, "instanceOutputIndex")? as usize;

  let overrides = overrides.unwrap_or_default();
  if overrides.is_empty() {
    if callback.is_some() {
      return Err(napi::Error::new(
        napi::Status::InvalidArg,
        "invokeComposed() callback cannot be supplied when overrides is empty",
      ));
    }
    let value = dynwinrt::compose_winrt(
      &factory_obj,
      method,
      &wrt_args,
      outer_index,
      inner_output_index,
      instance_output_index,
      agile.unwrap_or(false),
    )
    .map_err(|e| crate::winrt_error::throw_dynwinrt(*env, e))?;
    let value = DynWinRTValue::new(value).into_instance(env)?;
    return Ok(DynWinRtCompositionResult {
      value,
      owner: Either::B(Null),
    });
  }

  if agile == Some(true) {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      "WinRT override callbacks are owner-thread only (WinRtThreadingPolicy::OwnerThread) and cannot be composed as agile",
    ));
  }
  let callback = callback.ok_or_else(|| {
    napi::Error::new(
      napi::Status::InvalidArg,
      "invokeComposed() requires a synchronous override callback when overrides is non-empty",
    )
  })?;
  reject_async_function(env.raw(), callback.raw(), "WinRT override")?;

  if env_is_closing(*env) {
    return Err(napi::Error::from_reason(
      "Cannot create a composed WinRT subclass while the Node environment is closing",
    ));
  }

  let mut specs = Vec::with_capacity(overrides.len());
  for entry in overrides {
    require_instance::<DynWinRtInterfacePlan>(&entry.plan, "DynWinRtInterfacePlan")?;
    let definition = unsafe {
      crate::native_class_ref::with_ref::<DynWinRtInterfacePlan, _>(
        entry.plan.value().env,
        entry.plan.raw(),
        |plan| Ok(plan.0.clone()),
      )
    }?;
    let overridden_slots = entry
      .overridden_slots
      .into_iter()
      .map(|slot| Ok(crate::js_numbers::js_u32(slot, "overriddenSlots")? as usize))
      .collect::<napi::Result<Vec<_>>>()?;
    specs.push(ComposedOverrideInterface {
      definition,
      overridden_slots,
    });
  }
  let plan = ComposedOverridePlan::new(specs)
    .map_err(|error| crate::winrt_error::throw_windows(*env, error))?;

  // Register ManagedTsfn's env cleanup hook BEFORE composition's hook so LIFO
  // teardown disconnects native override controllers before aborting TSFNs, and
  // fail early before allocating callback_ref / async_context resources.
  ManagedTsfn::<()>::ensure_env_lifecycle(*env)?;
  let environment = environment(*env)?;

  let id = NEXT_COMPOSITION_ID.fetch_add(1, Ordering::Relaxed);
  let env_key = env.raw() as usize;
  let (callback_ref, async_context, finalize_resources) = crate::create_direct_callback_resources(
    env.raw(),
    callback.raw(),
    b"dynwinrt.winrtCompositionOverride",
  )?;
  let finalizer = Box::new(move |raw_env| {
    forget_composition(env_key, id);
    finalize_resources(raw_env);
    #[cfg(feature = "test-hooks")]
    FINALIZED_CALLBACKS.fetch_add(1, Ordering::Relaxed);
  });
  // ManagedTsfn::create_cleanup takes ownership of `finalizer` and invokes it
  // on every failure path (or on TSFN drop/teardown once created).
  let tsfn = ManagedTsfn::<()>::create_cleanup(env.raw(), callback.raw(), finalizer)?;
  let direct = crate::DirectJsCallback {
    env: env.raw(),
    callback_ref,
    async_context,
    lifecycle: tsfn.lifecycle(),
  };
  let override_callback: dynwinrt::WinRtOverrideCallback =
    Arc::new(move |interface_index, vtable_index, values| {
      // This TSFN is only a weak lifetime/finalizer bridge. Native DynamicOuter
      // enforces the creating thread before entry; dispatch is never queued.
      let _resources = &tsfn;
      invoke_override_callback(&direct, interface_index, vtable_index, values)
    });

  // Always pass `agile = false` for DynamicOuter so IAgileObject/IMarshal are
  // blocked and IWeakReference stays apartment-bound to the owner thread.
  let (value, controller) = dynwinrt::compose_winrt_with_override_plans_and_controller(
    &factory_obj,
    method,
    &wrt_args,
    outer_index,
    inner_output_index,
    instance_output_index,
    false,
    plan,
    override_callback,
  )
  .map_err(|error| crate::winrt_error::throw_dynwinrt(*env, error))?;

  let state = Rc::new(CompositionState {
    env_key,
    id,
    controller,
  });
  crate::apartment_owners::register(&state);
  let owner = DynWinRtCompositionOwner {
    state: state.clone(),
  };
  let owner_instance = match owner.into_instance(env) {
    Ok(instance) => instance,
    Err(error) => {
      let _ = state.controller.disconnect();
      return Err(error);
    }
  };
  if let Err(error) = crate::attach_symbol_dispose(*env, owner_instance.as_object(env).raw()) {
    let _ = state.controller.disconnect();
    return Err(error);
  }
  let value_instance = match DynWinRTValue::new(value).into_instance(env) {
    Ok(instance) => instance,
    Err(error) => {
      let _ = state.controller.disconnect();
      return Err(error);
    }
  };
  environment.compositions.borrow_mut().insert(id, state);
  Ok(DynWinRtCompositionResult {
    value: value_instance,
    owner: Either::A(owner_instance),
  })
}

#[cfg(feature = "test-hooks")]
pub(crate) fn live_control_count() -> u32 {
  ENVIRONMENTS.with(|entries| {
    entries
      .borrow()
      .values()
      .map(|env| env.compositions.borrow().len() as u32)
      .sum()
  })
}
