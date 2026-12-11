// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Arc;
use std::time::Duration;

use napi_derive::napi;

use crate::{DynWinRTValue, TABLE};

#[napi(object)]
pub struct SlowCancelStartOptions {
  pub mode: Option<String>,
  pub agile: Option<bool>,
  pub progress_interval_ms: Option<u32>,
  pub initial_progress: Option<u32>,
  pub cancel_delay_ms: Option<u32>,
  pub post_cancel_progress: Option<u32>,
  pub error_hresult: Option<i32>,
  pub result_text: Option<String>,
}

#[napi]
pub struct TestSlowCancelOpProbe {
  state: Arc<dynwinrt::async_test_fixture::SlowCancelOpState>,
}

#[napi]
impl TestSlowCancelOpProbe {
  #[napi(getter)]
  pub fn cancel_count(&self) -> u32 {
    self.state.cancel_count() as u32
  }

  #[napi(getter)]
  pub fn progress_invocations(&self) -> u32 {
    self.state.progress_invocations() as u32
  }

  #[napi(getter)]
  pub fn post_cancel_progress_invocations(&self) -> u32 {
    self.state.post_cancel_progress_invocations() as u32
  }

  #[napi(getter)]
  pub fn completed_invocations(&self) -> u32 {
    self.state.completed_invocations() as u32
  }

  #[napi(getter)]
  pub fn worker_exited(&self) -> bool {
    self.state.worker_exited()
  }

  #[napi(getter)]
  pub fn status(&self) -> i32 {
    self.state.status().0
  }

  #[napi]
  pub fn release_hung(&self) {
    self.state.release_hung();
  }

  #[napi]
  pub fn wait_worker_exit(&self, timeout_ms: Option<u32>) -> bool {
    self
      .state
      .wait_worker_exit(Duration::from_millis(u64::from(timeout_ms.unwrap_or(5000))))
  }
}

#[napi]
pub struct TestSlowCancelOperationHandle {
  value: Option<DynWinRTValue>,
  probe: Option<TestSlowCancelOpProbe>,
}

#[napi]
impl TestSlowCancelOperationHandle {
  #[napi]
  pub fn take_value(&mut self) -> napi::Result<DynWinRTValue> {
    self
      .value
      .take()
      .ok_or_else(|| napi::Error::from_reason("TestSlowCancelOperationHandle value already taken"))
  }

  #[napi]
  pub fn take_probe(&mut self) -> napi::Result<TestSlowCancelOpProbe> {
    self
      .probe
      .take()
      .ok_or_else(|| napi::Error::from_reason("TestSlowCancelOperationHandle probe already taken"))
  }
}

#[napi]
pub struct TestSlowCancelResource {
  inner: dynwinrt::async_test_fixture::SlowCancelResource,
}

#[napi]
impl TestSlowCancelResource {
  #[napi(constructor)]
  pub fn new() -> Self {
    Self {
      inner: dynwinrt::async_test_fixture::SlowCancelResource::new(),
    }
  }

  #[napi]
  pub fn close(&self) -> napi::Result<()> {
    self
      .inner
      .close_native()
      .ok()
      .map_err(|error| napi::Error::from_reason(error.message()))
  }

  #[napi(getter)]
  pub fn is_closed(&self) -> bool {
    self.inner.state.is_closed()
  }

  #[napi(getter)]
  pub fn close_count(&self) -> u32 {
    self.inner.state.close_count() as u32
  }

  #[napi(getter)]
  pub fn active_ops(&self) -> u32 {
    self.inner.state.active_ops() as u32
  }

  #[napi(getter)]
  pub fn closed_while_active(&self) -> bool {
    self.inner.state.closed_while_active()
  }

  #[napi(getter)]
  pub fn use_after_close_count(&self) -> u32 {
    self.inner.state.use_after_close_count() as u32
  }

  #[napi]
  pub fn start_operation(
    &self,
    options: Option<SlowCancelStartOptions>,
  ) -> napi::Result<TestSlowCancelOperationHandle> {
    use dynwinrt::async_test_fixture::{SlowCancelConfig, SlowCancelMode};
    let options = options.unwrap_or(SlowCancelStartOptions {
      mode: None,
      agile: None,
      progress_interval_ms: None,
      initial_progress: None,
      cancel_delay_ms: None,
      post_cancel_progress: None,
      error_hresult: None,
      result_text: None,
    });
    let mut config = SlowCancelConfig::default();
    if let Some(mode) = options.mode {
      config.mode = match mode.as_str() {
        "slow_cancel" => SlowCancelMode::SlowCancel,
        "ignore_cancel" => SlowCancelMode::IgnoreCancel,
        "race_complete" => SlowCancelMode::RaceCompleteOnCancel,
        "error" => SlowCancelMode::FailWithError,
        "complete" => SlowCancelMode::CompleteNormally,
        other => {
          return Err(napi::Error::from_reason(format!(
            "unknown slow-cancel fixture mode: {other}"
          )));
        }
      };
    }
    if let Some(agile) = options.agile {
      config.agile = agile;
    }
    if let Some(ms) = options.progress_interval_ms {
      config.progress_interval_ms = u64::from(ms);
    }
    if let Some(count) = options.initial_progress {
      config.initial_progress = count as usize;
    }
    if let Some(ms) = options.cancel_delay_ms {
      config.cancel_delay_ms = u64::from(ms);
    }
    if let Some(count) = options.post_cancel_progress {
      config.post_cancel_progress = count as usize;
    }
    if let Some(hr) = options.error_hresult {
      config.error_hresult = windows::core::HRESULT(hr);
    }
    if let Some(text) = options.result_text {
      config.result_text = text;
    }

    let op =
      dynwinrt::async_test_fixture::start_slow_cancel_operation(&TABLE, &self.inner.state, config);
    Ok(TestSlowCancelOperationHandle {
      value: Some(DynWinRTValue::new(op.value)),
      probe: Some(TestSlowCancelOpProbe { state: op.state }),
    })
  }
}

#[napi]
pub fn test_live_async_promise_resource_count() -> u32 {
  crate::async_promise::live_async_promise_resource_count() as u32
}

#[napi]
pub fn test_async_waiter_count(value: &DynWinRTValue) -> u32 {
  value.pending_waiter_count() as u32
}

#[napi]
pub fn test_retained_cancelled_count() -> u32 {
  crate::async_promise::retained_cancelled_op_count_for_current_thread() as u32
}

/// Test-only helper that attaches a competing WinRT `Completed` handler
/// directly via `dynwinrt::AsyncCompletion::attach`, forcing a subsequent
/// `SharedJsAsyncState::ensure_completion` to fail with
/// `E_ILLEGAL_DELEGATE_ASSIGNMENT` (exercising the unobservable cancel path).
#[napi]
pub fn test_preattach_completed_handler(value: &DynWinRTValue) -> napi::Result<()> {
  let async_info = match &*value.checked_winrt_value()? {
    dynwinrt::WinRTValue::Async(info) => info.clone(),
    _ => {
      return Err(napi::Error::from_reason(
        "testPreattachCompletedHandler: not an async value",
      ))
    }
  };
  let _ = dynwinrt::AsyncCompletion::attach(&async_info)
    .map_err(|error| napi::Error::from_reason(error.message()))?;
  Ok(())
}
