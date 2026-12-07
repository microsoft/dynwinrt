// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use napi::{
  bindgen_prelude::{ClassInstance, JavaScriptClassExt},
  sys, Env, JsValue,
};
use napi_derive::napi;
use sha2::{Digest, Sha256};
use std::{cell::Cell, io::Read, path::Path, ptr, sync::OnceLock, thread::ThreadId};

/// Single-threaded WinRT apartment (`RO_INIT_SINGLETHREADED`).
#[napi]
pub const RO_INIT_SINGLETHREADED: i32 = 0;

/// Multithreaded WinRT apartment (`RO_INIT_MULTITHREADED`).
#[napi]
pub const RO_INIT_MULTITHREADED: i32 = 1;

struct InitializedWinAppSdk {
  major: u32,
  minor: u32,
  bootstrap_dll_digest: Option<[u8; 32]>,
  context: dynwinrt::WinAppSdkContext,
}

static WINAPP_SDK: OnceLock<InitializedWinAppSdk> = OnceLock::new();

thread_local! {
  static WINUI_DISPATCHER_LOOP_ACTIVE: Cell<bool> = const { Cell::new(false) };
  static WINUI_DISPATCHER_LOOP_ENTERED: Cell<bool> = const { Cell::new(false) };
  static MANUAL_APARTMENT_DEPTH: Cell<usize> = const { Cell::new(0) };
  static MANAGED_APARTMENT_DEPTH: Cell<usize> = const { Cell::new(0) };
}

pub(crate) fn winui_dispatcher_loop_active() -> bool {
  WINUI_DISPATCHER_LOOP_ACTIVE.with(Cell::get)
}

pub(crate) fn winui_dispatcher_loop_exited() -> bool {
  WINUI_DISPATCHER_LOOP_ENTERED.with(Cell::get) && !winui_dispatcher_loop_active()
}

/// Add Windows App SDK to the process package graph without changing the calling thread's apartment.
#[napi]
pub fn init_winappsdk(
  env: Env,
  major: u32,
  minor: u32,
  bootstrap_dll_path: Option<String>,
) -> napi::Result<()> {
  let resolved_path = if let Some(path) = &bootstrap_dll_path {
    if path.trim().is_empty() || path.contains('\0') || !std::path::Path::new(path).is_file() {
      return Err(napi::Error::from_reason(
        "Windows App SDK bootstrapDllPath must name an existing DLL file",
      ));
    }
    Some(std::fs::canonicalize(path).map_err(|error| {
      napi::Error::from_reason(format!("Cannot resolve Bootstrap DLL {path}: {error}"))
    })?)
  } else {
    None
  };
  let dll_digest = resolved_path
    .as_deref()
    .map(bootstrap_digest)
    .transpose()
    .map_err(|error| napi::Error::from_reason(format!("Cannot read Bootstrap DLL: {error}")))?;
  if let Some(initialized) = WINAPP_SDK.get() {
    return ensure_winappsdk_request(initialized, major, minor, dll_digest.as_ref());
  }

  let context = dynwinrt::initialize_winappsdk_with_options(dynwinrt::WinAppSdkBootstrapOptions {
    major_version: major,
    minor_version: minor,
    build_version: 0,
    revision_version: 0,
    bootstrap_dll_path: resolved_path
      .as_ref()
      .map(|path| path.to_string_lossy().into_owned()),
  })
  .map_err(|e| crate::winrt_error::throw_windows(env, e))?;
  let initialized = InitializedWinAppSdk {
    major,
    minor,
    bootstrap_dll_digest: dll_digest,
    context,
  };

  match WINAPP_SDK.set(initialized) {
    Ok(()) => Ok(()),
    Err(_) => {
      ensure_winappsdk_request(WINAPP_SDK.get().unwrap(), major, minor, dll_digest.as_ref())
    }
  }
}

fn bootstrap_digest(path: &Path) -> std::io::Result<[u8; 32]> {
  let mut file = std::fs::File::open(path)?;
  let mut digest = Sha256::new();
  let mut buffer = [0; 16384];
  loop {
    let length = file.read(&mut buffer)?;
    if length == 0 {
      break;
    }
    digest.update(&buffer[..length]);
  }
  Ok(digest.finalize().into())
}

fn ensure_winappsdk_request(
  initialized: &InitializedWinAppSdk,
  major: u32,
  minor: u32,
  bootstrap_dll_digest: Option<&[u8; 32]>,
) -> napi::Result<()> {
  if initialized.major != major || initialized.minor != minor {
    return Err(napi::Error::from_reason(format!(
      "Windows App SDK is already initialized for {}.{}; cannot reinitialize for {major}.{minor}",
      initialized.major, initialized.minor
    )));
  }
  if let Some(digest) = bootstrap_dll_digest {
    if initialized.bootstrap_dll_digest.as_ref() != Some(digest) {
      return Err(napi::Error::from_reason(
        "Windows App SDK is already initialized with another Bootstrap DLL selection; \
         restart the process to select an explicit/generated DLL path. \
         Existing two-version-argument calls keep the original initialization.",
      ));
    }
  }
  Ok(())
}

/// Return the framework resources.pri path selected by initWinappsdk.
#[napi]
pub fn get_winappsdk_resource_pri_path(env: Env) -> napi::Result<String> {
  let initialized = WINAPP_SDK.get().ok_or_else(|| {
    napi::Error::from_reason(
      "Windows App SDK is not initialized; call initWinappsdk before requesting its resources",
    )
  })?;

  initialized
    .context
    .resource_pri_path()
    .map_err(|e| crate::winrt_error::throw_windows_with_message(env, &e, e.to_string()))
}

/// Register a directory to search when resolving regfree WinRT component DLLs
/// via `DllGetActivationFactory` fallback.
///
/// Registration is process-wide, idempotent (canonical case-insensitive
/// deduplication), and irreversible for the process lifetime. The path must
/// name an existing directory on the real filesystem (unpack DLLs out of any
/// Electron `.asar` archive before registering).
#[napi]
pub fn add_component_dll_directory(env: Env, path: String) -> napi::Result<()> {
  dynwinrt::add_component_dll_directory(&path)
    .map_err(|e| crate::winrt_error::throw_windows(env, e))
}

/// Return a snapshot of registered custom WinRT component DLL search
/// directories in registration order.
#[napi]
pub fn component_dll_directories() -> Vec<String> {
  dynwinrt::component_dll_directories()
    .into_iter()
    .map(|dir| dir.to_string_lossy().into_owned())
    .collect()
}

fn ro_init_type(apartment_type: Option<i32>) -> (windows::Win32::System::WinRT::RO_INIT_TYPE, i32) {
  use windows::Win32::System::WinRT::{
    RO_INIT_MULTITHREADED as WIN_RO_INIT_MTA, RO_INIT_SINGLETHREADED as WIN_RO_INIT_STA,
  };
  match apartment_type.unwrap_or(RO_INIT_MULTITHREADED) {
    0 => (WIN_RO_INIT_STA, RO_INIT_SINGLETHREADED),
    _ => (WIN_RO_INIT_MTA, RO_INIT_MULTITHREADED),
  }
}

fn enter_managed_apartment(env: Env, apartment_type: Option<i32>) -> napi::Result<i32> {
  use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
  use windows::Win32::System::WinRT::RoInitialize;

  let (init_type, normalized) = ro_init_type(apartment_type);
  // Both S_OK and S_FALSE (same apartment model already initialized, e.g. Electron STA
  // or repeated roInitialize(1)) return Ok(()) and increment the thread's COM init count.
  // Incompatible modes (RPC_E_CHANGED_MODE) and other failures return Err without
  // incrementing the init count and must be surfaced with their HRESULT.
  if let Err(error) = unsafe { RoInitialize(init_type) } {
    let code_u32 = error.code().0 as u32;
    let message = if error.code() == RPC_E_CHANGED_MODE {
      format!(
        "RoInitialize failed (0x{code_u32:08X}: {}): thread is already initialized with a different COM/WinRT apartment model",
        error.message()
      )
    } else {
      format!(
        "RoInitialize failed (0x{code_u32:08X}: {})",
        error.message()
      )
    };
    return Err(crate::winrt_error::throw_windows_with_message(
      env, &error, message,
    ));
  }
  MANAGED_APARTMENT_DEPTH.with(|depth| depth.set(depth.get() + 1));
  Ok(normalized)
}

fn leave_managed_apartment(operation: &str) -> napi::Result<()> {
  use windows::Win32::System::WinRT::RoUninitialize;

  if dynwinrt::com::borrowed::callbacks_suppressed() {
    return Err(napi::Error::from_reason(format!(
      "{operation} cannot run during a native borrowed-copy transaction"
    )));
  }
  let depth = MANAGED_APARTMENT_DEPTH.with(Cell::get);
  if depth == 0 {
    return Err(napi::Error::from_reason(
      "No active dynwinrt RoInitialize lease remains on this thread",
    ));
  }
  if depth == 1 {
    // Synchronously poll any retained unobservable cancelled ops and release
    // terminal retained COM references on this apartment thread BEFORE checking
    // the pending-cancel teardown guard.
    crate::async_promise::prune_retained_cancelled_for_current_thread();
    if crate::async_promise::has_unsettled_cancelled_ops_for_thread(std::thread::current().id()) {
      return Err(napi::Error::from_reason(format!(
        "Cannot leave the WinRT apartment via {operation} while a cancelled WinRT async operation on this thread is still winding down; await waitTerminal() and retry"
      )));
    }
    // Close the TOCTOU window where an operation settles between the first
    // prune and the unsettled check: prune again and fail closed if any
    // retained COM reference still remains on this apartment thread.
    crate::async_promise::prune_retained_cancelled_for_current_thread();
    if crate::async_promise::has_retained_cancelled_ops_for_current_thread() {
      return Err(napi::Error::from_reason(format!(
        "Cannot leave the WinRT apartment via {operation} while a cancelled WinRT async operation on this thread still holds an unreleased COM reference; await waitTerminal() and retry"
      )));
    }
  }
  MANAGED_APARTMENT_DEPTH.with(|state| state.set(depth - 1));
  unsafe { RoUninitialize() };
  Ok(())
}

/// Initialize the Windows Runtime on the calling thread (`0` = STA, `1` = MTA, default `1`).
///
/// Re-entering the same apartment model (`S_FALSE`) succeeds and balances with
/// `roUninitialize()`. Requesting an incompatible apartment model fails with
/// `RPC_E_CHANGED_MODE` (`error.hresult === -2147417850`).
#[napi]
pub fn ro_initialize(env: Env, apartment_type: Option<i32>) -> napi::Result<()> {
  enter_managed_apartment(env, apartment_type)?;
  MANUAL_APARTMENT_DEPTH.with(|depth| depth.set(depth.get() + 1));
  Ok(())
}

/// Balance one successful `roInitialize()` call on the calling thread.
///
/// Throws if no matching `roInitialize()` lease is active on this thread, or if
/// leaving the final managed apartment while a cancelled WinRT async operation
/// on this thread is still winding down.
#[napi]
pub fn ro_uninitialize() -> napi::Result<()> {
  let depth = MANUAL_APARTMENT_DEPTH.with(Cell::get);
  if depth == 0 {
    return Err(napi::Error::from_reason(
      "roUninitialize() requires a matching successful roInitialize() on this thread",
    ));
  }
  leave_managed_apartment("roUninitialize()")?;
  MANUAL_APARTMENT_DEPTH.with(|state| state.set(depth - 1));
  Ok(())
}

native_class! {
  /// Explicit disposable lease for a WinRT apartment entered via `enterRoApartment()`.
  ///
  /// Call `dispose()` (or use `using apt = enterRoApartment(...)`) on the creating
  /// thread to balance `RoInitialize` with `RoUninitialize`.
  pub struct DynWinRtApartment {
    apartment_type: i32,
    active: bool,
    owner_thread: ThreadId,
  }
}

#[napi]
impl DynWinRtApartment {
  #[napi(getter)]
  pub fn apartment_type(&self) -> i32 {
    self.apartment_type
  }

  #[napi(getter)]
  pub fn disposed(&self) -> bool {
    !self.active
  }

  /// Uninitialize this apartment lease on its owning thread. Idempotent once disposed.
  #[napi]
  pub fn dispose(&mut self) -> napi::Result<()> {
    if std::thread::current().id() != self.owner_thread {
      return Err(napi::Error::from_reason(
        "DynWinRtApartment.dispose() must run on the OS thread where enterRoApartment() was called",
      ));
    }
    if !self.active {
      return Ok(());
    }
    leave_managed_apartment("DynWinRtApartment.dispose()")?;
    self.active = false;
    Ok(())
  }
}

fn attach_symbol_dispose(env: Env, instance: sys::napi_value) -> napi::Result<()> {
  let raw_env = env.raw();
  let mut global = ptr::null_mut();
  crate::napi_status("napi_get_global(Symbol.dispose)", unsafe {
    sys::napi_get_global(raw_env, &mut global)
  })?;
  let mut symbol_ctor = ptr::null_mut();
  crate::napi_status("napi_get_named_property(Symbol)", unsafe {
    sys::napi_get_named_property(raw_env, global, c"Symbol".as_ptr(), &mut symbol_ctor)
  })?;
  let mut ctor_type = sys::ValueType::napi_undefined;
  crate::napi_status("napi_typeof(Symbol)", unsafe {
    sys::napi_typeof(raw_env, symbol_ctor, &mut ctor_type)
  })?;
  if !matches!(
    ctor_type,
    sys::ValueType::napi_function | sys::ValueType::napi_object
  ) {
    return Ok(());
  }
  let mut dispose_sym = ptr::null_mut();
  crate::napi_status("napi_get_named_property(Symbol.dispose)", unsafe {
    sys::napi_get_named_property(raw_env, symbol_ctor, c"dispose".as_ptr(), &mut dispose_sym)
  })?;
  let mut sym_type = sys::ValueType::napi_undefined;
  crate::napi_status("napi_typeof(Symbol.dispose)", unsafe {
    sys::napi_typeof(raw_env, dispose_sym, &mut sym_type)
  })?;
  if sym_type != sys::ValueType::napi_symbol {
    return Ok(());
  }
  let mut proto = ptr::null_mut();
  crate::napi_status("napi_get_prototype(DynWinRtApartment)", unsafe {
    sys::napi_get_prototype(raw_env, instance, &mut proto)
  })?;
  let mut has_own = false;
  crate::napi_status("napi_has_own_property(Symbol.dispose)", unsafe {
    sys::napi_has_own_property(raw_env, proto, dispose_sym, &mut has_own)
  })?;
  if has_own {
    return Ok(());
  }
  let mut dispose_fn = ptr::null_mut();
  crate::napi_status("napi_get_named_property(dispose)", unsafe {
    sys::napi_get_named_property(raw_env, proto, c"dispose".as_ptr(), &mut dispose_fn)
  })?;
  let descriptor = sys::napi_property_descriptor {
    utf8name: ptr::null(),
    name: dispose_sym,
    method: None,
    getter: None,
    setter: None,
    value: dispose_fn,
    attributes: sys::PropertyAttributes::writable | sys::PropertyAttributes::configurable,
    data: ptr::null_mut(),
  };
  crate::napi_status("napi_define_properties(Symbol.dispose)", unsafe {
    sys::napi_define_properties(raw_env, proto, 1, &descriptor)
  })?;
  Ok(())
}

/// Enter a WinRT apartment (`0` = STA, `1` = MTA, default `1`) and return an
/// explicitly disposable lease supporting `dispose()` and `[Symbol.dispose]()`.
///
/// Disposal is explicit (not GC-driven): call `dispose()` or use `using` on the
/// creating thread so `RoUninitialize()` runs deterministically after native
/// references are released rather than during arbitrary V8 garbage collection.
#[napi]
pub fn enter_ro_apartment<'env>(
  env: &'env Env,
  apartment_type: Option<i32>,
) -> napi::Result<ClassInstance<'env, DynWinRtApartment>> {
  let normalized = enter_managed_apartment(*env, apartment_type)?;
  let apartment = DynWinRtApartment {
    apartment_type: normalized,
    active: true,
    owner_thread: std::thread::current().id(),
  };
  let mut instance = match apartment.into_instance(env) {
    Ok(instance) => instance,
    Err(error) => {
      let _ = leave_managed_apartment("enterRoApartment()");
      return Err(error);
    }
  };
  if let Err(error) = attach_symbol_dispose(*env, instance.as_object(env).raw()) {
    let _ = instance.dispose();
    return Err(error);
  }
  Ok(instance)
}

pub(crate) fn set_winui_dispatcher_loop_active(active: bool) {
  if active {
    WINUI_DISPATCHER_LOOP_ENTERED.with(|state| state.set(true));
  }
  WINUI_DISPATCHER_LOOP_ACTIVE.with(|state| state.set(active));
}

#[cfg(test)]
mod bootstrap_tests {
  use super::*;

  #[test]
  fn explicit_dll_identity_cannot_bypass_the_native_success_cache() {
    let initialized = InitializedWinAppSdk {
      major: 2,
      minor: 5,
      bootstrap_dll_digest: Some([1; 32]),
      context: dynwinrt::WinAppSdkContext {},
    };
    assert!(ensure_winappsdk_request(&initialized, 2, 5, Some(&[1; 32])).is_ok());
    assert!(ensure_winappsdk_request(&initialized, 2, 5, Some(&[2; 32])).is_err());
    assert!(ensure_winappsdk_request(&initialized, 2, 6, Some(&[1; 32])).is_err());
    assert!(ensure_winappsdk_request(&initialized, 2, 5, None).is_ok());
  }

  #[test]
  fn legacy_calls_keep_version_only_cache_semantics() {
    let initialized = InitializedWinAppSdk {
      major: 2,
      minor: 5,
      bootstrap_dll_digest: None,
      context: dynwinrt::WinAppSdkContext {},
    };
    assert!(ensure_winappsdk_request(&initialized, 2, 5, None).is_ok());
    assert!(ensure_winappsdk_request(&initialized, 2, 6, None).is_err());
    assert!(ensure_winappsdk_request(&initialized, 2, 5, Some(&[1; 32])).is_err());
  }
}
