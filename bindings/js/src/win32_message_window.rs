// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::map_win32_error;
use crate::managed_tsfn::ManagedTsfn;
use dynwinrt::win32::message_window::{Win32MessageWindow, WindowMessage, QUEUE_CAPACITY};
use napi::{
  bindgen_prelude::{BigInt, Function, ToNapiValue},
  Env, JsValue, Status,
};
use napi_derive::napi;
use std::{sync::Mutex, thread};

pub struct WindowCarrier {
  window: Win32MessageWindow,
  relay: Mutex<Option<thread::JoinHandle<()>>>,
}
super::boundary::carrier!(WindowCarrier, 9, "WindowCarrier");

impl Drop for WindowCarrier {
  fn drop(&mut self) {
    let _ = win32_window_close(self);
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
  let (window, receiver) = Win32MessageWindow::new().map_err(map_win32_error)?;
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
pub fn win32_window_close(value: &WindowCarrier) -> napi::Result<()> {
  let result = value.window.close().map_err(map_win32_error);
  if let Some(relay) = value.relay.lock().unwrap_or_else(|e| e.into_inner()).take() {
    relay
      .join()
      .map_err(|_| napi::Error::from_reason("window relay panicked"))?;
  }
  result
}

#[napi]
pub fn win32_window_closed(value: &WindowCarrier) -> bool {
  value.window.closed()
}

#[napi]
pub fn win32_window_hwnd(value: &WindowCarrier) -> napi::Result<BigInt> {
  Ok(BigInt::from(
    value.window.hwnd().map_err(map_win32_error)? as u64
  ))
}

#[napi]
pub fn win32_window_subscription(
  value: &WindowCarrier,
  message: u32,
  enabled: bool,
) -> napi::Result<()> {
  if enabled {
    value.window.subscribe(message)
  } else {
    value.window.unsubscribe(message)
  }
  .map_err(map_win32_error)
}

#[napi]
pub fn win32_window_register(value: &WindowCarrier, name: String) -> napi::Result<u32> {
  value
    .window
    .register_window_message(&name)
    .map_err(map_win32_error)
}

#[napi]
pub fn win32_window_post(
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
    .map_err(map_win32_error)
}
