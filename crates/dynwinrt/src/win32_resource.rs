// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Win32 owner identity and access coordination, independent of projections.

use core::ffi::c_void;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::ThreadId;

use windows::Win32::Foundation::HANDLE;
use windows_core::HRESULT;

use super::subsystem::{SubsystemKind, SubsystemRetention};
use super::{Cleanup, invalid_argument};
use crate::diagnostics::{LiveGuard, WIN32_ALLOCATIONS, WIN32_HANDLES, WIN32_PENDING_IO};
use crate::result::{Error, Result};

const RPC_E_WRONG_THREAD: HRESULT = HRESULT(0x8001010Eu32 as i32);
const ERROR_BUSY_HR: HRESULT = HRESULT(0x800700AAu32 as i32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceAccess {
    Borrow,
    Consume,
    MutateState(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResourceActivity {
    Idle,
    Borrowed { count: usize },
    Closing { thread: ThreadId },
    ExclusiveCall { thread: ThreadId },
}

#[derive(Debug)]
struct ResourceState {
    value: Option<usize>,
    live: Option<LiveGuard>,
    activity: ResourceActivity,
    borrow_threads: Vec<ThreadId>,
    gdi_selection: Option<Cleanup>,
    bitmap_was_selected: bool,
    subsystem_retention: Option<SubsystemRetention>,
    parent: Option<OwnedResourceRetention>,
}

impl ResourceState {
    fn retire(&mut self) -> (Option<OwnedResourceRetention>, Option<SubsystemRetention>) {
        self.value = None;
        self.live = None;
        (self.parent.take(), self.subsystem_retention.take())
    }
}

#[derive(Debug)]
struct OwnedResourceRetention(Arc<OwnedResource>);

impl Drop for OwnedResourceRetention {
    fn drop(&mut self) {
        self.0.control.dependents.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug)]
struct ResourceControl {
    state: Mutex<ResourceState>,
    state_changed: Condvar,
    retained: AtomicUsize,
    dependents: AtomicUsize,
    active: AtomicUsize,
}

impl ResourceControl {
    fn new(
        value: usize,
        cleanup: Cleanup,
        subsystem_retention: Option<SubsystemRetention>,
    ) -> Self {
        let counter = match cleanup {
            Cleanup::LocalFree
            | Cleanup::GlobalFree
            | Cleanup::CoTaskMemFree
            | Cleanup::CredFree
            | Cleanup::NetApiBufferFree => &WIN32_ALLOCATIONS,
            _ => &WIN32_HANDLES,
        };
        Self {
            state: Mutex::new(ResourceState {
                value: Some(value),
                live: Some(LiveGuard::new(counter)),
                activity: ResourceActivity::Idle,
                borrow_threads: Vec::new(),
                gdi_selection: None,
                bitmap_was_selected: false,
                subsystem_retention,
                parent: None,
            }),
            state_changed: Condvar::new(),
            retained: AtomicUsize::new(0),
            dependents: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
        }
    }

    fn ensure_no_dependents(&self) -> windows_core::Result<()> {
        if self.dependents.load(Ordering::Acquire) != 0 {
            return Err(windows_core::Error::new(
                ERROR_BUSY_HR,
                "cannot close a Win32 resource while dependent resources are open",
            ));
        }
        Ok(())
    }

    fn acquire_borrow(&self, thread_affine: bool) -> Result<usize> {
        let current = std::thread::current().id();
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        loop {
            if state.gdi_selection == Some(Cleanup::DeleteObject) {
                return Err(invalid_argument("bitmap is in use by a GDI selection"));
            }
            match state.activity {
                ResourceActivity::Idle => {
                    let Some(raw) = state.value else {
                        drop(state);
                        return Err(invalid_argument("cannot lease a closed Win32 resource"));
                    };
                    if state.borrow_threads.try_reserve(1).is_err() {
                        drop(state);
                        return Err(super::out_of_memory("Win32 resource borrow tracking"));
                    }
                    state.activity = ResourceActivity::Borrowed { count: 1 };
                    state.borrow_threads.push(current);
                    return Ok(raw);
                }
                ResourceActivity::Borrowed { count } => {
                    let Some(raw) = state.value else {
                        drop(state);
                        return Err(invalid_argument("cannot lease a closed Win32 resource"));
                    };
                    let Some(next) = count.checked_add(1) else {
                        drop(state);
                        return Err(invalid_argument("Win32 resource borrow count overflow"));
                    };
                    if state.borrow_threads.try_reserve(1).is_err() {
                        drop(state);
                        return Err(super::out_of_memory("Win32 resource borrow tracking"));
                    }
                    state.activity = ResourceActivity::Borrowed { count: next };
                    state.borrow_threads.push(current);
                    return Ok(raw);
                }
                ResourceActivity::Closing { thread } if thread == current || thread_affine => {
                    drop(state);
                    return Err(invalid_argument(
                        "cannot lease a Win32 resource while cleanup is in progress",
                    ));
                }
                ResourceActivity::ExclusiveCall { thread }
                    if thread == current || thread_affine =>
                {
                    drop(state);
                    return Err(invalid_argument(
                        "cannot borrow a Win32 resource during an exclusive native call",
                    ));
                }
                ResourceActivity::Closing { .. } | ResourceActivity::ExclusiveCall { .. } => {
                    state = self
                        .state_changed
                        .wait(state)
                        .unwrap_or_else(|error| error.into_inner());
                }
            }
        }
    }

    fn release_borrow(&self, owner_thread: ThreadId) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(pos) = state
            .borrow_threads
            .iter()
            .position(|thread| *thread == owner_thread)
        {
            state.borrow_threads.swap_remove(pos);
        }
        if let ResourceActivity::Borrowed { count } = state.activity {
            if count <= 1 {
                state.activity = ResourceActivity::Idle;
                self.state_changed.notify_all();
            } else {
                state.activity = ResourceActivity::Borrowed { count: count - 1 };
            }
        }
    }

    fn acquire_call(&self, access: ResourceAccess, thread_affine: bool) -> Result<Option<usize>> {
        let current = std::thread::current().id();
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        loop {
            if let Some(kind) = state.gdi_selection
                && (kind != Cleanup::DeleteDC || access != ResourceAccess::Borrow)
            {
                return Err(invalid_argument("resource is in use by a GDI selection"));
            }
            match access {
                ResourceAccess::Borrow => match state.activity {
                    ResourceActivity::Idle => {
                        if state.borrow_threads.try_reserve(1).is_err() {
                            drop(state);
                            return Err(super::out_of_memory("Win32 resource borrow tracking"));
                        }
                        state.activity = ResourceActivity::Borrowed { count: 1 };
                        state.borrow_threads.push(current);
                        return Ok(state.value);
                    }
                    ResourceActivity::Borrowed { count } => {
                        let Some(next) = count.checked_add(1) else {
                            drop(state);
                            return Err(invalid_argument("Win32 resource borrow count overflow"));
                        };
                        if state.borrow_threads.try_reserve(1).is_err() {
                            drop(state);
                            return Err(super::out_of_memory("Win32 resource borrow tracking"));
                        }
                        state.activity = ResourceActivity::Borrowed { count: next };
                        state.borrow_threads.push(current);
                        return Ok(state.value);
                    }
                    ResourceActivity::Closing { thread } if thread == current || thread_affine => {
                        drop(state);
                        return Err(invalid_argument(
                            "cannot borrow a Win32 resource while cleanup is in progress",
                        ));
                    }
                    ResourceActivity::ExclusiveCall { thread }
                        if thread == current || thread_affine =>
                    {
                        drop(state);
                        return Err(invalid_argument(
                            "cannot borrow a Win32 resource during an exclusive native call",
                        ));
                    }
                    ResourceActivity::Closing { .. } | ResourceActivity::ExclusiveCall { .. } => {
                        state = self
                            .state_changed
                            .wait(state)
                            .unwrap_or_else(|error| error.into_inner());
                    }
                },
                ResourceAccess::Consume | ResourceAccess::MutateState(_) => {
                    if access == ResourceAccess::Consume {
                        self.ensure_no_dependents().map_err(Error::WindowsError)?;
                    }
                    if self.retained.load(Ordering::Acquire) != 0 {
                        drop(state);
                        return Err(match access {
                            ResourceAccess::Consume => invalid_argument(
                                "cannot consume a Win32 resource while asynchronous I/O is pending",
                            ),
                            ResourceAccess::MutateState(label) => invalid_argument(&format!(
                                "cannot change {label} while asynchronous I/O is pending"
                            )),
                            ResourceAccess::Borrow => unreachable!(),
                        });
                    }
                    match state.activity {
                        ResourceActivity::Idle => {
                            state.activity = ResourceActivity::ExclusiveCall { thread: current };
                            return Ok(state.value);
                        }
                        ResourceActivity::Borrowed { .. }
                            if state.borrow_threads.contains(&current) || thread_affine =>
                        {
                            drop(state);
                            return Err(invalid_argument(
                                "cannot exclusively access a Win32 resource while an active borrow lease is held",
                            ));
                        }
                        ResourceActivity::Closing { thread }
                            if thread == current || thread_affine =>
                        {
                            drop(state);
                            return Err(invalid_argument(
                                "cannot access a Win32 resource while cleanup is in progress",
                            ));
                        }
                        ResourceActivity::ExclusiveCall { thread }
                            if thread == current || thread_affine =>
                        {
                            drop(state);
                            return Err(invalid_argument(
                                "cannot access a Win32 resource during an exclusive native call",
                            ));
                        }
                        ResourceActivity::Borrowed { .. }
                        | ResourceActivity::Closing { .. }
                        | ResourceActivity::ExclusiveCall { .. } => {
                            state = self
                                .state_changed
                                .wait(state)
                                .unwrap_or_else(|error| error.into_inner());
                        }
                    }
                }
            }
        }
    }

    fn release_exclusive(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        debug_assert!(matches!(
            state.activity,
            ResourceActivity::ExclusiveCall { .. }
        ));
        state.activity = ResourceActivity::Idle;
        self.state_changed.notify_all();
    }
}

#[derive(Debug, Default)]
struct ResourceCapabilities {
    file: OnceLock<FileCapability>,
}

/// State acquired only by operations with a validated file contract. Its
/// identity is the resource owner, never the numeric HANDLE.
#[derive(Debug, Default)]
pub struct FileCapability {
    state: Mutex<FileState>,
}

#[derive(Debug, Default)]
struct FileState {
    completion_modes: Option<u32>,
    completion_port: Option<usize>,
}

impl FileCapability {
    pub fn cached_completion_modes(&self) -> Option<u32> {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .completion_modes
    }

    /// Records a verified, successful monotonic mode update. Without a native
    /// query, the other mode bits remain unknown.
    pub fn record_completion_modes(&self, flags: u32) {
        if let Some(modes) = self
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .completion_modes
            .as_mut()
        {
            *modes |= flags;
        }
    }

    fn query_completion_modes(&self, handle: usize) -> Result<u32> {
        use windows::Wdk::Storage::FileSystem::{
            FileIoCompletionNotificationInformation, NtQueryInformationFile,
        };
        use windows::Wdk::System::SystemServices::FILE_IO_COMPLETION_NOTIFICATION_INFORMATION;
        use windows::Win32::System::IO::IO_STATUS_BLOCK;

        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let mut status_block = IO_STATUS_BLOCK::default();
        let mut information = FILE_IO_COMPLETION_NOTIFICATION_INFORMATION::default();
        let status = unsafe {
            NtQueryInformationFile(
                HANDLE(handle as *mut c_void),
                &mut status_block,
                (&mut information as *mut FILE_IO_COMPLETION_NOTIFICATION_INFORMATION).cast(),
                size_of::<FILE_IO_COMPLETION_NOTIFICATION_INFORMATION>() as u32,
                FileIoCompletionNotificationInformation,
            )
        };
        if status.0 != 0 {
            return Err(Error::WindowsError(windows_core::Error::new(
                HRESULT(status.0 | 0x1000_0000),
                format!(
                    "Cannot query file completion notification modes: NTSTATUS 0x{:08x}",
                    status.0 as u32
                ),
            )));
        }
        state.completion_modes = Some(information.Flags);
        Ok(information.Flags)
    }

    pub(super) fn associate(&self, handle: usize, port: usize) -> Result<()> {
        use windows::Win32::System::IO::CreateIoCompletionPort;

        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(existing) = state.completion_port {
            return if existing == port {
                Ok(())
            } else {
                Err(invalid_argument(
                    "Win32 resource was associated with a different IOCP",
                ))
            };
        }
        let port = HANDLE(port as *mut c_void);
        let associated =
            unsafe { CreateIoCompletionPort(HANDLE(handle as *mut c_void), Some(port), 0, 0) }
                .map_err(|error| {
                    invalid_argument(&format!(
                        "Failed to associate Win32 resource with dynwinrt IOCP: {error}"
                    ))
                })?;
        if associated != port {
            return Err(invalid_argument(
                "Win32 resource was associated with an unexpected IOCP",
            ));
        }
        state.completion_port = Some(port.0 as usize);
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn set_known_completion_modes(&self, flags: u32) {
        self.state.lock().unwrap().completion_modes = Some(flags);
    }
}

#[derive(Debug)]
pub struct OwnedResource {
    control: ResourceControl,
    cleanup: Cleanup,
    owner_thread: Option<ThreadId>,
    capabilities: ResourceCapabilities,
}

#[derive(Debug)]
pub(super) struct OwnedResourceCallGuard<'a> {
    owner: &'a OwnedResource,
    access: ResourceAccess,
    owner_thread: ThreadId,
    value: Option<usize>,
    _not_send: PhantomData<MutexGuard<'a, ()>>,
}

impl OwnedResourceCallGuard<'_> {
    pub(super) fn raw_value(&self) -> Option<usize> {
        self.value
    }

    #[cfg(test)]
    pub(super) fn raw(&self) -> usize {
        self.value.unwrap_or(0)
    }

    pub(super) fn mark_consumed(&mut self) {
        debug_assert_eq!(self.access, ResourceAccess::Consume);
        let retention = {
            let mut state = self
                .owner
                .control
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            state.retire()
        };
        self.value = None;
        drop(retention);
    }

    pub(super) fn close(&mut self) -> windows_core::Result<()> {
        debug_assert_eq!(self.access, ResourceAccess::Consume);
        let Some(raw) = self.value else {
            return Ok(());
        };
        if self.owner.has_async_leases() {
            return Err(windows_core::Error::new(
                ERROR_BUSY_HR,
                "cannot close a Win32 resource while asynchronous I/O is pending",
            ));
        }
        self.owner.ensure_owner_thread("close")?;
        // No mutex is held across the native cleanup syscall.
        unsafe { self.owner.cleanup.run(raw) }?;
        self.mark_consumed();
        Ok(())
    }
}

impl Drop for OwnedResourceCallGuard<'_> {
    fn drop(&mut self) {
        match self.access {
            ResourceAccess::Borrow => self.owner.control.release_borrow(self.owner_thread),
            ResourceAccess::Consume | ResourceAccess::MutateState(_) => {
                self.owner.control.release_exclusive();
            }
        }
    }
}

pub struct OwnedResourceLease<'a> {
    owner: &'a OwnedResource,
    owner_thread: ThreadId,
    value: usize,
    _not_send: PhantomData<MutexGuard<'a, ()>>,
}

/// A long-lived borrow independent of the acquiring thread. Drawing calls
/// can borrow the DC, but no other call may borrow the selected bitmap.
pub(super) struct SelectionLease {
    owner: Arc<OwnedResource>,
    pub(super) raw: usize,
}

impl Drop for SelectionLease {
    fn drop(&mut self) {
        let mut state = self
            .owner
            .control
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.gdi_selection = None;
    }
}

impl SelectionLease {
    pub(super) fn mark_bitmap_selected(&self) {
        let mut state = self
            .owner
            .control
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.bitmap_was_selected = true;
    }
}

impl Drop for OwnedResourceLease<'_> {
    fn drop(&mut self) {
        self.owner.control.release_borrow(self.owner_thread);
    }
}

pub struct OwnedResourceAsyncLease {
    resource: Arc<OwnedResource>,
    value: usize,
    active: Option<LiveGuard>,
}

impl OwnedResourceAsyncLease {
    pub fn raw(&self) -> usize {
        self.value
    }

    pub fn completion_modes(&self) -> Result<u32> {
        self.resource
            .file_capability()
            .query_completion_modes(self.value)
    }

    pub(super) fn associate_completion_port(&self, port: usize) -> Result<()> {
        self.resource.file_capability().associate(self.value, port)
    }

    pub fn mark_active(&mut self) {
        if self.active.is_none() {
            self.resource.control.active.fetch_add(1, Ordering::AcqRel);
            self.active = Some(LiveGuard::new(&WIN32_PENDING_IO));
        }
    }

    pub fn mark_inactive(&mut self) {
        if self.active.take().is_some() {
            self.resource.control.active.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for OwnedResourceAsyncLease {
    fn drop(&mut self) {
        self.mark_inactive();
        self.resource
            .control
            .retained
            .fetch_sub(1, Ordering::AcqRel);
    }
}

impl OwnedResourceLease<'_> {
    pub fn raw(&self) -> usize {
        self.value
    }
}

struct CloseReservationGuard<'a> {
    control: &'a ResourceControl,
    armed: bool,
}

impl Drop for CloseReservationGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self
                .control
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if matches!(state.activity, ResourceActivity::Closing { .. }) {
                state.activity = ResourceActivity::Idle;
                self.control.state_changed.notify_all();
            }
        }
    }
}

impl OwnedResource {
    /// The caller holds the parent's native borrow until capture finishes, so
    /// neither close nor consumption can slip between dispatch and retention.
    pub(super) fn retain_borrowed_parent(&mut self, parent: &Arc<Self>) {
        let state = self
            .control
            .state
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        debug_assert!(state.parent.is_none());
        parent.control.dependents.fetch_add(1, Ordering::AcqRel);
        state.parent = Some(OwnedResourceRetention(Arc::clone(parent)));
    }

    pub(super) fn try_new(value: usize, cleanup: Cleanup) -> Result<Self> {
        debug_assert!(!cleanup.is_invalid_sentinel(value));
        debug_assert!(cleanup.owns_resource());
        let subsystem_retention = match cleanup {
            Cleanup::CloseSocket => {
                Some(SubsystemRetention::acquire_active(SubsystemKind::Winsock)?)
            }
            c if c.requires_gdiplus_subsystem() => {
                Some(SubsystemRetention::acquire_active(SubsystemKind::GdiPlus)?)
            }
            _ => None,
        };
        Ok(Self {
            control: ResourceControl::new(value, cleanup, subsystem_retention),
            cleanup,
            owner_thread: cleanup
                .is_thread_affine()
                .then(|| std::thread::current().id()),
            capabilities: ResourceCapabilities::default(),
        })
    }

    /// Adopts a native resource whose exact ownership and cleanup were
    /// validated by the flat Win32 semantic projection.
    pub unsafe fn adopt(value: usize, cleanup: Cleanup) -> Result<Arc<Self>> {
        if !cleanup.owns_resource() || cleanup.is_invalid_sentinel(value) {
            return Err(invalid_argument(
                "owned Win32 resource requires a valid non-sentinel value and cleanup",
            ));
        }
        Ok(Arc::new(Self::try_new(value, cleanup)?))
    }

    /// Returns the live native handle/address value, or `None` once closed.
    /// Unlike [`Self::raw`], this distinguishes a closed resource (`None`) from
    /// a valid zero-valued descriptor such as Winsock `SOCKET(0)` (`Some(0)`).
    pub fn raw_value(&self) -> Option<usize> {
        self.control
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .value
    }

    pub fn raw(&self) -> usize {
        self.raw_value().unwrap_or(0)
    }

    pub fn is_closed(&self) -> bool {
        self.raw_value().is_none()
    }

    pub fn cleanup(&self) -> Cleanup {
        self.cleanup
    }

    pub fn owner_thread(&self) -> Option<ThreadId> {
        self.owner_thread
    }

    fn ensure_owner_thread(&self, action: &str) -> windows_core::Result<()> {
        if let Some(owner) = self.owner_thread
            && owner != std::thread::current().id()
        {
            return Err(windows_core::Error::new(
                RPC_E_WRONG_THREAD,
                format!(
                    "cannot {action} thread-affine Win32 resource ({:?}) from a different OS thread",
                    self.cleanup
                ),
            ));
        }
        Ok(())
    }

    pub fn file_capability(&self) -> &FileCapability {
        self.capabilities.file.get_or_init(FileCapability::default)
    }

    pub fn has_async_leases(&self) -> bool {
        self.control.retained.load(Ordering::Acquire) != 0
    }

    pub fn has_active_async_io(&self) -> bool {
        self.control.active.load(Ordering::Acquire) != 0
    }

    pub(super) fn selection_lease(self: &Arc<Self>, expected: Cleanup) -> Result<SelectionLease> {
        if self.cleanup != expected {
            return Err(invalid_argument(
                "GDI selection requires a managed DeleteDC DC and DeleteObject bitmap",
            ));
        }
        let mut state = self.control.state.lock().unwrap_or_else(|e| e.into_inner());
        let raw = state
            .value
            .ok_or_else(|| invalid_argument("closed GDI resource"))?;
        if state.gdi_selection.is_some()
            || state.activity != ResourceActivity::Idle
            || self.has_async_leases()
            || self.control.dependents.load(Ordering::Acquire) != 0
        {
            return Err(invalid_argument("GDI resource is already in use"));
        }
        state.gdi_selection = Some(expected);
        Ok(SelectionLease {
            owner: Arc::clone(self),
            raw,
        })
    }

    pub(super) fn bitmap_was_selected(&self) -> bool {
        self.control
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bitmap_was_selected
    }

    pub fn lease(&self, expected_cleanup: Cleanup) -> Result<OwnedResourceLease<'_>> {
        if self.cleanup != expected_cleanup {
            return Err(invalid_argument(
                "managed Win32 resource cleanup kind does not match",
            ));
        }
        let value = self.control.acquire_borrow(self.owner_thread.is_some())?;
        Ok(OwnedResourceLease {
            owner: self,
            owner_thread: std::thread::current().id(),
            value,
            _not_send: PhantomData,
        })
    }

    pub(super) fn lock_for_call(
        &self,
        access: ResourceAccess,
    ) -> Result<OwnedResourceCallGuard<'_>> {
        if access == ResourceAccess::Consume {
            self.ensure_owner_thread("consume")
                .map_err(Error::WindowsError)?;
        }
        let value = self
            .control
            .acquire_call(access, self.owner_thread.is_some())?;
        Ok(OwnedResourceCallGuard {
            owner: self,
            access,
            owner_thread: std::thread::current().id(),
            value,
            _not_send: PhantomData,
        })
    }

    pub fn async_lease(
        self: &Arc<Self>,
        expected_cleanup: Cleanup,
    ) -> Result<OwnedResourceAsyncLease> {
        if self.cleanup != expected_cleanup {
            return Err(invalid_argument(
                "managed Win32 resource cleanup kind does not match",
            ));
        }
        let current = std::thread::current().id();
        let thread_affine = self.owner_thread.is_some();
        let mut state = self
            .control
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        loop {
            if state.gdi_selection.is_some() {
                return Err(invalid_argument("resource is in use by a GDI selection"));
            }
            match state.activity {
                ResourceActivity::Idle | ResourceActivity::Borrowed { .. } => {
                    let Some(raw) = state.value else {
                        drop(state);
                        return Err(invalid_argument("cannot lease a closed Win32 resource"));
                    };
                    self.control.retained.fetch_add(1, Ordering::AcqRel);
                    return Ok(OwnedResourceAsyncLease {
                        resource: Arc::clone(self),
                        value: raw,
                        active: None,
                    });
                }
                ResourceActivity::Closing { thread } if thread == current || thread_affine => {
                    drop(state);
                    return Err(invalid_argument(
                        "cannot acquire an async lease while cleanup is in progress",
                    ));
                }
                ResourceActivity::ExclusiveCall { thread }
                    if thread == current || thread_affine =>
                {
                    drop(state);
                    return Err(invalid_argument(
                        "cannot acquire an async lease during an exclusive native call",
                    ));
                }
                ResourceActivity::Closing { .. } | ResourceActivity::ExclusiveCall { .. } => {
                    state = self
                        .control
                        .state_changed
                        .wait(state)
                        .unwrap_or_else(|error| error.into_inner());
                }
            }
        }
    }

    pub fn close(&self) -> windows_core::Result<()> {
        let current = std::thread::current().id();
        // Enforce owner-thread affinity FIRST, before inspecting or waiting on
        // `Closing`, so a synchronous callback (e.g. WM_DESTROY) waiting on a
        // helper thread that calls close() never deadlocks on `state_changed`.
        let raw = {
            let mut state = self
                .control
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            loop {
                let Some(raw) = state.value else {
                    return Ok(());
                };
                if self.owner_thread.is_some_and(|owner| owner != current) {
                    drop(state);
                    return self.ensure_owner_thread("close");
                }
                self.control.ensure_no_dependents()?;
                if state.gdi_selection.is_some() {
                    return Err(windows_core::Error::new(
                        ERROR_BUSY_HR,
                        "resource is in use by a GDI selection",
                    ));
                }
                match state.activity {
                    ResourceActivity::Idle => {
                        if self.has_async_leases() {
                            drop(state);
                            return Err(windows_core::Error::new(
                                ERROR_BUSY_HR,
                                if self.cleanup == Cleanup::DestroyMenu {
                                    "cannot close a busy menu while popup tracking is pending"
                                } else {
                                    "cannot close a Win32 resource while asynchronous I/O is pending"
                                },
                            ));
                        }
                        state.activity = ResourceActivity::Closing { thread: current };
                        break raw;
                    }
                    ResourceActivity::Borrowed { .. }
                        if state.borrow_threads.contains(&current)
                            || self.owner_thread.is_some() =>
                    {
                        drop(state);
                        return Err(windows_core::Error::new(
                            ERROR_BUSY_HR,
                            "cannot close a Win32 resource while an active borrow lease is held",
                        ));
                    }
                    ResourceActivity::Closing { thread }
                        if thread == current || self.owner_thread.is_some() =>
                    {
                        drop(state);
                        return Err(windows_core::Error::new(
                            ERROR_BUSY_HR,
                            "cannot reentrantly close a Win32 resource while cleanup is in progress",
                        ));
                    }
                    ResourceActivity::ExclusiveCall { thread }
                        if thread == current || self.owner_thread.is_some() =>
                    {
                        drop(state);
                        return Err(windows_core::Error::new(
                            ERROR_BUSY_HR,
                            "cannot close a Win32 resource during an exclusive native call",
                        ));
                    }
                    ResourceActivity::Borrowed { .. }
                    | ResourceActivity::Closing { .. }
                    | ResourceActivity::ExclusiveCall { .. } => {
                        state = self
                            .control
                            .state_changed
                            .wait(state)
                            .unwrap_or_else(|error| error.into_inner());
                    }
                }
            }
        };

        // Run native cleanup outside the resource mutex so synchronous Win32
        // callbacks (such as WM_DESTROY during DestroyWindow) never deadlock.
        let mut guard = CloseReservationGuard {
            control: &self.control,
            armed: true,
        };
        let result = unsafe { self.cleanup.run(raw) };
        let retention = {
            let mut state = self
                .control
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            guard.armed = false;
            state.activity = ResourceActivity::Idle;
            let retention = result.is_ok().then(|| state.retire());
            self.control.state_changed.notify_all();
            retention
        };
        // Release subsystem retention strictly after native cleanup succeeded
        // and outside the resource mutex.
        drop(retention);
        result
    }

    #[cfg(test)]
    pub(super) fn async_lease_count(&self) -> usize {
        self.control.retained.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn active_async_io_count(&self) -> usize {
        self.control.active.load(Ordering::Acquire)
    }
}

impl Drop for OwnedResource {
    fn drop(&mut self) {
        let state = self
            .control
            .state
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        let value = state.value.take();
        let retention = state.retire();
        if let Some(value) = value {
            if let Some(owner) = self.owner_thread
                && owner != std::thread::current().id()
            {
                crate::diagnostics::stderr_ln!(
                    "[dynwinrt] thread-affine Win32 resource cleanup ({:?}) skipped on non-owner OS thread",
                    self.cleanup
                );
            } else if let Err(error) = unsafe { self.cleanup.run(value) } {
                crate::diagnostics::stderr_ln!(
                    "[dynwinrt] Win32 resource cleanup failed ({:?}): {error}",
                    self.cleanup
                );
            }
        }
        // Drop subsystem retention strictly after native cleanup has completed.
        drop(retention);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event() -> Arc<OwnedResource> {
        let handle =
            unsafe { windows::Win32::System::Threading::CreateEventW(None, true, false, None) }
                .unwrap();
        unsafe { OwnedResource::adopt(handle.0 as usize, Cleanup::CloseHandle) }.unwrap()
    }

    #[test]
    fn generic_access_excludes_consumption_and_mutation_until_all_retained_leases_drop() {
        let owner = event();
        let alias = Arc::clone(&owner);
        let mut first = owner.async_lease(Cleanup::CloseHandle).unwrap();
        let second = alias.async_lease(Cleanup::CloseHandle).unwrap();
        first.mark_active();
        first.mark_inactive();
        assert!(!owner.has_active_async_io());
        assert!(owner.has_async_leases());
        for access in [
            ResourceAccess::Consume,
            ResourceAccess::MutateState("native state"),
        ] {
            assert!(alias.lock_for_call(access).is_err());
        }
        let borrow = alias.lock_for_call(ResourceAccess::Borrow).unwrap();
        assert_eq!(borrow.raw(), first.raw());
        drop(borrow);
        assert!(owner.close().is_err());
        drop(first);
        assert!(alias.lock_for_call(ResourceAccess::Consume).is_err());
        drop(second);
        drop(
            alias
                .lock_for_call(ResourceAccess::MutateState("native state"))
                .unwrap(),
        );
        alias.close().unwrap();
        assert!(owner.is_closed());
    }

    #[test]
    fn typed_file_state_shares_owner_identity_without_guessing_unknown_mode_bits() {
        let owner = event();
        let alias = Arc::clone(&owner);
        let other = event();
        let file = owner.file_capability();
        assert!(std::ptr::eq(file, alias.file_capability()));
        assert!(!std::ptr::eq(file, other.file_capability()));
        file.record_completion_modes(1);
        assert_eq!(file.cached_completion_modes(), None);
        file.set_known_completion_modes(2);
        file.record_completion_modes(1);
        file.record_completion_modes(0);
        assert_eq!(alias.file_capability().cached_completion_modes(), Some(3));
        assert_eq!(other.file_capability().cached_completion_modes(), None);
        owner.close().unwrap();
        other.close().unwrap();
    }
}
