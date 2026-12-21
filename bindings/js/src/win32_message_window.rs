// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::{check_integer, win32_error, DynWin32Resource};
use crate::managed_tsfn::ManagedTsfn;
use crate::winrt_error::{create_error_value, WinRtErrorPayload};
use dynwinrt::win32::message_window::{Win32MessageWindow, WindowMessage, QUEUE_CAPACITY};
use napi::{
  bindgen_prelude::{BigInt, Function, ToNapiValue},
  Env, JsValue, Status,
};
use napi_derive::napi;
use std::{
  sync::{Arc, Mutex},
  thread,
};

pub struct WindowCarrier {
  window: Win32MessageWindow,
  relay: Mutex<Option<thread::JoinHandle<()>>>,
}
super::boundary::carrier!(WindowCarrier, 9, "WindowCarrier");

impl Drop for WindowCarrier {
  fn drop(&mut self) {
    if self.window.close().is_ok() {
      let _ = join_relay(self);
    }
  }
}

#[napi]
pub fn win32_window_create(env: Env, callback: Function) -> napi::Result<WindowCarrier> {
  let notify = ManagedTsfn::create(
    env.raw(),
    callback.raw(),
    QUEUE_CAPACITY,
    true,
    |event: WindowMessage, env| unsafe {
      Ok(vec![
        BigInt::to_napi_value(env, BigInt::from(event.hwnd as u64))?,
        u32::to_napi_value(env, event.message)?,
        BigInt::to_napi_value(env, BigInt::from(event.wparam as u64))?,
        BigInt::to_napi_value(env, BigInt::from(event.lparam as i64))?,
      ])
    },
    None,
  )?;
  let (window, receiver) = Win32MessageWindow::new().map_err(win32_error(env))?;
  let relay = thread::Builder::new()
    .name("dynwinrt-window-js".into())
    .spawn(move || {
      for event in receiver {
        match notify.call(event) {
          Status::Ok | Status::QueueFull => {}
          Status::Closing => break,
          status => {
            dynwinrt::diagnostics::stderr_ln!("[dynwinrt] window notification failed: {status}");
            break;
          }
        }
      }
    })
    .map_err(|e| napi::Error::from_reason(e.to_string()))?;
  Ok(WindowCarrier {
    window,
    relay: Mutex::new(Some(relay)),
  })
}

#[napi]
pub fn win32_window_close(env: Env, value: &WindowCarrier) -> napi::Result<()> {
  value.window.close().map_err(win32_error(env))?;
  join_relay(value)
}

fn join_relay(value: &WindowCarrier) -> napi::Result<()> {
  if let Some(relay) = value.relay.lock().unwrap_or_else(|e| e.into_inner()).take() {
    relay
      .join()
      .map_err(|_| napi::Error::from_reason("window relay panicked"))?;
  }
  Ok(())
}

#[napi]
pub fn win32_window_closed(value: &WindowCarrier) -> bool {
  value.window.closed()
}

#[napi]
pub fn win32_window_register_hot_key(
  env: Env,
  value: &WindowCarrier,
  id: f64,
  modifiers: f64,
  vk: f64,
) -> napi::Result<()> {
  check_integer(id, 0.0, 0xbfff as f64, "registerHotKey id")?;
  check_integer(modifiers, 0.0, u32::MAX as f64, "registerHotKey modifiers")?;
  check_integer(vk, 1.0, 0xfe as f64, "registerHotKey vk")?;
  value
    .window
    .register_hot_key(id as i32, modifiers as u32, vk as u32)
    .map_err(win32_error(env))
}

#[napi]
pub fn win32_window_unregister_hot_key(
  env: Env,
  value: &WindowCarrier,
  id: f64,
) -> napi::Result<()> {
  check_integer(id, 0.0, 0xbfff as f64, "unregisterHotKey id")?;
  value
    .window
    .unregister_hot_key(id as i32)
    .map_err(win32_error(env))
}

#[napi]
pub fn win32_window_track_popup_menu(
  env: Env,
  value: &WindowCarrier,
  menu: &DynWin32Resource,
  x: f64,
  y: f64,
  flags: f64,
  callback: Function,
) -> napi::Result<()> {
  check_integer(x, i32::MIN as f64, i32::MAX as f64, "trackPopupMenu x")?;
  check_integer(y, i32::MIN as f64, i32::MAX as f64, "trackPopupMenu y")?;
  check_integer(flags, 0.0, u32::MAX as f64, "trackPopupMenu flags")?;
  // Reserve the menu before returning to JS. Only the wait runs off-thread.
  let request = Arc::new(
    value
      .window
      .track_popup_menu(&menu.0, x as i32, y as i32, flags as u32)
      .map_err(win32_error(env))?,
  );
  let closing = request.clone();
  let waiter = Arc::new(Mutex::new(None::<thread::JoinHandle<()>>));
  let cleanup = waiter.clone();
  let notify = ManagedTsfn::create(
    env.raw(),
    callback.raw(),
    1,
    false,
    |result: Result<u32, WinRtErrorPayload>, env| unsafe {
      Ok(vec![match result {
        Ok(command) => u32::to_napi_value(env, command)?,
        Err(payload) => create_error_value(env, &payload)?,
      }])
    },
    Some(Box::new(move |_| {
      // A terminating Worker may abort the TSFN with the menu still open.
      let _ = closing.cancel();
      if let Some(thread) = cleanup.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = thread.join();
      }
    })),
  )
  .inspect_err(|_| {
    let _ = request.cancel();
  })?;
  let pending = request.clone();
  let handle = thread::Builder::new()
    .name("dynwinrt-popup-js".into())
    .spawn(move || {
      notify.call(pending.wait().map_err(|error| {
        let mut payload = WinRtErrorPayload::win32(&error, error.message());
        payload.code = None;
        payload
      }));
    })
    .map_err(|error| {
      let _ = request.cancel();
      napi::Error::from_reason(error.to_string())
    })?;
  *waiter.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
  Ok(())
}

#[napi]
pub fn win32_window_hwnd(env: Env, value: &WindowCarrier) -> napi::Result<BigInt> {
  Ok(BigInt::from(
    value.window.hwnd().map_err(win32_error(env))? as u64
  ))
}

#[napi]
pub fn win32_window_subscription(
  env: Env,
  value: &WindowCarrier,
  message: u32,
  enabled: bool,
) -> napi::Result<()> {
  if enabled {
    value.window.subscribe(message)
  } else {
    value.window.unsubscribe(message)
  }
  .map_err(win32_error(env))
}

#[napi]
pub fn win32_window_register(env: Env, value: &WindowCarrier, name: String) -> napi::Result<u32> {
  value
    .window
    .register_window_message(&name)
    .map_err(win32_error(env))
}

#[napi]
pub fn win32_window_post(
  env: Env,
  value: &WindowCarrier,
  message: u32,
  w: BigInt,
  l: BigInt,
) -> napi::Result<()> {
  let (negative, w, exact_w) = w.get_u64();
  let (l, exact_l) = l.get_i64();
  if negative || !exact_w || !exact_l || usize::try_from(w).is_err() || isize::try_from(l).is_err()
  {
    return Err(napi::Error::from_reason(
      "wParam or lParam outside native range",
    ));
  }
  value
    .window
    .post_message(message, w as usize, l as isize)
    .map_err(win32_error(env))
}
