// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Thin N-API adapter over `dynwinrt::win32::subsystem`.

use dynwinrt::win32::subsystem::{
  self, SubsystemContext as CoreSubsystemContext, SubsystemLease as CoreSubsystemLease,
};

fn map_error(error: dynwinrt::Error) -> napi::Error {
  napi::Error::from_reason(error.message())
}

pub struct DynWin32SubsystemContext {
  inner: CoreSubsystemContext,
}
super::win32::boundary::carrier!(DynWin32SubsystemContext, 6, "DynWin32SubsystemContext");

pub(super) struct SubsystemCallGuard<'a> {
  _lease: CoreSubsystemLease<'a>,
}

impl DynWin32SubsystemContext {
  pub fn subsystem(&self) -> &'static str {
    self.inner.subsystem()
  }

  pub fn closed(&self) -> bool {
    self.inner.closed()
  }

  pub fn close(&self) -> napi::Result<()> {
    self.inner.close().map_err(map_error)
  }
}

pub(super) fn initialize(subsystem: &str) -> napi::Result<DynWin32SubsystemContext> {
  Ok(DynWin32SubsystemContext {
    inner: subsystem::initialize(subsystem).map_err(map_error)?,
  })
}

pub(super) fn require(context: &DynWin32SubsystemContext, subsystem: &str) -> napi::Result<()> {
  subsystem::require(&context.inner, subsystem).map_err(map_error)
}

pub(super) fn call_guard<'a>(
  context: &'a DynWin32SubsystemContext,
  subsystem: &str,
) -> napi::Result<SubsystemCallGuard<'a>> {
  Ok(SubsystemCallGuard {
    _lease: subsystem::call_guard(&context.inner, subsystem).map_err(map_error)?,
  })
}

#[cfg(test)]
mod tests {
  use super::*;
  use dynwinrt::win32::subsystem::{lease_count, SubsystemKind};
  use std::{
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
  };

  static TEST_SERIAL: Mutex<()> = Mutex::new(());

  fn isolated_native_test<F: Fn()>(test: F) -> bool {
    const CHILD: &str = "DYNWINRT_SUBSYSTEM_TEST_CHILD";
    let qualified = std::any::type_name_of_val(&test);
    let (_, name) = qualified
      .split_once("::")
      .expect("native subsystem test has a qualified Rust name");
    if std::env::var(CHILD).as_deref() == Ok(name) {
      return false;
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
      .arg(name)
      .args([
        "--exact",
        "--nocapture",
        "--test-threads=1",
        "--include-ignored",
      ])
      .env(CHILD, name)
      .stdout(Stdio::inherit())
      .stderr(Stdio::inherit())
      .spawn()
      .expect("start isolated native subsystem test");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
      if let Some(status) = child.try_wait().expect("check subsystem test process") {
        assert!(status.success(), "{name}: child failed with {status}");
        return true;
      }
      if Instant::now() >= deadline {
        child.kill().expect("terminate this subsystem test process");
        child.wait().expect("reap subsystem test process");
        panic!("{name}: native subsystem lifecycle exceeded 60 seconds; see the last stage above");
      }
      std::thread::sleep(Duration::from_millis(20));
    }
  }

  fn live_context(name: &str) -> DynWin32SubsystemContext {
    initialize(name).unwrap()
  }

  fn close_context(context: &DynWin32SubsystemContext) {
    context.close().unwrap();
  }

  fn drop_context(context: DynWin32SubsystemContext) {
    drop(context);
  }

  #[test]
  fn winsock_context_is_counted_and_rejects_use_after_close() {
    let _serial = TEST_SERIAL
      .lock()
      .unwrap_or_else(|error| error.into_inner());
    let first = initialize("winsock").unwrap();
    let second = initialize("winsock").unwrap();
    require(&first, "winsock").unwrap();
    first.close().unwrap();
    assert!(require(&first, "winsock").is_err());
    require(&second, "winsock").unwrap();
    second.close().unwrap();
  }

  #[test]
  fn context_kind_mismatch_is_rejected() {
    let _serial = TEST_SERIAL
      .lock()
      .unwrap_or_else(|error| error.into_inner());
    let winsock = initialize("winsock").unwrap();
    let error = require(&winsock, "gdiplus").unwrap_err();
    assert!(error.reason.contains("received winsock"));
    winsock.close().unwrap();
  }

  #[test]
  fn call_guard_blocks_concurrent_close() {
    let _serial = TEST_SERIAL
      .lock()
      .unwrap_or_else(|error| error.into_inner());
    let context = Arc::new(initialize("winsock").unwrap());
    let guard = call_guard(&context, "winsock").unwrap();
    let closing = Arc::clone(&context);
    let (started_sender, started_receiver) = std::sync::mpsc::channel();
    let (finished_sender, finished_receiver) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
      started_sender.send(()).unwrap();
      let result = closing.close();
      finished_sender.send(result).unwrap();
    });

    started_receiver
      .recv_timeout(Duration::from_secs(5))
      .unwrap();
    assert!(matches!(
      finished_receiver.try_recv(),
      Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    drop(guard);
    finished_receiver
      .recv_timeout(Duration::from_secs(5))
      .unwrap()
      .unwrap();
    thread.join().unwrap();
  }

  #[test]
  fn unknown_kinds_fail_closed() {
    for name in ["", "winsock2", "mapi", "gdiplusSuffix"] {
      assert!(initialize(name).is_err());
    }
  }

  #[test]
  #[ignore = "requires a configured Extended MAPI provider of the process architecture"]
  fn mapi_utility_contexts_use_installed_provider() {
    if isolated_native_test(mapi_utility_contexts_use_installed_provider) {
      return;
    }
    let _serial = TEST_SERIAL
      .lock()
      .unwrap_or_else(|error| error.into_inner());
    let first = live_context("mapiUtilities");
    let last = live_context("mapi_utilities");
    assert_eq!(lease_count(SubsystemKind::MapiUtilities), 2);
    close_context(&first);
    assert_eq!(lease_count(SubsystemKind::MapiUtilities), 1);
    require(&last, "mapiUtilities").unwrap();
    drop_context(last);
    assert_eq!(lease_count(SubsystemKind::MapiUtilities), 0);
    let reopened = live_context("mapiUtilities");
    close_context(&reopened);
    close_context(&reopened);
    assert_eq!(lease_count(SubsystemKind::MapiUtilities), 0);
  }

  #[test]
  fn installed_native_lifecycle_tables_initialize_and_reinitialize() {
    if isolated_native_test(installed_native_lifecycle_tables_initialize_and_reinitialize) {
      return;
    }
    let _serial = TEST_SERIAL
      .lock()
      .unwrap_or_else(|error| error.into_inner());
    for kind in [
      SubsystemKind::Winsock,
      SubsystemKind::GdiPlus,
      SubsystemKind::MediaFoundation,
    ] {
      let first = match initialize(kind.name()) {
        Ok(context) => context,
        Err(error)
          if kind != SubsystemKind::Winsock
            && (error.reason.starts_with("0x8007007E:")
              || error.reason.starts_with("0x8007007F:")) =>
        {
          assert_eq!(lease_count(kind), 0);
          continue;
        }
        Err(error) => panic!("{} initialization failed: {error}", kind.name()),
      };
      let second = initialize(kind.name()).unwrap();
      first.close().unwrap();
      require(&second, kind.name()).unwrap();
      second.close().unwrap();
      assert_eq!(lease_count(kind), 0);
      initialize(kind.name()).unwrap().close().unwrap();
    }
  }
}
