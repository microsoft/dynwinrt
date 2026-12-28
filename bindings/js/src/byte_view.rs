// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Scoped zero-copy byte views over native WinRT buffer leases.
//!
//! `ByteLease` abstracts over native buffer leases (`dynwinrt::IBufferLease`
//! and `dynwinrt::MemoryBufferLease`) so every zero-copy view shares the same
//! detach-on-exit, transfer-safe lifetime, synchronous-return enforcement, and
//! V8-sandbox fail-closed handling.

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
use windows::core::{Interface, HRESULT};

const E_NOINTERFACE: HRESULT = HRESULT(0x80004002u32 as i32);

/// Upper pre-check ceiling (`i32::MAX`, matching `isize::MAX` on 32-bit `i686`
/// hosts) before requesting an external `ArrayBuffer`. Runtime-specific V8
/// ceilings (such as ~1 GiB on 32-bit Node 18 i686) are still enforced by
/// `napi_create_external_arraybuffer` / `napi_create_typedarray` on failure.
pub(crate) const MAX_BYTE_VIEW_LEN: usize = i32::MAX as usize;

/// An owned native byte lease whose backing allocation remains valid until
/// dropped.
pub(crate) trait ByteLease: Sized + 'static {
  fn as_mut_ptr(&mut self) -> *mut u8;
  fn len(&self) -> usize;
  /// Whether every underlying COM/native object implements `IAgileObject` (safe
  /// to close/release from any thread/apartment). Defaults to `false` (fail-safe).
  fn is_agile(&self) -> bool {
    false
  }
  /// Quarantine an escaped non-agile lease inside V8's finalizer without
  /// invoking COM `Close()`/`Release()` on an unknown or torn-down apartment.
  fn quarantine(self) {
    std::mem::forget(self);
  }
  /// Optional actionable hint appended to the V8-sandbox external-buffer error.
  fn sandbox_fallback_hint(&self) -> &'static str {
    ""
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

  fn sandbox_fallback_hint(&self) -> &'static str {
    "; use toBuffer() to copy bytes instead"
  }
}

struct CheckedMemoryBufferLease {
  lease: dynwinrt::MemoryBufferLease,
  agile: bool,
}

impl ByteLease for CheckedMemoryBufferLease {
  fn as_mut_ptr(&mut self) -> *mut u8 {
    self.lease.as_mut_ptr()
  }

  fn len(&self) -> usize {
    self.lease.len()
  }

  fn is_agile(&self) -> bool {
    self.agile
  }

  fn quarantine(self) {
    self.lease.quarantine();
  }
}

enum CheckedByteLease {
  IBuffer(CheckedIBufferLease),
  MemoryBuffer(CheckedMemoryBufferLease),
}

impl ByteLease for CheckedByteLease {
  fn as_mut_ptr(&mut self) -> *mut u8 {
    match self {
      Self::IBuffer(inner) => inner.as_mut_ptr(),
      Self::MemoryBuffer(inner) => inner.as_mut_ptr(),
    }
  }

  fn len(&self) -> usize {
    match self {
      Self::IBuffer(inner) => inner.len(),
      Self::MemoryBuffer(inner) => inner.len(),
    }
  }

  fn is_agile(&self) -> bool {
    match self {
      Self::IBuffer(inner) => inner.is_agile(),
      Self::MemoryBuffer(inner) => inner.is_agile(),
    }
  }

  fn quarantine(self) {
    match self {
      Self::IBuffer(inner) => inner.quarantine(),
      Self::MemoryBuffer(inner) => inner.quarantine(),
    }
  }

  fn sandbox_fallback_hint(&self) -> &'static str {
    match self {
      Self::IBuffer(inner) => inner.sandbox_fallback_hint(),
      Self::MemoryBuffer(inner) => inner.sandbox_fallback_hint(),
    }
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

impl<L> crate::apartment_owners::ApartmentOwner for LeaseSlot<L> {
  fn check(&self) -> napi::Result<()> {
    if self.lease.borrow().is_some() {
      return Err(napi::Error::from_reason(
        "Cannot leave the WinRT apartment with an active byte view",
      ));
    }
    Ok(())
  }
}

unsafe extern "C" fn finalize_lease<L: ByteLease>(
  _env: sys::napi_env,
  _finalize_data: *mut c_void,
  finalize_hint: *mut c_void,
) {
  if dynwinrt::diagnostics::catch_ffi_unwind(|| {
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
    // (via `ByteLease::quarantine`, which unregisters `MemoryBufferLease` tracking
    // without invoking COM `Close`/`Release`) so late COM calls cannot run on a
    // torn-down or wrong apartment.
    let taken = slot.lease.borrow_mut().take();
    if let Some(lease) = taken {
      if slot.creating.get() || slot.is_agile {
        drop(lease);
      } else {
        lease.quarantine();
      }
    }
  })
  .is_none()
  {
    dynwinrt::diagnostics::stderr_ln!("[dynwinrt] panic in byte-view lease finalizer");
  }
}

/// Transfer one `Rc<LeaseSlot<L>>` clone to an external ArrayBuffer creator
/// with strictly one-shot ownership reclaim if creation fails.
///
/// In Node 18/24, some `napi_create_external_arraybuffer` failure paths invoke
/// `finalize_lease` before returning a non-`napi_ok` status; checking
/// `slot.finalized` prevents double-reclaiming `hint`.
fn create_external_ab_with<L: ByteLease>(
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
  lease: L,
  callback: Unknown<'env>,
  label: &str,
) -> napi::Result<Unknown<'env>> {
  let raw_env = env.raw();
  let slot = Rc::new(LeaseSlot {
    is_agile: lease.is_agile(),
    lease: RefCell::new(Some(lease)),
    finalized: Cell::new(false),
    creating: Cell::new(false),
  });
  // Track the lease itself, not the source handle: a transferred backing
  // store can retain the lease even after release() or callback return.
  crate::apartment_owners::register(&slot);
  check_callback(raw_env, &callback, label)?;

  let len = slot.lease.borrow().as_ref().unwrap().len();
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
    drop(slot.lease.take());
    return finish_invocation(
      raw_env,
      call_status,
      result,
      pending_exc,
      scope_error,
      label,
    );
  }

  let (sandbox_hint, data_ptr) = {
    let mut borrow = slot.lease.borrow_mut();
    let lease = borrow.as_mut().unwrap();
    (lease.sandbox_fallback_hint(), lease.as_mut_ptr())
  };

  let mut ab = ptr::null_mut();
  let create_status = create_external_ab_with(&slot, |finalize_cb, hint| unsafe {
    sys::napi_create_external_arraybuffer(raw_env, data_ptr.cast(), len, finalize_cb, hint, &mut ab)
  });
  if create_status != sys::Status::napi_ok {
    if create_status == sys::Status::napi_no_external_buffers_allowed {
      return Err(napi::Error::from_reason(format!(
        "{label}: zero-copy external ArrayBuffers are disallowed in this JavaScript runtime \
         (for example Electron's V8 sandbox, napi_no_external_buffers_allowed){sandbox_hint}"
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

fn winrt_object_is_agile(winrt: &dynwinrt::WinRTValue) -> bool {
  winrt.as_object().is_some_and(|obj| {
    let mut agile_ptr = ptr::null_mut();
    let hr = unsafe {
      windows::core::Interface::query(&obj, &windows::core::imp::IAgileObject::IID, &mut agile_ptr)
    };
    if hr.is_ok() && !agile_ptr.is_null() {
      let _ = unsafe { windows::core::IUnknown::from_raw(agile_ptr) };
      true
    } else {
      false
    }
  })
}

/// Borrow a WinRT `IBuffer`, `IMemoryBuffer`, or `IMemoryBufferReference`'s
/// backing bytes as a scoped zero-copy `Uint8Array` for the synchronous
/// duration of `callback(view)`. Accepts a raw value or a projected wrapper with `_obj`.
///
/// Acquires the native lease inside a short `with_ref` scope that exits before
/// invoking JavaScript, so re-entrant `value.release()` calls inside `callback`
/// never alias an active `&DynWinRTValue` borrow.
#[napi(
  ts_generic_types = "T",
  ts_args_type = "value: DynWinRtValue | { readonly _obj: DynWinRtValue }, callback: (view: Uint8Array) => T extends PromiseLike<unknown> ? never : T",
  ts_return_type = "T"
)]
pub fn with_byte_view<'env>(
  env: Env,
  value: Unknown<'env>,
  callback: Unknown<'env>,
) -> napi::Result<Unknown<'env>> {
  let lease = {
    let _call = crate::initialization::NativeCallGuard::enter();
    crate::interop::with_native_value(env, &value, "withByteView", |raw| {
      let winrt = raw.clone_checked_winrt_value()?;
      let apartment_bound = raw.com_binding().is_some() || raw.has_apartment_bound_inputs();
      match dynwinrt::acquire_ibuffer_lease(&winrt) {
        Ok(lease) => Ok(CheckedByteLease::IBuffer(CheckedIBufferLease {
          lease,
          agile: !apartment_bound && winrt_object_is_agile(&winrt),
        })),
        Err(dynwinrt::Error::WindowsError(err)) if err.code() == E_NOINTERFACE => {
          let parent = raw.memory_buffer_parent().and_then(|weak| weak.upgrade());
          let lease = dynwinrt::acquire_memory_buffer_lease_with_parent(&winrt, parent.as_ref())
            .map_err(|error| crate::winrt_error::throw_dynwinrt(env, error))?;
          let agile = !apartment_bound && lease.is_agile();
          Ok(CheckedByteLease::MemoryBuffer(CheckedMemoryBufferLease {
            lease,
            agile,
          }))
        }
        Err(error) => Err(crate::winrt_error::throw_dynwinrt(env, error)),
      }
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

  struct CountingLease {
    drops: Arc<AtomicUsize>,
    quarantines: Arc<AtomicUsize>,
    agile: bool,
  }

  impl ByteLease for CountingLease {
    fn as_mut_ptr(&mut self) -> *mut u8 {
      std::ptr::NonNull::<u8>::dangling().as_ptr()
    }

    fn len(&self) -> usize {
      0
    }

    fn is_agile(&self) -> bool {
      self.agile
    }

    fn quarantine(self) {
      self.quarantines.fetch_add(1, Ordering::SeqCst);
      std::mem::forget(self);
    }
  }

  impl Drop for CountingLease {
    fn drop(&mut self) {
      self.drops.fetch_add(1, Ordering::SeqCst);
    }
  }

  fn make_slot(
    drops: Arc<AtomicUsize>,
    quarantines: Arc<AtomicUsize>,
    is_agile: bool,
  ) -> Rc<LeaseSlot<CountingLease>> {
    Rc::new(LeaseSlot {
      lease: RefCell::new(Some(CountingLease {
        drops,
        quarantines,
        agile: is_agile,
      })),
      finalized: Cell::new(false),
      creating: Cell::new(false),
      is_agile,
    })
  }

  #[test]
  fn failed_external_ab_creation_without_finalizer_reclaims_once() {
    let drops = Arc::new(AtomicUsize::new(0));
    let quarantines = Arc::new(AtomicUsize::new(0));
    let slot = make_slot(Arc::clone(&drops), Arc::clone(&quarantines), false);
    let status = create_external_ab_with(&slot, |_cb, _hint| {
      sys::Status::napi_no_external_buffers_allowed
    });
    assert_eq!(status, sys::Status::napi_no_external_buffers_allowed);
    assert_eq!(Rc::strong_count(&slot), 1);
    assert!(slot.finalized.get());
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(quarantines.load(Ordering::SeqCst), 0);
  }

  #[test]
  fn failed_external_ab_creation_with_eager_finalizer_does_not_double_reclaim() {
    let drops = Arc::new(AtomicUsize::new(0));
    let quarantines = Arc::new(AtomicUsize::new(0));
    let slot = make_slot(Arc::clone(&drops), Arc::clone(&quarantines), false);
    let status = create_external_ab_with(&slot, |cb, hint| {
      // Simulate Node 18/24 invoking the finalizer before returning failure.
      unsafe { cb.unwrap()(ptr::null_mut(), ptr::null_mut(), hint) };
      sys::Status::napi_generic_failure
    });
    assert_eq!(status, sys::Status::napi_generic_failure);
    assert_eq!(Rc::strong_count(&slot), 1);
    assert!(slot.finalized.get());
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(quarantines.load(Ordering::SeqCst), 0);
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
    let quarantines = Arc::new(AtomicUsize::new(0));
    let slot = make_slot(Arc::clone(&drops), Arc::clone(&quarantines), false);
    let hint = Rc::into_raw(Rc::clone(&slot)) as *mut c_void;
    unsafe { finalize_lease::<CountingLease>(ptr::null_mut(), ptr::null_mut(), hint) };
    assert!(slot.finalized.get());
    assert_eq!(Rc::strong_count(&slot), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    assert_eq!(quarantines.load(Ordering::SeqCst), 1);
  }

  #[test]
  fn escaped_agile_lease_drops_in_finalizer() {
    let drops = Arc::new(AtomicUsize::new(0));
    let quarantines = Arc::new(AtomicUsize::new(0));
    let slot = make_slot(Arc::clone(&drops), Arc::clone(&quarantines), true);
    let hint = Rc::into_raw(Rc::clone(&slot)) as *mut c_void;
    unsafe { finalize_lease::<CountingLease>(ptr::null_mut(), ptr::null_mut(), hint) };
    assert!(slot.finalized.get());
    assert_eq!(Rc::strong_count(&slot), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(quarantines.load(Ordering::SeqCst), 0);
  }
}
