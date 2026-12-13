// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Caller-owned aggregate memory and independently owned native result fields.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

use super::{
    Cleanup, MAX_NATIVE_AGGREGATE_SIZE, OwnedResource, ResultPolicy, Type, Value, invalid_argument,
    result_cleanup,
};
use crate::{
    abi::AbiValue,
    result::{Error, Result},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AggregateResultField {
    pub name: String,
    pub offset: usize,
    pub typ: Type,
    pub cleanup: Cleanup,
}

impl AggregateResultField {
    pub fn byte_len(&self) -> usize {
        field_size(self.typ)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeAggregatePointerLayout {
    identity: String,
    size: usize,
    alignment: usize,
    fields: Vec<AggregateResultField>,
}

impl NativeAggregatePointerLayout {
    pub fn new(
        identity: String,
        size: usize,
        alignment: usize,
        fields: Vec<AggregateResultField>,
    ) -> Result<Arc<Self>> {
        if identity.is_empty()
            || size == 0
            || size > MAX_NATIVE_AGGREGATE_SIZE
            || alignment == 0
            || alignment > 8
            || !alignment.is_power_of_two()
            || size % alignment != 0
            || fields.len() > dynwinrt_win32_contracts::MAX_PARAMETERS
        {
            return Err(invalid_argument("Invalid native aggregate pointer layout"));
        }
        let mut names = BTreeSet::new();
        let mut ranges = Vec::new();
        for field in &fields {
            if matches!(field.typ, Type::OwnedWideString | Type::OwnedAnsiString) {
                return Err(invalid_argument(
                    "Owned string outputs cannot be aggregate result fields",
                ));
            }
            if field.cleanup.is_thread_affine() {
                return Err(invalid_argument(
                    "thread-affine callback-capable cleanups are not supported as owned native aggregate output fields",
                ));
            }
            let length = field_size(field.typ);
            let end = field
                .offset
                .checked_add(length)
                .filter(|end| *end <= size)
                .ok_or_else(|| invalid_argument("Aggregate result field exceeds caller storage"))?;
            if field.name.is_empty()
                || !names.insert(field.name.clone())
                || ranges
                    .iter()
                    .any(|(start, prior_end)| field.offset < *prior_end && *start < end)
                || (field.cleanup.owns_resource()
                    && !matches!(field.typ, Type::Handle | Type::Pointer))
            {
                return Err(invalid_argument(
                    "Invalid or overlapping aggregate result field",
                ));
            }
            ranges.push((field.offset, end));
        }
        Ok(Arc::new(Self {
            identity,
            size,
            alignment,
            fields,
        }))
    }

    pub fn identity(&self) -> &str {
        &self.identity
    }
    pub fn size(&self) -> usize {
        self.size
    }
    pub fn alignment(&self) -> usize {
        self.alignment
    }
    pub fn fields(&self) -> &[AggregateResultField] {
        &self.fields
    }
}

#[derive(Debug)]
pub struct NativeAggregateBuffer {
    layout: Arc<NativeAggregatePointerLayout>,
    state: Mutex<AggregateBufferState>,
    prepare_epoch: AtomicU64,
}

/// Exclusive lock token over a [`NativeAggregateBuffer`]'s backing storage.
/// Raw pointer access requires holding an active lease so callers cannot bypass
/// synchronization with concurrent reads, writes, cleanup, or native calls.
///
/// ```compile_fail,E0599
/// use dynwinrt::win32::{NativeAggregateBuffer, NativeAggregatePointerLayout};
///
/// fn unlocked_pointer_is_unavailable(buffer: &NativeAggregateBuffer) {
///     let _ = buffer.pointer();
/// }
/// ```
pub struct NativeAggregateLease<'a> {
    state: MutexGuard<'a, AggregateBufferState>,
}

impl NativeAggregateLease<'_> {
    /// Returns a read-only pointer to the locked aggregate backing bytes.
    /// The pointer is valid only while this lease remains held.
    pub fn as_ptr(&self) -> *const c_void {
        self.state.as_ptr()
    }

    /// Returns a writable pointer to the locked aggregate backing bytes.
    /// Fails closed while any owned result field still awaits raw cleanup so
    /// callers cannot overwrite pending cleanup targets.
    pub fn as_mut_ptr(&mut self) -> Result<*mut c_void> {
        self.state.as_mut_ptr()
    }
}

#[derive(Debug)]
pub(super) struct AggregateBufferState {
    pub(super) words: Vec<u64>,
    pub(super) results: Vec<Option<Value>>,
    pub(super) raw_cleanup: Vec<Cleanup>,
    pub(super) policies: Vec<ResultPolicy>,
    pub(super) retained_resources: BTreeMap<usize, Arc<OwnedResource>>,
    pub(super) clear_epoch: u64,
    pub(super) field_clear_epochs: Vec<u64>,
    pub(super) succeeded: Option<bool>,
    pub(super) native_recorded: bool,
}

impl NativeAggregateBuffer {
    pub fn new(
        layout: Arc<NativeAggregatePointerLayout>,
        bytes: Option<&[u8]>,
    ) -> Result<Arc<Self>> {
        let mut words = super::try_zeroed_words(layout.size)?;
        if let Some(bytes) = bytes {
            if bytes.len() != layout.size {
                return Err(invalid_argument(
                    "Native aggregate initialization has the wrong size",
                ));
            }
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    words.as_mut_ptr().cast::<u8>(),
                    bytes.len(),
                );
            }
        }
        let count = layout.fields.len();
        Ok(Arc::new(Self {
            layout,
            state: Mutex::new(AggregateBufferState {
                words,
                results: vec![None; count],
                raw_cleanup: vec![Cleanup::None; count],
                policies: vec![ResultPolicy::Undefined {}; count],
                retained_resources: BTreeMap::new(),
                clear_epoch: 0,
                field_clear_epochs: vec![0; count],
                succeeded: None,
                native_recorded: false,
            }),
            prepare_epoch: AtomicU64::new(0),
        }))
    }

    pub fn prepare_epoch(&self) -> u64 {
        self.prepare_epoch.load(Ordering::Acquire)
    }

    pub(super) fn bump_prepare_epoch(&self) {
        self.prepare_epoch.fetch_add(1, Ordering::Release);
    }

    /// Monotonic counter incremented each time a declared output field in this
    /// buffer is zeroed by core preparation, cleanup, or extraction.
    pub fn current_clear_epoch(&self) -> u64 {
        self.lock().clear_epoch
    }

    /// Returns `true` if any declared output field overlapping
    /// `[offset, offset + width)` was zeroed by core strictly after
    /// `written_epoch`.
    pub fn is_range_cleared_since(&self, offset: usize, width: usize, written_epoch: u64) -> bool {
        let state = self.lock();
        if state.clear_epoch <= written_epoch {
            return false;
        }
        let end = offset.saturating_add(width);
        self.layout.fields.iter().enumerate().any(|(index, field)| {
            state.field_clear_epochs[index] > written_epoch
                && offset < field.offset.saturating_add(field_size(field.typ))
                && field.offset < end
        })
    }

    /// Returns `(offset, end)` byte ranges of declared output fields that were
    /// zeroed by core strictly after `since_epoch`.
    pub fn cleared_field_ranges_since(&self, since_epoch: u64) -> Vec<(usize, usize)> {
        let state = self.lock();
        if state.clear_epoch <= since_epoch {
            return Vec::new();
        }
        self.layout
            .fields
            .iter()
            .enumerate()
            .filter_map(|(index, field)| {
                (state.field_clear_epochs[index] > since_epoch)
                    .then_some((field.offset, field.offset + field_size(field.typ)))
            })
            .collect()
    }

    pub fn layout(&self) -> &Arc<NativeAggregatePointerLayout> {
        &self.layout
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, AggregateBufferState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub fn lease(&self) -> NativeAggregateLease<'_> {
        NativeAggregateLease { state: self.lock() }
    }

    pub fn try_lease(&self) -> Option<NativeAggregateLease<'_>> {
        match self.state.try_lock() {
            Ok(state) => Some(NativeAggregateLease { state }),
            Err(std::sync::TryLockError::Poisoned(error)) => Some(NativeAggregateLease {
                state: error.into_inner(),
            }),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    pub fn bytes(&self) -> Result<Vec<u8>> {
        let state = self.lock();
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(self.layout.size)
            .map_err(|_| super::out_of_memory("native aggregate bytes"))?;
        let raw = unsafe {
            std::slice::from_raw_parts(state.words.as_ptr().cast::<u8>(), self.layout.size)
        };
        bytes.extend_from_slice(raw);
        Ok(bytes)
    }

    pub fn read<const N: usize>(&self, offset: usize) -> Result<[u8; N]> {
        self.check_range(offset, N)?;
        let state = self.lock();
        let mut bytes = [0; N];
        unsafe {
            std::ptr::copy_nonoverlapping(
                state.words.as_ptr().cast::<u8>().add(offset),
                bytes.as_mut_ptr(),
                N,
            );
        }
        Ok(bytes)
    }

    /// Copies caller storage without transferring resource ownership. Writes
    /// overlapping owned fields that still await raw cleanup or hold an
    /// untaken owned resource, or overlapping retained borrowed-handle slots,
    /// are rejected.
    pub fn write(&self, offset: usize, bytes: &[u8]) -> Result<()> {
        self.check_range(offset, bytes.len())?;
        let mut state = self.lock();
        if !bytes.is_empty() {
            self.check_writable_range(&state, offset, bytes.len(), None)?;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                state.words.as_mut_ptr().cast::<u8>().add(offset),
                bytes.len(),
            );
        }
        Ok(())
    }

    /// Atomically validates and writes a length-coupled `(pointer, length)`
    /// pair under a single lock so a rejected write on either field never
    /// leaves the companion field partially mutated.
    pub fn write_counted_pair(
        &self,
        ptr_offset: usize,
        ptr_bytes: &[u8],
        len_offset: usize,
        len_bytes: &[u8],
    ) -> Result<()> {
        self.check_range(ptr_offset, ptr_bytes.len())?;
        self.check_range(len_offset, len_bytes.len())?;
        let mut state = self.lock();
        if !ptr_bytes.is_empty() {
            self.check_writable_range(&state, ptr_offset, ptr_bytes.len(), None)?;
        }
        if !len_bytes.is_empty() {
            self.check_writable_range(&state, len_offset, len_bytes.len(), None)?;
        }
        unsafe {
            let base = state.words.as_mut_ptr().cast::<u8>();
            std::ptr::copy_nonoverlapping(
                ptr_bytes.as_ptr(),
                base.add(ptr_offset),
                ptr_bytes.len(),
            );
            std::ptr::copy_nonoverlapping(
                len_bytes.as_ptr(),
                base.add(len_offset),
                len_bytes.len(),
            );
        }
        Ok(())
    }

    fn check_writable_range(
        &self,
        state: &AggregateBufferState,
        offset: usize,
        len: usize,
        allow_retained_slot: Option<usize>,
    ) -> Result<()> {
        let end = offset + len;
        if self.layout.fields.iter().enumerate().any(|(index, field)| {
            state.raw_cleanup[index].owns_resource()
                && offset < field.offset + field_size(field.typ)
                && field.offset < end
        }) {
            return Err(invalid_argument(
                "Cannot overwrite an aggregate field while its owned result awaits cleanup",
            ));
        }
        if self.layout.fields.iter().enumerate().any(|(index, field)| {
            state.owned_resource(index).is_some()
                && offset < field.offset + field_size(field.typ)
                && field.offset < end
        }) {
            return Err(invalid_argument(
                "Cannot overwrite an aggregate field while it holds an untaken owned resource",
            ));
        }
        if state.retained_resources.keys().any(|&slot_offset| {
            allow_retained_slot != Some(slot_offset)
                && offset < slot_offset + size_of::<usize>()
                && slot_offset < end
        }) {
            return Err(invalid_argument(if allow_retained_slot.is_some() {
                "Borrowed handle field overlaps another retained handle slot"
            } else {
                "Cannot overwrite a retained borrowed handle field with raw bytes"
            }));
        }
        Ok(())
    }

    /// Writes a borrowed native handle field and atomically retains (or clears)
    /// its managed [`OwnedResource`] owner so [`super::CallPlan::invoke`] holds
    /// a synchronized `ResourceAccess::Borrow` lease for the entire native call.
    ///
    /// Returns any previously retained resource so callers holding an outer
    /// lock can drop it strictly after releasing that lock as well.
    pub fn write_borrowed_handle(
        &self,
        offset: usize,
        bits: usize,
        owner: Option<Arc<OwnedResource>>,
    ) -> Result<Option<Arc<OwnedResource>>> {
        let width = size_of::<usize>();
        self.check_range(offset, width)?;
        let previous = {
            let mut state = self.lock();
            self.check_writable_range(&state, offset, width, Some(offset))?;
            if let Some(ref resource) = owner {
                let Some(live) = resource.raw_value() else {
                    return Err(invalid_argument(
                        "Cannot store a closed Win32 resource in a native aggregate handle field",
                    ));
                };
                if live != bits {
                    return Err(invalid_argument(
                        "Borrowed handle bits do not match the managed Win32 resource",
                    ));
                }
            }
            let bytes = bits.to_le_bytes();
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    state.words.as_mut_ptr().cast::<u8>().add(offset),
                    width,
                );
            }
            let previous = state.retained_resources.remove(&offset);
            if let Some(resource) = owner {
                state.retained_resources.insert(offset, resource);
            }
            previous
        };
        Ok(previous)
    }

    /// Copies a length-coupled owned native byte buffer out of `ptr_index` /
    /// `len_index`, zeroes both fields, and immediately frees the native buffer
    /// using `cleanup`. If native cleanup fails, ownership is restored on the
    /// aggregate buffer so the caller can retry or let Drop clean it up.
    pub fn take_owned_bytes_field(
        &self,
        ptr_index: usize,
        len_index: usize,
        cleanup: Cleanup,
    ) -> Result<Option<Vec<u8>>> {
        const MAX_OWNED_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
        if !cleanup.owns_resource() {
            return Err(invalid_argument(
                "Owned byte buffer extraction requires a concrete cleanup contract",
            ));
        }
        let ptr_field = self
            .layout
            .fields
            .get(ptr_index)
            .ok_or_else(|| invalid_argument("Unknown native aggregate pointer result field"))?;
        let len_field = self
            .layout
            .fields
            .get(len_index)
            .ok_or_else(|| invalid_argument("Unknown native aggregate length result field"))?;
        if ptr_field.typ != Type::Pointer
            || ptr_field.cleanup != cleanup
            || len_field.typ != Type::U32
        {
            return Err(invalid_argument(
                "Native aggregate owned byte buffer fields do not match pointer/u32 contract",
            ));
        }
        let (bytes, resource, original_len, original_ptr_bits) = {
            let mut state = self.lock();
            let len = match state.results[len_index].as_ref() {
                Some(Value::U32(len)) => *len,
                _ => return Err(unavailable_field(state.succeeded)),
            };
            match state.results[ptr_index].as_ref() {
                None | Some(Value::Unavailable | Value::Discarded) => {
                    return Err(unavailable_field(state.succeeded));
                }
                Some(Value::Handle(0)) => {
                    if len == 0 {
                        return Ok(None);
                    }
                    return Err(invalid_argument(
                        "Native owned byte buffer output has non-zero length with null pointer",
                    ));
                }
                Some(Value::Resource(resource)) => {
                    if resource.cleanup() != cleanup {
                        return Err(invalid_argument(
                            "Native aggregate owned byte buffer cleanup kind mismatch",
                        ));
                    }
                    let byte_len = len as usize;
                    if byte_len > MAX_OWNED_OUTPUT_BYTES {
                        return Err(invalid_argument(
                            "Native owned byte buffer output exceeds the 64 MiB safety limit",
                        ));
                    }
                    let lease = resource.lease(cleanup)?;
                    let raw_ptr = lease.raw();
                    if raw_ptr == 0 && byte_len > 0 {
                        return Err(invalid_argument(
                            "Native owned byte buffer output has non-zero length with null pointer",
                        ));
                    }
                    let mut out = Vec::new();
                    out.try_reserve_exact(byte_len)
                        .map_err(|_| super::out_of_memory("owned Win32 byte buffer output"))?;
                    if byte_len > 0 {
                        let slice =
                            unsafe { std::slice::from_raw_parts(raw_ptr as *const u8, byte_len) };
                        out.extend_from_slice(slice);
                    }
                    drop(lease);
                    let Value::Resource(taken) = state.results[ptr_index]
                        .replace(Value::Handle(0))
                        .expect("checked owned resource")
                    else {
                        unreachable!();
                    };
                    state.results[len_index] = Some(Value::U32(0));
                    state.zero(ptr_field);
                    state.zero(len_field);
                    (out, taken, len, raw_ptr)
                }
                _ => {
                    return Err(invalid_argument(
                        "Native aggregate result is not an owned byte buffer",
                    ));
                }
            }
        };

        // Run native cleanup outside the aggregate mutex.
        if let Err(error) = resource.close() {
            let mut state = self.lock();
            if state.native_recorded
                && state.succeeded == Some(true)
                && matches!(state.results[ptr_index], Some(Value::Handle(0)))
            {
                let ptr_bytes = original_ptr_bits.to_le_bytes();
                let len_bytes = original_len.to_le_bytes();
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        ptr_bytes.as_ptr(),
                        state.words.as_mut_ptr().cast::<u8>().add(ptr_field.offset),
                        ptr_bytes.len(),
                    );
                    std::ptr::copy_nonoverlapping(
                        len_bytes.as_ptr(),
                        state.words.as_mut_ptr().cast::<u8>().add(len_field.offset),
                        len_bytes.len(),
                    );
                }
                state.results[ptr_index] = Some(Value::Resource(resource));
                state.results[len_index] = Some(Value::U32(original_len));
            }
            return Err(Error::WindowsError(error));
        }
        {
            let mut state = self.lock();
            state.mark_field_cleared(ptr_index);
            state.mark_field_cleared(len_index);
        }
        Ok(Some(bytes))
    }

    fn check_range(&self, offset: usize, size: usize) -> Result<()> {
        if offset
            .checked_add(size)
            .is_none_or(|end| end > self.layout.size)
        {
            return Err(invalid_argument(
                "Native aggregate field exceeds caller storage",
            ));
        }
        Ok(())
    }

    pub fn prepare(&self) -> Result<()> {
        let mut retired = Vec::new();
        let (result, prepared_any) = {
            let mut state = self.lock();
            let mut prepared_any = false;
            let result = state.prepare_with_owned_cleanup(
                &self.layout,
                &mut retired,
                &mut prepared_any,
                |resource| resource.close(),
            );
            (result, prepared_any)
        };
        if prepared_any || result.is_ok() {
            self.bump_prepare_epoch();
        }
        // Drop any removed retained/owned Arc<OwnedResource> strictly outside
        // `self.state` so synchronous Drop cleanups (such as HWND WM_DESTROY)
        // cannot deadlock if they re-read this aggregate.
        drop(retired);
        result
    }

    pub fn require_success(&self) -> Result<()> {
        match self.lock().succeeded {
            Some(true) => Ok(()),
            Some(false) => Err(invalid_argument(
                "native aggregate outputs are unavailable because the native call failed",
            )),
            None => Err(invalid_argument(
                "native aggregate outputs are unavailable before a successful native call",
            )),
        }
    }

    pub fn field_index(&self, name: &str) -> Option<usize> {
        self.layout
            .fields
            .iter()
            .position(|field| field.name == name)
    }

    pub fn field_value(&self, index: usize) -> Result<Value> {
        let state = self.lock();
        let value = state
            .results
            .get(index)
            .and_then(Option::as_ref)
            .ok_or_else(|| unavailable_field(state.succeeded))?;
        if matches!(value, Value::Unavailable | Value::Discarded) {
            return Err(unavailable_field(state.succeeded));
        }
        Ok(value.clone())
    }

    pub fn take_field(&self, index: usize) -> Result<Value> {
        let mut state = self.lock();
        let field = self
            .layout
            .fields
            .get(index)
            .ok_or_else(|| invalid_argument("Unknown native aggregate result field"))?;
        let value = state.results[index]
            .as_ref()
            .ok_or_else(|| unavailable_field(state.succeeded))?;
        if matches!(value, Value::Unavailable | Value::Discarded) {
            return Err(unavailable_field(state.succeeded));
        }
        let result = state.results[index]
            .replace(Value::Handle(0))
            .expect("checked result");
        state.zero(field);
        state.mark_field_cleared(index);
        Ok(result)
    }

    /// Compatibility for manually described calls. Generated contracts register
    /// results inside CallPlan and cannot have that ownership erased by JS.
    ///
    /// # Safety
    ///
    /// When registering previously unrecorded successful legacy outputs, all
    /// result fields must be initialized and valid for their declared types. Every non-null
    /// owned field must transfer exclusive ownership of a live resource with the
    /// exact declared cleanup. It must not alias another owning field or a
    /// resource still owned elsewhere, including a borrowed `File`/`OwnedHandle`.
    /// External native writes must have completed, and the resources must not be
    /// freed or transferred concurrently with this call. Layout validation and
    /// caller-written bytes do not establish any of these ownership guarantees.
    ///
    /// ```compile_fail,E0133
    /// #![forbid(unsafe_code)]
    /// use std::{fs::File, os::windows::io::AsRawHandle};
    /// use dynwinrt::win32::{
    ///     AggregateResultField, Cleanup, NativeAggregateBuffer,
    ///     NativeAggregatePointerLayout, Type,
    /// };
    ///
    /// fn cannot_adopt_a_borrowed_file(file: &File) {
    ///     let layout = NativeAggregatePointerLayout::new(
    ///         "BorrowedFile".into(), size_of::<usize>(), align_of::<usize>(),
    ///         vec![AggregateResultField {
    ///             name: "handle".into(), offset: 0,
    ///             typ: Type::Handle, cleanup: Cleanup::CloseHandle,
    ///         }],
    ///     ).unwrap();
    ///     let buffer = NativeAggregateBuffer::new(layout, None).unwrap();
    ///     buffer.write(0, &(file.as_raw_handle() as usize).to_ne_bytes()).unwrap();
    ///     buffer.mark_legacy(true).unwrap();
    /// }
    /// ```
    pub unsafe fn mark_legacy(&self, succeeded: bool) -> Result<()> {
        let mut state = self.lock();
        if state.native_recorded || state.succeeded == Some(true) {
            return if state.succeeded == Some(succeeded) {
                Ok(())
            } else {
                Err(invalid_argument(
                    "Cannot overwrite native aggregate result ownership",
                ))
            };
        }
        state.succeeded = Some(succeeded);
        for (index, field) in self.layout.fields.iter().enumerate() {
            state.policies[index] = if succeeded {
                let ownership = if field.cleanup.owns_resource() {
                    super::ResultOwnership::Owned {
                        cleanup: field.cleanup.into(),
                    }
                } else if matches!(
                    field.typ,
                    Type::Handle | Type::Pointer | Type::FunctionPointer
                ) {
                    super::ResultOwnership::Borrowed {}
                } else {
                    super::ResultOwnership::Value {}
                };
                ResultPolicy::delivered(ownership)
            } else {
                ResultPolicy::Undefined {}
            };
            state.raw_cleanup[index] = result_cleanup(state.policies[index]);
        }
        for (index, field) in self.layout.fields.iter().enumerate() {
            if !succeeded {
                state.results[index] = Some(Value::Unavailable);
                continue;
            }
            let raw = state.read_abi(field);
            let value = if field.cleanup.owns_resource() {
                let AbiValue::Pointer(pointer) = raw else {
                    unreachable!("validated owned field");
                };
                let bits = pointer as usize;
                if bits == 0 && field.cleanup.is_invalid_sentinel(0) {
                    Value::Handle(0)
                } else {
                    Value::Resource(unsafe { super::OwnedResource::adopt(bits, field.cleanup) }?)
                }
            } else {
                super::decode_plain_value(field.typ, raw)?
            };
            state.raw_cleanup[index] = Cleanup::None;
            state.results[index] = Some(value);
        }
        Ok(())
    }
}

impl AggregateBufferState {
    pub(super) fn as_ptr(&self) -> *const c_void {
        self.words.as_ptr().cast()
    }

    pub(super) fn as_mut_ptr(&mut self) -> Result<*mut c_void> {
        if self.has_pending_raw_cleanup() {
            return Err(invalid_argument(
                "Cannot obtain writable pointer to aggregate storage while an owned result awaits cleanup",
            ));
        }
        Ok(self.words.as_mut_ptr().cast())
    }

    pub(super) fn has_pending_raw_cleanup(&self) -> bool {
        self.raw_cleanup
            .iter()
            .any(|cleanup| cleanup.owns_resource())
    }

    fn owned_resource(&self, index: usize) -> Option<&Arc<OwnedResource>> {
        if matches!(
            self.policies[index],
            ResultPolicy::Defined {
                ownership: super::ResultOwnership::Owned { .. },
                ..
            }
        ) {
            self.results[index].as_ref().and_then(Value::resource)
        } else {
            None
        }
    }

    pub(super) fn owned_resources(&self) -> impl Iterator<Item = &Arc<OwnedResource>> {
        (0..self.results.len()).filter_map(|index| self.owned_resource(index))
    }

    pub(super) fn retained_resources(&self) -> impl Iterator<Item = (usize, &Arc<OwnedResource>)> {
        self.retained_resources
            .iter()
            .map(|(&offset, resource)| (offset, resource))
    }

    pub(super) fn read_usize_at(&self, offset: usize) -> usize {
        unsafe {
            self.words
                .as_ptr()
                .cast::<u8>()
                .add(offset)
                .cast::<usize>()
                .read_unaligned()
        }
    }

    pub(super) fn prepare_with_owned_cleanup(
        &mut self,
        layout: &NativeAggregatePointerLayout,
        retired: &mut Vec<Arc<OwnedResource>>,
        prepared_any: &mut bool,
        mut close: impl FnMut(&Arc<OwnedResource>) -> windows_core::Result<()>,
    ) -> Result<()> {
        let mut first_error = self.cleanup_raw(layout).err();
        for (index, field) in layout.fields.iter().enumerate() {
            if let Some(resource) = self.owned_resource(index) {
                if let Err(error) = close(resource) {
                    first_error.get_or_insert(Error::WindowsError(error));
                    continue;
                }
            }
            if self.raw_cleanup[index].owns_resource() {
                continue;
            }
            if let Some(Value::Resource(resource)) = self.results[index].take() {
                retired.push(resource);
            }
            let start = field.offset;
            let end = start + field_size(field.typ);
            let stale_slots: Vec<usize> = self
                .retained_resources
                .keys()
                .copied()
                .filter(|&slot| slot < end && start < slot + size_of::<usize>())
                .collect();
            for slot in stale_slots {
                if let Some(resource) = self.retained_resources.remove(&slot) {
                    retired.push(resource);
                }
            }
            self.zero(field);
            self.mark_field_cleared(index);
            *prepared_any = true;
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        self.policies.fill(ResultPolicy::Undefined {});
        self.succeeded = Some(false);
        self.native_recorded = false;
        Ok(())
    }

    pub(super) fn read_abi(&self, field: &AggregateResultField) -> AbiValue {
        let pointer = unsafe { self.words.as_ptr().cast::<u8>().add(field.offset) };
        unsafe {
            match field.typ {
                Type::Bool32 | Type::I32 => AbiValue::I32(pointer.cast::<i32>().read_unaligned()),
                Type::I8 => AbiValue::I8(pointer.cast::<i8>().read_unaligned()),
                Type::U8 => AbiValue::U8(pointer.read()),
                Type::I16 => AbiValue::I16(pointer.cast::<i16>().read_unaligned()),
                Type::U16 => AbiValue::U16(pointer.cast::<u16>().read_unaligned()),
                Type::U32 => AbiValue::U32(pointer.cast::<u32>().read_unaligned()),
                Type::I64 => AbiValue::I64(pointer.cast::<i64>().read_unaligned()),
                Type::U64 => AbiValue::U64(pointer.cast::<u64>().read_unaligned()),
                Type::F32 => AbiValue::F32(pointer.cast::<f32>().read_unaligned()),
                Type::F64 => AbiValue::F64(pointer.cast::<f64>().read_unaligned()),
                Type::Handle
                | Type::Pointer
                | Type::FunctionPointer
                | Type::OwnedWideString
                | Type::OwnedAnsiString => {
                    AbiValue::Pointer(pointer.cast::<usize>().read_unaligned() as *mut c_void)
                }
            }
        }
    }

    fn zero(&mut self, field: &AggregateResultField) {
        unsafe {
            std::ptr::write_bytes(
                self.words.as_mut_ptr().cast::<u8>().add(field.offset),
                0,
                field_size(field.typ),
            );
        }
    }

    fn mark_field_cleared(&mut self, index: usize) {
        self.clear_epoch = self
            .clear_epoch
            .checked_add(1)
            .expect("native aggregate clear epoch overflow");
        self.field_clear_epochs[index] = self.clear_epoch;
    }

    fn cleanup_raw(&mut self, layout: &NativeAggregatePointerLayout) -> Result<()> {
        let mut first_error = None;
        for (index, field) in layout.fields.iter().enumerate() {
            let cleanup = self.raw_cleanup[index];
            if cleanup.owns_resource() {
                let AbiValue::Pointer(pointer) = self.read_abi(field) else {
                    unreachable!("validated owned field");
                };
                if let Err(error) = unsafe { cleanup.run(pointer as usize) } {
                    first_error.get_or_insert(Error::WindowsError(error));
                } else {
                    self.raw_cleanup[index] = Cleanup::None;
                    self.zero(field);
                    self.mark_field_cleared(index);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl Drop for NativeAggregateBuffer {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        if let Err(error) = state.cleanup_raw(&self.layout) {
            crate::diagnostics::stderr_ln!(
                "[dynwinrt] native aggregate field cleanup failed: {}",
                error.message()
            );
        }
    }
}

pub(super) fn field_size(typ: Type) -> usize {
    match typ {
        Type::I8 | Type::U8 => 1,
        Type::I16 | Type::U16 => 2,
        Type::Bool32 | Type::I32 | Type::U32 | Type::F32 => 4,
        Type::I64 | Type::U64 | Type::F64 => 8,
        Type::Pointer
        | Type::FunctionPointer
        | Type::Handle
        | Type::OwnedWideString
        | Type::OwnedAnsiString => size_of::<usize>(),
    }
}

fn unavailable_field(succeeded: Option<bool>) -> Error {
    invalid_argument(match succeeded {
        None => "native aggregate outputs are unavailable before a successful native call",
        Some(false) => "native aggregate outputs are unavailable because the native call failed",
        Some(true) => {
            "native aggregate outputs are unavailable because the native field is not deliverable"
        }
    })
}
