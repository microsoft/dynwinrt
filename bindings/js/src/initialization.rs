// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use napi::{
  bindgen_prelude::{Array, BigInt, ClassInstance, FromNapiValue, JavaScriptClassExt, Unknown},
  sys, Env, JsValue, ValueType,
};
use napi_derive::napi;
use sha2::{Digest, Sha256};
use std::{cell::Cell, io::Read, path::Path, ptr, sync::Mutex, thread::ThreadId};

/// Single-threaded WinRT apartment (`RO_INIT_SINGLETHREADED`).
#[napi]
pub const RO_INIT_SINGLETHREADED: i32 = 0;

/// Multithreaded WinRT apartment (`RO_INIT_MULTITHREADED`).
#[napi]
pub const RO_INIT_MULTITHREADED: i32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
struct WinAppSdkRequestKey {
  major: u32,
  minor: u32,
  version_tag: Option<String>,
  min_version: Option<u64>,
  options: u32,
  bootstrap_dll_digest: Option<[u8; 32]>,
}

trait WinAppSdkLease {
  fn shutdown(&self) -> windows::core::Result<()>;
}

impl WinAppSdkLease for dynwinrt::WinAppSdkContext {
  fn shutdown(&self) -> windows::core::Result<()> {
    self.shutdown()
  }
}

struct GlobalWinAppSdk<L: WinAppSdkLease> {
  request: WinAppSdkRequestKey,
  leases: Vec<L>,
}

fn shutdown_global_winappsdk<L: WinAppSdkLease>(
  slot: &Mutex<Option<GlobalWinAppSdk<L>>>,
) -> windows::core::Result<()> {
  let existing = {
    let mut guard = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.take()
  };
  if let Some(initialized) = existing {
    for lease in initialized.leases {
      lease.shutdown()?;
    }
  }
  Ok(())
}

static WINAPP_SDK: Mutex<Option<GlobalWinAppSdk<dynwinrt::WinAppSdkContext>>> = Mutex::new(None);

thread_local! {
  static WINUI_DISPATCHER_LOOP_ACTIVE: Cell<bool> = const { Cell::new(false) };
  static WINUI_DISPATCHER_LOOP_ENTERED: Cell<bool> = const { Cell::new(false) };
  static MANUAL_APARTMENT_DEPTH: Cell<usize> = const { Cell::new(0) };
  // RoInitialize and CoInitializeEx share the thread's native apartment count.
  static MANAGED_APARTMENT_DEPTH: Cell<usize> = const { Cell::new(0) };
  static LEAVING: Cell<bool> = const { Cell::new(false) };
  static SYNC_CALLBACK_DEPTH: Cell<usize> = const { Cell::new(0) };
  static NATIVE_CALL_DEPTH: Cell<usize> = const { Cell::new(0) };
  static APARTMENT_GENERATION: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn winui_dispatcher_loop_active() -> bool {
  WINUI_DISPATCHER_LOOP_ACTIVE.with(Cell::get)
}

pub(crate) fn winui_dispatcher_loop_exited() -> bool {
  WINUI_DISPATCHER_LOOP_ENTERED.with(Cell::get) && !winui_dispatcher_loop_active()
}

fn normalize_version_tag(tag: Option<String>) -> Option<String> {
  tag.filter(|value| !value.is_empty())
}

fn parse_js_min_version(value: Option<Unknown<'_>>) -> napi::Result<Option<u64>> {
  let Some(value) = value else {
    return Ok(None);
  };
  match value.get_type()? {
    ValueType::Undefined | ValueType::Null => Ok(None),
    ValueType::BigInt => {
      let bigint = unsafe { BigInt::from_napi_value(value.value().env, value.raw()) }?;
      let (negative, bits, lossless) = bigint.get_u64();
      if negative || !lossless {
        return Err(napi::Error::new(
          napi::Status::InvalidArg,
          "minVersion: bigint must fit in an unsigned 64-bit PACKAGE_VERSION",
        ));
      }
      Ok(Some(bits))
    }
    ValueType::Number => {
      let mut number = 0.0;
      napi::check_status!(
        unsafe { sys::napi_get_value_double(value.value().env, value.raw(), &mut number) },
        "minVersion: failed to read number"
      )?;
      if !number.is_finite()
        || number < 0.0
        || number.fract() != 0.0
        || number > 9_007_199_254_740_991.0
      {
        return Err(napi::Error::new(
          napi::Status::InvalidArg,
          "minVersion: number must be a non-negative safe integer; use bigint for larger values",
        ));
      }
      Ok(Some(number as u64))
    }
    ValueType::String => {
      let text = unsafe { String::from_napi_value(value.value().env, value.raw()) }?;
      dynwinrt::parse_package_version(&text)
        .map(Some)
        .map_err(|error| napi::Error::new(napi::Status::InvalidArg, error.message()))
    }
    ValueType::Object => {
      let raw_env = value.value().env;
      let mut is_array = false;
      napi::check_status!(
        unsafe { sys::napi_is_array(raw_env, value.raw(), &mut is_array) },
        "minVersion: failed to inspect array"
      )?;
      if !is_array {
        return Err(napi::Error::new(
          napi::Status::InvalidArg,
          "minVersion must be a bigint, number, 'major.minor.build.revision' string, or 4-element tuple",
        ));
      }
      let array = unsafe { Array::from_napi_value(raw_env, value.raw()) }?;
      if array.len() != 4 {
        return Err(napi::Error::new(
          napi::Status::InvalidArg,
          "minVersion tuple must have exactly 4 components: [major, minor, build, revision]",
        ));
      }
      let mut parts = [0u16; 4];
      for (index, slot) in parts.iter_mut().enumerate() {
        let elem: Unknown = array.get(index as u32)?.ok_or_else(|| {
          napi::Error::new(
            napi::Status::InvalidArg,
            "minVersion tuple elements must be integers between 0 and 65535",
          )
        })?;
        if elem.get_type()? != ValueType::Number {
          return Err(napi::Error::new(
            napi::Status::InvalidArg,
            "minVersion tuple elements must be integers between 0 and 65535",
          ));
        }
        let mut number = 0.0;
        napi::check_status!(
          unsafe { sys::napi_get_value_double(raw_env, elem.raw(), &mut number) },
          "minVersion: failed to read tuple element"
        )?;
        *slot = crate::js_numbers::js_u16(number, "minVersion")?;
      }
      Ok(Some(dynwinrt::pack_package_version(
        parts[0], parts[1], parts[2], parts[3],
      )))
    }
    _ => Err(napi::Error::new(
      napi::Status::InvalidArg,
      "minVersion must be a bigint, number, 'major.minor.build.revision' string, or 4-element tuple",
    )),
  }
}

fn parse_js_bootstrap_options(value: Option<Unknown<'_>>) -> napi::Result<u32> {
  let Some(value) = value else {
    return Ok(dynwinrt::WinAppSdkInitializeOptions::NONE);
  };
  match value.get_type()? {
    ValueType::Undefined | ValueType::Null => Ok(dynwinrt::WinAppSdkInitializeOptions::NONE),
    ValueType::Number => {
      let mut number = 0.0;
      napi::check_status!(
        unsafe { sys::napi_get_value_double(value.value().env, value.raw(), &mut number) },
        "options: failed to read flag mask"
      )?;
      crate::js_numbers::js_u32(number, "options")
    }
    _ => Err(napi::Error::new(
      napi::Status::InvalidArg,
      "options must be a non-negative 32-bit integer flag mask",
    )),
  }
}

fn resolve_bootstrap_dll_path(
  bootstrap_dll_path: Option<String>,
) -> napi::Result<(Option<std::path::PathBuf>, Option<[u8; 32]>)> {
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
  Ok((resolved_path, dll_digest))
}

/// Add Windows App SDK to the process package graph without changing the calling thread's apartment.
#[napi]
pub fn init_winappsdk(
  env: Env,
  major: f64,
  minor: f64,
  bootstrap_dll_path: Option<String>,
  version_tag: Option<String>,
  min_version: Option<Unknown>,
  options: Option<Unknown>,
) -> napi::Result<()> {
  let major = u32::from(crate::js_numbers::js_u16(major, "major")?);
  let minor = u32::from(crate::js_numbers::js_u16(minor, "minor")?);
  let version_tag = normalize_version_tag(version_tag);
  let min_version = parse_js_min_version(min_version)?;
  let options_flags = parse_js_bootstrap_options(options)?;
  let (resolved_path, dll_digest) = resolve_bootstrap_dll_path(bootstrap_dll_path)?;

  let request = WinAppSdkRequestKey {
    major,
    minor,
    version_tag: version_tag.clone(),
    min_version,
    options: options_flags,
    bootstrap_dll_digest: dll_digest,
  };

  {
    let guard = WINAPP_SDK
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(initialized) = guard.as_ref() {
      return ensure_winappsdk_request(&initialized.request, &request);
    }
  }

  let context = dynwinrt::initialize_winappsdk_with_options(dynwinrt::WinAppSdkBootstrapOptions {
    major_version: major,
    minor_version: minor,
    build_version: 0,
    revision_version: 0,
    version_tag,
    min_version,
    options: options_flags,
    bootstrap_dll_path: resolved_path
      .as_ref()
      .map(|path| path.to_string_lossy().into_owned()),
  })
  .map_err(|e| crate::winrt_error::throw_windows(env, e))?;

  let mut guard = WINAPP_SDK
    .lock()
    .unwrap_or_else(|poisoned| poisoned.into_inner());
  if let Some(initialized) = guard.as_ref() {
    let check = ensure_winappsdk_request(&initialized.request, &request);
    drop(guard);
    crate::value::clear_activation_factory_cache_for_current_thread();
    let _ = context.shutdown();
    return check;
  }
  *guard = Some(GlobalWinAppSdk {
    request,
    leases: vec![context],
  });
  Ok(())
}

/// Shut down the active global `initWinappsdk()` bootstrap lease via `MddBootstrapShutdown()`.
///
/// Safe and idempotent when no global `initWinappsdk()` lease is active; never
/// disposes scoped `DynWinRtWinAppSdkContext` leases created via `enterWinappsdk()`.
#[napi]
pub fn shutdown_winappsdk(env: Env) -> napi::Result<()> {
  crate::value::clear_activation_factory_cache_for_current_thread();
  shutdown_global_winappsdk(&WINAPP_SDK).map_err(|e| crate::winrt_error::throw_windows(env, e))
}

native_class! {
  /// Explicitly disposable lease for a Windows App SDK bootstrap initialization
  /// entered via `enterWinappsdk()`.
  ///
  /// Call `shutdown()` / `dispose()` (or use `using ctx = enterWinappsdk(...)`)
  /// to call `MddBootstrapShutdown()`. Disposal is explicit (not GC-driven).
  pub struct DynWinRtWinAppSdkContext {
    context: Mutex<Option<dynwinrt::WinAppSdkContext>>,
  }
}

#[napi]
impl DynWinRtWinAppSdkContext {
  #[napi(getter)]
  pub fn disposed(&self) -> bool {
    let guard = self
      .context
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
      .as_ref()
      .is_none_or(dynwinrt::WinAppSdkContext::is_shutdown)
  }

  #[napi]
  pub fn resource_pri_path(&self, env: Env) -> napi::Result<String> {
    let guard = self
      .context
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(context) = guard.as_ref() else {
      return Err(napi::Error::from_reason(
        "Windows App SDK bootstrap context has been shut down",
      ));
    };
    context
      .resource_pri_path()
      .map_err(|e| crate::winrt_error::throw_windows_with_message(env, &e, e.to_string()))
  }

  /// Shut down this Windows App SDK bootstrap lease via `MddBootstrapShutdown()`. Idempotent.
  #[napi]
  pub fn shutdown(&self, env: Env) -> napi::Result<()> {
    let existing = {
      let mut guard = self
        .context
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
      guard.take()
    };
    if let Some(context) = existing {
      crate::value::clear_activation_factory_cache_for_current_thread();
      context
        .shutdown()
        .map_err(|e| crate::winrt_error::throw_windows(env, e))?;
    }
    Ok(())
  }

  /// Alias for `shutdown()` supporting explicit disposal and `[Symbol.dispose]()`.
  #[napi]
  pub fn dispose(&self, env: Env) -> napi::Result<()> {
    self.shutdown(env)
  }
}

/// Initialize the Windows App SDK bootstrap and return an explicitly disposable
/// `DynWinRtWinAppSdkContext` supporting `shutdown()`, `dispose()`, and `[Symbol.dispose]()`.
#[napi]
pub fn enter_winappsdk<'env>(
  env: &'env Env,
  major: f64,
  minor: f64,
  bootstrap_dll_path: Option<String>,
  version_tag: Option<String>,
  min_version: Option<Unknown<'env>>,
  options: Option<Unknown<'env>>,
) -> napi::Result<ClassInstance<'env, DynWinRtWinAppSdkContext>> {
  let major = u32::from(crate::js_numbers::js_u16(major, "major")?);
  let minor = u32::from(crate::js_numbers::js_u16(minor, "minor")?);
  let version_tag = normalize_version_tag(version_tag);
  let min_version = parse_js_min_version(min_version)?;
  let options_flags = parse_js_bootstrap_options(options)?;
  let (resolved_path, _dll_digest) = resolve_bootstrap_dll_path(bootstrap_dll_path)?;

  let context = dynwinrt::initialize_winappsdk_with_options(dynwinrt::WinAppSdkBootstrapOptions {
    major_version: major,
    minor_version: minor,
    build_version: 0,
    revision_version: 0,
    version_tag,
    min_version,
    options: options_flags,
    bootstrap_dll_path: resolved_path
      .as_ref()
      .map(|path| path.to_string_lossy().into_owned()),
  })
  .map_err(|e| crate::winrt_error::throw_windows(*env, e))?;

  let wrapper = DynWinRtWinAppSdkContext {
    context: Mutex::new(Some(context)),
  };
  let instance = wrapper.into_instance(env)?;
  if let Err(error) = attach_symbol_dispose(*env, instance.as_object(env).raw()) {
    let _ = instance.shutdown(*env);
    return Err(error);
  }
  Ok(instance)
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
  initialized: &WinAppSdkRequestKey,
  requested: &WinAppSdkRequestKey,
) -> napi::Result<()> {
  if initialized.major != requested.major || initialized.minor != requested.minor {
    return Err(napi::Error::from_reason(format!(
      "Windows App SDK is already initialized for {}.{}; cannot reinitialize for {}.{}",
      initialized.major, initialized.minor, requested.major, requested.minor
    )));
  }
  if initialized.version_tag != requested.version_tag {
    return Err(napi::Error::from_reason(
      "Windows App SDK is already initialized with a different versionTag; call shutdownWinappsdk() first to reinitialize",
    ));
  }
  if initialized.min_version.unwrap_or(0) != requested.min_version.unwrap_or(0) {
    return Err(napi::Error::from_reason(
      "Windows App SDK is already initialized with a different minVersion; call shutdownWinappsdk() first to reinitialize",
    ));
  }
  if initialized.options != requested.options {
    return Err(napi::Error::from_reason(
      "Windows App SDK is already initialized with different options; call shutdownWinappsdk() first to reinitialize",
    ));
  }
  if let Some(digest) = requested.bootstrap_dll_digest.as_ref() {
    if initialized.bootstrap_dll_digest.as_ref() != Some(digest) {
      return Err(napi::Error::from_reason(
        "Windows App SDK is already initialized with another Bootstrap DLL selection; \
         call shutdownWinappsdk() or restart the process to select an explicit/generated DLL path. \
         Existing two-version-argument calls keep the original initialization.",
      ));
    }
  }
  Ok(())
}

/// Return the active Windows App SDK framework `resources.pri` path from the
/// current process package graph (works with both `initWinappsdk()` and `enterWinappsdk()`).
#[napi]
pub fn get_winappsdk_resource_pri_path(env: Env) -> napi::Result<String> {
  resolve_winappsdk_resource_pri_path_with(dynwinrt::winappsdk_resource_pri_path)
    .map_err(|e| crate::winrt_error::throw_windows_with_message(env, &e, e.to_string()))
}

fn resolve_winappsdk_resource_pri_path_with(
  lookup: impl FnOnce() -> windows::core::Result<String>,
) -> windows::core::Result<String> {
  lookup()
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

pub(crate) fn managed_apartment_active() -> bool {
  MANAGED_APARTMENT_DEPTH.get() != 0
}

pub(crate) fn apartment_generation() -> Option<u64> {
  managed_apartment_active().then(|| APARTMENT_GENERATION.get())
}

pub(crate) struct NativeCallGuard;

impl NativeCallGuard {
  pub(crate) fn enter() -> Self {
    NATIVE_CALL_DEPTH.set(NATIVE_CALL_DEPTH.get() + 1);
    Self
  }
}

impl Drop for NativeCallGuard {
  fn drop(&mut self) {
    NATIVE_CALL_DEPTH.set(NATIVE_CALL_DEPTH.get() - 1);
  }
}

pub(crate) struct SyncCallbackGuard;

impl SyncCallbackGuard {
  pub(crate) fn enter() -> Self {
    SYNC_CALLBACK_DEPTH.set(SYNC_CALLBACK_DEPTH.get() + 1);
    Self
  }
}

impl Drop for SyncCallbackGuard {
  fn drop(&mut self) {
    SYNC_CALLBACK_DEPTH.set(SYNC_CALLBACK_DEPTH.get() - 1);
  }
}

struct LeaveGuard;
impl Drop for LeaveGuard {
  fn drop(&mut self) {
    LEAVING.set(false);
  }
}

pub(crate) fn ensure_not_leaving() -> napi::Result<()> {
  if LEAVING.get() {
    return Err(napi::Error::from_reason(
      "COM/WinRT apartment teardown cannot be reentered",
    ));
  }
  Ok(())
}

fn enter_managed_apartment(env: Env, apartment_type: Option<i32>) -> napi::Result<i32> {
  use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
  use windows::Win32::System::WinRT::RoInitialize;

  ensure_not_leaving()?;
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
  record_managed_apartment_enter();
  Ok(normalized)
}

pub(crate) fn record_managed_apartment_enter() {
  if !managed_apartment_active() {
    APARTMENT_GENERATION.set(APARTMENT_GENERATION.get().wrapping_add(1));
  }
  MANAGED_APARTMENT_DEPTH.with(|depth| depth.set(depth.get() + 1));
}

fn leave_managed_apartment(operation: &str) -> napi::Result<()> {
  use windows::Win32::System::WinRT::RoUninitialize;

  leave_managed_apartment_with(operation, || {
    unsafe { RoUninitialize() };
    Ok(())
  })
}

pub(crate) fn leave_managed_apartment_with(
  operation: &str,
  uninit: impl FnOnce() -> napi::Result<()>,
) -> napi::Result<()> {
  ensure_not_leaving()?;
  LEAVING.set(true);
  let _guard = LeaveGuard;
  if dynwinrt::com::borrowed::callbacks_suppressed() {
    return Err(napi::Error::from_reason(format!(
      "{operation} cannot run during a native borrowed-copy transaction"
    )));
  }
  let depth = MANAGED_APARTMENT_DEPTH.with(Cell::get);
  if depth == 0 {
    return Err(napi::Error::from_reason(
      "No active dynwinrt COM/WinRT apartment lease remains on this thread",
    ));
  }
  if depth == 1 {
    if SYNC_CALLBACK_DEPTH.get() != 0 {
      return Err(napi::Error::from_reason(format!(
        "{operation} cannot leave the COM/WinRT apartment during a synchronous native callback"
      )));
    }
    if NATIVE_CALL_DEPTH.get() != 0 {
      return Err(napi::Error::from_reason(format!(
        "{operation} cannot leave the COM/WinRT apartment during an active native call"
      )));
    }
    crate::apartment_owners::drain(operation)?;
  }
  MANAGED_APARTMENT_DEPTH.with(|state| state.set(depth - 1));
  uninit().inspect_err(|_| MANAGED_APARTMENT_DEPTH.set(depth))
}

pub(crate) fn check_cancelled_operations(operation: &str) -> napi::Result<()> {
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
  Ok(())
}

/// Initialize WinRT: `0` = single-threaded apartment (STA), `1` = multi-threaded apartment (MTA, default).
/// Unlike Win32 `COINIT_MULTITHREADED = 0`, zero selects STA. Prefer `enterRoApartment()`
/// with `using` or `.dispose()` before thread or Worker exit.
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
    active: Cell<bool>,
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
    !self.active.get()
  }

  /// Uninitialize this apartment lease on its owning thread. Idempotent once disposed.
  #[napi]
  pub fn dispose(&self) -> napi::Result<()> {
    if std::thread::current().id() != self.owner_thread {
      return Err(napi::Error::from_reason(
        "DynWinRtApartment.dispose() must run on the OS thread where enterRoApartment() was called",
      ));
    }
    if !self.active.get() {
      return Ok(());
    }
    leave_managed_apartment("DynWinRtApartment.dispose()")?;
    self.active.set(false);
    Ok(())
  }
}

pub(crate) fn attach_symbol_dispose(env: Env, instance: sys::napi_value) -> napi::Result<()> {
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

/// Enter WinRT: `0` = single-threaded apartment (STA), `1` = multi-threaded apartment (MTA, default).
/// Unlike Win32 `COINIT_MULTITHREADED = 0`, zero selects STA. Prefer this lease over
/// `roInitialize()` and use `using` or `.dispose()` before thread or Worker exit.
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
    active: Cell::new(true),
    owner_thread: std::thread::current().id(),
  };
  let instance = match apartment.into_instance(env) {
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

  fn key(
    major: u32,
    minor: u32,
    version_tag: Option<&str>,
    min_version: Option<u64>,
    options: u32,
    bootstrap_dll_digest: Option<[u8; 32]>,
  ) -> WinAppSdkRequestKey {
    WinAppSdkRequestKey {
      major,
      minor,
      version_tag: version_tag.map(str::to_owned),
      min_version,
      options,
      bootstrap_dll_digest,
    }
  }

  #[test]
  fn explicit_dll_identity_cannot_bypass_the_native_success_cache() {
    let initialized = key(2, 5, None, None, 0, Some([1; 32]));
    assert!(
      ensure_winappsdk_request(&initialized, &key(2, 5, None, None, 0, Some([1; 32]))).is_ok()
    );
    assert!(
      ensure_winappsdk_request(&initialized, &key(2, 5, None, None, 0, Some([2; 32]))).is_err()
    );
    assert!(
      ensure_winappsdk_request(&initialized, &key(2, 6, None, None, 0, Some([1; 32]))).is_err()
    );
    assert!(ensure_winappsdk_request(
      &initialized,
      &key(2, 5, Some("preview1"), None, 0, Some([1; 32]))
    )
    .is_err());
    assert!(
      ensure_winappsdk_request(&initialized, &key(2, 5, None, Some(1), 0, Some([1; 32]))).is_err()
    );
    assert!(
      ensure_winappsdk_request(&initialized, &key(2, 5, None, None, 0x10, Some([1; 32]))).is_err()
    );
    assert!(ensure_winappsdk_request(&initialized, &key(2, 5, None, None, 0, None)).is_ok());
  }

  #[test]
  fn legacy_calls_keep_version_only_cache_semantics() {
    let initialized = key(2, 5, None, None, 0, None);
    assert!(ensure_winappsdk_request(&initialized, &key(2, 5, None, None, 0, None)).is_ok());
    assert!(ensure_winappsdk_request(&initialized, &key(2, 6, None, None, 0, None)).is_err());
    assert!(
      ensure_winappsdk_request(&initialized, &key(2, 5, None, None, 0, Some([1; 32]))).is_err()
    );
  }

  #[test]
  fn global_shutdown_is_isolated_from_scoped_enter_winappsdk_leases() {
    use std::sync::{
      atomic::{AtomicBool, AtomicUsize, Ordering},
      Arc,
    };

    #[derive(Clone)]
    struct MockLease {
      shutdown_flag: Arc<AtomicBool>,
      shutdown_count: Arc<AtomicUsize>,
    }

    impl MockLease {
      fn new() -> Self {
        Self {
          shutdown_flag: Arc::new(AtomicBool::new(false)),
          shutdown_count: Arc::new(AtomicUsize::new(0)),
        }
      }

      fn is_shutdown(&self) -> bool {
        self.shutdown_flag.load(Ordering::Acquire)
      }
    }

    impl WinAppSdkLease for MockLease {
      fn shutdown(&self) -> windows::core::Result<()> {
        if !self.shutdown_flag.swap(true, Ordering::AcqRel) {
          self.shutdown_count.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
      }
    }

    let scoped = MockLease::new();
    let global = MockLease::new();
    let slot: Mutex<Option<GlobalWinAppSdk<MockLease>>> = Mutex::new(Some(GlobalWinAppSdk {
      request: key(1, 8, None, None, 0, None),
      leases: vec![global.clone()],
    }));

    // 1st global shutdown tears down ONLY the global lease.
    shutdown_global_winappsdk(&slot).unwrap();
    assert!(global.is_shutdown());
    assert_eq!(global.shutdown_count.load(Ordering::SeqCst), 1);
    assert!(!scoped.is_shutdown());
    assert_eq!(scoped.shutdown_count.load(Ordering::SeqCst), 0);

    // 2nd global shutdown is an idempotent no-op and must NOT touch the scoped lease.
    shutdown_global_winappsdk(&slot).unwrap();
    assert!(!scoped.is_shutdown());
    assert_eq!(scoped.shutdown_count.load(Ordering::SeqCst), 0);

    // Scoped lease shuts down only when its own dispose()/shutdown() runs.
    scoped.shutdown().unwrap();
    assert!(scoped.is_shutdown());
    assert_eq!(scoped.shutdown_count.load(Ordering::SeqCst), 1);
  }

  #[test]
  fn resource_pri_path_lookup_does_not_require_global_init_winappsdk_slot() {
    // Regression for W5-3: `enterWinappsdk()` does not insert into `WINAPP_SDK`,
    // so `get_winappsdk_resource_pri_path()` must delegate directly to the core
    // package-graph lookup instead of gating on `WINAPP_SDK`.
    let guard = WINAPP_SDK
      .lock()
      .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(guard.is_none());
    drop(guard);

    let pri = resolve_winappsdk_resource_pri_path_with(|| {
      Ok(r"C:\Program Files\WindowsApps\Microsoft.WindowsAppRuntime.1.8\resources.pri".into())
    })
    .expect("scoped enterWinappsdk lookup should succeed without global WINAPP_SDK");
    assert!(pri.ends_with("resources.pri"));
  }
}
