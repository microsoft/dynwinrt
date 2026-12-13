// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::BTreeMap;
use std::rc::Rc;
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::sync::Arc;

use dynwinrt::win32::descriptor::{
  self, AggregateDescriptor, FunctionSpec as CoreFunctionSpec, ParameterSpec as CoreParameterSpec,
};
use napi::bindgen_prelude::{BigInt, Buffer, Either, FromNapiValue, Unknown};
use napi::JsValue;
use napi_derive::napi;
#[cfg(test)]
use windows::Win32::Foundation::HANDLE;

use super::{com, win32_subsystem, DynWin32SubsystemContext, DynWinRTValue, WinGUID};

#[path = "win32_boundary.rs"]
pub(super) mod boundary;
#[path = "win32_call_error.rs"]
mod call_error;
#[path = "win32_io.rs"]
mod io;
pub use io::DynWin32OverlappedOperation;
#[path = "win32_spec.rs"]
mod specification;
#[path = "win32_storage.rs"]
mod storage;

fn map_win32_error(error: dynwinrt::Error) -> napi::Error {
  napi::Error::from_reason(error.message())
}

#[napi(object)]
pub struct DynWin32ParameterSpec {
  #[napi(js_name = "type")]
  pub typ: String,
  pub direction: String,
  pub nullable: Option<bool>,
  pub cleanup: Option<String>,
  pub consumes_resource: Option<bool>,
  pub resource_cleanup: Option<String>,
  pub aggregate_descriptor: Option<String>,
  pub pointee_descriptor: Option<String>,
}

#[napi(object)]
pub struct DynWin32FunctionSpec {
  pub dll: String,
  pub entry_point: String,
  pub parameters: Vec<DynWin32ParameterSpec>,
  pub return_type: Option<String>,
  pub return_cleanup: Option<String>,
  pub success_rule: Option<String>,
  pub capture_last_error: Option<bool>,
  pub calling_convention: Option<String>,
  pub return_aggregate_descriptor: Option<String>,
  pub call_contract_descriptor: Option<String>,
}

impl From<DynWin32ParameterSpec> for CoreParameterSpec {
  fn from(spec: DynWin32ParameterSpec) -> Self {
    Self {
      typ: spec.typ,
      direction: spec.direction,
      nullable: spec.nullable,
      cleanup: spec.cleanup,
      consumes_resource: spec.consumes_resource,
      resource_cleanup: spec.resource_cleanup,
      aggregate_descriptor: spec.aggregate_descriptor,
      pointee_descriptor: spec.pointee_descriptor,
    }
  }
}

impl From<DynWin32FunctionSpec> for CoreFunctionSpec {
  fn from(spec: DynWin32FunctionSpec) -> Self {
    Self {
      dll: spec.dll,
      entry_point: spec.entry_point,
      parameters: spec.parameters.into_iter().map(Into::into).collect(),
      return_type: spec.return_type,
      return_cleanup: spec.return_cleanup,
      success_rule: spec.success_rule,
      capture_last_error: spec.capture_last_error,
      calling_convention: spec.calling_convention,
      return_aggregate_descriptor: spec.return_aggregate_descriptor,
      call_contract_descriptor: spec.call_contract_descriptor,
    }
  }
}

pub struct DynWin32Value {
  value: dynwinrt::win32::Value,
  pointer_owner: Option<Win32PointerOwner>,
}
boundary::carrier!(DynWin32Value, 1, "DynWin32Value");

enum Win32PointerOwner {
  Native(Rc<RetainedNativePointer>),
  Aggregate(Rc<NativeAggregateStorage>),
  PointerSlot {
    inner: Rc<RetainedNativePointer>,
    slot: Box<usize>,
  },
}

enum RetainedNativePointer {
  Storage {
    value: storage::PointerStorage,
    string: Option<(bool, bool)>,
  },
  Com(Box<DynWinRTValue>),
}

impl RetainedNativePointer {
  fn com_value(&self) -> Option<&DynWinRTValue> {
    match self {
      Self::Com(value) => Some(value),
      Self::Storage { .. } => None,
    }
  }

  fn has_storage(&self) -> bool {
    matches!(self, Self::Storage { value, .. } if value.backing.is_some())
  }

  fn validate_storage(&self) -> napi::Result<()> {
    match self {
      Self::Storage { value, .. } => value.validate(),
      Self::Com(value) => value.validate_pointer_owner(),
    }
  }

  fn validate(&self) -> napi::Result<()> {
    if let Self::Com(value) = self {
      value.ensure_existing_com_apartment()?;
      value.check_com_input_state()?;
    }
    self.validate_storage()?;
    if let Self::Storage {
      value,
      string: Some((wide, multi)),
    } = self
    {
      storage::validate_string_owner(value, *wide, *multi)?;
    }
    Ok(())
  }
}

impl DynWin32Value {
  fn new(value: dynwinrt::win32::Value) -> Self {
    Self {
      value,
      pointer_owner: None,
    }
  }

  fn with_pointer_owner(
    value: dynwinrt::win32::Value,
    pointer_owner: RetainedNativePointer,
  ) -> Self {
    Self {
      value,
      pointer_owner: Some(Win32PointerOwner::Native(Rc::new(pointer_owner))),
    }
  }

  fn validate(&self) -> napi::Result<()> {
    if let Some(Win32PointerOwner::Native(owner)) = &self.pointer_owner {
      owner.validate()?;
    }
    if let Some(Win32PointerOwner::Aggregate(owner)) = &self.pointer_owner {
      let _ = owner.byte_length;
    }
    if let Some(Win32PointerOwner::PointerSlot { inner, slot }) = &self.pointer_owner {
      inner.validate()?;
      let _ = **slot;
    }
    Ok(())
  }
}

struct NativeAggregateStorage {
  state: std::sync::Mutex<NativeAggregateState>,
  backing: Arc<dynwinrt::win32::NativeAggregateBuffer>,
  byte_length: usize,
  contains_pointers: bool,
}

struct NativeAggregateState {
  owners: BTreeMap<usize, Rc<RetainedNativePointer>>,
}

impl NativeAggregateStorage {
  fn from_descriptor(descriptor: &AggregateDescriptor, bytes: Option<&[u8]>) -> napi::Result<Self> {
    let backing = descriptor.create_buffer(bytes).map_err(map_win32_error)?;
    Ok(Self {
      state: std::sync::Mutex::new(NativeAggregateState {
        owners: BTreeMap::new(),
      }),
      backing,
      byte_length: descriptor.size(),
      contains_pointers: descriptor.contains_pointers(),
    })
  }

  #[cfg(test)]
  fn new(
    identity: String,
    byte_length: usize,
    alignment: usize,
    bytes: Option<&[u8]>,
    contains_pointers: bool,
    fields: Vec<dynwinrt::win32::AggregateResultField>,
  ) -> napi::Result<Self> {
    if contains_pointers && bytes.is_some() {
      return Err(napi::Error::from_reason(
        "pointer-bearing native aggregates cannot be initialized from raw bytes",
      ));
    }
    if byte_length > dynwinrt::win32::MAX_NATIVE_AGGREGATE_SIZE {
      return Err(napi::Error::from_reason(format!(
        "native aggregate exceeds the {} byte safety limit",
        dynwinrt::win32::MAX_NATIVE_AGGREGATE_SIZE
      )));
    }
    let layout =
      dynwinrt::win32::NativeAggregatePointerLayout::new(identity, byte_length, alignment, fields)
        .map_err(map_win32_error)?;
    let backing =
      dynwinrt::win32::NativeAggregateBuffer::new(layout, bytes).map_err(map_win32_error)?;
    Ok(Self {
      state: std::sync::Mutex::new(NativeAggregateState {
        owners: BTreeMap::new(),
      }),
      backing,
      byte_length,
      contains_pointers,
    })
  }

  fn bytes(&self) -> napi::Result<Vec<u8>> {
    if self.contains_pointers {
      return Err(napi::Error::from_reason(
        "raw bytes are unavailable for pointer-bearing native aggregates",
      ));
    }
    self.backing.bytes().map_err(map_win32_error)
  }

  fn write_u32(
    &self,
    descriptor: &AggregateDescriptor,
    field: &str,
    value: u32,
  ) -> napi::Result<()> {
    let _state = self.state.lock().unwrap_or_else(|error| error.into_inner());
    descriptor
      .write_u32(&self.backing, field, value)
      .map_err(map_win32_error)
  }

  fn write_bool32(
    &self,
    descriptor: &AggregateDescriptor,
    field: &str,
    value: bool,
  ) -> napi::Result<()> {
    let _state = self.state.lock().unwrap_or_else(|error| error.into_inner());
    descriptor
      .write_bool32(&self.backing, field, value)
      .map_err(map_win32_error)
  }

  fn write_pointer_at(
    &self,
    descriptor: &AggregateDescriptor,
    index: usize,
    offset: usize,
    bits: usize,
    owner: Option<Rc<RetainedNativePointer>>,
  ) -> napi::Result<()> {
    let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
    descriptor
      .write_pointer_bits_at(&self.backing, index, bits)
      .map_err(map_win32_error)?;
    state.owners.remove(&offset);
    if let Some(owner) = owner {
      state.owners.insert(offset, owner);
    }
    Ok(())
  }

  #[cfg(test)]
  fn write_field(
    &self,
    offset: usize,
    bytes: &[u8],
    owner: Option<Rc<RetainedNativePointer>>,
  ) -> napi::Result<()> {
    let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
    self.backing.write(offset, bytes).map_err(map_win32_error)?;
    state.owners.remove(&offset);
    if let Some(owner) = owner {
      state.owners.insert(offset, owner);
    }
    Ok(())
  }

  #[cfg(test)]
  fn read_field<const N: usize>(&self, offset: usize) -> napi::Result<[u8; N]> {
    self.backing.read(offset).map_err(map_win32_error)
  }

  unsafe fn mark_call_result(&self, succeeded: bool) -> napi::Result<()> {
    unsafe { self.backing.mark_legacy(succeeded) }.map_err(map_win32_error)
  }

  fn prepare_call(&self) -> napi::Result<()> {
    self.backing.prepare().map_err(map_win32_error)
  }

  #[cfg(test)]
  fn require_success(&self) -> napi::Result<()> {
    self.backing.require_success().map_err(map_win32_error)
  }
}

pub struct DynWin32NativeStruct {
  descriptor: Arc<AggregateDescriptor>,
  storage: Rc<NativeAggregateStorage>,
}
boundary::carrier!(DynWin32NativeStruct, 2, "DynWin32NativeStruct");

impl DynWin32NativeStruct {
  pub fn bytes(&self) -> napi::Result<Buffer> {
    Ok(Buffer::from(self.storage.bytes()?))
  }

  pub fn length(&self) -> u32 {
    self.storage.byte_length as u32
  }
}

pub struct DynWin32Resource(Arc<dynwinrt::win32::OwnedResource>);
boundary::carrier!(DynWin32Resource, 3, "DynWin32Resource");

impl DynWin32Resource {
  pub fn value(&self) -> BigInt {
    BigInt::from(self.0.raw() as u64)
  }

  pub fn closed(&self) -> bool {
    self.0.is_closed()
  }

  pub fn busy(&self) -> bool {
    self.0.has_async_leases()
  }

  pub fn active(&self) -> bool {
    self.0.has_active_async_io()
  }

  pub fn close(&self) -> napi::Result<()> {
    self
      .0
      .close()
      .map_err(|error| napi::Error::from_reason(error.to_string()))
  }
}

pub struct DynWin32Function {
  plan: Arc<dynwinrt::win32::CallPlan>,
  return_type: Option<dynwinrt::win32::Type>,
  has_return_aggregate: bool,
  capture_last_error: bool,
  return_delivery_guaranteed: bool,
}
boundary::carrier!(DynWin32Function, 4, "DynWin32Function");

impl DynWin32Function {
  #[cfg(feature = "test-hooks")]
  pub(super) fn from_test_plan(plan: Arc<dynwinrt::win32::CallPlan>) -> Self {
    Self {
      plan,
      return_type: None,
      has_return_aggregate: false,
      capture_last_error: false,
      return_delivery_guaranteed: false,
    }
  }

  pub fn bind(spec: DynWin32FunctionSpec) -> napi::Result<Self> {
    bind_function(spec)
  }

  pub fn dll(&self) -> String {
    self.plan.dll().to_string()
  }

  pub fn entry_point(&self) -> String {
    self.plan.entry_point().to_string()
  }

  pub fn invoke(
    &self,
    env: napi::Env,
    args: Vec<&DynWin32Value>,
  ) -> napi::Result<DynWin32CallResult> {
    self.invoke_impl(env, args)
  }

  pub fn invoke_u32(&self, env: napi::Env, args: Vec<&DynWin32Value>) -> napi::Result<u32> {
    self.validate_direct_scalar_plan("invokeU32", Some(dynwinrt::win32::Type::U32), "u32")?;
    let result = self.invoke_core(env, args)?;
    match result.return_value {
      Some(dynwinrt::win32::Value::U32(value)) => Ok(value),
      other => Err(napi::Error::from_reason(format!(
        "DynWin32Function {}!{}: invokeU32 expected a u32 return value, got {other:?}",
        self.plan.dll(),
        self.plan.entry_point(),
      ))),
    }
  }

  pub fn invoke_i32(&self, env: napi::Env, args: Vec<&DynWin32Value>) -> napi::Result<i32> {
    self.validate_direct_scalar_plan("invokeI32", Some(dynwinrt::win32::Type::I32), "i32")?;
    let result = self.invoke_core(env, args)?;
    match result.return_value {
      Some(dynwinrt::win32::Value::I32(value)) => Ok(value),
      other => Err(napi::Error::from_reason(format!(
        "DynWin32Function {}!{}: invokeI32 expected an i32 return value, got {other:?}",
        self.plan.dll(),
        self.plan.entry_point(),
      ))),
    }
  }

  pub fn invoke_bool32(&self, env: napi::Env, args: Vec<&DynWin32Value>) -> napi::Result<bool> {
    self.validate_direct_scalar_plan(
      "invokeBool32",
      Some(dynwinrt::win32::Type::Bool32),
      "bool32",
    )?;
    let result = self.invoke_core(env, args)?;
    match result.return_value {
      Some(dynwinrt::win32::Value::Bool(value)) => Ok(value),
      other => Err(napi::Error::from_reason(format!(
        "DynWin32Function {}!{}: invokeBool32 expected a bool32 return value, got {other:?}",
        self.plan.dll(),
        self.plan.entry_point(),
      ))),
    }
  }

  pub fn invoke_void(&self, env: napi::Env, args: Vec<&DynWin32Value>) -> napi::Result<()> {
    self.validate_direct_scalar_plan("invokeVoid", None, "void")?;
    let result = self.invoke_core(env, args)?;
    match result.return_value {
      None => Ok(()),
      Some(other) => Err(napi::Error::from_reason(format!(
        "DynWin32Function {}!{}: invokeVoid expected no return value, got {other:?}",
        self.plan.dll(),
        self.plan.entry_point(),
      ))),
    }
  }

  pub fn invoke_with_subsystem(
    &self,
    env: napi::Env,
    context: &DynWin32SubsystemContext,
    subsystem: String,
    args: Vec<&DynWin32Value>,
  ) -> napi::Result<DynWin32CallResult> {
    let _subsystem_guard = win32_subsystem::call_guard(context, &subsystem)?;
    self.invoke_impl(env, args)
  }
}

impl DynWin32Function {
  fn validate_direct_scalar_plan(
    &self,
    method: &str,
    expected_return: Option<dynwinrt::win32::Type>,
    expected_label: &str,
  ) -> napi::Result<()> {
    if self.plan.output_count() != 0 {
      return Err(napi::Error::from_reason(format!(
        "DynWin32Function {}!{}: {method} requires a zero-output Win32 function plan (found {} outputs)",
        self.plan.dll(),
        self.plan.entry_point(),
        self.plan.output_count(),
      )));
    }
    if self.capture_last_error {
      return Err(napi::Error::from_reason(format!(
        "DynWin32Function {}!{}: {method} cannot be used when captureLastError is enabled; use invoke() to inspect lastError",
        self.plan.dll(),
        self.plan.entry_point(),
      )));
    }
    if self.has_return_aggregate || self.return_type != expected_return {
      return Err(napi::Error::from_reason(format!(
        "DynWin32Function {}!{}: {method} requires a {expected_label} return type",
        self.plan.dll(),
        self.plan.entry_point(),
      )));
    }
    if !self.return_delivery_guaranteed {
      return Err(napi::Error::from_reason(format!(
        "DynWin32Function {}!{}: {method} requires a call contract that guarantees direct scalar return delivery; use invoke() instead",
        self.plan.dll(),
        self.plan.entry_point(),
      )));
    }
    Ok(())
  }

  fn invoke_impl(
    &self,
    env: napi::Env,
    args: Vec<&DynWin32Value>,
  ) -> napi::Result<DynWin32CallResult> {
    let result = self.invoke_core(env, args)?;
    Ok(DynWin32CallResult {
      return_value: result.return_value.map(DynWin32Value::new),
      outputs: Some(result.outputs.into_iter().map(DynWin32Value::new).collect()),
      last_error: result.last_error,
      succeeded: result.succeeded,
    })
  }

  fn invoke_core(
    &self,
    env: napi::Env,
    args: Vec<&DynWin32Value>,
  ) -> napi::Result<dynwinrt::win32::CallResult> {
    if !args.iter().any(|value| value.pointer_owner.is_some()) {
      return match args.as_slice() {
        [] => self.dispatch_plan(env, &[]),
        [a0] => self.dispatch_plan(env, &[a0.value.clone()]),
        [a0, a1] => self.dispatch_plan(env, &[a0.value.clone(), a1.value.clone()]),
        [a0, a1, a2] => {
          self.dispatch_plan(env, &[a0.value.clone(), a1.value.clone(), a2.value.clone()])
        }
        [a0, a1, a2, a3] => self.dispatch_plan(
          env,
          &[
            a0.value.clone(),
            a1.value.clone(),
            a2.value.clone(),
            a3.value.clone(),
          ],
        ),
        many => {
          let values = many
            .iter()
            .map(|value| value.value.clone())
            .collect::<Vec<_>>();
          self.dispatch_plan(env, &values)
        }
      };
    }
    let owners = args
      .iter()
      .filter_map(|value| match &value.pointer_owner {
        Some(Win32PointerOwner::Native(owner)) => Some(owner.as_ref()),
        Some(Win32PointerOwner::PointerSlot { inner, .. }) => Some(inner.as_ref()),
        _ => None,
      })
      .collect::<Vec<_>>();
    let com_inputs = owners
      .iter()
      .filter_map(|owner| owner.com_value())
      .collect::<Vec<_>>();
    com::with_win32_input_leases(&com_inputs, |validate_inputs| {
      for owner in &owners {
        owner.validate_storage()?;
      }
      self.invoke_validated(env, &args, validate_inputs)
    })
  }

  fn invoke_validated(
    &self,
    env: napi::Env,
    args: &[&DynWin32Value],
    validate_inputs: &dyn Fn() -> napi::Result<()>,
  ) -> napi::Result<dynwinrt::win32::CallResult> {
    for value in args {
      value.validate()?;
    }
    let mut aggregates = args
      .iter()
      .filter_map(|value| match &value.pointer_owner {
        Some(Win32PointerOwner::Aggregate(owner)) => Some(owner),
        _ => None,
      })
      .collect::<Vec<_>>();
    aggregates.sort_by_key(|owner| Rc::as_ptr(owner) as usize);
    if aggregates
      .windows(2)
      .any(|pair| Rc::ptr_eq(pair[0], pair[1]))
    {
      return Err(napi::Error::from_reason(
        "the same native aggregate cannot occupy multiple parameters in one call",
      ));
    }
    let _aggregate_guards = aggregates
      .into_iter()
      .map(|owner| {
        owner
          .state
          .lock()
          .unwrap_or_else(|error| error.into_inner())
      })
      .collect::<Vec<_>>();
    for state in &_aggregate_guards {
      for owner in state.owners.values() {
        owner.validate()?;
      }
    }
    let mut by_value_inputs = args
      .iter()
      .enumerate()
      .filter_map(|(index, value)| {
        if matches!(value.value, dynwinrt::win32::Value::Aggregate { .. }) {
          if let Some(Win32PointerOwner::Aggregate(owner)) = &value.pointer_owner {
            return Some((index, owner));
          }
        }
        None
      })
      .collect::<Vec<_>>();
    by_value_inputs.sort_by_key(|(_, owner)| Arc::as_ptr(&owner.backing) as usize);
    let mut by_value_pointers = vec![None; args.len()];
    let mut _by_value_guards = Vec::with_capacity(by_value_inputs.len());
    for (index, owner) in by_value_inputs {
      let lease = owner.backing.lease();
      by_value_pointers[index] = Some(lease.as_ptr().cast_mut());
      _by_value_guards.push(lease);
    }
    let values = args
      .iter()
      .enumerate()
      .map(
        |(index, value)| match (&value.value, by_value_pointers[index]) {
          (dynwinrt::win32::Value::Aggregate { layout, .. }, Some(pointer)) => {
            dynwinrt::win32::Value::Aggregate {
              layout: Arc::clone(layout),
              pointer,
            }
          }
          _ => value.value.clone(),
        },
      )
      .collect::<Vec<_>>();
    validate_inputs()?;
    self.dispatch_plan(env, &values)
  }

  fn dispatch_plan(
    &self,
    env: napi::Env,
    values: &[dynwinrt::win32::Value],
  ) -> napi::Result<dynwinrt::win32::CallResult> {
    let failure = if self.plan.has_owned_result_cleanup() {
      Some(call_error::PreparedCallError::new(
        env,
        format!(
          "DynWin32Function {}!{}: ",
          self.plan.dll(),
          self.plan.entry_point()
        ),
      )?)
    } else {
      None
    };
    match unsafe { self.plan.invoke(values) } {
      Ok(result) => Ok(result),
      Err(error) => Err(match failure {
        Some(failure) => failure.raise(error),
        None => napi::Error::from_reason(format!(
          "DynWin32Function {}!{}: {}",
          self.plan.dll(),
          self.plan.entry_point(),
          error.message()
        )),
      }),
    }
  }
}

pub struct DynWin32CallResult {
  return_value: Option<DynWin32Value>,
  outputs: Option<Vec<DynWin32Value>>,
  last_error: Option<u32>,
  succeeded: bool,
}
boundary::carrier!(DynWin32CallResult, 5, "DynWin32CallResult");

impl DynWin32CallResult {
  pub fn return_value(&mut self) -> napi::Result<Option<DynWin32Value>> {
    Ok(self.return_value.take())
  }

  pub fn outputs(&mut self) -> napi::Result<Vec<DynWin32Value>> {
    self
      .outputs
      .take()
      .ok_or_else(|| napi::Error::from_reason("Win32 outputs were already consumed"))
  }

  pub fn last_error(&self) -> Option<u32> {
    self.last_error
  }

  pub fn succeeded(&self) -> bool {
    self.succeeded
  }
}

native_class! {
  pub struct DynWin32;
}

#[napi]
impl DynWin32 {
  #[napi]
  pub fn initialize_winsock() -> napi::Result<DynWin32SubsystemContext> {
    win32_subsystem::initialize("winsock")
  }

  #[napi]
  pub fn initialize_gdi_plus() -> napi::Result<DynWin32SubsystemContext> {
    win32_subsystem::initialize("gdiplus")
  }

  #[napi]
  pub fn initialize_media_foundation() -> napi::Result<DynWin32SubsystemContext> {
    win32_subsystem::initialize("mediaFoundation")
  }

  /// Requires an installed, configured MAPI provider of the process architecture.
  /// The Windows system stub alone is insufficient and may display native UI.
  #[napi]
  pub fn initialize_mapi_utilities() -> napi::Result<DynWin32SubsystemContext> {
    win32_subsystem::initialize("mapiUtilities")
  }

  #[napi]
  pub fn require_subsystem(
    context: &DynWin32SubsystemContext,
    #[napi(ts_arg_type = "string")] subsystem: specification::Name,
  ) -> napi::Result<()> {
    win32_subsystem::require(context, &subsystem)
  }

  #[napi]
  pub fn bool8(value: bool) -> DynWin32Value {
    DynWin32Value::new(dynwinrt::win32::Value::U8(u8::from(value)))
  }

  #[napi]
  pub fn bool32(value: bool) -> DynWin32Value {
    DynWin32Value::new(dynwinrt::win32::Value::Bool(value))
  }

  #[napi]
  pub fn i8(value: f64) -> napi::Result<DynWin32Value> {
    check_integer(value, i8::MIN as f64, i8::MAX as f64, "i8")?;
    Ok(DynWin32Value::new(dynwinrt::win32::Value::I8(value as i8)))
  }

  #[napi]
  pub fn u8(value: f64) -> napi::Result<DynWin32Value> {
    check_integer(value, 0.0, u8::MAX as f64, "u8")?;
    Ok(DynWin32Value::new(dynwinrt::win32::Value::U8(value as u8)))
  }

  #[napi]
  pub fn i16(value: f64) -> napi::Result<DynWin32Value> {
    check_integer(value, i16::MIN as f64, i16::MAX as f64, "i16")?;
    Ok(DynWin32Value::new(dynwinrt::win32::Value::I16(
      value as i16,
    )))
  }

  #[napi]
  pub fn u16(value: f64) -> napi::Result<DynWin32Value> {
    check_integer(value, 0.0, u16::MAX as f64, "u16")?;
    Ok(DynWin32Value::new(dynwinrt::win32::Value::U16(
      value as u16,
    )))
  }

  #[napi]
  pub fn i32(value: f64) -> napi::Result<DynWin32Value> {
    check_integer(value, i32::MIN as f64, i32::MAX as f64, "i32")?;
    Ok(DynWin32Value::new(dynwinrt::win32::Value::I32(
      value as i32,
    )))
  }

  #[napi]
  pub fn u32(value: f64) -> napi::Result<DynWin32Value> {
    check_integer(value, 0.0, u32::MAX as f64, "u32")?;
    Ok(DynWin32Value::new(dynwinrt::win32::Value::U32(
      value as u32,
    )))
  }

  #[napi]
  pub fn i64(#[napi(ts_arg_type = "bigint")] value: Unknown) -> napi::Result<DynWin32Value> {
    Ok(DynWin32Value::new(dynwinrt::win32::Value::I64(
      storage::signed64(&value)?,
    )))
  }

  #[napi]
  pub fn u64(#[napi(ts_arg_type = "bigint")] value: Unknown) -> napi::Result<DynWin32Value> {
    Ok(DynWin32Value::new(dynwinrt::win32::Value::U64(
      storage::unsigned64(&value)?,
    )))
  }

  #[napi]
  pub fn f32(value: f64) -> DynWin32Value {
    DynWin32Value::new(dynwinrt::win32::Value::F32(value as f32))
  }

  #[napi]
  pub fn f64(value: f64) -> DynWin32Value {
    DynWin32Value::new(dynwinrt::win32::Value::F64(value))
  }

  #[napi]
  pub fn handle(
    #[napi(ts_arg_type = "bigint | number | DynWin32Resource | null | undefined")] value: Unknown,
    nullable: Option<bool>,
  ) -> napi::Result<DynWin32Value> {
    handle_value(value, nullable.unwrap_or(false))
  }

  #[napi]
  pub fn resource(
    value: &DynWin32Resource,
    #[napi(ts_arg_type = "string")] cleanup: specification::Name,
  ) -> napi::Result<DynWin32Value> {
    let cleanup = descriptor::parse_cleanup(&cleanup).map_err(map_win32_error)?;
    if cleanup == dynwinrt::win32::Cleanup::None || value.0.cleanup() != cleanup {
      return Err(napi::Error::from_reason(
        "Managed Win32 resource cleanup does not match the consuming API",
      ));
    }
    if value.0.is_closed() {
      return Err(napi::Error::from_reason(
        "Cannot consume a closed flat Win32 resource",
      ));
    }
    Ok(DynWin32Value::new(dynwinrt::win32::Value::Resource(
      Arc::clone(&value.0),
    )))
  }

  #[napi]
  pub fn com_object(
    #[napi(ts_arg_type = "DynWinRtValue | null | undefined")] value: Unknown,
    #[napi(ts_arg_type = "string")] iid: specification::Name,
    nullable: Option<bool>,
  ) -> napi::Result<DynWin32Value> {
    use windows::core::Interface;

    let env = value.value().env;
    let raw = value.value().value;
    let mut value_type = napi::sys::ValueType::napi_undefined;
    unsafe { napi::sys::napi_typeof(env, raw, &mut value_type) };
    if matches!(
      value_type,
      napi::sys::ValueType::napi_null | napi::sys::ValueType::napi_undefined
    ) {
      return if nullable.unwrap_or(false) {
        Ok(DynWin32Value::new(dynwinrt::win32::Value::Null))
      } else {
        Err(napi::Error::from_reason(
          "DynWin32.comObject(): null requires an explicitly nullable interface",
        ))
      };
    }
    if boundary::has_carrier(env, raw)? {
      return Err(napi::Error::from_reason(
        "Win32 handles and structs are not managed COM references",
      ));
    }
    let owner = boundary::with_managed_com_value(&value, |value| {
      let iid = WinGUID(
        windows::core::GUID::try_from(iid.as_str())
          .map_err(|_| napi::Error::from_reason("Invalid COM interface IID"))?,
      );
      com::with_win32_input_leases(&[value], |validate_inputs| {
        let owner = com::try_cast(value, &iid)?.ok_or_else(|| {
          napi::Error::from_reason("Managed object does not implement the required Win32 interface")
        })?;
        validate_inputs()?;
        Ok(owner)
      })
    })?;
    let pointer = owner
      .winrt_as_object()
      .ok_or_else(|| napi::Error::from_reason("Managed value is not a COM object"))?
      .as_raw();
    Ok(DynWin32Value {
      value: dynwinrt::win32::Value::Pointer(pointer),
      pointer_owner: Some(Win32PointerOwner::Native(Rc::new(
        RetainedNativePointer::Com(Box::new(owner)),
      ))),
    })
  }

  #[napi]
  pub fn data_pointer(
    #[napi(ts_arg_type = "Buffer | Uint8Array | null | undefined")] value: Unknown,
    nullable: Option<bool>,
  ) -> napi::Result<DynWin32Value> {
    let nullable = nullable.unwrap_or(false);
    let value = pointer_value(storage::data_pointer(value, nullable)?)?;
    reject_required_null_pointer(&value, nullable)?;
    Ok(value)
  }

  #[napi]
  pub fn buffer_length(
    #[napi(ts_arg_type = "Buffer | Uint8Array")] value: Unknown,
  ) -> napi::Result<u32> {
    Ok(storage::length(&value)? as u32)
  }

  #[napi]
  pub fn byte_length(
    #[napi(ts_arg_type = "Buffer | Uint8Array")] value: Unknown,
  ) -> napi::Result<u32> {
    Self::buffer_length(value)
  }

  #[napi]
  pub fn buffer_byte_length(
    #[napi(ts_arg_type = "Buffer | Uint8Array")] value: Unknown,
  ) -> napi::Result<u32> {
    Self::buffer_length(value)
  }

  #[napi]
  pub fn allocate_buffer(length: f64) -> napi::Result<Buffer> {
    Ok(Buffer::from(storage::zeroed(storage::checked_length(
      length,
    )?)?))
  }

  #[napi]
  pub fn copy_buffer(
    #[napi(ts_arg_type = "Buffer | Uint8Array")] value: Unknown,
    actual_length: Option<f64>,
  ) -> napi::Result<Buffer> {
    storage::copy(&value, actual_length)
  }

  #[napi]
  pub fn aligned_data_pointer(
    #[napi(ts_arg_type = "Buffer | Uint8Array | null | undefined")] value: Unknown,
    alignment: f64,
    nullable: Option<bool>,
  ) -> napi::Result<DynWin32Value> {
    check_integer(alignment, 1.0, 8.0, "alignedDataPointer alignment")?;
    let alignment = alignment as u32;
    if !alignment.is_power_of_two() {
      return Err(napi::Error::from_reason(
        "DynWin32.alignedDataPointer(): alignment must be 1, 2, 4, or 8",
      ));
    }
    let nullable = nullable.unwrap_or(false);
    let value = pointer_value(storage::data_pointer(value, nullable)?)?;
    reject_required_null_pointer(&value, nullable)?;
    if let dynwinrt::win32::Value::Pointer(pointer) = &value.value {
      if !pointer.is_null()
        && !crate::js_storage::address_is_aligned(*pointer as usize, alignment as usize)
      {
        return Err(napi::Error::from_reason(format!(
          "native buffer address is not aligned to {alignment} bytes"
        )));
      }
    }
    Ok(value)
  }

  #[napi]
  pub fn wide_string(
    #[napi(ts_arg_type = "string | Buffer | Uint8Array | null | undefined")] value: Unknown,
    nullable: Option<bool>,
  ) -> napi::Result<DynWin32Value> {
    string_value(
      storage::string_pointer(value, nullable.unwrap_or(false), true, false)?,
      true,
      false,
    )
  }

  #[napi]
  pub fn ansi_string(
    #[napi(ts_arg_type = "string | Buffer | Uint8Array | null | undefined")] value: Unknown,
    nullable: Option<bool>,
  ) -> napi::Result<DynWin32Value> {
    string_value(
      storage::string_pointer(value, nullable.unwrap_or(false), false, false)?,
      false,
      false,
    )
  }

  #[napi]
  pub fn wide_multi_string(
    #[napi(ts_arg_type = "string | readonly string[] | Buffer | Uint8Array | null | undefined")]
    value: Unknown,
    nullable: Option<bool>,
  ) -> napi::Result<DynWin32Value> {
    string_value(
      storage::string_pointer(value, nullable.unwrap_or(false), true, true)?,
      true,
      true,
    )
  }

  #[napi]
  pub fn ansi_multi_string(
    #[napi(ts_arg_type = "string | readonly string[] | Buffer | Uint8Array | null | undefined")]
    value: Unknown,
    nullable: Option<bool>,
  ) -> napi::Result<DynWin32Value> {
    string_value(
      storage::string_pointer(value, nullable.unwrap_or(false), false, true)?,
      false,
      true,
    )
  }

  #[napi]
  pub fn wide_string_pointer_pointer(
    #[napi(ts_arg_type = "string | Buffer | Uint8Array | null | undefined")] value: Unknown,
    nullable: Option<bool>,
  ) -> napi::Result<DynWin32Value> {
    string_pointer_pointer(value, nullable.unwrap_or(false), true)
  }

  #[napi]
  pub fn ansi_string_pointer_pointer(
    #[napi(ts_arg_type = "string | Buffer | Uint8Array | null | undefined")] value: Unknown,
    nullable: Option<bool>,
  ) -> napi::Result<DynWin32Value> {
    string_pointer_pointer(value, nullable.unwrap_or(false), false)
  }

  #[napi]
  pub fn null_pointer() -> DynWin32Value {
    DynWin32Value::new(dynwinrt::win32::Value::Null)
  }

  #[napi]
  pub fn begin_read_file(
    file: &DynWin32Resource,
    #[napi(ts_arg_type = "Buffer")] buffer: Unknown,
    #[napi(ts_arg_type = "bigint | null")] offset: Option<Unknown>,
  ) -> napi::Result<DynWin32OverlappedOperation> {
    io::prepare(dynwinrt::win32::io::IoKind::Read, file, buffer, offset)
  }

  #[napi]
  pub fn begin_write_file(
    file: &DynWin32Resource,
    #[napi(ts_arg_type = "Buffer")] buffer: Unknown,
    #[napi(ts_arg_type = "bigint | null")] offset: Option<Unknown>,
  ) -> napi::Result<DynWin32OverlappedOperation> {
    io::prepare(dynwinrt::win32::io::IoKind::Write, file, buffer, offset)
  }

  #[napi]
  pub fn create_native_struct(
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "Buffer | Uint8Array | null")] bytes: Option<Unknown>,
  ) -> napi::Result<DynWin32NativeStruct> {
    let parsed = AggregateDescriptor::cached(&descriptor).map_err(map_win32_error)?;
    let storage = NativeAggregateStorage::from_descriptor(
      &parsed,
      bytes
        .as_ref()
        .map(|bytes| storage::buffer_info(bytes.value().env, bytes.raw()))
        .transpose()?
        .as_ref()
        .map(|info| unsafe { info.bytes() }),
    )?;
    Ok(DynWin32NativeStruct {
      descriptor: parsed,
      storage: Rc::new(storage),
    })
  }

  #[napi]
  pub fn set_native_struct_u32(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "string")] field: specification::Name,
    input: f64,
  ) -> napi::Result<()> {
    check_integer(input, 0.0, u32::MAX as f64, "native u32 field")?;
    validate_native_struct(value, &descriptor)?;
    value
      .storage
      .write_u32(&value.descriptor, &field, input as u32)
  }

  #[napi]
  pub fn set_native_struct_bool32(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "string")] field: specification::Name,
    input: bool,
  ) -> napi::Result<()> {
    validate_native_struct(value, &descriptor)?;
    value.storage.write_bool32(&value.descriptor, &field, input)
  }

  #[napi]
  pub fn set_native_struct_pointer(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "string")] field: specification::Name,
    pointer: &DynWin32Value,
  ) -> napi::Result<()> {
    validate_native_struct(value, &descriptor)?;
    pointer.validate()?;
    let (index, meta) = value
      .descriptor
      .pointer_field(&field)
      .map_err(map_win32_error)?;
    let offset = meta.offset;
    let (bits, owner) = match (&pointer.value, &pointer.pointer_owner) {
      (dynwinrt::win32::Value::Null, _) => (0usize, None),
      (dynwinrt::win32::Value::Pointer(pointer), _) if pointer.is_null() => (0usize, None),
      (dynwinrt::win32::Value::Pointer(pointer), Some(Win32PointerOwner::Native(owner)))
        if owner.has_storage() =>
      {
        (*pointer as usize, Some(Rc::clone(owner)))
      }
      (dynwinrt::win32::Value::Pointer(_), _) => {
        return Err(napi::Error::from_reason(
          "native struct pointer fields require retained Buffer or string storage",
        ));
      }
      _ => {
        return Err(napi::Error::from_reason(
          "native struct pointer field value is not a data pointer",
        ));
      }
    };
    value
      .storage
      .write_pointer_at(&value.descriptor, index, offset, bits, owner)
  }

  #[napi]
  pub fn get_native_struct_u32(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "string")] field: specification::Name,
  ) -> napi::Result<u32> {
    validate_native_struct(value, &descriptor)?;
    value
      .descriptor
      .read_result_u32(&value.storage.backing, &field)
      .map_err(map_win32_error)
  }

  #[napi]
  pub fn take_native_struct_resource(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "string")] field: specification::Name,
    #[napi(ts_arg_type = "string")] cleanup: specification::Name,
  ) -> napi::Result<Option<DynWin32Resource>> {
    validate_native_struct(value, &descriptor)?;
    value
      .descriptor
      .take_result_resource(&value.storage.backing, &field, &cleanup)
      .map(|resource| resource.map(DynWin32Resource))
      .map_err(map_win32_error)
  }

  /// # Safety
  ///
  /// Successful legacy fields must be defined native results transferring
  /// exclusive ownership with their declared cleanup; borrowed handles or
  /// caller-written pointer bytes alone do not satisfy this contract. The caller
  /// must uphold `dynwinrt::win32::NativeAggregateBuffer::mark_legacy`'s safety
  /// requirements, including completed native writes and no other owners.
  #[napi]
  pub unsafe fn mark_native_struct_call_result(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    succeeded: bool,
  ) -> napi::Result<()> {
    validate_native_struct(value, &descriptor)?;
    unsafe { value.storage.mark_call_result(succeeded) }
  }

  #[napi]
  pub fn prepare_native_struct_call(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
  ) -> napi::Result<()> {
    validate_native_struct(value, &descriptor)?;
    value.storage.prepare_call()
  }

  #[napi]
  pub fn native_struct(
    #[napi(ts_arg_type = "DynWin32NativeStruct | null | undefined")] value: Unknown,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    nullable: Option<bool>,
  ) -> napi::Result<DynWin32Value> {
    let env = value.value().env;
    let raw = value.value().value;
    let mut value_type = napi::sys::ValueType::napi_undefined;
    unsafe { napi::sys::napi_typeof(env, raw, &mut value_type) };
    if matches!(
      value_type,
      napi::sys::ValueType::napi_null | napi::sys::ValueType::napi_undefined
    ) {
      return if nullable.unwrap_or(false) {
        Ok(DynWin32Value::new(dynwinrt::win32::Value::Null))
      } else {
        Err(napi::Error::from_reason(
          "DynWin32.nativeStruct(): null requires an explicitly nullable aggregate pointer",
        ))
      };
    }
    let value = unsafe { <&DynWin32NativeStruct>::from_napi_value(env, raw) }?;
    if value.descriptor.raw_descriptor() != descriptor.as_str() {
      return Err(napi::Error::from_reason(
        "DynWin32.nativeStruct(): native aggregate type mismatch",
      ));
    }
    Ok(DynWin32Value {
      value: dynwinrt::win32::Value::AggregatePointer(Arc::clone(&value.storage.backing)),
      pointer_owner: Some(Win32PointerOwner::Aggregate(Rc::clone(&value.storage))),
    })
  }

  #[napi]
  pub fn native_struct_value(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
  ) -> napi::Result<DynWin32Value> {
    if value.descriptor.raw_descriptor() != descriptor.as_str() {
      return Err(napi::Error::from_reason(
        "DynWin32.nativeStructValue(): native aggregate type mismatch",
      ));
    }
    let layout = value
      .descriptor
      .by_value_layout()
      .map_err(map_win32_error)?;
    Ok(DynWin32Value {
      value: dynwinrt::win32::Value::Aggregate {
        layout,
        // Resolved from an active `NativeAggregateLease` inside `invoke_validated`.
        pointer: std::ptr::null_mut(),
      },
      pointer_owner: Some(Win32PointerOwner::Aggregate(Rc::clone(&value.storage))),
    })
  }

  #[napi]
  pub fn to_native_struct(
    value: &DynWin32Value,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
  ) -> napi::Result<DynWin32NativeStruct> {
    let dynwinrt::win32::Value::OwnedAggregate { layout, bytes } = &value.value else {
      return Err(napi::Error::from_reason(
        "Win32 value is not an owned native aggregate",
      ));
    };
    if layout.identity() != descriptor.as_str() {
      return Err(napi::Error::from_reason(
        "native aggregate return identity mismatch",
      ));
    }
    let parsed = AggregateDescriptor::cached(&descriptor).map_err(map_win32_error)?;
    let storage = NativeAggregateStorage::from_descriptor(&parsed, Some(bytes))?;
    Ok(DynWin32NativeStruct {
      descriptor: parsed,
      storage: Rc::new(storage),
    })
  }

  #[napi]
  pub fn to_number(value: &DynWin32Value) -> napi::Result<f64> {
    Ok(match &value.value {
      dynwinrt::win32::Value::Bool(value) => u8::from(*value) as f64,
      dynwinrt::win32::Value::I8(value) => *value as f64,
      dynwinrt::win32::Value::U8(value) => *value as f64,
      dynwinrt::win32::Value::I16(value) => *value as f64,
      dynwinrt::win32::Value::U16(value) => *value as f64,
      dynwinrt::win32::Value::I32(value) => *value as f64,
      dynwinrt::win32::Value::U32(value) => *value as f64,
      dynwinrt::win32::Value::F32(value) => *value as f64,
      dynwinrt::win32::Value::F64(value) => *value,
      _ => {
        return Err(napi::Error::from_reason(
          "Win32 value is not a JavaScript number",
        ));
      }
    })
  }

  #[napi]
  pub fn to_bigint(value: &DynWin32Value) -> napi::Result<BigInt> {
    match &value.value {
      dynwinrt::win32::Value::I64(value) => Ok(BigInt::from(*value)),
      dynwinrt::win32::Value::U64(value) => Ok(BigInt::from(*value)),
      dynwinrt::win32::Value::FunctionPointer(value) => Ok(BigInt::from(*value as u64)),
      dynwinrt::win32::Value::Handle(value) => Ok(BigInt::from(*value as u64)),
      dynwinrt::win32::Value::Resource(value) => Ok(BigInt::from(value.raw() as u64)),
      dynwinrt::win32::Value::Null => Ok(BigInt::from(0u64)),
      _ => Err(napi::Error::from_reason(
        "Win32 value is not a 64-bit integer, pointer, or handle",
      )),
    }
  }

  #[napi]
  pub fn to_boolean(value: &DynWin32Value) -> napi::Result<bool> {
    match value.value {
      dynwinrt::win32::Value::Bool(value) => Ok(value),
      dynwinrt::win32::Value::U8(value) => Ok(value != 0),
      _ => Err(napi::Error::from_reason("Win32 value is not BOOL")),
    }
  }

  #[napi]
  pub fn to_resource(value: &DynWin32Value) -> napi::Result<Option<DynWin32Resource>> {
    if matches!(
      &value.value,
      dynwinrt::win32::Value::Handle(0)
        | dynwinrt::win32::Value::Null
        | dynwinrt::win32::Value::Discarded
    ) {
      return Ok(None);
    }
    value
      .value
      .resource()
      .cloned()
      .map(DynWin32Resource)
      .map(Some)
      .ok_or_else(|| napi::Error::from_reason("Win32 value is not an owned resource"))
  }

  #[napi]
  pub fn is_unavailable(value: &DynWin32Value) -> bool {
    matches!(
      value.value,
      dynwinrt::win32::Value::Unavailable | dynwinrt::win32::Value::Discarded
    )
  }

  #[napi]
  pub fn to_resource_or_handle(
    value: &DynWin32Value,
  ) -> napi::Result<Option<Either<DynWin32Resource, BigInt>>> {
    match &value.value {
      dynwinrt::win32::Value::Resource(resource) => {
        Ok(Some(Either::A(DynWin32Resource(Arc::clone(resource)))))
      }
      dynwinrt::win32::Value::Handle(0)
      | dynwinrt::win32::Value::Null
      | dynwinrt::win32::Value::Discarded => Ok(None),
      dynwinrt::win32::Value::Handle(bits) => Ok(Some(Either::B(BigInt::from(*bits as u64)))),
      _ => Err(napi::Error::from_reason(
        "Win32 value is not a resource or borrowed handle",
      )),
    }
  }
}

fn reject_required_null_pointer(value: &DynWin32Value, nullable: bool) -> napi::Result<()> {
  if !nullable
    && matches!(
      &value.value,
      dynwinrt::win32::Value::Pointer(pointer) if pointer.is_null()
    )
  {
    return Err(napi::Error::from_reason(
      "non-nullable native pointer requires non-empty backing storage",
    ));
  }
  Ok(())
}

fn validate_native_struct(value: &DynWin32NativeStruct, descriptor: &str) -> napi::Result<()> {
  if value.descriptor.raw_descriptor() != descriptor {
    return Err(napi::Error::from_reason("native aggregate type mismatch"));
  }
  Ok(())
}

native_class! {
  pub struct DynWin32Unsafe;
}

#[napi]
impl DynWin32Unsafe {
  #[napi]
  pub fn bind(
    #[napi(ts_arg_type = "DynWin32FunctionSpec")] spec: Unknown,
  ) -> napi::Result<DynWin32Function> {
    bind_function(specification::function_spec(spec)?)
  }

  #[napi]
  pub fn pointer(
    #[napi(ts_arg_type = "bigint | number | Buffer | Uint8Array | null | undefined")]
    value: Unknown,
  ) -> napi::Result<DynWin32Value> {
    pointer_value(storage::unsafe_pointer(value)?)
  }

  #[napi]
  pub fn pointer_address(value: &DynWin32Value) -> napi::Result<BigInt> {
    value.validate()?;
    match &value.value {
      dynwinrt::win32::Value::Pointer(pointer) => Ok(BigInt::from(*pointer as usize as u64)),
      dynwinrt::win32::Value::AggregatePointer(buffer) => {
        Ok(BigInt::from(buffer.lease().as_ptr() as usize as u64))
      }
      dynwinrt::win32::Value::Null => Ok(BigInt::from(0u64)),
      _ => Err(napi::Error::from_reason(
        "DynWin32Unsafe.pointerAddress(): value is not a data pointer",
      )),
    }
  }
}

fn bind_function(spec: DynWin32FunctionSpec) -> napi::Result<DynWin32Function> {
  let parsed = descriptor::parse_function_spec(spec.into()).map_err(map_win32_error)?;
  let return_type = parsed.plan_spec.return_type;
  let has_return_aggregate = parsed.plan_spec.return_aggregate.is_some();
  let capture_last_error = parsed.plan_spec.capture_last_error;
  let return_delivery_guaranteed = parsed.return_delivery_guaranteed;
  let plan = unsafe { parsed.bind() }.map_err(map_win32_error)?;
  Ok(DynWin32Function {
    plan,
    return_type,
    has_return_aggregate,
    capture_last_error,
    return_delivery_guaranteed,
  })
}

fn pointer_value(owner: storage::PointerStorage) -> napi::Result<DynWin32Value> {
  Ok(DynWin32Value::with_pointer_owner(
    dynwinrt::win32::Value::Pointer(owner.pointer),
    RetainedNativePointer::Storage {
      value: owner,
      string: None,
    },
  ))
}

fn string_value(
  owner: storage::PointerStorage,
  wide: bool,
  multi: bool,
) -> napi::Result<DynWin32Value> {
  Ok(DynWin32Value::with_pointer_owner(
    dynwinrt::win32::Value::Pointer(owner.pointer),
    RetainedNativePointer::Storage {
      value: owner,
      string: Some((wide, multi)),
    },
  ))
}

fn string_pointer_pointer(
  value: Unknown,
  nullable: bool,
  wide: bool,
) -> napi::Result<DynWin32Value> {
  let env = value.value().env;
  let raw = value.value().value;
  let mut value_type = napi::sys::ValueType::napi_undefined;
  unsafe { napi::sys::napi_typeof(env, raw, &mut value_type) };
  if matches!(
    value_type,
    napi::sys::ValueType::napi_null | napi::sys::ValueType::napi_undefined
  ) {
    return if nullable {
      Ok(DynWin32Value::new(dynwinrt::win32::Value::Null))
    } else {
      Err(napi::Error::from_reason(
        "string pointer slot null requires an explicitly nullable parameter",
      ))
    };
  }
  let inner = storage::string_pointer(value, false, wide, false)?;
  let pointer = inner.pointer as usize;
  let mut slot = Box::new(pointer);
  let slot_pointer = (&mut *slot as *mut usize).cast();
  Ok(DynWin32Value {
    value: dynwinrt::win32::Value::Pointer(slot_pointer),
    pointer_owner: Some(Win32PointerOwner::PointerSlot {
      inner: Rc::new(RetainedNativePointer::Storage {
        value: inner,
        string: Some((wide, false)),
      }),
      slot,
    }),
  })
}

fn check_integer(value: f64, minimum: f64, maximum: f64, name: &str) -> napi::Result<()> {
  if !value.is_finite() || value.fract() != 0.0 || !(minimum..=maximum).contains(&value) {
    return Err(napi::Error::from_reason(format!(
      "DynWin32.{name}(): value is outside the exact integer range"
    )));
  }
  Ok(())
}

fn handle_value(value: Unknown, nullable: bool) -> napi::Result<DynWin32Value> {
  use napi::sys;

  let env = value.value().env;
  let raw = value.value().value;
  if let Ok(resource) = unsafe { <&DynWin32Resource>::from_napi_value(env, raw) } {
    if resource.0.is_closed() {
      return Err(napi::Error::from_reason(
        "Cannot use a closed flat Win32 resource",
      ));
    }

    return Ok(DynWin32Value::new(dynwinrt::win32::Value::Resource(
      Arc::clone(&resource.0),
    )));
  }

  let mut value_type = sys::ValueType::napi_undefined;
  unsafe { sys::napi_typeof(env, raw, &mut value_type) };
  if matches!(
    value_type,
    sys::ValueType::napi_null | sys::ValueType::napi_undefined
  ) {
    return if nullable {
      Ok(DynWin32Value::new(dynwinrt::win32::Value::Null))
    } else {
      Err(napi::Error::from_reason(
        "DynWin32.handle(): null requires an explicitly nullable handle parameter",
      ))
    };
  }
  let bits = if value_type == sys::ValueType::napi_bigint {
    if let Ok(signed) = storage::signed64(&value) {
      if signed as isize as i64 != signed {
        return Err(napi::Error::from_reason(
          "DynWin32.handle(): value does not fit this process pointer width",
        ));
      }
      signed as isize as usize as u64
    } else {
      storage::unsigned64(&value)?
    }
  } else if value_type == sys::ValueType::napi_number {
    let mut number = 0.0;
    unsafe { sys::napi_get_value_double(env, raw, &mut number) };
    if !number.is_finite() || number.fract() != 0.0 || number.abs() > 9_007_199_254_740_991.0 {
      return Err(napi::Error::from_reason(
        "DynWin32.handle(): number must be a safe integer",
      ));
    }
    if number < 0.0 {
      let signed = number as i64;
      if signed as isize as i64 != signed {
        return Err(napi::Error::from_reason(
          "DynWin32.handle(): value does not fit this process pointer width",
        ));
      }
      signed as isize as usize as u64
    } else {
      number as u64
    }
  } else {
    return Err(napi::Error::from_reason(
      "DynWin32.handle(): expected bigint, number, or DynWin32Resource",
    ));
  };
  if bits as usize as u64 != bits {
    return Err(napi::Error::from_reason(
      "DynWin32.handle(): value does not fit this process pointer width",
    ));
  }
  Ok(DynWin32Value::new(dynwinrt::win32::Value::Handle(
    bits as usize,
  )))
}

#[cfg(test)]
#[path = "win32_outcome_tests.rs"]
mod outcome_tests;

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn discarded_results_have_no_delivered_resource_without_relaxing_invalid_types() {
    let discarded = DynWin32Value::new(dynwinrt::win32::Value::Discarded);
    assert!(DynWin32::is_unavailable(&discarded));
    assert!(DynWin32::to_resource(&discarded).unwrap().is_none());
    assert!(DynWin32::to_resource_or_handle(&discarded)
      .unwrap()
      .is_none());

    let unavailable = DynWin32Value::new(dynwinrt::win32::Value::Unavailable);
    assert!(DynWin32::is_unavailable(&unavailable));
    assert!(DynWin32::to_resource(&unavailable).is_err());
    assert!(DynWin32::to_resource_or_handle(&unavailable).is_err());
    let invalid = DynWin32Value::new(dynwinrt::win32::Value::I32(0));
    assert!(!DynWin32::is_unavailable(&invalid));
    assert!(DynWin32::to_resource(&invalid).is_err());
    assert!(DynWin32::to_resource_or_handle(&invalid).is_err());
  }
}
