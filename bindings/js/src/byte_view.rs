// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Scoped zero-copy byte views over native WinRT buffer leases.
//!
//! `ByteLease` abstracts over native buffer leases (`dynwinrt::IBufferLease`
//! today, and `IMemoryBuffer` leases once available) so every zero-copy view
//! shares the same detach-on-exit, transfer-safe lifetime, and V8-sandbox
//! fail-closed handling.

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

use crate::DynWinRTValue;

/// An owned native byte lease whose backing allocation remains valid until
/// dropped.
pub(crate) trait ByteLease: 'static {
  fn as_mut_ptr(&mut self) -> *mut u8;
  fn len(&self) -> usize;
}

impl ByteLease for dynwinrt::IBufferLease {
  fn as_mut_ptr(&mut self) -> *mut u8 {
    dynwinrt::IBufferLease::as_mut_ptr(self)
  }

  fn len(&self) -> usize {
    dynwinrt::IBufferLease::len(self)
  }
}

struct LeaseSlot<L> {
  lease: RefCell<Option<L>>,
  finalized: Cell<bool>,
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
  // Drop any lease not already reclaimed synchronously on callback exit (for
  // instance, if the callback transferred the external ArrayBuffer).
  let _ = slot.lease.borrow_mut().take();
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

fn invoke_with_view<'env>(
  env: sys::napi_env,
  callback: sys::napi_value,
  ab: sys::napi_value,
  len: usize,
  label: &str,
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
  let _ = label;
  (call_status, result, None)
}

/// Expose a zero-copy `Uint8Array` backed by `lease` for the synchronous
/// duration of `callback(view)`.
///
/// Safety guarantees:
/// - Rejects non-function and async/generator callbacks up front.
/// - Never creates a Rust `&mut [u8]` borrow across JS execution (so nested
///   views over the same buffer have no Rust aliasing UB).
/// - Unconditionally detaches the backing `ArrayBuffer` on callback exit
///   (normal return or throw) before dropping `lease`.
/// - If JS detached/transferred the `ArrayBuffer` inside the callback without
///   finalizing the backing store (e.g. ES2024 `ArrayBuffer.prototype.transfer`),
///   retains `lease` in the V8 finalizer instead of dropping it prematurely.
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
  if len == 0 {
    let mut ab = ptr::null_mut();
    let mut ignored = ptr::null_mut();
    napi::check_status!(
      unsafe { sys::napi_create_arraybuffer(raw_env, 0, &mut ignored, &mut ab) },
      "{label}: failed to create empty ArrayBuffer"
    )?;
    let (call_status, result, pending_exc) =
      invoke_with_view(raw_env, callback.raw(), ab, 0, label);
    let _ = detach_arraybuffer(raw_env, ab);
    drop(lease);
    return finish_invocation(raw_env, call_status, result, pending_exc, None, label);
  }

  let data_ptr = lease.as_mut_ptr();
  let slot = Rc::new(LeaseSlot {
    lease: RefCell::new(Some(lease)),
    finalized: Cell::new(false),
  });
  let hint = Rc::into_raw(Rc::clone(&slot)) as *mut c_void;

  let mut ab = ptr::null_mut();
  let create_status = unsafe {
    sys::napi_create_external_arraybuffer(
      raw_env,
      data_ptr.cast(),
      len,
      Some(finalize_lease::<L>),
      hint,
      &mut ab,
    )
  };
  if create_status != sys::Status::napi_ok {
    // Finalizer was never registered; reclaim our leaked Rc clone immediately.
    unsafe { drop(Rc::from_raw(hint as *const LeaseSlot<L>)) };
    let _ = slot.lease.borrow_mut().take();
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

  let (call_status, result, pending_exc) =
    invoke_with_view(raw_env, callback.raw(), ab, len, label);

  let mut detach_error = None;
  if !is_arraybuffer_detached(raw_env, ab) {
    if detach_arraybuffer(raw_env, ab) {
      // We detached `ab` ourselves after callback exit; no JS view can alias
      // the backing memory anymore, so release the native lease immediately.
      let _ = slot.lease.borrow_mut().take();
    } else {
      // Defensive: keep the lease alive inside `slot` until V8 runs
      // `finalize_lease` so use-after-free remains impossible.
      detach_error = Some(format!(
        "{label}: failed to detach zero-copy ArrayBuffer after callback exit"
      ));
    }
  } else if slot.finalized.get() {
    // The callback detached `ab` and V8 already ran `finalize_lease`.
    let _ = slot.lease.borrow_mut().take();
  }
  // Otherwise the callback detached/transferred `ab` without finalizing the
  // backing store yet; keep `lease` alive in `slot` until V8 finalizes it.

  finish_invocation(
    raw_env,
    call_status,
    result,
    pending_exc,
    detach_error,
    label,
  )
}

fn finish_invocation<'env>(
  env: sys::napi_env,
  call_status: sys::napi_status,
  result: sys::napi_value,
  pending_exc: Option<sys::napi_value>,
  detach_error: Option<String>,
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
  if let Some(reason) = detach_error {
    return Err(napi::Error::from_reason(reason));
  }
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
  ts_args_type = "value: DynWinRtValue, callback: (view: Uint8Array) => T",
  ts_return_type = "T"
)]
pub fn with_byte_view<'env>(
  env: Env,
  value: Unknown<'env>,
  callback: Unknown<'env>,
) -> napi::Result<Unknown<'env>> {
  let lease = unsafe {
    crate::native_class_ref::with_ref::<DynWinRTValue, _>(env.raw(), value.raw(), |raw| {
      dynwinrt::acquire_ibuffer_lease(raw.checked_winrt_value()?)
        .map_err(|error| napi::Error::from_reason(error.message()))
    })
  }?;
  with_scoped_byte_view(env, lease, callback, "withByteView")
}
