// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{
  alloc::{alloc_zeroed, dealloc, Layout},
  cell::RefCell,
  collections::{HashMap, HashSet},
  ffi::CStr,
  sync::OnceLock,
};

use napi::{bindgen_prelude::PromiseRaw, Env};
use windows::{
  core::{w, Interface, PCSTR},
  Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
};

use super::{async_promise, com_value::NativeInvocationLeases, set_winui_dispatcher_loop_active};

#[repr(C)]
struct UvAsyncHandle {
  _private: [u8; 0],
}

#[repr(C)]
struct UvHandle {
  _private: [u8; 0],
}

type ProcAddress = unsafe extern "system" fn() -> isize;
type UvAsyncCallback = unsafe extern "C" fn(*mut UvAsyncHandle);
type UvCloseCallback = unsafe extern "C" fn(*mut UvHandle);
type UvHandleSize = unsafe extern "C" fn(i32) -> usize;
type UvAsyncInit = unsafe extern "C" fn(
  *mut napi::sys::uv_loop_s,
  *mut UvAsyncHandle,
  Option<UvAsyncCallback>,
) -> i32;
type UvAsyncSend = unsafe extern "C" fn(*mut UvAsyncHandle) -> i32;
type UvClose = unsafe extern "C" fn(*mut UvHandle, Option<UvCloseCallback>);

const UV_ASYNC_HANDLE: i32 = 1;
const UV_REQUIRED_SYMBOLS: [&CStr; 4] = [
  c"uv_handle_size",
  c"uv_async_init",
  c"uv_async_send",
  c"uv_close",
];

struct UvFunctions {
  handle_size: UvHandleSize,
  async_init: UvAsyncInit,
  async_send: UvAsyncSend,
  close: UvClose,
}

static UV_FUNCTIONS: OnceLock<UvFunctions> = OnceLock::new();

fn load_uv_functions_with(
  mut resolve: impl FnMut(&CStr) -> Option<ProcAddress>,
) -> Result<UvFunctions, Vec<&'static str>> {
  let mut resolved = [None; 4];
  let mut missing = Vec::new();
  for (index, name) in UV_REQUIRED_SYMBOLS.iter().enumerate() {
    match resolve(name) {
      Some(symbol) => resolved[index] = Some(symbol),
      None => missing.push(name.to_str().unwrap_or("uv_symbol")),
    }
  }
  if !missing.is_empty() {
    return Err(missing);
  }
  Ok(UvFunctions {
    handle_size: unsafe { std::mem::transmute::<ProcAddress, UvHandleSize>(resolved[0].unwrap()) },
    async_init: unsafe { std::mem::transmute::<ProcAddress, UvAsyncInit>(resolved[1].unwrap()) },
    async_send: unsafe { std::mem::transmute::<ProcAddress, UvAsyncSend>(resolved[2].unwrap()) },
    close: unsafe { std::mem::transmute::<ProcAddress, UvClose>(resolved[3].unwrap()) },
  })
}

fn resolve_uv_functions_across<M>(
  candidates: &[(&'static str, Option<M>)],
  mut lookup: impl FnMut(&M, &CStr) -> Option<ProcAddress>,
) -> Result<UvFunctions, String> {
  let mut diagnostics = Vec::new();
  for (label, module) in candidates {
    let Some(module) = module else {
      diagnostics.push(format!("{label} (not loaded)"));
      continue;
    };
    match load_uv_functions_with(|name| lookup(module, name)) {
      Ok(functions) => return Ok(functions),
      Err(missing) => diagnostics.push(format!("{label} missing {}", missing.join(", "))),
    }
  }
  Err(format!(
    "Failed to resolve libuv symbols ({})",
    diagnostics.join("; ")
  ))
}

fn uv_functions() -> napi::Result<&'static UvFunctions> {
  if let Some(functions) = UV_FUNCTIONS.get() {
    return Ok(functions);
  }

  // napi-rs links only Node-API symbols on Windows. Resolve all libuv symbols
  // from one loaded host module (main executable, node.dll, or libnode.dll)
  // and allocate handles through uv_handle_size so Node/Electron owns the ABI.
  let candidates = [
    ("main executable", unsafe { GetModuleHandleW(None) }.ok()),
    ("node.dll", unsafe { GetModuleHandleW(w!("node.dll")) }.ok()),
    (
      "libnode.dll",
      unsafe { GetModuleHandleW(w!("libnode.dll")) }.ok(),
    ),
  ];
  let functions = resolve_uv_functions_across(&candidates, |module, name| unsafe {
    GetProcAddress(*module, PCSTR(name.as_ptr().cast()))
  })
  .map_err(napi::Error::from_reason)?;
  let _ = UV_FUNCTIONS.set(functions);
  Ok(UV_FUNCTIONS.get().expect("libuv functions initialized"))
}

struct StartPromise {
  resolve_ref: napi::sys::napi_ref,
  reject_ref: napi::sys::napi_ref,
  async_context: napi::sys::napi_async_context,
  resource_ref: napi::sys::napi_ref,
}

struct ScheduledWinuiStart {
  env: napi::sys::napi_env,
  method: dynwinrt::MethodHandle,
  object: dynwinrt::WinRTValue,
  args: Vec<dynwinrt::WinRTValue>,
  _leases: NativeInvocationLeases,
  promise: StartPromise,
  _delivery: Option<std::sync::Arc<crate::apartment_owners::PendingDelivery>>,
}

struct ScheduledWinuiStartHandle {
  env_key: usize,
  layout: Layout,
  closing: bool,
  invocation: Option<ScheduledWinuiStart>,
}

thread_local! {
  static SCHEDULED_STARTS: RefCell<HashMap<usize, ScheduledWinuiStartHandle>> =
    RefCell::new(HashMap::new());
  static REGISTERED_ENVS: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());
}

struct DispatcherLoopGuard;

impl Drop for DispatcherLoopGuard {
  fn drop(&mut self) {
    set_winui_dispatcher_loop_active(false);
  }
}

fn ensure_env_cleanup_hook(env: Env) -> napi::Result<()> {
  let env_key = env.raw() as usize;
  if REGISTERED_ENVS.with(|envs| envs.borrow().contains(&env_key)) {
    return Ok(());
  }
  let _hook = env.add_env_cleanup_hook(env_key, cleanup_env_scheduled_starts)?;
  REGISTERED_ENVS.with(|envs| {
    envs.borrow_mut().insert(env_key);
  });
  Ok(())
}

fn cleanup_env_scheduled_starts(env_key: usize) {
  REGISTERED_ENVS.with(|envs| {
    envs.borrow_mut().remove(&env_key);
  });
  let pending: Vec<(usize, Option<ScheduledWinuiStart>, bool)> =
    SCHEDULED_STARTS.with(|scheduled| {
      let mut scheduled = scheduled.borrow_mut();
      scheduled
        .iter_mut()
        .filter(|(_, state)| state.env_key == env_key)
        .map(|(&handle_addr, state)| {
          let should_close = !state.closing;
          state.closing = true;
          (handle_addr, state.invocation.take(), should_close)
        })
        .collect()
    });

  let mut unregistered_queue = false;
  for (handle_addr, invocation, should_close) in pending {
    if let Some(invocation) = invocation {
      cleanup_start_promise(invocation.env, &invocation.promise);
      if !unregistered_queue {
        unregistered_queue = true;
        let _ = async_promise::unregister_winui_dispatcher_queue(Env::from_raw(invocation.env));
      }
      drop(invocation);
    }
    if should_close {
      if let Some(functions) = UV_FUNCTIONS.get() {
        unsafe {
          (functions.close)(handle_addr as *mut UvHandle, Some(close_scheduled_start));
        }
      }
    }
  }
}

struct ResolverCapture {
  active: bool,
  resolve_ref: napi::sys::napi_ref,
  reject_ref: napi::sys::napi_ref,
}

unsafe extern "C" fn capture_promise_resolvers(
  env: napi::sys::napi_env,
  info: napi::sys::napi_callback_info,
) -> napi::sys::napi_value {
  dynwinrt::diagnostics::catch_ffi_unwind(|| {
    let mut argc = 2usize;
    let mut argv = [std::ptr::null_mut(); 2];
    let mut data = std::ptr::null_mut();
    let status = unsafe {
      napi::sys::napi_get_cb_info(
        env,
        info,
        &mut argc,
        argv.as_mut_ptr(),
        std::ptr::null_mut(),
        &mut data,
      )
    };
    if status == napi::sys::Status::napi_ok && argc >= 2 && !data.is_null() {
      let capture = unsafe { &mut *data.cast::<ResolverCapture>() };
      if capture.active {
        // Create persistent napi_refs while argv[0]/argv[1] are still alive in
        // this callback's HandleScope.
        capture.active = false;
        let mut resolve_type = napi::sys::ValueType::napi_undefined;
        let mut reject_type = napi::sys::ValueType::napi_undefined;
        let types_ok = unsafe {
          napi::sys::napi_typeof(env, argv[0], &mut resolve_type) == napi::sys::Status::napi_ok
            && napi::sys::napi_typeof(env, argv[1], &mut reject_type) == napi::sys::Status::napi_ok
            && resolve_type == napi::sys::ValueType::napi_function
            && reject_type == napi::sys::ValueType::napi_function
        };
        if types_ok {
          let mut resolve_ref = std::ptr::null_mut();
          let mut reject_ref = std::ptr::null_mut();
          if unsafe { napi::sys::napi_create_reference(env, argv[0], 1, &mut resolve_ref) }
            == napi::sys::Status::napi_ok
          {
            if unsafe { napi::sys::napi_create_reference(env, argv[1], 1, &mut reject_ref) }
              == napi::sys::Status::napi_ok
            {
              capture.resolve_ref = resolve_ref;
              capture.reject_ref = reject_ref;
            } else {
              unsafe {
                let _ = napi::sys::napi_delete_reference(env, resolve_ref);
              }
            }
          }
        }
      }
    }
    let mut undefined = std::ptr::null_mut();
    let _ = unsafe { napi::sys::napi_get_undefined(env, &mut undefined) };
    undefined
  })
  .unwrap_or_else(|| {
    dynwinrt::diagnostics::stderr_ln!(
      "[dynwinrt] panic in scheduled WinUI Start resolver capture callback"
    );
    std::ptr::null_mut()
  })
}

unsafe extern "C" fn finalize_resolver_capture(
  env: napi::sys::napi_env,
  finalize_data: *mut std::ffi::c_void,
  _finalize_hint: *mut std::ffi::c_void,
) {
  if dynwinrt::diagnostics::catch_ffi_unwind(|| {
    if !finalize_data.is_null() {
      let capture = unsafe { Box::from_raw(finalize_data.cast::<ResolverCapture>()) };
      if !env.is_null() {
        unsafe {
          if !capture.resolve_ref.is_null() {
            let _ = napi::sys::napi_delete_reference(env, capture.resolve_ref);
          }
          if !capture.reject_ref.is_null() {
            let _ = napi::sys::napi_delete_reference(env, capture.reject_ref);
          }
        }
      }
    }
  })
  .is_none()
  {
    dynwinrt::diagnostics::stderr_ln!(
      "[dynwinrt] panic in scheduled WinUI Start resolver finalizer"
    );
  }
}

fn create_start_promise(
  env: napi::sys::napi_env,
) -> napi::Result<(napi::sys::napi_value, StartPromise)> {
  // Construct a normal JS Promise and hold resolve/reject via napi_ref rather
  // than napi_create_promise's napi_deferred, so env_cleanup_hook can delete
  // every reference cleanly without leaking an unresolved napi_deferred.
  let mut global = std::ptr::null_mut();
  let global_status = unsafe { napi::sys::napi_get_global(env, &mut global) };
  if global_status != napi::sys::Status::napi_ok {
    return Err(napi::Error::from_reason(format!(
      "Failed to access global object for scheduled WinUI Start Promise: {global_status:?}"
    )));
  }

  let mut promise_ctor = std::ptr::null_mut();
  let ctor_status = unsafe {
    napi::sys::napi_get_named_property(env, global, c"Promise".as_ptr(), &mut promise_ctor)
  };
  if ctor_status != napi::sys::Status::napi_ok {
    return Err(napi::Error::from_reason(format!(
      "Failed to access Promise constructor for scheduled WinUI Start: {ctor_status:?}"
    )));
  }

  let capture_ptr = Box::into_raw(Box::new(ResolverCapture {
    active: true,
    resolve_ref: std::ptr::null_mut(),
    reject_ref: std::ptr::null_mut(),
  }));

  let mut executor = std::ptr::null_mut();
  let exec_name = b"dynwinrtStartPromiseExecutor";
  let exec_status = unsafe {
    napi::sys::napi_create_function(
      env,
      exec_name.as_ptr().cast(),
      exec_name.len() as isize,
      Some(capture_promise_resolvers),
      capture_ptr.cast(),
      &mut executor,
    )
  };
  if exec_status != napi::sys::Status::napi_ok {
    drop(unsafe { Box::from_raw(capture_ptr) });
    return Err(napi::Error::from_reason(format!(
      "Failed to create scheduled WinUI Start Promise executor: {exec_status:?}"
    )));
  }

  let finalizer_status = unsafe {
    napi::sys::napi_add_finalizer(
      env,
      executor,
      capture_ptr.cast(),
      Some(finalize_resolver_capture),
      std::ptr::null_mut(),
      std::ptr::null_mut(),
    )
  };
  if finalizer_status != napi::sys::Status::napi_ok {
    drop(unsafe { Box::from_raw(capture_ptr) });
    return Err(napi::Error::from_reason(format!(
      "Failed to attach scheduled WinUI Start executor finalizer: {finalizer_status:?}"
    )));
  }

  let mut promise = std::ptr::null_mut();
  let new_status =
    unsafe { napi::sys::napi_new_instance(env, promise_ctor, 1, &executor, &mut promise) };
  let (resolve_ref, reject_ref) = unsafe {
    let capture = &mut *capture_ptr;
    capture.active = false;
    let resolve_ref = std::mem::replace(&mut capture.resolve_ref, std::ptr::null_mut());
    let reject_ref = std::mem::replace(&mut capture.reject_ref, std::ptr::null_mut());
    (resolve_ref, reject_ref)
  };
  if new_status != napi::sys::Status::napi_ok {
    unsafe {
      if !resolve_ref.is_null() {
        let _ = napi::sys::napi_delete_reference(env, resolve_ref);
      }
      if !reject_ref.is_null() {
        let _ = napi::sys::napi_delete_reference(env, reject_ref);
      }
    }
    return Err(napi::Error::from_reason(format!(
      "Failed to create scheduled WinUI Start Promise: {new_status:?}"
    )));
  }
  if resolve_ref.is_null() || reject_ref.is_null() {
    unsafe {
      if !resolve_ref.is_null() {
        let _ = napi::sys::napi_delete_reference(env, resolve_ref);
      }
      if !reject_ref.is_null() {
        let _ = napi::sys::napi_delete_reference(env, reject_ref);
      }
    }
    return Err(napi::Error::from_reason(
      "Promise constructor did not provide resolve/reject callbacks for scheduled WinUI Start",
    ));
  }
  let mut is_promise = false;
  let is_promise_status = unsafe { napi::sys::napi_is_promise(env, promise, &mut is_promise) };
  if is_promise_status != napi::sys::Status::napi_ok || !is_promise {
    unsafe {
      let _ = napi::sys::napi_delete_reference(env, resolve_ref);
      let _ = napi::sys::napi_delete_reference(env, reject_ref);
    }
    return Err(napi::Error::from_reason(
      "Promise constructor did not return a native Promise for scheduled WinUI Start",
    ));
  }

  let mut resource = std::ptr::null_mut();
  let resource_status = unsafe { napi::sys::napi_create_object(env, &mut resource) };
  if resource_status != napi::sys::Status::napi_ok {
    unsafe {
      napi::sys::napi_delete_reference(env, resolve_ref);
      napi::sys::napi_delete_reference(env, reject_ref);
    }
    return Err(napi::Error::from_reason(format!(
      "Failed to create scheduled WinUI Start resource: {resource_status:?}"
    )));
  }
  let mut resource_ref = std::ptr::null_mut();
  let reference_status =
    unsafe { napi::sys::napi_create_reference(env, resource, 1, &mut resource_ref) };
  if reference_status != napi::sys::Status::napi_ok {
    unsafe {
      napi::sys::napi_delete_reference(env, resolve_ref);
      napi::sys::napi_delete_reference(env, reject_ref);
    }
    return Err(napi::Error::from_reason(format!(
      "Failed to retain scheduled WinUI Start resource: {reference_status:?}"
    )));
  }

  let name = b"dynwinrt.winuiApplicationStart";
  let mut resource_name = std::ptr::null_mut();
  let name_status = unsafe {
    napi::sys::napi_create_string_utf8(
      env,
      name.as_ptr().cast(),
      name.len() as isize,
      &mut resource_name,
    )
  };
  if name_status != napi::sys::Status::napi_ok {
    unsafe {
      napi::sys::napi_delete_reference(env, resolve_ref);
      napi::sys::napi_delete_reference(env, reject_ref);
      napi::sys::napi_delete_reference(env, resource_ref);
    }
    return Err(napi::Error::from_reason(format!(
      "Failed to name scheduled WinUI Start resource: {name_status:?}"
    )));
  }

  let mut async_context = std::ptr::null_mut();
  let async_status =
    unsafe { napi::sys::napi_async_init(env, resource, resource_name, &mut async_context) };
  if async_status != napi::sys::Status::napi_ok {
    unsafe {
      napi::sys::napi_delete_reference(env, resolve_ref);
      napi::sys::napi_delete_reference(env, reject_ref);
      napi::sys::napi_delete_reference(env, resource_ref);
    }
    return Err(napi::Error::from_reason(format!(
      "Failed to initialize scheduled WinUI Start context: {async_status:?}"
    )));
  }

  Ok((
    promise,
    StartPromise {
      resolve_ref,
      reject_ref,
      async_context,
      resource_ref,
    },
  ))
}

fn cleanup_start_promise(env: napi::sys::napi_env, promise: &StartPromise) {
  unsafe {
    let _ = napi::sys::napi_async_destroy(env, promise.async_context);
    let _ = napi::sys::napi_delete_reference(env, promise.resolve_ref);
    let _ = napi::sys::napi_delete_reference(env, promise.reject_ref);
    let _ = napi::sys::napi_delete_reference(env, promise.resource_ref);
  }
}

fn settle_start_promise(
  env: napi::sys::napi_env,
  promise: StartPromise,
  result: Result<(), crate::winrt_error::WinRtErrorPayload>,
) {
  let mut handle_scope = std::ptr::null_mut();
  let handle_status = unsafe { napi::sys::napi_open_handle_scope(env, &mut handle_scope) };
  if handle_status != napi::sys::Status::napi_ok {
    dynwinrt::diagnostics::stderr_ln!(
      "[dynwinrt] scheduled WinUI Start handle scope failed: {handle_status:?}"
    );
    cleanup_start_promise(env, &promise);
    return;
  }

  let mut receiver = std::ptr::null_mut();
  let receiver_status = unsafe { napi::sys::napi_get_global(env, &mut receiver) };
  if receiver_status != napi::sys::Status::napi_ok {
    dynwinrt::diagnostics::stderr_ln!(
      "[dynwinrt] scheduled WinUI Start receiver lookup failed: {receiver_status:?}"
    );
  } else {
    match result {
      Ok(()) => {
        let mut resolve = std::ptr::null_mut();
        let ref_status =
          unsafe { napi::sys::napi_get_reference_value(env, promise.resolve_ref, &mut resolve) };
        let mut ignored = std::ptr::null_mut();
        let settle_status = if ref_status == napi::sys::Status::napi_ok {
          unsafe {
            napi::sys::napi_make_callback(
              env,
              promise.async_context,
              receiver,
              resolve,
              0,
              std::ptr::null(),
              &mut ignored,
            )
          }
        } else {
          ref_status
        };
        if settle_status != napi::sys::Status::napi_ok {
          dynwinrt::diagnostics::stderr_ln!(
            "[dynwinrt] scheduled WinUI Start resolution failed: {settle_status:?}"
          );
        }
      }
      Err(payload) => {
        let mut reject = std::ptr::null_mut();
        let ref_status =
          unsafe { napi::sys::napi_get_reference_value(env, promise.reject_ref, &mut reject) };
        let error_result = if ref_status == napi::sys::Status::napi_ok {
          crate::winrt_error::create_error_value(env, &payload)
        } else {
          Err(napi::Error::from_reason(format!(
            "Failed to read reject callback: {ref_status:?}"
          )))
        };
        let mut ignored = std::ptr::null_mut();
        match error_result {
          Ok(error) => {
            let settle_status = unsafe {
              napi::sys::napi_make_callback(
                env,
                promise.async_context,
                receiver,
                reject,
                1,
                &error,
                &mut ignored,
              )
            };
            if settle_status != napi::sys::Status::napi_ok {
              dynwinrt::diagnostics::stderr_ln!(
                "[dynwinrt] scheduled WinUI Start rejection failed: {settle_status:?}"
              );
            }
          }
          Err(error) => {
            dynwinrt::diagnostics::stderr_ln!(
              "[dynwinrt] scheduled WinUI Start rejection failed: {error}"
            );
          }
        }
      }
    }
  }

  cleanup_start_promise(env, &promise);
  let close_status = unsafe { napi::sys::napi_close_handle_scope(env, handle_scope) };
  if close_status != napi::sys::Status::napi_ok {
    dynwinrt::diagnostics::stderr_ln!(
      "[dynwinrt] scheduled WinUI Start handle scope close failed: {close_status:?}"
    );
  }
}

fn env_can_run_scheduled_start(env: napi::sys::napi_env) -> bool {
  if !REGISTERED_ENVS.with(|envs| envs.borrow().contains(&(env as usize))) {
    return false;
  }
  let mut handle_scope = std::ptr::null_mut();
  if unsafe { napi::sys::napi_open_handle_scope(env, &mut handle_scope) }
    != napi::sys::Status::napi_ok
  {
    return false;
  }
  let can_run = (|| {
    let mut pending = false;
    if unsafe { napi::sys::napi_is_exception_pending(env, &mut pending) }
      != napi::sys::Status::napi_ok
      || pending
    {
      return false;
    }
    // Probe NAPI_PREAMBLE (can_call_into_js()) on an unexposed fresh local
    // object via napi_has_own_property so we never walk prototypes or touch
    // objects visible to user code / async_hooks.
    let mut probe = std::ptr::null_mut();
    if unsafe { napi::sys::napi_create_object(env, &mut probe) } != napi::sys::Status::napi_ok {
      return false;
    }
    let mut key = std::ptr::null_mut();
    let key_bytes = b"p";
    if unsafe {
      napi::sys::napi_create_string_utf8(
        env,
        key_bytes.as_ptr().cast(),
        key_bytes.len() as isize,
        &mut key,
      )
    } != napi::sys::Status::napi_ok
    {
      return false;
    }
    let mut has_own = false;
    match unsafe { napi::sys::napi_has_own_property(env, probe, key, &mut has_own) } {
      napi::sys::Status::napi_ok => true,
      napi::sys::Status::napi_pending_exception | napi::sys::Status::napi_closing => false,
      _ => false,
    }
  })();
  let _ = unsafe { napi::sys::napi_close_handle_scope(env, handle_scope) };
  can_run
}

unsafe extern "C" fn run_scheduled_start(handle: *mut UvAsyncHandle) {
  if dynwinrt::diagnostics::catch_ffi_unwind(|| {
    let Some(functions) = UV_FUNCTIONS.get() else {
      dynwinrt::diagnostics::stderr_ln!(
        "[dynwinrt] scheduled WinUI Start lost its libuv function table"
      );
      return;
    };
    let action = SCHEDULED_STARTS.with(|scheduled| {
      let mut scheduled = scheduled.borrow_mut();
      let state = scheduled.get_mut(&(handle as usize))?;
      let should_close = !state.closing;
      state.closing = true;
      Some((state.invocation.take(), should_close))
    });
    let Some((invocation, should_close)) = action else {
      return;
    };
    if should_close {
      unsafe { (functions.close)(handle.cast(), Some(close_scheduled_start)) };
    }
    let Some(invocation) = invocation else {
      return;
    };

    if !env_can_run_scheduled_start(invocation.env) {
      cleanup_start_promise(invocation.env, &invocation.promise);
      let _ =
        async_promise::unregister_winui_dispatcher_queue_payload(Env::from_raw(invocation.env));
      return;
    }

    set_winui_dispatcher_loop_active(true);
    let loop_guard = DispatcherLoopGuard;
    let mut result = match &invocation.object {
      dynwinrt::WinRTValue::Object(object) => invocation
        .method
        .invoke(object.as_raw(), &invocation.args)
        .map(|_| ())
        .map_err(crate::winrt_error::WinRtErrorPayload::from_dynwinrt_async),
      _ => Err(crate::winrt_error::WinRtErrorPayload::generic_async(
        "Scheduled WinUI Start requires an Object target",
      )),
    };
    drop(loop_guard);

    let env = Env::from_raw(invocation.env);
    if let Err(mut cleanup_error) = async_promise::unregister_winui_dispatcher_queue_payload(env) {
      if result.is_ok() {
        cleanup_error.message = format!(
          "Scheduled WinUI Start dispatcher cleanup failed: {}",
          cleanup_error.message
        );
        result = Err(cleanup_error);
      }
    }
    let ScheduledWinuiStart {
      env,
      promise,
      method,
      object,
      args,
      _leases,
      _delivery,
    } = invocation;
    drop((method, object, args, _leases, _delivery));
    settle_start_promise(env, promise, result);
  })
  .is_none()
  {
    dynwinrt::diagnostics::stderr_ln!("[dynwinrt] panic in scheduled WinUI Start callback");
  }
}

unsafe extern "C" fn close_scheduled_start(handle: *mut UvHandle) {
  if dynwinrt::diagnostics::catch_ffi_unwind(|| {
    let state =
      SCHEDULED_STARTS.with(|scheduled| scheduled.borrow_mut().remove(&(handle as usize)));
    if let Some(state) = state {
      unsafe { dealloc(handle.cast(), state.layout) };
    }
  })
  .is_none()
  {
    dynwinrt::diagnostics::stderr_ln!("[dynwinrt] panic in scheduled WinUI Start close callback");
  }
}

fn schedule_on_node_loop(env: Env, invocation: ScheduledWinuiStart) -> napi::Result<()> {
  let mut invocation = Some(invocation);
  let result = (|| {
    ensure_env_cleanup_hook(env)?;
    let event_loop = env.get_uv_event_loop()?;
    if event_loop.is_null() {
      return Err(napi::Error::from_reason(
        "Node returned a null libuv event loop",
      ));
    }

    let functions = uv_functions()?;
    let size = unsafe { (functions.handle_size)(UV_ASYNC_HANDLE) };
    if size == 0 {
      return Err(napi::Error::from_reason(
        "uv_handle_size(UV_ASYNC) returned zero",
      ));
    }
    let layout = Layout::from_size_align(size, std::mem::align_of::<u128>())
      .map_err(|error| napi::Error::from_reason(format!("Invalid libuv handle layout: {error}")))?;
    let handle = unsafe { alloc_zeroed(layout) }.cast::<UvAsyncHandle>();
    if handle.is_null() {
      return Err(napi::Error::from_reason(
        "Failed to allocate the scheduled WinUI Start handle",
      ));
    }

    let init_status =
      unsafe { (functions.async_init)(event_loop, handle, Some(run_scheduled_start)) };
    if init_status != 0 {
      unsafe { dealloc(handle.cast(), layout) };
      return Err(napi::Error::from_reason(format!(
        "uv_async_init failed while scheduling WinUI Start: {init_status}"
      )));
    }

    let env_key = env.raw() as usize;
    SCHEDULED_STARTS.with(|scheduled| {
      scheduled.borrow_mut().insert(
        handle as usize,
        ScheduledWinuiStartHandle {
          env_key,
          layout,
          closing: false,
          invocation: invocation.take(),
        },
      );
    });
    let send_status = unsafe { (functions.async_send)(handle) };
    if send_status != 0 {
      let action = SCHEDULED_STARTS.with(|scheduled| {
        let mut scheduled = scheduled.borrow_mut();
        let state = scheduled.get_mut(&(handle as usize))?;
        let should_close = !state.closing;
        state.closing = true;
        Some((state.invocation.take(), should_close))
      });
      if let Some((queued_invocation, should_close)) = action {
        if should_close {
          unsafe { (functions.close)(handle.cast(), Some(close_scheduled_start)) };
        }
        if let Some(queued_invocation) = queued_invocation {
          cleanup_start_promise(queued_invocation.env, &queued_invocation.promise);
        }
      }
      return Err(napi::Error::from_reason(format!(
        "uv_async_send failed while scheduling WinUI Start: {send_status}"
      )));
    }
    Ok(())
  })();

  if result.is_err() {
    if let Some(invocation) = invocation {
      cleanup_start_promise(invocation.env, &invocation.promise);
    }
  }
  result
}

pub fn schedule<'env>(
  env: Env,
  method: dynwinrt::MethodHandle,
  object: dynwinrt::WinRTValue,
  args: Vec<dynwinrt::WinRTValue>,
  leases: NativeInvocationLeases,
) -> napi::Result<PromiseRaw<'env, ()>> {
  async_promise::register_winui_dispatcher_queue(env)?;
  let raw_env = env.raw();
  let (promise, promise_state) = match create_start_promise(raw_env) {
    Ok(value) => value,
    Err(error) => {
      let _ = async_promise::unregister_winui_dispatcher_queue(env);
      return Err(error);
    }
  };
  let invocation = ScheduledWinuiStart {
    env: raw_env,
    method,
    object,
    args,
    _leases: leases,
    promise: promise_state,
    _delivery: crate::apartment_owners::PendingDelivery::start("invokeScheduled"),
  };
  if let Err(error) = schedule_on_node_loop(env, invocation) {
    let _ = async_promise::unregister_winui_dispatcher_queue(env);
    return Err(error);
  }
  Ok(PromiseRaw::new(raw_env, promise))
}

#[cfg(test)]
mod tests {
  use super::*;

  unsafe extern "system" fn stub_a() -> isize {
    1
  }
  unsafe extern "system" fn stub_b() -> isize {
    2
  }
  unsafe extern "system" fn stub_c() -> isize {
    3
  }
  unsafe extern "system" fn stub_d() -> isize {
    4
  }

  #[test]
  fn uv_symbol_lookup_falls_back_to_node_dll_and_requires_a_complete_module() {
    #[derive(Clone, Copy)]
    enum FakeModule {
      PartialExe,
      CompleteNodeDll,
    }

    let candidates = [
      ("main executable", Some(FakeModule::PartialExe)),
      ("node.dll", Some(FakeModule::CompleteNodeDll)),
      ("libnode.dll", None),
    ];
    let functions = resolve_uv_functions_across(&candidates, |module, name| match module {
      FakeModule::PartialExe => (name == c"uv_handle_size").then_some(stub_a as ProcAddress),
      FakeModule::CompleteNodeDll => match name.to_str().ok()? {
        "uv_handle_size" => Some(stub_a as ProcAddress),
        "uv_async_init" => Some(stub_b as ProcAddress),
        "uv_async_send" => Some(stub_c as ProcAddress),
        "uv_close" => Some(stub_d as ProcAddress),
        _ => None,
      },
    })
    .expect("complete node.dll fallback should resolve");
    assert_eq!(functions.handle_size as usize, stub_a as *const () as usize);
    assert_eq!(functions.async_init as usize, stub_b as *const () as usize);
    assert_eq!(functions.async_send as usize, stub_c as *const () as usize);
    assert_eq!(functions.close as usize, stub_d as *const () as usize);

    let missing_only = [
      ("main executable", Some(FakeModule::PartialExe)),
      ("node.dll", None),
    ];
    let error = match resolve_uv_functions_across(&missing_only, |_, name| {
      (name == c"uv_handle_size").then_some(stub_a as ProcAddress)
    }) {
      Ok(_) => panic!("partial module must be rejected"),
      Err(error) => error,
    };
    assert!(error.contains("main executable missing uv_async_init, uv_async_send, uv_close"));
    assert!(error.contains("node.dll (not loaded)"));
  }
}
