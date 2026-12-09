// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use windows::Foundation::TypedEventHandler;
use windows::System::{
    DispatcherQueue, DispatcherQueueController, DispatcherQueueHandler,
    DispatcherQueueShutdownStartingEventArgs,
};
use windows::Win32::System::WinRT::{DQTAT_COM_STA, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions};

mod core_messaging;

#[cfg(test)]
mod tests;

/// A cloneable handle that can enqueue work from any thread onto a captured
/// Windows system dispatcher queue.
#[derive(Clone)]
pub struct SystemDispatcherQueueHandle {
    queue: DispatcherQueue,
}

impl SystemDispatcherQueueHandle {
    pub fn try_enqueue<F>(&self, callback: F) -> windows_core::Result<bool>
    where
        F: Fn() -> windows_core::Result<()> + Send + 'static,
    {
        let callback = crate::diagnostics::GuardedDrop::new(
            callback,
            "[dynwinrt] panic while releasing a DispatcherQueue callback",
        );
        self.queue.TryEnqueue(&DispatcherQueueHandler::new(move || {
            match crate::diagnostics::catch_ffi_unwind(|| (&*callback)()) {
                Some(result) => result,
                None => {
                    crate::diagnostics::stderr_ln!(
                        "[dynwinrt] panic in a DispatcherQueue callback"
                    );
                    // Windows CoreMessaging fail-fasts with STATUS_FAIL_FAST_EXCEPTION
                    // (0xC0000602) when a DispatcherQueue callback returns a failing HRESULT.
                    Ok(())
                }
            }
        }))
    }
}

/// Captures the current thread's `Windows.System.DispatcherQueue`, creating a
/// current-thread controller only when the thread does not already have one.
pub struct SystemDispatcherQueue {
    queue: DispatcherQueue,
    controller: Option<DispatcherQueueController>,
    shutdown_action: Option<windows_future::IAsyncAction>,
    shutdown_starting_token: Option<i64>,
    shutdown_completed_token: Option<i64>,
}

impl SystemDispatcherQueue {
    pub fn ensure_for_current_thread() -> windows_core::Result<Self> {
        Self::ensure_for_current_thread_with(
            DispatcherQueue::GetForCurrentThread,
            core_messaging::create_controller,
        )
    }

    fn ensure_for_current_thread_with(
        get_queue: impl FnOnce() -> windows_core::Result<DispatcherQueue>,
        create_controller: impl FnOnce(
            DispatcherQueueOptions,
        ) -> windows_core::Result<DispatcherQueueController>,
    ) -> windows_core::Result<Self> {
        match get_queue() {
            Ok(queue) => return Ok(Self::new(queue, None)),
            // A successful ABI call with a null queue becomes Error::empty().
            Err(error) if error.code().is_ok() => {}
            Err(error) => return Err(error),
        }

        let options = DispatcherQueueOptions {
            dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_STA,
        };
        let controller = create_controller(options)?;
        let queue = controller.DispatcherQueue()?;
        Ok(Self::new(queue, Some(controller)))
    }

    fn new(queue: DispatcherQueue, controller: Option<DispatcherQueueController>) -> Self {
        Self {
            queue,
            controller,
            shutdown_action: None,
            shutdown_starting_token: None,
            shutdown_completed_token: None,
        }
    }

    pub fn was_created(&self) -> bool {
        self.controller.is_some()
    }

    pub fn has_thread_access(&self) -> windows_core::Result<bool> {
        self.queue.HasThreadAccess()
    }

    pub fn handle(&self) -> SystemDispatcherQueueHandle {
        SystemDispatcherQueueHandle {
            queue: self.queue.clone(),
        }
    }

    pub fn observe_shutdown<F, G>(
        &mut self,
        on_starting: F,
        on_completed: G,
    ) -> windows_core::Result<()>
    where
        F: Fn() + Send + 'static,
        G: Fn() + Send + 'static,
    {
        self.remove_shutdown_observers();

        let on_starting = crate::diagnostics::GuardedDrop::new(
            on_starting,
            "[dynwinrt] panic while releasing a DispatcherQueue ShutdownStarting callback",
        );
        let on_completed = crate::diagnostics::GuardedDrop::new(
            on_completed,
            "[dynwinrt] panic while releasing a DispatcherQueue ShutdownCompleted callback",
        );

        let starting_token = self.queue.ShutdownStarting(&TypedEventHandler::<
            DispatcherQueue,
            DispatcherQueueShutdownStartingEventArgs,
        >::new(move |_, _| {
            if crate::diagnostics::catch_ffi_unwind(|| (&*on_starting)()).is_none() {
                crate::diagnostics::stderr_ln!(
                    "[dynwinrt] panic in a DispatcherQueue ShutdownStarting callback"
                );
            }
            // Return S_OK even after catching a panic; CoreMessaging fail-fasts on
            // failing HRESULTs from DispatcherQueue callbacks.
            Ok(())
        }))?;
        match self.queue.ShutdownCompleted(&TypedEventHandler::<
            DispatcherQueue,
            windows_core::IInspectable,
        >::new(move |_, _| {
            if crate::diagnostics::catch_ffi_unwind(|| (&*on_completed)()).is_none() {
                crate::diagnostics::stderr_ln!(
                    "[dynwinrt] panic in a DispatcherQueue ShutdownCompleted callback"
                );
            }
            Ok(())
        })) {
            Ok(completed_token) => {
                self.shutdown_starting_token = Some(starting_token);
                self.shutdown_completed_token = Some(completed_token);
                Ok(())
            }
            Err(error) => {
                let _ = self.queue.RemoveShutdownStarting(starting_token);
                Err(error)
            }
        }
    }

    pub fn request_shutdown(&mut self) -> windows_core::Result<bool> {
        if self.shutdown_action.is_some() {
            return Ok(false);
        }
        let Some(controller) = self.controller.as_ref() else {
            return Ok(false);
        };

        self.shutdown_action = Some(controller.ShutdownQueueAsync()?);
        Ok(true)
    }

    fn remove_shutdown_observers(&mut self) {
        if let Some(token) = self.shutdown_starting_token.take() {
            let _ = self.queue.RemoveShutdownStarting(token);
        }
        if let Some(token) = self.shutdown_completed_token.take() {
            let _ = self.queue.RemoveShutdownCompleted(token);
        }
    }
}

impl Drop for SystemDispatcherQueue {
    fn drop(&mut self) {
        self.remove_shutdown_observers();
    }
}
