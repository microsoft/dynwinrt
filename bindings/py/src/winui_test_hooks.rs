// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use pyo3::{exceptions::PyRuntimeError, prelude::*};
use windows::core::HSTRING;

use crate::errors::map_windows_error;

#[pyfunction]
pub(crate) fn _test_winui_owned_references() -> usize {
    crate::runtime::WINUI_MODULES.owned_reference_count()
}

#[pyfunction]
pub(crate) fn _test_winui_module_paths() -> PyResult<Vec<String>> {
    crate::runtime::WINUI_MODULES
        .retained_module_paths()
        .map(|paths| {
            paths
                .into_iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect()
        })
        .map_err(map_windows_error)
}

#[pyfunction]
pub(crate) fn _test_winui_with_mta_runtime(
    py: Python<'_>,
    callback: Py<PyAny>,
) -> PyResult<Vec<(bool, u32)>> {
    let start = crate::async_runtime::MTA_THREAD_EVENTS
        .lock()
        .unwrap()
        .len();
    let runtime = crate::async_runtime::runtime_builder()
        .worker_threads(2)
        .build()
        .map_err(|error| {
            PyRuntimeError::new_err(format!("test runtime creation failed: {error}"))
        })?;

    fn use_winrt() -> windows::core::Result<bool> {
        let uri = windows::Foundation::Uri::CreateUri(&HSTRING::from("https://example.com/"))?;
        Ok(uri.Host()? == "example.com")
    }

    let async_job = runtime.spawn(async { use_winrt() });
    let blocking_job = runtime.spawn_blocking(use_winrt);
    let prepared = py.detach(|| {
        runtime.block_on(async {
            let async_result = async_job.await;
            let blocking_result = blocking_job.await;
            for result in [async_result, blocking_result] {
                if !result
                    .map_err(|error| PyRuntimeError::new_err(format!("test job failed: {error}")))?
                    .map_err(map_windows_error)?
                {
                    return Err(PyRuntimeError::new_err(
                        "test worker returned an invalid URI",
                    ));
                }
            }
            Ok(())
        })
    });
    let result = prepared.and_then(|()| callback.call0(py));
    // Use the production apartment hooks but a fixture-owned runtime so its
    // actual async and blocking threads can all be stopped, not timeout-leaked.
    py.detach(|| drop(runtime));
    result?;
    Ok(crate::async_runtime::MTA_THREAD_EVENTS.lock().unwrap()[start..].to_vec())
}

// ======================================================================
// Synthetic slow-canceling async + IClosable COM fixture hooks
// ======================================================================

#[pyclass(frozen, name = "_TestSlowCancelResource")]
pub(crate) struct TestSlowCancelResource {
    inner: dynwinrt::async_test_fixture::SlowCancelResource,
}

#[pymethods]
impl TestSlowCancelResource {
    #[new]
    fn new() -> Self {
        Self {
            inner: dynwinrt::async_test_fixture::SlowCancelResource::new(),
        }
    }

    fn close(&self) -> PyResult<()> {
        self.inner.close_native().ok().map_err(map_windows_error)
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __exit__(
        &self,
        _exc_type: &Bound<'_, PyAny>,
        _exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        self.close()?;
        Ok(false)
    }

    #[getter]
    fn is_closed(&self) -> bool {
        self.inner.state.is_closed()
    }

    #[getter]
    fn close_count(&self) -> usize {
        self.inner.state.close_count()
    }

    #[getter]
    fn active_ops(&self) -> usize {
        self.inner.state.active_ops()
    }

    #[getter]
    fn closed_while_active(&self) -> bool {
        self.inner.state.closed_while_active()
    }

    #[getter]
    fn use_after_close_count(&self) -> usize {
        self.inner.state.use_after_close_count()
    }

    #[pyo3(signature = (
        *,
        mode="slow_cancel",
        agile=true,
        progress_interval_ms=5,
        initial_progress=4,
        cancel_delay_ms=60,
        post_cancel_progress=3,
        error_hresult=-2147467259,
        result_text="synthetic-result",
    ))]
    #[allow(clippy::too_many_arguments)]
    fn start_operation(
        &self,
        py: Python<'_>,
        mode: &str,
        agile: bool,
        progress_interval_ms: u64,
        initial_progress: usize,
        cancel_delay_ms: u64,
        post_cancel_progress: usize,
        error_hresult: i32,
        result_text: &str,
    ) -> PyResult<(Py<crate::runtime::DynWinRTValue>, Py<TestSlowCancelOpProbe>)> {
        use dynwinrt::async_test_fixture::{SlowCancelConfig, SlowCancelMode};
        let parsed_mode = match mode {
            "slow_cancel" => SlowCancelMode::SlowCancel,
            "ignore_cancel" => SlowCancelMode::IgnoreCancel,
            "race_complete" => SlowCancelMode::RaceCompleteOnCancel,
            "error" => SlowCancelMode::FailWithError,
            "complete" => SlowCancelMode::CompleteNormally,
            other => {
                return Err(PyRuntimeError::new_err(format!(
                    "unknown slow-cancel fixture mode: {other}"
                )));
            }
        };
        let op = dynwinrt::async_test_fixture::start_slow_cancel_operation(
            &crate::runtime::TABLE,
            &self.inner.state,
            SlowCancelConfig {
                mode: parsed_mode,
                agile,
                progress_interval_ms,
                initial_progress,
                cancel_delay_ms,
                post_cancel_progress,
                error_hresult: windows::core::HRESULT(error_hresult),
                result_text: result_text.to_string(),
            },
        );
        let raw_value = crate::runtime::detach_native(py, op.value, |value| {
            crate::runtime::DetachedValue::resolve(value)
        })
        .map_err(crate::errors::map_dynwinrt_error)?;
        let raw = crate::runtime::tracked_detached_value(py, raw_value)?;
        let probe = Py::new(py, TestSlowCancelOpProbe { state: op.state })?;
        Ok((raw, probe))
    }
}

#[pyclass(frozen, name = "_TestSlowCancelOpProbe")]
pub(crate) struct TestSlowCancelOpProbe {
    state: std::sync::Arc<dynwinrt::async_test_fixture::SlowCancelOpState>,
}

#[pymethods]
impl TestSlowCancelOpProbe {
    #[getter]
    fn cancel_count(&self) -> usize {
        self.state.cancel_count()
    }

    #[getter]
    fn progress_invocations(&self) -> usize {
        self.state.progress_invocations()
    }

    #[getter]
    fn post_cancel_progress_invocations(&self) -> usize {
        self.state.post_cancel_progress_invocations()
    }

    #[getter]
    fn completed_invocations(&self) -> usize {
        self.state.completed_invocations()
    }

    #[getter]
    fn worker_exited(&self) -> bool {
        self.state.worker_exited()
    }

    #[getter]
    fn com_destroyed(&self) -> bool {
        self.state.com_destroyed()
    }

    #[getter]
    fn status(&self) -> i32 {
        self.state.status().0
    }

    fn release_hung(&self) {
        self.state.release_hung();
    }

    #[pyo3(signature = (timeout_ms=5000))]
    fn wait_worker_exit(&self, py: Python<'_>, timeout_ms: u64) -> bool {
        let state = self.state.clone();
        py.detach(move || state.wait_worker_exit(std::time::Duration::from_millis(timeout_ms)))
    }
}

// ======================================================================
// Synthetic WinRT composable factory fixture hooks
// ======================================================================

#[pyclass(frozen, name = "_TestComposablePanelFixture")]
pub(crate) struct TestComposablePanelFixture {
    protected_only: bool,
    metrics: std::sync::Arc<dynwinrt::composition_test_fixture::ComposableFixtureMetrics>,
}

#[pymethods]
impl TestComposablePanelFixture {
    #[new]
    #[pyo3(signature = (protected_only=true))]
    fn new(protected_only: bool) -> Self {
        Self {
            protected_only,
            metrics: dynwinrt::composition_test_fixture::ComposableFixtureMetrics::new(),
        }
    }

    fn factory(&self, py: Python<'_>) -> PyResult<Py<crate::runtime::DynWinRTValue>> {
        let factory = dynwinrt::composition_test_fixture::create_mock_panel_factory(
            self.protected_only,
            self.metrics.clone(),
        );
        crate::runtime::tracked_detached_value(
            py,
            crate::runtime::DetachedValue::with_known_agility(
                dynwinrt::WinRTValue::Object(factory),
                true,
            ),
        )
    }

    #[staticmethod]
    fn iid_panel() -> crate::runtime::WinGUID {
        crate::runtime::WinGUID(dynwinrt::composition_test_fixture::IID_COMPOSABLE_PANEL)
    }

    #[staticmethod]
    fn iid_overrides() -> crate::runtime::WinGUID {
        crate::runtime::WinGUID(dynwinrt::composition_test_fixture::IID_PANEL_OVERRIDES)
    }

    #[staticmethod]
    fn iid_factory() -> crate::runtime::WinGUID {
        crate::runtime::WinGUID(dynwinrt::composition_test_fixture::IID_PANEL_FACTORY)
    }

    #[getter]
    fn inner_drops(&self) -> usize {
        self.metrics
            .inner_drops
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[getter]
    fn base_measure_calls(&self) -> usize {
        self.metrics
            .base_measure_calls
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[getter]
    fn base_arrange_calls(&self) -> usize {
        self.metrics
            .base_arrange_calls
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[getter]
    fn base_apply_template_calls(&self) -> usize {
        self.metrics
            .base_apply_template_calls
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[getter]
    fn base_go_to_state_calls(&self) -> usize {
        self.metrics
            .base_go_to_state_calls
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[getter]
    fn base_slot15_calls(&self) -> usize {
        self.metrics
            .base_slot15_calls
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[getter]
    fn base_array_calls(&self) -> usize {
        self.metrics
            .base_array_calls
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[getter]
    fn base_object_calls(&self) -> usize {
        self.metrics
            .base_object_calls
            .load(std::sync::atomic::Ordering::SeqCst)
    }
}
