// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! COM-only carrier state. Payload, pointer provenance and input/apartment
//! bookkeeping are independent so conversion never discards a cleanup obligation.

use crate::{
  com, com_input, com_raw,
  diagnostics::{ValueGuards, COM_ALLOCATIONS, COM_REFERENCES},
  js_storage::CallStorage,
  value::DynWinRTValueState,
  winui_dispatcher_loop_exited, DynWinRTValue,
};
use dynwinrt::diagnostics::LiveGuard;
use std::cell::{Cell, Ref, RefCell};
use std::mem;
use windows::core::{IUnknown, Interface, GUID};

static NULL_WINRT: dynwinrt::WinRTValue = dynwinrt::WinRTValue::Null;

struct ClearedValueState {
  _winrt: dynwinrt::WinRTValue,
  _storage: Option<CallStorage>,
  _com: ComValueState,
  _memory_buffer_parent: Option<std::sync::Arc<windows::core::Weak<IUnknown>>>,
}

enum RawPtrCleanup {
  None,
  Com(*mut std::ffi::c_void),
  CoTaskMem(*mut std::ffi::c_void),
  Bstr(*mut std::ffi::c_void),
}

impl RawPtrCleanup {
  fn run(self) {
    match self {
      Self::None => {}
      Self::Com(ptr) => {
        if !ptr.is_null() {
          drop(unsafe { IUnknown::from_raw(ptr) });
        }
      }
      Self::CoTaskMem(ptr) => {
        if !ptr.is_null() {
          unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(ptr)) };
        }
      }
      Self::Bstr(ptr) => {
        if !ptr.is_null() {
          drop(unsafe { windows::core::BSTR::from_raw(ptr.cast()) });
        }
      }
    }
  }
}

impl DynWinRTValueState {
  fn subsystem_retention(
    &self,
  ) -> Option<std::sync::Arc<dynwinrt::win32::subsystem::SubsystemRetention>> {
    self
      .com
      .subsystem
      .pin
      .clone()
      .or_else(|| match &self.winrt {
        dynwinrt::WinRTValue::Object(object) => object.subsystem_retention(),
        _ => None,
      })
  }

  #[inline]
  pub(crate) fn has_com_payload(&self) -> bool {
    !matches!(self.com.payload, ComPayload::None)
  }

  #[inline]
  pub(crate) fn ensure_com_apartment(&self) -> napi::Result<()> {
    let current = std::thread::current().id();
    match &self.com.apartment {
      Some(binding) if binding.owner_thread == current => Ok(()),
      Some(_) => Err(napi::Error::from_reason(
        "Classic COM object used from a different apartment thread",
      )),
      None => Err(napi::Error::from_reason(
        "Classic COM object must be apartment-bound before native invocation",
      )),
    }
  }

  #[inline]
  pub(crate) fn ensure_existing_com_apartment(&self) -> napi::Result<()> {
    if let Some(inputs) = &self.com.inputs {
      if inputs.is_apartment_bound() {
        inputs.ensure_owner()?;
      }
    }
    if self.com.apartment.is_some() {
      self.ensure_com_apartment()
    } else {
      Ok(())
    }
  }

  fn take_raw_ptr_cleanup(&mut self) -> RawPtrCleanup {
    let ptr = match &self.winrt {
      dynwinrt::WinRTValue::RawPtr(ptr) => *ptr,
      _ => return RawPtrCleanup::None,
    };
    let provenance = self.com.pointer.provenance;
    self.winrt = dynwinrt::WinRTValue::Null;
    self.com.pointer.provenance = PointerProvenance::None;
    if ptr.is_null() {
      return RawPtrCleanup::None;
    }
    match provenance {
      PointerProvenance::ComOutput => RawPtrCleanup::Com(ptr),
      PointerProvenance::CoTaskMemOutput => RawPtrCleanup::CoTaskMem(ptr),
      PointerProvenance::BstrOutput => RawPtrCleanup::Bstr(ptr),
      PointerProvenance::OwnedHandleOutput(_)
      | PointerProvenance::None
      | PointerProvenance::Borrowed
      | PointerProvenance::DetachedCom
      | PointerProvenance::UnclassifiedOutput => RawPtrCleanup::None,
    }
  }

  fn take_owned_for_release(&mut self) -> (RawPtrCleanup, ClearedValueState) {
    self.live.take();
    let raw_cleanup = self.take_raw_ptr_cleanup();
    let cleared = ClearedValueState {
      _winrt: mem::replace(&mut self.winrt, dynwinrt::WinRTValue::Null),
      _storage: self.storage.take(),
      _com: mem::take(&mut self.com),
      _memory_buffer_parent: self.memory_buffer_parent.take(),
    };
    (raw_cleanup, cleared)
  }

  fn take_com_buffer_inner(&mut self) -> Option<dynwinrt::com::ComBufferValue> {
    match mem::take(&mut self.com.payload) {
      ComPayload::Buffer(value) => {
        if self.storage.is_none() && self.com.pointer.owner.is_none() {
          self.live.take();
        }
        Some(value)
      }
      other => {
        self.com.payload = other;
        None
      }
    }
  }

  fn automation_mut_inner(&mut self) -> Option<&mut AutomationValue> {
    match &mut self.com.payload {
      ComPayload::Automation(value) => Some(value),
      _ => None,
    }
  }
}

#[derive(Default)]
pub(crate) struct ComValueState {
  pointer: NativePointerState,
  payload: ComPayload,
  apartment: Option<ComApartmentBinding>,
  inputs: Option<com_input::InputBindings>,
  sink_control: Option<std::sync::Arc<dynwinrt::com::ComSinkControl>>,
  // Raw output slots and Automation payloads must be cleared before this lease.
  subsystem: com::AutomationRetention,
}

#[derive(Default)]
struct NativePointerState {
  owner: Option<NativePointerOwner>,
  provenance: PointerProvenance,
}

#[derive(Default)]
enum ComPayload {
  #[default]
  None,
  NativeStruct(dynwinrt::com::NativeStructValue),
  Buffer(dynwinrt::com::ComBufferValue),
  Automation(AutomationValue),
}

#[allow(dead_code)]
pub(crate) enum NativePointerOwner {
  CoTaskMem(*mut std::ffi::c_void),
  Guid(*mut GUID),
  RawMemory(std::sync::Arc<crate::com_raw::RawAllocation>),
  RawCom(std::sync::Arc<crate::com_raw::RawComReference>),
}

enum AutomationValueKind {
  Bstr(dynwinrt::com::BstrValue),
  NativeUnion(dynwinrt::com::NativeUnionValue),
  Variant(dynwinrt::com::VariantValue),
  SafeArray(dynwinrt::com::SafeArrayValue),
  PropVariant(dynwinrt::com::PropVariantValue),
  DispatchParams(dynwinrt::com::DispatchParamsValue),
  ExcepInfo(dynwinrt::com::ExcepInfoValue),
  StatStg(dynwinrt::com::StatStgValue),
  FormatEtc(dynwinrt::com::FormatEtcValue),
  StgMedium(dynwinrt::com::StgMediumValue),
  AudioFormat(dynwinrt::com::AudioFormatValue),
}

pub(crate) struct AutomationValue {
  owner_thread: std::thread::ThreadId,
  value: Option<AutomationValueKind>,
}

impl AutomationValue {
  pub(crate) fn new(value: dynwinrt::com::Value) -> Self {
    let value = match value {
      dynwinrt::com::Value::Bstr(value) => AutomationValueKind::Bstr(value),
      dynwinrt::com::Value::NativeUnion(value) => AutomationValueKind::NativeUnion(value),
      dynwinrt::com::Value::Variant(value) => AutomationValueKind::Variant(value),
      dynwinrt::com::Value::SafeArray(value) => AutomationValueKind::SafeArray(value),
      dynwinrt::com::Value::PropVariant(value) => AutomationValueKind::PropVariant(value),
      dynwinrt::com::Value::DispatchParams(value) => AutomationValueKind::DispatchParams(value),
      dynwinrt::com::Value::ExcepInfo(value) => AutomationValueKind::ExcepInfo(value),
      dynwinrt::com::Value::StatStg(value) => AutomationValueKind::StatStg(value),
      dynwinrt::com::Value::FormatEtc(value) => AutomationValueKind::FormatEtc(value),
      dynwinrt::com::Value::StgMedium(value) => AutomationValueKind::StgMedium(value),
      dynwinrt::com::Value::AudioFormat(value) => AutomationValueKind::AudioFormat(value),
      _ => unreachable!("AutomationValue requires an automation COM value"),
    };
    Self {
      owner_thread: std::thread::current().id(),
      value: Some(value),
    }
  }

  pub(crate) fn ensure_owner_thread(&self) -> napi::Result<()> {
    if matches!(self.value, Some(AutomationValueKind::Bstr(_)))
      || std::thread::current().id() == self.owner_thread
    {
      Ok(())
    } else {
      Err(napi::Error::from_reason(
        "Apartment-bound COM Automation value used from a different thread",
      ))
    }
  }

  pub(crate) fn bstr_text(&self) -> Option<&str> {
    match &self.value {
      Some(AutomationValueKind::Bstr(value)) => Some(value.as_deref().unwrap_or_default()),
      _ => None,
    }
  }

  pub(crate) fn native_union(&self) -> napi::Result<Option<&dynwinrt::com::NativeUnionValue>> {
    self.ensure_owner_thread()?;
    let value = self
      .value
      .as_ref()
      .ok_or_else(|| napi::Error::from_reason("COM Automation value has been consumed"))?;
    Ok(match value {
      AutomationValueKind::NativeUnion(value) => Some(value),
      _ => None,
    })
  }

  pub(crate) fn to_com_value(&self) -> napi::Result<dynwinrt::com::Value> {
    self.ensure_owner_thread()?;
    let value = self
      .value
      .as_ref()
      .ok_or_else(|| napi::Error::from_reason("COM Automation value has been consumed"))?;
    Ok(match value {
      AutomationValueKind::Bstr(value) => dynwinrt::com::Value::Bstr(value.clone()),
      AutomationValueKind::NativeUnion(value) => dynwinrt::com::Value::NativeUnion(value.clone()),
      AutomationValueKind::Variant(value) => dynwinrt::com::Value::Variant(value.clone()),
      AutomationValueKind::SafeArray(value) => dynwinrt::com::Value::SafeArray(value.clone()),
      AutomationValueKind::PropVariant(value) => dynwinrt::com::Value::PropVariant(value.clone()),
      AutomationValueKind::DispatchParams(value) => {
        dynwinrt::com::Value::DispatchParams(value.clone())
      }
      AutomationValueKind::ExcepInfo(value) => dynwinrt::com::Value::ExcepInfo(value.clone()),
      AutomationValueKind::StatStg(value) => dynwinrt::com::Value::StatStg(value.clone()),
      AutomationValueKind::FormatEtc(value) => dynwinrt::com::Value::FormatEtc(value.clone()),
      AutomationValueKind::StgMedium(value) => dynwinrt::com::Value::StgMedium(value.clone()),
      AutomationValueKind::AudioFormat(value) => dynwinrt::com::Value::AudioFormat(value.clone()),
    })
  }

  pub(crate) fn take_variant(&mut self) -> napi::Result<dynwinrt::com::VariantValue> {
    self.ensure_owner_thread()?;
    match self.value.take() {
      Some(AutomationValueKind::Variant(value)) => Ok(value),
      value => {
        self.value = value;
        Err(napi::Error::from_reason("Value is not a COM VARIANT"))
      }
    }
  }

  pub(crate) fn take_safe_array(&mut self) -> napi::Result<dynwinrt::com::SafeArrayValue> {
    self.ensure_owner_thread()?;
    match self.value.take() {
      Some(AutomationValueKind::SafeArray(value)) => Ok(value),
      value => {
        self.value = value;
        Err(napi::Error::from_reason("Value is not a COM SAFEARRAY"))
      }
    }
  }

  pub(crate) fn take_prop_variant(&mut self) -> napi::Result<dynwinrt::com::PropVariantValue> {
    self.ensure_owner_thread()?;
    match self.value.take() {
      Some(AutomationValueKind::PropVariant(value)) => Ok(value),
      value => {
        self.value = value;
        Err(napi::Error::from_reason("Value is not a COM PROPVARIANT"))
      }
    }
  }

  pub(crate) fn take_excep_info(&mut self) -> napi::Result<dynwinrt::com::ExcepInfoValue> {
    self.ensure_owner_thread()?;
    match self.value.take() {
      Some(AutomationValueKind::ExcepInfo(value)) => Ok(value),
      value => {
        self.value = value;
        Err(napi::Error::from_reason("Value is not COM EXCEPINFO"))
      }
    }
  }

  pub(crate) fn take_stat_stg(&mut self) -> napi::Result<dynwinrt::com::StatStgValue> {
    self.ensure_owner_thread()?;
    match self.value.take() {
      Some(AutomationValueKind::StatStg(value)) => Ok(value),
      value => {
        self.value = value;
        Err(napi::Error::from_reason("Value is not COM STATSTG"))
      }
    }
  }

  pub(crate) fn take_format_etc(&mut self) -> napi::Result<dynwinrt::com::FormatEtcValue> {
    self.ensure_owner_thread()?;
    match self.value.take() {
      Some(AutomationValueKind::FormatEtc(value)) => Ok(value),
      value => {
        self.value = value;
        Err(napi::Error::from_reason("Value is not COM FORMATETC"))
      }
    }
  }

  pub(crate) fn take_stg_medium(&mut self) -> napi::Result<dynwinrt::com::StgMediumValue> {
    self.ensure_owner_thread()?;
    match self.value.take() {
      Some(AutomationValueKind::StgMedium(value)) => Ok(value),
      value => {
        self.value = value;
        Err(napi::Error::from_reason("Value is not COM STGMEDIUM"))
      }
    }
  }

  pub(crate) fn take_audio_format(&mut self) -> napi::Result<dynwinrt::com::AudioFormatValue> {
    self.ensure_owner_thread()?;
    match self.value.take() {
      Some(AutomationValueKind::AudioFormat(value)) => Ok(value),
      value => {
        self.value = value;
        Err(napi::Error::from_reason("Value is not a COM WAVEFORMATEX"))
      }
    }
  }

  pub(crate) fn leak_for_shutdown(&mut self) {
    if let Some(value) = self.value.take() {
      std::mem::forget(value);
    }
  }
}

impl Drop for AutomationValue {
  fn drop(&mut self) {
    if !matches!(self.value, Some(AutomationValueKind::Bstr(_)))
      && (std::thread::current().id() != self.owner_thread || crate::winui_dispatcher_loop_exited())
    {
      self.leak_for_shutdown();
    }
  }
}

// Safety: access is rejected off the creating apartment. Wrong-thread and
// post-WinUI destruction drops leak the value instead of invoking native
// cleanup on an invalid apartment.
unsafe impl Send for AutomationValue {}
unsafe impl Sync for AutomationValue {}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PointerProvenance {
  #[default]
  None,
  Borrowed,
  DetachedCom,
  UnclassifiedOutput,
  ComOutput,
  CoTaskMemOutput,
  BstrOutput,
  OwnedHandleOutput(dynwinrt::com::OwnedHandleCleanup),
}

pub(crate) struct NativeInvocationLeases {
  _raw_memory: Vec<crate::com_raw::RawInvocationLease>,
  _raw_com: Vec<crate::com_raw::RawComInvocationLease>,
}

enum PointerOwnerLeaseSource {
  RawMemory(std::sync::Arc<crate::com_raw::RawAllocation>),
  RawCom(std::sync::Arc<crate::com_raw::RawComReference>),
}

impl NativePointerOwner {
  pub(crate) fn validate(&self) -> napi::Result<()> {
    match self {
      Self::RawMemory(allocation) => allocation.validate_live(),
      Self::RawCom(reference) => reference.validate_live(),
      Self::CoTaskMem(_) | Self::Guid(_) => Ok(()),
    }
  }
}

impl Drop for NativePointerOwner {
  fn drop(&mut self) {
    match self {
      Self::CoTaskMem(ptr) => {
        if !ptr.is_null() {
          unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(*ptr)) };
          *ptr = std::ptr::null_mut();
        }
      }
      Self::Guid(ptr) => {
        if !ptr.is_null() {
          drop(unsafe { Box::from_raw(*ptr) });
          *ptr = std::ptr::null_mut();
        }
      }
      _ => {}
    }
  }
}

#[derive(Clone)]
pub(crate) struct ComApartmentBinding {
  owner_thread: std::thread::ThreadId,
  context: ComContextSlot,
  identity_error: Option<(Option<i32>, String)>,
  // A reentrant release may leave an invocation guard holding a bare IUnknown.
  subsystem: Option<std::sync::Arc<dynwinrt::win32::subsystem::SubsystemRetention>>,
}

type ComContextSlot = std::rc::Rc<std::cell::RefCell<Option<dynwinrt::com::borrowed::Identity>>>;

thread_local! {
  // Empty slots are pinned by their managed carriers' owned interface refs.
  // Populated slots additionally own the core canonical-identity sidecar.
  // Sharing slots at carrier creation keeps pre-existing independent aliases
  // from forgetting provenance or poison when the first copier is released.
  static COM_CONTEXT_SLOTS: std::cell::RefCell<std::collections::HashMap<usize,
    std::rc::Weak<std::cell::RefCell<Option<dynwinrt::com::borrowed::Identity>>>>> =
    std::cell::RefCell::new(std::collections::HashMap::new());
}

#[cfg(test)]
thread_local! {
  static TEST_ERROR_PROJECTION_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
    std::cell::RefCell::new(None);
}

#[cfg(test)]
pub(crate) fn set_test_error_projection_hook(hook: impl FnOnce() + 'static) {
  TEST_ERROR_PROJECTION_HOOK.with(|slot| {
    *slot.borrow_mut() = Some(Box::new(hook));
  });
}

#[cfg(test)]
pub(crate) fn run_test_error_projection_hook() {
  let hook = TEST_ERROR_PROJECTION_HOOK.with(|slot| slot.borrow_mut().take());
  if let Some(hook) = hook {
    hook();
  }
}

fn throw_optional_hresult(
  env: Option<napi::Env>,
  hresult: Option<i32>,
  message: String,
) -> napi::Error {
  #[cfg(test)]
  run_test_error_projection_hook();
  match (env, hresult) {
    (Some(env), Some(hr)) => crate::winrt_error::throw_payload(
      env,
      crate::winrt_error::WinRtErrorPayload::from_hresult(hr, message).com(),
    ),
    _ => napi::Error::from_reason(message),
  }
}

fn throw_dynwinrt_opt(env: Option<napi::Env>, error: dynwinrt::Error) -> napi::Error {
  #[cfg(test)]
  run_test_error_projection_hook();
  match env {
    Some(env) => crate::winrt_error::throw_com(env, error),
    None => napi::Error::from_reason(error.message()),
  }
}

impl ComApartmentBinding {
  pub(crate) fn retains_subsystem(&self) -> bool {
    self.subsystem.is_some()
  }

  pub(crate) fn is_owner(&self) -> bool {
    self.owner_thread == std::thread::current().id()
  }

  pub(crate) fn shares_identity_slot(&self, other: &Self) -> bool {
    std::rc::Rc::ptr_eq(&self.context, &other.context)
  }

  pub(crate) fn for_object(object: &IUnknown) -> Self {
    let owner_thread = std::thread::current().id();
    let mut pointer = std::ptr::null_mut();
    let hr = unsafe { object.query(&IUnknown::IID, &mut pointer) };
    if hr.is_err() || pointer.is_null() {
      return Self {
        owner_thread,
        context: Default::default(),
        subsystem: None,
        identity_error: Some((
          hr.is_err().then_some(hr.0),
          format!(
            "COM canonical identity is unavailable (HRESULT 0x{:08X}, null={})",
            hr.0 as u32,
            pointer.is_null()
          ),
        )),
      };
    }
    let canonical = unsafe { IUnknown::from_raw(pointer) };
    let key = canonical.as_raw().addr();
    let context = COM_CONTEXT_SLOTS.with(|slots| {
      let mut slots = slots.borrow_mut();
      if let Some(slot) = slots.get(&key).and_then(std::rc::Weak::upgrade) {
        return slot;
      }
      slots.retain(|_, slot| slot.strong_count() != 0);
      let slot: ComContextSlot = Default::default();
      slots.insert(key, std::rc::Rc::downgrade(&slot));
      slot
    });
    Self {
      owner_thread,
      context,
      identity_error: None,
      subsystem: None,
    }
  }

  pub(crate) fn ensure_identity(&self) -> napi::Result<()> {
    self.ensure_identity_opt(None)
  }

  pub(crate) fn ensure_identity_opt(&self, env: Option<napi::Env>) -> napi::Result<()> {
    if let Some((hresult, message)) = &self.identity_error {
      return Err(throw_optional_hresult(env, *hresult, message.clone()));
    }
    Ok(())
  }

  pub(crate) fn refresh_context(&self, object: &IUnknown) -> dynwinrt::Result<()> {
    if self.owner_thread != std::thread::current().id() {
      return Err(dynwinrt::Error::WindowsError(windows::core::Error::new(
        windows::core::HRESULT(0x80070057u32 as i32),
        "Classic COM object used from a different apartment thread",
      )));
    }
    if self.context.borrow().is_none() {
      let context = dynwinrt::com::borrowed::Identity::lookup(object)?;
      *self.context.borrow_mut() = context;
    }
    Ok(())
  }

  #[cfg(test)]
  pub(crate) fn ensure_idle(&self) -> napi::Result<()> {
    self.ensure_idle_opt(None)
  }

  pub(crate) fn ensure_idle_opt(&self, env: Option<napi::Env>) -> napi::Result<()> {
    if self.owner_thread != std::thread::current().id() {
      return Err(napi::Error::from_reason(
        "Classic COM object used from a different apartment thread",
      ));
    }
    self.ensure_identity_opt(env)?;
    let context = self.context.borrow().clone();
    if let Some(context) = context {
      context
        .ensure_idle()
        .map_err(|error| throw_dynwinrt_opt(env, error))?;
    }
    Ok(())
  }
}

impl super::ValueOwner {
  fn from_state(state: DynWinRTValueState) -> Self {
    Self {
      state: RefCell::new(state),
      released: Cell::new(false),
      active_borrows: Cell::new(0),
      deferred_release: Cell::new(false),
    }
  }

  fn new(value: dynwinrt::WinRTValue, live: ValueGuards) -> Self {
    let inputs = com_input::winrt_has_interfaces(&value).then(com_input::InputBindings::deferred);
    let async_state = matches!(&value, dynwinrt::WinRTValue::Async(_))
      .then(|| std::sync::Arc::new(crate::async_promise::SharedJsAsyncState::new()));
    Self::from_state(DynWinRTValueState {
      live: Some(live),
      winrt: value,
      storage: None,
      com: ComValueState {
        inputs,
        ..Default::default()
      },
      async_state,
      memory_buffer_parent: None,
    })
  }
}

impl DynWinRTValue {
  pub(crate) fn new(value: dynwinrt::WinRTValue) -> Self {
    let live = ValueGuards::winrt(&value);
    Self(crate::apartment_owners::Storage::new(
      super::ValueOwner::new(value, live),
    ))
  }

  pub(crate) fn tracked_classic(value: dynwinrt::WinRTValue) -> Self {
    let live = ValueGuards::com(&value);
    Self(crate::apartment_owners::Storage::new(
      super::ValueOwner::new(value, live),
    ))
  }

  pub(crate) fn classic(value: dynwinrt::WinRTValue) -> Self {
    if com_input::winrt_has_interfaces(&value) {
      return Self::tracked_classic(value);
    }
    let live = ValueGuards::com(&value);
    Self(crate::apartment_owners::Storage::Inline(
      super::ValueOwner::new(value, live),
    ))
  }

  pub(crate) fn async_state_clone(
    &self,
  ) -> Option<std::sync::Arc<crate::async_promise::SharedJsAsyncState>> {
    self.state.borrow().async_state.clone()
  }

  pub(crate) fn is_released(&self) -> bool {
    self.released.get()
  }

  pub(crate) fn subsystem_retention(
    &self,
  ) -> Option<std::sync::Arc<dynwinrt::win32::subsystem::SubsystemRetention>> {
    self.state.borrow().subsystem_retention()
  }

  pub(crate) fn factory_origin(&self) -> bool {
    matches!(&self.state.borrow().winrt, dynwinrt::WinRTValue::Object(object) if object.factory_origin())
  }

  pub(crate) fn retain_subsystem(&self, retention: com::AutomationRetention) {
    if let Some(pin) = &retention.pin {
      let mut state = self.state.borrow_mut();
      if let Some(binding) = &mut state.com.apartment {
        binding.subsystem.get_or_insert_with(|| pin.clone());
      }
      state.com.subsystem = retention;
    }
  }

  pub(crate) fn take_output_subsystem(&self) -> com::AutomationRetention {
    mem::take(&mut self.state.borrow_mut().com.subsystem)
  }

  pub(crate) fn ensure_not_actively_borrowed(&self) -> napi::Result<()> {
    if self.active_borrows.get() > 0 {
      return Err(napi::Error::from_reason(
        "Cannot mutate or consume a DynWinRtValue while an active native call is borrowing it",
      ));
    }
    Ok(())
  }

  pub(crate) fn memory_buffer_parent(
    &self,
  ) -> Option<std::sync::Arc<windows::core::Weak<IUnknown>>> {
    if self.released.get() {
      None
    } else {
      self.state.borrow().memory_buffer_parent.clone()
    }
  }

  pub(crate) fn set_memory_buffer_parent(
    &self,
    parent: Option<std::sync::Arc<windows::core::Weak<IUnknown>>>,
  ) {
    if !self.released.get() && self.active_borrows.get() == 0 {
      self.state.borrow_mut().memory_buffer_parent = parent;
    }
  }

  /// Pure-Rust inspection borrow of the logical `WinRTValue`. Callers needing
  /// COM-touching `.clone()` or `.as_object()` must use `clone_winrt()` or
  /// `winrt_as_object()` so no `RefCell` borrow is held across COM calls.
  pub(crate) fn winrt(&self) -> Ref<'_, dynwinrt::WinRTValue> {
    let released = self.released.get();
    Ref::map(self.state.borrow(), move |state| {
      if released {
        &NULL_WINRT
      } else {
        &state.winrt
      }
    })
  }

  /// Inspect the logical `WinRTValue` while pinning `state` via
  /// `ActiveBorrowGuard` with zero `RefCell` borrow held inside `f`.
  #[inline]
  pub(crate) fn with_winrt<R>(
    &self,
    f: impl FnOnce(&dynwinrt::WinRTValue) -> R,
  ) -> napi::Result<R> {
    if self.released.get() {
      return Ok(f(&NULL_WINRT));
    }
    let _guard = self.acquire_borrow_guard()?;
    // Safety: `_guard` pins `state` immutably with zero `borrow_mut()`.
    Ok(f(unsafe { &(&*self.state.as_ptr()).winrt }))
  }

  /// Clone the logical `WinRTValue` without holding a `RefCell` borrow across
  /// COM `AddRef`/`QueryInterface`.
  pub(crate) fn clone_winrt(&self) -> dynwinrt::WinRTValue {
    if self.released.get() {
      return dynwinrt::WinRTValue::Null;
    }
    let Ok(_guard) = self.acquire_borrow_guard() else {
      return dynwinrt::WinRTValue::Null;
    };
    // Safety: `_guard` pins `state` immutably with zero `borrow_mut()`.
    unsafe { (&*self.state.as_ptr()).winrt.clone() }
  }

  /// Extract a COM `IUnknown` (`as_object()`) without holding a `RefCell`
  /// borrow across COM `AddRef`/`QueryInterface`.
  pub(crate) fn winrt_as_object(&self) -> Option<IUnknown> {
    if self.released.get() {
      return None;
    }
    let _guard = self.acquire_borrow_guard().ok()?;
    // Safety: `_guard` pins `state` immutably with zero `borrow_mut()`.
    unsafe { (&*self.state.as_ptr()).winrt.as_object() }
  }

  pub(crate) fn replace_winrt(
    &self,
    replacement: dynwinrt::WinRTValue,
  ) -> napi::Result<dynwinrt::WinRTValue> {
    self.ensure_not_actively_borrowed()?;
    if self.released.get() {
      if replacement.is_null_object() {
        return Ok(dynwinrt::WinRTValue::Null);
      }
      return Err(napi::Error::from_reason(
        "Cannot replace the native value of a released DynWinRtValue",
      ));
    }
    let mut state = self.state.borrow_mut();
    // A completion installs its reference only after N-API has attached the finalizer.
    if matches!(replacement, dynwinrt::WinRTValue::Object(_)) {
      state.live = Some(ValueGuards::com(&replacement));
    }
    Ok(mem::replace(&mut state.winrt, replacement))
  }

  #[cfg(test)]
  pub(crate) fn input_bindings(&self) -> Option<Ref<'_, com_input::InputBindings>> {
    if self.released.get() {
      return None;
    }
    Ref::filter_map(self.state.borrow(), |state| state.com.inputs.as_ref()).ok()
  }

  pub(crate) fn has_input_bindings(&self) -> bool {
    !self.released.get() && self.state.borrow().com.inputs.is_some()
  }

  pub(crate) fn has_apartment_bound_inputs(&self) -> bool {
    !self.released.get()
      && self
        .state
        .borrow()
        .com
        .inputs
        .as_ref()
        .is_some_and(com_input::InputBindings::is_apartment_bound)
  }

  pub(crate) fn copy_input_bindings(&self) -> Option<com_input::InputBindings> {
    if self.released.get() {
      return None;
    }
    self
      .state
      .borrow()
      .com
      .inputs
      .as_ref()
      .map(com_input::InputBindings::copy_bookkeeping)
  }

  pub(crate) fn pin_input_bindings(&self) -> Option<napi::Result<com_input::InputBindings>> {
    if self.released.get() {
      return None;
    }
    self
      .state
      .borrow()
      .com
      .inputs
      .as_ref()
      .map(com_input::InputBindings::pin)
  }

  pub(crate) fn set_input_bindings(&self, inputs: Option<com_input::InputBindings>) {
    if !self.released.get() && self.active_borrows.get() == 0 {
      self.state.borrow_mut().com.inputs = inputs;
    }
  }

  pub(crate) fn com_binding(&self) -> Option<ComApartmentBinding> {
    if self.released.get() {
      None
    } else {
      self.state.borrow().com.apartment.clone()
    }
  }

  pub(crate) fn take_com_binding(&self) -> Option<ComApartmentBinding> {
    if self.released.get() || self.active_borrows.get() > 0 {
      None
    } else {
      self.state.borrow_mut().com.apartment.take()
    }
  }

  pub(crate) fn set_com_binding(&self, binding: Option<ComApartmentBinding>) {
    if !self.released.get() && self.active_borrows.get() == 0 {
      self.state.borrow_mut().com.apartment = binding;
    }
  }

  pub(crate) fn com_sink_control(&self) -> Option<std::sync::Arc<dynwinrt::com::ComSinkControl>> {
    if self.released.get() {
      None
    } else {
      self.state.borrow().com.sink_control.clone()
    }
  }

  pub(crate) fn set_com_sink_control(
    &self,
    control: Option<std::sync::Arc<dynwinrt::com::ComSinkControl>>,
  ) {
    if !self.released.get() && self.active_borrows.get() == 0 {
      self.state.borrow_mut().com.sink_control = control;
    }
  }

  pub(crate) fn copy_com_bookkeeping_from(&self, source: &Self) {
    if self.released.get() || self.active_borrows.get() > 0 {
      return;
    }
    let (apartment, sink_control, inputs) = if source.released.get() {
      (None, None, None)
    } else {
      let src = source.state.borrow();
      (
        src.com.apartment.clone(),
        src.com.sink_control.clone(),
        src
          .com
          .inputs
          .as_ref()
          .map(com_input::InputBindings::copy_bookkeeping),
      )
    };
    let mut dst = self.state.borrow_mut();
    dst.com.apartment = apartment;
    dst.com.sink_control = sink_control;
    dst.com.inputs = inputs;
  }

  #[cfg(test)]
  pub(crate) fn pointer_owner(&self) -> Option<Ref<'_, NativePointerOwner>> {
    if self.released.get() {
      return None;
    }
    Ref::filter_map(self.state.borrow(), |state| {
      state.com.pointer.owner.as_ref()
    })
    .ok()
  }

  pub(crate) fn has_pointer_owner(&self) -> bool {
    if self.released.get() {
      return false;
    }
    let state = self.state.borrow();
    state.storage.is_some() || state.com.pointer.owner.is_some()
  }

  pub(crate) fn pointer_provenance(&self) -> PointerProvenance {
    if self.released.get() {
      PointerProvenance::None
    } else {
      self.state.borrow().com.pointer.provenance
    }
  }

  pub(crate) fn clear_pointer_provenance(&self) {
    if self.active_borrows.get() == 0 {
      let mut state = self.state.borrow_mut();
      state.com.pointer.provenance = PointerProvenance::None;
      state.live.take();
    }
  }

  pub(crate) fn validate_call_storage(&self) -> napi::Result<()> {
    if self.released.get() {
      return Ok(());
    }
    let _guard = self.acquire_borrow_guard()?;
    let ptr: *const CallStorage = {
      let state = self.state.borrow();
      match state.storage.as_ref() {
        Some(storage) => storage as *const _,
        None => return Ok(()),
      }
    };
    // Safety: `_guard` pins `state` immutably with `Ref` dropped before N-API revalidation.
    unsafe { &*ptr }.validate()
  }

  fn pointer_owner_lease_source(&self) -> Option<PointerOwnerLeaseSource> {
    if self.released.get() {
      return None;
    }
    let state = self.state.borrow();
    match state.com.pointer.owner.as_ref() {
      Some(NativePointerOwner::RawMemory(allocation)) => {
        Some(PointerOwnerLeaseSource::RawMemory(allocation.clone()))
      }
      Some(NativePointerOwner::RawCom(reference)) => {
        Some(PointerOwnerLeaseSource::RawCom(reference.clone()))
      }
      Some(NativePointerOwner::CoTaskMem(_) | NativePointerOwner::Guid(_)) | None => None,
    }
  }

  pub(crate) fn validate_pointer_owner(&self) -> napi::Result<()> {
    self.validate_call_storage()?;
    match self.pointer_owner_lease_source() {
      Some(PointerOwnerLeaseSource::RawMemory(allocation)) => allocation.validate_live(),
      Some(PointerOwnerLeaseSource::RawCom(reference)) => reference.validate_live(),
      None => Ok(()),
    }
  }

  pub(crate) fn has_native_struct(&self) -> bool {
    !self.released.get() && matches!(self.state.borrow().com.payload, ComPayload::NativeStruct(_))
  }

  pub(crate) fn with_native_struct<R>(
    &self,
    error: &str,
    f: impl FnOnce(&dynwinrt::com::NativeStructValue) -> R,
  ) -> napi::Result<R> {
    if self.released.get() {
      return Err(napi::Error::from_reason(error));
    }
    let _guard = self.acquire_borrow_guard()?;
    let ptr: *const dynwinrt::com::NativeStructValue = {
      let state = self.state.borrow();
      match &state.com.payload {
        ComPayload::NativeStruct(value) => value as *const _,
        _ => return Err(napi::Error::from_reason(error)),
      }
    };
    // Safety: `_guard` pins `state` immutably with `Ref` dropped before `f`.
    Ok(f(unsafe { &*ptr }))
  }

  /// Access the `ComBufferValue` payload while pinning `state` via
  /// `ActiveBorrowGuard` with zero `RefCell` borrow held across `f` (for
  /// example `element_count()` calling `VariantCopy`/`VariantClear`).
  pub(crate) fn inspect_com_buffer<R>(
    &self,
    error: &str,
    f: impl FnOnce(&dynwinrt::com::ComBufferValue) -> R,
  ) -> napi::Result<R> {
    if self.released.get() {
      return Err(napi::Error::from_reason(error));
    }
    let _guard = self.acquire_borrow_guard()?;
    let ptr: *const dynwinrt::com::ComBufferValue = {
      let state = self.state.borrow();
      match &state.com.payload {
        ComPayload::Buffer(value) => value as *const _,
        _ => return Err(napi::Error::from_reason(error)),
      }
    };
    // Safety: `_guard` pins `state` immutably with `Ref` dropped before `f`.
    Ok(f(unsafe { &*ptr }))
  }

  pub(crate) fn take_com_buffer(&self) -> Option<dynwinrt::com::ComBufferValue> {
    if self.released.get() || self.active_borrows.get() > 0 {
      return None;
    }
    self.state.borrow_mut().take_com_buffer_inner()
  }

  pub(crate) fn has_automation(&self) -> bool {
    !self.released.get() && matches!(self.state.borrow().com.payload, ComPayload::Automation(_))
  }

  pub(crate) fn with_automation<R>(
    &self,
    error: &str,
    f: impl FnOnce(&AutomationValue) -> R,
  ) -> napi::Result<R> {
    if self.released.get() {
      return Err(napi::Error::from_reason(error));
    }
    let _guard = self.acquire_borrow_guard()?;
    let ptr: *const AutomationValue = {
      let state = self.state.borrow();
      match &state.com.payload {
        ComPayload::Automation(value) => value as *const _,
        _ => return Err(napi::Error::from_reason(error)),
      }
    };
    // Safety: `_guard` pins `state` immutably with `Ref` dropped before `f`.
    Ok(f(unsafe { &*ptr }))
  }

  pub(crate) fn with_automation_opt<R>(&self, f: impl FnOnce(&AutomationValue) -> R) -> Option<R> {
    if self.released.get() {
      return None;
    }
    let _guard = self.acquire_borrow_guard().ok()?;
    let ptr: *const AutomationValue = {
      let state = self.state.borrow();
      match &state.com.payload {
        ComPayload::Automation(value) => value as *const _,
        _ => return None,
      }
    };
    // Safety: `_guard` pins `state` immutably with `Ref` dropped before `f`.
    Some(f(unsafe { &*ptr }))
  }

  pub(crate) fn take_automation_with<R>(
    &self,
    error: &str,
    f: impl FnOnce(&mut AutomationValue) -> napi::Result<R>,
  ) -> napi::Result<R> {
    if self.released.get() || self.active_borrows.get() > 0 {
      return Err(napi::Error::from_reason(error));
    }
    let mut state = self.state.borrow_mut();
    let result = state
      .automation_mut_inner()
      .ok_or_else(|| napi::Error::from_reason(error))
      .and_then(f)?;
    state.com.payload = ComPayload::None;
    state.live.take();
    Ok(result)
  }

  pub(crate) fn has_com_payload(&self) -> bool {
    !self.released.get() && self.state.borrow().has_com_payload()
  }

  #[cold]
  #[inline(never)]
  pub(crate) fn finish_deferred_release(&self) {
    let (raw_cleanup, cleared) = {
      let mut state = self.state.borrow_mut();
      state.take_owned_for_release()
    };
    raw_cleanup.run();
    drop(cleared);
  }
}

impl super::ValueOwner {
  pub(crate) fn release_value(&self) -> napi::Result<()> {
    if self.released.get() {
      return Ok(());
    }
    let owned_handle_cleanup = {
      let state = self.state.borrow();
      state.ensure_existing_com_apartment()?;
      if self.active_borrows.get() == 0 {
        match (&state.winrt, state.com.pointer.provenance) {
          (dynwinrt::WinRTValue::RawPtr(ptr), PointerProvenance::OwnedHandleOutput(cleanup))
            if !ptr.is_null() =>
          {
            Some((ptr.addr(), cleanup))
          }
          _ => None,
        }
      } else {
        None
      }
    };

    if let Some((addr, cleanup)) = owned_handle_cleanup {
      // Run fallible owned-handle cleanup before clearing state so failures
      // preserve the exact pointer and provenance for caller retry.
      com::DynComOwnedHandle::cleanup_address(addr, cleanup)?;
    }

    if self.active_borrows.get() > 0 {
      // Mark logical release on the `Cell` outside `RefCell` so no code path
      // ever calls `state.borrow_mut()` while `active_borrows > 0`.
      self.released.set(true);
      self.deferred_release.set(true);
      return Ok(());
    }

    if self.released.replace(true) {
      return Ok(());
    }
    let (raw_cleanup, cleared) = {
      let mut state = self.state.borrow_mut();
      state.take_owned_for_release()
    };
    // Drop native owners AFTER releasing the RefCell borrow so even reentrant
    // COM Release() callbacks never observe an active borrow.
    raw_cleanup.run();
    drop(cleared);
    Ok(())
  }
}

impl DynWinRTValue {
  pub(crate) fn bind_current_com_apartment(&self) -> napi::Result<()> {
    self.bind_current_com_apartment_opt(None)
  }

  pub(crate) fn bind_current_com_apartment_in(&self, env: napi::Env) -> napi::Result<()> {
    self.bind_current_com_apartment_opt(Some(env))
  }

  fn bind_current_com_apartment_opt(&self, env: Option<napi::Env>) -> napi::Result<()> {
    self.ensure_not_actively_borrowed()?;
    if self.released.get() {
      return Err(napi::Error::from_reason(
        "Classic COM apartment binding requires a managed COM object",
      ));
    }
    let (object, inputs, has_apartment) = {
      let _guard = self.acquire_borrow_guard()?;
      let (inputs, has_apartment) = {
        let state = self.state.borrow();
        if !matches!(
          &state.winrt,
          dynwinrt::WinRTValue::Object(_) | dynwinrt::WinRTValue::Async(_)
        ) {
          return Err(napi::Error::from_reason(
            "Classic COM apartment binding requires a managed COM object",
          ));
        }
        let inputs = state
          .com
          .inputs
          .as_ref()
          .map(com_input::InputBindings::copy_bookkeeping);
        let current = std::thread::current().id();
        if state
          .com
          .apartment
          .as_ref()
          .is_some_and(|binding| binding.owner_thread != current)
        {
          return Err(napi::Error::from_reason(
            "Classic COM object is already bound to a different apartment thread",
          ));
        }
        (inputs, state.com.apartment.is_some())
      };
      // Safety: `_guard` pins `state` immutably with `Ref` dropped before COM `AddRef`/`QI`.
      let object = unsafe { (&*self.state.as_ptr()).winrt.as_object() }.ok_or_else(|| {
        napi::Error::from_reason("Classic COM apartment binding requires a managed COM object")
      })?;
      (object, inputs, has_apartment)
    };
    if let Some(inputs) = &inputs {
      inputs.bind_current_apartment_opt(env)?;
    }
    if !has_apartment {
      let mut binding = ComApartmentBinding::for_object(&object);
      self.ensure_not_actively_borrowed()?;
      if !self.released.get() {
        let mut state = self.state.borrow_mut();
        if state.com.apartment.is_none() {
          binding.subsystem = state.subsystem_retention();
          state.com.apartment = Some(binding);
        }
      }
    }
    self.existing_com_context_opt(env)?;
    if let (Some(inputs), Some(binding)) = (&inputs, self.com_binding()) {
      inputs.attach(&binding)?;
    }
    Ok(())
  }

  pub(crate) fn ensure_com_apartment(&self) -> napi::Result<()> {
    if self.released.get() {
      return Err(napi::Error::from_reason(
        "Classic COM object has been released",
      ));
    }
    self.state.borrow().ensure_com_apartment()
  }

  pub(crate) fn ensure_existing_com_apartment(&self) -> napi::Result<()> {
    if self.released.get() {
      return Ok(());
    }
    self.state.borrow().ensure_existing_com_apartment()
  }

  #[cfg(test)]
  pub(crate) fn com_context(&self) -> napi::Result<dynwinrt::com::borrowed::Identity> {
    self.com_context_opt(None)
  }

  pub(crate) fn com_context_opt_for_test(&self) -> napi::Result<dynwinrt::com::borrowed::Identity> {
    self.com_context_opt(None)
  }

  pub(crate) fn com_context_in(
    &self,
    env: napi::Env,
  ) -> napi::Result<dynwinrt::com::borrowed::Identity> {
    self.com_context_opt(Some(env))
  }

  fn com_context_opt(
    &self,
    env: Option<napi::Env>,
  ) -> napi::Result<dynwinrt::com::borrowed::Identity> {
    self.ensure_com_apartment()?;
    let binding = self.com_binding().expect("checked apartment");
    binding.ensure_identity_opt(env)?;
    if let Some(context) = binding.context.borrow().clone() {
      return Ok(context);
    }
    let object = self
      .winrt_as_object()
      .ok_or_else(|| napi::Error::from_reason("COM object is released"))?;
    let context = dynwinrt::com::borrowed::Identity::for_object(&object)
      .map_err(|error| throw_dynwinrt_opt(env, error))?;
    *binding.context.borrow_mut() = Some(context.clone());
    Ok(context)
  }

  fn existing_com_context_opt(
    &self,
    env: Option<napi::Env>,
  ) -> napi::Result<Option<dynwinrt::com::borrowed::Identity>> {
    self.ensure_com_apartment()?;
    let binding = self.com_binding().expect("checked apartment");
    binding.ensure_identity_opt(env)?;
    let object = self
      .winrt_as_object()
      .ok_or_else(|| napi::Error::from_reason("COM object is released"))?;
    binding
      .refresh_context(&object)
      .map_err(|error| throw_dynwinrt_opt(env, error))?;
    let context = binding.context.borrow().clone();
    Ok(context)
  }

  #[cfg(test)]
  pub(crate) fn ensure_tracked_com_idle(&self) -> napi::Result<()> {
    self.ensure_tracked_com_idle_opt(None)
  }

  pub(crate) fn ensure_tracked_com_idle_opt_for_test(&self) -> napi::Result<()> {
    self.ensure_tracked_com_idle_opt(None)
  }

  pub(crate) fn ensure_tracked_com_idle_in(&self, env: napi::Env) -> napi::Result<()> {
    self.ensure_tracked_com_idle_opt(Some(env))
  }

  fn ensure_tracked_com_idle_opt(&self, env: Option<napi::Env>) -> napi::Result<()> {
    if let Some(context) = self.existing_com_context_opt(env)? {
      context
        .ensure_idle()
        .map_err(|error| throw_dynwinrt_opt(env, error))?;
    }
    Ok(())
  }

  pub(crate) fn retain_com_context(
    &self,
    context: dynwinrt::com::borrowed::Identity,
  ) -> napi::Result<()> {
    self.ensure_not_actively_borrowed()?;
    if self.released.get() {
      return Err(napi::Error::from_reason(
        "COM context requires an owned interface output",
      ));
    }
    let (object, inputs) = {
      let _guard = self.acquire_borrow_guard()?;
      enum Source {
        Object,
        ComOutputRaw(*mut std::ffi::c_void),
      }
      let (source, inputs) = {
        let state = self.state.borrow();
        let source = match &state.winrt {
          dynwinrt::WinRTValue::Object(_) => Source::Object,
          dynwinrt::WinRTValue::RawPtr(pointer)
            if state.com.pointer.provenance == PointerProvenance::ComOutput =>
          {
            Source::ComOutputRaw(*pointer)
          }
          _ => {
            return Err(napi::Error::from_reason(
              "COM context requires an owned interface output",
            ))
          }
        };
        let inputs = state
          .com
          .inputs
          .as_ref()
          .map(com_input::InputBindings::copy_bookkeeping);
        (source, inputs)
      };
      let object = match source {
        Source::Object => match unsafe { &(&*self.state.as_ptr()).winrt } {
          dynwinrt::WinRTValue::Object(object) => object.as_unknown().clone(),
          _ => unreachable!("validated Object variant"),
        },
        Source::ComOutputRaw(pointer) => unsafe { IUnknown::from_raw_borrowed(&pointer) }
          .ok_or_else(|| napi::Error::from_reason("COM context output is null"))?
          .clone(),
      };
      (object, inputs)
    };
    let binding = ComApartmentBinding::for_object(&object);
    *binding.context.borrow_mut() = Some(context);
    if let Some(inputs) = &inputs {
      inputs.attach(&binding)?;
    }
    binding.ensure_identity()?;
    self.ensure_not_actively_borrowed()?;
    if !self.released.get() {
      self.state.borrow_mut().com.apartment = Some(binding);
    }
    Ok(())
  }

  pub(crate) fn with_pointer_owner(value: dynwinrt::WinRTValue, owner: NativePointerOwner) -> Self {
    let result = match owner {
      NativePointerOwner::CoTaskMem(_) | NativePointerOwner::RawCom(_) => {
        Self::tracked_classic(value)
      }
      _ => Self::with_borrowed_pointer(value),
    };
    if matches!(&owner, NativePointerOwner::CoTaskMem(ptr) if !ptr.is_null()) {
      if let Some(live) = &mut result.state.borrow_mut().live {
        live.detail = Some(LiveGuard::new(&COM_ALLOCATIONS));
      }
    }
    result.state.borrow_mut().com.pointer = NativePointerState {
      owner: Some(owner),
      provenance: PointerProvenance::Borrowed,
    };
    result
  }

  pub(crate) fn with_call_storage(value: dynwinrt::WinRTValue, storage: CallStorage) -> Self {
    let result = Self::with_borrowed_pointer(value);
    result.state.borrow_mut().storage = Some(storage);
    result
  }

  pub(crate) fn with_borrowed_pointer(value: dynwinrt::WinRTValue) -> Self {
    let async_state = matches!(&value, dynwinrt::WinRTValue::Async(_))
      .then(|| std::sync::Arc::new(crate::async_promise::SharedJsAsyncState::new()));
    Self(crate::apartment_owners::Storage::Inline(
      super::ValueOwner::from_state(DynWinRTValueState {
        live: Some(ValueGuards::com(&value)),
        winrt: value,
        storage: None,
        com: ComValueState {
          pointer: NativePointerState {
            owner: None,
            provenance: PointerProvenance::Borrowed,
          },
          ..Default::default()
        },
        async_state,
        memory_buffer_parent: None,
      }),
    ))
  }

  pub(crate) fn with_detached_com_owner(
    value: dynwinrt::WinRTValue,
    owner: std::sync::Arc<com_raw::RawComReference>,
  ) -> Self {
    let result = Self::with_pointer_owner(value, NativePointerOwner::RawCom(owner));
    result.state.borrow_mut().com.pointer.provenance = PointerProvenance::DetachedCom;
    result
  }

  pub(crate) fn with_com_buffer(
    buffer: dynwinrt::com::ComBufferValue,
    storage: CallStorage,
  ) -> Self {
    let result = Self::with_call_storage(dynwinrt::WinRTValue::Null, storage);
    result.state.borrow_mut().com.payload = ComPayload::Buffer(buffer);
    result
  }

  pub(crate) fn from_com_result(
    value: dynwinrt::WinRTValue,
    output_kind: dynwinrt::com::PointerOutputKind,
  ) -> Self {
    let provenance = if matches!(value, dynwinrt::WinRTValue::RawPtr(_)) {
      match output_kind {
        dynwinrt::com::PointerOutputKind::None | dynwinrt::com::PointerOutputKind::Unclassified => {
          PointerProvenance::UnclassifiedOutput
        }
        dynwinrt::com::PointerOutputKind::Com => PointerProvenance::ComOutput,
        dynwinrt::com::PointerOutputKind::CoTaskMem => PointerProvenance::CoTaskMemOutput,
        dynwinrt::com::PointerOutputKind::Bstr => PointerProvenance::BstrOutput,
        dynwinrt::com::PointerOutputKind::OwnedHandle(cleanup) => {
          PointerProvenance::OwnedHandleOutput(cleanup)
        }
      }
    } else {
      PointerProvenance::None
    };
    let apartment = if let dynwinrt::WinRTValue::Object(object) = &value {
      Some(ComApartmentBinding::for_object(object))
    } else {
      None
    };
    let result = match provenance {
      PointerProvenance::ComOutput
      | PointerProvenance::CoTaskMemOutput
      | PointerProvenance::BstrOutput => Self::tracked_classic(value),
      _ => Self::classic(value),
    };
    {
      let mut state = result.state.borrow_mut();
      if let (Some(inputs), Some(binding)) = (&state.com.inputs, &apartment) {
        inputs
          .attach(binding)
          .expect("native COM output belongs to the current thread");
      }
      state.com.pointer.provenance = provenance;
      state.com.apartment = apartment;
      if matches!(&state.winrt, dynwinrt::WinRTValue::RawPtr(ptr) if !ptr.is_null()) {
        if let Some(live) = &mut state.live {
          live.detail = match provenance {
            PointerProvenance::ComOutput => Some(LiveGuard::new(&COM_REFERENCES)),
            PointerProvenance::CoTaskMemOutput => Some(LiveGuard::new(&COM_ALLOCATIONS)),
            _ => None,
          };
        }
      }
    }
    result
  }

  pub(crate) fn from_com_value(
    value: dynwinrt::com::Value,
    output_kind: dynwinrt::com::PointerOutputKind,
  ) -> Self {
    let inputs = com_input::InputBindings::capture(&value);
    let result = match value {
      dynwinrt::com::Value::WinRt(value) => Self::from_com_result(value, output_kind),
      dynwinrt::com::Value::NativeStruct(value) => {
        let result = Self::classic(dynwinrt::WinRTValue::Null);
        result.state.borrow_mut().com.payload = ComPayload::NativeStruct(value);
        result
      }
      dynwinrt::com::Value::Buffer(value) => {
        let result = Self::tracked_classic(dynwinrt::WinRTValue::Null);
        result.state.borrow_mut().com.payload = ComPayload::Buffer(value);
        result
      }
      value @ (dynwinrt::com::Value::Bstr(_)
      | dynwinrt::com::Value::NativeUnion(_)
      | dynwinrt::com::Value::Variant(_)
      | dynwinrt::com::Value::SafeArray(_)
      | dynwinrt::com::Value::PropVariant(_)
      | dynwinrt::com::Value::DispatchParams(_)
      | dynwinrt::com::Value::ExcepInfo(_)
      | dynwinrt::com::Value::StatStg(_)
      | dynwinrt::com::Value::FormatEtc(_)
      | dynwinrt::com::Value::StgMedium(_)
      | dynwinrt::com::Value::AudioFormat(_)) => {
        let result = Self::tracked_classic(dynwinrt::WinRTValue::Null);
        result.state.borrow_mut().com.payload = ComPayload::Automation(AutomationValue::new(value));
        result
      }
    };
    result.state.borrow_mut().com.inputs = inputs.contains_interfaces().then_some(inputs);
    result
  }

  pub(crate) fn check_com_input_state(&self) -> napi::Result<()> {
    self.check_com_input_state_opt(None)
  }

  pub(crate) fn check_com_input_state_opt(&self, env: Option<napi::Env>) -> napi::Result<()> {
    if self.released.get() {
      return Ok(());
    }
    let (inputs, binding, automation_error) = {
      let state = self.state.borrow();
      let inputs = state
        .com
        .inputs
        .as_ref()
        .map(com_input::InputBindings::copy_bookkeeping);
      let binding = state.com.apartment.clone();
      let automation_error = match &state.com.payload {
        ComPayload::Automation(automation) => automation.ensure_owner_thread().err(),
        _ => None,
      };
      (inputs, binding, automation_error)
    };
    if let Some(inputs) = inputs {
      inputs.ensure_idle_opt(env)?;
    }
    if let Some(binding) = binding {
      binding.ensure_idle_opt(env)?;
    }
    if let Some(error) = automation_error {
      return Err(error);
    }
    Ok(())
  }

  pub(crate) fn admit_com_input(&self) -> napi::Result<()> {
    self.admit_com_input_opt(None)
  }

  pub(crate) fn admit_com_input_in(&self, env: napi::Env) -> napi::Result<()> {
    self.admit_com_input_opt(Some(env))
  }

  pub(crate) fn admit_com_input_opt(&self, env: Option<napi::Env>) -> napi::Result<()> {
    self.check_com_input_state_opt(env)?;
    self.ensure_existing_com_apartment()?;
    if self.released.get() {
      return Ok(());
    }
    let (inputs_and_winrt, has_apartment) = {
      let _guard = self.acquire_borrow_guard()?;
      let (inputs, has_apartment) = {
        let state = self.state.borrow();
        (
          state
            .com
            .inputs
            .as_ref()
            .map(com_input::InputBindings::copy_bookkeeping),
          state.com.apartment.is_some(),
        )
      };
      let inputs_and_winrt = inputs.map(|inputs| {
        // Safety: `_guard` pins `state` immutably with `Ref` dropped before `WinRTValue::clone()`.
        let winrt = unsafe { (&*self.state.as_ptr()).winrt.clone() };
        (inputs, winrt)
      });
      (inputs_and_winrt, has_apartment)
    };
    if let Some((inputs, winrt)) = inputs_and_winrt {
      inputs.admit_winrt_opt(&winrt, env)?;
    }
    if has_apartment {
      self.ensure_tracked_com_idle_opt(env)?;
    }
    Ok(())
  }

  pub(crate) fn to_com_value(&self) -> napi::Result<dynwinrt::com::Value> {
    self.to_com_value_opt(None)
  }

  pub(crate) fn to_com_value_in(&self, env: napi::Env) -> napi::Result<dynwinrt::com::Value> {
    self.to_com_value_opt(Some(env))
  }

  fn to_com_value_opt(&self, env: Option<napi::Env>) -> napi::Result<dynwinrt::com::Value> {
    self.admit_com_input_opt(env)?;
    if self.released.get() {
      return Ok(dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::Null));
    }
    let _guard = self.acquire_borrow_guard()?;
    enum Kind {
      Automation,
      Buffer,
      NativeStruct,
      WinRt,
    }
    let kind = {
      let state = self.state.borrow();
      match &state.com.payload {
        ComPayload::Automation(value) => {
          value.ensure_owner_thread()?;
          Kind::Automation
        }
        ComPayload::Buffer(_) => Kind::Buffer,
        ComPayload::NativeStruct(_) => Kind::NativeStruct,
        ComPayload::None => Kind::WinRt,
      }
    };
    // Safety: `_guard` pins `state` immutably with `Ref` dropped before any
    // COM `AddRef`/`VariantCopy`/`SafeArrayCopy` inside payload cloning.
    let state_ref = unsafe { &*self.state.as_ptr() };
    match kind {
      Kind::Automation => match &state_ref.com.payload {
        ComPayload::Automation(value) => value.to_com_value(),
        _ => unreachable!("validated Automation payload"),
      },
      Kind::Buffer => match &state_ref.com.payload {
        ComPayload::Buffer(value) => Ok(dynwinrt::com::Value::Buffer(value.clone())),
        _ => unreachable!("validated Buffer payload"),
      },
      Kind::NativeStruct => match &state_ref.com.payload {
        ComPayload::NativeStruct(value) => Ok(dynwinrt::com::Value::NativeStruct(value.clone())),
        _ => unreachable!("validated NativeStruct payload"),
      },
      Kind::WinRt => Ok(dynwinrt::com::Value::WinRt(state_ref.winrt.clone())),
    }
  }
}

impl Drop for super::ValueOwner {
  fn drop(&mut self) {
    let state = self.state.get_mut();
    if state
      .com
      .inputs
      .as_ref()
      .is_some_and(|inputs| inputs.is_apartment_bound() && !inputs.is_owner())
      || state
        .com
        .apartment
        .as_ref()
        .is_some_and(|binding| binding.owner_thread != std::thread::current().id())
    {
      let value = mem::replace(&mut state.winrt, dynwinrt::WinRTValue::Null);
      mem::forget(value);
      mem::forget(mem::take(&mut state.com.subsystem));
      if let Some(binding) = state.com.apartment.take() {
        mem::forget(binding);
      }
      if let Some(value) = state.take_com_buffer_inner() {
        mem::forget(value);
      }
      if let Some(parent) = state.memory_buffer_parent.take() {
        mem::forget(parent);
      }
      return;
    }
    // After Application.Start returns, XAML has already torn down its thread
    // state. Leaking late projected COM references is safer than releasing
    // them into a destroyed DXamlCore; normal application teardown must call
    // release()/releaseProjected() before this process-exit fallback is needed.
    if winui_dispatcher_loop_exited() {
      state.com.pointer.provenance = PointerProvenance::None;
      let value = mem::replace(&mut state.winrt, dynwinrt::WinRTValue::Null);
      mem::forget(value);
      mem::forget(mem::take(&mut state.com.subsystem));
      if let Some(value) = state.take_com_buffer_inner() {
        mem::forget(value);
      }
      if let Some(value) = state.automation_mut_inner() {
        value.leak_for_shutdown();
      }
      if let Some(binding) = state.com.apartment.take() {
        mem::forget(binding);
      }
      if let Some(parent) = state.memory_buffer_parent.take() {
        mem::forget(parent);
      }
    } else if let (
      dynwinrt::WinRTValue::RawPtr(ptr),
      PointerProvenance::OwnedHandleOutput(cleanup),
    ) = (&state.winrt, state.com.pointer.provenance)
    {
      let ptr = *ptr;
      state.winrt = dynwinrt::WinRTValue::Null;
      state.com.pointer.provenance = PointerProvenance::None;
      if !ptr.is_null() {
        let _ = com::DynComOwnedHandle::cleanup_address(ptr.addr(), cleanup);
      }
    } else {
      state.take_raw_ptr_cleanup().run();
    }
  }
}

pub(crate) fn collect_invocation_leases(
  args: &[&DynWinRTValue],
) -> napi::Result<NativeInvocationLeases> {
  invocation_leases(args.iter().copied())
}

pub(crate) fn invocation_leases<'a>(
  args: impl Iterator<Item = &'a DynWinRTValue>,
) -> napi::Result<NativeInvocationLeases> {
  let mut raw_memory = Vec::new();
  let mut raw_com = Vec::new();
  for arg in args {
    arg.validate_call_storage()?;
    match arg.pointer_owner_lease_source() {
      Some(PointerOwnerLeaseSource::RawMemory(allocation)) => {
        raw_memory.push(allocation.acquire_invocation_lease()?);
      }
      Some(PointerOwnerLeaseSource::RawCom(reference)) => {
        raw_com.push(reference.acquire_invocation_lease()?);
      }
      None => {}
    }
  }
  Ok(NativeInvocationLeases {
    _raw_memory: raw_memory,
    _raw_com: raw_com,
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn winrt_scalar_construction_has_no_com_ownership_or_payload() {
    for native in [
      dynwinrt::WinRTValue::Null,
      dynwinrt::WinRTValue::Bool(true),
      dynwinrt::WinRTValue::U64(u64::MAX),
      dynwinrt::WinRTValue::HString("plain WinRT".into()),
    ] {
      let value = DynWinRTValue::new(native);
      assert!(!value.has_pointer_owner());
      assert!(!value.has_com_payload());
      assert!(value.input_bindings().is_none());
      assert!(value.com_binding().is_none());
      assert_eq!(value.pointer_provenance(), PointerProvenance::None);
    }
  }

  #[test]
  fn taking_a_buffer_payload_does_not_consume_its_independent_backing_owner() {
    let mut bytes = vec![1, 2, 3, 4].into_boxed_slice();
    let pointer = bytes.as_mut_ptr();
    let buffer =
      unsafe { dynwinrt::com::ComBufferValue::borrowed(pointer, bytes.len(), 1, true, true) }
        .unwrap();
    let mut value = DynWinRTValue::with_com_buffer(buffer, CallStorage::Bytes(bytes));
    assert!(!value.has_native_struct());
    assert!(!value.has_automation());
    assert!(value.take_com_buffer().is_some());
    assert!(value.take_com_buffer().is_none());
    assert!(value.has_pointer_owner());
    assert_eq!(value.pointer_provenance(), PointerProvenance::Borrowed);
    assert_eq!(
      unsafe { std::slice::from_raw_parts(pointer, 4) },
      [1, 2, 3, 4]
    );
    assert!(
      com::take_native_output_pointer(&mut value, PointerProvenance::ComOutput, "test")
        .unwrap_err()
        .reason
        .contains("owner-backed")
    );
    value.release().unwrap();
    assert!(!value.has_pointer_owner());
    assert_eq!(value.pointer_provenance(), PointerProvenance::None);
  }

  #[test]
  fn failed_payload_conversion_preserves_automation_until_explicit_release() {
    let mut value = DynWinRTValue::from_com_value(
      dynwinrt::com::Value::Bstr(dynwinrt::com::BstrValue::new("retained")),
      dynwinrt::com::PointerOutputKind::None,
    );
    assert!(value.take_com_buffer().is_none());
    assert!(value
      .take_automation_with(
        "Value is not a COM SAFEARRAY",
        AutomationValue::take_safe_array
      )
      .is_err());
    assert_eq!(value.to_string(), "retained");
    assert!(!value.is_null());
    value.release().unwrap();
    assert!(value.is_null());
    assert!(!value.has_com_payload());
  }

  #[test]
  fn error_projection_during_com_state_and_context_checks_drops_all_borrows() {
    use std::ffi::c_void;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use windows::core::{GUID, HRESULT};

    #[repr(C)]
    struct FailingIdentityVtbl {
      qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
      add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
      release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    #[repr(C)]
    struct FailingIdentityObj {
      vtbl: *const FailingIdentityVtbl,
      refs: AtomicU32,
    }

    unsafe extern "system" fn qi(
      _this: *mut c_void,
      _iid: *const GUID,
      out: *mut *mut c_void,
    ) -> HRESULT {
      *out = std::ptr::null_mut();
      HRESULT(0x80004002u32 as i32) // E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
      (*(this as *const FailingIdentityObj))
        .refs
        .fetch_add(1, Ordering::Relaxed)
        + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
      let prev = (*(this as *const FailingIdentityObj))
        .refs
        .fetch_sub(1, Ordering::Release);
      if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(Box::from_raw(this as *mut FailingIdentityObj));
      }
      prev - 1
    }

    static VTBL: FailingIdentityVtbl = FailingIdentityVtbl {
      qi,
      add_ref,
      release,
    };

    let make_failing_value = || {
      let raw = Box::into_raw(Box::new(FailingIdentityObj {
        vtbl: &VTBL,
        refs: AtomicU32::new(1),
      }));
      let unknown = unsafe { IUnknown::from_raw(raw.cast()) };
      let binding = ComApartmentBinding::for_object(&unknown);
      assert!(binding.identity_error.is_some());
      let value = DynWinRTValue::new(dynwinrt::WinRTValue::object(unknown));
      value.set_com_binding(Some(binding));
      value
    };

    // 1. check_com_input_state_opt via InputBindings StoredError::into_napi:
    // reentrant release() + inputs re-lock must neither panic with BorrowMutError nor deadlock.
    {
      let value = Rc::new(make_failing_value());
      let failed_inputs =
        com_input::InputBindings::capture(&dynwinrt::com::Value::WinRt(value.clone_winrt()));
      let inputs_for_hook = failed_inputs.copy_bookkeeping();
      value.set_input_bindings(Some(failed_inputs));
      let fired = Rc::new(AtomicUsize::new(0));
      let v_hook = value.clone();
      let f_hook = fired.clone();
      set_test_error_projection_hook(move || {
        f_hook.fetch_add(1, Ordering::SeqCst);
        v_hook.release().unwrap();
        // Verify InputBindings MutexGuard was dropped before error projection.
        assert!(inputs_for_hook.ensure_idle().is_err());
      });
      assert!(value.check_com_input_state().is_err());
      assert_eq!(fired.load(Ordering::SeqCst), 1);
      assert!(value.is_released());
    }

    // 2. check_com_input_state_opt via ComApartmentBinding::ensure_idle_opt (identity_error).
    {
      let value = Rc::new(make_failing_value());
      value.set_input_bindings(None);
      let fired = Rc::new(AtomicUsize::new(0));
      let v_hook = value.clone();
      let f_hook = fired.clone();
      set_test_error_projection_hook(move || {
        f_hook.fetch_add(1, Ordering::SeqCst);
        v_hook.release().unwrap();
      });
      assert!(value.check_com_input_state().is_err());
      assert_eq!(fired.load(Ordering::SeqCst), 1);
      assert!(value.is_released());
    }

    // 3. com_context_opt via ComApartmentBinding::ensure_identity_opt.
    {
      let value = Rc::new(make_failing_value());
      let fired = Rc::new(AtomicUsize::new(0));
      let v_hook = value.clone();
      let f_hook = fired.clone();
      set_test_error_projection_hook(move || {
        f_hook.fetch_add(1, Ordering::SeqCst);
        v_hook.release().unwrap();
      });
      assert!(value.com_context().is_err());
      assert_eq!(fired.load(Ordering::SeqCst), 1);
      assert!(value.is_released());
    }

    // 4. existing_com_context_opt via ComApartmentBinding::ensure_identity_opt.
    {
      let value = Rc::new(make_failing_value());
      let fired = Rc::new(AtomicUsize::new(0));
      let v_hook = value.clone();
      let f_hook = fired.clone();
      set_test_error_projection_hook(move || {
        f_hook.fetch_add(1, Ordering::SeqCst);
        v_hook.release().unwrap();
      });
      assert!(value.ensure_tracked_com_idle().is_err());
      assert_eq!(fired.load(Ordering::SeqCst), 1);
      assert!(value.is_released());
    }
  }
}
