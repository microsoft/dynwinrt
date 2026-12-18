// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python Classic COM borrowed-copy transactions (`DynComBorrowedCopyPlan`,
//! `DynComCapturePacketCopy`, `DynComBitmapCopy`), `ContextEffect` descriptor
//! validation, and thread-affine canonical `Identity` sidecar slots.
//!
//! Native borrowed storage never leaves a core `BorrowedCopyPlan` transaction.
//! Mutable Python input buffers (`bytearray`, `memoryview`) are snapshotted into
//! owned `Vec<u8>` under a free-threaded critical section BEFORE `detach_native`.
//! All COM `QueryInterface` / `AddRef` / `Release` / transaction calls run
//! off-GIL on the verified owning COM apartment thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use dynwinrt::com::borrowed::{
    BorrowedCopyContract, BorrowedCopyPlan, ContextEffect, ContextIdleStatus, Identity, contracts,
};
use dynwinrt::win32::subsystem::SubsystemRetention;
use pyo3::exceptions::{PyOSError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use windows::Win32::Foundation::{E_INVALIDARG, E_POINTER};
use windows::core::{HRESULT, IUnknown, Interface as _};

use crate::com::map_com_error;
use crate::com_automation::NativeSend;
use crate::com_input::{parse_i32, parse_u32, snapshot_bytes_like};
use crate::com_value::{ComInvocationPin, ComOwner, DynComValue, RawComPtr};
use crate::runtime::{
    DeferredTerminalFlushGuard, SameThreadNative, TABLE, detach_native,
    log_unsafe_native_owner_drop,
};

// ======================================================================
// Thread-affine shared canonical COM Identity sidecar slot
// ======================================================================

type ComContextSlot = Rc<RefCell<Option<Identity>>>;

thread_local! {
    /// Shares borrowed-copy `Identity` sidecars across independent `DynComValue`
    /// carriers that refer to the same canonical COM `IUnknown` identity on this
    /// apartment thread so audio provenance and poisoned states survive across
    /// aliases even if the first wrapper is released.
    static PY_COM_CONTEXT_SLOTS: RefCell<HashMap<usize, Weak<RefCell<Option<Identity>>>>> =
        RefCell::new(HashMap::new());
}

/// Thread-affine handle owning +1 strong `Rc` count on a shared `ComContextSlot`.
///
/// # Safety invariants
/// - `slot_raw` is created exclusively via `Rc::into_raw` on `self.owner.thread`.
/// - Every dereference, `Rc::increment_strong_count`, or `Rc::from_raw` checks
///   `self.owner == ComOwner::current()` (same OS thread, apartment, and STA epoch).
/// - On foreign threads, `ComValueInner::drop` routes this handle back through
///   `ForeignComDropQueue` so `Drop` runs off-GIL on the owner thread; as defense
///   in depth, `Drop` on a mismatched thread/apartment never touches the `!Send`
///   `Rc` refcount or calls `IUnknown::Release`.
pub(crate) struct OwnedContextSlot {
    owner: ComOwner,
    slot_raw: *const RefCell<Option<Identity>>,
    identity_error: Option<(Option<i32>, String)>,
    // Keep aliases that temporarily carry only IUnknown (including capsules)
    // paired with the subsystem until their final owner-thread Release.
    pub(crate) subsystem: Option<Arc<SubsystemRetention>>,
    // Authority belongs to a factory wrapper and its direct aliases, not the
    // shared canonical identity or every wrapper that keeps a lease alive.
    pub(crate) factory_origin: bool,
}

// Safety: `slot_raw` is NEVER dereferenced, cloned, or dropped except when
// `self.owner == ComOwner::current()`. Cross-thread movement only carries the
// opaque address back to `self.owner.thread` via `ForeignComDropQueue`.
unsafe impl Send for OwnedContextSlot {}
unsafe impl Sync for OwnedContextSlot {}
unsafe impl SameThreadNative for OwnedContextSlot {}

impl Drop for OwnedContextSlot {
    fn drop(&mut self) {
        let ptr = std::mem::replace(&mut self.slot_raw, std::ptr::null());
        if ptr.is_null() {
            return;
        }
        if self.owner == ComOwner::current() {
            let slot = unsafe { Rc::from_raw(ptr) };
            drop(slot);
        } else {
            std::mem::forget(self.subsystem.take());
            log_unsafe_native_owner_drop();
        }
    }
}

pub(crate) fn borrowed_invalid_argument(message: impl Into<String>) -> dynwinrt::Error {
    dynwinrt::Error::WindowsError(windows::core::Error::new(
        HRESULT(0x80070057u32 as i32),
        message.into(),
    ))
}

/// Index only retained identities, once per extraction. Borrowing the parent
/// slots keeps their canonical identity keys valid until extraction finishes.
pub(crate) struct ExtractionContext<'a> {
    pub(crate) parents: &'a [OwnedContextSlot],
    retained: HashMap<usize, &'a Arc<SubsystemRetention>>,
    first: Option<&'a Arc<SubsystemRetention>>,
}

impl<'a> ExtractionContext<'a> {
    pub(crate) fn new(parents: &'a [OwnedContextSlot]) -> Self {
        let mut retained = HashMap::new();
        let mut first = None;
        for parent in parents {
            if let Some(lease) = &parent.subsystem {
                first.get_or_insert(lease);
                retained.entry(parent.slot_raw.addr()).or_insert(lease);
            }
        }
        Self {
            parents,
            retained,
            first,
        }
    }

    pub(crate) fn inherit_subsystems(&self, slots: &mut [OwnedContextSlot]) {
        if self.first.is_none() {
            return;
        }
        for slot in slots {
            // Preserve a lease conservatively when either identity is unavailable.
            let lease = if slot.slot_raw.is_null() {
                self.first
            } else {
                self.retained
                    .get(&slot.slot_raw.addr())
                    .or_else(|| self.retained.get(&0))
                    .copied()
            };
            slot.subsystem = lease.cloned();
            slot.factory_origin = false;
        }
    }
}

impl OwnedContextSlot {
    pub(crate) fn owner(&self) -> ComOwner {
        self.owner
    }

    /// Query canonical `IUnknown` and bind to the thread-local shared
    /// `ComContextSlot`. MUST be called off-GIL on `owner.thread`.
    pub(crate) fn for_object_off_gil(object: &IUnknown, owner: ComOwner) -> Self {
        let mut pointer = std::ptr::null_mut();
        let hr = unsafe { object.query(&IUnknown::IID, &mut pointer) };
        if hr.is_err() || pointer.is_null() {
            return Self {
                owner,
                slot_raw: std::ptr::null(),
                subsystem: None,
                factory_origin: false,
                identity_error: Some((
                    hr.is_err().then_some(hr.0),
                    format!(
                        "COM canonical identity is unavailable (HRESULT 0x{:08X}, null={})",
                        hr.0 as u32,
                        pointer.is_null()
                    ),
                )),
            };
        }
        let canonical = unsafe { IUnknown::from_raw(pointer) };
        let key = canonical.as_raw().addr();
        let slot: ComContextSlot = PY_COM_CONTEXT_SLOTS.with(|slots| {
            let mut slots = slots.borrow_mut();
            if let Some(existing) = slots.get(&key).and_then(Weak::upgrade) {
                return existing;
            }
            if slots.len() >= 128 {
                slots.retain(|_, weak| weak.strong_count() != 0);
            }
            let created: ComContextSlot = Rc::new(RefCell::new(None));
            slots.insert(key, Rc::downgrade(&created));
            created
        });
        let needs_lookup = slot.borrow().is_none()
            && dynwinrt::com::borrowed::has_live_contexts().unwrap_or(false);
        if needs_lookup && let Ok(Some(identity)) = Identity::lookup(&canonical) {
            *slot.borrow_mut() = Some(identity);
        }
        drop(canonical);
        Self {
            owner,
            slot_raw: Rc::into_raw(slot),
            identity_error: None,
            subsystem: None,
            factory_origin: false,
        }
    }

    /// Increment the shared `Rc` refcount on the verified owning thread without
    /// invoking any COM method.
    pub(crate) fn clone_on_owner_thread(&self, action: &str) -> PyResult<Self> {
        self.owner.verify_current(action)?;
        if !self.slot_raw.is_null() {
            unsafe { Rc::increment_strong_count(self.slot_raw) };
        }
        Ok(Self {
            owner: self.owner,
            slot_raw: self.slot_raw,
            identity_error: self.identity_error.clone(),
            subsystem: self.subsystem.clone(),
            factory_origin: self.factory_origin,
        })
    }

    /// Increment the shared `Rc` refcount when the caller has ALREADY verified
    /// `verified_owner == ComOwner::current()` on this OS thread, avoiding a
    /// redundant `CoGetApartmentType()` query when `self.owner == verified_owner`.
    pub(crate) fn clone_verified_on_owner_thread(
        &self,
        verified_owner: ComOwner,
        action: &str,
    ) -> PyResult<Self> {
        if self.owner != verified_owner {
            self.owner.verify_current(action)?;
        }
        if !self.slot_raw.is_null() {
            unsafe { Rc::increment_strong_count(self.slot_raw) };
        }
        Ok(Self {
            owner: self.owner,
            slot_raw: self.slot_raw,
            identity_error: self.identity_error.clone(),
            subsystem: self.subsystem.clone(),
            factory_origin: self.factory_origin,
        })
    }

    /// Release a cloned context slot while its owning `ComInvocationPin` is
    /// still held on the same OS thread (`strong_count > 1`), avoiding a
    /// redundant `CoGetApartmentType()` query when decrementing cannot drop
    /// `Identity`. Falls back to full `Drop` validation if sole owner or wrong thread.
    pub(crate) fn release_while_pinned(mut self) {
        let ptr = std::mem::replace(&mut self.slot_raw, std::ptr::null());
        if ptr.is_null() {
            return;
        }
        if self.owner.thread == std::thread::current().id() {
            let slot = unsafe { Rc::from_raw(ptr) };
            if Rc::strong_count(&slot) > 1 {
                drop(slot);
                return;
            }
            self.slot_raw = Rc::into_raw(slot);
        } else {
            self.slot_raw = ptr;
        }
    }

    pub(crate) fn verify_owner_native(&self) -> dynwinrt::Result<()> {
        if self.owner != ComOwner::current() {
            return Err(borrowed_invalid_argument(
                "Borrowed-copy context used from a different COM apartment or thread",
            ));
        }
        Ok(())
    }

    fn ensure_identity_off_gil(&self) -> dynwinrt::Result<()> {
        if let Some((hr, message)) = &self.identity_error {
            return match hr {
                Some(code) => Err(dynwinrt::Error::WindowsError(windows::core::Error::new(
                    HRESULT(*code),
                    message.clone(),
                ))),
                None => Err(borrowed_invalid_argument(message)),
            };
        }
        if self.slot_raw.is_null() {
            return Err(borrowed_invalid_argument(
                "COM borrowed-copy context slot is uninitialized",
            ));
        }
        Ok(())
    }

    /// Retain `identity` in `self.slot_raw` without dropping any existing
    /// entry if `self.slot_raw` is currently empty on this owning OS thread,
    /// otherwise forget `identity` so its canonical `IUnknown` is never
    /// released in a mismatched/torn-down COM apartment.
    fn quarantine_identity_on_owner_mismatch(&self, identity: Identity) {
        if !self.slot_raw.is_null()
            && self.owner.thread == std::thread::current().id()
            && let Ok(mut slot) = unsafe { &*self.slot_raw }.try_borrow_mut()
            && slot.is_none()
        {
            *slot = Some(identity);
            return;
        }
        std::mem::forget(identity);
        log_unsafe_native_owner_drop();
    }

    /// Retrieve or lazily establish the core `Identity` inside this shared slot.
    /// MUST be called off-GIL on `self.owner.thread`.
    pub(crate) fn get_or_create_identity_off_gil(
        &self,
        object: &IUnknown,
    ) -> dynwinrt::Result<Identity> {
        self.verify_owner_native()?;
        self.ensure_identity_off_gil()?;
        if let Some(existing) = unsafe { &*self.slot_raw }.borrow().clone() {
            return Ok(existing);
        }
        let created = Identity::for_object(object)?;
        // `Identity::for_object` invokes canonical QI(IUnknown) + temporary Release,
        // which may synchronously reenter and tear down/mutate an external apartment.
        if let Err(err) = self.verify_owner_native() {
            self.quarantine_identity_on_owner_mismatch(created);
            return Err(err);
        }
        *unsafe { &*self.slot_raw }.borrow_mut() = Some(created.clone());
        Ok(created)
    }

    /// Store an observed `ContextEffect` output `Identity` into this shared slot
    /// so every existing and future alias sees the recorded provenance.
    /// MUST be called off-GIL on `self.owner.thread`.
    pub(crate) fn retain_identity_off_gil(&self, identity: Identity) -> dynwinrt::Result<()> {
        self.verify_owner_native()?;
        self.ensure_identity_off_gil()?;
        *unsafe { &*self.slot_raw }.borrow_mut() = Some(identity);
        Ok(())
    }

    /// Verify that any tracked borrowed-copy identity in this slot is idle
    /// (neither active nor poisoned). Pure Rust checks; zero COM calls.
    pub(crate) fn ensure_tracked_idle_slot_off_gil(&self) -> dynwinrt::Result<()> {
        self.verify_owner_native()?;
        if !self.slot_raw.is_null()
            && let Some(existing) = unsafe { &*self.slot_raw }.borrow().clone()
        {
            return existing.ensure_idle();
        }
        if dynwinrt::com::borrowed::has_live_contexts()? {
            self.ensure_identity_off_gil()?;
        }
        Ok(())
    }

    /// Verify that any tracked borrowed-copy identity for `object` is idle,
    /// refreshing from core `Identity::lookup` when live contexts exist.
    /// MUST be called off-GIL on `self.owner.thread`.
    pub(crate) fn ensure_tracked_idle_off_gil(&self, object: &IUnknown) -> dynwinrt::Result<()> {
        self.verify_owner_native()?;
        self.ensure_tracked_idle_off_gil_verified(object)
    }

    /// Like `ensure_tracked_idle_off_gil`, strictly for callers that
    /// synchronously verified `self.owner == ComOwner::current()` on this OS
    /// thread immediately before entering `detach_native`, with ZERO
    /// intervening Python callbacks (`__len__`, `__getitem__`, `__index__`,
    /// etc.) or COM calls that could mutate the thread's COM apartment.
    pub(crate) fn ensure_tracked_idle_off_gil_verified(
        &self,
        object: &IUnknown,
    ) -> dynwinrt::Result<()> {
        if !self.slot_raw.is_null()
            && let Some(existing) = unsafe { &*self.slot_raw }.borrow().clone()
        {
            return existing.ensure_idle();
        }
        if dynwinrt::com::borrowed::has_live_contexts()? {
            self.ensure_identity_off_gil()?;
            let found = Identity::lookup(object)?;
            // `Identity::lookup` invokes canonical QI(IUnknown) + temporary Release,
            // which may synchronously reenter and tear down/mutate an external apartment.
            if let Err(err) = self.verify_owner_native() {
                if let Some(found) = found {
                    self.quarantine_identity_on_owner_mismatch(found);
                }
                return Err(err);
            }
            if let Some(found) = found {
                *unsafe { &*self.slot_raw }.borrow_mut() = Some(found.clone());
                return found.ensure_idle();
            }
        }
        Ok(())
    }
}

pub(crate) fn ensure_slots_idle_off_gil(slots: &[OwnedContextSlot]) -> dynwinrt::Result<()> {
    for slot in slots {
        slot.ensure_tracked_idle_slot_off_gil()?;
    }
    Ok(())
}

/// Pure-Rust idle check for Python entry points that NEVER constructs
/// `windows_core::Error` or invokes `RoOriginateErrorW` / `GetErrorInfo`.
/// Callers must invoke this AFTER dropping any internal holder `MutexGuard`.
pub(crate) fn ensure_slots_idle_py(slots: &[OwnedContextSlot]) -> PyResult<()> {
    let mut needs_live_check = false;
    for slot in slots {
        if slot.owner != ComOwner::current() {
            return Err(PyOSError::new_err((
                0,
                "Borrowed-copy context used from a different COM apartment or thread",
                Option::<String>::None,
                E_INVALIDARG.0,
            )));
        }
        if !slot.slot_raw.is_null()
            && let Some(existing) = unsafe { &*slot.slot_raw }.borrow().clone()
        {
            match existing.idle_status() {
                ContextIdleStatus::Idle => continue,
                ContextIdleStatus::WrongThread => {
                    return Err(PyOSError::new_err((
                        0,
                        "Borrowed-copy context used from a different apartment thread",
                        Option::<String>::None,
                        E_INVALIDARG.0,
                    )));
                }
                ContextIdleStatus::Poisoned => {
                    return Err(PyOSError::new_err((
                        0,
                        "Borrowed-copy context is poisoned",
                        Option::<String>::None,
                        E_INVALIDARG.0,
                    )));
                }
                ContextIdleStatus::Busy => {
                    return Err(PyOSError::new_err((
                        0,
                        "Borrowed-copy context is busy (reentrant operation rejected)",
                        Option::<String>::None,
                        E_INVALIDARG.0,
                    )));
                }
            }
        }
        if slot.identity_error.is_some() || slot.slot_raw.is_null() {
            needs_live_check = true;
        }
    }
    if needs_live_check {
        let has_live = dynwinrt::com::borrowed::has_live_contexts()
            .map_err(|_| PyRuntimeError::new_err("COM identity owner registry is poisoned"))?;
        if has_live {
            for slot in slots {
                if let Some((hr, message)) = &slot.identity_error {
                    let code = hr.unwrap_or(E_INVALIDARG.0);
                    return Err(PyOSError::new_err((
                        0,
                        message.clone(),
                        Option::<String>::None,
                        code,
                    )));
                }
                if slot.slot_raw.is_null() {
                    return Err(PyOSError::new_err((
                        0,
                        "COM borrowed-copy context slot is uninitialized",
                        Option::<String>::None,
                        E_INVALIDARG.0,
                    )));
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn clone_slots_on_owner_thread(
    slots: &[OwnedContextSlot],
    action: &str,
) -> PyResult<Vec<OwnedContextSlot>> {
    let mut cloned = Vec::with_capacity(slots.len());
    for slot in slots {
        cloned.push(slot.clone_on_owner_thread(action)?);
    }
    Ok(cloned)
}

struct RetainedComContextSlotInner {
    owner: ComOwner,
    slot: Option<OwnedContextSlot>,
    foreign_drops: Option<std::sync::Arc<crate::com_value::ForeignComDropQueue>>,
}

impl Drop for RetainedComContextSlotInner {
    fn drop(&mut self) {
        let Some(slot) = self.slot.take() else {
            return;
        };
        if self.owner == ComOwner::current() {
            crate::com_automation::drop_detached_if_attached(slot);
        } else if std::thread::current().id() != self.owner.thread {
            crate::com_value::enqueue_foreign_payload(
                &self.foreign_drops,
                self.owner,
                crate::com_value::ForeignDropPayload::ContextSlot(slot),
                false,
            );
        } else {
            std::mem::forget(slot);
            log_unsafe_native_owner_drop();
        }
    }
}

/// Thread-safe RAII holder for an `OwnedContextSlot` retained on non-COM
/// carriers (`DynWinRTValue`) that may be cloned, released, or dropped on a
/// foreign thread. `Clone` bumps the inner `Arc` infallibly on any thread so
/// borrowed-copy provenance is never silently dropped; final `Drop` runs
/// off-GIL on the owner thread or routes through the owner's
/// `ForeignComDropQueue`.
#[derive(Clone)]
pub(crate) struct RetainedComContextSlot {
    inner: std::sync::Arc<RetainedComContextSlotInner>,
}

// Safety: `inner` is `Arc<RetainedComContextSlotInner>` (`Send + Sync`) and
// every dereference of its `OwnedContextSlot` verifies `owner == ComOwner::current()`.
unsafe impl SameThreadNative for RetainedComContextSlot {}

impl RetainedComContextSlot {
    pub(crate) fn new(slot: OwnedContextSlot) -> Self {
        let owner = slot.owner();
        Self {
            inner: std::sync::Arc::new(RetainedComContextSlotInner {
                owner,
                slot: Some(slot),
                foreign_drops: crate::com_value::current_thread_foreign_drops(),
            }),
        }
    }

    pub(crate) fn clone_slot_on_owner_thread(&self, action: &str) -> PyResult<OwnedContextSlot> {
        let slot = self.inner.slot.as_ref().ok_or_else(|| {
            PyRuntimeError::new_err(format!("{action}: COM context slot has been released"))
        })?;
        slot.clone_on_owner_thread(action)
    }

    pub(crate) fn ensure_tracked_idle_off_gil(&self, object: &IUnknown) -> dynwinrt::Result<()> {
        let slot = self.inner.slot.as_ref().ok_or_else(|| {
            borrowed_invalid_argument("COM borrowed-copy context slot has been released")
        })?;
        slot.ensure_tracked_idle_off_gil(object)
    }

    pub(crate) fn ensure_tracked_idle_slot_off_gil(&self) -> dynwinrt::Result<()> {
        let slot = self.inner.slot.as_ref().ok_or_else(|| {
            borrowed_invalid_argument("COM borrowed-copy context slot has been released")
        })?;
        slot.ensure_tracked_idle_slot_off_gil()
    }
}

// ======================================================================
// ContextEffect descriptor validation (exact parity with JS)
// ======================================================================

pub(crate) fn parse_context_effect(descriptor: &str) -> PyResult<ContextEffect> {
    let root: serde_json::Value = serde_json::from_str(descriptor)
        .map_err(|err| PyValueError::new_err(format!("Invalid audio context descriptor: {err}")))?;
    let Some(obj) = root.as_object() else {
        return Err(PyValueError::new_err(
            "Invalid audio context descriptor: expected a JSON object",
        ));
    };
    const ALLOWED_KEYS: [&str; 4] = ["version", "effect", "metadata_sha256", "fingerprint"];
    for key in obj.keys() {
        if !ALLOWED_KEYS.contains(&key.as_str()) {
            return Err(PyValueError::new_err(format!(
                "Invalid audio context descriptor: unexpected field `{key}`"
            )));
        }
    }
    let version = obj
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| {
            PyValueError::new_err("Invalid audio context descriptor: missing integer `version`")
        })?;
    let effect_name = obj
        .get("effect")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            PyValueError::new_err("Invalid audio context descriptor: missing string `effect`")
        })?;
    let metadata_sha256 = obj
        .get("metadata_sha256")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            PyValueError::new_err(
                "Invalid audio context descriptor: missing string `metadata_sha256`",
            )
        })?;
    let fingerprint = obj
        .get("fingerprint")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            PyValueError::new_err("Invalid audio context descriptor: missing string `fingerprint`")
        })?;

    let effect = match effect_name {
        "audio-initialize" => ContextEffect::AudioInitialize,
        "audio-initialize-shared" => ContextEffect::AudioInitializeShared,
        "audio-get-service" => ContextEffect::AudioGetService,
        _ => {
            return Err(PyValueError::new_err("Unsupported audio context effect"));
        }
    };
    let evidence = contracts::registry()
        .evidence
        .iter()
        .find(|entry| entry.effect.as_deref() == Some(effect_name))
        .ok_or_else(|| PyValueError::new_err("Unknown audio context evidence"))?;
    if version != 1
        || metadata_sha256 != contracts::METADATA_SHA256
        || fingerprint != evidence.fingerprint
    {
        return Err(PyValueError::new_err(
            "Audio context evidence drift; regenerate bindings",
        ));
    }
    Ok(effect)
}

// ======================================================================
// Typed borrowed-copy output carriers (`dynwinrt.com`)
// ======================================================================

/// Owned copy of a captured WASAPI audio packet returned by
/// `DynComBorrowedCopyPlan.read_packet_copy()`.
#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComCapturePacketCopy {
    kind: &'static str,
    data: Option<Vec<u8>>,
    frames: u32,
    flags: u32,
    device_position: Option<u64>,
    qpc_position: Option<u64>,
}

impl DynComCapturePacketCopy {
    fn from_core(packet: dynwinrt::com::borrowed::CapturePacket) -> Self {
        let kind = if packet.data.is_some() {
            "data"
        } else {
            "silent"
        };
        Self {
            kind,
            data: packet.data,
            frames: packet.frames,
            flags: packet.flags,
            device_position: packet.device_position,
            qpc_position: packet.qpc_position,
        }
    }
}

#[pymethods]
impl DynComCapturePacketCopy {
    #[getter]
    fn kind(&self) -> &'static str {
        self.kind
    }

    #[getter]
    fn data<'py>(&self, py: Python<'py>) -> Option<Bound<'py, PyBytes>> {
        self.data.as_deref().map(|bytes| PyBytes::new(py, bytes))
    }

    #[getter]
    fn frames(&self) -> u32 {
        self.frames
    }

    #[getter]
    fn flags(&self) -> u32 {
        self.flags
    }

    #[getter]
    fn timestamps_valid(&self) -> bool {
        self.device_position.is_some() && self.qpc_position.is_some()
    }

    #[getter]
    fn device_position(&self) -> Option<u64> {
        self.device_position
    }

    #[getter]
    fn qpc_position(&self) -> Option<u64> {
        self.qpc_position
    }

    fn __repr__(&self) -> String {
        let byte_len = self.data.as_ref().map_or(0, Vec::len);
        format!(
            "DynComCapturePacketCopy(kind={:?}, frames={}, flags={:#x}, bytes={}, timestamps_valid={}, device_position={:?}, qpc_position={:?})",
            self.kind,
            self.frames,
            self.flags,
            byte_len,
            self.timestamps_valid(),
            self.device_position,
            self.qpc_position,
        )
    }
}

/// Owned, tightly-packed 32bpp BGRA pixel copy returned by
/// `DynComBorrowedCopyPlan.read_locked_bgra8_copy()`.
#[pyclass(frozen, module = "dynwinrt.com")]
pub struct DynComBitmapCopy {
    data: Vec<u8>,
    width: u32,
    height: u32,
    stride: u32,
}

impl DynComBitmapCopy {
    fn from_core(copy: dynwinrt::com::borrowed::BitmapCopy) -> PyResult<Self> {
        let stride = copy.width.checked_mul(4).ok_or_else(|| {
            PyRuntimeError::new_err("Copied BGRA8 bitmap row stride overflows u32")
        })?;
        Ok(Self {
            data: copy.data,
            width: copy.width,
            height: copy.height,
            stride,
        })
    }
}

#[pymethods]
impl DynComBitmapCopy {
    #[getter]
    fn data<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.data)
    }

    #[getter]
    fn width(&self) -> u32 {
        self.width
    }

    #[getter]
    fn height(&self) -> u32 {
        self.height
    }

    #[getter]
    fn stride(&self) -> u32 {
        self.stride
    }

    fn __repr__(&self) -> String {
        format!(
            "DynComBitmapCopy(width={}, height={}, stride={}, bytes={})",
            self.width,
            self.height,
            self.stride,
            self.data.len()
        )
    }
}

// ======================================================================
// DynComBorrowedCopyPlan (`dynwinrt.com.abi`)
// ======================================================================

struct BorrowedReceiverLease {
    raw_ptr: RawComPtr,
    context_slot: OwnedContextSlot,
    _pin: ComInvocationPin,
}

// Safety: holds only pure native pointer address, thread-checked context slot,
// and COM invocation lease; executed synchronously on the same OS thread.
unsafe impl SameThreadNative for BorrowedReceiverLease {}

fn pin_borrowed_receiver(
    py: Python<'_>,
    obj: &Bound<'_, DynComValue>,
    operation: &str,
) -> PyResult<BorrowedReceiverLease> {
    crate::com_value::drain_foreign_com_drops(Some(py));
    let (raw_ptr, pin, context_slot) = obj.get().pin_receiver_with_context(operation)?;
    Ok(BorrowedReceiverLease {
        raw_ptr: RawComPtr(raw_ptr),
        context_slot,
        _pin: pin,
    })
}

fn borrowed_view(raw_ptr: &RawComPtr) -> dynwinrt::Result<&IUnknown> {
    unsafe { IUnknown::from_raw_borrowed(&raw_ptr.0) }
        .ok_or_else(|| dynwinrt::Error::WindowsError(windows::core::Error::from_hresult(E_POINTER)))
}

/// Validated, closed Classic COM borrowed-copy transaction plan wrapping
/// `dynwinrt::com::borrowed::BorrowedCopyPlan`.
#[pyclass(frozen, module = "dynwinrt.com.abi")]
pub struct DynComBorrowedCopyPlan(BorrowedCopyPlan);

// Safety: BorrowedCopyPlan contains only immutable validated MethodHandles,
// GUID, and BorrowedCopyContract; no native borrows or apartment Rc state.
unsafe impl SameThreadNative for &BorrowedCopyPlan {}

#[pymethods]
impl DynComBorrowedCopyPlan {
    #[staticmethod]
    fn prepare(descriptor: &str) -> PyResult<Self> {
        let contract = BorrowedCopyContract::parse(descriptor).map_err(PyValueError::new_err)?;
        BorrowedCopyPlan::prepare(&TABLE, contract)
            .map(Self)
            .map_err(map_com_error)
    }

    #[pyo3(signature = (obj, data, frames = None))]
    fn write_frames_copy(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynComValue>,
        data: &Bound<'_, PyAny>,
        frames: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let expected_frames = frames.map(|value| parse_u32(value, "frames")).transpose()?;
        let bytes = snapshot_bytes_like(data, "data")?;
        let lease = pin_borrowed_receiver(py, obj, "DynComBorrowedCopyPlan.write_frames_copy()")?;
        let _flush = DeferredTerminalFlushGuard::new();
        let plan = &self.0;
        detach_native(
            py,
            (plan, lease, NativeSend(bytes)),
            move |(plan, lease, NativeSend(bytes))| {
                let res = (|| {
                    let view = borrowed_view(&lease.raw_ptr)?;
                    let context = lease.context_slot.get_or_create_identity_off_gil(view)?;
                    match expected_frames {
                        Some(count) => plan.write_frames_copy_exact(&context, view, &bytes, count),
                        None => plan.write_frames_copy(&context, view, &bytes),
                    }
                })();
                drop(lease);
                res
            },
        )
        .map_err(map_com_error)
    }

    fn write_silence(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynComValue>,
        frames: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let frames = parse_u32(frames, "frames")?;
        let lease = pin_borrowed_receiver(py, obj, "DynComBorrowedCopyPlan.write_silence()")?;
        let _flush = DeferredTerminalFlushGuard::new();
        let plan = &self.0;
        detach_native(py, (plan, lease), move |(plan, lease)| {
            let res = (|| {
                let view = borrowed_view(&lease.raw_ptr)?;
                let context = lease.context_slot.get_or_create_identity_off_gil(view)?;
                plan.write_silence(&context, view, frames)
            })();
            drop(lease);
            res
        })
        .map_err(map_com_error)
    }

    fn read_packet_copy(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynComValue>,
    ) -> PyResult<Option<DynComCapturePacketCopy>> {
        let lease = pin_borrowed_receiver(py, obj, "DynComBorrowedCopyPlan.read_packet_copy()")?;
        let _flush = DeferredTerminalFlushGuard::new();
        let plan = &self.0;
        let packet = detach_native(py, (plan, lease), move |(plan, lease)| {
            let res = (|| {
                let view = borrowed_view(&lease.raw_ptr)?;
                let context = lease.context_slot.get_or_create_identity_off_gil(view)?;
                plan.read_packet_copy(&context, view).map(NativeSend)
            })();
            drop(lease);
            res
        })
        .map_err(map_com_error)?;
        Ok(packet.0.map(DynComCapturePacketCopy::from_core))
    }

    fn read_copy<'py>(
        &self,
        py: Python<'py>,
        obj: &Bound<'_, DynComValue>,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let lease = pin_borrowed_receiver(py, obj, "DynComBorrowedCopyPlan.read_copy()")?;
        let _flush = DeferredTerminalFlushGuard::new();
        let plan = &self.0;
        let bytes = detach_native(py, (plan, lease), move |(plan, lease)| {
            let res = (|| {
                let view = borrowed_view(&lease.raw_ptr)?;
                let context = lease.context_slot.get_or_create_identity_off_gil(view)?;
                plan.read_copy(&context, view).map(NativeSend)
            })();
            drop(lease);
            res
        })
        .map_err(map_com_error)?;
        Ok(PyBytes::new(py, &bytes.0))
    }

    fn replace_copy(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynComValue>,
        data: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let bytes = snapshot_bytes_like(data, "data")?;
        let lease = pin_borrowed_receiver(py, obj, "DynComBorrowedCopyPlan.replace_copy()")?;
        let _flush = DeferredTerminalFlushGuard::new();
        let plan = &self.0;
        detach_native(
            py,
            (plan, lease, NativeSend(bytes)),
            move |(plan, lease, NativeSend(bytes))| {
                let res = (|| {
                    let view = borrowed_view(&lease.raw_ptr)?;
                    let context = lease.context_slot.get_or_create_identity_off_gil(view)?;
                    plan.replace_copy(&context, view, &bytes)
                })();
                drop(lease);
                res
            },
        )
        .map_err(map_com_error)
    }

    fn read_locked_bgra8_copy(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynComValue>,
        x: &Bound<'_, PyAny>,
        y: &Bound<'_, PyAny>,
        width: &Bound<'_, PyAny>,
        height: &Bound<'_, PyAny>,
    ) -> PyResult<DynComBitmapCopy> {
        let rect = [
            parse_i32(x, "x")?,
            parse_i32(y, "y")?,
            parse_i32(width, "width")?,
            parse_i32(height, "height")?,
        ];
        let lease =
            pin_borrowed_receiver(py, obj, "DynComBorrowedCopyPlan.read_locked_bgra8_copy()")?;
        let _flush = DeferredTerminalFlushGuard::new();
        let plan = &self.0;
        let copy = detach_native(py, (plan, lease), move |(plan, lease)| {
            let res = (|| {
                let view = borrowed_view(&lease.raw_ptr)?;
                let context = lease.context_slot.get_or_create_identity_off_gil(view)?;
                plan.read_locked_bgra8_copy(&context, view, rect)
                    .map(NativeSend)
            })();
            drop(lease);
            res
        })
        .map_err(map_com_error)?;
        DynComBitmapCopy::from_core(copy.0)
    }

    fn __repr__(&self) -> &'static str {
        "DynComBorrowedCopyPlan(<prepared>)"
    }
}

#[cfg(all(test, feature = "test-hooks"))]
impl DynComBorrowedCopyPlan {
    pub(crate) fn prepare_for_test(descriptor: &str) -> PyResult<Self> {
        Self::prepare(descriptor)
    }

    pub(crate) fn read_copy_for_test(
        &self,
        py: Python<'_>,
        obj: &Bound<'_, DynComValue>,
    ) -> PyResult<Vec<u8>> {
        Ok(self.read_copy(py, obj)?.as_bytes().to_vec())
    }
}

// ======================================================================
// Test-hooks-only fixtures (strictly absent from production `.pyd`)
// ======================================================================

#[cfg(feature = "test-hooks")]
mod agile_media_fixture {
    use std::ffi::c_void;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};

    use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, S_OK};
    use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface as _};

    const IID_IMF_MEDIA_BUFFER: GUID = GUID::from_u128(0x045fa593_8799_42b8_bc8d_8968c6453507);

    pub(super) struct AgileMediaState {
        pub(super) unlock_hr: AtomicI32,
        pub(super) dropped: AtomicBool,
        pub(super) qi_calls: AtomicUsize,
    }

    impl Default for AgileMediaState {
        fn default() -> Self {
            Self {
                unlock_hr: AtomicI32::new(0),
                dropped: AtomicBool::new(false),
                qi_calls: AtomicUsize::new(0),
            }
        }
    }

    #[repr(C)]
    struct AgileMediaVtable {
        base: IUnknown_Vtbl,
        lock: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> HRESULT,
        unlock: unsafe extern "system" fn(*mut c_void) -> HRESULT,
        current: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
        set_current: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
        maximum: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    }

    #[repr(C)]
    struct AgileMediaObject {
        vtable: *const AgileMediaVtable,
        refs: AtomicU32,
        data: [u8; 4],
        state: Arc<AgileMediaState>,
    }

    unsafe extern "system" fn qi(
        this: *mut c_void,
        iid: *const GUID,
        output: *mut *mut c_void,
    ) -> HRESULT {
        if output.is_null() || iid.is_null() {
            return E_POINTER;
        }
        unsafe {
            *output = std::ptr::null_mut();
            let obj = &*(this as *const AgileMediaObject);
            obj.state.qi_calls.fetch_add(1, Ordering::AcqRel);
            if *iid == IUnknown::IID
                || *iid == IID_IMF_MEDIA_BUFFER
                || *iid == windows::core::imp::IAgileObject::IID
            {
                obj.refs.fetch_add(1, Ordering::Relaxed);
                *output = this;
                S_OK
            } else {
                E_NOINTERFACE
            }
        }
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        unsafe {
            let obj = &*(this as *const AgileMediaObject);
            obj.refs.fetch_add(1, Ordering::Relaxed) + 1
        }
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        unsafe {
            let obj = &*(this as *const AgileMediaObject);
            let prev = obj.refs.fetch_sub(1, Ordering::AcqRel);
            if prev == 1 {
                std::sync::atomic::fence(Ordering::Acquire);
                obj.state.dropped.store(true, Ordering::Release);
                drop(Box::from_raw(this as *mut AgileMediaObject));
            }
            prev.saturating_sub(1)
        }
    }

    unsafe extern "system" fn lock(
        this: *mut c_void,
        output: *mut *mut u8,
        maximum: *mut u32,
        current: *mut u32,
    ) -> HRESULT {
        if output.is_null() || maximum.is_null() || current.is_null() {
            return E_POINTER;
        }
        unsafe {
            let obj = &mut *(this as *mut AgileMediaObject);
            *output = obj.data.as_mut_ptr();
            *maximum = obj.data.len() as u32;
            *current = obj.data.len() as u32;
        }
        S_OK
    }

    unsafe extern "system" fn unlock(this: *mut c_void) -> HRESULT {
        unsafe {
            let obj = &*(this as *const AgileMediaObject);
            HRESULT(obj.state.unlock_hr.load(Ordering::Acquire))
        }
    }

    unsafe extern "system" fn current(_: *mut c_void, output: *mut u32) -> HRESULT {
        if output.is_null() {
            return E_POINTER;
        }
        unsafe {
            *output = 4;
        }
        S_OK
    }

    unsafe extern "system" fn set_current(_: *mut c_void, _: u32) -> HRESULT {
        S_OK
    }

    unsafe extern "system" fn maximum(_: *mut c_void, output: *mut u32) -> HRESULT {
        if output.is_null() {
            return E_POINTER;
        }
        unsafe {
            *output = 4;
        }
        S_OK
    }

    const VTABLE: AgileMediaVtable = AgileMediaVtable {
        base: IUnknown_Vtbl {
            QueryInterface: qi,
            AddRef: add_ref,
            Release: release,
        },
        lock,
        unlock,
        current,
        set_current,
        maximum,
    };

    pub(super) fn create(state: Arc<AgileMediaState>) -> IUnknown {
        state.dropped.store(false, Ordering::Release);
        let boxed = Box::new(AgileMediaObject {
            vtable: &VTABLE,
            refs: AtomicU32::new(1),
            data: [1, 2, 3, 4],
            state,
        });
        unsafe { IUnknown::from_raw(Box::into_raw(boxed).cast()) }
    }
}

#[cfg(feature = "test-hooks")]
#[pyclass(unsendable, module = "dynwinrt.dynwinrt._com")]
pub struct DynComBorrowedCopyTestFixture {
    fixture: RefCell<dynwinrt::com::borrowed::testing::CopyFixture>,
    agile_media: std::sync::Arc<agile_media_fixture::AgileMediaState>,
}

#[cfg(feature = "test-hooks")]
#[pymethods]
impl DynComBorrowedCopyTestFixture {
    #[new]
    fn new() -> Self {
        Self {
            fixture: RefCell::new(Default::default()),
            agile_media: std::sync::Arc::new(agile_media_fixture::AgileMediaState::default()),
        }
    }

    fn object(&self, kind: &str) -> PyResult<DynComValue> {
        if kind == "agile-media" {
            let object = agile_media_fixture::create(std::sync::Arc::clone(&self.agile_media));
            return DynComValue::from_com_object(object);
        }
        let object = self.fixture.borrow().object(kind).map_err(map_com_error)?;
        DynComValue::from_com_object(object)
    }

    fn configure(&self, key: &str, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let value = parse_u32(value, "value")?;
        if key == "mediaUnlockHr" {
            self.agile_media
                .unlock_hr
                .store(value as i32, std::sync::atomic::Ordering::Release);
        }
        self.fixture
            .borrow()
            .configure(key, value)
            .map_err(map_com_error)
    }

    fn agile_qi_count(&self) -> usize {
        self.agile_media
            .qi_calls
            .load(std::sync::atomic::Ordering::Acquire)
    }

    fn events(&self) -> Vec<String> {
        let mut events = self.fixture.borrow().events();
        if self
            .agile_media
            .dropped
            .load(std::sync::atomic::Ordering::Acquire)
        {
            events.push("drop.agile-media".to_string());
        }
        events
    }

    fn bytes<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.fixture.borrow().bytes())
    }

    fn release_owners(&self) {
        self.fixture.borrow_mut().release_owners();
    }

    fn install_callback_probe(&self, py: Python<'_>, obj: &Bound<'_, DynComValue>) -> PyResult<()> {
        let lease = pin_borrowed_receiver(
            py,
            obj,
            "DynComBorrowedCopyTestFixture.install_callback_probe()",
        )?;
        let cloned = detach_native(py, lease, |lease| {
            let res = borrowed_view(&lease.raw_ptr).cloned();
            drop(lease);
            res
        })
        .map_err(map_com_error)?;
        self.fixture
            .borrow()
            .install_callback_probe(cloned)
            .map_err(map_com_error)
    }
}

#[cfg(feature = "test-hooks")]
#[pyfunction]
pub(crate) fn _test_com_borrowed_descriptor(kind: &str) -> PyResult<String> {
    let copy_kind = match kind {
        "audio-render" => dynwinrt::com::borrowed::CopyKind::AudioRender,
        "audio-capture" => dynwinrt::com::borrowed::CopyKind::AudioCapture,
        "bitmap-bgra8" => dynwinrt::com::borrowed::CopyKind::BitmapBgra8,
        "media-buffer" => dynwinrt::com::borrowed::CopyKind::MediaBuffer,
        _ => {
            return Err(PyValueError::new_err(format!(
                "Unknown borrowed-copy kind: {kind:?}"
            )));
        }
    };
    let contract = BorrowedCopyContract::expected(copy_kind);
    serde_json::to_string(&contract)
        .map_err(|err| PyRuntimeError::new_err(format!("Serialize contract failed: {err}")))
}

#[cfg(feature = "test-hooks")]
#[pyfunction]
pub(crate) fn _test_com_effect_descriptor(effect: &str) -> PyResult<String> {
    let evidence = contracts::registry()
        .evidence
        .iter()
        .find(|entry| entry.effect.as_deref() == Some(effect))
        .ok_or_else(|| PyValueError::new_err(format!("Unknown context effect: {effect:?}")))?;
    Ok(serde_json::json!({
        "version": 1,
        "effect": effect,
        "metadata_sha256": contracts::METADATA_SHA256,
        "fingerprint": evidence.fingerprint,
    })
    .to_string())
}

// ======================================================================
// Unit tests (per-thread SingleThreaded apartments only!)
// ======================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn effect_descriptor_for(effect: &str) -> String {
        let evidence = contracts::registry()
            .evidence
            .iter()
            .find(|entry| entry.effect.as_deref() == Some(effect))
            .expect("known effect");
        serde_json::json!({
            "version": 1,
            "effect": effect,
            "metadata_sha256": contracts::METADATA_SHA256,
            "fingerprint": evidence.fingerprint,
        })
        .to_string()
    }

    #[test]
    fn parse_context_effect_accepts_reviewed_descriptors_and_rejects_drift() {
        Python::initialize();
        Python::attach(|py| {
            assert_eq!(
                parse_context_effect(&effect_descriptor_for("audio-initialize")).unwrap(),
                ContextEffect::AudioInitialize
            );
            assert_eq!(
                parse_context_effect(&effect_descriptor_for("audio-initialize-shared")).unwrap(),
                ContextEffect::AudioInitializeShared
            );
            assert_eq!(
                parse_context_effect(&effect_descriptor_for("audio-get-service")).unwrap(),
                ContextEffect::AudioGetService
            );

            // Unknown field rejected (deny_unknown_fields parity).
            let extra = serde_json::json!({
                "version": 1,
                "effect": "audio-initialize",
                "metadata_sha256": contracts::METADATA_SHA256,
                "fingerprint": contracts::registry()
                    .evidence
                    .iter()
                    .find(|e| e.effect.as_deref() == Some("audio-initialize"))
                    .unwrap()
                    .fingerprint,
                "extra": true,
            })
            .to_string();
            let err = parse_context_effect(&extra).unwrap_err();
            assert!(err.is_instance_of::<PyValueError>(py));

            // Version drift rejected.
            let bad_version =
                effect_descriptor_for("audio-initialize").replace("\"version\":1", "\"version\":2");
            assert!(parse_context_effect(&bad_version).is_err());

            // Hash drift rejected.
            let bad_hash = effect_descriptor_for("audio-get-service")
                .replace(contracts::METADATA_SHA256, "0000");
            assert!(parse_context_effect(&bad_hash).is_err());

            // Unknown effect rejected.
            let bad_effect = serde_json::json!({
                "version": 1,
                "effect": "unknown-effect",
                "metadata_sha256": contracts::METADATA_SHA256,
                "fingerprint": "abc",
            })
            .to_string();
            assert!(parse_context_effect(&bad_effect).is_err());
        });
    }

    #[test]
    fn borrowed_copy_plan_prepares_all_four_reviewed_contracts_and_rejects_tampering() {
        Python::initialize();
        Python::attach(|_| {
            for kind in [
                dynwinrt::com::borrowed::CopyKind::AudioRender,
                dynwinrt::com::borrowed::CopyKind::AudioCapture,
                dynwinrt::com::borrowed::CopyKind::BitmapBgra8,
                dynwinrt::com::borrowed::CopyKind::MediaBuffer,
            ] {
                let json = serde_json::to_string(&BorrowedCopyContract::expected(kind)).unwrap();
                let _plan = DynComBorrowedCopyPlan::prepare(&json).unwrap();
                let tampered = json.replace("\"version\":2", "\"version\":1");
                assert!(DynComBorrowedCopyPlan::prepare(&tampered).is_err());
            }
        });
    }

    #[test]
    fn live_wic_bitmap_borrowed_copy_works_on_per_thread_sta() {
        use windows::Win32::{
            Graphics::Imaging::{
                CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
            },
            System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        };

        std::thread::spawn(|| {
            Python::initialize();
            let _apt =
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::SingleThreaded)
                    .unwrap();
            let factory: IWICImagingFactory =
                unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
                    .unwrap();
            // 3x2 BGRA8 bitmap with distinct byte values per pixel.
            let pixels: Vec<u8> = (0u8..24u8).collect();
            let bitmap = unsafe {
                factory.CreateBitmapFromMemory(3, 2, &GUID_WICPixelFormat32bppBGRA, 12, &pixels)
            }
            .unwrap()
            .cast::<IUnknown>()
            .unwrap();

            let descriptor = serde_json::to_string(&BorrowedCopyContract::expected(
                dynwinrt::com::borrowed::CopyKind::BitmapBgra8,
            ))
            .unwrap();

            Python::attach(|py| {
                let plan = DynComBorrowedCopyPlan::prepare(&descriptor).unwrap();
                let com_bitmap =
                    Py::new(py, DynComValue::from_com_object(bitmap).unwrap()).unwrap();
                // Copy sub-rectangle x=1, y=0, width=2, height=2 -> rows [4..12] and [16..24].
                let x = 1i32.into_pyobject(py).unwrap().into_any();
                let y = 0i32.into_pyobject(py).unwrap().into_any();
                let w = 2i32.into_pyobject(py).unwrap().into_any();
                let h = 2i32.into_pyobject(py).unwrap().into_any();
                let copy = plan
                    .read_locked_bgra8_copy(py, com_bitmap.bind(py), &x, &y, &w, &h)
                    .unwrap();
                assert_eq!(copy.width, 2);
                assert_eq!(copy.height, 2);
                assert_eq!(copy.stride, 8);
                let mut expected = Vec::new();
                expected.extend_from_slice(&pixels[4..12]);
                expected.extend_from_slice(&pixels[16..24]);
                assert_eq!(copy.data, expected);
                com_bitmap
                    .bind(py)
                    .get()
                    .inner
                    .release_detached(py)
                    .unwrap();
            });
            drop(factory);
        })
        .join()
        .unwrap();
    }

    #[cfg(feature = "test-hooks")]
    #[test]
    fn audio_fixture_provenance_exact_frames_and_poison_propagate_across_aliases() {
        std::thread::spawn(|| {
            Python::initialize();
            let _apt =
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::SingleThreaded)
                    .unwrap();
            Python::attach(|py| {
                let fixture = DynComBorrowedCopyTestFixture::new();
                let client = Py::new(py, fixture.object("client").unwrap()).unwrap();
                let render_alias = Py::new(py, fixture.object("render").unwrap()).unwrap();

                let init_desc = _test_com_effect_descriptor("audio-initialize").unwrap();
                let svc_desc = _test_com_effect_descriptor("audio-get-service").unwrap();
                let render_desc = _test_com_borrowed_descriptor("audio-render").unwrap();

                let audio_client_iid = dynwinrt::com::borrowed::AUDIO_CLIENT;
                let render_iid = dynwinrt::com::borrowed::AUDIO_RENDER;
                let iface = dynwinrt::com::register_interface(
                    &TABLE,
                    "IAudioClient",
                    audio_client_iid,
                    dynwinrt::com::InterfaceBase::IUnknown,
                )
                .add_method_at(
                    3,
                    "Initialize",
                    dynwinrt::com::MethodSignature::new(&TABLE)
                        .add_in(dynwinrt::com::Type::winrt(TABLE.i32_type()))
                        .add_in(dynwinrt::com::Type::winrt(TABLE.u32_type()))
                        .add_in(dynwinrt::com::Type::winrt(TABLE.i64_type()))
                        .add_in(dynwinrt::com::Type::winrt(TABLE.i64_type()))
                        .add_in(dynwinrt::com::Type::audio_format())
                        .add_nullable_in(dynwinrt::com::Type::pointer())
                        .with_context_effect(parse_context_effect(&init_desc).unwrap()),
                )
                .unwrap()
                .add_method_at(
                    14,
                    "GetService",
                    dynwinrt::com::MethodSignature::new(&TABLE)
                        .add_in(dynwinrt::com::Type::pointer())
                        .add_out(dynwinrt::com::Type::owned_com_pointer())
                        .with_context_effect(parse_context_effect(&svc_desc).unwrap()),
                )
                .unwrap();

                let init_handle = iface.method(3).unwrap();
                let svc_handle = iface.method(14).unwrap();
                let format = dynwinrt::com::AudioFormatValue::pcm(2, 48_000, 16).unwrap();

                // Initialize + GetService via managed invoke
                let (raw_client, pin_client, slot_client) = client
                    .bind(py)
                    .get()
                    .pin_receiver_with_context("test")
                    .unwrap();
                let render_val = detach_native(
                    py,
                    NativeSend((
                        init_handle,
                        svc_handle,
                        RawComPtr(raw_client),
                        pin_client,
                        slot_client,
                        format,
                    )),
                    move |NativeSend((init_m, svc_m, raw_c, pin_c, slot_c, fmt))| {
                        let view = borrowed_view(&raw_c).unwrap();
                        let ctx = slot_c.get_or_create_identity_off_gil(view).unwrap();
                        let init_args = [
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I32(0)),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::U32(0)),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I64(10_000)),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::I64(0)),
                            dynwinrt::com::Value::AudioFormat(fmt),
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                                std::ptr::null_mut(),
                            )),
                        ];
                        unsafe {
                            dynwinrt::com::borrowed::invoke_managed(&init_m, &ctx, view, &init_args)
                        }
                        .unwrap();
                        let mut iid = render_iid;
                        let svc_args = [dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(
                            (&mut iid as *mut windows::core::GUID).cast(),
                        ))];
                        let out = unsafe {
                            dynwinrt::com::borrowed::invoke_managed(&svc_m, &ctx, view, &svc_args)
                        }
                        .unwrap();
                        let raw_svc = match out.values[0].0 {
                            dynwinrt::com::Value::WinRt(dynwinrt::WinRTValue::RawPtr(p)) => p,
                            _ => panic!("expected RawPtr"),
                        };
                        let svc_unk = unsafe { IUnknown::from_raw(raw_svc) };
                        let svc_slot =
                            OwnedContextSlot::for_object_off_gil(&svc_unk, ComOwner::current());
                        svc_slot
                            .retain_identity_off_gil(out.output_context.unwrap())
                            .unwrap();
                        drop(ctx);
                        drop(pin_c);
                        drop(slot_c);
                        NativeSend((svc_unk, svc_slot))
                    },
                );
                let (svc_unk, svc_slot) = render_val.0;
                let render = Py::new(
                    py,
                    DynComValue::from_com_object_with_slot(svc_unk, svc_slot).unwrap(),
                )
                .unwrap();

                // Release original client, render, and fixture strong owners:
                // pre-existing `render_alias` MUST still retain provenance & keep client alive!
                client.bind(py).get().inner.release_detached(py).unwrap();
                render.bind(py).get().inner.release_detached(py).unwrap();
                fixture.release_owners();
                assert!(
                    !fixture.events().iter().any(|e| e == "drop.client"),
                    "client must stay alive while render alias lives"
                );

                let plan = DynComBorrowedCopyPlan::prepare(&render_desc).unwrap();
                let payload = PyBytes::new(py, &[1, 2, 3, 4, 5, 6, 7, 8]);
                // Explicit mismatched frames fails closed before acquire.
                let bad_frames = 1u32.into_pyobject(py).unwrap().into_any();
                assert!(
                    plan.write_frames_copy(
                        py,
                        render_alias.bind(py),
                        payload.as_any(),
                        Some(&bad_frames)
                    )
                    .is_err()
                );
                // Matching explicit frames succeeds.
                let good_frames = 2u32.into_pyobject(py).unwrap().into_any();
                plan.write_frames_copy(
                    py,
                    render_alias.bind(py),
                    payload.as_any(),
                    Some(&good_frames),
                )
                .unwrap();
                assert_eq!(
                    &fixture.bytes(py).as_bytes()[..8],
                    &[1, 2, 3, 4, 5, 6, 7, 8]
                );

                // Poison on release failure propagates immediately.
                let fail_hr = 0x80004005u32.into_pyobject(py).unwrap().into_any();
                fixture.configure("renderReleaseHr", &fail_hr).unwrap();
                assert!(
                    plan.write_frames_copy(py, render_alias.bind(py), payload.as_any(), None)
                        .is_err()
                );
                assert!(
                    plan.write_frames_copy(py, render_alias.bind(py), payload.as_any(), None)
                        .is_err()
                );

                render_alias
                    .bind(py)
                    .get()
                    .inner
                    .release_detached(py)
                    .unwrap();
                assert!(fixture.events().iter().any(|e| e == "drop.client"));
            });
        })
        .join()
        .unwrap();
    }

    #[cfg(feature = "test-hooks")]
    #[test]
    fn ensure_slots_idle_py_reports_poison_without_touching_com_error_info() {
        std::thread::spawn(|| {
            Python::initialize();
            let _apt =
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::SingleThreaded)
                    .unwrap();
            Python::attach(|py| {
                let fixture = DynComBorrowedCopyTestFixture::new();
                let media = Py::new(py, fixture.object("media").unwrap()).unwrap();
                let media_desc = _test_com_borrowed_descriptor("media-buffer").unwrap();
                let plan = DynComBorrowedCopyPlan::prepare(&media_desc).unwrap();

                let fail_hr = 0x80004005u32.into_pyobject(py).unwrap().into_any();
                fixture.configure("mediaUnlockHr", &fail_hr).unwrap();
                assert!(plan.read_copy(py, media.bind(py)).is_err());

                // Clear any existing thread-local COM IErrorInfo before calling ensure_slots_idle_py.
                let _ = dynwinrt::com::get_error_info();
                let (_raw, pin, slot) = media
                    .bind(py)
                    .get()
                    .pin_receiver_with_context("test")
                    .unwrap();
                let err = ensure_slots_idle_py(&[slot]).unwrap_err();
                assert!(err.is_instance_of::<PyOSError>(py));
                assert!(err.to_string().contains("poisoned"));
                // Pure-Rust status check must NOT call RoOriginateErrorW / SetErrorInfo.
                assert!(
                    dynwinrt::com::get_error_info().unwrap().is_none(),
                    "ensure_slots_idle_py must not populate COM IErrorInfo"
                );
                detach_native(py, pin, drop);
                media.bind(py).get().inner.release_detached(py).unwrap();
            });
        })
        .join()
        .unwrap();
    }

    #[cfg(feature = "test-hooks")]
    #[test]
    fn agile_winrt_value_foreign_clone_preserves_poisoned_com_context() {
        std::thread::spawn(|| {
            Python::initialize();
            let _apt =
                dynwinrt::com::enter_com_apartment(dynwinrt::com::ApartmentType::SingleThreaded)
                    .unwrap();
            Python::attach(|py| {
                let fixture = DynComBorrowedCopyTestFixture::new();
                let agile = Py::new(py, fixture.object("agile-media").unwrap()).unwrap();
                let winrt_val = agile.bind(py).get().to_winrt_value_impl(py).unwrap();

                // Clone DynWinRTValue on a foreign thread — must NOT drop RetainedComContextSlot!
                let winrt_for_worker = winrt_val.clone_ref(py);
                let cloned_on_worker: Py<crate::runtime::DynWinRTValue> = py.detach(move || {
                    std::thread::spawn(move || {
                        Python::attach(|py| {
                            let cloned = winrt_for_worker.bind(py).get().clone();
                            Py::new(py, cloned).unwrap()
                        })
                    })
                    .join()
                    .unwrap()
                });

                // Poison the agile media object on the owner thread and release original handles.
                let media_desc = _test_com_borrowed_descriptor("media-buffer").unwrap();
                let plan = DynComBorrowedCopyPlan::prepare(&media_desc).unwrap();
                let fail_hr = 0x80004005u32.into_pyobject(py).unwrap().into_any();
                fixture.configure("mediaUnlockHr", &fail_hr).unwrap();
                assert!(plan.read_copy(py, agile.bind(py)).is_err());

                agile.bind(py).get().inner.release_detached(py).unwrap();
                winrt_val.bind(py).call_method0("release").unwrap();
                assert!(!fixture.events().iter().any(|e| e == "drop.agile-media"));

                // The foreign-thread clone MUST still retain its poisoned context slot!
                let err = match cloned_on_worker
                    .bind(py)
                    .get()
                    .extract_com_iunknown_with_context(py, "test_foreign_clone")
                {
                    Err(err) => err,
                    Ok(_) => panic!("expected poisoned error from foreign-thread clone"),
                };
                assert!(err.is_instance_of::<PyOSError>(py));
                assert!(err.to_string().contains("poisoned"), "{err}");

                // Dropping the final clone on a foreign thread must route OwnedContextSlot
                // cleanly back through ForeignComDropQueue without panicking or leaking.
                py.detach(move || {
                    std::thread::spawn(move || {
                        Python::attach(|py| {
                            cloned_on_worker.bind(py).call_method0("release").unwrap();
                            drop(cloned_on_worker);
                        });
                    })
                    .join()
                    .unwrap();
                });
                crate::com_value::drain_foreign_com_drops(Some(py));
                assert!(fixture.events().iter().any(|e| e == "drop.agile-media"));
            });
        })
        .join()
        .unwrap();
    }
}
