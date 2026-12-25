// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::{
  async_promise, com_input, js_numbers::*, js_storage, managed_tsfn, winrt_delegate_method,
  DynWinRTArray, DynWinRTStruct, DynWinRTType, WinGUID, TABLE,
};
use napi::{
  bindgen_prelude::{Array, BigInt, Either, FromNapiValue, PromiseRaw, Unknown},
  sys, Env, JsValue, ValueType,
};
use napi_derive::napi;
use windows::core::{IUnknown, Interface, HSTRING};

pub(crate) use crate::activation_factory::clear as clear_activation_factory_cache_for_current_thread;

#[path = "com_value.rs"]
pub(crate) mod com_value;

pub(crate) fn ensure_progress_type_supported(
  progress_type: &dynwinrt::TypeHandle,
) -> napi::Result<()> {
  match progress_type.kind() {
    dynwinrt::TypeKind::ArrayOfIUnknown
    | dynwinrt::TypeKind::Generic { .. }
    | dynwinrt::TypeKind::OutValue(_)
    | dynwinrt::TypeKind::Array(_) => Err(napi::Error::from_reason(format!(
      "onProgress: progress callbacks do not support {:?} values",
      progress_type.kind()
    ))),
    dynwinrt::TypeKind::Bool
    | dynwinrt::TypeKind::I8
    | dynwinrt::TypeKind::U8
    | dynwinrt::TypeKind::I16
    | dynwinrt::TypeKind::U16
    | dynwinrt::TypeKind::Char16
    | dynwinrt::TypeKind::I32
    | dynwinrt::TypeKind::U32
    | dynwinrt::TypeKind::I64
    | dynwinrt::TypeKind::U64
    | dynwinrt::TypeKind::F32
    | dynwinrt::TypeKind::F64
    | dynwinrt::TypeKind::Guid
    | dynwinrt::TypeKind::HString
    | dynwinrt::TypeKind::Object
    | dynwinrt::TypeKind::HResult
    | dynwinrt::TypeKind::Interface(_)
    | dynwinrt::TypeKind::Delegate(_)
    | dynwinrt::TypeKind::IAsyncAction
    | dynwinrt::TypeKind::IAsyncActionWithProgress(_)
    | dynwinrt::TypeKind::IAsyncOperation(_)
    | dynwinrt::TypeKind::IAsyncOperationWithProgress(_)
    | dynwinrt::TypeKind::RuntimeClass(_)
    | dynwinrt::TypeKind::Parameterized(_)
    | dynwinrt::TypeKind::Enum(_)
    | dynwinrt::TypeKind::Struct(_) => Ok(()),
  }
}

#[napi(object)]
pub struct DynWinRtCancelOptions {
  /// Detach the pending Promise immediately if the native operation ignores
  /// `IAsyncInfo::Cancel()`. Native completion is still tracked for apartment
  /// and lifetime-scope teardown checks.
  pub force: Option<bool>,
}

pub(crate) struct DynWinRTValueState {
  live: Option<crate::diagnostics::ValueGuards>,
  pub(crate) winrt: dynwinrt::WinRTValue,
  pub(crate) storage: Option<js_storage::CallStorage>,
  pub(crate) com: com_value::ComValueState,
  pub(crate) async_state: Option<std::sync::Arc<async_promise::SharedJsAsyncState>>,
  pub(crate) memory_buffer_parent: Option<std::sync::Arc<windows::core::Weak<IUnknown>>>,
}

native_class! {
  pub struct DynWinRTValue(pub(crate) crate::apartment_owners::Storage<ValueOwner>);
}

#[derive(Clone, Copy)]
enum ValueOrigin {
  WinRt,
  Classic,
}

pub struct ValueOwner {
  origin: ValueOrigin,
  pub(crate) state: std::cell::RefCell<DynWinRTValueState>,
  // Kept outside `RefCell` so reentrant `release()` while `active_borrows > 0`
  // marks logical release without ever calling `state.borrow_mut()`.
  pub(crate) released: std::cell::Cell<bool>,
  pub(crate) active_borrows: std::cell::Cell<u32>,
  pub(crate) deferred_release: std::cell::Cell<bool>,
}

impl std::ops::Deref for DynWinRTValue {
  type Target = ValueOwner;
  fn deref(&self) -> &ValueOwner {
    &self.0
  }
}

impl crate::apartment_owners::ApartmentOwner for ValueOwner {
  fn check(&self) -> napi::Result<()> {
    if self.active_borrows.get() != 0 || self.state.try_borrow_mut().is_err() {
      return Err(napi::Error::from_reason(
        "Cannot leave the WinRT apartment during an active native borrow",
      ));
    }
    self.state.borrow().ensure_existing_com_apartment()
  }

  fn release(&self) -> napi::Result<()> {
    self.release_value()?;
    // Explicit release keeps waitTerminal() available. At final apartment
    // teardown the completion state must not survive in the V8 wrapper.
    let state = self.state.borrow_mut().async_state.take();
    drop(state);
    Ok(())
  }
}

/// Pins `DynWinRTValue`'s `state` against physical mutation or drop while
/// `active_borrows > 0`, without holding a `RefCell` borrow across COM calls
/// (including `AddRef` and `QueryInterface`).
pub(crate) struct ActiveBorrowGuard<'a> {
  value: &'a DynWinRTValue,
}

impl Drop for ActiveBorrowGuard<'_> {
  #[inline]
  fn drop(&mut self) {
    let remaining = self.value.active_borrows.get() - 1;
    self.value.active_borrows.set(remaining);
    if remaining == 0 && self.value.deferred_release.replace(false) {
      self.value.finish_deferred_release();
    }
  }
}

/// Keeps a `DynWinRTValue`'s `WinRTValue::Object` alive across a native COM
/// call without COM `AddRef`/`Release`. If JS calls `release()` reentrantly
/// while this guard is active, logical release takes effect immediately and
/// physical `IUnknown::Release()` runs when the outermost guard drops.
pub(crate) struct ReceiverBorrowGuard<'a> {
  _guard: ActiveBorrowGuard<'a>,
  raw: *mut std::ffi::c_void,
}

impl ReceiverBorrowGuard<'_> {
  #[inline]
  pub(crate) fn as_raw(&self) -> *mut std::ffi::c_void {
    self.raw
  }
}

/// Pins a `DynWinRTValue`'s validated `WinRTValue` immutably across a native COM
/// call without COM `AddRef`/`Release` and without holding a `RefCell` borrow.
pub(crate) struct BorrowedWinRTValue<'a> {
  _guard: ActiveBorrowGuard<'a>,
  value: &'a dynwinrt::WinRTValue,
}

impl std::ops::Deref for BorrowedWinRTValue<'_> {
  type Target = dynwinrt::WinRTValue;

  #[inline]
  fn deref(&self) -> &Self::Target {
    self.value
  }
}

pub(crate) enum ObjectOrAsyncReceiver<'a> {
  Object(ReceiverBorrowGuard<'a>),
  Async(ReceiverBorrowGuard<'a>),
}

impl DynWinRTValue {
  #[inline]
  pub(crate) fn acquire_borrow_guard(&self) -> napi::Result<ActiveBorrowGuard<'_>> {
    let next = self
      .active_borrows
      .get()
      .checked_add(1)
      .ok_or_else(|| napi::Error::from_reason("Active receiver borrow count overflow"))?;
    self.active_borrows.set(next);
    Ok(ActiveBorrowGuard { value: self })
  }

  /// Borrow the WinRT carrier for pure-Rust inspection only (no COM calls, no
  /// `WinRTValue::clone()`, no `as_object()`). Callers needing an owned clone
  /// or `IUnknown` must use `clone_checked_winrt_value()` / `checked_as_object()`.
  pub(crate) fn checked_winrt_value(
    &self,
  ) -> napi::Result<std::cell::Ref<'_, dynwinrt::WinRTValue>> {
    if self.released.get() {
      return Err(napi::Error::from_reason(
        "Cannot use a released DynWinRtValue",
      ));
    }
    let state = self.state.borrow();
    state.ensure_existing_com_apartment()?;
    if state.has_com_payload() {
      return Err(napi::Error::from_reason(
        "Expected a WinRT value, not a Classic COM payload",
      ));
    }
    Ok(std::cell::Ref::map(state, |state| &state.winrt))
  }

  /// Clone the validated WinRT carrier without holding a `RefCell` borrow
  /// across COM `AddRef`/`QueryInterface` inside `WinRTValue::clone()`.
  #[inline]
  pub(crate) fn clone_checked_winrt_value(&self) -> napi::Result<dynwinrt::WinRTValue> {
    Ok(self.borrow_checked_winrt_value()?.clone())
  }

  /// Borrow the validated WinRT carrier across a native COM call without COM
  /// `AddRef`/`Release` and without holding a `RefCell` borrow across COM calls.
  #[inline]
  pub(crate) fn borrow_checked_winrt_value(&self) -> napi::Result<BorrowedWinRTValue<'_>> {
    let guard = self.acquire_borrow_guard()?;
    drop(self.checked_winrt_value()?);
    // Safety: `guard` holds `active_borrows > 0`, during which no code path
    // calls `state.borrow_mut()` or mutates/drops `state.winrt`.
    let value = unsafe { &(&*self.state.as_ptr()).winrt };
    Ok(BorrowedWinRTValue {
      _guard: guard,
      value,
    })
  }

  /// Extract a COM `IUnknown` (via `AddRef` for `Object` or `QI` for `Async`)
  /// without holding a `RefCell` borrow across the COM call.
  #[inline]
  pub(crate) fn checked_as_object(&self) -> napi::Result<Option<IUnknown>> {
    Ok(self.borrow_checked_winrt_value()?.as_object())
  }

  /// Extract a cloned `IUnknown` from a `WinRTValue::Object` only, without
  /// holding a `RefCell` borrow across `AddRef`.
  pub(crate) fn checked_object_only(&self, error: &str) -> napi::Result<IUnknown> {
    if self.released.get() {
      return Err(napi::Error::from_reason(error));
    }
    let _guard = self.acquire_borrow_guard()?;
    {
      let state = self.state.borrow();
      state.ensure_existing_com_apartment()?;
      if state.has_com_payload() {
        return Err(napi::Error::from_reason(
          "Expected a WinRT value, not a Classic COM payload",
        ));
      }
      if !matches!(&state.winrt, dynwinrt::WinRTValue::Object(_)) {
        return Err(napi::Error::from_reason(error));
      }
    }
    // Safety: `_guard` pins `state` immutably with zero `borrow_mut()`.
    let object = match unsafe { &(&*self.state.as_ptr()).winrt } {
      dynwinrt::WinRTValue::Object(object) => object.as_unknown().clone(),
      _ => unreachable!("validated Object variant"),
    };
    Ok(object)
  }

  /// Extract a cloned `AsyncInfo` without holding a `RefCell` borrow across `AddRef`.
  pub(crate) fn checked_async_info(&self, error: &str) -> napi::Result<dynwinrt::AsyncInfo> {
    if self.released.get() {
      return Err(napi::Error::from_reason(error));
    }
    let _guard = self.acquire_borrow_guard()?;
    {
      let state = self.state.borrow();
      state.ensure_existing_com_apartment()?;
      if state.has_com_payload() {
        return Err(napi::Error::from_reason(
          "Expected a WinRT value, not a Classic COM payload",
        ));
      }
      if !matches!(&state.winrt, dynwinrt::WinRTValue::Async(_)) {
        return Err(napi::Error::from_reason(error));
      }
    }
    let info = match unsafe { &(&*self.state.as_ptr()).winrt } {
      dynwinrt::WinRTValue::Async(info) => info.clone(),
      _ => unreachable!("validated Async variant"),
    };
    Ok(info)
  }

  /// Extract an optional cloned `AsyncInfo` (`Ok(None)` when released or non-Async)
  /// without holding a `RefCell` borrow across `AddRef`.
  pub(crate) fn checked_async_info_opt(&self) -> napi::Result<Option<dynwinrt::AsyncInfo>> {
    if self.released.get() {
      return Ok(None);
    }
    let _guard = self.acquire_borrow_guard()?;
    let is_async = {
      let state = self.state.borrow();
      state.ensure_existing_com_apartment()?;
      if state.has_com_payload() {
        return Err(napi::Error::from_reason(
          "Expected a WinRT value, not a Classic COM payload",
        ));
      }
      matches!(&state.winrt, dynwinrt::WinRTValue::Async(_))
    };
    if !is_async {
      return Ok(None);
    }
    let info = match unsafe { &(&*self.state.as_ptr()).winrt } {
      dynwinrt::WinRTValue::Async(info) => info.clone(),
      _ => unreachable!("validated Async variant"),
    };
    Ok(Some(info))
  }

  /// Extract a cloned `ArrayData` without holding a `RefCell` borrow across COM `AddRef`.
  pub(crate) fn checked_array_data(&self) -> napi::Result<dynwinrt::ArrayData> {
    if self.released.get() {
      return Err(napi::Error::from_reason("Value is not an Array"));
    }
    let _guard = self.acquire_borrow_guard()?;
    {
      let state = self.state.borrow();
      state.ensure_existing_com_apartment()?;
      if state.has_com_payload() {
        return Err(napi::Error::from_reason(
          "Expected a WinRT value, not a Classic COM payload",
        ));
      }
      if !matches!(&state.winrt, dynwinrt::WinRTValue::Array(_)) {
        return Err(napi::Error::from_reason("Value is not an Array"));
      }
    }
    let data = match unsafe { &(&*self.state.as_ptr()).winrt } {
      dynwinrt::WinRTValue::Array(data) => data.clone(),
      _ => unreachable!("validated Array variant"),
    };
    Ok(data)
  }

  pub(crate) fn checked_struct_data_with_bindings(
    &self,
    expected_type: Option<&DynWinRTType>,
  ) -> napi::Result<crate::winrt_struct::PackedStruct> {
    let value = self.borrow_checked_winrt_value()?;
    let dynwinrt::WinRTValue::Struct(data) = &*value else {
      return Err(napi::Error::from_reason("Value is not a Struct"));
    };
    crate::winrt_struct::check_struct_type(data, expected_type.map(|typ| &typ.0))?;
    // AddRef during clone can logically release the source and hide its bindings.
    let inputs = self.copy_input_bindings();
    Ok(crate::winrt_struct::PackedStruct {
      data: data.clone(),
      inputs,
    })
  }

  /// Borrow a non-null `WinRTValue::Object` raw pointer with zero COM
  /// `AddRef`/`Release`, pinning physical lifetime across reentrant `release()`.
  #[inline]
  pub(crate) fn borrow_object_raw(&self, error: &str) -> napi::Result<ReceiverBorrowGuard<'_>> {
    if self.released.get() {
      return Err(napi::Error::from_reason(error));
    }
    let guard = self.acquire_borrow_guard()?;
    let raw = {
      let state = self.state.borrow();
      state.ensure_existing_com_apartment()?;
      if state.has_com_payload() {
        return Err(napi::Error::from_reason(
          "Expected a WinRT value, not a Classic COM payload",
        ));
      }
      match &state.winrt {
        dynwinrt::WinRTValue::Object(o) => {
          let raw = o.as_raw();
          if raw.is_null() {
            return Err(napi::Error::from_reason(error));
          }
          raw
        }
        _ => return Err(napi::Error::from_reason(error)),
      }
    };
    Ok(ReceiverBorrowGuard { _guard: guard, raw })
  }

  /// Pin the object or its IAsyncInfo without holding a RefCell borrow across COM calls.
  #[inline]
  pub(crate) fn borrow_object_or_async(
    &self,
    error: &str,
  ) -> napi::Result<ObjectOrAsyncReceiver<'_>> {
    if self.released.get() {
      return Err(napi::Error::from_reason(error));
    }
    let guard = self.acquire_borrow_guard()?;
    let (raw, is_async) = {
      let state = self.state.borrow();
      state.ensure_existing_com_apartment()?;
      if state.has_com_payload() {
        return Err(napi::Error::from_reason(
          "Expected a WinRT value, not a Classic COM payload",
        ));
      }
      match &state.winrt {
        dynwinrt::WinRTValue::Object(o) => {
          let raw = o.as_raw();
          if raw.is_null() {
            return Err(napi::Error::from_reason(error));
          }
          (raw, false)
        }
        dynwinrt::WinRTValue::Async(a) => (a.info.as_raw(), true),
        _ => return Err(napi::Error::from_reason(error)),
      }
    };
    let receiver = ReceiverBorrowGuard { _guard: guard, raw };
    Ok(if is_async {
      ObjectOrAsyncReceiver::Async(receiver)
    } else {
      ObjectOrAsyncReceiver::Object(receiver)
    })
  }

  fn checked_int_value(&self) -> napi::Result<i64> {
    let checked = self.checked_winrt_value()?;
    Ok(match &*checked {
      dynwinrt::WinRTValue::Bool(b) => i64::from(*b),
      dynwinrt::WinRTValue::I8(i) => i64::from(*i),
      dynwinrt::WinRTValue::U8(i) => i64::from(*i),
      dynwinrt::WinRTValue::I16(i) => i64::from(*i),
      dynwinrt::WinRTValue::U16(i) => i64::from(*i),
      dynwinrt::WinRTValue::I32(i) => i64::from(*i),
      dynwinrt::WinRTValue::U32(i) => i64::from(*i),
      dynwinrt::WinRTValue::HResult(hr) => i64::from(hr.0),
      dynwinrt::WinRTValue::Enum { value, type_handle } => {
        if type_handle.underlying_kind() == dynwinrt::TypeKind::U32 {
          i64::from(*value as u32)
        } else {
          i64::from(*value)
        }
      }
      other => {
        return Err(napi::Error::from_reason(format!(
          "Cannot convert {:?} to number",
          other.get_type_kind(),
        )));
      }
    })
  }

  pub(crate) fn activation_factory_native(name: &str) -> Result<DynWinRTValue, dynwinrt::Error> {
    dynwinrt::ro_get_activation_factory_2(&HSTRING::from(name)).map(DynWinRTValue::new)
  }

  pub(crate) fn box_reference_native(
    value: &DynWinRTValue,
    value_type: &DynWinRTType,
  ) -> napi::Result<Result<DynWinRTValue, dynwinrt::Error>> {
    let checked = value.clone_checked_winrt_value()?;
    Ok(dynwinrt::box_ireference(checked, value_type.0.clone()).map(DynWinRTValue::new))
  }

  pub(crate) fn create_xaml_application_native(
    metadata_provider: &DynWinRTValue,
    launched_callback: Option<&DynWinRTValue>,
  ) -> napi::Result<Result<DynWinRTValue, dynwinrt::Error>> {
    let provider = metadata_provider.checked_as_object()?.ok_or_else(|| {
      napi::Error::from_reason("createXamlApplication: metadataProvider must be an Object")
    })?;
    let callback = launched_callback
      .map(|value| {
        value.checked_as_object()?.ok_or_else(|| {
          napi::Error::from_reason("createXamlApplication: launchedCallback must be an Object")
        })
      })
      .transpose()?;
    Ok(dynwinrt::create_xaml_application(&provider, callback.as_ref()).map(DynWinRTValue::new))
  }

  pub(crate) fn cancel_native(&self, force: bool) -> napi::Result<Result<(), dynwinrt::Error>> {
    let async_info = self.checked_async_info("cancel: not an async value")?;
    let async_state = self.async_state_clone();
    Ok(if let Some(shared) = &async_state {
      shared.cancel(&async_info, force)
    } else {
      async_info.cancel()
    })
  }

  #[cfg(feature = "test-hooks")]
  pub(crate) fn pending_waiter_count(&self) -> usize {
    self
      .async_state_clone()
      .as_ref()
      .map_or(0, |shared| shared.pending_waiter_count())
  }

  pub(crate) fn to_buffer_native(&self) -> napi::Result<Result<Vec<u8>, dynwinrt::Error>> {
    let checked = self.clone_checked_winrt_value()?;
    Ok(dynwinrt::copy_from_ibuffer(&checked))
  }

  pub(crate) fn clone_owned(&self) -> napi::Result<Self> {
    let value = self.borrow_checked_winrt_value()?;
    if matches!(&*value, dynwinrt::WinRTValue::Async(_)) {
      return Err(napi::Error::from_reason(
        "Cannot unwrap a single-shot WinRT async operation",
      ));
    }
    if matches!(
      &*value,
      dynwinrt::WinRTValue::RawPtr(_) | dynwinrt::WinRTValue::OutValue(..)
    ) {
      return Err(napi::Error::from_reason(
        "Cannot unwrap native pointer storage as a WinRT value",
      ));
    }
    Ok(self.wrap_cast(value.clone()))
  }

  fn wrap_cast(&self, value: dynwinrt::WinRTValue) -> Self {
    // Apartment registration is independent of the surface that owns the alias.
    let result = match self.origin {
      ValueOrigin::WinRt => Self::new(value),
      ValueOrigin::Classic
        if matches!(self.0, crate::apartment_owners::Storage::Inline(_))
          && self.com_binding().is_some() =>
      {
        Self::classic(value)
      }
      ValueOrigin::Classic => Self::tracked_classic(value),
    };
    result.copy_com_bookkeeping_from(self);
    result.set_memory_buffer_parent(self.memory_buffer_parent());
    result
  }

  pub(crate) fn cast_native(
    &self,
    iid: &WinGUID,
  ) -> napi::Result<Result<DynWinRTValue, dynwinrt::Error>> {
    let has_com_binding = self.com_binding().is_some();
    let checked = self.clone_checked_winrt_value()?;
    let casted = match checked {
      dynwinrt::WinRTValue::Object(ref object)
        if !has_com_binding
          && !object.as_raw().is_null()
          && object.known_iid() != windows::core::GUID::zeroed()
          && object.known_iid() == iid.0 =>
      {
        // `clone_checked_winrt_value()` already ran under `ActiveBorrowGuard`
        // with zero held `RefCell` borrow and acquired an independent `+1` COM
        // reference. Because provenance already matches `iid.0` exactly, skip
        // redundant `QueryInterface` while preserving `(known_iid, is_inspectable)`.
        Ok(checked)
      }
      other => other.cast(&iid.0),
    };
    Ok(casted.map(|result| self.wrap_cast(result)))
  }

  pub(crate) fn cast_base_native(
    &self,
    iid: &WinGUID,
  ) -> napi::Result<Result<DynWinRTValue, windows::core::Error>> {
    let retention = self.subsystem_retention();
    let factory_origin = self.factory_origin();
    let object = self.checked_as_object()?.ok_or_else(|| {
      napi::Error::from_reason("castBase() requires a non-null WinRT Object value")
    })?;
    Ok(dynwinrt::query_base_interface(&object, &iid.0).map(|base| {
      // Aggregated inner base pointers must remain unverified (`GUID::zeroed()`,
      // `is_inspectable: false`) so passing them to parameters delegates QI to outer.
      self.wrap_cast(dynwinrt::WinRTValue::Object(
        dynwinrt::ComObject::new(base).with_subsystem_lease(retention, factory_origin),
      ))
    }))
  }

  pub(crate) fn identity_raw_native(&self) -> napi::Result<Result<i64, windows::core::Error>> {
    let object = self.checked_object_only("Cannot get COM identity from a non-object value")?;
    Ok(
      object
        .cast::<IUnknown>()
        .map(|identity| identity.as_raw() as i64),
    )
  }
}

#[cfg(test)]
impl std::fmt::Display for DynWinRTValue {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    if let Some(result) =
      self.with_automation_opt(|automation| automation.bstr_text().map(|text| f.write_str(text)))
    {
      if let Some(result) = result {
        return result;
      }
    }
    self
      .with_winrt(|winrt| match winrt {
        dynwinrt::WinRTValue::HString(s) => write!(f, "{s}"),
        dynwinrt::WinRTValue::I32(i) => write!(f, "{i}"),
        dynwinrt::WinRTValue::I64(i) => write!(f, "{i}"),
        dynwinrt::WinRTValue::Guid(g) => f.write_str(&crate::winrt_types::format_guid(g)),
        dynwinrt::WinRTValue::Object(o) => write!(f, "Object: {:?}", o.as_unknown()),
        _ => f.write_str("Unsupported type"),
      })
      .unwrap_or_else(|_| f.write_str("Unsupported type"))
  }
}

#[napi]
impl DynWinRTValue {
  #[napi]
  pub fn release(&self) -> napi::Result<()> {
    self.release_value()
  }

  #[napi]
  pub fn activation_factory(env: Env, name: String) -> napi::Result<DynWinRTValue> {
    Self::activation_factory_native(&name).map_err(|e| {
      crate::winrt_error::throw_dynwinrt_context(env, e, &format!("ActivationFactory '{name}'"))
    })
  }

  /// Internal generated-code helper. Each result owns an independently releasable reference.
  #[napi(
    js_name = "_cachedActivationFactory",
    ts_args_type = "className: string, targetIid?: WinGuid | null"
  )]
  pub fn cached_activation_factory(
    env: Env,
    class_name: String,
    target_iid: Option<&WinGUID>,
  ) -> napi::Result<DynWinRTValue> {
    crate::activation_factory::get(env, class_name, target_iid.map(|iid| iid.0)).map(Self::new)
  }

  /// Create an owned WinRT IBuffer by copying a Node.js Buffer or Uint8Array.
  #[napi]
  pub fn from_buffer(
    env: Env,
    #[napi(ts_arg_type = "Buffer | Uint8Array")] data: Unknown<'_>,
  ) -> napi::Result<DynWinRTValue> {
    crate::winrt_array::read_typed_array_bytes::<u8, _>(
      data,
      napi::sys::TypedarrayType::uint8_array,
      "Uint8Array",
      "fromBuffer",
      |bytes| {
        dynwinrt::copy_to_ibuffer(bytes)
          .map(DynWinRTValue::new)
          .map_err(|error| crate::winrt_error::throw_dynwinrt(env, error))
      },
    )
  }

  /// Create a composed WinUI Application that forwards IXamlMetadataProvider
  /// calls to the supplied provider.
  #[napi]
  pub fn create_xaml_application(
    env: Env,
    metadata_provider: &DynWinRTValue,
    launched_callback: Option<&DynWinRTValue>,
  ) -> napi::Result<DynWinRTValue> {
    let _call = crate::initialization::NativeCallGuard::enter();
    Self::create_xaml_application_native(metadata_provider, launched_callback)?.map_err(|e| {
      crate::winrt_error::throw_dynwinrt_context(env, e, "createXamlApplication failed")
    })
  }

  #[napi]
  pub fn bool_value(value: bool) -> DynWinRTValue {
    DynWinRTValue::new(dynwinrt::WinRTValue::Bool(value))
  }
  #[napi]
  pub fn i8_value(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::I8(js_i8(
      value, "i8Value",
    )?)))
  }
  #[napi]
  pub fn u8_value(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::U8(js_u8(
      value, "u8Value",
    )?)))
  }
  #[napi]
  pub fn i16(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::I16(js_i16(
      value, "i16",
    )?)))
  }
  #[napi]
  pub fn u16(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::U16(js_u16(
      value, "u16",
    )?)))
  }
  #[napi]
  pub fn i32(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::I32(js_i32(
      value, "i32",
    )?)))
  }
  /// Create a semantic HRESULT value from a signed 32-bit status code.
  #[napi]
  pub fn hresult(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::HResult(
      windows::core::HRESULT(js_i32(value, "hresult")?),
    )))
  }
  /// Alias for hresult(), preserving the exact native HRESULT value type.
  #[napi(js_name = "fromHResult")]
  pub fn from_hresult(value: f64) -> napi::Result<DynWinRTValue> {
    Self::hresult(value)
  }
  #[napi]
  pub fn u32(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::U32(js_u32(
      value, "u32",
    )?)))
  }
  #[napi]
  pub fn i64(value: Either<BigInt, f64>) -> napi::Result<DynWinRTValue> {
    let value = js_i64(value, "i64")?;
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::I64(value)))
  }
  #[napi]
  pub fn u64(value: Either<BigInt, f64>) -> napi::Result<DynWinRTValue> {
    let value = js_u64(value, "u64")?;
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::U64(value)))
  }
  #[napi]
  pub fn f32(value: f64) -> napi::Result<DynWinRTValue> {
    Ok(DynWinRTValue::new(dynwinrt::WinRTValue::F32(js_f32(
      value, "f32",
    )?)))
  }
  #[napi]
  pub fn f64(value: f64) -> DynWinRTValue {
    DynWinRTValue::new(dynwinrt::WinRTValue::F64(value))
  }
  /// Create an enum value within the enum's declared i32 or u32 range.
  #[napi]
  pub fn enum_value(env: Env, enum_type: &DynWinRTType, value: f64) -> napi::Result<DynWinRTValue> {
    let value = if enum_type.0.underlying_kind() == dynwinrt::TypeKind::U32 {
      i64::from(js_u32(value, "enumValue")?)
    } else {
      i64::from(js_i32(value, "enumValue")?)
    };
    enum_type
      .0
      .enum_value(value)
      .map(DynWinRTValue::new)
      .map_err(|error| crate::winrt_error::throw_dynwinrt(env, error))
  }

  #[napi]
  pub fn box_reference(
    env: Env,
    value: &DynWinRTValue,
    value_type: &DynWinRTType,
  ) -> napi::Result<DynWinRTValue> {
    let _call = crate::initialization::NativeCallGuard::enter();
    Self::box_reference_native(value, value_type)?
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))
  }

  /// Get the signed or unsigned numeric value of an enum. Returns None if not an enum.
  #[napi]
  pub fn get_enum_int(&self) -> napi::Result<Option<f64>> {
    Ok(
      self
        .checked_winrt_value()?
        .as_enum_number()
        .map(|value| value as f64),
    )
  }

  /// Get the member name of an enum value. Returns None if not an enum or no matching member.
  #[napi]
  pub fn get_enum_name(&self) -> napi::Result<Option<String>> {
    Ok(match &*self.checked_winrt_value()? {
      dynwinrt::WinRTValue::Enum { value, type_handle } => type_handle.enum_member_name(*value),
      _ => None,
    })
  }

  #[napi]
  pub fn hstring(#[napi(ts_arg_type = "string")] value: crate::utf16::JsHString) -> DynWinRTValue {
    DynWinRTValue::new(dynwinrt::WinRTValue::HString(value.0))
  }
  #[napi]
  pub fn guid(value: &WinGUID) -> DynWinRTValue {
    DynWinRTValue::new(dynwinrt::WinRTValue::Guid(value.0))
  }
  #[napi]
  pub fn null_value() -> DynWinRTValue {
    DynWinRTValue::new(dynwinrt::WinRTValue::Null)
  }

  /// Create an IVector<T> from items. The element_type is used for IID computation.
  /// Items are passed as DynWinRTValue objects (Object or Struct-wrapped values).
  #[napi]
  pub fn create_vector(
    env: Env,
    #[napi(ts_arg_type = "Array<DynWinRtValue>")] items: Array<'_>,
    element_type: &DynWinRTType,
  ) -> napi::Result<DynWinRTValue> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let items = crate::winrt_array::read_values(items)?;
    let iids = TABLE
      .try_vector_iids(&element_type.0)
      .map_err(|error| crate::winrt_error::throw_dynwinrt(env, error))?;
    let mut wrt_items = Vec::with_capacity(items.len());
    for item in &items {
      wrt_items.push(item.clone_checked_winrt_value()?);
    }
    let inherited = com_input::InputBindings::inherit(&items);
    let vector =
      dynwinrt::vector::create_vector_value_from_values(&wrt_items, &element_type.0, iids)
        .map_err(|error| crate::winrt_error::throw_dynwinrt(env, error))?;
    let result = DynWinRTValue::new(vector);
    if result.has_input_bindings() {
      result.set_input_bindings(Some(inherited));
    }
    Ok(result)
  }

  /// Create an IMap<K,V> from parallel key/value arrays.
  /// Keys and values must match the declared key_type and value_type.
  #[napi]
  pub fn create_map(
    env: Env,
    #[napi(ts_arg_type = "Array<DynWinRtValue>")] keys: Array<'_>,
    #[napi(ts_arg_type = "Array<DynWinRtValue>")] values: Array<'_>,
    key_type: &DynWinRTType,
    value_type: &DynWinRTType,
  ) -> napi::Result<DynWinRTValue> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let keys = crate::winrt_array::read_values(keys)?;
    let values = crate::winrt_array::read_values(values)?;
    if keys.len() != values.len() {
      return Err(napi::Error::from_reason(
        "createMap: keys and values must have the same length",
      ));
    }
    let iids = TABLE
      .try_map_iids(&key_type.0, &value_type.0)
      .map_err(|error| crate::winrt_error::throw_dynwinrt(env, error))?;
    let mut all_inputs = Vec::with_capacity(keys.len() + values.len());
    let mut entries = Vec::with_capacity(keys.len());
    for (key, value) in keys.iter().zip(values.iter()) {
      all_inputs.push(*key);
      all_inputs.push(*value);
      entries.push((
        key.clone_checked_winrt_value()?,
        value.clone_checked_winrt_value()?,
      ));
    }
    let inherited = com_input::InputBindings::inherit(&all_inputs);
    let map =
      dynwinrt::map::create_map_value_from_values(&entries, &key_type.0, &value_type.0, iids)
        .map_err(|error| crate::winrt_error::throw_dynwinrt(env, error))?;
    let result = DynWinRTValue::new(map);
    if result.has_input_bindings() {
      result.set_input_bindings(Some(inherited));
    }
    Ok(result)
  }

  #[napi]
  pub fn to_promise<'env>(&self, env: Env) -> napi::Result<PromiseRaw<'env, DynWinRTValue>> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let async_info = self.checked_async_info("toPromise: not an async value")?;
    async_promise::to_promise(
      env,
      dynwinrt::WinRTValue::Async(async_info),
      self.async_state_clone(),
    )
  }

  /// Return the native `IAsyncInfo::Id` identifier of this WinRT async operation.
  #[napi]
  pub fn async_id(&self, env: Env) -> napi::Result<u32> {
    let async_info = self.checked_async_info("asyncId: not an async value")?;
    async_info
      .id()
      .map_err(|e| crate::winrt_error::throw_dynwinrt_context(env, e, "asyncId"))
  }

  /// Return the native `IAsyncInfo::Status` (`0=Started, 1=Completed, 2=Canceled, 3=Error`).
  #[napi]
  pub fn async_status(&self, env: Env) -> napi::Result<i32> {
    let async_info = self.checked_async_info("asyncStatus: not an async value")?;
    async_info
      .status()
      .map(|status| status.0)
      .map_err(|e| crate::winrt_error::throw_dynwinrt_context(env, e, "asyncStatus"))
  }

  /// Return the native `IAsyncInfo::ErrorCode` signed HRESULT (`0` on success).
  #[napi]
  pub fn async_error_code(&self, env: Env) -> napi::Result<i32> {
    let async_info = self.checked_async_info("asyncErrorCode: not an async value")?;
    async_info
      .error_code()
      .map(|hr| hr.0)
      .map_err(|e| crate::winrt_error::throw_dynwinrt_context(env, e, "asyncErrorCode"))
  }

  /// Cancel the underlying WinRT async operation (calls `IAsyncInfo::Cancel`).
  /// Safe to call multiple times or on already-completed operations.
  /// Pass `{ force: true }` to detach a pending Promise immediately when a
  /// native operation ignores cancellation.
  ///
  /// Throws if this value is not an async operation.
  #[napi]
  pub fn cancel(&self, env: Env, options: Option<DynWinRtCancelOptions>) -> napi::Result<()> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let force = options.and_then(|opts| opts.force).unwrap_or(false);
    let async_info = self.checked_async_info("cancel: not an async value")?;
    let value = dynwinrt::WinRTValue::Async(async_info);
    // Retain native COM ownership on the owning JS thread's dispatcher BEFORE
    // issuing native Cancel() so force-cancel + release() cannot lose the last
    // COM owner if dispatcher initialization or retention fails.
    if let Some(shared) = self.async_state_clone() {
      async_promise::retain_cancelled_operation(env, value, shared)?;
    }
    let result = self.cancel_native(force)?;
    async_promise::prune_retained_cancelled_for_env(env);
    result.map_err(|e| crate::winrt_error::throw_dynwinrt_context(env, e, "Cancel failed"))
  }

  /// Return `true` when the underlying WinRT async operation has reached a
  /// terminal state and all native progress callbacks have exited. Works even
  /// after `release()` once a completion observer has been attached.
  #[napi]
  pub fn is_terminal(&self, env: Env) -> napi::Result<bool> {
    let async_info = self.checked_async_info_opt()?;
    let shared = self
      .async_state_clone()
      .ok_or_else(|| napi::Error::from_reason("isTerminal: not an async value"))?;
    let settled = shared
      .is_settled(async_info.as_ref())
      .map_err(|e| crate::winrt_error::throw_dynwinrt(env, e))?;
    if settled {
      async_promise::prune_retained_cancelled_for_env(env);
    }
    Ok(settled)
  }

  /// Asynchronously wait until the native WinRT async operation reaches a
  /// terminal state and all native progress callbacks exit. Resolves `false` if
  /// `timeoutMs` elapses first. Never blocks the Node.js event loop.
  #[napi]
  pub fn wait_terminal<'env>(
    &self,
    env: Env,
    timeout_ms: Option<f64>,
  ) -> napi::Result<PromiseRaw<'env, bool>> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let async_info = self.checked_async_info_opt()?;
    let shared = self
      .async_state_clone()
      .ok_or_else(|| napi::Error::from_reason("waitTerminal: not an async value"))?;
    async_promise::wait_terminal(env, async_info.as_ref(), &shared, timeout_ms)
  }

  #[napi]
  pub fn on_progress(
    &self,
    env: Env,
    #[napi(ts_arg_type = "(progress: DynWinRtValue) => void")]
    callback: napi::bindgen_prelude::Function<'static, DynWinRTValue, ()>,
  ) -> napi::Result<()> {
    use napi::bindgen_prelude::ToNapiValue;

    let _call = crate::initialization::NativeCallGuard::enter();
    let async_info = self.checked_async_info("onProgress: not an async value")?;

    let progress_type = async_info
      .progress_type()
      .ok_or_else(|| napi::Error::from_reason("onProgress: not a WithProgress async type"))?;
    ensure_progress_type_supported(&progress_type)?;

    let raw_env = env.raw();
    let raw_callback = napi::JsValue::raw(&callback);
    crate::winrt_implementation::reject_async_function(raw_env, raw_callback, "WinRT progress")?;

    let shared = self.async_state_clone().ok_or_else(|| {
      napi::Error::from_reason("onProgress: async lifecycle state is unavailable")
    })?;
    let progress_active = shared.progress_active().clone();
    if !progress_active.load(std::sync::atomic::Ordering::Acquire) {
      return Ok(());
    }
    if !async_info
      .is_started()
      .map_err(|e| crate::winrt_error::throw_dynwinrt_context(env, e, "onProgress"))?
    {
      shared.deactivate_progress();
      return Ok(());
    }

    let handler_iid = async_info
      .progress_handler_iid()
      .ok_or_else(|| napi::Error::from_reason("onProgress: cannot compute progress handler IID"))?;

    async_promise::register_env_progress_gate(env, &progress_active)?;

    // Progress callbacks must not keep an otherwise idle Node process alive.
    let tsfn = managed_tsfn::ManagedTsfn::create_with_thenable_guard(
      raw_env,
      raw_callback,
      1024,
      true,
      "WinRT progress",
      |value: dynwinrt::WinRTValue, env| {
        unsafe { DynWinRTValue::to_napi_value(env, DynWinRTValue::new(value)) }
          .map(|value| vec![value])
      },
      None,
    )?;

    let target_slot = shared.progress_target().clone();
    *target_slot
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(tsfn);

    if shared.claim_progress_registration() {
      let in_flight = shared.progress_in_flight().clone();
      let callback_target = target_slot.clone();
      let progress_cb: dynwinrt::ProgressResultCallback =
        Box::new(move |val: dynwinrt::WinRTValue| {
          if !progress_active.load(std::sync::atomic::Ordering::Acquire) {
            return windows::core::HRESULT(0);
          }
          let _guard = in_flight.enter();
          if !progress_active.load(std::sync::atomic::Ordering::Acquire) {
            return windows::core::HRESULT(0);
          }
          let tsfn = callback_target
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
          let Some(tsfn) = tsfn else {
            return windows::core::HRESULT(0);
          };
          let status = tsfn.call(val);
          if status == napi::Status::Ok {
            windows::core::HRESULT(0)
          } else {
            if !matches!(status, napi::Status::QueueFull | napi::Status::Closing) {
              dynwinrt::diagnostics::stderr_ln!(
                "[dynwinrt] progress callback queue failed: {status}"
              );
            }
            windows::core::HRESULT(0x80004005u32 as i32)
          }
        });
      let handler = match dynwinrt::try_create_progress_handler_with_result(
        handler_iid,
        progress_type,
        progress_cb,
      ) {
        Ok(handler) => handler,
        Err(error) => {
          shared.reset_progress_registration();
          target_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
          return Err(crate::winrt_error::throw_dynwinrt_context(
            env,
            error,
            "onProgress: failed to create progress handler",
          ));
        }
      };

      if let Err(error) = async_info.set_progress_handler(&handler) {
        shared.reset_progress_registration();
        target_slot
          .lock()
          .unwrap_or_else(|poisoned| poisoned.into_inner())
          .take();
        let still_started = async_info.is_started().unwrap_or(true);
        if still_started {
          return Err(crate::winrt_error::throw_dynwinrt_context(
            env,
            error,
            "SetProgress failed",
          ));
        }
      }
    }

    Ok(())
  }

  #[napi(js_name = "toString", ts_return_type = "string")]
  pub fn to_js_string<'env>(&self, env: Env) -> napi::Result<Unknown<'env>> {
    if let Some(Some(result)) = self.with_automation_opt(|automation| {
      automation
        .bstr_text()
        .map(|text| crate::utf16::str_to_js(env, text))
    }) {
      return result;
    }
    self.with_winrt(|winrt| match winrt {
      dynwinrt::WinRTValue::HString(s) => crate::utf16::hstring_to_js(env, s),
      dynwinrt::WinRTValue::I32(i) => crate::utf16::str_to_js(env, &i.to_string()),
      dynwinrt::WinRTValue::I64(i) => crate::utf16::str_to_js(env, &i.to_string()),
      dynwinrt::WinRTValue::Guid(g) => {
        crate::utf16::str_to_js(env, &crate::winrt_types::format_guid(g))
      }
      dynwinrt::WinRTValue::Object(o) => {
        crate::utf16::str_to_js(env, &format!("Object: {:?}", o.as_unknown()))
      }
      _ => crate::utf16::str_to_js(env, "Unsupported type"),
    })?
  }

  #[napi]
  pub fn cast(&self, env: Env, iid: &WinGUID) -> napi::Result<DynWinRTValue> {
    self.cast_native(iid)?.map_err(|e| {
      let payload = crate::winrt_error::WinRtErrorPayload::from_dynwinrt_with_context(
        e,
        "QueryInterface failed",
      );
      crate::winrt_error::throw_payload(
        env,
        if self.com_binding().is_some() {
          payload.com()
        } else {
          payload
        },
      )
    })
  }

  /// Query the base-class implementation of `iid` for a composed WinRT object,
  /// bypassing local override vtables so subclasses can call `super` methods.
  #[napi]
  pub fn cast_base(&self, env: Env, iid: &WinGUID) -> napi::Result<DynWinRTValue> {
    self
      .cast_base_native(iid)?
      .map_err(|e| crate::winrt_error::throw_windows(env, e))
  }

  /// Invoke a metadata-described WinRT delegate at IUnknown slot 3.
  /// Returns every output in signature order ([] for void), retaining the target
  /// and arguments across native calls. Array slots also accept JS lists of native
  /// elements. Fill inputs provide storage of the requested length, not a U32 capacity.
  #[napi(strict)]
  pub fn invoke_delegate(
    &self,
    env: Env,
    #[napi(ts_arg_type = "WinGuid")] iid: Unknown<'_>,
    #[napi(ts_arg_type = "DynWinRtMethodSig")] signature: Unknown<'_>,
    #[napi(ts_arg_type = "(DynWinRtValue | readonly DynWinRtValue[])[]")] args: Array<'_>,
  ) -> napi::Result<Vec<DynWinRTValue>> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let args = crate::winrt_array::read_items(args)?;
    let _guard = self.acquire_borrow_guard()?;
    let target = self.clone_checked_winrt_value()?;
    winrt_delegate_method::invoke_delegate_value(env, target, iid, signature, args)
  }

  #[napi]
  pub fn to_number(&self) -> napi::Result<f64> {
    match &*self.checked_winrt_value()? {
      dynwinrt::WinRTValue::F32(f) => Ok(f64::from(*f)),
      dynwinrt::WinRTValue::F64(f) => Ok(*f),
      _ => self.checked_int_value().map(|value| value as f64),
    }
  }

  #[napi]
  pub fn to_bool(&self) -> napi::Result<bool> {
    match &*self.checked_winrt_value()? {
      dynwinrt::WinRTValue::Bool(b) => Ok(*b),
      _ => self.checked_int_value().map(|value| value != 0),
    }
  }

  #[napi]
  pub fn to_i64(&self) -> napi::Result<i64> {
    let value = match &*self.checked_winrt_value()? {
      dynwinrt::WinRTValue::I64(i) => *i,
      dynwinrt::WinRTValue::U64(i) => i64::try_from(*i).map_err(|_| {
        napi::Error::from_reason("Cannot convert u64 value greater than i64::MAX to i64")
      })?,
      _ => self.checked_int_value()?,
    };
    js_safe_i64(value, "toI64")
  }

  #[napi]
  pub fn to_i64_bigint(&self) -> napi::Result<BigInt> {
    match &*self.checked_winrt_value()? {
      dynwinrt::WinRTValue::I64(value) => Ok(BigInt::from(*value)),
      _ => Err(napi::Error::from_reason(
        "toI64Bigint requires a signed 64-bit value",
      )),
    }
  }

  #[napi]
  pub fn to_u64_bigint(&self) -> napi::Result<BigInt> {
    match &*self.checked_winrt_value()? {
      dynwinrt::WinRTValue::U64(value) => Ok(BigInt::from(*value)),
      _ => Err(napi::Error::from_reason(
        "toU64Bigint requires an unsigned 64-bit value",
      )),
    }
  }

  #[napi]
  pub fn to_f64(&self) -> napi::Result<f64> {
    self.to_number()
  }

  #[napi]
  pub fn to_guid(&self) -> napi::Result<WinGUID> {
    match &*self.checked_winrt_value()? {
      dynwinrt::WinRTValue::Guid(g) => Ok(WinGUID(*g)),
      _ => Err(napi::Error::from_reason("Value is not a GUID")),
    }
  }

  /// Copy the initialized bytes from a WinRT IBuffer into a Node.js Buffer.
  #[napi]
  pub fn to_buffer(&self, env: Env) -> napi::Result<napi::bindgen_prelude::Buffer> {
    self
      .to_buffer_native()?
      .map(Into::into)
      .map_err(|error| crate::winrt_error::throw_dynwinrt(env, error))
  }

  #[napi]
  pub fn is_null(&self) -> bool {
    if self.released.get() {
      return true;
    }
    let state = self.state.borrow();
    !state.has_com_payload() && state.winrt.is_null_object()
  }

  /// Query `IInspectable::GetRuntimeClassName()` on this WinRT object.
  /// Returns `null` cleanly for non-objects, WinRT null, non-`IInspectable` COM
  /// objects (`E_NOINTERFACE`), unimplemented (`E_NOTIMPL`), empty names, or errors.
  #[napi]
  pub fn get_runtime_class_name(&self) -> napi::Result<Option<String>> {
    if self.is_released() {
      return Ok(None);
    }
    let Some(object) = self.checked_as_object()? else {
      return Ok(None);
    };
    let Ok(inspectable) = object.cast::<windows::core::IInspectable>() else {
      return Ok(None);
    };
    match inspectable.GetRuntimeClassName() {
      Ok(name) => {
        let text = name.to_string();
        if text.is_empty() {
          Ok(None)
        } else {
          Ok(Some(text))
        }
      }
      Err(_) => Ok(None),
    }
  }

  #[napi]
  pub fn as_raw(&self) -> napi::Result<i64> {
    match &*self.checked_winrt_value()? {
      dynwinrt::WinRTValue::Object(o) => Ok(o.as_raw() as i64),
      _ => Err(napi::Error::from_reason(
        "Cannot get raw pointer from non-object",
      )),
    }
  }

  #[napi]
  pub fn identity_raw(&self, env: Env) -> napi::Result<i64> {
    self
      .identity_raw_native()?
      .map_err(|error| crate::winrt_error::throw_windows(env, error))
  }

  // -- Array / Struct extraction --

  #[napi]
  pub fn is_array(&self) -> bool {
    self.winrt().as_array().is_some()
  }

  /// Borrow the array and return independent element handles, without an
  /// intermediate array wrapper. The caller retains ownership of this value.
  #[napi]
  pub fn array_values(&self) -> napi::Result<Vec<DynWinRTValue>> {
    let data = self.checked_array_data()?;
    let inputs = self.copy_input_bindings();
    crate::winrt_array::array_values(&data, inputs.as_ref())
  }

  #[napi]
  pub fn as_array(&self) -> napi::Result<DynWinRTArray> {
    let data = self.checked_array_data()?;
    Ok(DynWinRTArray::with_inputs(data, self.copy_input_bindings()))
  }

  #[napi]
  pub fn is_struct(&self) -> bool {
    self.winrt().as_struct().is_some()
  }

  #[napi]
  pub fn as_struct(&self) -> napi::Result<DynWinRTStruct> {
    if self.released.get() {
      return Err(napi::Error::from_reason("Value is not a Struct"));
    }
    let snapshot = self.checked_struct_data_with_bindings(None)?;
    Ok(DynWinRTStruct::from_data(
      snapshot.data,
      snapshot.inputs.as_ref(),
    ))
  }

  #[napi(
    ts_args_type = "expectedType?: DynWinRtType",
    ts_return_type = "unknown[]"
  )]
  pub fn to_struct_fields<'env>(
    &self,
    env: Env,
    expected_type: Unknown<'_>,
  ) -> napi::Result<Vec<Unknown<'env>>> {
    let _call = crate::initialization::NativeCallGuard::enter();
    let expected_type = crate::winrt_struct::expected_struct_type(expected_type)?;
    let snapshot = self.checked_struct_data_with_bindings(expected_type)?;
    crate::winrt_struct::unpack_fields(env, &snapshot.data, snapshot.inputs.as_ref(), 0)
  }
}

fn is_dynwinrt_value_instance(value: &Unknown<'_>) -> bool {
  matches!(value.get_type(), Ok(ValueType::Object))
    && crate::winrt_implementation::require_instance::<DynWinRTValue>(value, "").is_ok()
}

fn extract_same_object_operand(
  env: Env,
  value: &Unknown<'_>,
  arg_name: &str,
) -> napi::Result<dynwinrt::WinRTValue> {
  let ty = value.get_type()?;
  if ty == ValueType::Null || ty == ValueType::Undefined {
    return Ok(dynwinrt::WinRTValue::Null);
  }

  let raw_env = env.raw();
  let native_raw = if is_dynwinrt_value_instance(value) {
    value.raw()
  } else if ty == ValueType::Object || ty == ValueType::Function {
    let mut has_obj = false;
    napi::check_status!(
      unsafe { sys::napi_has_named_property(raw_env, value.raw(), c"_obj".as_ptr(), &mut has_obj) },
      "sameWinrtObject: failed to inspect wrapper _obj"
    )?;
    if !has_obj {
      return Err(crate::winrt_error::throw_type_error(
        env,
        format!(
          "sameWinrtObject({arg_name}): expected a DynWinRtValue, WinRtObject, null, or undefined"
        ),
      ));
    }
    let mut inner = std::ptr::null_mut();
    napi::check_status!(
      unsafe { sys::napi_get_named_property(raw_env, value.raw(), c"_obj".as_ptr(), &mut inner) },
      "sameWinrtObject: failed to read wrapper _obj"
    )?;
    let inner_unknown = unsafe { Unknown::from_napi_value(raw_env, inner) }?;
    if !is_dynwinrt_value_instance(&inner_unknown) {
      return Err(crate::winrt_error::throw_type_error(
        env,
        format!("sameWinrtObject({arg_name}): wrapper '_obj' property must be a DynWinRtValue"),
      ));
    }
    inner_unknown.raw()
  } else {
    return Err(crate::winrt_error::throw_type_error(
      env,
      format!(
        "sameWinrtObject({arg_name}): expected a DynWinRtValue, WinRtObject, null, or undefined"
      ),
    ));
  };

  unsafe {
    crate::native_class_ref::with_ref::<DynWinRTValue, _>(raw_env, native_raw, |native| {
      if native.is_released() {
        return Err(napi::Error::from_reason(format!(
          "sameWinrtObject({arg_name}): cannot compare a released DynWinRtValue"
        )));
      }
      if native.has_com_payload() {
        return Err(crate::winrt_error::throw_type_error(
          env,
          format!("sameWinrtObject({arg_name}): expected a WinRT value, not a Classic COM payload"),
        ));
      }
      let invalid_kind = {
        let winrt = native.checked_winrt_value()?;
        match &*winrt {
          dynwinrt::WinRTValue::Null
          | dynwinrt::WinRTValue::Object(_)
          | dynwinrt::WinRTValue::Async(_) => None,
          other => Some(other.get_type_kind()),
        }
      };
      if let Some(kind) = invalid_kind {
        return Err(crate::winrt_error::throw_type_error(
          env,
          format!("sameWinrtObject({arg_name}): expected a WinRT object or null, got {kind:?}"),
        ));
      }
      native.clone_checked_winrt_value()
    })
  }
}

/// Compare two `IUnknown`-backed `DynWinRtValue` object references by canonical
/// COM `IUnknown` identity (`QueryInterface(IID_IUnknown)` pointer comparison).
///
/// Accepts `DynWinRtValue` (including WinRT objects, `IUnknown`-rooted WinRT
/// delegates, and Classic COM interface wrappers carried in `DynWinRtValue`),
/// generated `WinRtObject` wrappers (via `._obj`), `null`, or `undefined`.
/// Throws `TypeError` for non-object values, Classic COM sidecar payloads, and
/// unrelated JS inputs, and rejects released `DynWinRtValue` handles.
#[napi(
  ts_args_type = "a: DynWinRtValue | { readonly _obj: DynWinRtValue } | null | undefined, b: DynWinRtValue | { readonly _obj: DynWinRtValue } | null | undefined"
)]
pub fn same_winrt_object(env: Env, a: Unknown, b: Unknown) -> napi::Result<bool> {
  let _call = crate::initialization::NativeCallGuard::enter();
  let val_a = extract_same_object_operand(env, &a, "a")?;
  let val_b = extract_same_object_operand(env, &b, "b")?;
  val_a.same_object(&val_b).map_err(|error| match error {
    dynwinrt::Error::ExpectObjectTypeError(kind) => crate::winrt_error::throw_type_error(
      env,
      format!("sameWinrtObject: expected a WinRT object or null, got {kind:?}"),
    ),
    other => crate::winrt_error::throw_dynwinrt(env, other),
  })
}
