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

use dynwinrt::{
  WinRTValue, WinRtImplementation, WinRtImplementationPlan, WinRtInterfaceDefinition,
  WinRtMethodDefinition, WinRtThreadingPolicy,
};
use napi::{
  bindgen_prelude::{
    Array, ClassInstance, FromNapiValue, Function, JavaScriptClassExt, ToNapiValue, TypeTag,
    Unknown,
  },
  sys, Env, JsValue,
};
use napi_derive::napi;
use windows::core::HRESULT;

use crate::{managed_tsfn::ManagedTsfn, DynWinRTMethodSig, DynWinRTType, DynWinRTValue, WinGUID};

static NEXT_IMPLEMENTATION_ID: AtomicU64 = AtomicU64::new(1);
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
  implementations: RefCell<HashMap<u64, Rc<ImplementationState>>>,
}

struct ImplementationState {
  env_key: usize,
  id: u64,
  native: RefCell<WinRtImplementation>,
}

impl crate::apartment_owners::ApartmentOwner for ImplementationState {
  fn check(&self) -> napi::Result<()> {
    self
      .native
      .try_borrow_mut()
      .map(drop)
      .map_err(|_| napi::Error::from_reason("Active WinRT implementation borrow"))
  }

  fn disconnect(&self) -> napi::Result<()> {
    self
      .native
      .borrow_mut()
      .dispose()
      .map_err(|error| napi::Error::from_reason(error.to_string()))?;
    forget_implementation(self.env_key, self.id);
    Ok(())
  }
}

fn environment(env: Env) -> napi::Result<Rc<Environment>> {
  let key = env.raw() as usize;
  if let Some(environment) = ENVIRONMENTS.with(|entries| entries.borrow().get(&key).cloned()) {
    if environment.closed.get() {
      return Err(napi::Error::from_reason(
        "Cannot create a WinRT implementation while the Node environment is closing",
      ));
    }
    return Ok(environment);
  }
  let environment = Rc::new(Environment {
    closed: Cell::new(false),
    implementations: RefCell::new(HashMap::new()),
  });
  // Installed after ManagedTsfn's hook. Node runs cleanup hooks in reverse
  // registration order, so native controls disconnect before TSFN teardown.
  let _hook = env.add_env_cleanup_hook((key, environment.clone()), |(key, environment)| {
    environment.closed.set(true);
    ENVIRONMENTS.with(|entries| entries.borrow_mut().remove(&key));
    let states = environment
      .implementations
      .borrow_mut()
      .drain()
      .map(|(_, state)| state)
      .collect::<Vec<_>>();
    for state in states {
      if let Err(error) = state.native.borrow_mut().dispose() {
        dynwinrt::diagnostics::stderr_ln!(
          "[dynwinrt] WinRT implementation environment cleanup: {error}"
        );
      }
      #[cfg(feature = "test-hooks")]
      ENV_DISCONNECTS.fetch_add(1, Ordering::Relaxed);
    }
  })?;
  ENVIRONMENTS.with(|entries| entries.borrow_mut().insert(key, environment.clone()));
  Ok(environment)
}

fn forget_implementation(env_key: usize, id: u64) {
  let environment = ENVIRONMENTS.with(|entries| entries.borrow().get(&env_key).cloned());
  if let Some(environment) = environment {
    let removed = environment.implementations.borrow_mut().remove(&id);
    drop(removed);
  }
}

fn binding_error(env: Env, error: windows::core::Error) -> napi::Error {
  crate::winrt_error::throw_windows(env, error)
}

pub(crate) fn require_instance<T: TypeTag>(value: &Unknown<'_>, name: &str) -> napi::Result<()> {
  unsafe {
    napi::bindgen_prelude::validate_type_tag(value.value().env, value.raw(), &T::type_tag(), name)
  }
}

/// One complete method contract, including every output in ABI parameter order.
#[napi(object, object_to_js = false)]
pub struct DynWinRtImplementationMethod<'env> {
  pub name: String,
  pub vtable_index: f64,
  #[napi(ts_type = "DynWinRtMethodSig")]
  pub signature: Unknown<'env>,
}

native_class! {
  /// A standalone WinRT interface descriptor. Creation never registers a COM class
  /// or changes the outbound WinRT method registry.
  pub struct DynWinRtInterfacePlan(pub(crate) WinRtInterfaceDefinition);
}

#[napi]
impl DynWinRtInterfacePlan {
  #[napi(factory, strict)]
  pub fn create(
    env: Env,
    name: String,
    #[napi(ts_arg_type = "DynWinRtType")] interface_type: Unknown<'_>,
    #[napi(ts_arg_type = "Array<DynWinRtImplementationMethod>")] methods: Array<'_>,
    #[napi(ts_arg_type = "WinGuid[]")] required_iids: Option<Array<'_>>,
  ) -> napi::Result<Self> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let methods = crate::winrt_array::read_items::<DynWinRtImplementationMethod>(methods)?;
    let required_iids = required_iids
      .map(crate::winrt_array::read_items::<Unknown>)
      .transpose()?;
    require_instance::<DynWinRTType>(&interface_type, "DynWinRtType")?;
    let interface_type = unsafe {
      crate::native_class_ref::with_ref::<DynWinRTType, _>(
        interface_type.value().env,
        interface_type.raw(),
        |typ| Ok(typ.type_handle()),
      )
    }?;
    let methods = methods
      .into_iter()
      .map(|method| {
        let env = method.signature.value().env;
        let raw = method.signature.raw();
        require_instance::<DynWinRTMethodSig>(&method.signature, "DynWinRtMethodSig")?;
        let signature = unsafe {
          crate::native_class_ref::with_ref::<DynWinRTMethodSig, _>(env, raw, |signature| {
            Ok(signature.0.clone())
          })
        }?;
        Ok(WinRtMethodDefinition {
          name: method.name,
          vtable_index: crate::js_numbers::js_u32(method.vtable_index, "vtableIndex")? as usize,
          signature,
        })
      })
      .collect::<napi::Result<Vec<_>>>()?;
    let required_iids = required_iids
      .unwrap_or_default()
      .into_iter()
      .map(|iid| {
        let env = iid.value().env;
        let raw = iid.raw();
        require_instance::<WinGUID>(&iid, "WinGuid")?;
        unsafe { crate::native_class_ref::with_ref::<WinGUID, _>(env, raw, |iid| Ok(iid.0)) }
      })
      .collect::<napi::Result<Vec<_>>>()?;
    let definition = WinRtInterfaceDefinition {
      name,
      interface_type,
      required_iids,
      methods,
    };
    WinRtImplementationPlan::validate_interface(&definition)
      .map_err(|error| binding_error(env, error))?;
    Ok(Self(definition))
  }
}

native_class! {
  /// Owns one reference to a synchronous, non-agile WinRT implementation.
  ///
  /// release()/GC drops this owner's reference only. Native references keep the
  /// callback alive. dispose() disconnects every view and breaks callback cycles.
  /// Call dispose() explicitly when a handler captures its owner or a native view;
  /// those cross-runtime cycles are not visible to JavaScript's garbage collector.
  pub struct DynWinRtImplementation {
    state: Rc<ImplementationState>,
  }
}

impl Drop for DynWinRtImplementation {
  fn drop(&mut self) {
    self.state.native.borrow_mut().release();
  }
}

#[napi]
impl DynWinRtImplementation {
  #[napi(strict)]
  pub fn create<'env>(
    env: &'env Env,
    #[napi(ts_arg_type = "DynWinRtInterfacePlan[]")] interfaces: Array<'_>,
    #[napi(
      ts_arg_type = "(interfaceIndex: number, vtableIndex: number, args: DynWinRtValue[]) => DynWinRtValue[]"
    )]
    callback: Function<'_, (), Unknown<'_>>,
    runtime_class_name: Option<String>,
  ) -> napi::Result<ClassInstance<'env, DynWinRtImplementation>> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let interfaces = crate::winrt_array::read_items::<Unknown>(interfaces)?;
    let definitions = interfaces
      .into_iter()
      .map(|interface| {
        let raw = interface.raw();
        require_instance::<DynWinRtInterfacePlan>(&interface, "DynWinRtInterfacePlan")?;
        unsafe {
          crate::native_class_ref::with_ref::<DynWinRtInterfacePlan, _>(env.raw(), raw, |plan| {
            Ok(plan.0.clone())
          })
        }
      })
      .collect::<napi::Result<Vec<_>>>()?;
    let plan = WinRtImplementationPlan::new(definitions, WinRtThreadingPolicy::OwnerThread)
      .map_err(|error| binding_error(*env, error))?;
    reject_async_function(env.raw(), callback.raw(), "WinRT implementation")?;

    let id = NEXT_IMPLEMENTATION_ID.fetch_add(1, Ordering::Relaxed);
    let env_key = env.raw() as usize;
    let (callback_ref, async_context, finalize_resources) =
      crate::create_direct_callback_resources(
        env.raw(),
        callback.raw(),
        b"dynwinrt.winrtImplementation",
      )?;
    let finalizer = Box::new(move |env| {
      forget_implementation(env_key, id);
      finalize_resources(env);
      #[cfg(feature = "test-hooks")]
      FINALIZED_CALLBACKS.fetch_add(1, Ordering::Relaxed);
    });
    let tsfn = ManagedTsfn::<()>::create_cleanup(env.raw(), callback.raw(), finalizer)?;
    let environment = environment(*env)?;
    let direct = crate::DirectJsCallback {
      env: env.raw(),
      callback_ref,
      async_context,
      lifecycle: tsfn.lifecycle(),
    };
    let callback: dynwinrt::WinRtImplementationCallback =
      Arc::new(move |interface_index, vtable_index, values| {
        // This TSFN is only a lifetime/finalizer bridge. Native enforces the
        // owner thread before entry; method dispatch is never queued.
        let _resources = &tsfn;
        invoke_callback(&direct, interface_index, vtable_index, values).map_err(|error| {
          windows::core::Error::new(
            HRESULT(0x80004005u32 as i32),
            format!("WinRT implementation callback failed: {}", error.reason),
          )
        })
      });
    let native = WinRtImplementation::new(plan, callback, runtime_class_name.as_deref())
      .map_err(|error| binding_error(*env, error))?;
    let state = Rc::new(ImplementationState {
      env_key,
      id,
      native: RefCell::new(native),
    });
    crate::apartment_owners::register(&state);
    environment
      .implementations
      .borrow_mut()
      .insert(id, state.clone());
    let instance = Self { state }.into_instance(env)?;
    if let Err(error) = crate::attach_symbol_dispose(*env, instance.as_object(env).raw()) {
      let _ = instance.dispose(*env);
      return Err(error);
    }
    Ok(instance)
  }

  /// Returns a separately owned canonical IInspectable value.
  #[napi]
  pub fn to_value(&self, env: Env) -> napi::Result<DynWinRTValue> {
    self
      .state
      .native
      .borrow()
      .to_value()
      .map(DynWinRTValue::new)
      .map_err(|error| binding_error(env, error))
  }

  /// Drops only this owner's native reference. Retained views remain callable.
  #[napi]
  pub fn release(&self) {
    self.state.native.borrow_mut().release();
  }

  /// Disconnects callbacks on every view, retaining this owner's reference.
  #[napi]
  pub fn disconnect(&self, env: Env) -> napi::Result<()> {
    self
      .state
      .native
      .borrow()
      .disconnect()
      .map_err(|error| binding_error(env, error))
  }

  /// Disconnects all views, releases the owner, and breaks callback roots.
  /// Repeated calls are harmless; an active callback may finish before cleanup.
  #[napi]
  pub fn dispose(&self, env: Env) -> napi::Result<()> {
    forget_implementation(self.state.env_key, self.state.id);
    self
      .state
      .native
      .borrow_mut()
      .dispose()
      .map_err(|error| binding_error(env, error))
  }

  #[napi(getter)]
  pub fn is_closed(&self) -> bool {
    self.state.native.borrow().is_closed()
  }

  /// Returns and clears the latest native dispatch/validation error.
  #[napi]
  pub fn take_error(&self) -> Option<String> {
    self.state.native.borrow().take_error()
  }
}

pub(crate) fn reject_async_function(
  env: sys::napi_env,
  callback: sys::napi_value,
  label: &str,
) -> napi::Result<()> {
  let mut constructor = ptr::null_mut();
  crate::napi_status("napi_get_named_property(callback constructor)", unsafe {
    sys::napi_get_named_property(env, callback, c"constructor".as_ptr(), &mut constructor)
  })?;
  let mut typ = sys::ValueType::napi_undefined;
  crate::napi_status("napi_typeof(callback constructor)", unsafe {
    sys::napi_typeof(env, constructor, &mut typ)
  })?;
  if typ == sys::ValueType::napi_function {
    let mut name = ptr::null_mut();
    crate::napi_status(
      "napi_get_named_property(callback constructor name)",
      unsafe { sys::napi_get_named_property(env, constructor, c"name".as_ptr(), &mut name) },
    )?;
    let name = unsafe { String::from_napi_value(env, name) }?;
    if name == "AsyncFunction" || name == "AsyncGeneratorFunction" || name == "GeneratorFunction" {
      return Err(napi::Error::from_reason(format!(
        "{label} handlers must be synchronous functions, not async/generator functions",
      )));
    }
  }
  Ok(())
}

pub(crate) fn observe_rejected_promise(
  env: sys::napi_env,
  result: sys::napi_value,
) -> napi::Result<bool> {
  let mut promise = false;
  crate::napi_status("napi_is_promise(WinRT result)", unsafe {
    sys::napi_is_promise(env, result, &mut promise)
  })?;
  if promise {
    // Observe the rejection without awaiting it or calling a user-defined then/catch.
    use napi::bindgen_prelude::{FnArgs, JsObjectValue, Object};
    let promise = unsafe { Unknown::from_napi_value(env, result) }?;
    let env = Env::from_raw(env);
    let constructor: Function = env.get_global()?.get_named_property("Promise")?;
    let prototype: Object = constructor.get_named_property("prototype")?;
    let then: Function<FnArgs<((), Function<(), ()>)>, Unknown> =
      prototype.get_named_property("then")?;
    let ignore = env.create_function_from_closure("ignoreUnsupportedWinRtRejection", |_| Ok(()))?;
    then.apply(promise, ((), ignore).into())?;
  }
  Ok(promise)
}

pub(crate) fn reject_promise_or_thenable(
  env: sys::napi_env,
  result: sys::napi_value,
  label: &str,
  expected: &str,
) -> napi::Result<()> {
  if observe_rejected_promise(env, result)? {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!("{label} must return {expected}, not a Promise/thenable"),
    ));
  }
  let mut typ = sys::ValueType::napi_undefined;
  crate::napi_status("napi_typeof(WinRT result)", unsafe {
    sys::napi_typeof(env, result, &mut typ)
  })?;
  if matches!(
    typ,
    sys::ValueType::napi_object | sys::ValueType::napi_function
  ) {
    let mut then = ptr::null_mut();
    crate::napi_status("napi_get_named_property(WinRT result then)", unsafe {
      sys::napi_get_named_property(env, result, c"then".as_ptr(), &mut then)
    })?;
    let mut then_type = sys::ValueType::napi_undefined;
    crate::napi_status("napi_typeof(WinRT result then)", unsafe {
      sys::napi_typeof(env, then, &mut then_type)
    })?;
    if then_type == sys::ValueType::napi_function {
      return Err(napi::Error::new(
        napi::Status::InvalidArg,
        format!("{label} must return {expected}, not a Promise/thenable"),
      ));
    }
  }
  Ok(())
}

pub(crate) fn parse_outputs(
  env: sys::napi_env,
  result: sys::napi_value,
  label: &str,
  output_types: &[dynwinrt::TypeHandle],
) -> napi::Result<Vec<WinRTValue>> {
  use napi::bindgen_prelude::{JsObjectValue, Object};

  // All three synchronous bridges capture outputs here. Only generated arrays
  // opt in; never infer ownership from the returned slots or their prototypes.
  const CLEANUP: &str = "__dynwinrtReleaseOutputs";
  let array = unsafe { Unknown::from_napi_value(env, result) }?.is_array()?;
  let release = if array {
    let object = unsafe { Object::from_napi_value(env, result) }?;
    object
      .has_own_property(CLEANUP)?
      .then(|| object.get_named_property::<Function<(), ()>>(CLEANUP))
      .transpose()?
  } else {
    None
  };
  let captured = (|| {
    reject_promise_or_thenable(
      env,
      result,
      &format!("{label} handlers"),
      "synchronous DynWinRtValue[] results",
    )?;
    if !array {
      return Err(napi::Error::from_reason(format!(
        "{label} handlers must return a DynWinRtValue[] (use [] for void)",
      )));
    }
    capture_outputs(env, result, output_types)
  })();
  let Some(release) = release else {
    return captured;
  };
  // Clear a throwing slot getter before calling JS again. Preserve the original
  // conversion error even if retiring the temporary values also fails.
  let captured = captured.map_err(|error| callback_error(env, error));
  let cleanup = release.call(()).map_err(|error| callback_error(env, error));
  captured.and_then(|values| cleanup.map(|()| values))
}

fn capture_outputs(
  env: sys::napi_env,
  result: sys::napi_value,
  output_types: &[dynwinrt::TypeHandle],
) -> napi::Result<Vec<WinRTValue>> {
  let mut length = 0;
  crate::napi_status("napi_get_array_length(WinRT outputs)", unsafe {
    sys::napi_get_array_length(env, result, &mut length)
  })?;
  let mut outputs = Vec::with_capacity(length as usize);
  for index in 0..length {
    let mut raw = ptr::null_mut();
    crate::napi_status("napi_get_element(WinRT output)", unsafe {
      sys::napi_get_element(env, result, index, &mut raw)
    })?;
    let value = unsafe { Unknown::from_napi_value(env, raw) }?;
    outputs.push(
      crate::winrt_array::read_delegate_slot(value, output_types.get(index as usize)).map_err(
        |error| napi::Error::from_reason(format!("Invalid WinRT output {index}: {}", error.reason)),
      )?,
    );
  }
  Ok(outputs)
}

fn callback_error(env: sys::napi_env, error: napi::Error) -> napi::Error {
  let mut pending = false;
  if unsafe { sys::napi_is_exception_pending(env, &mut pending) } != sys::Status::napi_ok
    || !pending
  {
    return error;
  }
  let mut exception = ptr::null_mut();
  if unsafe { sys::napi_get_and_clear_last_exception(env, &mut exception) } != sys::Status::napi_ok
  {
    return error;
  }
  let mut message = ptr::null_mut();
  if unsafe { sys::napi_coerce_to_string(env, exception, &mut message) } == sys::Status::napi_ok {
    if let Ok(message) = unsafe { String::from_napi_value(env, message) } {
      return napi::Error::from_reason(message);
    }
  }
  // Even an exception's toString() may throw. Never leak a pending exception
  // through the foreign HRESULT boundary.
  let mut ignored = ptr::null_mut();
  unsafe { sys::napi_get_and_clear_last_exception(env, &mut ignored) };
  napi::Error::from_reason(format!(
    "JavaScript handler threw an exception (message unavailable): {}",
    error.reason
  ))
}

pub(crate) struct CallbackHandleScope {
  env: sys::napi_env,
  scope: Option<sys::napi_handle_scope>,
}

impl CallbackHandleScope {
  pub(crate) fn open(env: sys::napi_env) -> napi::Result<Self> {
    let mut scope = ptr::null_mut();
    crate::napi_status("napi_open_handle_scope(WinRT callback)", unsafe {
      sys::napi_open_handle_scope(env, &mut scope)
    })?;
    Ok(Self {
      env,
      scope: Some(scope),
    })
  }

  pub(crate) fn close(&mut self) -> napi::Result<()> {
    if let Some(scope) = self.scope.take() {
      crate::napi_status("napi_close_handle_scope(WinRT callback)", unsafe {
        sys::napi_close_handle_scope(self.env, scope)
      })?;
    }
    Ok(())
  }
}

impl Drop for CallbackHandleScope {
  fn drop(&mut self) {
    // Native catches Rust panics; close the N-API scope during unwinding too.
    if let Err(error) = self.close() {
      dynwinrt::diagnostics::stderr_ln!("[dynwinrt] WinRT callback handle scope cleanup: {error}");
    }
  }
}

fn invoke_callback(
  direct: &crate::DirectJsCallback,
  interface_index: usize,
  vtable_index: usize,
  values: &[WinRTValue],
) -> napi::Result<Vec<WinRTValue>> {
  invoke_signature_callback(direct, "WinRT implementation", &[], |env| {
    unsafe {
      let js_values = values
        .iter()
        .cloned()
        .map(|value| {
          Unknown::from_napi_value(
            env,
            DynWinRTValue::to_napi_value(env, DynWinRTValue::new(value))?,
          )
        })
        .collect::<napi::Result<Vec<_>>>()?;
      let args = Vec::<Unknown>::to_napi_value(env, js_values.clone())?;
      // Low-level callbacks can replace a slot before forwarding to dispatch.
      // Keep the original identities, not a second set of native references.
      let delivered = Vec::<Unknown>::to_napi_value(env, js_values)?;
      crate::napi_status(
        "napi_object_freeze(WinRT implementation inputs)",
        sys::napi_object_freeze(env, delivered),
      )?;
      let marker = sys::napi_property_descriptor {
        utf8name: c"__dynwinrtOwnedImplementationArgs".as_ptr(),
        name: ptr::null_mut(),
        method: None,
        getter: None,
        setter: None,
        value: delivered,
        attributes: 0,
        data: ptr::null_mut(),
      };
      crate::napi_status(
        "napi_define_properties(WinRT implementation arguments)",
        sys::napi_define_properties(env, args, 1, &marker),
      )?;
      Ok(vec![
        u32::to_napi_value(env, interface_index as u32)?,
        u32::to_napi_value(env, vtable_index as u32)?,
        args,
      ])
    }
  })
}

pub(crate) fn invoke_signature_callback(
  direct: &crate::DirectJsCallback,
  label: &str,
  output_types: &[dynwinrt::TypeHandle],
  build_args: impl FnOnce(sys::napi_env) -> napi::Result<Vec<sys::napi_value>>,
) -> napi::Result<Vec<WinRTValue>> {
  if dynwinrt::com::borrowed::callbacks_suppressed() {
    return Err(napi::Error::from_reason(format!(
      "{label} callbacks are forbidden during a native borrowed-copy transaction",
    )));
  }
  if direct.lifecycle.is_closing() {
    return Err(napi::Error::from_reason(format!(
      "{label}'s Node environment is closing",
    )));
  }
  let env = direct.env;
  let _callback = crate::initialization::SyncCallbackGuard::enter();
  let mut scope = CallbackHandleScope::open(env)?;
  let result = (|| {
    let mut function = ptr::null_mut();
    crate::napi_status("napi_get_reference_value(WinRT callback)", unsafe {
      sys::napi_get_reference_value(env, direct.callback_ref, &mut function)
    })?;
    let args = build_args(env)?;
    let mut receiver = ptr::null_mut();
    crate::napi_status("napi_get_global(WinRT callback)", unsafe {
      sys::napi_get_global(env, &mut receiver)
    })?;
    let mut result = ptr::null_mut();
    crate::napi_status("napi_make_callback(WinRT implementation)", unsafe {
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
    parse_outputs(env, result, label, output_types)
  })()
  .map_err(|error| callback_error(env, error));
  let close = scope.close();
  match result {
    Err(error) => Err(error),
    Ok(outputs) => close.map(|()| outputs),
  }
}

#[cfg(feature = "test-hooks")]
pub(crate) fn live_control_count() -> u32 {
  ENVIRONMENTS.with(|entries| {
    entries
      .borrow()
      .values()
      .map(|env| env.implementations.borrow().len() as u32)
      .sum()
  })
}
