// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::com_automation::{NativeSend, drop_detached_if_attached};
use crate::win32_error::map_win32_error;
use dynwinrt::win32::message_window::{Win32MessageWindow, WindowMessage};
use pyo3::{exceptions::PyRuntimeError, prelude::*};
use std::{
    sync::{
        Mutex,
        mpsc::{Receiver, RecvTimeoutError},
    },
    time::Duration,
};

#[pyclass(frozen, module = "dynwinrt._win32")]
pub(crate) struct MessageWindow {
    window: Option<Win32MessageWindow>,
    receiver: Mutex<Receiver<WindowMessage>>,
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        drop_detached_if_attached(NativeSend(self.window.take()));
    }
}

impl MessageWindow {
    fn inner(&self) -> &Win32MessageWindow {
        self.window.as_ref().expect("window retained until drop")
    }
}

#[pymethods]
impl MessageWindow {
    #[new]
    fn new(py: Python<'_>) -> PyResult<Self> {
        let (window, receiver) = py
            .detach(Win32MessageWindow::new)
            .map_err(map_win32_error)?;
        Ok(Self {
            window: Some(window),
            receiver: Mutex::new(receiver),
        })
    }

    #[getter]
    fn hwnd(&self) -> PyResult<usize> {
        self.inner().hwnd().map_err(map_win32_error)
    }

    #[getter]
    fn closed(&self) -> bool {
        self.inner().closed()
    }

    fn subscribe(&self, message: u32) -> PyResult<()> {
        self.inner().subscribe(message).map_err(map_win32_error)
    }

    fn unsubscribe(&self, message: u32) -> PyResult<()> {
        self.inner().unsubscribe(message).map_err(map_win32_error)
    }

    fn register_window_message(&self, name: &str) -> PyResult<u32> {
        self.inner()
            .register_window_message(name)
            .map_err(map_win32_error)
    }

    fn post_message(&self, message: u32, wparam: usize, lparam: isize) -> PyResult<()> {
        self.inner()
            .post_message(message, wparam, lparam)
            .map_err(map_win32_error)
    }

    fn receive(
        &self,
        py: Python<'_>,
        timeout_ms: u32,
    ) -> PyResult<Option<(usize, u32, usize, isize)>> {
        self.hwnd()?;
        py.detach(|| {
            let rx = self
                .receiver
                .try_lock()
                .map_err(|_| PyRuntimeError::new_err("another receive is pending"))?;
            match rx.recv_timeout(Duration::from_millis(timeout_ms.into())) {
                Ok(m) => Ok(Some((m.hwnd, m.message, m.wparam, m.lparam))),
                Err(RecvTimeoutError::Timeout) => Ok(None),
                Err(RecvTimeoutError::Disconnected) => {
                    Err(PyRuntimeError::new_err("message window is closed"))
                }
            }
        })
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        py.detach(|| self.inner().close()).map_err(map_win32_error)
    }
}
