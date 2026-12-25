// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows_core::{GUID, HRESULT, IUnknown};
use windows_future::{AsyncActionCompletedHandler, AsyncStatus};

use crate::diagnostics::{ASYNC_OPERATIONS, ASYNC_PENDING_WAITS, LiveGuard};
use crate::metadata_table::IASYNC_ACTION;
use crate::result::{Error, Result};
use crate::value::{AsyncInfo, WinRTValue};

const E_FAIL: HRESULT = HRESULT(0x80004005u32 as i32);
const E_POINTER: HRESULT = HRESULT(0x80004003u32 as i32);

// WinRT can keep the handler alive after Invoke. Retire the registration on
// first notification, or on final Release if registration failed or was lost.
struct PendingWait(AtomicUsize);

impl PendingWait {
    fn new() -> Self {
        ASYNC_PENDING_WAITS.fetch_add(1, Relaxed);
        Self(AtomicUsize::new(1))
    }

    fn finish(&self) {
        if self.0.swap(0, Relaxed) != 0 {
            ASYNC_PENDING_WAITS.fetch_sub(1, Relaxed);
        }
    }
}

impl Drop for PendingWait {
    fn drop(&mut self) {
        if *self.0.get_mut() != 0 {
            ASYNC_PENDING_WAITS.fetch_sub(1, Relaxed);
        }
    }
}

// ---------------------------------------------------------------------------
// DynCompletedHandler — a minimal COM object for WinRT completion callbacks
// Used for generic async types (IAsyncOperation<T>, etc.) where the handler
// IID is parameterized and we can't use windows-future's typed handlers.
// ---------------------------------------------------------------------------

#[repr(C)]
struct DynCompletedHandlerVtbl {
    base: windows_core::IUnknown_Vtbl,
    invoke: unsafe extern "system" fn(
        this: *mut std::ffi::c_void,
        sender: *mut std::ffi::c_void,
        status: AsyncStatus,
    ) -> HRESULT,
}

#[repr(C)]
struct DynCompletedHandler {
    vtable: *const DynCompletedHandlerVtbl,
    ref_count: windows_core::imp::RefCount,
    handler_iid: GUID,
    callback: Arc<dyn Fn(AsyncStatus) + Send + Sync>,
    pending: PendingWait,
}

impl DynCompletedHandler {
    const VTBL: DynCompletedHandlerVtbl = DynCompletedHandlerVtbl {
        base: windows_core::IUnknown_Vtbl {
            QueryInterface: Self::qi,
            AddRef: Self::add_ref,
            Release: Self::release,
        },
        invoke: Self::invoke,
    };

    fn create(callback: Arc<dyn Fn(AsyncStatus) + Send + Sync>, handler_iid: GUID) -> IUnknown {
        let handler = Box::new(Self {
            vtable: &Self::VTBL,
            ref_count: windows_core::imp::RefCount::new(1),
            handler_iid,
            callback,
            pending: PendingWait::new(),
        });
        unsafe { IUnknown::from_raw(Box::into_raw(handler) as *mut std::ffi::c_void) }
    }

    unsafe extern "system" fn qi(
        this: *mut std::ffi::c_void,
        iid: *const GUID,
        ppv: *mut *mut std::ffi::c_void,
    ) -> HRESULT {
        if iid.is_null() || ppv.is_null() {
            return HRESULT(-2147467261); // E_POINTER
        }
        let iid = unsafe { &*iid };
        let handler = unsafe { &*(this as *const Self) };
        if *iid == IUnknown::IID
            || *iid == windows_core::imp::IAgileObject::IID
            || *iid == handler.handler_iid
        {
            unsafe { *ppv = this };
            unsafe { Self::add_ref(this) };
            HRESULT(0) // S_OK
        } else if *iid == windows_core::imp::IMarshal::IID {
            unsafe {
                handler.ref_count.add_ref();
                windows_core::imp::marshaler(core::mem::transmute(this), ppv)
            }
        } else {
            unsafe { *ppv = std::ptr::null_mut() };
            HRESULT(-2147467262) // E_NOINTERFACE
        }
    }

    unsafe fn pin(this: *mut std::ffi::c_void) -> IUnknown {
        unsafe {
            Self::add_ref(this);
            IUnknown::from_raw(this)
        }
    }

    unsafe extern "system" fn add_ref(this: *mut std::ffi::c_void) -> u32 {
        let handler = unsafe { &*(this as *const Self) };
        handler.ref_count.add_ref()
    }

    unsafe extern "system" fn release(this: *mut std::ffi::c_void) -> u32 {
        let handler = unsafe { &*(this as *const Self) };
        let remaining = handler.ref_count.release();
        if remaining == 0 {
            crate::diagnostics::drop_ffi_unwind(
                unsafe { Box::from_raw(this as *mut Self) },
                "[dynwinrt] panic while releasing a WinRT async completion callback",
            );
        }
        remaining
    }

    unsafe extern "system" fn invoke(
        this: *mut std::ffi::c_void,
        _sender: *mut std::ffi::c_void,
        status: AsyncStatus,
    ) -> HRESULT {
        if this.is_null() {
            return E_POINTER;
        }
        let _pin = unsafe { Self::pin(this) };
        let handler = unsafe { &*(this as *const Self) };
        handler.pending.finish();
        match crate::diagnostics::catch_ffi_unwind(|| (handler.callback)(status)) {
            Some(()) => HRESULT(0), // S_OK
            None => {
                crate::diagnostics::stderr_ln!(
                    "[dynwinrt] panic in a WinRT async completion callback"
                );
                E_FAIL
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn create_dyn_completed_handler_for_test(
    callback: Arc<dyn Fn(AsyncStatus) + Send + Sync>,
    handler_iid: GUID,
) -> IUnknown {
    DynCompletedHandler::create(callback, handler_iid)
}

#[cfg(test)]
pub(crate) fn register_completed_handler_for_test(
    async_info: &AsyncInfo,
    callback: impl Fn(AsyncStatus) + Send + Sync + 'static,
) -> Result<()> {
    register_completed_handler(async_info, callback)
}

/// QI from IAsyncInfo to the concrete async interface.
fn query_concrete(async_info: &AsyncInfo) -> Result<IUnknown> {
    let iid = async_info.iid();
    let mut ptr = std::ptr::null_mut();
    unsafe { async_info.info.query(&iid, &mut ptr) }
        .ok()
        .map_err(Error::WindowsError)?;
    Ok(unsafe { IUnknown::from_raw(ptr) })
}

/// Vtable indices for SetCompleted and GetResults.
fn vtable_indices(async_info: &AsyncInfo) -> (usize, usize) {
    use crate::metadata_table::TypeKind;
    match async_info.async_type.kind() {
        TypeKind::IAsyncAction | TypeKind::IAsyncOperation(_) => (6, 8),
        TypeKind::IAsyncActionWithProgress(_) | TypeKind::IAsyncOperationWithProgress(_) => (8, 10),
        _ => panic!("not an async type"),
    }
}

fn register_completed_handler(
    async_info: &AsyncInfo,
    callback: impl Fn(AsyncStatus) + Send + Sync + 'static,
) -> Result<()> {
    if async_info.iid() == IASYNC_ACTION {
        let action: windows_future::IAsyncAction =
            async_info.info.cast().map_err(Error::WindowsError)?;
        let callback = crate::diagnostics::GuardedDrop::new(
            callback,
            "[dynwinrt] panic while releasing a WinRT async completion callback",
        );
        let pending = PendingWait::new();
        let handler = AsyncActionCompletedHandler::new(move |_, status| {
            pending.finish();
            if crate::diagnostics::catch_ffi_unwind(|| (&*callback)(status)).is_none() {
                crate::diagnostics::stderr_ln!(
                    "[dynwinrt] panic in a WinRT async completion callback"
                );
                return Err(windows_core::Error::from_hresult(E_FAIL));
            }
            Ok(())
        });
        action.SetCompleted(&handler).map_err(Error::WindowsError)?;
    } else {
        let handler = DynCompletedHandler::create(Arc::new(callback), async_info.handler_iid());
        let concrete = query_concrete(async_info)?;
        let (set_completed_index, _) = vtable_indices(async_info);
        let hr = crate::call::call_winrt_method_1(
            set_completed_index,
            concrete.as_raw(),
            handler.as_raw(),
        );
        hr.ok().map_err(Error::WindowsError)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// AsyncCompletion — pure-Rust single-shot completion observer
// ---------------------------------------------------------------------------

struct CompletionInner {
    terminal: Option<AsyncStatus>,
    wakers: Vec<Waker>,
    callbacks: Vec<Box<dyn FnOnce(AsyncStatus) + Send>>,
}

/// Pure-Rust terminal completion state for one WinRT async operation.
///
/// Holds no COM references or language-runtime objects, so it can safely
/// outlive COM apartment teardown and be inspected or waited on from any thread.
pub struct CompletionState {
    inner: Mutex<CompletionInner>,
    condvar: Condvar,
}

impl CompletionState {
    fn pending() -> Self {
        Self {
            inner: Mutex::new(CompletionInner {
                terminal: None,
                wakers: Vec::new(),
                callbacks: Vec::new(),
            }),
            condvar: Condvar::new(),
        }
    }

    fn completed(status: AsyncStatus) -> Self {
        Self {
            inner: Mutex::new(CompletionInner {
                terminal: Some(status),
                wakers: Vec::new(),
                callbacks: Vec::new(),
            }),
            condvar: Condvar::new(),
        }
    }

    fn complete(&self, status: AsyncStatus) {
        let (wakers, callbacks) = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if inner.terminal.is_some() {
                return;
            }
            inner.terminal = Some(status);
            self.condvar.notify_all();
            (
                std::mem::take(&mut inner.wakers),
                std::mem::take(&mut inner.callbacks),
            )
        };
        for waker in wakers {
            waker.wake();
        }
        for callback in callbacks {
            callback(status);
        }
    }

    pub fn is_completed(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .terminal
            .is_some()
    }

    pub fn status(&self) -> Option<AsyncStatus> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .terminal
    }

    fn register_waker(&self, waker: &Waker) -> Option<AsyncStatus> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(status) = inner.terminal {
            return Some(status);
        }
        if !inner
            .wakers
            .iter()
            .any(|existing| existing.will_wake(waker))
        {
            inner.wakers.push(waker.clone());
        }
        None
    }

    pub fn on_complete(&self, callback: impl FnOnce(AsyncStatus) + Send + 'static) {
        let immediate = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(status) = inner.terminal {
                Some(status)
            } else {
                inner.callbacks.push(Box::new(callback));
                return;
            }
        };
        if let Some(status) = immediate {
            callback(status);
        }
    }

    pub fn wait_terminal(&self) -> AsyncStatus {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if let Some(status) = inner.terminal {
                return status;
            }
            inner = self
                .condvar
                .wait(inner)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    pub fn wait_terminal_timeout(&self, timeout: Duration) -> Option<AsyncStatus> {
        let Some(deadline) = Instant::now().checked_add(timeout) else {
            return Some(self.wait_terminal());
        };
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if let Some(status) = inner.terminal {
                return Some(status);
            }
            let now = Instant::now();
            let Some(remaining) = deadline.checked_duration_since(now) else {
                return None;
            };
            if remaining.is_zero() {
                return None;
            }
            let (guard, wait_result) = self
                .condvar
                .wait_timeout(inner, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner = guard;
            if let Some(status) = inner.terminal {
                return Some(status);
            }
            if wait_result.timed_out() {
                return None;
            }
        }
    }
}

/// Shared single-shot completion observer for a WinRT async operation.
///
/// WinRT `put_Completed` (`SetCompleted`) is write-once; attaching an
/// `AsyncCompletion` claims that slot once and fans out terminal status
/// notifications to any combination of Rust futures, callbacks, and
/// blocking waiters without retaining COM pointers.
#[derive(Clone)]
pub struct AsyncCompletion {
    state: Arc<CompletionState>,
}

impl AsyncCompletion {
    /// Attach to `async_info` by checking its status and registering a single
    /// `SetCompleted` handler if the operation is still `Started`.
    pub fn attach(async_info: &AsyncInfo) -> Result<Self> {
        let status = async_info.status()?;
        if status != AsyncStatus::Started {
            return Ok(Self {
                state: Arc::new(CompletionState::completed(status)),
            });
        }

        let state = Arc::new(CompletionState::pending());
        let callback_state = state.clone();
        match register_completed_handler(async_info, move |status| {
            callback_state.complete(status);
        }) {
            Ok(()) => Ok(Self { state }),
            Err(error) => {
                if let Ok(after_status) = async_info.status()
                    && after_status != AsyncStatus::Started
                {
                    state.complete(after_status);
                    return Ok(Self { state });
                }
                Err(error)
            }
        }
    }

    /// Construct an already-completed observer for a known terminal status.
    pub fn from_terminal_status(status: AsyncStatus) -> Self {
        Self {
            state: Arc::new(CompletionState::completed(status)),
        }
    }

    pub fn state(&self) -> &Arc<CompletionState> {
        &self.state
    }

    pub fn is_completed(&self) -> bool {
        self.state.is_completed()
    }

    pub fn status(&self) -> Option<AsyncStatus> {
        self.state.status()
    }

    pub fn on_complete(&self, callback: impl FnOnce(AsyncStatus) + Send + 'static) {
        self.state.on_complete(callback);
    }

    pub fn wait_terminal(&self) -> AsyncStatus {
        self.state.wait_terminal()
    }

    pub fn wait_terminal_timeout(&self, timeout: Duration) -> Option<AsyncStatus> {
        self.state.wait_terminal_timeout(timeout)
    }

    /// Request `IAsyncInfo::Cancel()` and wait until the operation reaches a
    /// terminal state (or `timeout` elapses).
    pub fn cancel_and_wait_terminal(
        &self,
        async_info: &AsyncInfo,
        timeout: Option<Duration>,
    ) -> Result<Option<AsyncStatus>> {
        async_info.cancel()?;
        Ok(match timeout {
            Some(duration) => self.wait_terminal_timeout(duration),
            None => Some(self.wait_terminal()),
        })
    }
}

// ---------------------------------------------------------------------------
// WinRTAsyncFuture — event-driven Future for dynamic WinRT async operations
// ---------------------------------------------------------------------------

pub struct WinRTAsyncFuture {
    async_info: AsyncInfo,
    completion: Option<AsyncCompletion>,
    cancel_on_drop: bool,
    defer_get_results: bool,
    _live: LiveGuard,
}

// WinRT async operations are agile objects and safe to send across threads.
unsafe impl Send for WinRTAsyncFuture {}

impl WinRTAsyncFuture {
    fn from_value(value: WinRTValue) -> Self {
        match value {
            WinRTValue::Async(a) => Self::from_async_info(a),
            _ => panic!("WinRTAsyncFuture::from_value called with non-async WinRTValue"),
        }
    }

    fn from_async_info(info: AsyncInfo) -> Self {
        Self {
            async_info: info,
            completion: None,
            cancel_on_drop: false,
            defer_get_results: false,
            _live: LiveGuard::new(&ASYNC_OPERATIONS),
        }
    }

    /// Build a future reusing an existing single-shot `AsyncCompletion`.
    pub fn from_completion(info: AsyncInfo, completion: AsyncCompletion) -> Self {
        let mut future = Self::from_async_info(info);
        future.completion = Some(completion);
        future
    }

    /// Cancel the underlying WinRT operation if this future is dropped while pending.
    pub fn cancel_on_drop(mut self) -> Self {
        self.cancel_on_drop = true;
        self
    }

    /// Complete with the async handle so GetResults can run on the consuming thread.
    pub fn defer_get_results(mut self) -> Self {
        self.defer_get_results = true;
        self
    }

    /// Call GetResults on the concrete async interface and return the WinRTValue.
    fn get_results(&self) -> Result<WinRTValue> {
        if self.async_info.status()? == AsyncStatus::Canceled {
            return Err(Error::Canceled);
        }

        let concrete = query_concrete(&self.async_info)?;
        let (_, get_results_index) = vtable_indices(&self.async_info);

        if let Some(rt) = self.async_info.result_type() {
            let mut out = rt.default_winrt_value();
            let hr = crate::call::call_winrt_method_1(
                get_results_index,
                concrete.as_raw(),
                out.out_ptr(),
            );
            hr.ok().map_err(Error::WindowsError)?;
            // Pointer types use RawPtr(null) as buffer; convert via from_out.
            if let WinRTValue::RawPtr(raw_ptr) = out {
                out = rt.from_out(raw_ptr)?;
            }

            out.sanitize_null_object();
            Ok(out)
        } else {
            let hr = crate::call::call_winrt_method_0(get_results_index, concrete.as_raw());
            hr.ok().map_err(Error::WindowsError)?;
            Ok(WinRTValue::HResult(HRESULT(0)))
        }
    }

    fn completed_value(&self) -> Result<WinRTValue> {
        if self.defer_get_results {
            Ok(WinRTValue::Async(self.async_info.clone()))
        } else {
            self.get_results()
        }
    }
}

pub type AsyncCompletedCallback = Box<dyn Fn() + Send + Sync>;

pub fn set_async_completed_handler(
    value: &WinRTValue,
    callback: AsyncCompletedCallback,
) -> Result<()> {
    let async_info = match value {
        WinRTValue::Async(info) => info.clone(),
        other => return Err(Error::ExpectedAsync(other.get_type_kind())),
    };
    let callback: Arc<dyn Fn() + Send + Sync> = Arc::from(callback);
    let handler = DynCompletedHandler::create(
        Arc::new(move |_status| callback()),
        async_info.handler_iid(),
    );
    let concrete = query_concrete(&async_info)?;
    let (set_completed_index, _) = vtable_indices(&async_info);
    let hr =
        crate::call::call_winrt_method_1(set_completed_index, concrete.as_raw(), handler.as_raw());
    hr.ok().map_err(Error::WindowsError)
}

impl Future for WinRTAsyncFuture {
    type Output = Result<WinRTValue>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.completion.is_none() {
            match AsyncCompletion::attach(&self.async_info) {
                Ok(completion) => self.completion = Some(completion),
                Err(error) => return Poll::Ready(Err(error)),
            }
        }

        let completion = self.completion.as_ref().expect("completion attached");
        match completion.state.register_waker(cx.waker()) {
            Some(AsyncStatus::Canceled) => {
                self.cancel_on_drop = false;
                Poll::Ready(Err(Error::Canceled))
            }
            Some(_) => {
                let result = self.completed_value();
                self.cancel_on_drop = false;
                Poll::Ready(result)
            }
            None => Poll::Pending,
        }
    }
}

pub fn get_async_results(value: &WinRTValue) -> Result<WinRTValue> {
    match value {
        WinRTValue::Async(info) => WinRTAsyncFuture::from_async_info(info.clone()).get_results(),
        other => Err(Error::ExpectedAsync(other.get_type_kind())),
    }
}

impl Drop for WinRTAsyncFuture {
    fn drop(&mut self) {
        if self.cancel_on_drop {
            let _ = self.async_info.cancel();
        }
    }
}

// ---------------------------------------------------------------------------
// IntoFuture for WinRTValue
// ---------------------------------------------------------------------------

impl IntoFuture for WinRTValue {
    type Output = Result<WinRTValue>;
    type IntoFuture = WinRTAsyncFuture;

    fn into_future(self) -> WinRTAsyncFuture {
        WinRTAsyncFuture::from_value(self)
    }
}

impl IntoFuture for &WinRTValue {
    type Output = Result<WinRTValue>;
    type IntoFuture = WinRTAsyncFuture;

    fn into_future(self) -> WinRTAsyncFuture {
        match self {
            WinRTValue::Async(a) => WinRTAsyncFuture::from_async_info(a.clone()),
            _ => panic!("IntoFuture for &WinRTValue called with non-async WinRTValue"),
        }
    }
}

// ---------------------------------------------------------------------------
// Progress handler — reuses delegate infrastructure
// ---------------------------------------------------------------------------

use crate::metadata_table::TypeHandle;

/// Callback type for progress notifications.
pub type ProgressCallback = Box<dyn Fn(WinRTValue) + Send + Sync>;

/// Callback type for progress notifications that can report dispatch failure.
pub type ProgressResultCallback = Box<dyn Fn(WinRTValue) -> HRESULT + Send + Sync>;

/// Create a progress handler for a WithProgress async operation.
///
/// Reuses `delegate::create_delegate` — the progress handler is simply a
/// COM delegate with `Invoke(sender, progress_value)`.
///
/// - `handler_iid`: parameterized IID of the progress handler delegate
/// - `progress_type`: TypeHandle for the progress value type
/// - `callback`: called on each progress notification (may be called from a WinRT background thread)
pub fn create_progress_handler(
    handler_iid: GUID,
    progress_type: TypeHandle,
    callback: ProgressCallback,
) -> IUnknown {
    try_create_progress_handler(handler_iid, progress_type, callback)
        .expect("failed to create WinRT progress handler")
}

/// Fallible progress-handler creation for language bindings.
pub fn try_create_progress_handler(
    handler_iid: GUID,
    progress_type: TypeHandle,
    callback: ProgressCallback,
) -> Result<IUnknown> {
    try_create_progress_handler_with_result(
        handler_iid,
        progress_type,
        Box::new(move |value| {
            callback(value);
            HRESULT(0)
        }),
    )
}

/// Create a progress handler whose callback HRESULT is returned to WinRT.
pub fn create_progress_handler_with_result(
    handler_iid: GUID,
    progress_type: TypeHandle,
    callback: ProgressResultCallback,
) -> IUnknown {
    try_create_progress_handler_with_result(handler_iid, progress_type, callback)
        .expect("failed to create WinRT progress handler")
}

/// Fallible progress-handler creation for callbacks that return an HRESULT.
pub fn try_create_progress_handler_with_result(
    handler_iid: GUID,
    progress_type: TypeHandle,
    callback: ProgressResultCallback,
) -> Result<IUnknown> {
    // Progress handler Invoke signature: (sender: Object, progress: TProgress)
    let sender_type = progress_type
        .table()
        .make(crate::metadata_table::TypeKind::Object);
    let param_types = vec![sender_type, progress_type];

    let delegate_callback: crate::delegate::DelegateCallback =
        Box::new(move |args: &[WinRTValue]| {
            // args[0] = sender, args[1] = progress value
            if args.len() >= 2 {
                callback(args[1].clone())
            } else {
                HRESULT(0)
            }
        });

    crate::delegate::try_create_delegate(handler_iid, param_types, delegate_callback)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use windows::System::Threading::{ThreadPool, WorkItemHandler};
    use windows::core::Interface;
    use windows_future::{AsyncStatus, IAsyncInfo};

    use crate::metadata_table::MetadataTable;
    use crate::result::{Error, Result};
    use crate::value::{AsyncInfo, WinRTValue};

    /// Verify SetProgress is at the same vtable offset for both WithProgress types.
    #[test]
    fn test_set_progress_vtable_offset_matches() {
        use windows_future::{IAsyncActionWithProgress_Vtbl, IAsyncOperationWithProgress_Vtbl};

        let action_offset = std::mem::offset_of!(IAsyncActionWithProgress_Vtbl<u32>, SetProgress);
        let operation_offset =
            std::mem::offset_of!(IAsyncOperationWithProgress_Vtbl<u64, u32>, SetProgress);

        assert_eq!(
            action_offset, operation_offset,
            "SetProgress vtable offset mismatch: ActionWithProgress={} vs OperationWithProgress={}",
            action_offset, operation_offset
        );

        // Also verify it's at index 6: 6 function pointers * pointer_size
        let expected = 6 * std::mem::size_of::<usize>();
        assert_eq!(
            action_offset, expected,
            "SetProgress should be at vtable index 6 (offset {}), got {}",
            expected, action_offset
        );

        println!(
            "SetProgress offset: {} (vtable index 6) -- both types match",
            action_offset
        );
    }

    #[tokio::test]
    async fn test_async_action() -> Result<()> {
        // ThreadPool.RunAsync returns IAsyncAction (no type parameters)
        let handler = WorkItemHandler::new(|_| Ok(()));
        let op = ThreadPool::RunAsync(&handler).map_err(Error::WindowsError)?;
        let async_info: IAsyncInfo = op.cast().map_err(Error::WindowsError)?;

        let reg = MetadataTable::new();
        let value = WinRTValue::Async(AsyncInfo {
            info: async_info,
            async_type: reg.async_action(),
        });
        let _result = value.await?;
        println!("IAsyncAction completed successfully");
        Ok(())
    }

    #[tokio::test]
    async fn test_deferred_get_results_keeps_async_handle() -> Result<()> {
        let handler = WorkItemHandler::new(|_| Ok(()));
        let operation = ThreadPool::RunAsync(&handler).map_err(Error::WindowsError)?;
        let info: IAsyncInfo = operation.cast().map_err(Error::WindowsError)?;
        let value = WinRTValue::Async(AsyncInfo {
            info,
            async_type: MetadataTable::new().async_action(),
        });

        let completed = value.into_future().defer_get_results().await?;
        assert!(matches!(completed, WinRTValue::Async(_)));
        assert!(matches!(
            super::get_async_results(&completed)?,
            WinRTValue::HResult(windows_core::HRESULT(0))
        ));
        Ok(())
    }

    #[test]
    fn test_completion_handler_notifies_without_executor_polling() -> Result<()> {
        let handler = WorkItemHandler::new(|_| Ok(()));
        let operation = ThreadPool::RunAsync(&handler).map_err(Error::WindowsError)?;
        let info: IAsyncInfo = operation.cast().map_err(Error::WindowsError)?;
        let value = WinRTValue::Async(AsyncInfo {
            info,
            async_type: MetadataTable::new().async_action(),
        });
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);

        super::set_async_completed_handler(
            &value,
            Box::new(move || {
                let _ = sender.send(());
            }),
        )?;

        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("completion handler should fire");
        assert!(matches!(
            super::get_async_results(&value)?,
            WinRTValue::HResult(windows_core::HRESULT(0))
        ));
        Ok(())
    }

    /// Verify progress handler IID computation matches windows-rs for known types.
    #[test]
    fn test_progress_handler_iid_u64_u64() {
        use crate::metadata_table::TypeKind;

        let reg = MetadataTable::new();
        let t_u64 = reg.make(TypeKind::U64);
        let p_u64 = reg.make(TypeKind::U64);
        let async_type = reg.async_operation_with_progress(&t_u64, &p_u64);

        // Compute our progress handler IID
        let our_iid = async_type
            .progress_handler_iid()
            .expect("should compute progress handler IID");

        // Expected IID from windows-rs:
        // AsyncOperationProgressHandler<u64, u64>
        let expected_iid =
            <windows_future::AsyncOperationProgressHandler<u64, u64> as Interface>::IID;

        assert_eq!(
            our_iid, expected_iid,
            "Progress handler IID mismatch for <u64, u64>: ours={:?} expected={:?}",
            our_iid, expected_iid
        );
        println!("Progress handler IID for <u64, u64>: {:?}", our_iid);
    }

    #[test]
    fn test_progress_handler_marshals_u64_value() {
        use crate::metadata_table::TypeKind;
        use std::sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        };
        use windows_core::{HRESULT, IUnknown_Vtbl};

        #[repr(C)]
        struct ProgressHandlerVtbl {
            base: IUnknown_Vtbl,
            invoke: unsafe extern "system" fn(
                *mut std::ffi::c_void,
                *mut std::ffi::c_void,
                *mut std::ffi::c_void,
            ) -> HRESULT,
        }

        let reg = MetadataTable::new();
        let result_type = reg.make(TypeKind::U64);
        let progress_type = reg.make(TypeKind::U64);
        let async_type = reg.async_operation_with_progress(&result_type, &progress_type);
        let handler_iid = async_type
            .progress_handler_iid()
            .expect("should have progress handler IID");

        let received = Arc::new(AtomicU64::new(0));
        let received_callback = received.clone();
        let handler = super::create_progress_handler(
            handler_iid,
            progress_type,
            Box::new(move |value| {
                if let WinRTValue::U64(value) = value {
                    received_callback.store(value, Ordering::SeqCst);
                }
            }),
        );

        let vtable = unsafe { &**(handler.as_raw() as *const *const ProgressHandlerVtbl) };
        let result = unsafe {
            (vtable.invoke)(
                handler.as_raw(),
                std::ptr::null_mut(),
                42usize as *mut std::ffi::c_void,
            )
        };

        assert!(result.is_ok());
        assert_eq!(received.load(Ordering::SeqCst), 42);

        let failing_handler = super::create_progress_handler_with_result(
            handler_iid,
            reg.make(TypeKind::U64),
            Box::new(|_| HRESULT(0x80004005u32 as i32)),
        );
        let failing_vtable =
            unsafe { &**(failing_handler.as_raw() as *const *const ProgressHandlerVtbl) };
        let result = unsafe {
            (failing_vtable.invoke)(
                failing_handler.as_raw(),
                std::ptr::null_mut(),
                42usize as *mut std::ffi::c_void,
            )
        };
        assert_eq!(result, HRESULT(0x80004005u32 as i32));
    }

    /// Test SetProgress on a real IAsyncOperationWithProgress using HTTP BufferAllAsync.
    #[tokio::test]
    async fn test_progress_handler_with_http() -> Result<()> {
        use crate::metadata_table::TypeKind;
        use std::sync::{
            Arc,
            atomic::{AtomicU32, Ordering},
        };

        // Create an HTTP client and make a request to get an IAsyncOperationWithProgress<u64, u64>
        let client = windows::Web::Http::HttpClient::new().map_err(Error::WindowsError)?;
        let uri = windows::Foundation::Uri::CreateUri(&windows_core::HSTRING::from(
            "https://httpbin.org/bytes/1024",
        ))
        .map_err(Error::WindowsError)?;

        let response_op = client.GetAsync(&uri).map_err(Error::WindowsError)?;
        let response = response_op.await.map_err(Error::WindowsError)?;
        let content = response.Content().map_err(Error::WindowsError)?;

        // BufferAllAsync returns IAsyncOperationWithProgress<u64, u64>
        let buffer_op = content.BufferAllAsync().map_err(Error::WindowsError)?;

        // Wrap as our dynamic type
        let info: IAsyncInfo = buffer_op.cast().map_err(Error::WindowsError)?;

        let reg = MetadataTable::new();
        let t_u64 = reg.make(TypeKind::U64);
        let p_u64 = reg.make(TypeKind::U64);
        let async_type = reg.async_operation_with_progress(&t_u64, &p_u64);

        let async_info = AsyncInfo {
            info,
            async_type: async_type.clone(),
        };

        // Set up progress handler
        let progress_count = Arc::new(AtomicU32::new(0));
        let progress_count2 = progress_count.clone();

        let progress_type = async_info
            .progress_type()
            .expect("should have progress type");
        let handler_iid = async_info
            .progress_handler_iid()
            .expect("should have handler IID");

        let progress_cb: super::ProgressCallback = Box::new(move |val: WinRTValue| {
            println!("Progress callback fired: {:?}", val);
            progress_count2.fetch_add(1, Ordering::SeqCst);
        });

        let handler = super::create_progress_handler(handler_iid, progress_type, progress_cb);

        // Call SetProgress - this is what was crashing
        async_info
            .set_progress_handler(&handler)
            .expect("SetProgress should succeed");

        println!("SetProgress succeeded! Awaiting result...");

        // Await the result
        let value = WinRTValue::Async(async_info);
        let result = value.await?;
        println!("BufferAllAsync completed: {:?}", result);
        println!(
            "Progress callbacks received: {}",
            progress_count.load(Ordering::SeqCst)
        );

        Ok(())
    }

    /// Verify completed handler IID for IAsyncOperationWithProgress<u64,u64>
    #[test]
    fn test_completed_handler_iid_u64_u64() {
        use crate::metadata_table::TypeKind;

        let reg = MetadataTable::new();
        let t_u64 = reg.make(TypeKind::U64);
        let p_u64 = reg.make(TypeKind::U64);
        let async_type = reg.async_operation_with_progress(&t_u64, &p_u64);

        let our_iid = async_type
            .completed_handler_iid()
            .expect("should compute completed handler IID");

        let expected_iid = <windows_future::AsyncOperationWithProgressCompletedHandler<u64, u64>
            as Interface>::IID;

        assert_eq!(
            our_iid, expected_iid,
            "Completed handler IID mismatch: ours={:?} expected={:?}",
            our_iid, expected_iid
        );
        println!("Completed handler IID for <u64, u64>: {:?}", our_iid);
    }

    /// Verify async interface IID for IAsyncOperationWithProgress<u64,u64>
    #[test]
    fn test_async_iid_u64_u64() {
        use crate::metadata_table::TypeKind;

        let reg = MetadataTable::new();
        let t_u64 = reg.make(TypeKind::U64);
        let p_u64 = reg.make(TypeKind::U64);
        let async_type = reg.async_operation_with_progress(&t_u64, &p_u64);

        let our_iid = async_type.iid().expect("should compute async IID");

        let expected_iid =
            <windows_future::IAsyncOperationWithProgress<u64, u64> as Interface>::IID;

        assert_eq!(
            our_iid, expected_iid,
            "Async IID mismatch: ours={:?} expected={:?}",
            our_iid, expected_iid
        );
        println!(
            "Async IID for IAsyncOperationWithProgress<u64, u64>: {:?}",
            our_iid
        );
    }

    /// Test await on WithProgress WITHOUT setting progress handler (baseline).
    #[tokio::test]
    async fn test_with_progress_no_handler() -> Result<()> {
        use crate::metadata_table::TypeKind;

        let client = windows::Web::Http::HttpClient::new().map_err(Error::WindowsError)?;
        let uri = windows::Foundation::Uri::CreateUri(&windows_core::HSTRING::from(
            "https://httpbin.org/bytes/1024",
        ))
        .map_err(Error::WindowsError)?;

        let response_op = client.GetAsync(&uri).map_err(Error::WindowsError)?;
        let response = response_op.await.map_err(Error::WindowsError)?;
        let content = response.Content().map_err(Error::WindowsError)?;

        let buffer_op = content.BufferAllAsync().map_err(Error::WindowsError)?;

        let info: IAsyncInfo = buffer_op.cast().map_err(Error::WindowsError)?;

        let reg = MetadataTable::new();
        let t_u64 = reg.make(TypeKind::U64);
        let p_u64 = reg.make(TypeKind::U64);
        let async_type = reg.async_operation_with_progress(&t_u64, &p_u64);

        let value = WinRTValue::Async(AsyncInfo { info, async_type });

        let result = value.await?;
        println!("WithProgress (no handler) completed: {:?}", result);
        Ok(())
    }

    /// Verify get_results for IAsyncOperationWithProgress<u32, u32> (WriteAsync).
    /// Compares dynwinrt result against windows-rs typed result.
    #[tokio::test]
    async fn test_get_results_u32_write_async() -> Result<()> {
        use crate::metadata_table::TypeKind;
        use windows::Storage::Streams::{Buffer, IOutputStream, InMemoryRandomAccessStream};

        let stream = InMemoryRandomAccessStream::new().map_err(Error::WindowsError)?;
        let output: IOutputStream = stream.cast().map_err(Error::WindowsError)?;

        let buf_size: u32 = 1234;
        let buffer = Buffer::Create(buf_size).map_err(Error::WindowsError)?;
        buffer.SetLength(buf_size).map_err(Error::WindowsError)?;

        // windows-rs typed call for reference
        let typed_op = output.WriteAsync(&buffer).map_err(Error::WindowsError)?;
        let typed_result = typed_op.await.map_err(Error::WindowsError)?;
        println!("windows-rs WriteAsync result: {} bytes", typed_result);
        assert_eq!(typed_result, buf_size);

        // Now test via dynwinrt
        let buffer2 = Buffer::Create(buf_size).map_err(Error::WindowsError)?;
        buffer2.SetLength(buf_size).map_err(Error::WindowsError)?;

        let dyn_op = output.WriteAsync(&buffer2).map_err(Error::WindowsError)?;
        let info: IAsyncInfo = dyn_op.cast().map_err(Error::WindowsError)?;

        let reg = MetadataTable::new();
        let t_u32 = reg.make(TypeKind::U32);
        let p_u32 = reg.make(TypeKind::U32);
        let async_type = reg.async_operation_with_progress(&t_u32, &p_u32);

        let value = WinRTValue::Async(AsyncInfo { info, async_type });
        let result = value.await?;
        println!("dynwinrt WriteAsync result: {:?}", result);

        match result {
            WinRTValue::U32(v) => assert_eq!(v, buf_size, "u32 result mismatch"),
            other => panic!("Expected U32, got {:?}", other),
        }

        println!("get_results u32 verification passed!");
        Ok(())
    }

    /// Verify get_results for IAsyncOperationWithProgress<u64, u64> (BufferAllAsync).
    /// Compares dynwinrt result against windows-rs typed result.
    #[tokio::test]
    async fn test_get_results_u64_buffer_all() -> Result<()> {
        use crate::metadata_table::TypeKind;
        use windows::Storage::Streams::Buffer;
        use windows::Web::Http::HttpBufferContent;

        fn buffer_content(size: u32) -> Result<HttpBufferContent> {
            let buffer = Buffer::Create(size).map_err(Error::WindowsError)?;
            buffer.SetLength(size).map_err(Error::WindowsError)?;
            HttpBufferContent::CreateFromBuffer(&buffer).map_err(Error::WindowsError)
        }

        let expected_size = 512u64;
        let content = buffer_content(expected_size as u32)?;

        // windows-rs typed
        let typed_result = content
            .BufferAllAsync()
            .map_err(Error::WindowsError)?
            .await
            .map_err(Error::WindowsError)?;
        println!("windows-rs BufferAllAsync: {} bytes", typed_result);
        assert_eq!(typed_result, expected_size);

        // dynwinrt
        let content2 = buffer_content(expected_size as u32)?;
        let dyn_op = content2.BufferAllAsync().map_err(Error::WindowsError)?;
        let info: IAsyncInfo = dyn_op.cast().map_err(Error::WindowsError)?;

        let reg = MetadataTable::new();
        let t_u64 = reg.make(TypeKind::U64);
        let p_u64 = reg.make(TypeKind::U64);
        let async_type = reg.async_operation_with_progress(&t_u64, &p_u64);

        let value = WinRTValue::Async(AsyncInfo { info, async_type });
        let result = value.await?;
        println!("dynwinrt BufferAllAsync: {:?}", result);

        match result {
            WinRTValue::U64(v) => assert_eq!(v, expected_size, "u64 result mismatch"),
            other => panic!("Expected U64, got {:?}", other),
        }

        println!("get_results u64 verification passed!");
        Ok(())
    }

    /// Verify that `AsyncInfo::cancel()` causes the future to resolve with
    /// `Error::Canceled`. Uses ThreadPool.RunAsync with a sleep — the work item
    /// cooperatively checks status, but more importantly we cancel BEFORE first
    /// poll so the fast path in `WinRTAsyncFuture::poll` sees Canceled status.
    #[tokio::test]
    async fn test_async_cancel_returns_canceled() -> Result<()> {
        // Spawn a long-running work item (5s sleep). We cancel before awaiting,
        // so the operation never gets to "Started" → "Completed" — it transitions
        // straight to "Canceled" once the runtime observes the request.
        let handler = WorkItemHandler::new(|_action| {
            std::thread::sleep(std::time::Duration::from_secs(5));
            Ok(())
        });
        let op = ThreadPool::RunAsync(&handler).map_err(Error::WindowsError)?;
        let info: IAsyncInfo = op.cast().map_err(Error::WindowsError)?;

        let reg = MetadataTable::new();
        let async_info = AsyncInfo {
            info,
            async_type: reg.async_action(),
        };

        // Cancel immediately, before any poll.
        async_info.cancel()?;

        // Allow the WinRT runtime a brief moment to flip the status to Canceled.
        // Without this, a race may leave the operation in Started state and the
        // SetCompleted callback path will eventually fire as Canceled instead.
        std::thread::sleep(std::time::Duration::from_millis(100));

        let value = WinRTValue::Async(async_info);
        let result = value.await;

        match result {
            Err(Error::Canceled) => {
                println!("Got Error::Canceled as expected");
                Ok(())
            }
            other => panic!(
                "Expected Err(Error::Canceled), got {:?}",
                other
                    .map(|v| format!("Ok({:?})", v))
                    .unwrap_or_else(|e| format!("Err({:?})", e))
            ),
        }
    }

    #[test]
    fn test_cancel_on_drop_cancels_pending_operation() -> Result<()> {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let started = Arc::new(AtomicBool::new(false));
        let started_callback = started.clone();
        let release = Arc::new(AtomicBool::new(false));
        let release_callback = release.clone();
        let handler = WorkItemHandler::new(move |_| {
            started_callback.store(true, Ordering::SeqCst);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !release_callback.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Ok(())
        });
        let operation = ThreadPool::RunAsync(&handler).map_err(Error::WindowsError)?;
        let info: IAsyncInfo = operation.cast().map_err(Error::WindowsError)?;
        let value = WinRTValue::Async(AsyncInfo {
            info: info.clone(),
            async_type: MetadataTable::new().async_action(),
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !started.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(started.load(Ordering::SeqCst), "work item did not start");

        drop(value.into_future().cancel_on_drop());

        let cancel_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while info.Status().map_err(Error::WindowsError)? == AsyncStatus::Started
            && std::time::Instant::now() < cancel_deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let status = info.Status().map_err(Error::WindowsError)?;
        release.store(true, Ordering::SeqCst);
        assert_eq!(status, AsyncStatus::Canceled);
        Ok(())
    }

    /// Verify `cancel()` on an already-completed async operation is a no-op
    /// (does not error). WinRT spec: Cancel after completion is silently ignored.
    #[tokio::test]
    async fn test_async_cancel_after_completion_is_noop() -> Result<()> {
        let handler = WorkItemHandler::new(|_| Ok(()));
        let op = ThreadPool::RunAsync(&handler).map_err(Error::WindowsError)?;
        let info: IAsyncInfo = op.cast().map_err(Error::WindowsError)?;

        let reg = MetadataTable::new();
        let async_info = AsyncInfo {
            info: info.clone(),
            async_type: reg.async_action(),
        };

        // Wait for completion first.
        let value = WinRTValue::Async(AsyncInfo {
            info,
            async_type: reg.async_action(),
        });
        let _ = value.await?;

        // Cancel after completion — must not error.
        async_info.cancel()?;
        println!("cancel() after completion succeeded (no-op)");
        Ok(())
    }

    #[test]
    fn test_void_action_get_results_calls_zero_arg_slots() -> Result<()> {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };
        use windows_core::HRESULT;

        use crate::metadata_table::{
            ASYNC_ACTION_COMPLETED_HANDLER, ASYNC_ACTION_PROGRESS_HANDLER,
            ASYNC_ACTION_WITH_PROGRESS_COMPLETED_HANDLER,
        };
        use crate::signature::MethodSignature;
        use crate::winrt_implementation::{
            WinRtImplementation, WinRtImplementationPlan, WinRtInterfaceDefinition,
            WinRtMethodDefinition, WinRtThreadingPolicy,
        };

        let table = MetadataTable::new();
        let status_type = table.enum_type("Windows.Foundation.AsyncStatus", Vec::new());
        let info_def = WinRtInterfaceDefinition {
            name: "Windows.Foundation.IAsyncInfo".into(),
            interface_type: table.interface(IAsyncInfo::IID),
            required_iids: Vec::new(),
            methods: vec![
                WinRtMethodDefinition {
                    name: "get_Id".into(),
                    vtable_index: 6,
                    signature: MethodSignature::new(&table).add_out(table.u32_type()),
                },
                WinRtMethodDefinition {
                    name: "get_Status".into(),
                    vtable_index: 7,
                    signature: MethodSignature::new(&table).add_out(status_type.clone()),
                },
                WinRtMethodDefinition {
                    name: "get_ErrorCode".into(),
                    vtable_index: 8,
                    signature: MethodSignature::new(&table).add_out(table.hresult()),
                },
                WinRtMethodDefinition {
                    name: "Cancel".into(),
                    vtable_index: 9,
                    signature: MethodSignature::new(&table),
                },
                WinRtMethodDefinition {
                    name: "Close".into(),
                    vtable_index: 10,
                    signature: MethodSignature::new(&table),
                },
            ],
        };

        // 1. IAsyncAction (GetResults at vtable slot 8, zero arguments)
        let action_type = table.async_action();
        let action_iid = action_type.iid().unwrap();
        let action_handler = table.delegate(ASYNC_ACTION_COMPLETED_HANDLER);
        let action_calls = Arc::new(AtomicUsize::new(0));
        let action_fail = Arc::new(AtomicBool::new(false));
        let action_calls_cb = action_calls.clone();
        let action_fail_cb = action_fail.clone();
        let action_plan = WinRtImplementationPlan::new(
            vec![
                WinRtInterfaceDefinition {
                    name: "Windows.Foundation.IAsyncAction".into(),
                    interface_type: table.interface(action_iid),
                    required_iids: vec![IAsyncInfo::IID],
                    methods: vec![
                        WinRtMethodDefinition {
                            name: "put_Completed".into(),
                            vtable_index: 6,
                            signature: MethodSignature::new(&table).add_in(action_handler.clone()),
                        },
                        WinRtMethodDefinition {
                            name: "get_Completed".into(),
                            vtable_index: 7,
                            signature: MethodSignature::new(&table).add_out(action_handler),
                        },
                        WinRtMethodDefinition {
                            name: "GetResults".into(),
                            vtable_index: 8,
                            signature: MethodSignature::new(&table),
                        },
                    ],
                },
                info_def.clone(),
            ],
            WinRtThreadingPolicy::OwnerThread,
        )
        .map_err(Error::WindowsError)?;
        let action_status_type = status_type.clone();
        let action_owner = WinRtImplementation::new(
            action_plan,
            Arc::new(move |iface, slot, _| {
                if iface == 1 && slot == 7 {
                    let status = if action_fail_cb.load(Ordering::SeqCst) {
                        AsyncStatus::Error
                    } else {
                        AsyncStatus::Completed
                    };
                    return Ok(vec![
                        action_status_type
                            .enum_value(i64::from(status.0))
                            .expect("valid AsyncStatus enum value"),
                    ]);
                }
                if iface == 0 && slot == 8 {
                    action_calls_cb.fetch_add(1, Ordering::SeqCst);
                    if action_fail_cb.load(Ordering::SeqCst) {
                        return Err(windows_core::Error::new(
                            HRESULT(0x80004005u32 as i32),
                            "action failed",
                        ));
                    }
                }
                Ok(Vec::new())
            }),
            None,
        )
        .map_err(Error::WindowsError)?;
        let action_info: IAsyncInfo = action_owner
            .to_value()
            .map_err(Error::WindowsError)?
            .as_object()
            .unwrap()
            .cast()
            .map_err(Error::WindowsError)?;
        let action_value = WinRTValue::Async(AsyncInfo {
            info: action_info,
            async_type: action_type,
        });
        assert!(matches!(
            super::get_async_results(&action_value)?,
            WinRTValue::HResult(HRESULT(0))
        ));
        assert_eq!(action_calls.load(Ordering::SeqCst), 1);
        action_fail.store(true, Ordering::SeqCst);
        let err = super::get_async_results(&action_value).unwrap_err();
        assert!(
            matches!(err, Error::WindowsError(ref e) if e.code() == HRESULT(0x80004005u32 as i32))
        );
        assert_eq!(action_calls.load(Ordering::SeqCst), 2);

        // 2. IAsyncActionWithProgress<u32> (GetResults at vtable slot 10, zero arguments)
        let u32_type = table.u32_type();
        let awp_type = table.async_action_with_progress(&u32_type);
        let awp_iid = awp_type.iid().unwrap();
        let progress_iid = table
            .parameterized(
                &table.generic(ASYNC_ACTION_PROGRESS_HANDLER, 1),
                &[u32_type.clone()],
            )
            .iid()
            .unwrap();
        let completed_iid = table
            .parameterized(
                &table.generic(ASYNC_ACTION_WITH_PROGRESS_COMPLETED_HANDLER, 1),
                &[u32_type],
            )
            .iid()
            .unwrap();
        let progress_handler = table.delegate(progress_iid);
        let completed_handler = table.delegate(completed_iid);
        let awp_calls = Arc::new(AtomicUsize::new(0));
        let awp_calls_cb = awp_calls.clone();
        let awp_plan = WinRtImplementationPlan::new(
            vec![
                WinRtInterfaceDefinition {
                    name: "Windows.Foundation.IAsyncActionWithProgress`1<UInt32>".into(),
                    interface_type: table.interface(awp_iid),
                    required_iids: vec![IAsyncInfo::IID],
                    methods: vec![
                        WinRtMethodDefinition {
                            name: "put_Progress".into(),
                            vtable_index: 6,
                            signature: MethodSignature::new(&table)
                                .add_in(progress_handler.clone()),
                        },
                        WinRtMethodDefinition {
                            name: "get_Progress".into(),
                            vtable_index: 7,
                            signature: MethodSignature::new(&table).add_out(progress_handler),
                        },
                        WinRtMethodDefinition {
                            name: "put_Completed".into(),
                            vtable_index: 8,
                            signature: MethodSignature::new(&table)
                                .add_in(completed_handler.clone()),
                        },
                        WinRtMethodDefinition {
                            name: "get_Completed".into(),
                            vtable_index: 9,
                            signature: MethodSignature::new(&table).add_out(completed_handler),
                        },
                        WinRtMethodDefinition {
                            name: "GetResults".into(),
                            vtable_index: 10,
                            signature: MethodSignature::new(&table),
                        },
                    ],
                },
                info_def,
            ],
            WinRtThreadingPolicy::OwnerThread,
        )
        .map_err(Error::WindowsError)?;
        let awp_status_type = status_type.clone();
        let awp_owner = WinRtImplementation::new(
            awp_plan,
            Arc::new(move |iface, slot, _| {
                if iface == 1 && slot == 7 {
                    return Ok(vec![
                        awp_status_type
                            .enum_value(i64::from(AsyncStatus::Completed.0))
                            .expect("valid AsyncStatus enum value"),
                    ]);
                }
                if iface == 0 && slot == 10 {
                    awp_calls_cb.fetch_add(1, Ordering::SeqCst);
                }
                Ok(Vec::new())
            }),
            None,
        )
        .map_err(Error::WindowsError)?;
        let awp_info: IAsyncInfo = awp_owner
            .to_value()
            .map_err(Error::WindowsError)?
            .as_object()
            .unwrap()
            .cast()
            .map_err(Error::WindowsError)?;
        let awp_value = WinRTValue::Async(AsyncInfo {
            info: awp_info,
            async_type: awp_type,
        });
        assert!(matches!(
            super::get_async_results(&awp_value)?,
            WinRTValue::HResult(HRESULT(0))
        ));
        assert_eq!(awp_calls.load(Ordering::SeqCst), 1);

        Ok(())
    }

    #[test]
    fn test_completion_wait_terminal_timeout_handles_duration_max() {
        use std::time::Duration;

        let already_done = super::AsyncCompletion::from_terminal_status(AsyncStatus::Completed);
        assert_eq!(
            already_done.wait_terminal_timeout(Duration::MAX),
            Some(AsyncStatus::Completed)
        );
        assert_eq!(
            already_done.wait_terminal_timeout(Duration::ZERO),
            Some(AsyncStatus::Completed)
        );

        let handler = WorkItemHandler::new(|_| {
            std::thread::sleep(Duration::from_millis(10));
            Ok(())
        });
        let op = ThreadPool::RunAsync(&handler).unwrap();
        let info: IAsyncInfo = op.cast().unwrap();
        let async_info = AsyncInfo {
            info,
            async_type: MetadataTable::new().async_action(),
        };
        let completion = super::AsyncCompletion::attach(&async_info).unwrap();
        assert_eq!(
            completion.wait_terminal_timeout(Duration::MAX),
            Some(AsyncStatus::Completed)
        );
    }
}
