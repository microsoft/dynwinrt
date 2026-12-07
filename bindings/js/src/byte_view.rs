// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Scoped zero-copy byte views over native WinRT buffer leases.
//!
//! `ByteLease` abstracts over native buffer leases (`dynwinrt::IBufferLease`
//! today, and `IMemoryBuffer` leases once available) so every zero-copy view
//! shares the same detach-on-exit, transfer-safe lifetime, synchronous-return
//! enforcement, and V8-sandbox fail-closed handling.

use std::{
  cell::{Cell, RefCell},
  ffi::c_void,
  ptr,
  rc::Rc,
};

use napi::{
  bindgen_prelude::{FromNapiValue, Unknown},
  sys, Env, JsValue,
};
use napi_derive::napi;
use windows::core::Interface;

use crate::DynWinRTValue;

/// Upper pre-check ceiling (`i32::MAX`, matching `isize::MAX` on 32-bit `i686`
/// hosts) before requesting an external `ArrayBuffer`. Runtime-specific V8
/// ceilings (such as ~1 GiB on 32-bit Node 18 i686) are still enforced by
/// `napi_create_external_arraybuffer` / `napi_create_typedarray` on failure.
pub(crate) const MAX_BYTE_VIEW_LEN: usize = i32::MAX as usize;

/// An owned native byte lease whose backing allocation remains valid until
/// dropped.
pub(crate) trait ByteLease: 'static {
  fn as_mut_ptr(&mut self) -> *mut u8;
  fn len(&self) -> usize;
  /// Whether the underlying COM/native object implements `IAgileObject` (safe
  /// to release from any thread/apartment). Defaults to `false` (fail-safe).
  fn is_agile(&self) -> bool {
    false
  }
}

struct CheckedIBufferLease {
  lease: dynwinrt::IBufferLease,
  agile: bool,
}

impl ByteLease for CheckedIBufferLease {
  fn as_mut_ptr(&mut self) -> *mut u8 {
    self.lease.as_mut_ptr()
  }

  fn len(&self) -> usize {
    self.lease.len()
  }

  fn is_agile(&self) -> bool {
    self.agile
  }
}

fn validate_byte_view_len(len: usize, label: &str) -> napi::Result<()> {
  if len > MAX_BYTE_VIEW_LEN || isize::try_from(len).is_err() {
    return Err(napi::Error::from_reason(format!(
      "{label}: buffer length {len} exceeds maximum supported byte view length {MAX_BYTE_VIEW_LEN}"
    )));
  }
  Ok(())
}

struct LeaseSlot<L> {
  lease: RefCell<Option<L>>,
  finalized: Cell<bool>,
  /// `true` only while `create_external_ab_with` is synchronously inside the
  /// external-ArrayBuffer creation call on the originating thread/apartment.
  creating: Cell<bool>,
  is_agile: bool,
}

unsafe extern "C" fn finalize_lease<L>(
  _env: sys::napi_env,
  _finalize_data: *mut c_void,
  finalize_hint: *mut c_void,
) {
  if finalize_hint.is_null() {
    return;
  }
  let slot = unsafe { Rc::from_raw(finalize_hint as *const LeaseSlot<L>) };
  slot.finalized.set(true);
  // In all normal `withByteView` calls the backing ArrayBuffer is detached and
  // `slot.lease` is dropped synchronously before returning, so `slot.lease` is
  // already `None` here. `Some(lease)` only occurs either synchronously during
  // an eager-finalizer creation failure (`slot.creating`) or when a callback
  // escaped the buffer via `ArrayBuffer.prototype.transfer()` / failed detach.
  // Because Node's `Environment::RunCleanup` drains external-buffer finalizers
  // before addon env cleanup hooks, drop an escaped lease here only when it is
  // agile (`IAgileObject`); conservatively quarantine non-agile escaped leases
  // so late COM `Release` cannot run on a torn-down or wrong apartment.
  let taken = slot.lease.borrow_mut().take();
  if let Some(lease) = taken {
    if slot.creating.get() || slot.is_agile {
      drop(lease);
    } else {
      std::mem::forget(lease);
    }
  }
}

/// Transfer one `Rc<LeaseSlot<L>>` clone to an external ArrayBuffer creator
/// with strictly one-shot ownership reclaim if creation fails.
///
/// In Node 18/24, some `napi_create_external_arraybuffer` failure paths invoke
/// `finalize_lease` before returning a non-`napi_ok` status; checking
/// `slot.finalized` prevents double-reclaiming `hint`.
fn create_external_ab_with<L>(
  slot: &Rc<LeaseSlot<L>>,
  create: impl FnOnce(
    Option<unsafe extern "C" fn(sys::napi_env, *mut c_void, *mut c_void)>,
    *mut c_void,
  ) -> sys::napi_status,
) -> sys::napi_status {
  let hint = Rc::into_raw(Rc::clone(slot)) as *mut c_void;
  slot.creating.set(true);
  let status = create(Some(finalize_lease::<L>), hint);
  slot.creating.set(false);
  if status != sys::Status::napi_ok {
    if !slot.finalized.get() {
      unsafe { drop(Rc::from_raw(hint as *const LeaseSlot<L>)) };
      slot.finalized.set(true);
    }
    // We are still synchronously on the originating thread/apartment; drop any
    // lease not already taken by an eager finalizer.
    let _ = slot.lease.borrow_mut().take();
  }
  status
}

fn check_callback(env: sys::napi_env, callback: &Unknown<'_>, label: &str) -> napi::Result<()> {
  if callback.get_type()? != napi::ValueType::Function {
    return Err(napi::Error::new(
      napi::Status::InvalidArg,
      format!("{label}: callback must be a synchronous function"),
    ));
  }
  crate::winrt_implementation::reject_async_function(env, callback.raw(), label)
}

fn is_arraybuffer_detached(env: sys::napi_env, ab: sys::napi_value) -> bool {
  let mut detached = false;
  let status = unsafe { sys::napi_is_detached_arraybuffer(env, ab, &mut detached) };
  status == sys::Status::napi_ok && detached
}

fn detach_arraybuffer(env: sys::napi_env, ab: sys::napi_value) -> bool {
  if is_arraybuffer_detached(env, ab) {
    return true;
  }
  let status = unsafe { sys::napi_detach_arraybuffer(env, ab) };
  status == sys::Status::napi_ok && is_arraybuffer_detached(env, ab)
}

fn invoke_with_view(
  env: sys::napi_env,
  callback: sys::napi_value,
  ab: sys::napi_value,
  len: usize,
) -> (sys::napi_status, sys::napi_value, Option<sys::napi_value>) {
  let mut view = ptr::null_mut();
  let view_status = unsafe {
    sys::napi_create_typedarray(env, sys::TypedarrayType::uint8_array, len, ab, 0, &mut view)
  };
  if view_status != sys::Status::napi_ok {
    return (view_status, ptr::null_mut(), None);
  }

  let mut undefined = ptr::null_mut();
  let undef_status = unsafe { sys::napi_get_undefined(env, &mut undefined) };
  if undef_status != sys::Status::napi_ok {
    return (undef_status, ptr::null_mut(), None);
  }

  let mut result = ptr::null_mut();
  let call_status =
    unsafe { sys::napi_call_function(env, undefined, callback, 1, &view, &mut result) };
  if call_status == sys::Status::napi_pending_exception {
    let mut exception = ptr::null_mut();
    let cleared = unsafe { sys::napi_get_and_clear_last_exception(env, &mut exception) };
    if cleared == sys::Status::napi_ok {
      return (call_status, ptr::null_mut(), Some(exception));
    }
    return (call_status, ptr::null_mut(), None);
  }
  (call_status, result, None)
}

/// Expose a zero-copy `Uint8Array` backed by `lease` for the synchronous
/// duration of `callback(view)`.
///
/// Safety guarantees:
/// - Rejects non-function, async/generator callbacks, and returned
///   Promises/thenables (attaching a rejection observer to native Promises).
/// - Validates the buffer length against `MAX_BYTE_VIEW_LEN` (`i32::MAX`) for
///   both 32-bit and 64-bit hosts before creating an external `ArrayBuffer`.
/// - Never creates a Rust `&mut [u8]` borrow across JS execution (so nested
///   views over the same buffer have no Rust aliasing UB).
/// - Unconditionally detaches the backing `ArrayBuffer` on callback exit
///   (normal return or throw) before dropping `lease`.
/// - Enforces the scoped contract: if the callback detaches or transfers the
///   scoped `ArrayBuffer` itself (e.g. `ArrayBuffer.prototype.transfer()`),
///   throws an explicit error while keeping `lease` safely held by the V8
///   finalizer (with wrong-thread / env-teardown quarantine for non-agile COM
///   objects) so UAF remains impossible even if the transferred buffer escaped.
/// - Fails closed with an actionable error if the runtime disallows external
///   buffers (e.g. Electron V8 sandbox `napi_no_external_buffers_allowed`).
pub(crate) fn with_scoped_byte_view<'env, L: ByteLease>(
  env: Env,
  mut lease: L,
  callback: Unknown<'env>,
  label: &str,
) -> napi::Result<Unknown<'env>> {
  let raw_env = env.raw();
  check_callback(raw_env, &callback, label)?;

  let len = lease.len();
  validate_byte_view_len(len, label)?;

  if len == 0 {
    let mut ab = ptr::null_mut();
    let mut ignored = ptr::null_mut();
    napi::check_status!(
      unsafe { sys::napi_create_arraybuffer(raw_env, 0, &mut ignored, &mut ab) },
      "{label}: failed to create empty ArrayBuffer"
    )?;
    let (call_status, result, pending_exc) = invoke_with_view(raw_env, callback.raw(), ab, 0);
    let scope_error = if is_arraybuffer_detached(raw_env, ab) {
      Some(format!(
        "{label}: callback detached or transferred the scoped ArrayBuffer; \
         scoped views cannot outlive {label}()"
      ))
    } else {
      let _ = detach_arraybuffer(raw_env, ab);
      None
    };
    drop(lease);
    return finish_invocation(
      raw_env,
      call_status,
      result,
      pending_exc,
      scope_error,
      label,
    );
  }

  let is_agile = lease.is_agile();
  let data_ptr = lease.as_mut_ptr();
  let slot = Rc::new(LeaseSlot {
    lease: RefCell::new(Some(lease)),
    finalized: Cell::new(false),
    creating: Cell::new(false),
    is_agile,
  });

  let mut ab = ptr::null_mut();
  let create_status = create_external_ab_with(&slot, |finalize_cb, hint| unsafe {
    sys::napi_create_external_arraybuffer(raw_env, data_ptr.cast(), len, finalize_cb, hint, &mut ab)
  });
  if create_status != sys::Status::napi_ok {
    if create_status == sys::Status::napi_no_external_buffers_allowed {
      return Err(napi::Error::from_reason(format!(
        "{label}: zero-copy external ArrayBuffers are disallowed in this JavaScript runtime \
         (for example Electron's V8 sandbox, napi_no_external_buffers_allowed); \
         use toBuffer() to copy bytes instead"
      )));
    }
    return Err(napi::Error::new(
      napi::Status::from(create_status),
      format!("{label}: failed to create zero-copy external ArrayBuffer"),
    ));
  }

  let (call_status, result, pending_exc) = invoke_with_view(raw_env, callback.raw(), ab, len);

  let mut scope_error = None;
  if !is_arraybuffer_detached(raw_env, ab) {
    if detach_arraybuffer(raw_env, ab) {
      // We detached `ab` ourselves after callback exit; no JS view can alias
      // the backing memory anymore, so release the native lease immediately.
      let _ = slot.lease.borrow_mut().take();
    } else {
      // Defensive: keep the lease alive inside `slot` until V8 runs
      // `finalize_lease` so use-after-free remains impossible.
      scope_error = Some(format!(
        "{label}: failed to detach zero-copy ArrayBuffer after callback exit"
      ));
    }
  } else {
    // The callback detached or transferred the scoped ArrayBuffer itself.
    // If V8 already ran `finalize_lease`, drop any remaining slot; otherwise
    // keep `lease` safely held by `finalize_lease` so any stashed transferred
    // buffer cannot UAF, and fail closed to enforce the scoped contract.
    if slot.finalized.get() {
      let _ = slot.lease.borrow_mut().take();
    }
    scope_error = Some(format!(
      "{label}: callback detached or transferred the scoped ArrayBuffer; \
       scoped views cannot outlive {label}()"
    ));
  }

  finish_invocation(
    raw_env,
    call_status,
    result,
    pending_exc,
    scope_error,
    label,
  )
}

fn finish_invocation<'env>(
  env: sys::napi_env,
  call_status: sys::napi_status,
  result: sys::napi_value,
  pending_exc: Option<sys::napi_value>,
  scope_error: Option<String>,
  label: &str,
) -> napi::Result<Unknown<'env>> {
  if let Some(exc) = pending_exc {
    let throw_status = unsafe { sys::napi_throw(env, exc) };
    if throw_status != sys::Status::napi_ok {
      return Err(napi::Error::new(
        napi::Status::from(throw_status),
        format!("{label}: failed to rethrow callback exception"),
      ));
    }
    return Err(napi::Error::new(
      napi::Status::PendingException,
      String::new(),
    ));
  }
  if call_status != sys::Status::napi_ok {
    return Err(napi::Error::new(
      napi::Status::from(call_status),
      format!("{label}: callback invocation failed"),
    ));
  }
  if let Some(reason) = scope_error {
    // Observe any rejected Promise returned alongside a scope violation so
    // Node does not crash with an unhandled rejection.
    let _ = crate::winrt_implementation::observe_rejected_promise(env, result);
    return Err(napi::Error::from_reason(reason));
  }
  crate::winrt_implementation::reject_promise_or_thenable(
    env,
    result,
    &format!("{label} callback"),
    "a synchronous value",
  )?;
  unsafe { Unknown::from_napi_value(env, result) }
}

/// Borrow a WinRT `IBuffer`'s initialized bytes as a scoped zero-copy
/// `Uint8Array` for the synchronous duration of `callback(view)`.
///
/// Acquires the `IBufferLease` inside a short `with_ref` scope that exits
/// before invoking JavaScript, so re-entrant `value.release()` calls inside
/// `callback` never alias an active `&DynWinRTValue` borrow.
#[napi(
  ts_generic_types = "T",
  ts_args_type = "value: DynWinRtValue, callback: (view: Uint8Array) => T extends PromiseLike<unknown> ? never : T",
  ts_return_type = "T"
)]
pub fn with_byte_view<'env>(
  env: Env,
  value: Unknown<'env>,
  callback: Unknown<'env>,
) -> napi::Result<Unknown<'env>> {
  let lease = unsafe {
    crate::native_class_ref::with_ref::<DynWinRTValue, _>(env.raw(), value.raw(), |raw| {
      let winrt = raw.checked_winrt_value()?;
      let agile = winrt.as_object().is_some_and(|obj| {
        let mut agile_ptr = ptr::null_mut();
        let hr = windows::core::Interface::query(
          &obj,
          &windows::core::imp::IAgileObject::IID,
          &mut agile_ptr,
        );
        if hr.is_ok() && !agile_ptr.is_null() {
          let _ = windows::core::IUnknown::from_raw(agile_ptr);
          true
        } else {
          false
        }
      });
      let lease = dynwinrt::acquire_ibuffer_lease(winrt)
        .map_err(|error| napi::Error::from_reason(error.message()))?;
      Ok(CheckedIBufferLease { lease, agile })
    })
  }?;
  with_scoped_byte_view(env, lease, callback, "withByteView")
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
  };

  struct CountingLease(Arc<AtomicUsize>);

  impl Drop for CountingLease {
    fn drop(&mut self) {
      self.0.fetch_add(1, Ordering::SeqCst);
    }
  }

  fn make_slot(drops: Arc<AtomicUsize>, is_agile: bool) -> Rc<LeaseSlot<CountingLease>> {
    Rc::new(LeaseSlot {
      lease: RefCell::new(Some(CountingLease(drops))),
      finalized: Cell::new(false),
      creating: Cell::new(false),
      is_agile,
    })
  }

  #[test]
  fn failed_external_ab_creation_without_finalizer_reclaims_once() {
    let drops = Arc::new(AtomicUsize::new(0));
    let slot = make_slot(Arc::clone(&drops), false);
    let status = create_external_ab_with(&slot, |_cb, _hint| {
      sys::Status::napi_no_external_buffers_allowed
    });
    assert_eq!(status, sys::Status::napi_no_external_buffers_allowed);
    assert_eq!(Rc::strong_count(&slot), 1);
    assert!(slot.finalized.get());
    assert_eq!(drops.load(Ordering::SeqCst), 1);
  }

  #[test]
  fn failed_external_ab_creation_with_eager_finalizer_does_not_double_reclaim() {
    let drops = Arc::new(AtomicUsize::new(0));
    let slot = make_slot(Arc::clone(&drops), false);
    let status = create_external_ab_with(&slot, |cb, hint| {
      // Simulate Node 18/24 invoking the finalizer before returning failure.
      unsafe { cb.unwrap()(ptr::null_mut(), ptr::null_mut(), hint) };
      sys::Status::napi_generic_failure
    });
    assert_eq!(status, sys::Status::napi_generic_failure);
    assert_eq!(Rc::strong_count(&slot), 1);
    assert!(slot.finalized.get());
    assert_eq!(drops.load(Ordering::SeqCst), 1);
  }

  #[test]
  fn validate_byte_view_len_enforces_host_ceiling() {
    assert!(validate_byte_view_len(0, "withByteView").is_ok());
    assert!(validate_byte_view_len(MAX_BYTE_VIEW_LEN, "withByteView").is_ok());
    #[cfg(target_pointer_width = "64")]
    assert!(validate_byte_view_len(MAX_BYTE_VIEW_LEN + 1, "withByteView").is_err());
  }

  #[test]
  fn escaped_non_agile_lease_quarantines_in_finalizer() {
    let drops = Arc::new(AtomicUsize::new(0));
    let slot = make_slot(Arc::clone(&drops), false);
    let hint = Rc::into_raw(Rc::clone(&slot)) as *mut c_void;
    unsafe { finalize_lease::<CountingLease>(ptr::null_mut(), ptr::null_mut(), hint) };
    assert!(slot.finalized.get());
    assert_eq!(Rc::strong_count(&slot), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
  }

  #[test]
  fn escaped_agile_lease_drops_in_finalizer() {
    let drops = Arc::new(AtomicUsize::new(0));
    let slot = make_slot(Arc::clone(&drops), true);
    let hint = Rc::into_raw(Rc::clone(&slot)) as *mut c_void;
    unsafe { finalize_lease::<CountingLease>(ptr::null_mut(), ptr::null_mut(), hint) };
    assert!(slot.finalized.get());
    assert_eq!(Rc::strong_count(&slot), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
  }
}
