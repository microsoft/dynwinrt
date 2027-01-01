// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Rust-side CPython weakref tracking for COM apartments, `ProjectedLifetimeScope`,
//! and thread-local projected wrapper identity caches.
//!
//! Replaces hot-path Python `WeakValueDictionary` callbacks (`_dynwinrt_track_native`,
//! `_projected_wrapper_caches`, `scope._native_refs`) with CPython C-API weakrefs
//! (`PyWeakref_NewRef` / `PyWeakref_GetRef`) using bounded amortized O(1) dead-ref
//! compaction, zero reference cycles, strict LIFO teardown order, and zero locks
//! or borrows held across `Py_DECREF`, Python callbacks, or COM `Release`.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, ThreadId};

#[cfg(not(Py_3_13))]
use pyo3::exceptions::PyAttributeError;
use pyo3::exceptions::{PyKeyError, PyRuntimeError, PyTypeError};
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyList, PyString, PyTuple, PyType};
use pyo3::{ffi, intern, prelude::*};

use crate::runtime::{
    _dynwinrt_next_scope_serial, ACTIVE_PROJECTED_SCOPES, DynWinRTArray, DynWinRTStruct,
    DynWinRTValue, DynWinRtElementFactory, interpreter_shutting_down,
    total_managed_apartment_depth,
};

const INITIAL_COMPACT_THRESHOLD: usize = 64;

const SCOPE_THREAD_MISMATCH_PREFIX: &str = "a projection lifetime scope from a different thread. Worker threads must use their own \
     `with projected_lifetime_scope():` (and `RoApartment(...)` when using an explicit apartment).";

static ACTIVE_SCOPE_CVAR: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static OBJECT_NEW: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

pub(crate) fn init_tracking_handles(module: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = module.py();
    ACTIVE_SCOPE_CVAR.get_or_try_init(py, || {
        let scope = module.getattr("_active_projected_lifetime_scope")?;
        // PyContextVar_Get isn't in the Limited API. Cache the bound getter,
        // not its result: scopes are local to the current execution context.
        #[cfg(Py_LIMITED_API)]
        let scope = scope.getattr("get")?;
        Ok::<Py<PyAny>, PyErr>(scope.unbind())
    })?;
    OBJECT_NEW.get_or_try_init(py, || {
        let builtins = py.import("builtins")?;
        let object_type = builtins.getattr("object")?;
        Ok::<Py<PyAny>, PyErr>(object_type.getattr("__new__")?.unbind())
    })?;
    Ok(())
}

// ======================================================================
// CPython weakref C-API helpers (CPython 3.11–3.15 + free-threaded 3.14t/3.15t)
// ======================================================================

#[inline]
fn create_weakref(py: Python<'_>, obj: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    // Safety: `obj` is an attached valid PyObject; passing NULL callback creates
    // a lightweight weakref with zero Python GC callback overhead.
    let raw = unsafe { ffi::PyWeakref_NewRef(obj.as_ptr(), ptr::null_mut()) };
    if raw.is_null() {
        return Err(PyErr::fetch(py));
    }
    Ok(unsafe { Bound::from_owned_ptr(py, raw) }.unbind())
}

#[cfg(Py_3_14)]
include!(concat!(env!("OUT_DIR"), "/weakref.rs"));

// A temporary strong reference could run the referent's finalizer on the
// observing thread if another thread releases the last owner concurrently.
#[cfg(Py_3_14)]
fn weakref_is_live(py: Python<'_>, weakref: &Py<PyAny>) -> PyResult<bool> {
    // Safety: the registry owns a PyWeakref_NewRef result for the entire call.
    match unsafe { PyWeakref_IsDead(weakref.as_ptr()) } {
        -1 => Err(PyErr::fetch(py)),
        status => Ok(status == 0),
    }
}

#[cfg(all(not(Py_3_14), not(Py_GIL_DISABLED)))]
fn weakref_is_live(py: Python<'_>, weakref: &Py<PyAny>) -> PyResult<bool> {
    // Safety: the GIL protects the borrowed pointer, which never escapes.
    #[allow(deprecated)] // PyWeakref_GetRef would promote the referent.
    let borrowed = unsafe { ffi::PyWeakref_GetObject(weakref.as_ptr()) };
    if borrowed.is_null() {
        return Err(PyErr::fetch(py));
    }
    Ok(borrowed != unsafe { ffi::Py_None() })
}

#[cfg(all(not(Py_3_14), Py_GIL_DISABLED))]
fn weakref_is_live(_py: Python<'_>, _weakref: &Py<PyAny>) -> PyResult<bool> {
    Err(PyRuntimeError::new_err(
        "Non-promoting weakref diagnostics require free-threaded CPython 3.14 or newer",
    ))
}

#[inline]
fn upgrade_weakref<'py>(
    py: Python<'py>,
    weakref: &Py<PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    #[cfg(Py_3_13)]
    {
        let mut out: *mut ffi::PyObject = ptr::null_mut();
        // Safety: `PyWeakref_GetRef` returns a new strong reference atomically
        // (safe under free-threaded 3.14t/3.15t).
        let rc = unsafe { ffi::PyWeakref_GetRef(weakref.as_ptr(), &mut out) };
        if rc < 0 {
            return Err(PyErr::fetch(py));
        }
        if rc == 0 || out.is_null() {
            return Ok(None);
        }
        Ok(Some(unsafe { Bound::from_owned_ptr(py, out) }))
    }
    #[cfg(not(Py_3_13))]
    {
        // Safety: these builds (including cp311-abi3) hold the GIL while attached.
        let borrowed = unsafe { ffi::PyWeakref_GetObject(weakref.as_ptr()) };
        if borrowed.is_null() {
            return Err(PyErr::fetch(py));
        }
        if borrowed == unsafe { ffi::Py_None() } {
            return Ok(None);
        }
        unsafe { ffi::Py_INCREF(borrowed) };
        Ok(Some(unsafe { Bound::from_owned_ptr(py, borrowed) }))
    }
}

#[inline]
fn get_optional_attr<'py>(
    py: Python<'py>,
    obj: &Bound<'py, PyAny>,
    name: &Bound<'py, PyString>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    #[cfg(Py_3_13)]
    {
        let mut out: *mut ffi::PyObject = ptr::null_mut();
        let rc = unsafe { ffi::PyObject_GetOptionalAttr(obj.as_ptr(), name.as_ptr(), &mut out) };
        if rc < 0 {
            return Err(PyErr::fetch(py));
        }
        if rc == 0 || out.is_null() {
            return Ok(None);
        }
        Ok(Some(unsafe { Bound::from_owned_ptr(py, out) }))
    }
    #[cfg(not(Py_3_13))]
    {
        match obj.getattr(name) {
            Ok(value) => Ok(Some(value)),
            Err(err) if err.is_instance_of::<PyAttributeError>(py) => Ok(None),
            Err(err) => Err(err),
        }
    }
}

#[inline]
fn get_active_scope<'py>(py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
    let Some(cvar) = ACTIVE_SCOPE_CVAR.get(py) else {
        return Ok(None);
    };
    #[cfg(Py_LIMITED_API)]
    let scope = cvar.bind(py).call0()?;
    #[cfg(not(Py_LIMITED_API))]
    let scope = {
        let mut raw = ptr::null_mut();
        // Safety: `cvar` is a `contextvars.ContextVar` initialized in `init_tracking_handles`.
        if unsafe { ffi::PyContextVar_Get(cvar.as_ptr(), ptr::null_mut(), &mut raw) } < 0 {
            return Err(PyErr::fetch(py));
        }
        let Some(scope) = (unsafe { Bound::from_owned_ptr_or_opt(py, raw) }) else {
            return Ok(None);
        };
        scope
    };
    Ok((!scope.is_none()).then_some(scope))
}

// ======================================================================
// WeakTableInner — O(1) indexed, insertion-ordered weakref table
// ======================================================================

struct WeakEntry {
    key: usize,
    weakref: Py<PyAny>,
}

/// Insertion-ordered weakref registry backed by append-only tombstone slots and
/// a `key -> slot` index.
///
/// Matches Python `WeakValueDictionary` semantics:
/// - Re-registering an existing live key (`A, B, A`) updates its slot in place,
///   preserving `[A, B]` order so LIFO teardown releases `B` then `A`.
/// - Reusing a key whose previous weakref is already dead tombstones the dead
///   slot and appends at the end.
/// - Lookup, pop, and per-item drain removal are O(1); full drain and compaction
///   are O(N).
struct WeakTableInner {
    entries: Vec<Option<WeakEntry>>,
    key_to_slot: HashMap<usize, usize>,
    occupied: usize,
    compact_threshold: usize,
}

enum InsertPrep {
    Done {
        displaced: Option<Py<PyAny>>,
        needs_compact: bool,
    },
    CheckExisting {
        existing_wref: Py<PyAny>,
        new_wref: Py<PyAny>,
    },
}

impl WeakTableInner {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            key_to_slot: HashMap::new(),
            occupied: 0,
            compact_threshold: INITIAL_COMPACT_THRESHOLD,
        }
    }

    #[inline]
    fn needs_compact(&self) -> bool {
        self.occupied >= self.compact_threshold
            || (self.entries.len() >= INITIAL_COMPACT_THRESHOLD
                && self.occupied.saturating_mul(2) <= self.entries.len())
    }

    fn append_new(&mut self, key: usize, weakref: Py<PyAny>) -> bool {
        let slot = self.entries.len();
        self.entries.push(Some(WeakEntry { key, weakref }));
        self.key_to_slot.insert(key, slot);
        self.occupied += 1;
        self.needs_compact()
    }

    fn prepare_insert(&mut self, py: Python<'_>, key: usize, new_wref: Py<PyAny>) -> InsertPrep {
        if let Some(&slot) = self.key_to_slot.get(&key)
            && let Some(existing) = self.entries[slot].as_ref()
        {
            // CPython interns callback-less `PyWeakref_NewRef(obj, NULL)`, so
            // re-registering the same live object hits this O(1) pointer match
            // and keeps its original slot position (`A, B, A` -> `[A, B]`).
            if existing.weakref.as_ptr() == new_wref.as_ptr() {
                return InsertPrep::Done {
                    displaced: Some(new_wref),
                    needs_compact: false,
                };
            }
            return InsertPrep::CheckExisting {
                existing_wref: existing.weakref.clone_ref(py),
                new_wref,
            };
        }
        let needs_compact = self.append_new(key, new_wref);
        InsertPrep::Done {
            displaced: None,
            needs_compact,
        }
    }

    fn finish_insert_after_probe(
        &mut self,
        key: usize,
        existing_wref_ptr: *mut ffi::PyObject,
        existing_alive: bool,
        new_wref: Py<PyAny>,
    ) -> (Option<Py<PyAny>>, bool) {
        if let Some(&slot) = self.key_to_slot.get(&key) {
            let same_existing = self.entries[slot]
                .as_ref()
                .is_some_and(|e| e.weakref.as_ptr() == existing_wref_ptr);
            if same_existing && !existing_alive {
                // Dead previous referent (e.g., GC'd address reused): tombstone
                // old slot and append at the tail to match WeakValueDictionary.
                let displaced = self.entries[slot].take().map(|e| e.weakref);
                self.key_to_slot.remove(&key);
                self.occupied -= 1;
                let needs_compact = self.append_new(key, new_wref);
                return (displaced, needs_compact);
            }
            // Existing entry is still live (or was concurrently replaced): update in place.
            let displaced = self.entries[slot]
                .replace(WeakEntry {
                    key,
                    weakref: new_wref,
                })
                .map(|e| e.weakref);
            return (displaced, self.needs_compact());
        }
        let needs_compact = self.append_new(key, new_wref);
        (None, needs_compact)
    }

    fn get_wref(&self, py: Python<'_>, key: usize) -> Option<Py<PyAny>> {
        let &slot = self.key_to_slot.get(&key)?;
        self.entries[slot].as_ref().map(|e| e.weakref.clone_ref(py))
    }

    fn remove_by_key(&mut self, key: usize) -> Option<Py<PyAny>> {
        let slot = self.key_to_slot.remove(&key)?;
        let entry = self.entries[slot].take()?;
        self.occupied -= 1;
        Some(entry.weakref)
    }

    /// O(1) removal verifying that `key` still points to the exact `wref_ptr`
    /// that was drained, so a reentrantly re-inserted newer object at the same
    /// key is never accidentally removed.
    fn remove_if_matching(&mut self, key: usize, wref_ptr: usize) -> Option<Py<PyAny>> {
        let &slot = self.key_to_slot.get(&key)?;
        let matches = self.entries[slot]
            .as_ref()
            .is_some_and(|e| e.weakref.as_ptr() as usize == wref_ptr);
        if !matches {
            return None;
        }
        self.key_to_slot.remove(&key);
        let entry = self.entries[slot].take()?;
        self.occupied -= 1;
        Some(entry.weakref)
    }

    fn take_all_entries(&mut self) -> Vec<WeakEntry> {
        let old = std::mem::take(&mut self.entries);
        self.key_to_slot.clear();
        self.occupied = 0;
        old.into_iter().flatten().collect()
    }

    /// Merge `kept` (earlier order) ahead of any entries reentrantly added to
    /// `self` while unlocked, rebuilding `entries` and `key_to_slot` in O(N).
    fn merge_compacted(&mut self, kept: Vec<WeakEntry>) -> Vec<Py<PyAny>> {
        let reentrant = self.take_all_entries();
        let mut displaced = Vec::new();
        self.entries.reserve(kept.len() + reentrant.len());
        self.key_to_slot.reserve(kept.len() + reentrant.len());
        for entry in kept.into_iter().chain(reentrant) {
            if let Some(&slot) = self.key_to_slot.get(&entry.key) {
                if let Some(old) = self.entries[slot].replace(entry) {
                    displaced.push(old.weakref);
                }
            } else {
                let slot = self.entries.len();
                self.key_to_slot.insert(entry.key, slot);
                self.entries.push(Some(entry));
                self.occupied += 1;
            }
        }
        self.compact_threshold = (self.occupied.saturating_mul(2)).max(INITIAL_COMPACT_THRESHOLD);
        displaced
    }

    fn snapshot_raw(&self, py: Python<'_>) -> Vec<(usize, Py<PyAny>)> {
        let mut out = Vec::with_capacity(self.occupied);
        for entry in self.entries.iter().flatten() {
            out.push((entry.key, entry.weakref.clone_ref(py)));
        }
        out
    }
}

impl Drop for WeakTableInner {
    fn drop(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        if interpreter_shutting_down() {
            let entries = std::mem::take(&mut self.entries);
            self.key_to_slot.clear();
            self.occupied = 0;
            for entry in entries.into_iter().flatten() {
                std::mem::forget(entry.weakref);
            }
        }
    }
}

/// Filter a taken `Vec<WeakEntry>` outside any borrow/lock, returning only entries
/// whose weakref is currently alive. On error, returns `(kept_plus_remaining, err)`
/// so callers never lose tracked entries.
fn filter_live_entries(
    py: Python<'_>,
    entries: Vec<WeakEntry>,
) -> Result<Vec<WeakEntry>, (Vec<WeakEntry>, PyErr)> {
    let mut kept = Vec::with_capacity(entries.len());
    let mut iter = entries.into_iter();
    while let Some(entry) = iter.next() {
        match upgrade_weakref(py, &entry.weakref) {
            Ok(Some(strong)) => {
                drop(strong);
                kept.push(entry);
            }
            Ok(None) => {}
            Err(err) => {
                kept.push(entry);
                kept.extend(iter);
                return Err((kept, err));
            }
        }
    }
    Ok(kept)
}

/// Upgrade a cloned snapshot of `(key, weakref)` outside any borrow/lock into
/// live `(key, wref_ptr, strong_obj)` entries in exact insertion order, along
/// with any dead `(key, wref_ptr)` pairs discovered.
fn upgrade_live_snapshot(
    py: Python<'_>,
    snapshot: Vec<(usize, Py<PyAny>)>,
) -> PyResult<(Vec<(usize, usize, Py<PyAny>)>, Vec<(usize, usize)>)> {
    let mut live: Vec<(usize, usize, Py<PyAny>)> = Vec::with_capacity(snapshot.len());
    let mut dead: Vec<(usize, usize)> = Vec::new();
    for (key, wref) in snapshot {
        let wref_ptr = wref.as_ptr() as usize;
        if let Some(strong) = upgrade_weakref(py, &wref)? {
            live.push((key, wref_ptr, strong.unbind()));
        } else {
            dead.push((key, wref_ptr));
        }
    }
    Ok((live, dead))
}

// ======================================================================
// Thread-local COM apartment native registry
// ======================================================================

thread_local! {
    static APARTMENT_NATIVE_REGISTRY: RefCell<WeakTableInner> =
        RefCell::new(WeakTableInner::new());
    // One counter per participating thread, shared with its scopes so even a
    // scope abandoned and finalized on another thread debits the right owner.
    static THREAD_SCOPES: OnceCell<Arc<AtomicUsize>> = const { OnceCell::new() };
}

pub(crate) fn active_projected_scopes() -> usize {
    THREAD_SCOPES
        .try_with(|slot| slot.get().map_or(0, |count| count.load(Ordering::Relaxed)))
        .unwrap_or(0)
}

pub(crate) fn apartment_tracked_objects(py: Python<'_>) -> PyResult<usize> {
    // The liveness probe neither runs Python callbacks nor prunes dead entries.
    APARTMENT_NATIVE_REGISTRY
        .try_with(|cell| {
            let table = cell
                .try_borrow()
                .map_err(|_| PyRuntimeError::new_err("Apartment registry is being modified"))?;
            let mut count = 0;
            for entry in table.entries.iter().flatten() {
                if weakref_is_live(py, &entry.weakref)? {
                    count += 1;
                }
            }
            Ok(count)
        })
        .unwrap_or(Ok(0))
}

fn apartment_compact_if_needed(py: Python<'_>, force: bool) -> PyResult<()> {
    let taken = APARTMENT_NATIVE_REGISTRY
        .try_with(|cell| {
            let mut inner = cell.borrow_mut();
            if inner.entries.is_empty() || (!force && !inner.needs_compact()) {
                return None;
            }
            Some(inner.take_all_entries())
        })
        .unwrap_or(None);

    let Some(old) = taken else {
        return Ok(());
    };
    let (kept, result) = match filter_live_entries(py, old) {
        Ok(kept) => (kept, Ok(())),
        Err((restored, err)) => (restored, Err(err)),
    };
    let mut displaced = Vec::new();
    let _ = APARTMENT_NATIVE_REGISTRY.try_with(|cell| {
        displaced = cell.borrow_mut().merge_compacted(kept);
    });
    drop(displaced);
    result
}

pub(crate) fn track_apartment_native(py: Python<'_>, obj: &Bound<'_, PyAny>) -> PyResult<()> {
    let key = obj.as_ptr() as usize;
    apartment_insert_key(py, key, obj)
}

fn apartment_insert_key(py: Python<'_>, key: usize, obj: &Bound<'_, PyAny>) -> PyResult<()> {
    let weakref = create_weakref(py, obj)?;
    let prep = APARTMENT_NATIVE_REGISTRY
        .try_with(|cell| cell.borrow_mut().prepare_insert(py, key, weakref))
        .map_err(|_| {
            PyRuntimeError::new_err(
                "owner-thread apartment registry is unavailable during teardown",
            )
        })?;
    let needs_compact = match prep {
        InsertPrep::Done {
            displaced,
            needs_compact,
        } => {
            drop(displaced);
            needs_compact
        }
        InsertPrep::CheckExisting {
            existing_wref,
            new_wref,
        } => {
            let existing_ptr = existing_wref.as_ptr();
            let existing_alive = upgrade_weakref(py, &existing_wref)?.is_some();
            drop(existing_wref);
            let (displaced, needs_compact) = APARTMENT_NATIVE_REGISTRY
                .try_with(|cell| {
                    cell.borrow_mut().finish_insert_after_probe(
                        key,
                        existing_ptr,
                        existing_alive,
                        new_wref,
                    )
                })
                .map_err(|_| {
                    PyRuntimeError::new_err(
                        "owner-thread apartment registry is unavailable during teardown",
                    )
                })?;
            drop(displaced);
            needs_compact
        }
    };
    if needs_compact {
        apartment_compact_if_needed(py, false)?;
    }
    Ok(())
}

fn apartment_remove_if_matching(key: usize, wref_ptr: usize) {
    let mut removed = None;
    let _ = APARTMENT_NATIVE_REGISTRY.try_with(|cell| {
        removed = cell.borrow_mut().remove_if_matching(key, wref_ptr);
    });
    drop(removed);
}

fn apartment_snapshot_live(py: Python<'_>) -> PyResult<Vec<(usize, usize, Py<PyAny>)>> {
    let raw_snapshot = APARTMENT_NATIVE_REGISTRY
        .try_with(|cell| cell.borrow().snapshot_raw(py))
        .unwrap_or_default();
    if raw_snapshot.is_empty() {
        return Ok(Vec::new());
    }
    let (live, dead) = upgrade_live_snapshot(py, raw_snapshot)?;
    if !dead.is_empty() {
        let mut removed = Vec::with_capacity(dead.len());
        let needs_compact = APARTMENT_NATIVE_REGISTRY
            .try_with(|cell| {
                let mut inner = cell.borrow_mut();
                for (k, wp) in dead {
                    if let Some(w) = inner.remove_if_matching(k, wp) {
                        removed.push(w);
                    }
                }
                inner.needs_compact() || (inner.occupied == 0 && !inner.entries.is_empty())
            })
            .unwrap_or(false);
        drop(removed);
        if needs_compact {
            apartment_compact_if_needed(py, true)?;
        }
    }
    Ok(live)
}

pub(crate) fn clear_current_thread_tracking_caches_for_atexit(_py: Python<'_>) {
    // `_py` is attached during `atexit`, so dropping taken weakrefs frees them
    // cleanly before `Py_FinalizeEx` tears down interpreter state.
    let apt_entries = APARTMENT_NATIVE_REGISTRY
        .try_with(|cell| cell.borrow_mut().take_all_entries())
        .unwrap_or_default();
    drop(apt_entries);

    let wrapper_entries = PROJECTED_WRAPPER_CACHE
        .try_with(|cell| std::mem::take(&mut cell.borrow_mut().entries))
        .unwrap_or_default();
    drop(wrapper_entries);
}

// ======================================================================
// Fast check & release helpers for tracked native objects
// ======================================================================

fn check_apartment_release_obj(py: Python<'_>, obj: &Bound<'_, PyAny>) -> PyResult<()> {
    if let Ok(val) = obj.cast::<DynWinRTValue>() {
        return val.get().check_apartment_release_fast(val);
    }
    if let Ok(arr) = obj.cast::<DynWinRTArray>() {
        return arr.get().ensure_no_active_buffer_exports();
    }
    if obj.is_instance_of::<DynWinRTStruct>() {
        return Ok(());
    }
    if let Some(check) = get_optional_attr(py, obj, intern!(py, "_check_apartment_release"))?
        && !check.is_none()
    {
        check.call0()?;
    }
    Ok(())
}

fn check_scope_release_obj(py: Python<'_>, obj: &Bound<'_, PyAny>) -> PyResult<()> {
    if let Ok(val) = obj.cast::<DynWinRTValue>() {
        return val.get().check_scope_release_fast(val);
    }
    if let Ok(arr) = obj.cast::<DynWinRTArray>() {
        return arr.get().ensure_no_active_buffer_exports();
    }
    if obj.is_instance_of::<DynWinRTStruct>() {
        return Ok(());
    }
    if let Some(check) = get_optional_attr(py, obj, intern!(py, "_check_scope_release"))?
        && !check.is_none()
    {
        check.call0()?;
        return Ok(());
    }
    if let Some(check) = get_optional_attr(py, obj, intern!(py, "_check_apartment_release"))?
        && !check.is_none()
    {
        check.call0()?;
    }
    Ok(())
}

fn release_apartment_owner_obj(py: Python<'_>, obj: &Bound<'_, PyAny>) -> PyResult<()> {
    if let Ok(val) = obj.cast::<DynWinRTValue>() {
        return val.get().release_fast();
    }
    if let Ok(arr) = obj.cast::<DynWinRTArray>() {
        return arr.get().release_fast();
    }
    if let Ok(st) = obj.cast::<DynWinRTStruct>() {
        return st.get().release_fast();
    }
    if let Ok(factory) = obj.cast::<DynWinRtElementFactory>() {
        return factory.get()._release_apartment_owner();
    }
    if let Some(release_owner) =
        get_optional_attr(py, obj, intern!(py, "_release_apartment_owner"))?
        && !release_owner.is_none()
    {
        release_owner.call0()?;
        return Ok(());
    }
    obj.call_method0(intern!(py, "release"))?;
    Ok(())
}

fn release_scoped_native_obj(py: Python<'_>, obj: &Bound<'_, PyAny>) -> PyResult<()> {
    if let Ok(val) = obj.cast::<DynWinRTValue>() {
        return val.get().release_fast();
    }
    if let Ok(arr) = obj.cast::<DynWinRTArray>() {
        return arr.get().release_fast();
    }
    if let Ok(st) = obj.cast::<DynWinRTStruct>() {
        return st.get().release_fast();
    }
    if let Some(release_owner) = get_optional_attr(py, obj, intern!(py, "_release_scope_owner"))?
        && !release_owner.is_none()
    {
        release_owner.call0()?;
        return Ok(());
    }
    release_apartment_owner_obj(py, obj)
}

#[pyfunction]
pub(crate) fn _dynwinrt_drain_apartment_owners_native(py: Python<'_>) -> PyResult<bool> {
    let mut drained_any = false;
    for _ in 0..1024 {
        let live = apartment_snapshot_live(py)?;
        if live.is_empty() {
            return Ok(drained_any);
        }
        drained_any = true;
        for (_, _, obj) in &live {
            check_apartment_release_obj(py, obj.bind(py))?;
        }
        for (key, wref_ptr, obj) in live.into_iter().rev() {
            release_apartment_owner_obj(py, obj.bind(py))?;
            apartment_remove_if_matching(key, wref_ptr);
        }
        apartment_compact_if_needed(py, false)?;
    }
    Err(PyRuntimeError::new_err(
        "COM apartment cleanup did not settle; retry on the owner thread.",
    ))
}

/// Mapping view over the current OS thread's Rust apartment weakref registry.
#[pyclass(frozen, name = "_ApartmentRegistryView")]
pub(crate) struct ApartmentRegistryView;

#[pymethods]
impl ApartmentRegistryView {
    fn __setitem__(&self, py: Python<'_>, key: usize, value: &Bound<'_, PyAny>) -> PyResult<()> {
        apartment_insert_key(py, key, value)
    }

    fn __getitem__(&self, py: Python<'_>, key: usize) -> PyResult<Py<PyAny>> {
        let candidate = APARTMENT_NATIVE_REGISTRY
            .try_with(|cell| cell.borrow().get_wref(py, key))
            .unwrap_or(None);
        if let Some(wref) = candidate {
            let wref_ptr = wref.as_ptr() as usize;
            if let Some(strong) = upgrade_weakref(py, &wref)? {
                return Ok(strong.unbind());
            }
            apartment_remove_if_matching(key, wref_ptr);
        }
        Err(PyKeyError::new_err(key))
    }

    fn __delitem__(&self, py: Python<'_>, key: usize) -> PyResult<()> {
        let removed = APARTMENT_NATIVE_REGISTRY
            .try_with(|cell| cell.borrow_mut().remove_by_key(key))
            .unwrap_or(None);
        if let Some(wref) = removed
            && let Some(strong) = upgrade_weakref(py, &wref)?
        {
            drop(strong);
            return Ok(());
        }
        Err(PyKeyError::new_err(key))
    }

    fn __contains__(&self, py: Python<'_>, key: usize) -> PyResult<bool> {
        let candidate = APARTMENT_NATIVE_REGISTRY
            .try_with(|cell| cell.borrow().get_wref(py, key))
            .unwrap_or(None);
        if let Some(wref) = candidate {
            let wref_ptr = wref.as_ptr() as usize;
            if let Some(strong) = upgrade_weakref(py, &wref)? {
                drop(strong);
                return Ok(true);
            }
            apartment_remove_if_matching(key, wref_ptr);
        }
        Ok(false)
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        Ok(apartment_snapshot_live(py)?.len())
    }

    fn __bool__(&self, py: Python<'_>) -> PyResult<bool> {
        Ok(!apartment_snapshot_live(py)?.is_empty())
    }

    #[pyo3(signature = (key, *args))]
    fn pop(&self, py: Python<'_>, key: usize, args: &Bound<'_, PyTuple>) -> PyResult<Py<PyAny>> {
        if args.len() > 1 {
            return Err(PyTypeError::new_err(format!(
                "pop expected at most 2 arguments, got {}",
                args.len() + 1
            )));
        }
        let default = if args.len() == 1 {
            Some(args.get_item(0)?.unbind())
        } else {
            None
        };
        let removed = APARTMENT_NATIVE_REGISTRY
            .try_with(|cell| cell.borrow_mut().remove_by_key(key))
            .unwrap_or(None);
        if let Some(wref) = removed
            && let Some(strong) = upgrade_weakref(py, &wref)?
        {
            return Ok(strong.unbind());
        }
        match default {
            Some(d) => Ok(d),
            None => Err(PyKeyError::new_err(key)),
        }
    }

    fn values<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let live = apartment_snapshot_live(py)?;
        PyList::new(py, live.into_iter().map(|(_, _, obj)| obj))
    }

    fn items<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let live = apartment_snapshot_live(py)?;
        PyList::new(py, live.into_iter().map(|(k, _, obj)| (k, obj)))
    }
}

#[pyfunction]
pub(crate) fn _dynwinrt_apartment_registry() -> ApartmentRegistryView {
    ApartmentRegistryView
}

// ======================================================================
// NativeWeakRegistry — Rust weakref table for ProjectedLifetimeScope._native_refs
// ======================================================================

#[pyclass(frozen, name = "_NativeWeakRegistry")]
pub(crate) struct NativeWeakRegistry {
    inner: Mutex<WeakTableInner>,
    scope_id: u64,
    owner_thread: OnceLock<(ThreadId, Arc<AtomicUsize>)>,
    active: AtomicBool,
    disposed: AtomicBool,
    projection_cache_token: AtomicU64,
}

impl NativeWeakRegistry {
    fn lock_inner(&self) -> std::sync::MutexGuard<'_, WeakTableInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn require_owner_thread(&self, operation: &str) -> PyResult<()> {
        if let Some((owner, _)) = self.owner_thread.get()
            && thread::current().id() != *owner
        {
            return Err(PyRuntimeError::new_err(format!(
                "Cannot {operation} {SCOPE_THREAD_MISMATCH_PREFIX}"
            )));
        }
        Ok(())
    }

    fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire) && !self.disposed.load(Ordering::Acquire)
    }

    fn projection_token(&self) -> u64 {
        let existing = self.projection_cache_token.load(Ordering::Acquire);
        if existing != 0 {
            return existing;
        }
        let fresh = _dynwinrt_next_scope_serial();
        match self.projection_cache_token.compare_exchange(
            0,
            fresh,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => fresh,
            Err(observed) => observed,
        }
    }

    fn compact_if_needed(&self, py: Python<'_>, force: bool) -> PyResult<()> {
        let taken = {
            let mut inner = self.lock_inner();
            if inner.entries.is_empty() || (!force && !inner.needs_compact()) {
                return Ok(());
            }
            inner.take_all_entries()
        };
        let (kept, result) = match filter_live_entries(py, taken) {
            Ok(kept) => (kept, Ok(())),
            Err((restored, err)) => (restored, Err(err)),
        };
        let displaced = self.lock_inner().merge_compacted(kept);
        drop(displaced);
        result
    }

    fn insert_key(&self, py: Python<'_>, key: usize, obj: &Bound<'_, PyAny>) -> PyResult<()> {
        let weakref = create_weakref(py, obj)?;
        let prep = self.lock_inner().prepare_insert(py, key, weakref);
        let needs_compact = match prep {
            InsertPrep::Done {
                displaced,
                needs_compact,
            } => {
                drop(displaced);
                needs_compact
            }
            InsertPrep::CheckExisting {
                existing_wref,
                new_wref,
            } => {
                let existing_ptr = existing_wref.as_ptr();
                let existing_alive = upgrade_weakref(py, &existing_wref)?.is_some();
                drop(existing_wref);
                let (displaced, needs_compact) = self.lock_inner().finish_insert_after_probe(
                    key,
                    existing_ptr,
                    existing_alive,
                    new_wref,
                );
                drop(displaced);
                needs_compact
            }
        };
        if needs_compact {
            self.compact_if_needed(py, false)?;
        }
        Ok(())
    }

    fn remove_key_silent(&self, key: usize) {
        let removed = self.lock_inner().remove_by_key(key);
        drop(removed);
    }

    fn remove_if_matching(&self, key: usize, wref_ptr: usize) {
        let removed = self.lock_inner().remove_if_matching(key, wref_ptr);
        drop(removed);
    }

    fn snapshot_live(&self, py: Python<'_>) -> PyResult<Vec<(usize, usize, Py<PyAny>)>> {
        let raw_snapshot = self.lock_inner().snapshot_raw(py);
        if raw_snapshot.is_empty() {
            return Ok(Vec::new());
        }
        let (live, dead) = upgrade_live_snapshot(py, raw_snapshot)?;
        if !dead.is_empty() {
            let mut removed = Vec::with_capacity(dead.len());
            let needs_compact = {
                let mut inner = self.lock_inner();
                for (k, wp) in dead {
                    if let Some(w) = inner.remove_if_matching(k, wp) {
                        removed.push(w);
                    }
                }
                inner.needs_compact() || (inner.occupied == 0 && !inner.entries.is_empty())
            };
            drop(removed);
            if needs_compact {
                self.compact_if_needed(py, true)?;
            }
        }
        Ok(live)
    }
}

impl Drop for NativeWeakRegistry {
    fn drop(&mut self) {
        self._set_inactive();
    }
}

#[pymethods]
impl NativeWeakRegistry {
    #[new]
    #[pyo3(signature = (scope_id=0))]
    fn new(scope_id: u64) -> Self {
        Self {
            inner: Mutex::new(WeakTableInner::new()),
            scope_id,
            owner_thread: OnceLock::new(),
            active: AtomicBool::new(false),
            disposed: AtomicBool::new(false),
            projection_cache_token: AtomicU64::new(0),
        }
    }

    fn _set_entered(&self) {
        let (_, count) = self.owner_thread.get_or_init(|| {
            let count = THREAD_SCOPES.with(|slot| Arc::clone(slot.get_or_init(Arc::default)));
            (thread::current().id(), count)
        });
        if !self.active.swap(true, Ordering::AcqRel) {
            count.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn _set_inactive(&self) {
        if self.active.swap(false, Ordering::AcqRel)
            && let Some((_, count)) = self.owner_thread.get()
        {
            count.fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn _set_disposed(&self) {
        self._set_inactive();
        self.disposed.store(true, Ordering::Release);
    }

    fn _get_projection_token(&self) -> u64 {
        self.projection_token()
    }

    fn _check_all_scope_release(&self, py: Python<'_>) -> PyResult<()> {
        let live = self.snapshot_live(py)?;
        for (_, _, obj) in &live {
            check_scope_release_obj(py, obj.bind(py))?;
        }
        Ok(())
    }

    fn _drain_scope_release(&self, py: Python<'_>) -> PyResult<()> {
        let live = self.snapshot_live(py)?;
        let mut first_error: Option<PyErr> = None;
        for (key, wref_ptr, obj) in live.into_iter().rev() {
            match release_scoped_native_obj(py, obj.bind(py)) {
                Ok(()) => self.remove_if_matching(key, wref_ptr),
                Err(err) => {
                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                }
            }
        }
        self.compact_if_needed(py, false)?;
        if let Some(err) = first_error {
            return Err(err);
        }
        Ok(())
    }

    fn __setitem__(&self, py: Python<'_>, key: usize, value: &Bound<'_, PyAny>) -> PyResult<()> {
        self.insert_key(py, key, value)
    }

    fn __getitem__(&self, py: Python<'_>, key: usize) -> PyResult<Py<PyAny>> {
        let candidate = self.lock_inner().get_wref(py, key);
        if let Some(wref) = candidate {
            let wref_ptr = wref.as_ptr() as usize;
            if let Some(strong) = upgrade_weakref(py, &wref)? {
                return Ok(strong.unbind());
            }
            self.remove_if_matching(key, wref_ptr);
        }
        Err(PyKeyError::new_err(key))
    }

    fn __delitem__(&self, py: Python<'_>, key: usize) -> PyResult<()> {
        let removed = self.lock_inner().remove_by_key(key);
        if let Some(wref) = removed
            && let Some(strong) = upgrade_weakref(py, &wref)?
        {
            drop(strong);
            return Ok(());
        }
        Err(PyKeyError::new_err(key))
    }

    fn __contains__(&self, py: Python<'_>, key: usize) -> PyResult<bool> {
        let candidate = self.lock_inner().get_wref(py, key);
        if let Some(wref) = candidate {
            let wref_ptr = wref.as_ptr() as usize;
            if let Some(strong) = upgrade_weakref(py, &wref)? {
                drop(strong);
                return Ok(true);
            }
            self.remove_if_matching(key, wref_ptr);
        }
        Ok(false)
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        Ok(self.snapshot_live(py)?.len())
    }

    fn __bool__(&self, py: Python<'_>) -> PyResult<bool> {
        Ok(!self.snapshot_live(py)?.is_empty())
    }

    #[pyo3(signature = (key, *args))]
    fn pop(&self, py: Python<'_>, key: usize, args: &Bound<'_, PyTuple>) -> PyResult<Py<PyAny>> {
        if args.len() > 1 {
            return Err(PyTypeError::new_err(format!(
                "pop expected at most 2 arguments, got {}",
                args.len() + 1
            )));
        }
        let default = if args.len() == 1 {
            Some(args.get_item(0)?.unbind())
        } else {
            None
        };
        let removed = self.lock_inner().remove_by_key(key);
        if let Some(wref) = removed
            && let Some(strong) = upgrade_weakref(py, &wref)?
        {
            return Ok(strong.unbind());
        }
        match default {
            Some(d) => Ok(d),
            None => Err(PyKeyError::new_err(key)),
        }
    }

    fn values<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let live = self.snapshot_live(py)?;
        PyList::new(py, live.into_iter().map(|(_, _, obj)| obj))
    }

    fn items<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let live = self.snapshot_live(py)?;
        PyList::new(py, live.into_iter().map(|(k, _, obj)| (k, obj)))
    }
}

// ======================================================================
// Fast Rust native-owner tracking entrypoints
// ======================================================================

/// Fused calls have no temporary factory to track before native side effects.
#[inline]
pub(crate) fn preflight_active_scope_owner(py: Python<'_>) -> PyResult<()> {
    if ACTIVE_PROJECTED_SCOPES.load(Ordering::Acquire) == 0 {
        return Ok(());
    }
    if let Some(scope) = get_active_scope(py)?
        && let Ok(refs) = scope.getattr(intern!(py, "_native_refs"))
        && let Ok(reg) = refs.cast::<NativeWeakRegistry>()
        && reg.get().is_active()
    {
        reg.get().require_owner_thread("track values in")?;
    }
    Ok(())
}

/// Hot-path tracking for freshly created `DynWinRTValue` instances (zero Python frames).
pub(crate) fn track_fresh_dynwinrt_value(
    py: Python<'_>,
    value: &Bound<'_, DynWinRTValue>,
    has_async_state: bool,
) -> PyResult<()> {
    let in_apartment = total_managed_apartment_depth() > 0;
    let has_scopes = ACTIVE_PROJECTED_SCOPES.load(Ordering::Acquire) > 0;
    if !in_apartment && !has_scopes {
        return Ok(());
    }
    let any = value.as_any();
    let key = any.as_ptr() as usize;
    if in_apartment {
        apartment_insert_key(py, key, any)?;
    }
    if has_scopes && let Some(scope) = get_active_scope(py)? {
        if let Ok(refs_attr) = scope.getattr(intern!(py, "_native_refs"))
            && let Ok(reg) = refs_attr.cast::<NativeWeakRegistry>()
        {
            let reg_ref = reg.get();
            if reg_ref.is_active() {
                reg_ref.require_owner_thread("track values in")?;
                reg_ref.insert_key(py, key, any)?;
                if has_async_state {
                    value.get().register_lifetime_scope_fast(reg_ref.scope_id);
                }
            }
        } else if scope.getattr(intern!(py, "_active"))?.is_truthy()?
            && !scope.getattr(intern!(py, "_disposed"))?.is_truthy()?
        {
            scope.call_method1(intern!(py, "track_native"), (any,))?;
        }
    }
    Ok(())
}

/// General Rust tracking for `DynWinRTArray`, `DynWinRTStruct`, `DynWinRtDelegate`,
/// `_DynWinRTAsync`, `DynWinRTImplementation`, and Python objects passed to `_dynwinrt_track_native`.
pub(crate) fn track_native_owner_bound(
    py: Python<'_>,
    obj: &Bound<'_, PyAny>,
    check_existing_registry: bool,
) -> PyResult<()> {
    let in_apartment = total_managed_apartment_depth() > 0;
    let has_scopes = ACTIVE_PROJECTED_SCOPES.load(Ordering::Acquire) > 0;
    if !in_apartment && !has_scopes {
        return Ok(());
    }
    let key = obj.as_ptr() as usize;
    if in_apartment {
        apartment_insert_key(py, key, obj)?;
    }
    if has_scopes && let Some(scope) = get_active_scope(py)? {
        if let Ok(refs_attr) = scope.getattr(intern!(py, "_native_refs"))
            && let Ok(reg) = refs_attr.cast::<NativeWeakRegistry>()
        {
            let reg_ref = reg.get();
            if reg_ref.is_active() {
                reg_ref.require_owner_thread("track values in")?;
                let already_promoted = if check_existing_registry {
                    scope
                        .getattr(intern!(py, "_registry"))?
                        .cast::<PyDict>()
                        .ok()
                        .is_some_and(|d| d.contains(key).unwrap_or(false))
                } else {
                    false
                };
                if !already_promoted {
                    reg_ref.insert_key(py, key, obj)?;
                }
                if let Ok(val) = obj.cast::<DynWinRTValue>() {
                    val.get().register_lifetime_scope_fast(reg_ref.scope_id);
                } else if !obj.is_instance_of::<DynWinRTArray>()
                    && !obj.is_instance_of::<DynWinRTStruct>()
                    && let Some(reg_fn) =
                        get_optional_attr(py, obj, intern!(py, "_register_lifetime_scope"))?
                    && !reg_fn.is_none()
                {
                    reg_fn.call1((reg_ref.scope_id,))?;
                }
            }
        } else if scope.getattr(intern!(py, "_active"))?.is_truthy()?
            && !scope.getattr(intern!(py, "_disposed"))?.is_truthy()?
        {
            scope.call_method1(intern!(py, "track_native"), (obj,))?;
        }
    }
    Ok(())
}

#[pyfunction]
pub(crate) fn _dynwinrt_track_native<'py>(
    py: Python<'py>,
    value: Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    track_native_owner_bound(py, &value, true)?;
    Ok(value)
}

#[pyfunction]
pub(crate) fn _dynwinrt_track_apartment_callback_copy<'py>(
    py: Python<'py>,
    value: Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    if total_managed_apartment_depth() > 0 {
        track_apartment_native(py, &value)?;
    }
    Ok(value)
}

// ======================================================================
// Thread-local projected wrapper identity cache + Rust fast projection
// ======================================================================

struct ProjectedCacheInner {
    entries: HashMap<(u64, usize, usize), Py<PyAny>>,
    compact_threshold: usize,
}

impl ProjectedCacheInner {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            compact_threshold: INITIAL_COMPACT_THRESHOLD,
        }
    }
}

impl Drop for ProjectedCacheInner {
    fn drop(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        if interpreter_shutting_down() {
            let entries = std::mem::take(&mut self.entries);
            for (_, wref) in entries {
                std::mem::forget(wref);
            }
        }
    }
}

thread_local! {
    static PROJECTED_WRAPPER_CACHE: RefCell<ProjectedCacheInner> =
        RefCell::new(ProjectedCacheInner::new());
}

fn wrapper_cache_compact_if_needed(py: Python<'_>) -> PyResult<()> {
    let taken = PROJECTED_WRAPPER_CACHE
        .try_with(|cell| {
            let mut inner = cell.borrow_mut();
            if inner.entries.len() < inner.compact_threshold {
                return None;
            }
            Some(std::mem::take(&mut inner.entries))
        })
        .unwrap_or(None);

    let Some(old) = taken else {
        return Ok(());
    };
    let mut kept = HashMap::with_capacity(old.len());
    let mut iter = old.into_iter();
    let mut result = Ok(());
    while let Some((k, wref)) = iter.next() {
        match upgrade_weakref(py, &wref) {
            Ok(Some(strong)) => {
                drop(strong);
                kept.insert(k, wref);
            }
            Ok(None) => {}
            Err(err) => {
                kept.insert(k, wref);
                kept.extend(iter);
                result = Err(err);
                break;
            }
        }
    }
    let _ = PROJECTED_WRAPPER_CACHE.try_with(|cell| {
        let mut inner = cell.borrow_mut();
        for (k, v) in inner.entries.drain() {
            kept.insert(k, v);
        }
        inner.entries = kept;
        inner.compact_threshold =
            (inner.entries.len().saturating_mul(2)).max(INITIAL_COMPACT_THRESHOLD);
    });
    result
}

fn wrapper_cache_get<'py>(
    py: Python<'py>,
    key: (u64, usize, usize),
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let wref = PROJECTED_WRAPPER_CACHE
        .try_with(|cell| cell.borrow().entries.get(&key).map(|w| w.clone_ref(py)))
        .unwrap_or(None);
    let Some(wref) = wref else {
        return Ok(None);
    };
    let wref_ptr = wref.as_ptr();
    match upgrade_weakref(py, &wref)? {
        Some(strong) => Ok(Some(strong)),
        None => {
            wrapper_cache_remove_if_same(key, wref_ptr);
            Ok(None)
        }
    }
}

fn wrapper_cache_remove_if_same(key: (u64, usize, usize), wref_ptr: *mut ffi::PyObject) {
    let mut removed = None;
    let _ = PROJECTED_WRAPPER_CACHE.try_with(|cell| {
        let mut inner = cell.borrow_mut();
        if inner
            .entries
            .get(&key)
            .is_some_and(|existing| existing.as_ptr() == wref_ptr)
        {
            removed = inner.entries.remove(&key);
        }
    });
    drop(removed);
}

fn wrapper_cache_remove(key: (u64, usize, usize)) {
    let mut removed = None;
    let _ = PROJECTED_WRAPPER_CACHE.try_with(|cell| {
        removed = cell.borrow_mut().entries.remove(&key);
    });
    drop(removed);
}

fn wrapper_cache_insert(
    py: Python<'_>,
    key: (u64, usize, usize),
    wrapper: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let weakref = match create_weakref(py, wrapper) {
        Ok(w) => w,
        Err(err) if err.is_instance_of::<PyTypeError>(py) => {
            // Non-weakrefable wrappers (e.g. __slots__ without __weakref__) are allowed.
            return Ok(());
        }
        Err(err) => return Err(err),
    };
    let mut replaced = None;
    let needs_compact = PROJECTED_WRAPPER_CACHE
        .try_with(|cell| {
            let mut inner = cell.borrow_mut();
            replaced = inner.entries.insert(key, weakref);
            inner.entries.len() >= inner.compact_threshold
        })
        .unwrap_or(false);
    drop(replaced);
    if needs_compact {
        wrapper_cache_compact_if_needed(py)?;
    }
    Ok(())
}

#[inline]
fn current_projection_scope_token(py: Python<'_>) -> PyResult<u64> {
    if ACTIVE_PROJECTED_SCOPES.load(Ordering::Acquire) == 0 {
        return Ok(0);
    }
    let Some(scope) = get_active_scope(py)? else {
        return Ok(0);
    };
    if let Ok(refs_attr) = scope.getattr(intern!(py, "_native_refs"))
        && let Ok(reg) = refs_attr.cast::<NativeWeakRegistry>()
    {
        let reg_ref = reg.get();
        if !reg_ref.is_active() {
            return Ok(0);
        }
        return Ok(reg_ref.projection_token());
    }
    if !scope.getattr(intern!(py, "_active"))?.is_truthy()?
        || scope.getattr(intern!(py, "_disposed"))?.is_truthy()?
    {
        return Ok(0);
    }
    let existing = get_optional_attr(py, &scope, intern!(py, "_projection_cache_token"))?;
    if let Some(tok) = existing
        && !tok.is_none()
    {
        return tok.extract::<u64>();
    }
    let token = _dynwinrt_next_scope_serial();
    scope.setattr(intern!(py, "_projection_cache_token"), token)?;
    Ok(token)
}

#[inline]
fn is_direct_native_owner(obj: &Bound<'_, PyAny>) -> bool {
    // These final pyclasses have no instance dict or projected owner slots.
    obj.is_exact_instance_of::<DynWinRTValue>()
        || obj.is_exact_instance_of::<DynWinRTArray>()
        || obj.is_exact_instance_of::<DynWinRTStruct>()
        || obj.is_exact_instance_of::<DynWinRtElementFactory>()
}

#[inline]
fn is_releasable_native(py: Python<'_>, obj: &Bound<'_, PyAny>) -> PyResult<bool> {
    if is_direct_native_owner(obj) {
        return Ok(true);
    }
    Ok(get_optional_attr(py, obj, intern!(py, "release"))?.is_some_and(|attr| attr.is_callable()))
}

fn collect_projected_native_values<'py>(
    py: Python<'py>,
    value: &Bound<'py, PyAny>,
) -> PyResult<[Option<Bound<'py, PyAny>>; 4]> {
    if is_direct_native_owner(value) {
        return Ok([Some(value.clone()), None, None, None]);
    }
    collect_wrapper_native_values(py, value)
}

fn collect_wrapper_native_values<'py>(
    py: Python<'py>,
    value: &Bound<'py, PyAny>,
) -> PyResult<[Option<Bound<'py, PyAny>>; 4]> {
    let mut natives: [Option<Bound<'py, PyAny>>; 4] = [const { None }; 4];
    let mut count = 0;
    let attr_names = [
        intern!(py, "_obj"),
        intern!(py, "_collection_obj"),
        intern!(py, "_observable_obj"),
        intern!(py, "_element_factory_implementation"),
    ];
    for attr in attr_names {
        let Some(native) = get_optional_attr(py, value, attr)? else {
            continue;
        };
        if native.is_none() || natives[..count].iter().flatten().any(|n| n.is(&native)) {
            continue;
        }
        if is_releasable_native(py, &native)? {
            natives[count] = Some(native);
            count += 1;
        }
    }
    if count == 0 && is_releasable_native(py, value)? {
        natives[0] = Some(value.clone());
    }
    Ok(natives)
}

#[pyfunction]
pub(crate) fn release_projected(py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<()> {
    if is_direct_native_owner(value) {
        return release_apartment_owner_obj(py, value);
    }
    // Keep the entire snapshot alive across reentrant Python release callbacks.
    let natives = collect_wrapper_native_values(py, value)?;
    if natives[0].is_none() {
        return Err(PyTypeError::new_err(
            "release_projected requires a generated projected wrapper.",
        ));
    }
    for native in natives.iter().rev().flatten() {
        release_apartment_owner_obj(py, native)?;
    }
    Ok(())
}

fn projected_wrapper_is_live(py: Python<'_>, wrapper: &Bound<'_, PyAny>) -> PyResult<bool> {
    let natives = collect_projected_native_values(py, wrapper)?;
    if natives[0].is_none() {
        return Ok(false);
    }
    for native in natives.iter().flatten() {
        if let Ok(val) = native.cast::<DynWinRTValue>() {
            if val.get().is_null_fast() {
                return Ok(false);
            }
        } else if let Some(is_null) = get_optional_attr(py, native, intern!(py, "is_null"))?
            && is_null.is_callable()
            && is_null.call0()?.is_truthy()?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn release_redundant_native(
    py: Python<'_>,
    native: &Bound<'_, PyAny>,
    wrapper: &Bound<'_, PyAny>,
) -> PyResult<()> {
    if !is_releasable_native(py, native)? {
        return Ok(());
    }
    let native_ptr = native.as_ptr();
    for existing in collect_projected_native_values(py, wrapper)?
        .into_iter()
        .flatten()
    {
        if existing.as_ptr() == native_ptr {
            return Ok(());
        }
    }
    if let Ok(val) = native.cast::<DynWinRTValue>() {
        val.get().release_fast()
    } else {
        native.call_method0(intern!(py, "release"))?;
        Ok(())
    }
}

fn try_native_identity(py: Python<'_>, native: &Bound<'_, PyAny>) -> PyResult<Option<usize>> {
    let Ok(val) = native.cast::<DynWinRTValue>() else {
        return Ok(None);
    };
    match val.get().fast_identity_raw(val) {
        Ok(id) => Ok(Some(id)),
        Err(err) if err.is_instance_of::<PyRuntimeError>(py) => Ok(None),
        Err(err) => Err(err),
    }
}

fn allocate_uninitialized_wrapper<'py>(
    py: Python<'py>,
    wrapper_type: &Bound<'py, PyType>,
) -> PyResult<Bound<'py, PyAny>> {
    let object_new = OBJECT_NEW.get_or_try_init(py, || {
        let builtins = py.import("builtins")?;
        Ok::<Py<PyAny>, PyErr>(builtins.getattr("object")?.getattr("__new__")?.unbind())
    })?;
    object_new.bind(py).call1((wrapper_type,))
}

/// Promote a single `DynWinRTValue` into the active `ProjectedLifetimeScope._registry`
/// directly in Rust, avoiding Python `scope.track(...)` and 4× `getattr` overhead.
fn track_single_native_in_active_scope(
    py: Python<'_>,
    native: &Bound<'_, DynWinRTValue>,
    type_name: Option<&Bound<'_, PyAny>>,
) -> PyResult<()> {
    if ACTIVE_PROJECTED_SCOPES.load(Ordering::Acquire) == 0 {
        return Ok(());
    }
    let Some(scope) = get_active_scope(py)? else {
        return Ok(());
    };
    if let Ok(refs_attr) = scope.getattr(intern!(py, "_native_refs"))
        && let Ok(reg) = refs_attr.cast::<NativeWeakRegistry>()
    {
        let reg_ref = reg.get();
        if !reg_ref.is_active() {
            return Ok(());
        }
        reg_ref.require_owner_thread("track values in")?;
        let native_id = native.as_ptr() as usize;
        reg_ref.remove_key_silent(native_id);
        let registry_any = scope.getattr(intern!(py, "_registry"))?;
        let registry = registry_any.cast::<PyDict>()?;
        if !registry.contains(native_id)? {
            let tn = match type_name {
                Some(t) => t.clone(),
                None => py.None().into_bound(py),
            };
            let entry = PyTuple::new(py, [native.as_any(), &tn])?;
            registry.set_item(native_id, entry)?;
        }
        native.get().register_lifetime_scope_fast(reg_ref.scope_id);
        return Ok(());
    }
    if scope.getattr(intern!(py, "_active"))?.is_truthy()?
        && !scope.getattr(intern!(py, "_disposed"))?.is_truthy()?
    {
        let tn = match type_name {
            Some(t) => t.clone(),
            None => py.None().into_bound(py),
        };
        scope.call_method1(intern!(py, "track"), (native, tn))?;
    }
    Ok(())
}

#[pyfunction]
#[pyo3(signature = (value, type_name=None))]
pub(crate) fn _dynwinrt_track_projected<'py>(
    py: Python<'py>,
    value: Bound<'py, PyAny>,
    type_name: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    if ACTIVE_PROJECTED_SCOPES.load(Ordering::Acquire) == 0 {
        return Ok(value);
    }
    let Some(scope) = get_active_scope(py)? else {
        return Ok(value);
    };
    if let Ok(refs_attr) = scope.getattr(intern!(py, "_native_refs"))
        && let Ok(reg) = refs_attr.cast::<NativeWeakRegistry>()
    {
        let reg_ref = reg.get();
        if !reg_ref.is_active() {
            return Ok(value);
        }
        reg_ref.require_owner_thread("track values in")?;
        let natives = collect_projected_native_values(py, &value)?;
        if natives[0].is_some() {
            let registry_any = scope.getattr(intern!(py, "_registry"))?;
            let registry = registry_any.cast::<PyDict>()?;
            let tn = match type_name {
                Some(t) => t,
                None => py.None().into_bound(py),
            };
            for native in natives.into_iter().flatten() {
                let native_id = native.as_ptr() as usize;
                reg_ref.remove_key_silent(native_id);
                if !registry.contains(native_id)? {
                    let entry = PyTuple::new(py, [&native, &tn])?;
                    registry.set_item(native_id, entry)?;
                }
                if let Ok(val) = native.cast::<DynWinRTValue>() {
                    val.get().register_lifetime_scope_fast(reg_ref.scope_id);
                } else if !native.is_instance_of::<DynWinRTArray>()
                    && !native.is_instance_of::<DynWinRTStruct>()
                    && let Some(reg_fn) =
                        get_optional_attr(py, &native, intern!(py, "_register_lifetime_scope"))?
                    && !reg_fn.is_none()
                {
                    reg_fn.call1((reg_ref.scope_id,))?;
                }
            }
        }
        return Ok(value);
    }
    if scope.getattr(intern!(py, "_active"))?.is_truthy()?
        && !scope.getattr(intern!(py, "_disposed"))?.is_truthy()?
    {
        let tn = match type_name {
            Some(t) => t,
            None => py.None().into_bound(py),
        };
        scope.call_method1(intern!(py, "track"), (&value, tn))?;
    }
    Ok(value)
}

#[pyfunction]
pub(crate) fn _dynwinrt_cache_projected<'py>(
    py: Python<'py>,
    value: Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let wrapper_type_ptr = value.get_type_ptr() as usize;
    let scope_token = current_projection_scope_token(py)?;
    for native in collect_projected_native_values(py, &value)?
        .into_iter()
        .flatten()
    {
        if let Some(identity) = try_native_identity(py, &native)? {
            wrapper_cache_insert(py, (scope_token, wrapper_type_ptr, identity), &value)?;
        }
    }
    Ok(value)
}

#[pyfunction]
#[pyo3(signature = (wrapper_type, native, initializer_name, *, release_redundant=true))]
pub(crate) fn _dynwinrt_projected_from_native<'py>(
    py: Python<'py>,
    wrapper_type: &Bound<'py, PyType>,
    native: &Bound<'py, PyAny>,
    initializer_name: &Bound<'py, PyString>,
    release_redundant: bool,
) -> PyResult<Bound<'py, PyAny>> {
    let wrapper_type_ptr = wrapper_type.as_ptr() as usize;
    let cache_key = if let Some(identity) = try_native_identity(py, native)? {
        let scope_token = current_projection_scope_token(py)?;
        Some((scope_token, wrapper_type_ptr, identity))
    } else {
        None
    };

    if let Some(key) = cache_key
        && let Some(cached) = wrapper_cache_get(py, key)?
    {
        if cached.get_type_ptr() == wrapper_type.as_type_ptr()
            && projected_wrapper_is_live(py, &cached)?
        {
            if release_redundant {
                release_redundant_native(py, native, &cached)?;
            }
            return Ok(cached);
        }
        wrapper_cache_remove(key);
    }

    let wrapper = allocate_uninitialized_wrapper(py, wrapper_type)?;
    let init = wrapper_type.getattr(initializer_name)?;
    init.call1((&wrapper, native))?;

    if let Some(key) = cache_key {
        wrapper_cache_insert(py, key, &wrapper)?;
    }
    Ok(wrapper)
}

/// Fused exact-IID wrapper constructor for sealed WinRT runtime classes whose
/// WinRT ABI return type already guarantees `native` points to the wrapper's
/// default interface IID.
///
/// Avoids redundant `identity_raw()` GIL detach, `native.cast(iid)`, temporary
/// `DynWinRTValue` allocation, `_set_native` Python frame, and 4× `getattr`
/// tracking overhead.
#[pyfunction]
#[pyo3(signature = (wrapper_type, native, *, closable=false, full_name=None, collection_iid=None))]
pub(crate) fn _dynwinrt_projected_from_native_exact<'py>(
    py: Python<'py>,
    wrapper_type: &Bound<'py, PyType>,
    native: &Bound<'py, DynWinRTValue>,
    closable: bool,
    full_name: Option<&Bound<'py, PyAny>>,
    collection_iid: Option<&crate::runtime::WinGUID>,
) -> PyResult<Bound<'py, PyAny>> {
    // Fails closed if `native` is released, null, scalar, or accessed from the
    // wrong apartment thread; hits the lock-only cached `identity_raw` fast path
    // for every object returned by `DetachedValue::resolve`.
    let identity = native.get().fast_identity_raw(native)?;
    let wrapper_type_ptr = wrapper_type.as_ptr() as usize;
    let scope_token = current_projection_scope_token(py)?;
    let key = (scope_token, wrapper_type_ptr, identity);

    if let Some(cached) = wrapper_cache_get(py, key)? {
        if cached.get_type_ptr() == wrapper_type.as_type_ptr()
            && projected_wrapper_is_live(py, &cached)?
        {
            release_redundant_native(py, native.as_any(), &cached)?;
            return Ok(cached);
        }
        wrapper_cache_remove(key);
    }

    let wrapper = allocate_uninitialized_wrapper(py, wrapper_type)?;
    wrapper.setattr(intern!(py, "_obj"), native)?;
    // Exactness covers only the default interface, not the collection view.
    let collection = collection_iid
        .map(|iid| DynWinRTValue::cast(native, iid))
        .transpose()?;
    let initialize = || -> PyResult<()> {
        if let Some(view) = &collection {
            wrapper.setattr(intern!(py, "_collection_obj"), view)?;
        }
        if closable {
            wrapper.setattr(intern!(py, "_closed"), false)?;
        }
        wrapper.setattr(intern!(py, "_dynwinrt_native_ready"), true)?;
        if ACTIVE_PROJECTED_SCOPES.load(Ordering::Acquire) > 0 {
            let resolved_name = match full_name {
                Some(name) => Some(name.clone()),
                None => get_optional_attr(
                    py,
                    wrapper_type.as_any(),
                    intern!(py, "_dynwinrt_full_name"),
                )?,
            };
            if collection.is_some() {
                _dynwinrt_track_projected(py, wrapper.clone(), resolved_name)?;
            } else {
                track_single_native_in_active_scope(py, native, resolved_name.as_ref())?;
            }
        }
        wrapper_cache_insert(py, key, &wrapper)
    };
    if let Err(err) = initialize() {
        if let Some(view) = collection {
            let _ = view.get().release_fast();
        }
        return Err(err);
    }
    Ok(wrapper)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weak_registry_compacts_dead_refs_and_preserves_order() {
        Python::initialize();
        Python::attach(|py| {
            let reg = NativeWeakRegistry::new(1);
            let cls = py.eval(c"type('WeakTestObj', (), {})", None, None).unwrap();

            // Keep 2 live objects bracketing 200 short-lived temporaries.
            let first = cls.call0().unwrap();
            let first_id = first.as_ptr() as usize;
            reg.insert_key(py, first_id, &first).unwrap();

            for _ in 0..200 {
                let temp = cls.call0().unwrap();
                reg.insert_key(py, temp.as_ptr() as usize, &temp).unwrap();
                drop(temp);
            }

            let last = cls.call0().unwrap();
            let last_id = last.as_ptr() as usize;
            reg.insert_key(py, last_id, &last).unwrap();

            // Compaction kept entries bounded far below 200 and retained exact order.
            let raw_len = reg.lock_inner().entries.len();
            assert!(
                raw_len < INITIAL_COMPACT_THRESHOLD,
                "expected bounded compaction, got {raw_len} raw entries"
            );
            let live = reg.snapshot_live(py).unwrap();
            assert_eq!(live.len(), 2);
            assert_eq!(live[0].0, first_id);
            assert_eq!(live[1].0, last_id);
        });
    }

    #[test]
    fn weak_registry_preserves_insertion_order_on_reregistration_and_replaces_dead_at_tail() {
        Python::initialize();
        Python::attach(|py| {
            let reg = NativeWeakRegistry::new(2);
            let cls = py
                .eval(c"type('WeakOrderObj', (), {})", None, None)
                .unwrap();
            let a = cls.call0().unwrap();
            let b = cls.call0().unwrap();
            let a_id = a.as_ptr() as usize;
            let b_id = b.as_ptr() as usize;

            // A, B, A -> must remain [A, B] so LIFO drain releases B then A.
            reg.insert_key(py, a_id, &a).unwrap();
            reg.insert_key(py, b_id, &b).unwrap();
            reg.insert_key(py, a_id, &a).unwrap();
            let live = reg.snapshot_live(py).unwrap();
            assert_eq!(
                live.iter().map(|(k, _, _)| *k).collect::<Vec<_>>(),
                vec![a_id, b_id]
            );

            // Different live object stored under existing live key updates in place.
            let a_replacement = cls.call0().unwrap();
            reg.insert_key(py, a_id, &a_replacement).unwrap();
            let live = reg.snapshot_live(py).unwrap();
            assert_eq!(
                live.iter().map(|(k, _, _)| *k).collect::<Vec<_>>(),
                vec![a_id, b_id]
            );
            assert_eq!(live[0].2.as_ptr(), a_replacement.as_ptr());

            // Dead previous referent at custom key 999 -> new insert moves to tail.
            let temp = cls.call0().unwrap();
            reg.insert_key(py, 999, &temp).unwrap();
            drop(temp);
            let c = cls.call0().unwrap();
            let c_id = c.as_ptr() as usize;
            reg.insert_key(py, c_id, &c).unwrap();
            let d = cls.call0().unwrap();
            reg.insert_key(py, 999, &d).unwrap();
            let live = reg.snapshot_live(py).unwrap();
            assert_eq!(
                live.iter().map(|(k, _, _)| *k).collect::<Vec<_>>(),
                vec![a_id, b_id, c_id, 999]
            );
        });
    }
}
