// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::sync::Arc;

use dynwinrt::win32::descriptor::{
  self, AggregateDescriptor, AggregateKind, FieldDescriptor, FieldKind,
  FunctionSpec as CoreFunctionSpec, NestedAggregateLayout, ParameterSpec as CoreParameterSpec,
};
use dynwinrt::win32::enumeration;
use napi::bindgen_prelude::{BigInt, Buffer, Either, FromNapiValue, ToNapiValue, Unknown};
use napi::{Env, JsValue};
use napi_derive::napi;
#[cfg(test)]
use windows::Win32::Foundation::HANDLE;

use super::{com, win32_subsystem, DynWin32SubsystemContext, DynWinRTValue, WinGUID};
use crate::winrt_error::{throw_payload, WinRtErrorPayload};

#[path = "win32_bitmap.rs"]
mod bitmap;
#[path = "win32_boundary.rs"]
pub(super) mod boundary;
#[path = "win32_call_error.rs"]
mod call_error;
#[path = "win32_callback.rs"]
mod callback;
#[path = "win32_input.rs"]
mod input;
#[path = "win32_io.rs"]
mod io;
pub use io::DynWin32OverlappedOperation;
#[path = "win32_message_window.rs"]
mod message_window;
#[path = "win32_spec.rs"]
mod specification;
#[path = "win32_storage.rs"]
mod storage;

fn map_win32_error(error: dynwinrt::Error) -> napi::Error {
  napi::Error::from_reason(error.message())
}

pub(super) fn win32_error(env: Env) -> impl FnOnce(dynwinrt::Error) -> napi::Error {
  move |error| throw_payload(env, WinRtErrorPayload::win32(&error, error.message()))
}

fn throw_win32_windows(env: Env, error: windows::core::Error) -> napi::Error {
  let message = error.to_string();
  throw_payload(env, WinRtErrorPayload::win32(&error.into(), message))
}

#[napi(object)]
pub struct DynWin32MonitorSnapshot {
  pub monitor: BigInt,
  pub left: i32,
  pub top: i32,
  pub right: i32,
  pub bottom: i32,
}

fn window_snapshot(items: Vec<usize>) -> Vec<BigInt> {
  items
    .into_iter()
    .map(|hwnd| BigInt::from(hwnd as u64))
    .collect()
}

fn with_enum_handle<T>(
  env: Env,
  input: Option<Unknown>,
  cleanup: dynwinrt::win32::Cleanup,
  call: impl FnOnce(usize) -> dynwinrt::Result<T>,
) -> napi::Result<T> {
  use dynwinrt::win32::Value;
  let Some(input) = input else {
    return call(0).map_err(win32_error(env));
  };
  match handle_value(input, true)?.value {
    Value::Resource(resource) => {
      let lease = resource.lease(cleanup).map_err(win32_error(env))?;
      call(lease.raw())
    }
    Value::Handle(bits) => call(bits),
    Value::Null => call(0),
    _ => return Err(napi::Error::from_reason("Expected a Win32 handle")),
  }
  .map_err(win32_error(env))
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
  ComOutput(std::cell::RefCell<Option<Box<DynWinRTValue>>>),
  Native(Rc<RetainedNativePointer>),
  Aggregate(Rc<NativeAggregateStorage>),
  AggregateSubView {
    storage: Rc<NativeAggregateStorage>,
    base_offset: usize,
    byte_length: usize,
  },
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
      if value.is_released() {
        return Err(napi::Error::from_reason(
          "Win32 COM input has been released",
        ));
      }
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
    if matches!(self.value, dynwinrt::win32::Value::ComObject) {
      return Err(napi::Error::from_reason(
        "Use DynWin32.comObject() to query a Win32 COM input",
      ));
    }
    if let Some(Win32PointerOwner::Native(owner)) = &self.pointer_owner {
      owner.validate()?;
    }
    if let Some(Win32PointerOwner::Aggregate(owner)) = &self.pointer_owner {
      let _ = owner.byte_length;
    }
    if let Some(Win32PointerOwner::AggregateSubView {
      storage,
      base_offset,
      byte_length,
    }) = &self.pointer_owner
    {
      if base_offset
        .checked_add(*byte_length)
        .is_none_or(|end| end > storage.byte_length)
      {
        return Err(napi::Error::from_reason(
          "native aggregate sub-view exceeds backing storage",
        ));
      }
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
  synced_prepare_epoch: u64,
}

fn prune_output_field_owners(
  owners: &mut BTreeMap<usize, Rc<RetainedNativePointer>>,
  layout: &dynwinrt::win32::NativeAggregatePointerLayout,
) {
  let ptr_width = std::mem::size_of::<usize>();
  owners.retain(|&slot_offset, _| {
    !layout.fields().iter().any(|field| {
      slot_offset < field.offset + field.byte_len() && field.offset < slot_offset + ptr_width
    })
  });
}

impl NativeAggregateStorage {
  fn try_lock_state(&self) -> napi::Result<std::sync::MutexGuard<'_, NativeAggregateState>> {
    match self.state.try_lock() {
      Ok(guard) => Ok(guard),
      Err(std::sync::TryLockError::Poisoned(error)) => Ok(error.into_inner()),
      Err(std::sync::TryLockError::WouldBlock) => {
        Err(napi::Error::from_reason("native aggregate is busy"))
      }
    }
  }

  fn sync_prepared_owners(&self, state: &mut NativeAggregateState) {
    let current = self.backing.prepare_epoch();
    if state.synced_prepare_epoch != current {
      prune_output_field_owners(&mut state.owners, self.backing.layout());
      state.synced_prepare_epoch = current;
    }
  }

  fn from_descriptor(descriptor: &AggregateDescriptor, bytes: Option<&[u8]>) -> napi::Result<Self> {
    let backing = descriptor.create_buffer(bytes).map_err(map_win32_error)?;
    Ok(Self {
      state: std::sync::Mutex::new(NativeAggregateState {
        owners: BTreeMap::new(),
        synced_prepare_epoch: 0,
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
        synced_prepare_epoch: 0,
      }),
      backing,
      byte_length,
      contains_pointers,
    })
  }

  #[cfg(test)]
  fn bytes(&self) -> napi::Result<Vec<u8>> {
    if self.contains_pointers {
      return Err(napi::Error::from_reason(
        "raw bytes are unavailable for pointer-bearing native aggregates",
      ));
    }
    let _state = self.try_lock_state()?;
    self.backing.bytes().map_err(map_win32_error)
  }

  fn write_u16(
    &self,
    descriptor: &AggregateDescriptor,
    field: &str,
    value: u16,
  ) -> napi::Result<()> {
    let _state = self.try_lock_state()?;
    descriptor
      .write_u16(&self.backing, field, value)
      .map_err(map_win32_error)
  }

  fn write_i32(
    &self,
    descriptor: &AggregateDescriptor,
    field: &str,
    value: i32,
  ) -> napi::Result<()> {
    let _state = self.try_lock_state()?;
    descriptor
      .write_i32(&self.backing, field, value)
      .map_err(map_win32_error)
  }

  fn write_u32(
    &self,
    descriptor: &AggregateDescriptor,
    field: &str,
    value: u32,
  ) -> napi::Result<()> {
    let _state = self.try_lock_state()?;
    descriptor
      .write_u32(&self.backing, field, value)
      .map_err(map_win32_error)
  }

  fn write_borrowed_handle(
    &self,
    descriptor: &AggregateDescriptor,
    field: &str,
    bits: usize,
    owner: Option<Arc<dynwinrt::win32::OwnedResource>>,
  ) -> napi::Result<()> {
    let previous = {
      let _state = self.try_lock_state()?;
      descriptor
        .write_borrowed_handle(&self.backing, field, bits, owner)
        .map_err(map_win32_error)?
    };
    // Drop any displaced managed resource strictly after releasing `self.state`
    // so synchronous cleanup callbacks (e.g. HWND WM_DESTROY) cannot deadlock.
    drop(previous);
    Ok(())
  }

  fn write_counted_buffer(
    &self,
    descriptor: &AggregateDescriptor,
    pointer_field: &str,
    length_field: &str,
    bits: usize,
    length: u32,
    owner: Option<Rc<RetainedNativePointer>>,
  ) -> napi::Result<()> {
    let mut state = self.try_lock_state()?;
    self.sync_prepared_owners(&mut state);
    let (_, offset) = descriptor
      .write_counted_buffer_bits(&self.backing, pointer_field, length_field, bits, length)
      .map_err(map_win32_error)?;
    state.owners.remove(&offset);
    if let Some(owner) = owner {
      state.owners.insert(offset, owner);
    }
    Ok(())
  }

  fn write_bool32(
    &self,
    descriptor: &AggregateDescriptor,
    field: &str,
    value: bool,
  ) -> napi::Result<()> {
    let _state = self.try_lock_state()?;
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
    let mut state = self.try_lock_state()?;
    self.sync_prepared_owners(&mut state);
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
    let mut state = self.try_lock_state()?;
    self.sync_prepared_owners(&mut state);
    self.backing.write(offset, bytes).map_err(map_win32_error)?;
    state.owners.remove(&offset);
    if let Some(owner) = owner {
      state.owners.insert(offset, owner);
    }
    Ok(())
  }

  #[cfg(test)]
  fn read_field<const N: usize>(&self, offset: usize) -> napi::Result<[u8; N]> {
    let _state = self.try_lock_state()?;
    self.backing.read(offset).map_err(map_win32_error)
  }

  fn read_result_u32(&self, descriptor: &AggregateDescriptor, field: &str) -> napi::Result<u32> {
    let _state = self.try_lock_state()?;
    descriptor
      .read_result_u32(&self.backing, field)
      .map_err(map_win32_error)
  }

  fn take_result_resource(
    &self,
    descriptor: &AggregateDescriptor,
    field: &str,
    cleanup: &str,
  ) -> napi::Result<Option<Arc<dynwinrt::win32::OwnedResource>>> {
    let _state = self.try_lock_state()?;
    descriptor
      .take_result_resource(&self.backing, field, cleanup)
      .map_err(map_win32_error)
  }

  fn take_result_owned_bytes(
    &self,
    descriptor: &AggregateDescriptor,
    pointer_field: &str,
    length_field: &str,
    cleanup: &str,
  ) -> napi::Result<Option<Vec<u8>>> {
    let _state = self.try_lock_state()?;
    descriptor
      .take_result_owned_bytes(&self.backing, pointer_field, length_field, cleanup)
      .map_err(map_win32_error)
  }

  unsafe fn mark_call_result(&self, succeeded: bool) -> napi::Result<()> {
    let _state = self.try_lock_state()?;
    unsafe { self.backing.mark_legacy(succeeded) }.map_err(map_win32_error)
  }

  fn prepare_call(&self) -> napi::Result<()> {
    // Reject synchronous reentrancy before entering `backing.prepare()`, then
    // run `backing.prepare()` outside `self.state` and prune stale JS owners.
    drop(self.try_lock_state()?);
    let result = self.backing.prepare().map_err(map_win32_error);
    let mut state = self.try_lock_state()?;
    self.sync_prepared_owners(&mut state);
    result
  }

  #[cfg(test)]
  fn require_success(&self) -> napi::Result<()> {
    let _state = self.try_lock_state()?;
    self.backing.require_success().map_err(map_win32_error)
  }
}

enum StructView {
  Root(Arc<AggregateDescriptor>),
  Nested {
    name: Option<String>,
    layout: Arc<NestedAggregateLayout>,
    field_indices: Rc<HashMap<String, usize>>,
  },
}

impl StructView {
  fn nested(name: Option<String>, layout: Arc<NestedAggregateLayout>) -> Self {
    let field_indices = layout
      .fields
      .iter()
      .enumerate()
      .map(|(index, field)| (field.name.clone(), index))
      .collect::<HashMap<_, _>>();
    Self::Nested {
      name,
      layout,
      field_indices: Rc::new(field_indices),
    }
  }

  fn name(&self) -> &str {
    match self {
      Self::Root(descriptor) => descriptor.name(),
      Self::Nested { name, .. } => name.as_deref().unwrap_or("<anonymous>"),
    }
  }

  fn opt_name(&self) -> Option<&str> {
    match self {
      Self::Root(descriptor) => Some(descriptor.name()),
      Self::Nested { name, .. } => name.as_deref(),
    }
  }

  fn kind(&self) -> AggregateKind {
    match self {
      Self::Root(descriptor) => descriptor.kind(),
      Self::Nested { layout, .. } => layout.kind,
    }
  }

  fn size(&self) -> usize {
    match self {
      Self::Root(descriptor) => descriptor.size(),
      Self::Nested { layout, .. } => layout.size,
    }
  }

  fn alignment(&self) -> usize {
    match self {
      Self::Root(descriptor) => descriptor.alignment(),
      Self::Nested { layout, .. } => layout.alignment,
    }
  }

  fn contains_pointers(&self) -> bool {
    match self {
      Self::Root(descriptor) => descriptor.contains_pointers(),
      Self::Nested { layout, .. } => layout.contains_pointers,
    }
  }

  fn contains_union(&self) -> bool {
    match self {
      Self::Root(descriptor) => descriptor.contains_union(),
      Self::Nested { layout, .. } => layout.contains_union,
    }
  }

  fn fields(&self) -> &[FieldDescriptor] {
    match self {
      Self::Root(descriptor) => descriptor.fields(),
      Self::Nested { layout, .. } => &layout.fields,
    }
  }

  fn field_index(&self, name: &str) -> Option<usize> {
    match self {
      Self::Root(descriptor) => descriptor.field_index(name),
      Self::Nested { field_indices, .. } => field_indices.get(name).copied(),
    }
  }

  fn is_subview(&self) -> bool {
    matches!(self, Self::Nested { .. })
  }

  fn root_descriptor(&self) -> Option<&Arc<AggregateDescriptor>> {
    match self {
      Self::Root(descriptor) => Some(descriptor),
      Self::Nested { .. } => None,
    }
  }

  fn matches_descriptor(&self, expected_raw: &str) -> napi::Result<Arc<AggregateDescriptor>> {
    match self {
      Self::Root(descriptor) => {
        if descriptor.raw_descriptor() == expected_raw {
          Ok(Arc::clone(descriptor))
        } else {
          Err(napi::Error::from_reason("native aggregate type mismatch"))
        }
      }
      Self::Nested { name, layout, .. } => {
        let expected = AggregateDescriptor::cached(expected_raw).map_err(map_win32_error)?;
        if name.as_deref() == Some(expected.name())
          && layout.kind == expected.kind()
          && layout.size == expected.size()
          && layout.alignment == expected.alignment()
          && layout.contains_pointers == expected.contains_pointers()
          && layout.contains_union == expected.contains_union()
          && layout.fields.as_slice() == expected.fields()
          && expected.pointer_layout().fields().is_empty()
        {
          Ok(expected)
        } else {
          Err(napi::Error::from_reason("native aggregate type mismatch"))
        }
      }
    }
  }

  fn matches_nested_layout(
    &self,
    expected_name: Option<&str>,
    expected_layout: &NestedAggregateLayout,
  ) -> bool {
    if let Some(expected_name) = expected_name {
      if self.opt_name() != Some(expected_name) {
        return false;
      }
    }
    self.kind() == expected_layout.kind
      && self.size() == expected_layout.size
      && self.alignment() == expected_layout.alignment
      && self.contains_pointers() == expected_layout.contains_pointers
      && self.contains_union() == expected_layout.contains_union
      && self.fields() == expected_layout.fields.as_slice()
  }
}

pub struct DynWin32NativeStruct {
  view: StructView,
  storage: Rc<NativeAggregateStorage>,
  base_offset: usize,
}
boundary::carrier!(DynWin32NativeStruct, 2, "DynWin32NativeStruct");

impl DynWin32NativeStruct {
  fn from_root(descriptor: Arc<AggregateDescriptor>, storage: NativeAggregateStorage) -> Self {
    Self {
      view: StructView::Root(descriptor),
      storage: Rc::new(storage),
      base_offset: 0,
    }
  }

  fn subview(
    storage: Rc<NativeAggregateStorage>,
    name: Option<String>,
    layout: Arc<NestedAggregateLayout>,
    base_offset: usize,
  ) -> napi::Result<Self> {
    let end = base_offset
      .checked_add(layout.size)
      .ok_or_else(|| napi::Error::from_reason("native aggregate sub-view offset overflow"))?;
    if end > storage.byte_length {
      return Err(napi::Error::from_reason(
        "native aggregate sub-view exceeds backing storage",
      ));
    }
    Ok(Self {
      view: StructView::nested(name, layout),
      storage,
      base_offset,
    })
  }

  fn snapshot_bytes(&self) -> napi::Result<Vec<u8>> {
    if self.storage.contains_pointers || self.view.contains_pointers() {
      return Err(napi::Error::from_reason(
        "raw bytes are unavailable for pointer-bearing native aggregates",
      ));
    }
    let size = self.view.size();
    let end = self
      .base_offset
      .checked_add(size)
      .ok_or_else(|| napi::Error::from_reason("native aggregate byte range overflow"))?;
    if end > self.storage.byte_length {
      return Err(napi::Error::from_reason(
        "native aggregate view exceeds backing storage",
      ));
    }
    let _state = self.storage.try_lock_state()?;
    let lease = self.storage.backing.lease();
    let mut bytes = Vec::new();
    bytes
      .try_reserve_exact(size)
      .map_err(|_| napi::Error::from_reason("Unable to allocate native aggregate bytes"))?;
    let slice = unsafe {
      std::slice::from_raw_parts(lease.as_ptr().cast::<u8>().add(self.base_offset), size)
    };
    bytes.extend_from_slice(slice);
    Ok(bytes)
  }

  fn read_field_bytes(&self, field_offset: usize, byte_len: usize) -> napi::Result<Vec<u8>> {
    let local_end = field_offset
      .checked_add(byte_len)
      .ok_or_else(|| napi::Error::from_reason("native struct field offset overflow"))?;
    if local_end > self.view.size() {
      return Err(napi::Error::from_reason(
        "native struct field exceeds aggregate storage",
      ));
    }
    let abs_offset = self
      .base_offset
      .checked_add(field_offset)
      .ok_or_else(|| napi::Error::from_reason("native struct field offset overflow"))?;
    let abs_end = abs_offset
      .checked_add(byte_len)
      .ok_or_else(|| napi::Error::from_reason("native struct field end overflow"))?;
    if abs_end > self.storage.byte_length {
      return Err(napi::Error::from_reason(
        "native struct field exceeds backing storage",
      ));
    }
    let _state = self.storage.try_lock_state()?;
    let lease = self.storage.backing.lease();
    let mut out = Vec::new();
    out
      .try_reserve_exact(byte_len)
      .map_err(|_| napi::Error::from_reason("Unable to allocate native field bytes"))?;
    let slice =
      unsafe { std::slice::from_raw_parts(lease.as_ptr().cast::<u8>().add(abs_offset), byte_len) };
    out.extend_from_slice(slice);
    Ok(out)
  }

  fn write_field_bytes(&self, field_offset: usize, bytes: &[u8]) -> napi::Result<()> {
    let local_end = field_offset
      .checked_add(bytes.len())
      .ok_or_else(|| napi::Error::from_reason("native struct field offset overflow"))?;
    if local_end > self.view.size() {
      return Err(napi::Error::from_reason(
        "native struct field exceeds aggregate storage",
      ));
    }
    let abs_offset = self
      .base_offset
      .checked_add(field_offset)
      .ok_or_else(|| napi::Error::from_reason("native struct field offset overflow"))?;
    let _state = self.storage.try_lock_state()?;
    self
      .storage
      .backing
      .write(abs_offset, bytes)
      .map_err(map_win32_error)
  }

  fn resolve_field(&self, field: &Unknown<'_>) -> napi::Result<&FieldDescriptor> {
    let raw_env = field.value().env;
    let raw_val = field.value().value;
    let mut value_type = napi::sys::ValueType::napi_undefined;
    napi::check_status!(
      unsafe { napi::sys::napi_typeof(raw_env, raw_val, &mut value_type) },
      "Failed to inspect native struct field key"
    )?;
    if value_type == napi::sys::ValueType::napi_number {
      let mut num = 0.0;
      napi::check_status!(
        unsafe { napi::sys::napi_get_value_double(raw_env, raw_val, &mut num) },
        "Failed to read native struct field index"
      )?;
      let index = crate::js_numbers::unsigned_size_number(
        num,
        "Native struct field index must be a non-negative integer",
      )?;
      return self.view.fields().get(index).ok_or_else(|| {
        napi::Error::from_reason(format!(
          "Native struct `{}` field index {index} out of range (0..{})",
          self.view.name(),
          self.view.fields().len()
        ))
      });
    }
    if value_type == napi::sys::ValueType::napi_string {
      let name = unsafe { String::from_napi_value(raw_env, raw_val) }?;
      let index = self.view.field_index(&name).ok_or_else(|| {
        napi::Error::from_reason(format!(
          "Native struct `{}` has no field `{name}`",
          self.view.name()
        ))
      })?;
      return Ok(&self.view.fields()[index]);
    }
    Err(napi::Error::from_reason(
      "Native struct field key must be a non-negative integer index or field name string",
    ))
  }

  pub fn bytes(&self) -> napi::Result<Buffer> {
    Ok(Buffer::from(self.snapshot_bytes()?))
  }

  pub fn length(&self) -> u32 {
    self.view.size() as u32
  }

  pub fn alignment(&self) -> u32 {
    self.view.alignment() as u32
  }

  pub fn field_names(&self) -> Vec<String> {
    self
      .view
      .fields()
      .iter()
      .map(|field| field.name.clone())
      .collect()
  }

  pub fn get_field<'env>(
    &self,
    env: napi::Env,
    field: &Unknown<'_>,
  ) -> napi::Result<Unknown<'env>> {
    let spec = self.resolve_field(field)?;
    if let Some(result_index) = spec.result_field_index {
      if spec.kind == FieldKind::U32 && spec.count == 1 {
        let _state = self.storage.try_lock_state()?;
        return match self
          .storage
          .backing
          .field_value(result_index)
          .map_err(map_win32_error)?
        {
          dynwinrt::win32::Value::U32(value) => to_unknown(env, f64::from(value)),
          _ => Err(napi::Error::from_reason(
            "Native aggregate result field is not u32",
          )),
        };
      }
      return Err(napi::Error::from_reason(format!(
        "native output field `{}` cannot be read via generic POD field accessors",
        spec.name
      )));
    }
    validate_readable_pod_field(spec)?;
    let total_bytes = spec
      .element_size
      .checked_mul(spec.count)
      .ok_or_else(|| napi::Error::from_reason("native struct field size overflow"))?;
    let bytes = self.read_field_bytes(spec.offset, total_bytes)?;
    let abs_field_offset = self
      .base_offset
      .checked_add(spec.offset)
      .ok_or_else(|| napi::Error::from_reason("native struct field offset overflow"))?;
    if spec.count == 1 {
      return read_single_field_value(env, &self.storage, abs_field_offset, &spec.kind, &bytes);
    }
    let mut items = Vec::with_capacity(spec.count);
    for index in 0..spec.count {
      let start = index * spec.element_size;
      let end = start + spec.element_size;
      let elem_abs_offset = abs_field_offset
        .checked_add(start)
        .ok_or_else(|| napi::Error::from_reason("native struct array element offset overflow"))?;
      items.push(read_single_field_value(
        env,
        &self.storage,
        elem_abs_offset,
        &spec.kind,
        &bytes[start..end],
      )?);
    }
    create_js_array(env, items)
  }

  pub fn set_field(&self, field: &Unknown<'_>, input: &Unknown<'_>) -> napi::Result<()> {
    let spec = self.resolve_field(field)?;
    if spec.result_field_index.is_some() {
      return Err(napi::Error::from_reason(format!(
        "native output field `{}` cannot be overwritten via safe POD setters",
        spec.name
      )));
    }
    validate_writable_pod_field(spec)?;
    // Stage and validate all JS conversions before locking backing storage so
    // self-copies (outer.setField('inner', outer.inner)) never deadlock.
    let staged = stage_field_value(spec, input.value().env, input.value().value)?;
    self.write_field_bytes(spec.offset, &staged)
  }

  pub fn get_nested_view(&self, field: &Unknown<'_>) -> napi::Result<DynWin32NativeStruct> {
    let spec = self.resolve_field(field)?;
    if spec.count != 1 {
      return Err(napi::Error::from_reason(format!(
        "getNativeStructNestedView() requires a single nested struct/union field, got `{}`[{}]",
        spec.name, spec.count
      )));
    }
    let (nested_name, nested_layout) = match &spec.kind {
      FieldKind::Struct { name, layout } | FieldKind::Union { name, layout } => {
        (name.clone(), Arc::clone(layout))
      }
      _ => {
        return Err(napi::Error::from_reason(format!(
          "getNativeStructNestedView() requires a nested struct/union field, got `{}`",
          spec.name
        )));
      }
    };
    if nested_layout.contains_pointers {
      return Err(napi::Error::from_reason(format!(
        "nested native aggregate `{}` contains pointers and cannot be exposed as a POD sub-view",
        spec.name
      )));
    }
    let nested_offset = self
      .base_offset
      .checked_add(spec.offset)
      .ok_or_else(|| napi::Error::from_reason("nested native aggregate byte offset overflow"))?;
    Self::subview(
      Rc::clone(&self.storage),
      nested_name,
      nested_layout,
      nested_offset,
    )
  }

  pub fn read_utf16_field(&self, field: &Unknown<'_>) -> napi::Result<String> {
    let spec = self.resolve_field(field)?;
    if spec.kind != FieldKind::U16 || spec.count == 0 {
      return Err(napi::Error::from_reason(format!(
        "readNativeStructUtf16Field() requires a u16 field, got `{}`",
        spec.name
      )));
    }
    let byte_len = spec
      .count
      .checked_mul(2)
      .ok_or_else(|| napi::Error::from_reason("UTF-16 field size overflow"))?;
    let bytes = self.read_field_bytes(spec.offset, byte_len)?;
    let mut units = Vec::with_capacity(spec.count);
    for chunk in bytes.chunks_exact(2) {
      let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
      if unit == 0 {
        break;
      }
      units.push(unit);
    }
    String::from_utf16(&units)
      .map_err(|_| napi::Error::from_reason("UTF-16 field contains invalid surrogate data"))
  }

  pub fn write_utf16_field(&self, field: &Unknown<'_>, text: &str) -> napi::Result<()> {
    let spec = self.resolve_field(field)?;
    if spec.result_field_index.is_some() {
      return Err(napi::Error::from_reason(format!(
        "native output field `{}` cannot be overwritten",
        spec.name
      )));
    }
    if spec.kind != FieldKind::U16 || spec.count == 0 {
      return Err(napi::Error::from_reason(format!(
        "writeNativeStructUtf16Field() requires a u16 field, got `{}`",
        spec.name
      )));
    }
    if text.contains('\0') {
      return Err(napi::Error::from_reason(
        "writeNativeStructUtf16Field() text must not contain embedded NUL characters",
      ));
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() >= spec.count {
      return Err(napi::Error::from_reason(format!(
        "Text of {} UTF-16 code units does not fit in `{}`[{}] with NUL terminator",
        units.len(),
        spec.name,
        spec.count
      )));
    }
    let byte_len = spec
      .count
      .checked_mul(2)
      .ok_or_else(|| napi::Error::from_reason("UTF-16 field size overflow"))?;
    let mut staged = vec![0u8; byte_len];
    for (index, unit) in units.into_iter().enumerate() {
      staged[index * 2..index * 2 + 2].copy_from_slice(&unit.to_le_bytes());
    }
    self.write_field_bytes(spec.offset, &staged)
  }

  pub fn read_ansi_field(&self, field: &Unknown<'_>) -> napi::Result<String> {
    let spec = self.resolve_field(field)?;
    if !matches!(spec.kind, FieldKind::U8 | FieldKind::I8) || spec.count == 0 {
      return Err(napi::Error::from_reason(format!(
        "readNativeStructAnsiField() requires a u8/i8 field, got `{}`",
        spec.name
      )));
    }
    let bytes = self.read_field_bytes(spec.offset, spec.count)?;
    let end = bytes
      .iter()
      .position(|&byte| byte == 0)
      .unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end])
      .map(str::to_owned)
      .map_err(|_| napi::Error::from_reason("ANSI field does not contain valid UTF-8/ASCII"))
  }

  pub fn write_ansi_field(&self, field: &Unknown<'_>, text: &str) -> napi::Result<()> {
    let spec = self.resolve_field(field)?;
    if spec.result_field_index.is_some() {
      return Err(napi::Error::from_reason(format!(
        "native output field `{}` cannot be overwritten",
        spec.name
      )));
    }
    if !matches!(spec.kind, FieldKind::U8 | FieldKind::I8) || spec.count == 0 {
      return Err(napi::Error::from_reason(format!(
        "writeNativeStructAnsiField() requires a u8/i8 field, got `{}`",
        spec.name
      )));
    }
    if text.contains('\0') {
      return Err(napi::Error::from_reason(
        "writeNativeStructAnsiField() text must not contain embedded NUL characters",
      ));
    }
    if !text.is_ascii() {
      return Err(napi::Error::from_reason(
        "writeNativeStructAnsiField() accepts ASCII text only",
      ));
    }
    if text.len() >= spec.count {
      return Err(napi::Error::from_reason(format!(
        "Text of {} bytes does not fit in `{}`[{}] with NUL terminator",
        text.len(),
        spec.name,
        spec.count
      )));
    }
    let mut staged = vec![0u8; spec.count];
    staged[..text.len()].copy_from_slice(text.as_bytes());
    self.write_field_bytes(spec.offset, &staged)
  }

  pub fn clone_struct(
    &self,
    matched_descriptor: Option<Arc<AggregateDescriptor>>,
  ) -> napi::Result<DynWin32NativeStruct> {
    if self.storage.contains_pointers
      || self.view.contains_pointers()
      || !self.storage.backing.layout().fields().is_empty()
    {
      return Err(napi::Error::from_reason(
        "pointer-bearing or owned-output native aggregates cannot be cloned",
      ));
    }
    let bytes = self.snapshot_bytes()?;
    if let Some(descriptor) = matched_descriptor {
      let storage = NativeAggregateStorage::from_descriptor(&descriptor, Some(&bytes))?;
      return Ok(Self::from_root(descriptor, storage));
    }
    match &self.view {
      StructView::Root(descriptor) => {
        let storage = NativeAggregateStorage::from_descriptor(descriptor, Some(&bytes))?;
        Ok(Self::from_root(Arc::clone(descriptor), storage))
      }
      StructView::Nested {
        name,
        layout,
        field_indices,
      } => {
        let identity = name.clone().unwrap_or_else(|| "<anonymous>".to_owned());
        let pointer_layout = dynwinrt::win32::NativeAggregatePointerLayout::new(
          identity,
          layout.size,
          layout.alignment,
          Vec::new(),
        )
        .map_err(map_win32_error)?;
        let backing = dynwinrt::win32::NativeAggregateBuffer::new(pointer_layout, Some(&bytes))
          .map_err(map_win32_error)?;
        let storage = NativeAggregateStorage {
          state: std::sync::Mutex::new(NativeAggregateState {
            owners: BTreeMap::new(),
            synced_prepare_epoch: 0,
          }),
          backing,
          byte_length: layout.size,
          contains_pointers: false,
        };
        Ok(Self {
          view: StructView::Nested {
            name: name.clone(),
            layout: Arc::clone(layout),
            field_indices: Rc::clone(field_indices),
          },
          storage: Rc::new(storage),
          base_offset: 0,
        })
      }
    }
  }
}

pub struct DynWin32Resource(Arc<dynwinrt::win32::OwnedResource>);
boundary::carrier!(DynWin32Resource, 3, "DynWin32Resource");

fn with_clipboard_owner<T>(
  env: Env,
  owner: Option<Unknown>,
  call: impl FnOnce(Option<usize>) -> dynwinrt::Result<T>,
) -> napi::Result<T> {
  let Some(value) = owner else {
    return call(None).map_err(win32_error(env));
  };
  if let Ok(resource) =
    unsafe { <&DynWin32Resource>::from_napi_value(value.value().env, value.raw()) }
  {
    let lease = resource
      .0
      .lease(dynwinrt::win32::Cleanup::DestroyWindow)
      .map_err(win32_error(env))?;
    return call(Some(lease.raw())).map_err(win32_error(env));
  }
  call(Some(extract_handle_bits(&value, false)?)).map_err(win32_error(env))
}

#[napi]
pub fn win32_protect_data(
  data: Unknown,
  machine: bool,
  entropy: Option<Unknown>,
  description: Option<Unknown>,
) -> napi::Result<Buffer> {
  use dynwinrt::win32::DpapiScope;
  let scope = if machine {
    DpapiScope::LocalMachine
  } else {
    DpapiScope::CurrentUser
  };
  let description = description
    .map(|s| {
      String::from_utf16(&storage::utf16(s.value().env, s.raw())?)
        .map_err(|_| napi::Error::from_reason("Invalid UTF-16 DPAPI description"))
    })
    .transpose()?;
  with_dpapi_inputs(data, entropy, |bytes, salt| {
    dynwinrt::win32::protect_data(bytes, salt, description.as_deref(), scope)
  })
  .map(Buffer::from)
}

fn with_dpapi_inputs<T>(
  data: Unknown,
  entropy: Option<Unknown>,
  call: impl FnOnce(&[u8], Option<&[u8]>) -> dynwinrt::Result<T>,
) -> napi::Result<T> {
  // A protected blob can exceed the staging limit even when its plaintext does not.
  let view = |v: &Unknown| {
    storage::checked_byte_view(
      v.value().env,
      v.raw(),
      (u32::MAX as usize).min(isize::MAX as usize),
      "Invalid DPAPI byte length",
    )
  };
  let entropy = entropy.as_ref().map(view).transpose()?;
  let env = Env::from_raw(data.value().env);
  let data = view(&data)?;
  // Both non-shared views are rooted arguments; no JS runs during the synchronous call.
  unsafe { call(data.bytes(), entropy.as_ref().map(|v| v.bytes())) }.map_err(win32_error(env))
}

#[napi(object)]
pub struct DynWin32DpapiResult {
  pub data: Buffer,
  pub description: Option<String>,
}

#[napi]
pub fn win32_unprotect_data(
  data: Unknown,
  entropy: Option<Unknown>,
) -> napi::Result<DynWin32DpapiResult> {
  let result = with_dpapi_inputs(data, entropy, dynwinrt::win32::unprotect_data)?;
  Ok(DynWin32DpapiResult {
    data: result.data.into(),
    description: result.description,
  })
}

#[napi]
pub fn win32_read_clipboard_text(env: Env, owner: Option<Unknown>) -> napi::Result<Option<String>> {
  with_clipboard_owner(env, owner, dynwinrt::win32::read_clipboard_text)?
    .map(|units| {
      String::from_utf16(&units).map_err(|_| napi::Error::from_reason("Invalid clipboard UTF-16"))
    })
    .transpose()
}

#[napi]
pub fn win32_write_clipboard_text(
  env: Env,
  text: Unknown,
  owner: Option<Unknown>,
) -> napi::Result<()> {
  let units = storage::utf16(text.value().env, text.raw())?;
  with_clipboard_owner(env, owner, |hwnd| {
    dynwinrt::win32::write_clipboard_text(&units, hwnd)
  })
}

#[napi]
pub fn win32_clear_clipboard(env: Env, owner: Option<Unknown>) -> napi::Result<()> {
  with_clipboard_owner(env, owner, dynwinrt::win32::clear_clipboard)
}

#[napi]
pub fn win32_load_icon_from_file(
  #[napi(ts_arg_type = "string")] path: Unknown,
  width: f64,
  height: f64,
) -> napi::Result<DynWin32Resource> {
  check_integer(width, 0.0, i32::MAX as f64, "loadIconFromFile width")?;
  check_integer(height, 0.0, i32::MAX as f64, "loadIconFromFile height")?;
  let units = storage::utf16(path.value().env, path.raw())?;
  dynwinrt::win32::load_icon_from_file(&units, width as i32, height as i32)
    .map(DynWin32Resource)
    .map_err(win32_error(Env::from_raw(path.value().env)))
}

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

  pub fn close(&self) -> windows::core::Result<()> {
    self.0.close()
  }
}

pub struct DynWin32Function {
  plan: Arc<dynwinrt::win32::CallPlan>,
  inputs: Vec<Option<input::Slot>>,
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
      inputs: Vec::new(),
      return_type: None,
      has_return_aggregate: false,
      capture_last_error: false,
      return_delivery_guaranteed: false,
    }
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
    self.validate_direct_scalar_plan("invokeU32", &[Some(dynwinrt::win32::Type::U32)], "u32")?;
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
    self.validate_direct_scalar_plan("invokeI32", &[Some(dynwinrt::win32::Type::I32)], "i32")?;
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
      &[Some(dynwinrt::win32::Type::Bool32)],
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
    self.validate_direct_scalar_plan("invokeVoid", &[None], "void")?;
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
    let _subsystem_guard =
      win32_subsystem::call_guard(context, &subsystem).map_err(win32_error(env))?;
    self.invoke_impl(env, args)
  }
}

impl DynWin32Function {
  fn validate_direct_scalar_plan(
    &self,
    method: &str,
    expected_returns: &[Option<dynwinrt::win32::Type>],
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
    if self.has_return_aggregate || !expected_returns.contains(&self.return_type) {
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
    let mut result = self.invoke_core(env, args)?;
    let mut outputs = Vec::with_capacity(result.outputs.len());
    for index in 0..result.outputs.len() {
      let pointer_owner = if matches!(result.outputs[index], dynwinrt::win32::Value::ComObject) {
        let object = result.take_com_object(index).ok_or_else(|| {
          napi::Error::from_reason("Missing owned COM reference for Win32 output")
        })?;
        let managed = DynWinRTValue::classic(dynwinrt::WinRTValue::Object(object));
        managed.bind_current_com_apartment_in(env)?;
        Some(Win32PointerOwner::ComOutput(std::cell::RefCell::new(Some(
          Box::new(managed),
        ))))
      } else {
        None
      };
      outputs.push(DynWin32Value {
        value: std::mem::replace(
          &mut result.outputs[index],
          dynwinrt::win32::Value::Unavailable,
        ),
        pointer_owner,
      });
    }
    Ok(DynWin32CallResult {
      return_value: result.return_value.map(DynWin32Value::new),
      outputs: Some(outputs),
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
    if !self.plan.allows_subsystem_com_input(0)
      && com_inputs
        .iter()
        .any(|input| input.subsystem_retention().is_some())
    {
      return Err(napi::Error::from_reason(
        "Cannot pass a subsystem-dependent COM input to this Win32 export",
      ));
    }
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
        Some(Win32PointerOwner::Aggregate(owner))
        | Some(Win32PointerOwner::AggregateSubView { storage: owner, .. }) => Some(owner),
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
    let mut aggregate_guards = Vec::with_capacity(aggregates.len());
    for owner in &aggregates {
      aggregate_guards.push((*owner, owner.try_lock_state()?));
    }
    for (owner, state) in &mut aggregate_guards {
      owner.sync_prepared_owners(state);
      for retained in state.owners.values() {
        retained.validate()?;
      }
    }
    let mut leased_inputs = args
      .iter()
      .enumerate()
      .filter_map(
        |(index, value)| match (&value.value, &value.pointer_owner) {
          (dynwinrt::win32::Value::Aggregate { .. }, Some(Win32PointerOwner::Aggregate(owner))) => {
            Some((index, owner, 0usize, false))
          }
          (
            dynwinrt::win32::Value::Aggregate { .. },
            Some(Win32PointerOwner::AggregateSubView {
              storage,
              base_offset,
              ..
            }),
          ) => Some((index, storage, *base_offset, false)),
          (
            dynwinrt::win32::Value::Pointer(_),
            Some(Win32PointerOwner::AggregateSubView {
              storage,
              base_offset,
              ..
            }),
          ) => Some((index, storage, *base_offset, true)),
          _ => None,
        },
      )
      .collect::<Vec<_>>();
    leased_inputs.sort_by_key(|(_, owner, _, _)| Arc::as_ptr(&owner.backing) as usize);
    let mut leased_pointers = vec![None; args.len()];
    let mut _leased_guards = Vec::with_capacity(leased_inputs.len());
    for (index, owner, base_offset, writable) in leased_inputs {
      let mut lease = owner.backing.lease();
      let base_ptr = if writable {
        lease.as_mut_ptr().map_err(win32_error(env))?
      } else {
        lease.as_ptr().cast_mut()
      };
      let offset_ptr = unsafe { base_ptr.cast::<u8>().add(base_offset) }.cast();
      leased_pointers[index] = Some(offset_ptr);
      _leased_guards.push(lease);
    }
    let values = args
      .iter()
      .enumerate()
      .map(
        |(index, value)| match (&value.value, leased_pointers[index]) {
          (dynwinrt::win32::Value::Aggregate { layout, .. }, Some(pointer)) => {
            dynwinrt::win32::Value::Aggregate {
              layout: Arc::clone(layout),
              pointer,
            }
          }
          (dynwinrt::win32::Value::Pointer(_), Some(pointer)) => {
            dynwinrt::win32::Value::Pointer(pointer)
          }
          _ => value.value.clone(),
        },
      )
      .collect::<Vec<_>>();
    validate_inputs()?;
    let call_result = self.dispatch_plan(env, &values);
    drop(_leased_guards);
    // Prune any stale JS pointee owners overlapping output fields that were
    // zeroed/overwritten during native prepare() + dispatch so detaching a
    // previously-assigned input buffer never causes false validation failures.
    for (owner, state) in &mut aggregate_guards {
      owner.sync_prepared_owners(state);
    }
    call_result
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
    if self.plan.has_com_outputs() {
      let (mut kind, mut qualifier) = Default::default();
      unsafe { windows::Win32::System::Com::CoGetApartmentType(&mut kind, &mut qualifier) }
        .map_err(|e| {
          let message = e.message();
          throw_payload(env, WinRtErrorPayload::win32(&e.into(), message))
        })?;
    }
    match unsafe { self.plan.invoke(values) } {
      Ok(result) => Ok(result),
      Err(error) => Err(match failure {
        Some(failure) => failure.raise(error),
        None => throw_payload(
          env,
          WinRtErrorPayload::win32(
            error.source_error(),
            format!(
              "DynWin32Function {}!{}: {}",
              self.plan.dll(),
              self.plan.entry_point(),
              error.message()
            ),
          ),
        ),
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
  pub fn enum_windows(env: Env) -> napi::Result<Vec<BigInt>> {
    enumeration::windows()
      .map(window_snapshot)
      .map_err(win32_error(env))
  }

  #[napi]
  pub fn enum_child_windows(
    env: Env,
    #[napi(ts_arg_type = "bigint | number | DynWin32Resource<'HWND'> | null")] parent: Option<
      Unknown,
    >,
  ) -> napi::Result<Vec<BigInt>> {
    with_enum_handle(
      env,
      parent,
      dynwinrt::win32::Cleanup::DestroyWindow,
      enumeration::child_windows,
    )
    .map(window_snapshot)
  }

  #[napi]
  pub fn enum_thread_windows(env: Env, thread_id: f64) -> napi::Result<Vec<BigInt>> {
    enumeration::thread_windows(crate::js_numbers::js_u32(thread_id, "threadId")?)
      .map(window_snapshot)
      .map_err(win32_error(env))
  }

  #[napi]
  pub fn enum_display_monitors(
    env: Env,
    #[napi(ts_arg_type = "bigint | number | DynWin32Resource<'HDC'> | null")] hdc: Option<Unknown>,
    clip: Option<Vec<f64>>,
  ) -> napi::Result<Vec<DynWin32MonitorSnapshot>> {
    use crate::js_numbers::js_i32;
    use windows::Win32::Foundation::RECT;
    let clip = match clip.as_deref() {
      None => None,
      Some([left, top, right, bottom]) => Some(RECT {
        left: js_i32(*left, "left")?,
        top: js_i32(*top, "top")?,
        right: js_i32(*right, "right")?,
        bottom: js_i32(*bottom, "bottom")?,
      }),
      Some(_) => return Err(napi::Error::from_reason("Expected four RECT coordinates")),
    };
    Ok(
      with_enum_handle(env, hdc, dynwinrt::win32::Cleanup::DeleteDC, |bits| {
        enumeration::display_monitors(bits, clip)
      })?
      .into_iter()
      .map(|(handle, rect)| DynWin32MonitorSnapshot {
        monitor: BigInt::from(handle as u64),
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
      })
      .collect(),
    )
  }

  #[napi]
  pub fn initialize_winsock(env: Env) -> napi::Result<DynWin32SubsystemContext> {
    win32_subsystem::initialize("winsock").map_err(win32_error(env))
  }

  #[napi]
  pub fn initialize_gdi_plus(env: Env) -> napi::Result<DynWin32SubsystemContext> {
    win32_subsystem::initialize("gdiplus").map_err(win32_error(env))
  }

  #[napi]
  pub fn initialize_media_foundation(env: Env) -> napi::Result<DynWin32SubsystemContext> {
    win32_subsystem::initialize("mediaFoundation").map_err(win32_error(env))
  }

  /// Requires an installed, configured MAPI provider of the process architecture.
  /// The Windows system stub alone is insufficient and may display native UI.
  #[napi]
  pub fn initialize_mapi_utilities(env: Env) -> napi::Result<DynWin32SubsystemContext> {
    win32_subsystem::initialize("mapiUtilities").map_err(win32_error(env))
  }

  #[napi]
  pub fn require_subsystem(
    env: Env,
    context: &DynWin32SubsystemContext,
    #[napi(ts_arg_type = "string")] subsystem: specification::Name,
  ) -> napi::Result<()> {
    win32_subsystem::require(context, &subsystem).map_err(win32_error(env))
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
    env: Env,
    value: &DynWin32Resource,
    #[napi(ts_arg_type = "string")] cleanup: specification::Name,
  ) -> napi::Result<DynWin32Value> {
    let cleanup = descriptor::parse_cleanup(&cleanup).map_err(win32_error(env))?;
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
    allow_subsystem: Option<bool>,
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
      if !allow_subsystem.unwrap_or(false) && value.subsystem_retention().is_some() {
        return Err(napi::Error::from_reason(
          "A subsystem-dependent COM input requires a call-scoped Win32 borrow",
        ));
      }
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
  pub fn release_com_input(value: &DynWin32Value) -> napi::Result<()> {
    match (&value.value, &value.pointer_owner) {
      (dynwinrt::win32::Value::Null, _) => Ok(()),
      (_, Some(Win32PointerOwner::Native(owner))) => {
        let object = owner
          .com_value()
          .ok_or_else(|| napi::Error::from_reason("Expected a Win32 COM input"))?;
        object.ensure_not_actively_borrowed()?;
        object.release()
      }
      _ => Err(napi::Error::from_reason("Expected a Win32 COM input")),
    }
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
  pub fn begin_connect_named_pipe(
    env: Env,
    pipe: &DynWin32Resource,
  ) -> napi::Result<DynWin32OverlappedOperation> {
    io::prepare_connect_named_pipe(env, pipe)
  }

  #[napi]
  pub fn begin_read_directory_changes(
    directory: &DynWin32Resource,
    #[napi(ts_arg_type = "Buffer")] buffer: Unknown,
    watch_subtree: bool,
    notify_filter: f64,
  ) -> napi::Result<DynWin32OverlappedOperation> {
    let filter = crate::js_numbers::js_u32(notify_filter, "notifyFilter")?;
    io::prepare_read_directory_changes(directory, buffer, watch_subtree, filter)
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
    env: Env,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "Buffer | Uint8Array | null")] bytes: Option<Unknown>,
  ) -> napi::Result<DynWin32NativeStruct> {
    let parsed = AggregateDescriptor::cached(&descriptor).map_err(win32_error(env))?;
    let storage = NativeAggregateStorage::from_descriptor(
      &parsed,
      bytes
        .as_ref()
        .map(|bytes| storage::buffer_info(bytes.value().env, bytes.raw()))
        .transpose()?
        .as_ref()
        .map(|info| unsafe { info.bytes() }),
    )?;
    Ok(DynWin32NativeStruct::from_root(parsed, storage))
  }

  #[napi]
  pub fn assert_native_struct_layout(
    env: Env,
    #[napi(ts_arg_type = "DynWin32NativeStruct")] value: Unknown<'_>,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
  ) -> napi::Result<()> {
    let expected = AggregateDescriptor::cached(&descriptor).map_err(win32_error(env))?;
    let actual = unsafe { <&DynWin32NativeStruct>::from_napi_value(env.raw(), value.raw()) }
      .map_err(|_| {
        crate::winrt_error::throw_type_error(
          env,
          format!(
            "Expected a DynWin32NativeStruct for layout `{}`",
            expected.name()
          ),
        )
      })?;
    actual.view.matches_descriptor(&descriptor).map_err(|_| {
      crate::winrt_error::throw_type_error(
        env,
        format!(
          "Native struct layout mismatch: expected `{}`, received `{}`",
          expected.name(),
          actual.view.name()
        ),
      )
    })?;
    Ok(())
  }

  #[napi]
  pub fn get_native_struct_field<'env>(
    env: Env,
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
  ) -> napi::Result<Unknown<'env>> {
    value.view.matches_descriptor(&descriptor)?;
    value.get_field(env, &field)
  }

  #[napi]
  pub fn set_native_struct_field(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
    input: Unknown<'_>,
  ) -> napi::Result<()> {
    value.view.matches_descriptor(&descriptor)?;
    value.set_field(&field, &input)
  }

  #[napi]
  pub fn get_native_struct_nested_view(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
  ) -> napi::Result<DynWin32NativeStruct> {
    value.view.matches_descriptor(&descriptor)?;
    value.get_nested_view(&field)
  }

  #[napi]
  pub fn read_native_struct_utf16_field(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
  ) -> napi::Result<String> {
    value.view.matches_descriptor(&descriptor)?;
    value.read_utf16_field(&field)
  }

  #[napi]
  pub fn write_native_struct_utf16_field(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
    text: String,
  ) -> napi::Result<()> {
    value.view.matches_descriptor(&descriptor)?;
    value.write_utf16_field(&field, &text)
  }

  #[napi]
  pub fn read_native_struct_ansi_field(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
  ) -> napi::Result<String> {
    value.view.matches_descriptor(&descriptor)?;
    value.read_ansi_field(&field)
  }

  #[napi]
  pub fn write_native_struct_ansi_field(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
    text: String,
  ) -> napi::Result<()> {
    value.view.matches_descriptor(&descriptor)?;
    value.write_ansi_field(&field, &text)
  }

  #[napi]
  pub fn clone_native_struct(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
  ) -> napi::Result<DynWin32NativeStruct> {
    let matched = value.view.matches_descriptor(&descriptor)?;
    value.clone_struct(Some(matched))
  }

  #[napi]
  pub fn set_native_struct_u16(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "string")] field: specification::Name,
    input: f64,
  ) -> napi::Result<()> {
    check_integer(input, 0.0, u16::MAX as f64, "native u16 field")?;
    let root = validate_root_native_struct(value, &descriptor)?;
    value.storage.write_u16(root, &field, input as u16)
  }

  #[napi]
  pub fn set_native_struct_i32(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "string")] field: specification::Name,
    input: f64,
  ) -> napi::Result<()> {
    check_integer(input, i32::MIN as f64, i32::MAX as f64, "native i32 field")?;
    let root = validate_root_native_struct(value, &descriptor)?;
    value.storage.write_i32(root, &field, input as i32)
  }

  #[napi]
  pub fn set_native_struct_u32(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "string")] field: specification::Name,
    input: f64,
  ) -> napi::Result<()> {
    check_integer(input, 0.0, u32::MAX as f64, "native u32 field")?;
    let root = validate_root_native_struct(value, &descriptor)?;
    value.storage.write_u32(root, &field, input as u32)
  }

  #[napi]
  pub fn set_native_struct_handle(
    env: Env,
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "string")] field: specification::Name,
    #[napi(ts_arg_type = "bigint | number | DynWin32Resource | null | undefined")] input: Unknown,
    #[napi(ts_arg_type = "string | null | undefined")] expected_cleanup: Option<
      specification::Name,
    >,
    nullable: Option<bool>,
  ) -> napi::Result<()> {
    let root = validate_root_native_struct(value, &descriptor)?;
    let expected_cleanup = match expected_cleanup {
      Some(name) => descriptor::parse_cleanup(&name).map_err(win32_error(env))?,
      None => dynwinrt::win32::Cleanup::None,
    };
    let handle = handle_value(input, nullable.unwrap_or(true))?;
    match handle.value {
      dynwinrt::win32::Value::Null => value.storage.write_borrowed_handle(root, &field, 0, None),
      dynwinrt::win32::Value::Handle(bits) => value
        .storage
        .write_borrowed_handle(root, &field, bits, None),
      dynwinrt::win32::Value::Resource(resource) => {
        if expected_cleanup != dynwinrt::win32::Cleanup::None
          && resource.cleanup() != expected_cleanup
        {
          return Err(napi::Error::from_reason(
            "Managed Win32 resource cleanup does not match native struct handle field",
          ));
        }
        let Some(live) = resource.raw_value() else {
          return Err(napi::Error::from_reason(
            "Cannot store a closed flat Win32 resource in a native struct handle field",
          ));
        };
        value
          .storage
          .write_borrowed_handle(root, &field, live, Some(resource))
      }
      _ => Err(napi::Error::from_reason(
        "native struct handle field value is not a handle or managed resource",
      )),
    }
  }

  #[napi]
  pub fn set_native_struct_counted_buffer(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "string")] pointer_field: specification::Name,
    #[napi(ts_arg_type = "string")] length_field: specification::Name,
    #[napi(ts_arg_type = "Buffer | Uint8Array | null | undefined")] buffer: Unknown,
    nullable: Option<bool>,
  ) -> napi::Result<()> {
    let root = validate_root_native_struct(value, &descriptor)?;
    let nullable = nullable.unwrap_or(true);
    let env = buffer.value().env;
    let raw = buffer.raw();
    let mut value_type = napi::sys::ValueType::napi_undefined;
    unsafe { napi::sys::napi_typeof(env, raw, &mut value_type) };
    if matches!(
      value_type,
      napi::sys::ValueType::napi_null | napi::sys::ValueType::napi_undefined
    ) {
      if !nullable {
        return Err(napi::Error::from_reason(
          "non-nullable native struct counted buffer requires Buffer or Uint8Array storage",
        ));
      }
      return value
        .storage
        .write_counted_buffer(root, &pointer_field, &length_field, 0, 0, None);
    }
    let byte_length = storage::length(&buffer)?;
    let length_u32 = u32::try_from(byte_length).map_err(|_| {
      napi::Error::from_reason("native struct counted buffer length exceeds u32::MAX")
    })?;
    let pointer = pointer_value(storage::data_pointer(buffer, nullable)?)?;
    reject_required_null_pointer(&pointer, nullable)?;
    pointer.validate()?;
    let (bits, owner) = match (&pointer.value, &pointer.pointer_owner) {
      (dynwinrt::win32::Value::Pointer(ptr), Some(Win32PointerOwner::Native(owner)))
        if owner.has_storage() =>
      {
        (*ptr as usize, Some(Rc::clone(owner)))
      }
      (dynwinrt::win32::Value::Pointer(ptr), _) if ptr.is_null() && nullable => (0usize, None),
      _ => {
        return Err(napi::Error::from_reason(
          "native struct counted buffer requires retained Buffer or Uint8Array storage",
        ));
      }
    };
    value
      .storage
      .write_counted_buffer(root, &pointer_field, &length_field, bits, length_u32, owner)
  }

  #[napi]
  pub fn set_native_struct_bool32(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "string")] field: specification::Name,
    input: bool,
  ) -> napi::Result<()> {
    let root = validate_root_native_struct(value, &descriptor)?;
    value.storage.write_bool32(root, &field, input)
  }

  #[napi]
  pub fn set_native_struct_pointer(
    env: Env,
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "string")] field: specification::Name,
    pointer: &DynWin32Value,
  ) -> napi::Result<()> {
    let root = validate_root_native_struct(value, &descriptor)?;
    pointer.validate()?;
    let (index, meta) = root.pointer_field(&field).map_err(win32_error(env))?;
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
      .write_pointer_at(root, index, offset, bits, owner)
  }

  #[napi]
  pub fn get_native_struct_u32(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "string")] field: specification::Name,
  ) -> napi::Result<u32> {
    let root = validate_root_native_struct(value, &descriptor)?;
    value.storage.read_result_u32(root, &field)
  }

  #[napi]
  pub fn take_native_struct_resource(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "string")] field: specification::Name,
    #[napi(ts_arg_type = "string")] cleanup: specification::Name,
  ) -> napi::Result<Option<DynWin32Resource>> {
    let root = validate_root_native_struct(value, &descriptor)?;
    value
      .storage
      .take_result_resource(root, &field, &cleanup)
      .map(|resource| resource.map(DynWin32Resource))
  }

  #[napi]
  pub fn take_native_struct_bytes(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
    #[napi(ts_arg_type = "string")] pointer_field: specification::Name,
    #[napi(ts_arg_type = "string")] length_field: specification::Name,
    #[napi(ts_arg_type = "string")] cleanup: specification::Name,
  ) -> napi::Result<Option<Buffer>> {
    let root = validate_root_native_struct(value, &descriptor)?;
    value
      .storage
      .take_result_owned_bytes(root, &pointer_field, &length_field, &cleanup)
      .map(|bytes| bytes.map(Buffer::from))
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
    validate_root_native_struct(value, &descriptor)?;
    unsafe { value.storage.mark_call_result(succeeded) }
  }

  #[napi]
  pub fn prepare_native_struct_call(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
  ) -> napi::Result<()> {
    validate_root_native_struct(value, &descriptor)?;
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
    native_struct_pointer(value, &descriptor)
  }

  #[napi]
  pub fn native_struct_value(
    value: &DynWin32NativeStruct,
    #[napi(ts_arg_type = "string")] descriptor: specification::Descriptor,
  ) -> napi::Result<DynWin32Value> {
    native_struct_by_value(value, &descriptor)
  }

  #[napi]
  pub fn to_native_struct(
    env: Env,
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
    let parsed = AggregateDescriptor::cached(&descriptor).map_err(win32_error(env))?;
    let storage = NativeAggregateStorage::from_descriptor(&parsed, Some(bytes))?;
    Ok(DynWin32NativeStruct::from_root(parsed, storage))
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
  pub fn to_com_object(value: &DynWin32Value) -> napi::Result<Option<DynWinRTValue>> {
    match (&value.value, &value.pointer_owner) {
      (dynwinrt::win32::Value::Null, _) => Ok(None),
      (dynwinrt::win32::Value::ComObject, Some(Win32PointerOwner::ComOutput(slot))) => {
        let mut slot = slot.borrow_mut();
        let object = slot
          .as_ref()
          .ok_or_else(|| napi::Error::from_reason("Win32 COM output was already consumed"))?;
        object.ensure_com_apartment()?;
        Ok(slot.take().map(|object| *object))
      }
      _ => Err(napi::Error::from_reason(
        "Win32 value is not an owned COM output",
      )),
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
  pub fn to_string_value(value: &DynWin32Value) -> napi::Result<Option<String>> {
    match &value.value {
      dynwinrt::win32::Value::String(text) => Ok(Some(text.clone())),
      dynwinrt::win32::Value::Null
      | dynwinrt::win32::Value::Discarded
      | dynwinrt::win32::Value::Unavailable => Ok(None),
      _ => Err(napi::Error::from_reason("Win32 value is not a string")),
    }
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

fn validate_root_native_struct<'a>(
  value: &'a DynWin32NativeStruct,
  descriptor: &str,
) -> napi::Result<&'a Arc<AggregateDescriptor>> {
  let Some(root) = value.view.root_descriptor() else {
    return Err(napi::Error::from_reason(
      "native aggregate sub-views do not support root builder/result operations",
    ));
  };
  if root.raw_descriptor() != descriptor {
    return Err(napi::Error::from_reason("native aggregate type mismatch"));
  }
  Ok(root)
}

fn to_unknown<'env, T: ToNapiValue>(env: napi::Env, value: T) -> napi::Result<Unknown<'env>> {
  let raw = unsafe { T::to_napi_value(env.raw(), value) }?;
  Ok(unsafe { Unknown::from_raw_unchecked(env.raw(), raw) })
}

fn create_js_array<'env>(env: napi::Env, items: Vec<Unknown<'env>>) -> napi::Result<Unknown<'env>> {
  let mut raw_array = std::ptr::null_mut();
  napi::check_status!(
    unsafe { napi::sys::napi_create_array_with_length(env.raw(), items.len(), &mut raw_array) },
    "Failed to allocate JS array for native struct field"
  )?;
  for (index, item) in items.into_iter().enumerate() {
    napi::check_status!(
      unsafe { napi::sys::napi_set_element(env.raw(), raw_array, index as u32, item.raw()) },
      "Failed to populate JS array for native struct field"
    )?;
  }
  Ok(unsafe { Unknown::from_raw_unchecked(env.raw(), raw_array) })
}

fn validate_readable_pod_field(field: &FieldDescriptor) -> napi::Result<()> {
  match &field.kind {
    FieldKind::Pointer { .. } => Err(napi::Error::from_reason(format!(
      "pointer field `{}` cannot be read via safe POD field accessors",
      field.name
    ))),
    FieldKind::Handle { cleanup } if *cleanup != dynwinrt::win32::Cleanup::None => {
      Err(napi::Error::from_reason(format!(
        "owned handle field `{}` requires takeNativeStructResource()",
        field.name
      )))
    }
    FieldKind::Struct { layout, .. } | FieldKind::Union { layout, .. }
      if layout.contains_pointers =>
    {
      Err(napi::Error::from_reason(format!(
        "nested aggregate field `{}` contains pointers and cannot be read via POD accessors",
        field.name
      )))
    }
    _ => Ok(()),
  }
}

fn validate_writable_pod_field(field: &FieldDescriptor) -> napi::Result<()> {
  match &field.kind {
    FieldKind::Pointer { .. } => Err(napi::Error::from_reason(format!(
      "pointer field `{}` requires setNativeStructPointer() with retained storage",
      field.name
    ))),
    FieldKind::Handle { cleanup } if *cleanup != dynwinrt::win32::Cleanup::None => {
      Err(napi::Error::from_reason(format!(
        "owned handle field `{}` cannot be overwritten directly",
        field.name
      )))
    }
    FieldKind::Struct { layout, .. } | FieldKind::Union { layout, .. }
      if layout.contains_pointers =>
    {
      Err(napi::Error::from_reason(format!(
        "nested aggregate field `{}` contains pointers and cannot be written via POD accessors",
        field.name
      )))
    }
    _ => Ok(()),
  }
}

fn read_single_field_value<'env>(
  env: napi::Env,
  storage: &Rc<NativeAggregateStorage>,
  abs_offset: usize,
  kind: &FieldKind,
  slice: &[u8],
) -> napi::Result<Unknown<'env>> {
  match kind {
    FieldKind::I8 => to_unknown(env, f64::from(i8::from_le_bytes(slice.try_into().unwrap()))),
    FieldKind::U8 => to_unknown(env, f64::from(u8::from_le_bytes(slice.try_into().unwrap()))),
    FieldKind::I16 => to_unknown(
      env,
      f64::from(i16::from_le_bytes(slice.try_into().unwrap())),
    ),
    FieldKind::U16 => to_unknown(
      env,
      f64::from(u16::from_le_bytes(slice.try_into().unwrap())),
    ),
    FieldKind::I32 => to_unknown(
      env,
      f64::from(i32::from_le_bytes(slice.try_into().unwrap())),
    ),
    FieldKind::U32 => to_unknown(
      env,
      f64::from(u32::from_le_bytes(slice.try_into().unwrap())),
    ),
    FieldKind::I64 => to_unknown(
      env,
      BigInt::from(i64::from_le_bytes(slice.try_into().unwrap())),
    ),
    FieldKind::U64 => to_unknown(
      env,
      BigInt::from(u64::from_le_bytes(slice.try_into().unwrap())),
    ),
    FieldKind::Isize => to_unknown(
      env,
      BigInt::from(isize::from_le_bytes(slice.try_into().unwrap()) as i64),
    ),
    FieldKind::Usize => to_unknown(
      env,
      BigInt::from(usize::from_le_bytes(slice.try_into().unwrap()) as u64),
    ),
    FieldKind::F32 => to_unknown(
      env,
      f64::from(f32::from_le_bytes(slice.try_into().unwrap())),
    ),
    FieldKind::F64 => to_unknown(env, f64::from_le_bytes(slice.try_into().unwrap())),
    FieldKind::Guid => {
      let guid = unsafe { std::ptr::read_unaligned(slice.as_ptr().cast::<windows::core::GUID>()) };
      to_unknown(env, format!("{guid:?}"))
    }
    FieldKind::Handle { cleanup } if *cleanup == dynwinrt::win32::Cleanup::None => to_unknown(
      env,
      BigInt::from(usize::from_le_bytes(slice.try_into().unwrap()) as u64),
    ),
    FieldKind::Struct { name, layout } | FieldKind::Union { name, layout } => {
      let subview = DynWin32NativeStruct::subview(
        Rc::clone(storage),
        name.clone(),
        Arc::clone(layout),
        abs_offset,
      )?;
      to_unknown(env, subview)
    }
    FieldKind::Pointer { .. } | FieldKind::Handle { .. } => Err(napi::Error::from_reason(
      "native field is not readable via safe POD field accessors",
    )),
  }
}

fn extract_js_number(
  raw_env: napi::sys::napi_env,
  raw_val: napi::sys::napi_value,
  name: &str,
) -> napi::Result<f64> {
  let mut value_type = napi::sys::ValueType::napi_undefined;
  napi::check_status!(
    unsafe { napi::sys::napi_typeof(raw_env, raw_val, &mut value_type) },
    "Failed to inspect native field value type"
  )?;
  if value_type != napi::sys::ValueType::napi_number {
    return Err(napi::Error::from_reason(format!(
      "Native field `{name}` expects a number"
    )));
  }
  let mut num = 0.0;
  napi::check_status!(
    unsafe { napi::sys::napi_get_value_double(raw_env, raw_val, &mut num) },
    "Failed to read native numeric field value"
  )?;
  Ok(num)
}

fn extract_js_bigint_or_number(
  raw_env: napi::sys::napi_env,
  raw_val: napi::sys::napi_value,
  name: &str,
) -> napi::Result<Either<BigInt, f64>> {
  let mut value_type = napi::sys::ValueType::napi_undefined;
  napi::check_status!(
    unsafe { napi::sys::napi_typeof(raw_env, raw_val, &mut value_type) },
    "Failed to inspect native field value type"
  )?;
  match value_type {
    napi::sys::ValueType::napi_bigint => {
      let bi = unsafe { BigInt::from_napi_value(raw_env, raw_val) }?;
      Ok(Either::A(bi))
    }
    napi::sys::ValueType::napi_number => {
      let mut num = 0.0;
      napi::check_status!(
        unsafe { napi::sys::napi_get_value_double(raw_env, raw_val, &mut num) },
        "Failed to read native numeric field value"
      )?;
      Ok(Either::B(num))
    }
    _ => Err(napi::Error::from_reason(format!(
      "Native field `{name}` expects a bigint or safe integer number"
    ))),
  }
}

fn stage_single_field(
  kind: &FieldKind,
  raw_env: napi::sys::napi_env,
  raw_val: napi::sys::napi_value,
  name: &str,
  dst: &mut [u8],
) -> napi::Result<()> {
  match kind {
    FieldKind::I8 => {
      let value = crate::js_numbers::js_i8(extract_js_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&value.to_le_bytes());
    }
    FieldKind::U8 => {
      let mut value_type = napi::sys::ValueType::napi_undefined;
      napi::check_status!(
        unsafe { napi::sys::napi_typeof(raw_env, raw_val, &mut value_type) },
        "Failed to inspect native field value type"
      )?;
      let value = if value_type == napi::sys::ValueType::napi_boolean {
        let mut flag = false;
        napi::check_status!(
          unsafe { napi::sys::napi_get_value_bool(raw_env, raw_val, &mut flag) },
          "Failed to read native boolean field value"
        )?;
        u8::from(flag)
      } else {
        crate::js_numbers::js_u8(extract_js_number(raw_env, raw_val, name)?, name)?
      };
      dst.copy_from_slice(&value.to_le_bytes());
    }
    FieldKind::I16 => {
      let value = crate::js_numbers::js_i16(extract_js_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&value.to_le_bytes());
    }
    FieldKind::U16 => {
      let value = crate::js_numbers::js_u16(extract_js_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&value.to_le_bytes());
    }
    FieldKind::I32 => {
      let mut value_type = napi::sys::ValueType::napi_undefined;
      napi::check_status!(
        unsafe { napi::sys::napi_typeof(raw_env, raw_val, &mut value_type) },
        "Failed to inspect native field value type"
      )?;
      let value = if value_type == napi::sys::ValueType::napi_boolean {
        let mut flag = false;
        napi::check_status!(
          unsafe { napi::sys::napi_get_value_bool(raw_env, raw_val, &mut flag) },
          "Failed to read native BOOL field value"
        )?;
        i32::from(flag)
      } else {
        crate::js_numbers::js_i32(extract_js_number(raw_env, raw_val, name)?, name)?
      };
      dst.copy_from_slice(&value.to_le_bytes());
    }
    FieldKind::U32 => {
      let value = crate::js_numbers::js_u32(extract_js_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&value.to_le_bytes());
    }
    FieldKind::I64 => {
      let value =
        crate::js_numbers::js_i64(extract_js_bigint_or_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&value.to_le_bytes());
    }
    FieldKind::U64 => {
      let value =
        crate::js_numbers::js_u64(extract_js_bigint_or_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&value.to_le_bytes());
    }
    FieldKind::Isize => {
      let value =
        crate::js_numbers::js_i64(extract_js_bigint_or_number(raw_env, raw_val, name)?, name)?;
      let narrowed = isize::try_from(value).map_err(|_| {
        napi::Error::from_reason(format!(
          "Native field `{name}` value must fit in a pointer-sized signed integer"
        ))
      })?;
      dst.copy_from_slice(&narrowed.to_le_bytes());
    }
    FieldKind::Usize => {
      let value =
        crate::js_numbers::js_u64(extract_js_bigint_or_number(raw_env, raw_val, name)?, name)?;
      let narrowed = usize::try_from(value).map_err(|_| {
        napi::Error::from_reason(format!(
          "Native field `{name}` value must fit in a pointer-sized unsigned integer"
        ))
      })?;
      dst.copy_from_slice(&narrowed.to_le_bytes());
    }
    FieldKind::F32 => {
      let value = crate::js_numbers::js_f32(extract_js_number(raw_env, raw_val, name)?, name)?;
      dst.copy_from_slice(&value.to_le_bytes());
    }
    FieldKind::F64 => {
      let value = extract_js_number(raw_env, raw_val, name)?;
      dst.copy_from_slice(&value.to_le_bytes());
    }
    FieldKind::Guid => {
      let mut value_type = napi::sys::ValueType::napi_undefined;
      napi::check_status!(
        unsafe { napi::sys::napi_typeof(raw_env, raw_val, &mut value_type) },
        "Failed to inspect GUID field value"
      )?;
      let guid = if value_type == napi::sys::ValueType::napi_string {
        let text = unsafe { String::from_napi_value(raw_env, raw_val) }?;
        WinGUID::parse(text)?.0
      } else {
        unsafe { crate::native_class_ref::with_ref::<WinGUID, _>(raw_env, raw_val, |g| Ok(g.0)) }
          .map_err(|_| {
            napi::Error::from_reason(format!(
              "Native field `{name}` expects a GUID string or WinGuid"
            ))
          })?
      };
      unsafe {
        std::ptr::write_unaligned(dst.as_mut_ptr().cast::<windows::core::GUID>(), guid);
      }
    }
    FieldKind::Handle { cleanup } if *cleanup == dynwinrt::win32::Cleanup::None => {
      let unknown = unsafe { Unknown::from_raw_unchecked(raw_env, raw_val) };
      let bits = extract_handle_bits(&unknown, false)?;
      dst.copy_from_slice(&bits.to_le_bytes());
    }
    FieldKind::Struct {
      name: expected_name,
      layout: expected_layout,
    }
    | FieldKind::Union {
      name: expected_name,
      layout: expected_layout,
    } => {
      let nested =
        unsafe { <&DynWin32NativeStruct>::from_napi_value(raw_env, raw_val) }.map_err(|_| {
          napi::Error::from_reason(format!(
            "Native field `{name}` requires a DynWin32NativeStruct for `{}`",
            expected_name.as_deref().unwrap_or("<anonymous>")
          ))
        })?;
      if !nested
        .view
        .matches_nested_layout(expected_name.as_deref(), expected_layout)
      {
        return Err(napi::Error::from_reason(format!(
          "Nested native aggregate mismatch for `{name}`: expected `{}`, received `{}`",
          expected_name.as_deref().unwrap_or("<anonymous>"),
          nested.view.name()
        )));
      }
      let src = nested.snapshot_bytes()?;
      dst.copy_from_slice(&src);
    }
    FieldKind::Pointer { .. } | FieldKind::Handle { .. } => {
      return Err(napi::Error::from_reason(format!(
        "native field `{name}` is not writable via safe POD field accessors"
      )));
    }
  }
  Ok(())
}

fn stage_field_value(
  field: &FieldDescriptor,
  raw_env: napi::sys::napi_env,
  raw_val: napi::sys::napi_value,
) -> napi::Result<Vec<u8>> {
  let total_bytes = field
    .element_size
    .checked_mul(field.count)
    .ok_or_else(|| napi::Error::from_reason("Native struct field size overflow"))?;
  let mut staged = Vec::new();
  staged.try_reserve_exact(total_bytes).map_err(|_| {
    napi::Error::from_reason("Unable to allocate native struct field staging bytes")
  })?;
  staged.resize(total_bytes, 0);
  if field.count == 1 {
    stage_single_field(&field.kind, raw_env, raw_val, &field.name, &mut staged)?;
    return Ok(staged);
  }
  if field.kind == FieldKind::U8 && crate::js_storage::is_typed_array(raw_env, raw_val, None)? {
    let info = storage::buffer_info(raw_env, raw_val)?;
    if info.length != field.count {
      return Err(napi::Error::from_reason(format!(
        "Native field `{}` expects {} byte(s), received {}",
        field.name, field.count, info.length
      )));
    }
    if field.count > 0 {
      staged.copy_from_slice(unsafe { info.bytes() });
    }
    return Ok(staged);
  }
  let mut is_array = false;
  napi::check_status!(
    unsafe { napi::sys::napi_is_array(raw_env, raw_val, &mut is_array) },
    "Failed to inspect native array field value"
  )?;
  if !is_array {
    return Err(napi::Error::from_reason(format!(
      "Native field `{}` expects an Array of {} elements",
      field.name, field.count
    )));
  }
  let mut len = 0u32;
  napi::check_status!(
    unsafe { napi::sys::napi_get_array_length(raw_env, raw_val, &mut len) },
    "Failed to inspect native array field length"
  )?;
  if len as usize != field.count {
    return Err(napi::Error::from_reason(format!(
      "Native field `{}` expects {} elements, received {len}",
      field.name, field.count
    )));
  }
  for index in 0..field.count {
    let mut element = std::ptr::null_mut();
    napi::check_status!(
      unsafe { napi::sys::napi_get_element(raw_env, raw_val, index as u32, &mut element) },
      "Failed to read native array field element"
    )?;
    let start = index * field.element_size;
    let end = start + field.element_size;
    stage_single_field(
      &field.kind,
      raw_env,
      element,
      &field.name,
      &mut staged[start..end],
    )?;
  }
  Ok(staged)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ValidatedHandleInt {
  Signed(i64),
  Unsigned(u64),
}

impl ValidatedHandleInt {
  fn into_usize(self) -> usize {
    match self {
      Self::Signed(v) => v as isize as usize,
      Self::Unsigned(v) => v as usize,
    }
  }

  fn into_bigint(self) -> BigInt {
    match self {
      Self::Signed(v) => BigInt::from(v),
      Self::Unsigned(v) => BigInt::from(v),
    }
  }
}

/// Validates a JS BigInt `(sign_bit, words)` against a pointer width (`4` on
/// ia32, `8` on x64/arm64) by splitting strictly on sign:
/// - negative (`sign_bit && magnitude != 0`): must fit `isize::MIN..=-1`
/// - non-negative: must fit `0..=usize::MAX`
fn validate_handle_bigint_parts(
  sign_bit: bool,
  words: &[u64],
  ptr_bytes: usize,
  context: &str,
) -> napi::Result<ValidatedHandleInt> {
  let magnitude = match words {
    [] => 0u64,
    [low] => *low,
    _ => {
      return Err(napi::Error::from_reason(format!(
        "{context}: value does not fit this process pointer width"
      )));
    }
  };
  if !sign_bit || magnitude == 0 {
    let max_unsigned = if ptr_bytes == 4 {
      u64::from(u32::MAX)
    } else {
      u64::MAX
    };
    if magnitude > max_unsigned {
      return Err(napi::Error::from_reason(format!(
        "{context}: value does not fit this process pointer width"
      )));
    }
    return Ok(ValidatedHandleInt::Unsigned(magnitude));
  }
  let max_neg_magnitude = if ptr_bytes == 4 {
    1u64 << 31
  } else {
    1u64 << 63
  };
  if magnitude > max_neg_magnitude {
    return Err(napi::Error::from_reason(format!(
      "{context}: value does not fit this process pointer width"
    )));
  }
  let signed = if magnitude == (1u64 << 63) {
    i64::MIN
  } else {
    -(magnitude as i64)
  };
  Ok(ValidatedHandleInt::Signed(signed))
}

fn validate_handle_number_for_width(
  number: f64,
  ptr_bytes: usize,
  context: &str,
) -> napi::Result<ValidatedHandleInt> {
  if !number.is_finite() || number.fract() != 0.0 || number.abs() > 9_007_199_254_740_991.0 {
    return Err(napi::Error::from_reason(format!(
      "{context}: number must be a safe integer"
    )));
  }
  if number < 0.0 {
    let signed = number as i64;
    let min_signed = if ptr_bytes == 4 {
      i64::from(i32::MIN)
    } else {
      i64::MIN
    };
    if signed < min_signed {
      return Err(napi::Error::from_reason(format!(
        "{context}: value does not fit this process pointer width"
      )));
    }
    Ok(ValidatedHandleInt::Signed(signed))
  } else {
    let unsigned = number as u64;
    let max_unsigned = if ptr_bytes == 4 {
      u64::from(u32::MAX)
    } else {
      u64::MAX
    };
    if unsigned > max_unsigned {
      return Err(napi::Error::from_reason(format!(
        "{context}: value does not fit this process pointer width"
      )));
    }
    Ok(ValidatedHandleInt::Unsigned(unsigned))
  }
}

fn parse_js_handle_bigint(value: &Unknown<'_>, context: &str) -> napi::Result<ValidatedHandleInt> {
  let bi = unsafe { BigInt::from_napi_value(value.value().env, value.value().value) }?;
  validate_handle_bigint_parts(
    bi.sign_bit,
    &bi.words,
    std::mem::size_of::<usize>(),
    context,
  )
}

fn parse_js_handle_number(value: &Unknown<'_>, context: &str) -> napi::Result<ValidatedHandleInt> {
  let mut number = 0.0;
  napi::check_status!(
    unsafe {
      napi::sys::napi_get_value_double(value.value().env, value.value().value, &mut number)
    },
    "Failed to read numeric Win32 handle"
  )?;
  validate_handle_number_for_width(number, std::mem::size_of::<usize>(), context)
}

fn extract_handle_bits(value: &Unknown<'_>, allow_buffer: bool) -> napi::Result<usize> {
  use napi::sys;

  let env = value.value().env;
  let raw = value.value().value;
  if let Ok(resource) = unsafe { <&DynWin32Resource>::from_napi_value(env, raw) } {
    if resource.0.is_closed() {
      return Err(napi::Error::from_reason(
        "Cannot use a closed flat Win32 resource",
      ));
    }
    return Ok(resource.0.raw());
  }
  let mut value_type = sys::ValueType::napi_undefined;
  napi::check_status!(
    unsafe { sys::napi_typeof(env, raw, &mut value_type) },
    "Failed to inspect Win32 handle value"
  )?;
  if allow_buffer && crate::js_storage::is_typed_array(env, raw, None)? {
    let info = storage::buffer_info(env, raw)?;
    if info.length != std::mem::size_of::<usize>() {
      return Err(napi::Error::from_reason(format!(
        "asWin32Hwnd(): Buffer/Uint8Array must contain exactly {} pointer-width bytes, got {}",
        std::mem::size_of::<usize>(),
        info.length
      )));
    }
    let slice = unsafe { info.bytes() };
    return Ok(usize::from_le_bytes(slice.try_into().unwrap()));
  }
  let context = if allow_buffer {
    "asWin32Hwnd()"
  } else {
    "Win32 handle"
  };
  let validated = if value_type == sys::ValueType::napi_bigint {
    parse_js_handle_bigint(value, context)?
  } else if value_type == sys::ValueType::napi_number {
    parse_js_handle_number(value, context)?
  } else {
    return Err(napi::Error::from_reason(if allow_buffer {
      "asWin32Hwnd(): expected bigint, number, DynWin32Resource, Buffer, or Uint8Array"
    } else {
      "Win32 handle expects bigint, number, or DynWin32Resource"
    }));
  };
  Ok(validated.into_usize())
}

#[napi]
pub fn win32_native_struct_alignment(value: &DynWin32NativeStruct) -> u32 {
  value.alignment()
}

#[napi]
pub fn win32_native_struct_field_names(value: &DynWin32NativeStruct) -> Vec<String> {
  value.field_names()
}

#[napi]
pub fn win32_native_struct_get_field<'env>(
  env: Env,
  value: &DynWin32NativeStruct,
  #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
) -> napi::Result<Unknown<'env>> {
  value.get_field(env, &field)
}

#[napi]
pub fn win32_native_struct_set_field(
  value: &DynWin32NativeStruct,
  #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
  input: Unknown<'_>,
) -> napi::Result<()> {
  value.set_field(&field, &input)
}

#[napi]
pub fn win32_native_struct_get_nested_view(
  value: &DynWin32NativeStruct,
  #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
) -> napi::Result<DynWin32NativeStruct> {
  value.get_nested_view(&field)
}

#[napi]
pub fn win32_native_struct_read_utf16_field(
  value: &DynWin32NativeStruct,
  #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
) -> napi::Result<String> {
  value.read_utf16_field(&field)
}

#[napi]
pub fn win32_native_struct_write_utf16_field(
  value: &DynWin32NativeStruct,
  #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
  text: String,
) -> napi::Result<()> {
  value.write_utf16_field(&field, &text)
}

#[napi]
pub fn win32_native_struct_read_ansi_field(
  value: &DynWin32NativeStruct,
  #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
) -> napi::Result<String> {
  value.read_ansi_field(&field)
}

#[napi]
pub fn win32_native_struct_write_ansi_field(
  value: &DynWin32NativeStruct,
  #[napi(ts_arg_type = "number | string")] field: Unknown<'_>,
  text: String,
) -> napi::Result<()> {
  value.write_ansi_field(&field, &text)
}

#[napi]
pub fn win32_native_struct_clone(
  value: &DynWin32NativeStruct,
) -> napi::Result<DynWin32NativeStruct> {
  value.clone_struct(None)
}

#[napi]
pub fn win32_handle_bits(env: Env, value: Unknown<'_>, allow_buffer: bool) -> napi::Result<BigInt> {
  use napi::sys;

  let raw_env = value.value().env;
  let raw_val = value.value().value;
  let mut value_type = sys::ValueType::napi_undefined;
  napi::check_status!(
    unsafe { sys::napi_typeof(raw_env, raw_val, &mut value_type) },
    "Failed to inspect Win32 handle value"
  )?;
  if !allow_buffer {
    let validated = match value_type {
      sys::ValueType::napi_bigint => parse_js_handle_bigint(&value, "asWin32Handle()")?,
      sys::ValueType::napi_number => parse_js_handle_number(&value, "asWin32Handle()")?,
      _ => {
        return Err(crate::winrt_error::throw_type_error(
          env,
          "asWin32Handle(): expected bigint or number; Buffer/Uint8Array is only accepted for HWND via asWin32Hwnd()",
        ));
      }
    };
    return Ok(validated.into_bigint());
  }
  let bits = extract_handle_bits(&value, true)?;
  Ok(BigInt::from(bits as u64))
}

native_class! {
  pub struct DynWin32Unsafe;
}

#[napi]
impl DynWin32Unsafe {
  #[napi]
  pub fn bind(
    env: Env,
    #[napi(ts_arg_type = "DynWin32FunctionSpec")] spec: Unknown,
  ) -> napi::Result<DynWin32Function> {
    bind_function(env, specification::function_spec(spec)?)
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
    match (&value.value, &value.pointer_owner) {
      (
        dynwinrt::win32::Value::Pointer(_),
        Some(Win32PointerOwner::AggregateSubView {
          storage,
          base_offset,
          ..
        }),
      ) => {
        let _state = storage.try_lock_state()?;
        let lease = storage.backing.lease();
        let address = unsafe { lease.as_ptr().cast::<u8>().add(*base_offset) } as usize as u64;
        Ok(BigInt::from(address))
      }
      (
        dynwinrt::win32::Value::AggregatePointer(_),
        Some(Win32PointerOwner::Aggregate(storage)),
      ) => {
        let _state = storage.try_lock_state()?;
        Ok(BigInt::from(
          storage.backing.lease().as_ptr() as usize as u64
        ))
      }
      (dynwinrt::win32::Value::Pointer(pointer), _) => Ok(BigInt::from(*pointer as usize as u64)),
      (dynwinrt::win32::Value::AggregatePointer(buffer), _) => {
        Ok(BigInt::from(buffer.lease().as_ptr() as usize as u64))
      }
      (dynwinrt::win32::Value::Null, _) => Ok(BigInt::from(0u64)),
      _ => Err(napi::Error::from_reason(
        "DynWin32Unsafe.pointerAddress(): value is not a data pointer",
      )),
    }
  }
}

fn native_struct_pointer(
  value: &DynWin32NativeStruct,
  descriptor: &str,
) -> napi::Result<DynWin32Value> {
  let matched = value.view.matches_descriptor(descriptor).map_err(|_| {
    napi::Error::from_reason("DynWin32.nativeStruct(): native aggregate type mismatch")
  })?;
  if !value.view.is_subview() {
    return Ok(DynWin32Value {
      value: dynwinrt::win32::Value::AggregatePointer(Arc::clone(&value.storage.backing)),
      pointer_owner: Some(Win32PointerOwner::Aggregate(Rc::clone(&value.storage))),
    });
  }
  if value.storage.contains_pointers
    || value.view.contains_pointers()
    || !matched.pointer_layout().fields().is_empty()
  {
    return Err(napi::Error::from_reason(
      "DynWin32.nativeStruct(): pointer-bearing or owned-output sub-views are not supported",
    ));
  }
  Ok(DynWin32Value {
    // Resolved from an active writable `NativeAggregateLease` inside `invoke_validated`.
    value: dynwinrt::win32::Value::Pointer(std::ptr::null_mut()),
    pointer_owner: Some(Win32PointerOwner::AggregateSubView {
      storage: Rc::clone(&value.storage),
      base_offset: value.base_offset,
      byte_length: value.view.size(),
    }),
  })
}

fn native_struct_by_value(
  value: &DynWin32NativeStruct,
  descriptor: &str,
) -> napi::Result<DynWin32Value> {
  let matched = value.view.matches_descriptor(descriptor).map_err(|_| {
    napi::Error::from_reason("DynWin32.nativeStructValue(): native aggregate type mismatch")
  })?;
  let layout = matched.by_value_layout().map_err(map_win32_error)?;
  let pointer_owner = if value.view.is_subview() {
    Win32PointerOwner::AggregateSubView {
      storage: Rc::clone(&value.storage),
      base_offset: value.base_offset,
      byte_length: value.view.size(),
    }
  } else {
    Win32PointerOwner::Aggregate(Rc::clone(&value.storage))
  };
  Ok(DynWin32Value {
    value: dynwinrt::win32::Value::Aggregate {
      layout,
      // Resolved from an active `NativeAggregateLease` inside `invoke_validated`.
      pointer: std::ptr::null_mut(),
    },
    pointer_owner: Some(pointer_owner),
  })
}

fn bind_function(env: Env, spec: DynWin32FunctionSpec) -> napi::Result<DynWin32Function> {
  let parsed = descriptor::parse_function_spec(spec.into()).map_err(win32_error(env))?;
  let inputs = input::slots(&parsed);
  let return_type = parsed.plan_spec.return_type;
  let has_return_aggregate = parsed.plan_spec.return_aggregate.is_some();
  let capture_last_error = parsed.plan_spec.capture_last_error;
  let return_delivery_guaranteed = parsed.return_delivery_guaranteed;
  let plan = unsafe { parsed.bind() }.map_err(win32_error(env))?;
  Ok(DynWin32Function {
    plan,
    inputs,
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
  let validated = if value_type == sys::ValueType::napi_bigint {
    parse_js_handle_bigint(&value, "DynWin32.handle()")?
  } else if value_type == sys::ValueType::napi_number {
    parse_js_handle_number(&value, "DynWin32.handle()")?
  } else {
    return Err(napi::Error::from_reason(
      "DynWin32.handle(): expected bigint, number, or DynWin32Resource",
    ));
  };
  Ok(DynWin32Value::new(dynwinrt::win32::Value::Handle(
    validated.into_usize(),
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
    let null = DynWin32Value::new(dynwinrt::win32::Value::Null);
    assert!(DynWin32::to_com_object(&null).unwrap().is_none());
    let orphan = DynWin32Value::new(dynwinrt::win32::Value::ComObject);
    assert!(DynWin32::to_com_object(&orphan).is_err());
    assert!(DynWin32::to_bigint(&orphan).is_err());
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

  #[test]
  fn nested_subview_validates_nominal_layout_mutates_parent_and_clones_independently() {
    let point_json = r#"{"size":8,"alignment":4,"fields":[{"name":"x","offset":0,"count":1,"type":{"kind":"i32"}},{"name":"y","offset":4,"count":1,"type":{"kind":"i32"}}]}"#;
    let size_json = r#"{"size":8,"alignment":4,"fields":[{"name":"cx","offset":0,"count":1,"type":{"kind":"i32"}},{"name":"cy","offset":4,"count":1,"type":{"kind":"i32"}}]}"#;
    let outer_json = format!(
      r#"{{"size":16,"alignment":4,"fields":[{{"name":"tag","offset":0,"count":1,"type":{{"kind":"u32"}}}},{{"name":"pt","offset":4,"count":1,"type":{{"kind":"struct","name":"Tests.POINT","layout":{point_json}}}}},{{"name":"tail","offset":12,"count":1,"type":{{"kind":"u32"}}}}]}}"#
    );
    let point_desc = format!(
      r#"{{"name":"Tests.POINT","kind":"struct","outputFields":[],"x86":{point_json},"x64":{point_json},"arm64":{point_json}}}"#
    );
    let size_desc = format!(
      r#"{{"name":"Tests.SIZE","kind":"struct","outputFields":[],"x86":{size_json},"x64":{size_json},"arm64":{size_json}}}"#
    );
    let outer_desc = format!(
      r#"{{"name":"Tests.OUTER","kind":"struct","outputFields":[],"x86":{outer_json},"x64":{outer_json},"arm64":{outer_json}}}"#
    );

    let parsed_outer = AggregateDescriptor::cached(&outer_desc).unwrap();
    let storage = NativeAggregateStorage::from_descriptor(&parsed_outer, None).unwrap();
    let outer = DynWin32NativeStruct::from_root(Arc::clone(&parsed_outer), storage);

    let FieldKind::Struct { name, layout } = &parsed_outer.field("pt").unwrap().kind else {
      panic!("expected nested struct field");
    };
    let subview = DynWin32NativeStruct::subview(
      Rc::clone(&outer.storage),
      name.clone(),
      Arc::clone(layout),
      4,
    )
    .unwrap();

    // Nominal + structural matching accepts POINT and rejects SIZE and OUTER.
    assert!(subview.view.matches_descriptor(&point_desc).is_ok());
    assert!(subview.view.matches_descriptor(&size_desc).is_err());
    assert!(subview.view.matches_descriptor(&outer_desc).is_err());
    assert!(outer.view.matches_descriptor(&point_desc).is_err());

    // Writing through the sub-view mutates the parent's backing bytes in place.
    subview.write_field_bytes(0, &42i32.to_le_bytes()).unwrap();
    subview
      .write_field_bytes(4, &(-7i32).to_le_bytes())
      .unwrap();
    let parent_bytes = outer.snapshot_bytes().unwrap();
    assert_eq!(
      i32::from_le_bytes(parent_bytes[4..8].try_into().unwrap()),
      42
    );
    assert_eq!(
      i32::from_le_bytes(parent_bytes[8..12].try_into().unwrap()),
      -7
    );

    // Cloned sub-view detaches storage while retaining exact layout identity.
    let cloned = subview.clone_struct(None).unwrap();
    assert!(cloned.view.matches_descriptor(&point_desc).is_ok());
    cloned.write_field_bytes(0, &999i32.to_le_bytes()).unwrap();
    assert_eq!(
      i32::from_le_bytes(outer.read_field_bytes(4, 4).unwrap().try_into().unwrap()),
      42
    );
    assert_eq!(
      i32::from_le_bytes(cloned.read_field_bytes(0, 4).unwrap().try_into().unwrap()),
      999
    );
  }

  #[test]
  fn handle_bigint_and_number_validation_splits_cleanly_by_sign_for_32bit_and_64bit() {
    // 32-bit (ia32) unsigned non-negative values in 0x8000_0000..=u32::MAX must roundtrip cleanly.
    assert_eq!(
      validate_handle_number_for_width(0x8000_0000u32 as f64, 4, "test").unwrap(),
      ValidatedHandleInt::Unsigned(0x8000_0000)
    );
    assert_eq!(
      validate_handle_bigint_parts(false, &[0x8000_0000], 4, "test").unwrap(),
      ValidatedHandleInt::Unsigned(0x8000_0000)
    );
    assert_eq!(
      validate_handle_bigint_parts(false, &[u64::from(u32::MAX)], 4, "test").unwrap(),
      ValidatedHandleInt::Unsigned(u64::from(u32::MAX))
    );
    assert!(validate_handle_bigint_parts(false, &[u64::from(u32::MAX) + 1], 4, "test").is_err());
    assert!(validate_handle_number_for_width((u64::from(u32::MAX) + 1) as f64, 4, "test").is_err());

    // 32-bit signed negative handles (INVALID_HANDLE_VALUE = -1, HKEY_CLASSES_ROOT = i32::MIN).
    assert_eq!(
      validate_handle_bigint_parts(true, &[1], 4, "test").unwrap(),
      ValidatedHandleInt::Signed(-1)
    );
    assert_eq!(
      validate_handle_bigint_parts(true, &[1u64 << 31], 4, "test").unwrap(),
      ValidatedHandleInt::Signed(i64::from(i32::MIN))
    );
    assert!(validate_handle_bigint_parts(true, &[(1u64 << 31) + 1], 4, "test").is_err());

    // 64-bit unsigned full range 0..=u64::MAX and signed i64::MIN..=-1.
    assert_eq!(
      validate_handle_bigint_parts(false, &[], 8, "test").unwrap(),
      ValidatedHandleInt::Unsigned(0)
    );
    assert_eq!(
      validate_handle_bigint_parts(false, &[u64::MAX], 8, "test").unwrap(),
      ValidatedHandleInt::Unsigned(u64::MAX)
    );
    assert!(validate_handle_bigint_parts(false, &[0, 1], 8, "test").is_err());
    assert_eq!(
      validate_handle_bigint_parts(true, &[1], 8, "test").unwrap(),
      ValidatedHandleInt::Signed(-1)
    );
    assert_eq!(
      validate_handle_bigint_parts(true, &[1u64 << 63], 8, "test").unwrap(),
      ValidatedHandleInt::Signed(i64::MIN)
    );
    assert!(validate_handle_bigint_parts(true, &[(1u64 << 63) + 1], 8, "test").is_err());
    assert!(validate_handle_bigint_parts(true, &[0, 1], 8, "test").is_err());
  }

  #[test]
  fn native_aggregate_storage_fails_fast_on_reentrancy_and_drops_replaced_handles_outside_lock() {
    use core::ffi::c_void;
    use std::cell::{Cell, RefCell};
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::WindowsAndMessaging::{WM_DESTROY, WNDCLASSEXW};

    let ptr_size = std::mem::size_of::<usize>();
    let desc_json = format!(
      r#"{{"name":"Tests.JsReentry","kind":"struct","outputFields":[],"x86":{{"size":{s},"alignment":{a},"fields":[{{"name":"flag","offset":0,"count":1,"type":{{"kind":"u32"}}}},{{"name":"hwnd","offset":{a},"count":1,"type":{{"kind":"handle","cleanup":"none"}}}}]}},"x64":{{"size":{s},"alignment":{a},"fields":[{{"name":"flag","offset":0,"count":1,"type":{{"kind":"u32"}}}},{{"name":"hwnd","offset":{a},"count":1,"type":{{"kind":"handle","cleanup":"none"}}}}]}},"arm64":{{"size":{s},"alignment":{a},"fields":[{{"name":"flag","offset":0,"count":1,"type":{{"kind":"u32"}}}},{{"name":"hwnd","offset":{a},"count":1,"type":{{"kind":"handle","cleanup":"none"}}}}]}}}}"#,
      s = ptr_size * 2,
      a = ptr_size,
    );
    let descriptor = AggregateDescriptor::parse(&desc_json).unwrap();
    let storage = Rc::new(NativeAggregateStorage::from_descriptor(&descriptor, None).unwrap());
    let pod_desc_json = r#"{"name":"Tests.JsPodReentry","kind":"struct","outputFields":[],"x86":{"size":4,"alignment":4,"fields":[{"name":"flag","offset":0,"count":1,"type":{"kind":"u32"}}]},"x64":{"size":4,"alignment":4,"fields":[{"name":"flag","offset":0,"count":1,"type":{"kind":"u32"}}]},"arm64":{"size":4,"alignment":4,"fields":[{"name":"flag","offset":0,"count":1,"type":{"kind":"u32"}}]}}"#;
    let pod_descriptor = AggregateDescriptor::parse(pod_desc_json).unwrap();
    let pod_struct = DynWin32NativeStruct {
      view: StructView::Root(Arc::clone(&pod_descriptor)),
      storage: Rc::new(NativeAggregateStorage::from_descriptor(&pod_descriptor, None).unwrap()),
      base_offset: 0,
    };
    let out_desc_json = format!(
      r#"{{"name":"Tests.JsOutReentry","kind":"struct","outputFields":["flag","hOut","pbOut"],"x86":{{"size":{s},"alignment":{a},"fields":[{{"name":"flag","offset":0,"count":1,"type":{{"kind":"u32"}}}},{{"name":"hOut","offset":{a},"count":1,"type":{{"kind":"handle","cleanup":"closeHandle"}}}},{{"name":"pbOut","offset":{p2},"count":1,"type":{{"kind":"pointer","cleanup":"localFree"}}}}]}},"x64":{{"size":{s},"alignment":{a},"fields":[{{"name":"flag","offset":0,"count":1,"type":{{"kind":"u32"}}}},{{"name":"hOut","offset":{a},"count":1,"type":{{"kind":"handle","cleanup":"closeHandle"}}}},{{"name":"pbOut","offset":{p2},"count":1,"type":{{"kind":"pointer","cleanup":"localFree"}}}}]}},"arm64":{{"size":{s},"alignment":{a},"fields":[{{"name":"flag","offset":0,"count":1,"type":{{"kind":"u32"}}}},{{"name":"hOut","offset":{a},"count":1,"type":{{"kind":"handle","cleanup":"closeHandle"}}}},{{"name":"pbOut","offset":{p2},"count":1,"type":{{"kind":"pointer","cleanup":"localFree"}}}}]}}}}"#,
      s = ptr_size * 3,
      a = ptr_size,
      p2 = ptr_size * 2,
    );
    let out_descriptor = AggregateDescriptor::parse(&out_desc_json).unwrap();
    let out_storage =
      Rc::new(NativeAggregateStorage::from_descriptor(&out_descriptor, None).unwrap());

    // 1. Holding `state` causes ALL reentrant storage & POD accessors to fail fast with "native aggregate is busy".
    {
      let _held = storage.try_lock_state().unwrap();
      for err in [
        storage.try_lock_state().err().unwrap(),
        storage.write_u32(&descriptor, "flag", 1).unwrap_err(),
        storage
          .write_borrowed_handle(&descriptor, "hwnd", 0, None)
          .unwrap_err(),
        storage.prepare_call().unwrap_err(),
        storage.read_field::<4>(0).unwrap_err(),
      ] {
        assert!(
          err.reason.contains("native aggregate is busy"),
          "unexpected error: {}",
          err.reason
        );
      }
    }
    {
      let _held = pod_struct.storage.try_lock_state().unwrap();
      for err in [
        pod_struct.snapshot_bytes().unwrap_err(),
        pod_struct.read_field_bytes(0, 4).unwrap_err(),
        pod_struct
          .write_field_bytes(0, &1u32.to_le_bytes())
          .unwrap_err(),
        pod_struct
          .clone_struct(Some(Arc::clone(&pod_descriptor)))
          .err()
          .unwrap(),
        pod_struct.storage.bytes().unwrap_err(),
      ] {
        assert!(
          err.reason.contains("native aggregate is busy"),
          "unexpected POD error: {}",
          err.reason
        );
      }
    }
    {
      let _held = out_storage.try_lock_state().unwrap();
      for err in [
        out_storage
          .read_result_u32(&out_descriptor, "flag")
          .unwrap_err(),
        out_storage
          .take_result_resource(&out_descriptor, "hOut", "closeHandle")
          .unwrap_err(),
        out_storage
          .take_result_owned_bytes(&out_descriptor, "pbOut", "flag", "localFree")
          .unwrap_err(),
      ] {
        assert!(
          err.reason.contains("native aggregate is busy"),
          "unexpected output error: {}",
          err.reason
        );
      }
    }

    // 2. Replacing a sole-owner retained HWND via `write_borrowed_handle` drops the
    //    previous `OwnedResource` strictly AFTER releasing JS `self.state` (and `backing.state`).
    thread_local! {
      static ACTIVE_STORAGE: RefCell<Option<(Rc<NativeAggregateStorage>, Arc<AggregateDescriptor>)>> =
        const { RefCell::new(None) };
      static WM_DESTROY_RAN: Cell<bool> = const { Cell::new(false) };
    }

    unsafe extern "system" fn wnd_proc(
      hwnd: *mut c_void,
      msg: u32,
      wparam: usize,
      lparam: isize,
    ) -> isize {
      if msg == WM_DESTROY {
        ACTIVE_STORAGE.with(|slot| {
          if let Some((storage, descriptor)) = slot.borrow().as_ref() {
            // Must succeed without "native aggregate is busy" or deadlock!
            storage.write_u32(descriptor, "flag", 77).unwrap();
            WM_DESTROY_RAN.set(true);
          }
        });
      }
      let module = unsafe { dynwinrt::win32::module::SystemModule::cached("user32.dll") }.unwrap();
      let def_proc: unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize =
        unsafe { std::mem::transmute(module.export(c"DefWindowProcW").unwrap()) };
      unsafe { def_proc(hwnd, msg, wparam, lparam) }
    }

    let user32 = unsafe { dynwinrt::win32::module::SystemModule::cached("user32.dll") }.unwrap();
    type RegisterClassExWFn = unsafe extern "system" fn(*const WNDCLASSEXW) -> u16;
    type UnregisterClassWFn = unsafe extern "system" fn(*const u16, *mut c_void) -> i32;
    type CreateWindowExWFn = unsafe extern "system" fn(
      u32,
      *const u16,
      *const u16,
      u32,
      i32,
      i32,
      i32,
      i32,
      *mut c_void,
      *mut c_void,
      *mut c_void,
      *const c_void,
    ) -> *mut c_void;
    let register: RegisterClassExWFn =
      unsafe { std::mem::transmute(user32.export(c"RegisterClassExW").unwrap()) };
    let unregister: UnregisterClassWFn =
      unsafe { std::mem::transmute(user32.export(c"UnregisterClassW").unwrap()) };
    let create: CreateWindowExWFn =
      unsafe { std::mem::transmute(user32.export(c"CreateWindowExW").unwrap()) };

    let class_name: Vec<u16> = format!(
      "DynWinRtJsAggDrop_{}_{:?}",
      std::process::id(),
      std::thread::current().id()
    )
    .encode_utf16()
    .chain(Some(0))
    .collect();
    let wc = WNDCLASSEXW {
      cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
      lpfnWndProc: Some(unsafe { std::mem::transmute(wnd_proc as *const ()) }),
      lpszClassName: PCWSTR(class_name.as_ptr()),
      ..Default::default()
    };
    assert_ne!(unsafe { register(&wc) }, 0, "RegisterClassExW failed");

    let hwnd = unsafe {
      create(
        0,
        class_name.as_ptr(),
        w!("js-agg-drop").as_ptr(),
        0,
        0,
        0,
        0,
        0,
        (-3isize) as *mut c_void,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        std::ptr::null(),
      )
    };
    assert!(!hwnd.is_null());
    let resource = unsafe {
      dynwinrt::win32::OwnedResource::adopt(hwnd as usize, dynwinrt::win32::Cleanup::DestroyWindow)
    }
    .unwrap();
    WM_DESTROY_RAN.set(false);
    ACTIVE_STORAGE.with(|slot| {
      *slot.borrow_mut() = Some((Rc::clone(&storage), Arc::clone(&descriptor)));
    });

    storage
      .write_borrowed_handle(&descriptor, "hwnd", resource.raw(), Some(resource))
      .unwrap();
    storage
      .write_borrowed_handle(&descriptor, "hwnd", 0, None)
      .unwrap();

    ACTIVE_STORAGE.with(|slot| *slot.borrow_mut() = None);
    unsafe { unregister(class_name.as_ptr(), std::ptr::null_mut()) };
    assert!(WM_DESTROY_RAN.get(), "WM_DESTROY callback did not run");
    assert_eq!(u32::from_le_bytes(storage.read_field::<4>(0).unwrap()), 77);
  }

  #[test]
  fn pointer_address_accepts_native_struct_and_rejects_by_value_aggregate() {
    let inner_desc_json = r#"{"name":"Tests.Inner","kind":"struct","outputFields":[],"x86":{"size":4,"alignment":4,"fields":[{"name":"x","offset":0,"count":1,"type":{"kind":"i32"}}]},"x64":{"size":4,"alignment":4,"fields":[{"name":"x","offset":0,"count":1,"type":{"kind":"i32"}}]},"arm64":{"size":4,"alignment":4,"fields":[{"name":"x","offset":0,"count":1,"type":{"kind":"i32"}}]}}"#;
    let outer_desc_json = r#"{"name":"Tests.Outer","kind":"struct","outputFields":[],"x86":{"size":8,"alignment":4,"fields":[{"name":"pad","offset":0,"count":1,"type":{"kind":"u32"}},{"name":"inner","offset":4,"count":1,"type":{"kind":"struct","name":"Tests.Inner","layout":{"size":4,"alignment":4,"fields":[{"name":"x","offset":0,"count":1,"type":{"kind":"i32"}}]}}}] },"x64":{"size":8,"alignment":4,"fields":[{"name":"pad","offset":0,"count":1,"type":{"kind":"u32"}},{"name":"inner","offset":4,"count":1,"type":{"kind":"struct","name":"Tests.Inner","layout":{"size":4,"alignment":4,"fields":[{"name":"x","offset":0,"count":1,"type":{"kind":"i32"}}]}}}] },"arm64":{"size":8,"alignment":4,"fields":[{"name":"pad","offset":0,"count":1,"type":{"kind":"u32"}},{"name":"inner","offset":4,"count":1,"type":{"kind":"struct","name":"Tests.Inner","layout":{"size":4,"alignment":4,"fields":[{"name":"x","offset":0,"count":1,"type":{"kind":"i32"}}]}}}] }}"#;

    let outer_descriptor = AggregateDescriptor::parse(outer_desc_json).unwrap();
    let storage =
      Rc::new(NativeAggregateStorage::from_descriptor(&outer_descriptor, None).unwrap());
    let expected_root_addr = storage.backing.lease().as_ptr() as usize as u64;
    let root = DynWin32NativeStruct {
      view: StructView::Root(Arc::clone(&outer_descriptor)),
      storage: Rc::clone(&storage),
      base_offset: 0,
    };
    let inner_index = outer_descriptor.field_index("inner").unwrap();
    let inner_field = outer_descriptor.field_at(inner_index).unwrap();
    let FieldKind::Struct { name, layout } = &inner_field.kind else {
      panic!("expected nested struct field");
    };
    let subview = DynWin32NativeStruct::subview(
      Rc::clone(&storage),
      name.clone(),
      Arc::clone(layout),
      inner_field.offset,
    )
    .unwrap();

    // `nativeStruct` (AggregatePointer / AggregateSubView pointer) returns the backing address.
    let root_ptr = native_struct_pointer(&root, outer_desc_json).unwrap();
    let root_addr = DynWin32Unsafe::pointer_address(&root_ptr).unwrap();
    assert_eq!(root_addr.get_u64(), (false, expected_root_addr, true));

    let sub_ptr = native_struct_pointer(&subview, inner_desc_json).unwrap();
    let sub_addr = DynWin32Unsafe::pointer_address(&sub_ptr).unwrap();
    assert_eq!(sub_addr.get_u64(), (false, expected_root_addr + 4, true));

    // `nativeStructValue` (Value::Aggregate by-value) must reject as not a data pointer.
    let root_val = native_struct_by_value(&root, outer_desc_json).unwrap();
    let root_err = DynWin32Unsafe::pointer_address(&root_val).unwrap_err();
    assert!(
      root_err.reason.contains("value is not a data pointer"),
      "unexpected error: {}",
      root_err.reason
    );

    let sub_val = native_struct_by_value(&subview, inner_desc_json).unwrap();
    let sub_err = DynWin32Unsafe::pointer_address(&sub_val).unwrap_err();
    assert!(
      sub_err.reason.contains("value is not a data pointer"),
      "unexpected error: {}",
      sub_err.reason
    );
  }
}
