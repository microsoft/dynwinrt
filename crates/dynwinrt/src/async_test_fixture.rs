// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Synthetic slow-canceling WinRT async + `IClosable` COM fixtures for testing
//! cancellation, progress-callback drain, resource-close, and apartment-exit
//! races without requiring NPU/QNN or optional OS packages.

use std::ffi::c_void;
use std::mem::offset_of;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows_core::{GUID, HRESULT, HSTRING, IInspectable, IInspectable_Vtbl, IUnknown, Interface};
use windows_future::{
    AsyncOperationProgressHandler, AsyncOperationWithProgressCompletedHandler, AsyncStatus,
    IAsyncInfo, IAsyncInfo_Vtbl, IAsyncOperationWithProgress,
};

use crate::metadata_table::MetadataTable;
use crate::value::{AsyncInfo, WinRTValue};

const E_INVALIDARG: HRESULT = HRESULT(0x80070057u32 as i32);
const E_NOINTERFACE: HRESULT = HRESULT(0x80004002u32 as i32);
const E_POINTER: HRESULT = HRESULT(0x80004003u32 as i32);
const E_ILLEGAL_METHOD_CALL: HRESULT = HRESULT(0x8000000Eu32 as i32);
const E_ILLEGAL_DELEGATE_ASSIGNMENT: HRESULT = HRESULT(0x80000018u32 as i32);

/// `Windows.Foundation.IClosable` IID.
pub const ICLOSABLE_IID: GUID = GUID::from_u128(0x30d5a829_7fa4_4026_83bb_d75bae4ea99e);

// ---------------------------------------------------------------------------
// SlowCancelResource — synthetic IClosable parent resource (models ctx/model)
// ---------------------------------------------------------------------------

#[repr(C)]
struct IClosableVtbl {
    base: IInspectable_Vtbl,
    close: unsafe extern "system" fn(this: *mut c_void) -> HRESULT,
}

#[derive(Default)]
pub struct SlowCancelResourceState {
    closed: AtomicBool,
    close_count: AtomicUsize,
    active_ops: AtomicUsize,
    closed_while_active: AtomicBool,
    use_after_close_count: AtomicUsize,
}

impl SlowCancelResourceState {
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub fn close_count(&self) -> usize {
        self.close_count.load(Ordering::Acquire)
    }

    pub fn active_ops(&self) -> usize {
        self.active_ops.load(Ordering::Acquire)
    }

    pub fn closed_while_active(&self) -> bool {
        self.closed_while_active.load(Ordering::Acquire)
    }

    pub fn use_after_close_count(&self) -> usize {
        self.use_after_close_count.load(Ordering::Acquire)
    }

    fn record_access(&self) {
        if self.closed.load(Ordering::Acquire) {
            self.closed_while_active.store(true, Ordering::Release);
            self.use_after_close_count.fetch_add(1, Ordering::AcqRel);
        }
    }
}

#[repr(C)]
struct SlowCancelResourceCom {
    vtable: *const IClosableVtbl,
    ref_count: windows_core::imp::RefCount,
    state: Arc<SlowCancelResourceState>,
}

impl SlowCancelResourceCom {
    const VTBL: IClosableVtbl = IClosableVtbl {
        base: IInspectable_Vtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi,
                AddRef: Self::add_ref,
                Release: Self::release,
            },
            GetIids: Self::get_iids,
            GetRuntimeClassName: Self::get_runtime_class_name,
            GetTrustLevel: Self::get_trust_level,
        },
        close: Self::close,
    };

    fn create(state: Arc<SlowCancelResourceState>) -> IUnknown {
        let obj = Box::new(Self {
            vtable: &Self::VTBL,
            ref_count: windows_core::imp::RefCount::new(1),
            state,
        });
        unsafe { IUnknown::from_raw(Box::into_raw(obj) as *mut c_void) }
    }

    unsafe extern "system" fn qi(
        this: *mut c_void,
        iid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        if iid.is_null() || ppv.is_null() {
            return E_POINTER;
        }
        let iid = unsafe { &*iid };
        let obj = unsafe { &*(this as *const Self) };
        if *iid == IUnknown::IID
            || *iid == IInspectable::IID
            || *iid == ICLOSABLE_IID
            || *iid == windows_core::imp::IAgileObject::IID
        {
            unsafe { *ppv = this };
            unsafe { Self::add_ref(this) };
            HRESULT(0)
        } else if *iid == windows_core::imp::IMarshal::IID {
            unsafe {
                obj.ref_count.add_ref();
                windows_core::imp::marshaler(core::mem::transmute(this), ppv)
            }
        } else {
            unsafe { *ppv = std::ptr::null_mut() };
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        unsafe { &*(this as *const Self) }.ref_count.add_ref()
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        let obj = unsafe { &*(this as *const Self) };
        let remaining = obj.ref_count.release();
        if remaining == 0 {
            unsafe { drop(Box::from_raw(this as *mut Self)) };
        }
        remaining
    }

    unsafe extern "system" fn get_iids(
        _this: *mut c_void,
        count: *mut u32,
        iids: *mut *mut GUID,
    ) -> HRESULT {
        if count.is_null() || iids.is_null() {
            return E_POINTER;
        }
        unsafe {
            *count = 0;
            *iids = std::ptr::null_mut();
        }
        HRESULT(0)
    }

    unsafe extern "system" fn get_runtime_class_name(
        _this: *mut c_void,
        name: *mut *mut c_void,
    ) -> HRESULT {
        if name.is_null() {
            return E_POINTER;
        }
        let class_name = HSTRING::from("DynWinRT.Test.SlowCancelResource");
        unsafe { *name = std::mem::transmute::<HSTRING, *mut c_void>(class_name) };
        HRESULT(0)
    }

    unsafe extern "system" fn get_trust_level(_this: *mut c_void, level: *mut i32) -> HRESULT {
        if level.is_null() {
            return E_POINTER;
        }
        unsafe { *level = 0 };
        HRESULT(0)
    }

    unsafe extern "system" fn close(this: *mut c_void) -> HRESULT {
        let obj = unsafe { &*(this as *const Self) };
        obj.state.close_count.fetch_add(1, Ordering::AcqRel);
        obj.state.closed.store(true, Ordering::Release);
        if obj.state.active_ops.load(Ordering::Acquire) > 0 {
            obj.state.closed_while_active.store(true, Ordering::Release);
        }
        HRESULT(0)
    }
}

/// Owned handle to a synthetic `IClosable` resource and its observable state.
pub struct SlowCancelResource {
    pub object: IUnknown,
    pub state: Arc<SlowCancelResourceState>,
}

// SlowCancelResourceCom implements IAgileObject + FTM with atomic state.
unsafe impl Send for SlowCancelResource {}
unsafe impl Sync for SlowCancelResource {}

impl SlowCancelResource {
    pub fn new() -> Self {
        let state = Arc::new(SlowCancelResourceState::default());
        let object = SlowCancelResourceCom::create(state.clone());
        Self { object, state }
    }

    pub fn close_native(&self) -> HRESULT {
        let vtable = unsafe { &**(self.object.as_raw() as *const *const IClosableVtbl) };
        unsafe { (vtable.close)(self.object.as_raw()) }
    }
}

impl Default for SlowCancelResource {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// SlowCancelOperation — synthetic IAsyncOperationWithProgress<HSTRING, HSTRING>
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlowCancelMode {
    /// Streams progress tokens until cancelled; after `Cancel()` continues
    /// working for `cancel_delay_ms`, emits `post_cancel_progress` tokens,
    /// checks resource liveness, then completes with `AsyncStatus::Canceled`.
    SlowCancel,
    /// Ignores `Cancel()` until `release_hung()` is explicitly called by the test.
    IgnoreCancel,
    /// Completes normally with `AsyncStatus::Completed` after `cancel_delay_ms`
    /// even if `Cancel()` was requested.
    RaceCompleteOnCancel,
    /// Completes with `AsyncStatus::Error` and `error_hresult`.
    FailWithError,
    /// Completes normally after emitting `initial_progress` tokens.
    CompleteNormally,
}

#[derive(Clone, Debug)]
pub struct SlowCancelConfig {
    pub mode: SlowCancelMode,
    pub agile: bool,
    pub progress_interval_ms: u64,
    pub initial_progress: usize,
    pub cancel_delay_ms: u64,
    pub post_cancel_progress: usize,
    pub error_hresult: HRESULT,
    pub result_text: String,
}

impl Default for SlowCancelConfig {
    fn default() -> Self {
        Self {
            mode: SlowCancelMode::SlowCancel,
            agile: true,
            progress_interval_ms: 5,
            initial_progress: 4,
            cancel_delay_ms: 60,
            post_cancel_progress: 3,
            error_hresult: HRESULT(0x80004005u32 as i32),
            result_text: "synthetic-result".to_string(),
        }
    }
}

struct OpSync {
    status: AsyncStatus,
    cancel_requested: bool,
    manual_release: bool,
    completed_handler: Option<AsyncOperationWithProgressCompletedHandler<HSTRING, HSTRING>>,
    progress_handler: Option<AsyncOperationProgressHandler<HSTRING, HSTRING>>,
    completed_set: bool,
    closed: bool,
}

// WinRT completion/progress delegates in our test fixtures are agile (IAgileObject + FTM),
// and access is serialized by SlowCancelOpState::sync.
unsafe impl Send for OpSync {}

pub struct SlowCancelOpState {
    sync: Mutex<OpSync>,
    cv: Condvar,
    cancel_count: AtomicUsize,
    progress_invocations: AtomicUsize,
    post_cancel_progress_invocations: AtomicUsize,
    completed_invocations: AtomicUsize,
    worker_exited: AtomicBool,
    com_destroyed: AtomicBool,
    error_code: AtomicI32,
    result_text: String,
    resource: Arc<SlowCancelResourceState>,
}

impl SlowCancelOpState {
    pub fn cancel_count(&self) -> usize {
        self.cancel_count.load(Ordering::Acquire)
    }

    pub fn progress_invocations(&self) -> usize {
        self.progress_invocations.load(Ordering::Acquire)
    }

    pub fn post_cancel_progress_invocations(&self) -> usize {
        self.post_cancel_progress_invocations
            .load(Ordering::Acquire)
    }

    pub fn completed_invocations(&self) -> usize {
        self.completed_invocations.load(Ordering::Acquire)
    }

    pub fn worker_exited(&self) -> bool {
        self.worker_exited.load(Ordering::Acquire)
    }

    pub fn com_destroyed(&self) -> bool {
        self.com_destroyed.load(Ordering::Acquire)
    }

    pub fn status(&self) -> AsyncStatus {
        self.sync.lock().unwrap().status
    }

    /// Unblock an `IgnoreCancel` operation so tests can finish cleanly.
    pub fn release_hung(&self) {
        let mut guard = self.sync.lock().unwrap();
        guard.manual_release = true;
        self.cv.notify_all();
    }

    pub fn wait_worker_exit(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = self.sync.lock().unwrap();
        while !self.worker_exited.load(Ordering::Acquire) {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, res) = self.cv.wait_timeout(guard, deadline - now).unwrap();
            guard = next;
            if res.timed_out() && !self.worker_exited.load(Ordering::Acquire) {
                return false;
            }
        }
        true
    }
}

#[repr(C)]
struct IAsyncOperationWithProgressHStringVtbl {
    base: IInspectable_Vtbl,
    put_progress: unsafe extern "system" fn(this: *mut c_void, handler: *mut c_void) -> HRESULT,
    get_progress:
        unsafe extern "system" fn(this: *mut c_void, handler: *mut *mut c_void) -> HRESULT,
    put_completed: unsafe extern "system" fn(this: *mut c_void, handler: *mut c_void) -> HRESULT,
    get_completed:
        unsafe extern "system" fn(this: *mut c_void, handler: *mut *mut c_void) -> HRESULT,
    get_results: unsafe extern "system" fn(this: *mut c_void, result: *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct SlowCancelOperationCom {
    op_vtable: *const IAsyncOperationWithProgressHStringVtbl,
    info_vtable: *const IAsyncInfo_Vtbl,
    ref_count: windows_core::imp::RefCount,
    agile: bool,
    state: Arc<SlowCancelOpState>,
}

const INFO_VTBL_OFFSET: usize = offset_of!(SlowCancelOperationCom, info_vtable);

impl SlowCancelOperationCom {
    const OP_VTBL: IAsyncOperationWithProgressHStringVtbl =
        IAsyncOperationWithProgressHStringVtbl {
            base: IInspectable_Vtbl {
                base: windows_core::IUnknown_Vtbl {
                    QueryInterface: Self::op_qi,
                    AddRef: Self::op_add_ref,
                    Release: Self::op_release,
                },
                GetIids: Self::get_iids,
                GetRuntimeClassName: Self::get_runtime_class_name,
                GetTrustLevel: Self::get_trust_level,
            },
            put_progress: Self::put_progress,
            get_progress: Self::get_progress,
            put_completed: Self::put_completed,
            get_completed: Self::get_completed,
            get_results: Self::get_results,
        };

    const INFO_VTBL: IAsyncInfo_Vtbl = IAsyncInfo_Vtbl {
        base__: IInspectable_Vtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::info_qi,
                AddRef: Self::info_add_ref,
                Release: Self::info_release,
            },
            GetIids: Self::info_get_iids,
            GetRuntimeClassName: Self::info_get_runtime_class_name,
            GetTrustLevel: Self::info_get_trust_level,
        },
        Id: Self::info_id,
        Status: Self::info_status,
        ErrorCode: Self::info_error_code,
        Cancel: Self::info_cancel,
        Close: Self::info_close,
    };

    fn op_iid() -> GUID {
        <IAsyncOperationWithProgress<HSTRING, HSTRING> as Interface>::IID
    }

    unsafe fn from_info_ptr(this: *mut c_void) -> *mut Self {
        unsafe { (this as *mut u8).sub(INFO_VTBL_OFFSET) as *mut Self }
    }

    unsafe fn qi_root(root: *mut Self, iid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
        if iid.is_null() || ppv.is_null() {
            return E_POINTER;
        }
        let iid = unsafe { &*iid };
        let obj = unsafe { &*root };
        if *iid == IUnknown::IID || *iid == IInspectable::IID || *iid == Self::op_iid() {
            unsafe { *ppv = root as *mut c_void };
            obj.ref_count.add_ref();
            HRESULT(0)
        } else if *iid == IAsyncInfo::IID {
            let info_ptr = unsafe { (root as *mut u8).add(INFO_VTBL_OFFSET) as *mut c_void };
            unsafe { *ppv = info_ptr };
            obj.ref_count.add_ref();
            HRESULT(0)
        } else if obj.agile && *iid == windows_core::imp::IAgileObject::IID {
            unsafe { *ppv = root as *mut c_void };
            obj.ref_count.add_ref();
            HRESULT(0)
        } else if obj.agile && *iid == windows_core::imp::IMarshal::IID {
            unsafe {
                obj.ref_count.add_ref();
                windows_core::imp::marshaler(core::mem::transmute(root as *mut c_void), ppv)
            }
        } else {
            unsafe { *ppv = std::ptr::null_mut() };
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn op_qi(
        this: *mut c_void,
        iid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        unsafe { Self::qi_root(this as *mut Self, iid, ppv) }
    }

    unsafe extern "system" fn op_add_ref(this: *mut c_void) -> u32 {
        unsafe { &*(this as *const Self) }.ref_count.add_ref()
    }

    unsafe extern "system" fn op_release(this: *mut c_void) -> u32 {
        let obj = unsafe { &*(this as *const Self) };
        let remaining = obj.ref_count.release();
        if remaining == 0 {
            obj.state.com_destroyed.store(true, Ordering::Release);
            unsafe { drop(Box::from_raw(this as *mut Self)) };
        }
        remaining
    }

    unsafe extern "system" fn info_qi(
        this: *mut c_void,
        iid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        unsafe { Self::qi_root(Self::from_info_ptr(this), iid, ppv) }
    }

    unsafe extern "system" fn info_add_ref(this: *mut c_void) -> u32 {
        unsafe { Self::op_add_ref(Self::from_info_ptr(this) as *mut c_void) }
    }

    unsafe extern "system" fn info_release(this: *mut c_void) -> u32 {
        unsafe { Self::op_release(Self::from_info_ptr(this) as *mut c_void) }
    }

    unsafe extern "system" fn get_iids(
        _this: *mut c_void,
        count: *mut u32,
        iids: *mut *mut GUID,
    ) -> HRESULT {
        if count.is_null() || iids.is_null() {
            return E_POINTER;
        }
        unsafe {
            *count = 0;
            *iids = std::ptr::null_mut();
        }
        HRESULT(0)
    }

    unsafe extern "system" fn info_get_iids(
        this: *mut c_void,
        count: *mut u32,
        iids: *mut *mut GUID,
    ) -> HRESULT {
        unsafe { Self::get_iids(Self::from_info_ptr(this) as *mut c_void, count, iids) }
    }

    unsafe extern "system" fn get_runtime_class_name(
        _this: *mut c_void,
        name: *mut *mut c_void,
    ) -> HRESULT {
        if name.is_null() {
            return E_POINTER;
        }
        let class_name = HSTRING::from("DynWinRT.Test.SlowCancelOperation");
        unsafe { *name = std::mem::transmute::<HSTRING, *mut c_void>(class_name) };
        HRESULT(0)
    }

    unsafe extern "system" fn info_get_runtime_class_name(
        this: *mut c_void,
        name: *mut *mut c_void,
    ) -> HRESULT {
        unsafe { Self::get_runtime_class_name(Self::from_info_ptr(this) as *mut c_void, name) }
    }

    unsafe extern "system" fn get_trust_level(_this: *mut c_void, level: *mut i32) -> HRESULT {
        if level.is_null() {
            return E_POINTER;
        }
        unsafe { *level = 0 };
        HRESULT(0)
    }

    unsafe extern "system" fn info_get_trust_level(this: *mut c_void, level: *mut i32) -> HRESULT {
        unsafe { Self::get_trust_level(Self::from_info_ptr(this) as *mut c_void, level) }
    }

    unsafe extern "system" fn put_progress(this: *mut c_void, handler: *mut c_void) -> HRESULT {
        let obj = unsafe { &*(this as *const Self) };
        let new_handler = if handler.is_null() {
            None
        } else {
            let borrowed = unsafe { IUnknown::from_raw_borrowed(&handler) };
            let Some(unknown) = borrowed else {
                return E_INVALIDARG;
            };
            match unknown.cast::<AsyncOperationProgressHandler<HSTRING, HSTRING>>() {
                Ok(h) => Some(h),
                Err(e) => return e.code(),
            }
        };

        let mut guard = obj.state.sync.lock().unwrap();
        if guard.closed || guard.status != AsyncStatus::Started {
            return E_ILLEGAL_METHOD_CALL;
        }
        guard.progress_handler = new_handler;
        HRESULT(0)
    }

    unsafe extern "system" fn get_progress(
        this: *mut c_void,
        handler: *mut *mut c_void,
    ) -> HRESULT {
        if handler.is_null() {
            return E_POINTER;
        }
        let obj = unsafe { &*(this as *const Self) };
        let guard = obj.state.sync.lock().unwrap();
        if guard.closed {
            unsafe { *handler = std::ptr::null_mut() };
            return E_ILLEGAL_METHOD_CALL;
        }
        unsafe {
            *handler = guard
                .progress_handler
                .as_ref()
                .map(|h| h.clone().into_raw())
                .unwrap_or(std::ptr::null_mut());
        }
        HRESULT(0)
    }

    unsafe extern "system" fn put_completed(this: *mut c_void, handler: *mut c_void) -> HRESULT {
        let obj = unsafe { &*(this as *const Self) };
        if handler.is_null() {
            return E_INVALIDARG;
        }
        let Some(unknown) = (unsafe { IUnknown::from_raw_borrowed(&handler) }) else {
            return E_INVALIDARG;
        };
        let typed_handler =
            match unknown.cast::<AsyncOperationWithProgressCompletedHandler<HSTRING, HSTRING>>() {
                Ok(h) => h,
                Err(e) => return e.code(),
            };

        let immediate = {
            let mut guard = obj.state.sync.lock().unwrap();
            if guard.closed {
                return E_ILLEGAL_METHOD_CALL;
            }
            if guard.completed_set {
                return E_ILLEGAL_DELEGATE_ASSIGNMENT;
            }
            guard.completed_set = true;
            if guard.status != AsyncStatus::Started {
                Some((typed_handler, guard.status))
            } else {
                guard.completed_handler = Some(typed_handler);
                None
            }
        };

        if let Some((handler, status)) = immediate {
            let sender = unsafe {
                obj.ref_count.add_ref();
                IAsyncOperationWithProgress::<HSTRING, HSTRING>::from_raw(this)
            };
            obj.state
                .completed_invocations
                .fetch_add(1, Ordering::AcqRel);
            let _ = handler.Invoke(&sender, status);
        }
        HRESULT(0)
    }

    unsafe extern "system" fn get_completed(
        this: *mut c_void,
        handler: *mut *mut c_void,
    ) -> HRESULT {
        if handler.is_null() {
            return E_POINTER;
        }
        let obj = unsafe { &*(this as *const Self) };
        let guard = obj.state.sync.lock().unwrap();
        if guard.closed {
            unsafe { *handler = std::ptr::null_mut() };
            return E_ILLEGAL_METHOD_CALL;
        }
        unsafe {
            *handler = guard
                .completed_handler
                .as_ref()
                .map(|h| h.clone().into_raw())
                .unwrap_or(std::ptr::null_mut());
        }
        HRESULT(0)
    }

    unsafe extern "system" fn get_results(this: *mut c_void, result: *mut *mut c_void) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        let obj = unsafe { &*(this as *const Self) };
        let guard = obj.state.sync.lock().unwrap();
        if guard.closed {
            unsafe { *result = std::ptr::null_mut() };
            return E_ILLEGAL_METHOD_CALL;
        }
        match guard.status {
            AsyncStatus::Completed => {
                let text = HSTRING::from(obj.state.result_text.as_str());
                unsafe { *result = std::mem::transmute::<HSTRING, *mut c_void>(text) };
                HRESULT(0)
            }
            AsyncStatus::Error => {
                unsafe { *result = std::ptr::null_mut() };
                HRESULT(obj.state.error_code.load(Ordering::Acquire))
            }
            _ => {
                unsafe { *result = std::ptr::null_mut() };
                E_ILLEGAL_METHOD_CALL
            }
        }
    }

    unsafe extern "system" fn info_id(this: *mut c_void, id: *mut u32) -> HRESULT {
        if id.is_null() {
            return E_POINTER;
        }
        let obj = unsafe { &*Self::from_info_ptr(this) };
        let guard = obj.state.sync.lock().unwrap();
        if guard.closed {
            return E_ILLEGAL_METHOD_CALL;
        }
        unsafe { *id = 1 };
        HRESULT(0)
    }

    unsafe extern "system" fn info_status(this: *mut c_void, status: *mut AsyncStatus) -> HRESULT {
        if status.is_null() {
            return E_POINTER;
        }
        let obj = unsafe { &*Self::from_info_ptr(this) };
        let guard = obj.state.sync.lock().unwrap();
        if guard.closed {
            return E_ILLEGAL_METHOD_CALL;
        }
        unsafe { *status = guard.status };
        HRESULT(0)
    }

    unsafe extern "system" fn info_error_code(this: *mut c_void, code: *mut HRESULT) -> HRESULT {
        if code.is_null() {
            return E_POINTER;
        }
        let obj = unsafe { &*Self::from_info_ptr(this) };
        let guard = obj.state.sync.lock().unwrap();
        if guard.closed {
            return E_ILLEGAL_METHOD_CALL;
        }
        let hr = if guard.status == AsyncStatus::Error {
            HRESULT(obj.state.error_code.load(Ordering::Acquire))
        } else {
            HRESULT(0)
        };
        unsafe { *code = hr };
        HRESULT(0)
    }

    unsafe extern "system" fn info_cancel(this: *mut c_void) -> HRESULT {
        let obj = unsafe { &*Self::from_info_ptr(this) };
        obj.state.cancel_count.fetch_add(1, Ordering::AcqRel);
        let mut guard = obj.state.sync.lock().unwrap();
        if guard.closed {
            return E_ILLEGAL_METHOD_CALL;
        }
        if guard.status == AsyncStatus::Started {
            guard.cancel_requested = true;
            obj.state.cv.notify_all();
        }
        HRESULT(0)
    }

    unsafe extern "system" fn info_close(this: *mut c_void) -> HRESULT {
        let obj = unsafe { &*Self::from_info_ptr(this) };
        let mut guard = obj.state.sync.lock().unwrap();
        if guard.status == AsyncStatus::Started {
            return E_ILLEGAL_METHOD_CALL;
        }
        guard.closed = true;
        guard.completed_handler = None;
        guard.progress_handler = None;
        HRESULT(0)
    }
}

/// Owned handle to a synthetic slow-canceling `IAsyncOperationWithProgress<HSTRING, HSTRING>`.
pub struct SlowCancelOperation {
    pub value: WinRTValue,
    pub state: Arc<SlowCancelOpState>,
}

/// Keep a raw COM pointer sendable to the background fixture thread.
struct SendRawOp(*mut c_void);
unsafe impl Send for SendRawOp {}

/// Spawn a synthetic slow-canceling `IAsyncOperationWithProgress<HSTRING, HSTRING>`
/// associated with `resource`.
pub fn start_slow_cancel_operation(
    table: &Arc<MetadataTable>,
    resource: &Arc<SlowCancelResourceState>,
    config: SlowCancelConfig,
) -> SlowCancelOperation {
    let state = Arc::new(SlowCancelOpState {
        sync: Mutex::new(OpSync {
            status: AsyncStatus::Started,
            cancel_requested: false,
            manual_release: false,
            completed_handler: None,
            progress_handler: None,
            completed_set: false,
            closed: false,
        }),
        cv: Condvar::new(),
        cancel_count: AtomicUsize::new(0),
        progress_invocations: AtomicUsize::new(0),
        post_cancel_progress_invocations: AtomicUsize::new(0),
        completed_invocations: AtomicUsize::new(0),
        worker_exited: AtomicBool::new(false),
        com_destroyed: AtomicBool::new(false),
        error_code: AtomicI32::new(config.error_hresult.0),
        result_text: config.result_text.clone(),
        resource: resource.clone(),
    });

    // Increment active_ops before publishing the operation so immediate close() is caught.
    resource.active_ops.fetch_add(1, Ordering::AcqRel);

    let com = Box::new(SlowCancelOperationCom {
        op_vtable: &SlowCancelOperationCom::OP_VTBL,
        info_vtable: &SlowCancelOperationCom::INFO_VTBL,
        ref_count: windows_core::imp::RefCount::new(2), // 1 for caller, 1 for worker thread
        agile: config.agile,
        state: state.clone(),
    });
    let raw_op = Box::into_raw(com) as *mut c_void;

    let caller_unknown = unsafe { IUnknown::from_raw(raw_op) };
    let async_info: IAsyncInfo = caller_unknown
        .cast()
        .expect("SlowCancelOperation implements IAsyncInfo");
    let async_type = table.async_operation_with_progress(&table.hstring(), &table.hstring());
    let value = WinRTValue::Async(AsyncInfo {
        info: async_info,
        async_type,
    });

    let worker_raw = SendRawOp(raw_op);
    let worker_state = state.clone();
    std::thread::Builder::new()
        .name("dynwinrt-slow-cancel-fixture".to_string())
        .spawn(move || run_slow_cancel_worker(worker_raw, worker_state, config))
        .expect("failed to spawn slow-cancel fixture thread");

    SlowCancelOperation { value, state }
}

fn invoke_progress(
    sender: &IAsyncOperationWithProgress<HSTRING, HSTRING>,
    state: &SlowCancelOpState,
    token: &str,
    post_cancel: bool,
) {
    let handler = state.sync.lock().unwrap().progress_handler.clone();
    if let Some(handler) = handler {
        let htoken = HSTRING::from(token);
        let _ = handler.Invoke(sender, &htoken);
        state.progress_invocations.fetch_add(1, Ordering::AcqRel);
        if post_cancel {
            state
                .post_cancel_progress_invocations
                .fetch_add(1, Ordering::AcqRel);
        }
    }
}

fn wait_interval_or_cancel(
    state: &SlowCancelOpState,
    duration: Duration,
    check_cancel: bool,
) -> bool {
    let deadline = Instant::now() + duration;
    let mut guard = state.sync.lock().unwrap();
    loop {
        if check_cancel && guard.cancel_requested {
            return true;
        }
        if guard.manual_release {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return check_cancel && guard.cancel_requested;
        }
        let (next, res) = state.cv.wait_timeout(guard, deadline - now).unwrap();
        guard = next;
        if check_cancel && guard.cancel_requested {
            return true;
        }
        if res.timed_out() {
            return false;
        }
    }
}

fn run_slow_cancel_worker(
    raw_op: SendRawOp,
    state: Arc<SlowCancelOpState>,
    config: SlowCancelConfig,
) {
    let sender = unsafe { IAsyncOperationWithProgress::<HSTRING, HSTRING>::from_raw(raw_op.0) };
    let interval = Duration::from_millis(config.progress_interval_ms.max(1));

    let terminal_status = match config.mode {
        SlowCancelMode::SlowCancel | SlowCancelMode::RaceCompleteOnCancel => {
            let mut token_index = 0usize;
            loop {
                state.resource.record_access();
                invoke_progress(&sender, &state, &format!("tok-{token_index}"), false);
                token_index += 1;
                if wait_interval_or_cancel(&state, interval, true) {
                    break;
                }
            }

            // Simulate slow native teardown (e.g. QNN finishing current decode step)
            // after Cancel() was requested.
            let step_count = config.post_cancel_progress.max(1);
            let step_delay = Duration::from_millis(config.cancel_delay_ms) / (step_count as u32);
            for post_idx in 0..config.post_cancel_progress {
                if !step_delay.is_zero() {
                    std::thread::sleep(step_delay);
                }
                state.resource.record_access();
                invoke_progress(&sender, &state, &format!("post-cancel-{post_idx}"), true);
            }
            if config.post_cancel_progress == 0 && config.cancel_delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(config.cancel_delay_ms));
            }
            state.resource.record_access();

            if config.mode == SlowCancelMode::RaceCompleteOnCancel {
                AsyncStatus::Completed
            } else {
                AsyncStatus::Canceled
            }
        }
        SlowCancelMode::IgnoreCancel => {
            let mut token_index = 0usize;
            loop {
                state.resource.record_access();
                let is_post = state.cancel_count.load(Ordering::Acquire) > 0;
                invoke_progress(&sender, &state, &format!("hung-{token_index}"), is_post);
                token_index += 1;
                let guard = state.sync.lock().unwrap();
                if guard.manual_release {
                    break;
                }
                let _ = state.cv.wait_timeout(guard, interval).unwrap();
            }
            state.resource.record_access();
            if state.sync.lock().unwrap().cancel_requested {
                AsyncStatus::Canceled
            } else {
                AsyncStatus::Completed
            }
        }
        SlowCancelMode::FailWithError => {
            for idx in 0..config.initial_progress {
                state.resource.record_access();
                invoke_progress(&sender, &state, &format!("err-tok-{idx}"), false);
                std::thread::sleep(interval);
            }
            state.resource.record_access();
            AsyncStatus::Error
        }
        SlowCancelMode::CompleteNormally => {
            for idx in 0..config.initial_progress {
                state.resource.record_access();
                invoke_progress(&sender, &state, &format!("ok-tok-{idx}"), false);
                std::thread::sleep(interval);
            }
            state.resource.record_access();
            AsyncStatus::Completed
        }
    };

    // Transition to terminal state before releasing active_ops and firing Completed.
    let completed_handler = {
        let mut guard = state.sync.lock().unwrap();
        guard.status = terminal_status;
        guard.progress_handler = None;
        guard.completed_handler.take()
    };
    state.resource.active_ops.fetch_sub(1, Ordering::AcqRel);

    if let Some(handler) = completed_handler {
        state.completed_invocations.fetch_add(1, Ordering::AcqRel);
        let _ = handler.Invoke(&sender, terminal_status);
    }

    drop(sender);
    {
        let _guard = state.sync.lock().unwrap();
        state.worker_exited.store(true, Ordering::Release);
        state.cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dasync::{AsyncCompletion, get_async_results, try_create_progress_handler};
    use crate::result::Error;

    #[test]
    fn slow_cancel_fixture_detects_premature_close_and_passes_after_terminal_wait() {
        let table = MetadataTable::new();

        // 1. Premature close while operation is still winding down must be detected.
        let bad_resource = SlowCancelResource::new();
        let bad_op = start_slow_cancel_operation(
            &table,
            &bad_resource.state,
            SlowCancelConfig {
                mode: SlowCancelMode::SlowCancel,
                cancel_delay_ms: 80,
                post_cancel_progress: 2,
                ..Default::default()
            },
        );
        let WinRTValue::Async(bad_info) = &bad_op.value else {
            panic!("expected async value");
        };
        let bad_completion = AsyncCompletion::attach(bad_info).unwrap();
        bad_info.cancel().unwrap();
        // Close immediately without waiting for terminal state!
        assert!(bad_resource.close_native().is_ok());
        assert!(bad_resource.state.closed_while_active());
        assert_eq!(bad_completion.wait_terminal(), AsyncStatus::Canceled);
        assert!(bad_op.state.wait_worker_exit(Duration::from_secs(5)));

        // 2. Waiting for AsyncCompletion terminal state before closing keeps resource safe.
        let good_resource = SlowCancelResource::new();
        let good_op = start_slow_cancel_operation(
            &table,
            &good_resource.state,
            SlowCancelConfig {
                mode: SlowCancelMode::SlowCancel,
                cancel_delay_ms: 80,
                post_cancel_progress: 3,
                ..Default::default()
            },
        );
        let WinRTValue::Async(good_info) = &good_op.value else {
            panic!("expected async value");
        };
        let progress_count = Arc::new(AtomicUsize::new(0));
        let progress_seen = progress_count.clone();
        let handler = try_create_progress_handler(
            good_info.progress_handler_iid().unwrap(),
            good_info.progress_type().unwrap(),
            Box::new(move |_| {
                progress_seen.fetch_add(1, Ordering::AcqRel);
            }),
        )
        .unwrap();
        good_info.set_progress_handler(&handler).unwrap();

        let completion = AsyncCompletion::attach(good_info).unwrap();
        // Wait for at least one progress token, then cancel and wait for terminal state.
        let deadline = Instant::now() + Duration::from_secs(2);
        while progress_count.load(Ordering::Acquire) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(progress_count.load(Ordering::Acquire) > 0);

        let status = completion
            .cancel_and_wait_terminal(good_info, Some(Duration::from_secs(5)))
            .unwrap();
        assert_eq!(status, Some(AsyncStatus::Canceled));
        assert!(completion.is_completed());
        assert_eq!(good_op.state.completed_invocations(), 1);
        assert!(good_op.state.post_cancel_progress_invocations() >= 1);

        // Now close the resource — must NOT trigger closed_while_active.
        assert!(good_resource.close_native().is_ok());
        assert!(!good_resource.state.closed_while_active());
        assert_eq!(good_resource.state.use_after_close_count(), 0);
        assert!(good_op.state.wait_worker_exit(Duration::from_secs(5)));

        // get_async_results on a Canceled op must return Error::Canceled (not E_ILLEGAL_METHOD_CALL).
        assert!(matches!(
            get_async_results(&good_op.value),
            Err(Error::Canceled)
        ));
    }

    #[test]
    fn ignore_cancel_times_out_then_completes_when_released() {
        let table = MetadataTable::new();
        let resource = SlowCancelResource::new();
        let op = start_slow_cancel_operation(
            &table,
            &resource.state,
            SlowCancelConfig {
                mode: SlowCancelMode::IgnoreCancel,
                progress_interval_ms: 5,
                ..Default::default()
            },
        );
        let WinRTValue::Async(info) = &op.value else {
            panic!("expected async value");
        };
        let completion = AsyncCompletion::attach(info).unwrap();
        info.cancel().unwrap();
        assert_eq!(
            completion.wait_terminal_timeout(Duration::from_millis(30)),
            None
        );
        assert!(!completion.is_completed());

        op.state.release_hung();
        assert_eq!(
            completion.wait_terminal_timeout(Duration::from_secs(5)),
            Some(AsyncStatus::Canceled)
        );
        assert!(resource.close_native().is_ok());
        assert!(!resource.state.closed_while_active());
        assert!(op.state.wait_worker_exit(Duration::from_secs(5)));
    }

    #[test]
    fn second_set_completed_fails_while_started_and_succeeds_after_terminal() {
        let table = MetadataTable::new();
        let resource = SlowCancelResource::new();
        let op = start_slow_cancel_operation(
            &table,
            &resource.state,
            SlowCancelConfig {
                mode: SlowCancelMode::IgnoreCancel,
                ..Default::default()
            },
        );
        let WinRTValue::Async(info) = &op.value else {
            panic!("expected async value");
        };
        let first = AsyncCompletion::attach(info).unwrap();
        // Second attach while still Started must fail with E_ILLEGAL_DELEGATE_ASSIGNMENT.
        let second = AsyncCompletion::attach(info);
        assert!(matches!(
            second,
            Err(Error::WindowsError(ref e)) if e.code() == E_ILLEGAL_DELEGATE_ASSIGNMENT
        ));

        op.state.release_hung();
        assert_eq!(first.wait_terminal(), AsyncStatus::Completed);
        // Once terminal, attaching observes the terminal status without calling SetCompleted again.
        let third = AsyncCompletion::attach(info).unwrap();
        assert_eq!(third.status(), Some(AsyncStatus::Completed));
        assert!(op.state.wait_worker_exit(Duration::from_secs(5)));
    }

    #[test]
    fn non_agile_fixture_omits_iagileobject() {
        let table = MetadataTable::new();
        let resource = SlowCancelResource::new();
        let op = start_slow_cancel_operation(
            &table,
            &resource.state,
            SlowCancelConfig {
                mode: SlowCancelMode::CompleteNormally,
                agile: false,
                initial_progress: 1,
                progress_interval_ms: 2,
                ..Default::default()
            },
        );
        let WinRTValue::Async(info) = &op.value else {
            panic!("expected async value");
        };
        assert!(!info.is_agile());
        let completion = AsyncCompletion::attach(info).unwrap();
        assert_eq!(completion.wait_terminal(), AsyncStatus::Completed);
        let result = get_async_results(&op.value).unwrap();
        assert_eq!(result.as_hstring().unwrap().to_string(), "synthetic-result");
        assert!(op.state.wait_worker_exit(Duration::from_secs(5)));
    }
}
