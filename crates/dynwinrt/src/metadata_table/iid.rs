// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
use std::cell::Cell;

use windows_core::GUID;

use super::MetadataTable;
use super::type_kind::*;

#[cfg(test)]
thread_local! {
    static PARAMETERIZED_IID_HASHES: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_parameterized_iid_hash_count() {
    PARAMETERIZED_IID_HASHES.set(0);
}

#[cfg(test)]
pub(crate) fn parameterized_iid_hash_count() -> usize {
    PARAMETERIZED_IID_HASHES.get()
}

// ===========================================================================
// Signature / IID computation on MetadataTable
// ===========================================================================

impl MetadataTable {
    pub(crate) fn compute_parameterized_iid(&self, piid: &GUID, type_args: &[TypeKind]) -> GUID {
        self.compute_parameterized_iid_pure(piid, type_args, true)
            .expect("Type has no valid WinRT signature")
    }

    /// Pure-Rust parameterized IID computation returning `Err(failing_kind)` when
    /// any argument lacks a valid WinRT signature. Never constructs `windows_core::Error`
    /// or touches thread-local `IErrorInfo`.
    pub(crate) fn compute_parameterized_iid_pure(
        &self,
        piid: &GUID,
        type_args: &[TypeKind],
        allow_open_generic: bool,
    ) -> Result<GUID, TypeKind> {
        let arg_sigs: Result<Vec<String>, TypeKind> = type_args
            .iter()
            .map(|a| self.signature_string_kind_pure(*a, allow_open_generic))
            .collect();
        let arg_sigs = arg_sigs?;

        #[cfg(test)]
        PARAMETERIZED_IID_HASHES.set(PARAMETERIZED_IID_HASHES.get() + 1);

        let sig = pinterface_signature_from_strings(&format_guid_braced(piid), &arg_sigs);
        let buf = windows_core::imp::ConstBuffer::from_slice(sig.as_bytes());
        Ok(GUID::from_signature(buf))
    }

    fn async_type_args(&self, kind: TypeKind) -> Vec<TypeKind> {
        match kind {
            TypeKind::IAsyncActionWithProgress(idx) | TypeKind::IAsyncOperation(idx) => {
                vec![self.get_inner_type(idx)]
            }
            TypeKind::IAsyncOperationWithProgress(idx) => {
                let (t, p) = self.get_inner_type_pair(idx);
                vec![t, p]
            }
            _ => vec![],
        }
    }

    pub(crate) fn signature_string_kind(&self, kind: TypeKind) -> String {
        self.signature_string_kind_pure(kind, true)
            .expect("Type has no valid WinRT signature")
    }

    pub(crate) fn try_signature_string_kind(
        &self,
        kind: TypeKind,
    ) -> crate::result::Result<String> {
        self.signature_string_kind_pure(kind, true)
            .map_err(Self::invalid_signature)
    }

    /// Non-panicking human-readable type name for diagnostics and error messages.
    /// Uses the canonical WinRT signature when available, formats arrays as
    /// `<elem>[]`, and falls back to `Debug` for non-signature ABI kinds.
    pub(crate) fn display_name_kind(&self, kind: TypeKind) -> String {
        self.display_name_kind_inner(kind, 0)
    }

    fn display_name_kind_inner(&self, kind: TypeKind, depth: usize) -> String {
        if depth > 64 {
            return format!("{kind:?}");
        }
        if let Ok(sig) = self.signature_string_kind_pure(kind, true) {
            return sig;
        }
        match kind {
            TypeKind::Array(idx) => {
                format!(
                    "{}[]",
                    self.display_name_kind_inner(self.get_inner_type(idx), depth + 1)
                )
            }
            TypeKind::OutValue(idx) => {
                format!(
                    "out({})",
                    self.display_name_kind_inner(self.get_inner_type(idx), depth + 1)
                )
            }
            TypeKind::ArrayOfIUnknown => "IUnknown[]".to_string(),
            _ => format!("{kind:?}"),
        }
    }

    pub(crate) fn try_closed_signature_string_kind(
        &self,
        kind: TypeKind,
    ) -> crate::result::Result<String> {
        self.signature_string_kind_pure(kind, false)
            .map_err(Self::invalid_signature)
    }

    /// Pure-Rust signature formatter that never constructs `windows_core::Error`
    /// or disturbs thread-local `IErrorInfo`.
    fn signature_string_kind_pure(
        &self,
        kind: TypeKind,
        allow_open_generic: bool,
    ) -> Result<String, TypeKind> {
        if let Some(sig) = kind.signature() {
            return Ok(sig.into());
        }
        match kind {
            TypeKind::Interface(iid) => Ok(format_guid_braced(&iid)),
            TypeKind::Generic { piid, .. } if allow_open_generic => Ok(format_guid_braced(&piid)),
            TypeKind::Delegate(iid) => Ok(format!("delegate({})", format_guid_braced(&iid))),
            TypeKind::RuntimeClass(idx) => {
                let (name, default_interface) = self.get_runtime_class(idx);
                Ok(format!(
                    "rc({};{})",
                    name,
                    self.signature_string_kind_pure(default_interface, allow_open_generic)?
                ))
            }
            TypeKind::Parameterized(idx) => {
                let (generic_def, args) = self.get_parameterized(idx);
                let piid = if allow_open_generic {
                    match generic_def {
                        TypeKind::Generic { piid, arity } if arity as usize == args.len() => piid,
                        TypeKind::Interface(iid) => iid,
                        _ => return Err(kind),
                    }
                } else {
                    validated_parameterized_piid(generic_def, args.len()).ok_or(kind)?
                };
                let arg_sigs: Result<Vec<String>, TypeKind> = args
                    .iter()
                    .map(|a| self.signature_string_kind_pure(*a, allow_open_generic))
                    .collect();
                Ok(pinterface_signature_from_strings(
                    &format_guid_braced(&piid),
                    &arg_sigs?,
                ))
            }
            TypeKind::IAsyncAction => Ok(format_guid_braced(&IASYNC_ACTION)),
            TypeKind::IAsyncActionWithProgress(_) => self.pinterface_signature_pure(
                &IASYNC_ACTION_WITH_PROGRESS,
                &self.async_type_args(kind),
                allow_open_generic,
            ),
            TypeKind::IAsyncOperation(_) => self.pinterface_signature_pure(
                &IASYNC_OPERATION,
                &self.async_type_args(kind),
                allow_open_generic,
            ),
            TypeKind::IAsyncOperationWithProgress(_) => self.pinterface_signature_pure(
                &IASYNC_OPERATION_WITH_PROGRESS,
                &self.async_type_args(kind),
                allow_open_generic,
            ),
            TypeKind::Object => Ok("cinterface(IInspectable)".to_string()),
            TypeKind::HResult => Ok("i4".to_string()),
            TypeKind::Enum(idx) => {
                let name = self.get_enum_name(idx);
                let underlying = self
                    .signature_string_kind_pure(self.underlying_kind(kind), allow_open_generic)?;
                Ok(format!("enum({};{})", name, underlying))
            }
            TypeKind::Struct(idx) => {
                // Extract and release the structs read lock before recursing into
                // nested struct fields so Windows SRWLOCK cannot self-deadlock.
                let (name, field_kinds) = self.get_struct_name_and_fields(idx);
                let field_sigs: Result<Vec<String>, TypeKind> = field_kinds
                    .iter()
                    .map(|k| self.signature_string_kind_pure(*k, allow_open_generic))
                    .collect();
                Ok(format!("struct({};{})", name, field_sigs?.join(";")))
            }
            _ => Err(kind),
        }
    }

    fn pinterface_signature_pure(
        &self,
        piid: &GUID,
        type_args: &[TypeKind],
        allow_open_generic: bool,
    ) -> Result<String, TypeKind> {
        let arg_sigs: Result<Vec<String>, TypeKind> = type_args
            .iter()
            .map(|a| self.signature_string_kind_pure(*a, allow_open_generic))
            .collect();
        Ok(pinterface_signature_from_strings(
            &format_guid_braced(piid),
            &arg_sigs?,
        ))
    }

    pub(crate) fn iid_kind(&self, kind: TypeKind) -> Option<GUID> {
        if let Some(iid) = self.try_iid_kind_pure(kind) {
            return Some(iid);
        }
        // Permissive legacy fallback for open/malformed/zero-IID descriptors.
        // Fallible at every nesting level (never panics) and never populates the
        // validated IID caches so `try_iid_kind_pure` stays immune to cache
        // poisoning after an unrelated `.iid()` call.
        match kind {
            TypeKind::Interface(iid) | TypeKind::Delegate(iid) => Some(iid),
            TypeKind::RuntimeClass(idx) => {
                let (_, default_interface) = self.get_runtime_class(idx);
                self.iid_kind(default_interface)
            }
            TypeKind::IAsyncAction => Some(IASYNC_ACTION),
            TypeKind::Parameterized(idx) => {
                let (generic_def, args) = self.get_parameterized(idx);
                let piid = match generic_def {
                    TypeKind::Generic { piid, .. } | TypeKind::Interface(piid) => piid,
                    _ => return None,
                };
                self.compute_parameterized_iid_pure(&piid, &args, true).ok()
            }
            TypeKind::IAsyncOperation(idx) => {
                let inner = self.get_inner_type(idx);
                self.compute_parameterized_iid_pure(&IASYNC_OPERATION, &[inner], true)
                    .ok()
            }
            TypeKind::IAsyncActionWithProgress(idx) => {
                let inner = self.get_inner_type(idx);
                self.compute_parameterized_iid_pure(&IASYNC_ACTION_WITH_PROGRESS, &[inner], true)
                    .ok()
            }
            TypeKind::IAsyncOperationWithProgress(idx) => {
                let (result_type, progress_type) = self.get_inner_type_pair(idx);
                self.compute_parameterized_iid_pure(
                    &IASYNC_OPERATION_WITH_PROGRESS,
                    &[result_type, progress_type],
                    true,
                )
                .ok()
            }
            _ => None,
        }
    }

    /// Pure-Rust recursive check that `kind` is a valid, closed WinRT interface/delegate
    /// descriptor with non-zero IIDs/PIIDs, matching generic arity, and closed valid
    /// type arguments. Never constructs `windows_core::Error` or disturbs TLS `IErrorInfo`.
    fn is_valid_closed_interface_kind(&self, kind: TypeKind, depth: usize) -> bool {
        if depth > 64 {
            return false;
        }
        match kind {
            TypeKind::Interface(iid) | TypeKind::Delegate(iid) => iid != GUID::zeroed(),
            TypeKind::IAsyncAction => true,
            TypeKind::RuntimeClass(idx) => {
                let (_, default_interface) = self.get_runtime_class(idx);
                self.is_valid_closed_interface_kind(default_interface, depth + 1)
            }
            TypeKind::Parameterized(idx) => {
                let (generic_def, args) = self.get_parameterized(idx);
                validated_parameterized_piid(generic_def, args.len()).is_some()
                    && args
                        .iter()
                        .all(|arg| self.is_valid_closed_winrt_type_kind(*arg, depth + 1))
            }
            TypeKind::IAsyncOperation(idx) | TypeKind::IAsyncActionWithProgress(idx) => {
                let inner = self.get_inner_type(idx);
                self.is_valid_closed_winrt_type_kind(inner, depth + 1)
            }
            TypeKind::IAsyncOperationWithProgress(idx) => {
                let (result_type, progress_type) = self.get_inner_type_pair(idx);
                self.is_valid_closed_winrt_type_kind(result_type, depth + 1)
                    && self.is_valid_closed_winrt_type_kind(progress_type, depth + 1)
            }
            _ => false,
        }
    }

    /// Pure-Rust recursive check that `kind` is a valid, closed WinRT value or COM type
    /// (excluding arrays, open generics, `OutValue`, `ArrayOfIUnknown`, empty structs,
    /// structs with malformed fields, and zero/malformed COM IIDs).
    /// Never constructs `windows_core::Error` or disturbs TLS `IErrorInfo`.
    pub(crate) fn is_valid_closed_winrt_type_kind(&self, kind: TypeKind, depth: usize) -> bool {
        if depth > 64 {
            return false;
        }
        if kind.primitive_size().is_some() {
            return true;
        }
        match kind {
            TypeKind::HString | TypeKind::Object => true,
            kind if kind.is_com_pointer() => self.is_valid_closed_interface_kind(kind, depth),
            TypeKind::Struct(idx) => {
                if self.try_array_element_size_kind(kind).is_none() {
                    return false;
                }
                let (_, field_kinds) = self.get_struct_name_and_fields(idx);
                !field_kinds.is_empty()
                    && field_kinds
                        .iter()
                        .all(|field| self.is_valid_closed_winrt_type_kind(*field, depth + 1))
            }
            _ => false,
        }
    }

    /// Pure-Rust, non-panicking cached IID probe used during method preparation.
    ///
    /// Returns `None` for non-interface, zero-IID, or malformed/open parameterized types
    /// without constructing `windows_core::Error` or modifying thread-local `IErrorInfo`.
    /// Only validated, closed, non-zero IIDs are stored in the IID caches.
    pub(crate) fn try_iid_kind_pure(&self, kind: TypeKind) -> Option<GUID> {
        self.try_iid_kind_pure_depth(kind, 0)
    }

    fn try_iid_kind_pure_depth(&self, kind: TypeKind, depth: usize) -> Option<GUID> {
        if depth > 64 {
            return None;
        }
        match kind {
            TypeKind::Interface(iid) | TypeKind::Delegate(iid) => {
                (iid != GUID::zeroed()).then_some(iid)
            }
            TypeKind::RuntimeClass(idx) => {
                if let Some(iid) = self.get_cached_runtime_class_iid(idx) {
                    return (iid != GUID::zeroed()).then_some(iid);
                }
                let (_, default_interface) = self.get_runtime_class(idx);
                let iid = self.try_iid_kind_pure_depth(default_interface, depth + 1)?;
                Some(self.set_cached_runtime_class_iid(idx, iid))
            }
            TypeKind::IAsyncAction => Some(IASYNC_ACTION),
            TypeKind::Parameterized(idx) => {
                if let Some(iid) = self.get_cached_parameterized_iid(idx) {
                    return (iid != GUID::zeroed()).then_some(iid);
                }
                let (generic_def, args) = self.get_parameterized(idx);
                let piid = validated_parameterized_piid(generic_def, args.len())?;
                if !args
                    .iter()
                    .all(|arg| self.is_valid_closed_winrt_type_kind(*arg, depth + 1))
                {
                    return None;
                }
                let iid = self
                    .compute_parameterized_iid_pure(&piid, &args, false)
                    .ok()?;
                if iid == GUID::zeroed() {
                    return None;
                }
                Some(self.set_cached_parameterized_iid(idx, iid))
            }
            TypeKind::IAsyncOperation(idx) => {
                if let Some(iid) = self.get_cached_async_unary_iid(idx) {
                    return (iid != GUID::zeroed()).then_some(iid);
                }
                let inner = self.get_inner_type(idx);
                if !self.is_valid_closed_winrt_type_kind(inner, depth + 1) {
                    return None;
                }
                let iid = self
                    .compute_parameterized_iid_pure(&IASYNC_OPERATION, &[inner], false)
                    .ok()?;
                if iid == GUID::zeroed() {
                    return None;
                }
                Some(self.set_cached_async_unary_iid(idx, iid))
            }
            TypeKind::IAsyncActionWithProgress(idx) => {
                if let Some(iid) = self.get_cached_async_unary_iid(idx) {
                    return (iid != GUID::zeroed()).then_some(iid);
                }
                let inner = self.get_inner_type(idx);
                if !self.is_valid_closed_winrt_type_kind(inner, depth + 1) {
                    return None;
                }
                let iid = self
                    .compute_parameterized_iid_pure(&IASYNC_ACTION_WITH_PROGRESS, &[inner], false)
                    .ok()?;
                if iid == GUID::zeroed() {
                    return None;
                }
                Some(self.set_cached_async_unary_iid(idx, iid))
            }
            TypeKind::IAsyncOperationWithProgress(idx) => {
                if let Some(iid) = self.get_cached_async_pair_iid(idx) {
                    return (iid != GUID::zeroed()).then_some(iid);
                }
                let (result_type, progress_type) = self.get_inner_type_pair(idx);
                if !self.is_valid_closed_winrt_type_kind(result_type, depth + 1)
                    || !self.is_valid_closed_winrt_type_kind(progress_type, depth + 1)
                {
                    return None;
                }
                let iid = self
                    .compute_parameterized_iid_pure(
                        &IASYNC_OPERATION_WITH_PROGRESS,
                        &[result_type, progress_type],
                        false,
                    )
                    .ok()?;
                if iid == GUID::zeroed() {
                    return None;
                }
                Some(self.set_cached_async_pair_iid(idx, iid))
            }
            _ => None,
        }
    }

    fn invalid_signature(kind: TypeKind) -> crate::result::Error {
        crate::result::Error::WindowsError(windows_core::Error::new(
            windows_core::HRESULT(0x80070057u32 as i32),
            format!("Type {kind:?} has no valid WinRT signature"),
        ))
    }

    pub(crate) fn completed_handler_iid_kind(&self, kind: TypeKind) -> Option<GUID> {
        match kind {
            TypeKind::IAsyncAction => Some(ASYNC_ACTION_COMPLETED_HANDLER),
            TypeKind::IAsyncOperation(idx) => {
                if let Some(iid) = self.get_cached_async_unary_completed_handler_iid(idx) {
                    return Some(iid);
                }
                let inner = self.get_inner_type(idx);
                let iid =
                    self.compute_parameterized_iid(&ASYNC_OPERATION_COMPLETED_HANDLER, &[inner]);
                Some(self.set_cached_async_unary_completed_handler_iid(idx, iid))
            }
            TypeKind::IAsyncActionWithProgress(idx) => {
                if let Some(iid) = self.get_cached_async_unary_completed_handler_iid(idx) {
                    return Some(iid);
                }
                let inner = self.get_inner_type(idx);
                let iid = self.compute_parameterized_iid(
                    &ASYNC_ACTION_WITH_PROGRESS_COMPLETED_HANDLER,
                    &[inner],
                );
                Some(self.set_cached_async_unary_completed_handler_iid(idx, iid))
            }
            TypeKind::IAsyncOperationWithProgress(idx) => {
                if let Some(iid) = self.get_cached_async_pair_completed_handler_iid(idx) {
                    return Some(iid);
                }
                let (result_type, progress_type) = self.get_inner_type_pair(idx);
                let iid = self.compute_parameterized_iid(
                    &ASYNC_OPERATION_WITH_PROGRESS_COMPLETED_HANDLER,
                    &[result_type, progress_type],
                );
                Some(self.set_cached_async_pair_completed_handler_iid(idx, iid))
            }
            _ => None,
        }
    }

    pub(crate) fn progress_handler_iid_kind(&self, kind: TypeKind) -> Option<GUID> {
        // Progress handler type args:
        // - IAsyncActionWithProgress<P>: handler is AsyncActionProgressHandler<P> → [P]
        // - IAsyncOperationWithProgress<T,P>: handler is AsyncOperationProgressHandler<T,P> → [T, P]
        match kind {
            TypeKind::IAsyncActionWithProgress(idx) => {
                if let Some(iid) = self.get_cached_async_unary_progress_handler_iid(idx) {
                    return Some(iid);
                }
                let inner = self.get_inner_type(idx);
                let iid = self.compute_parameterized_iid(&ASYNC_ACTION_PROGRESS_HANDLER, &[inner]);
                Some(self.set_cached_async_unary_progress_handler_iid(idx, iid))
            }
            TypeKind::IAsyncOperationWithProgress(idx) => {
                if let Some(iid) = self.get_cached_async_pair_progress_handler_iid(idx) {
                    return Some(iid);
                }
                let (result_type, progress_type) = self.get_inner_type_pair(idx);
                let iid = self.compute_parameterized_iid(
                    &ASYNC_OPERATION_PROGRESS_HANDLER,
                    &[result_type, progress_type],
                );
                Some(self.set_cached_async_pair_progress_handler_iid(idx, iid))
            }
            _ => None,
        }
    }
}

const IREFERENCE_ARRAY: GUID = GUID::from_u128(0x61c17707_2d65_11e0_9ae8_d48564015472);
const EVENT_HANDLER: GUID = GUID::from_u128(0x9de1c535_6ae1_11e0_84e1_18a905bcc53f);
const TYPED_EVENT_HANDLER: GUID = GUID::from_u128(0x9de1c534_6ae1_11e0_84e1_18a905bcc53f);
const IOBSERVABLE_MAP: GUID = GUID::from_u128(0x65df2bf5_bf39_41b5_aebc_5a9d865e472b);
const MAP_CHANGED_EVENT_HANDLER: GUID = GUID::from_u128(0x179517f3_94ee_41f8_bddc_768a895544f3);
const IMAP_CHANGED_EVENT_ARGS: GUID = GUID::from_u128(0x9939f4df_050a_4c0f_aa60_77075f9c4777);

/// Authoritative generic parameter count for built-in WinRT generic PIIDs
/// (`Windows.Foundation` / `Windows.Foundation.Collections`), and `Some(0)` for
/// built-in non-generic WinRT IIDs that cannot be parameterized.
///
/// Returns `None` for third-party / unknown PIIDs so they continue to validate
/// against their own declared arity.
fn known_generic_piid_arity(piid: GUID) -> Option<usize> {
    match piid {
        // Non-generic built-in WinRT interfaces (cannot be parameterized).
        IASYNC_ACTION | ASYNC_ACTION_COMPLETED_HANDLER | IVECTOR_CHANGED_EVENT_ARGS => Some(0),
        // 1-argument built-in WinRT generic interfaces and delegates.
        IITERABLE
        | IITERATOR
        | IVECTOR
        | IVECTOR_VIEW
        | IOBSERVABLE_VECTOR
        | VECTOR_CHANGED_EVENT_HANDLER
        | IREFERENCE
        | IREFERENCE_ARRAY
        | EVENT_HANDLER
        | IMAP_CHANGED_EVENT_ARGS
        | IASYNC_OPERATION
        | IASYNC_ACTION_WITH_PROGRESS
        | ASYNC_OPERATION_COMPLETED_HANDLER
        | ASYNC_ACTION_PROGRESS_HANDLER
        | ASYNC_ACTION_WITH_PROGRESS_COMPLETED_HANDLER => Some(1),
        // 2-argument built-in WinRT generic interfaces and delegates.
        IMAP
        | IMAP_VIEW
        | IOBSERVABLE_MAP
        | IKEY_VALUE_PAIR
        | MAP_CHANGED_EVENT_HANDLER
        | TYPED_EVENT_HANDLER
        | IASYNC_OPERATION_WITH_PROGRESS
        | ASYNC_OPERATION_PROGRESS_HANDLER
        | ASYNC_OPERATION_WITH_PROGRESS_COMPLETED_HANDLER => Some(2),
        _ => None,
    }
}

/// Validate the base generic definition and argument count of a `Parameterized`
/// descriptor, returning its non-zero PIID when valid.
///
/// Enforces:
/// - `arg_count > 0`
/// - `piid != GUID::zeroed()`
/// - for `TypeKind::Generic { piid, arity }`, `arity as usize == arg_count`
/// - for any known built-in WinRT PIID (whether spelled as `Generic` or
///   `Interface`), `arg_count` matches [`known_generic_piid_arity`].
fn validated_parameterized_piid(generic_def: TypeKind, arg_count: usize) -> Option<GUID> {
    if arg_count == 0 {
        return None;
    }
    let piid = match generic_def {
        TypeKind::Generic { piid, arity } if arity as usize == arg_count => piid,
        TypeKind::Interface(piid) => piid,
        _ => return None,
    };
    if piid == GUID::zeroed() {
        return None;
    }
    if !known_generic_piid_arity(piid).is_none_or(|expected| expected == arg_count) {
        return None;
    }
    Some(piid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use windows_core::{HSTRING, Interface};

    #[test]
    fn parameterized_iid_caches_sha1_and_distinguishes_char16_from_u16() {
        let table = MetadataTable::new();
        let ivector_gen = table.generic(IVECTOR, 1);

        let ivector_str = table.parameterized(&ivector_gen, &[table.hstring()]);
        reset_parameterized_iid_hash_count();
        let first = ivector_str.iid().unwrap();
        assert_eq!(
            first,
            <windows_collections::IVector<HSTRING> as Interface>::IID
        );
        assert_eq!(parameterized_iid_hash_count(), 1);

        // Repeated calls must hit the OnceLock cache without re-running SHA-1.
        for _ in 0..32 {
            assert_eq!(ivector_str.iid().unwrap(), first);
        }
        assert_eq!(parameterized_iid_hash_count(), 1);

        // Deduplicated parameterized registrations share the cached OnceLock entry.
        let ivector_str_dup = table.parameterized(&ivector_gen, &[table.hstring()]);
        assert_eq!(ivector_str_dup.kind(), ivector_str.kind());
        assert_eq!(ivector_str_dup.iid().unwrap(), first);
        assert_eq!(parameterized_iid_hash_count(), 1);

        // Char16 (c2) and UInt16 (u2) must remain strictly distinct in dedup and IID hashing.
        let ivector_char16 = table.parameterized(&ivector_gen, &[table.char16_type()]);
        let ivector_u16 = table.parameterized(&ivector_gen, &[table.u16_type()]);
        assert_ne!(ivector_char16.kind(), ivector_u16.kind());
        assert_ne!(
            ivector_char16.signature_string(),
            ivector_u16.signature_string()
        );
        assert!(ivector_char16.signature_string().ends_with(";c2)"));
        assert!(ivector_u16.signature_string().ends_with(";u2)"));

        reset_parameterized_iid_hash_count();
        let char16_iid = ivector_char16.iid().unwrap();
        let u16_iid = ivector_u16.iid().unwrap();
        assert_ne!(char16_iid, u16_iid);
        assert_eq!(
            u16_iid,
            <windows_collections::IVector<u16> as Interface>::IID
        );
        assert_eq!(parameterized_iid_hash_count(), 2);

        for _ in 0..16 {
            assert_eq!(ivector_char16.iid().unwrap(), char16_iid);
            assert_eq!(ivector_u16.iid().unwrap(), u16_iid);
        }
        assert_eq!(parameterized_iid_hash_count(), 2);
    }

    #[test]
    fn runtime_class_and_async_iids_and_handlers_are_cached() {
        let table = MetadataTable::new();

        // Direct-interface RuntimeClass pre-populates default_iid (zero hashes).
        let direct_iid = GUID::from_u128(0xaba0fb95_4398_489d_8e44_e6130927011f);
        let dev_info = table.runtime_class(
            "Windows.Devices.Enumeration.DeviceInformation".into(),
            &table.interface(direct_iid),
        );
        reset_parameterized_iid_hash_count();
        assert_eq!(dev_info.iid(), Some(direct_iid));
        assert_eq!(parameterized_iid_hash_count(), 0);

        // RuntimeClass with parameterized default interface caches its resolved IID.
        let vector_view = table.parameterized(&table.generic(IVECTOR_VIEW, 1), &[dev_info]);
        let collection = table.runtime_class(
            "Windows.Devices.Enumeration.DeviceInformationCollection".into(),
            &vector_view,
        );
        reset_parameterized_iid_hash_count();
        let rc_iid = collection.iid().unwrap();
        assert_eq!(rc_iid, vector_view.iid().unwrap());
        assert_eq!(parameterized_iid_hash_count(), 1);
        for _ in 0..16 {
            assert_eq!(collection.iid().unwrap(), rc_iid);
        }
        assert_eq!(parameterized_iid_hash_count(), 1);

        // IAsyncOperation<HSTRING> caches both interface IID and completed handler IID.
        let op = table.async_operation(&table.hstring());
        reset_parameterized_iid_hash_count();
        let op_iid = op.iid().unwrap();
        let op_completed = op.completed_handler_iid().unwrap();
        assert_eq!(
            op_iid,
            <windows_future::IAsyncOperation<HSTRING> as Interface>::IID
        );
        assert_eq!(
            op_completed,
            <windows_future::AsyncOperationCompletedHandler<HSTRING> as Interface>::IID
        );
        assert_eq!(parameterized_iid_hash_count(), 2);
        for _ in 0..16 {
            assert_eq!(op.iid().unwrap(), op_iid);
            assert_eq!(op.completed_handler_iid().unwrap(), op_completed);
        }
        assert_eq!(parameterized_iid_hash_count(), 2);

        // IAsyncOperation<u32> and IAsyncActionWithProgress<u32> must not collide.
        let op_u32 = table.async_operation(&table.u32_type());
        let act_prog_u32 = table.async_action_with_progress(&table.u32_type());
        reset_parameterized_iid_hash_count();
        let op_u32_iid = op_u32.iid().unwrap();
        let act_prog_iid = act_prog_u32.iid().unwrap();
        let act_prog_completed = act_prog_u32.completed_handler_iid().unwrap();
        let act_prog_progress = act_prog_u32.progress_handler_iid().unwrap();
        assert_ne!(op_u32_iid, act_prog_iid);
        assert_eq!(
            act_prog_iid,
            <windows_future::IAsyncActionWithProgress<u32> as Interface>::IID
        );
        assert_eq!(
            act_prog_completed,
            <windows_future::AsyncActionWithProgressCompletedHandler<u32> as Interface>::IID
        );
        assert_eq!(
            act_prog_progress,
            <windows_future::AsyncActionProgressHandler<u32> as Interface>::IID
        );
        assert_eq!(parameterized_iid_hash_count(), 4);
        for _ in 0..16 {
            assert_eq!(op_u32.iid().unwrap(), op_u32_iid);
            assert_eq!(act_prog_u32.iid().unwrap(), act_prog_iid);
            assert_eq!(
                act_prog_u32.completed_handler_iid().unwrap(),
                act_prog_completed
            );
            assert_eq!(
                act_prog_u32.progress_handler_iid().unwrap(),
                act_prog_progress
            );
        }
        assert_eq!(parameterized_iid_hash_count(), 4);

        // IAsyncOperationWithProgress<u64, u32> caches all three IIDs.
        let op_prog = table.async_operation_with_progress(&table.u64_type(), &table.u32_type());
        reset_parameterized_iid_hash_count();
        let op_prog_iid = op_prog.iid().unwrap();
        let op_prog_completed = op_prog.completed_handler_iid().unwrap();
        let op_prog_progress = op_prog.progress_handler_iid().unwrap();
        assert_eq!(
            op_prog_iid,
            <windows_future::IAsyncOperationWithProgress<u64, u32> as Interface>::IID
        );
        assert_eq!(
            op_prog_completed,
            <windows_future::AsyncOperationWithProgressCompletedHandler<u64, u32> as Interface>::IID
        );
        assert_eq!(
            op_prog_progress,
            <windows_future::AsyncOperationProgressHandler<u64, u32> as Interface>::IID
        );
        assert_eq!(parameterized_iid_hash_count(), 3);
        for _ in 0..16 {
            assert_eq!(op_prog.iid().unwrap(), op_prog_iid);
            assert_eq!(op_prog.completed_handler_iid().unwrap(), op_prog_completed);
            assert_eq!(op_prog.progress_handler_iid().unwrap(), op_prog_progress);
        }
        assert_eq!(parameterized_iid_hash_count(), 3);
    }

    #[test]
    fn concurrent_nested_parameterized_iids_and_registrations_do_not_deadlock() {
        let table = MetadataTable::new();
        let kvp = table.parameterized(
            &table.generic(IKEY_VALUE_PAIR, 2),
            &[table.hstring(), table.object()],
        );
        let iterable = table.parameterized(&table.generic(IITERABLE, 1), &[kvp]);
        let barrier = Arc::new(Barrier::new(8));
        let expected = iterable.iid().unwrap();

        let mut threads = Vec::new();
        for _ in 0..4 {
            let iterable = iterable.clone();
            let barrier = Arc::clone(&barrier);
            threads.push(std::thread::spawn(move || {
                barrier.wait();
                for _ in 0..256 {
                    assert_eq!(iterable.iid().unwrap(), expected);
                }
            }));
        }
        for writer in 0..4u32 {
            let table = Arc::clone(&table);
            let barrier = Arc::clone(&barrier);
            threads.push(std::thread::spawn(move || {
                barrier.wait();
                for i in 0..64u32 {
                    let g = table.generic(
                        GUID::from_u128(
                            0x1000_0000_0000_0000_0000_0000_0000_0000
                                + ((writer as u128) << 16)
                                + i as u128,
                        ),
                        1,
                    );
                    let p = table.parameterized(&g, &[table.u32_type()]);
                    assert!(p.iid().is_some());
                }
            }));
        }
        for t in threads {
            t.join().unwrap();
        }
    }

    #[test]
    fn registering_invalid_parameterized_array_method_preserves_tls_error_info() {
        use windows::Win32::System::Com::IErrorInfo;
        use windows::Win32::System::Ole::ICreateErrorInfo;
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
        use windows_core::PCWSTR;

        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };

        // Install a sentinel IErrorInfo on the current thread.
        let sentinel = crate::com::create_error_info().expect("CreateErrorInfo");
        let creator: ICreateErrorInfo = sentinel
            .as_object()
            .unwrap()
            .cast()
            .expect("QI ICreateErrorInfo");
        let source_wide: Vec<u16> = "DynWinRT.P1.SentinelSource\0".encode_utf16().collect();
        let desc_wide: Vec<u16> = "DynWinRT.P1.SentinelDescription\0".encode_utf16().collect();
        unsafe {
            creator.SetSource(PCWSTR(source_wide.as_ptr())).unwrap();
            creator.SetDescription(PCWSTR(desc_wide.as_ptr())).unwrap();
        }
        crate::com::set_error_info(Some(&sentinel)).expect("SetErrorInfo sentinel");

        let table = MetadataTable::new();
        let generic_1 = table.generic(IVECTOR, 1);
        // Malformed arity (0 args for arity-1 generic).
        let bad_arity = table.parameterized(&generic_1, &[]);
        // Invalid type argument (WinRT array inside a parameterized interface).
        let bad_arg = table.parameterized(&generic_1, &[table.array(&table.i32_type())]);
        // Invalid async result type (array inside IAsyncOperation).
        let bad_async = table.async_operation(&table.array(&table.u32_type()));

        // Direct pure probe returns None without touching IErrorInfo.
        assert_eq!(table.try_iid_kind_pure(bad_arity.kind()), None);
        assert_eq!(table.try_iid_kind_pure(bad_arg.kind()), None);
        assert_eq!(table.try_iid_kind_pure(bad_async.kind()), None);

        // Register methods taking direct and array forms of these malformed parameterized types
        // (exercises both AbiMethodSignature::add_in_type and build_prepared under the write lock).
        let iface_iid = GUID::from_u128(0x5555_6666_7777_8888_9999_aaaa_bbbb_cccc);
        let iface = table
            .register_interface("ITlsErrorInfoProbe", iface_iid)
            .add_method(
                "BadArrayArg",
                crate::MethodSignature::new(&table).add_in(table.array(&bad_arg)),
            )
            .add_method(
                "BadArityArray",
                crate::MethodSignature::new(&table).add_in(table.array(&bad_arity)),
            )
            .add_method(
                "BadDirectParam",
                crate::MethodSignature::new(&table).add_in(bad_arg.clone()),
            )
            .add_method(
                "BadAsyncArray",
                crate::MethodSignature::new(&table).add_in(table.array(&bad_async)),
            );
        assert!(iface.method(6).is_some());
        assert!(iface.method(7).is_some());
        assert!(iface.method(8).is_some());
        assert!(iface.method(9).is_some());

        // Thread-local IErrorInfo must still be the exact sentinel we installed.
        let preserved = crate::com::get_error_info()
            .expect("GetErrorInfo")
            .expect("sentinel IErrorInfo must not be cleared or overwritten");
        assert!(preserved.same_object(&sentinel).unwrap());
        let info: IErrorInfo = preserved.as_object().unwrap().cast().unwrap();
        assert_eq!(
            unsafe { info.GetSource() }.unwrap().to_string(),
            "DynWinRT.P1.SentinelSource"
        );
        assert_eq!(
            unsafe { info.GetDescription() }.unwrap().to_string(),
            "DynWinRT.P1.SentinelDescription"
        );
    }

    #[test]
    fn display_name_and_try_signature_string_never_panic_on_non_signature_kinds() {
        let table = MetadataTable::new();
        assert_eq!(table.i32_type().display_name(), "i4");
        assert_eq!(table.hstring().display_name(), "string");
        assert_eq!(table.hstring().try_signature_string().unwrap(), "string");

        let str_arr = table.array(&table.hstring());
        assert!(str_arr.try_signature_string().is_err());
        assert_eq!(str_arr.display_name(), "string[]");

        let nested_arr = table.array(&table.array(&table.i32_type()));
        assert!(nested_arr.try_signature_string().is_err());
        assert_eq!(nested_arr.display_name(), "i4[][]");

        let out_val = table.out_value(&table.u32_type());
        assert!(out_val.try_signature_string().is_err());
        assert_eq!(out_val.display_name(), "out(u4)");

        let arr_unk = table.make(TypeKind::ArrayOfIUnknown);
        assert!(arr_unk.try_signature_string().is_err());
        assert_eq!(arr_unk.display_name(), "IUnknown[]");

        let bad_param = table.parameterized(&table.generic(IVECTOR, 1), &[str_arr]);
        assert!(bad_param.try_signature_string().is_err());
        assert!(!bad_param.display_name().is_empty());
    }

    #[test]
    fn known_builtin_generic_piids_enforce_authoritative_arity_and_allow_third_party_generics() {
        let table = MetadataTable::new();

        // Host-shaped wrong-arity descriptors (declared arity == supplied args.len(),
        // as constructed by Python/JS `parameterized(piid, args)`) and interface-base
        // spellings must be rejected both cold and after permissive `.iid()`.
        let wrong_1arg_with_2 = [
            IITERABLE,
            IITERATOR,
            IVECTOR,
            IVECTOR_VIEW,
            IOBSERVABLE_VECTOR,
            VECTOR_CHANGED_EVENT_HANDLER,
            IREFERENCE,
            IREFERENCE_ARRAY,
            EVENT_HANDLER,
            IMAP_CHANGED_EVENT_ARGS,
            IASYNC_OPERATION,
            IASYNC_ACTION_WITH_PROGRESS,
            ASYNC_OPERATION_COMPLETED_HANDLER,
            ASYNC_ACTION_PROGRESS_HANDLER,
            ASYNC_ACTION_WITH_PROGRESS_COMPLETED_HANDLER,
        ];
        for piid in wrong_1arg_with_2 {
            assert_eq!(known_generic_piid_arity(piid), Some(1));
            for base in [table.generic(piid, 2), table.interface(piid)] {
                let bad = table.parameterized(&base, &[table.i32_type(), table.u32_type()]);
                assert_eq!(table.try_iid_kind_pure(bad.kind()), None);
                assert!(!table.is_valid_closed_winrt_type_kind(bad.kind(), 0));
                assert!(table.try_closed_signature_string_kind(bad.kind()).is_err());
                // Warming legacy `.iid()` must not poison the validated cache.
                assert!(bad.iid().is_some());
                assert_eq!(table.try_iid_kind_pure(bad.kind()), None);
                assert!(!table.is_valid_closed_winrt_type_kind(bad.kind(), 0));
            }
            // Valid 1-arg instantiation succeeds.
            let ok = table.parameterized(&table.generic(piid, 1), &[table.i32_type()]);
            assert!(table.try_iid_kind_pure(ok.kind()).is_some());
            assert!(table.is_valid_closed_winrt_type_kind(ok.kind(), 0));
            assert!(table.try_closed_signature_string_kind(ok.kind()).is_ok());
        }

        let wrong_2arg_with_1_or_3 = [
            IMAP,
            IMAP_VIEW,
            IOBSERVABLE_MAP,
            IKEY_VALUE_PAIR,
            MAP_CHANGED_EVENT_HANDLER,
            TYPED_EVENT_HANDLER,
            IASYNC_OPERATION_WITH_PROGRESS,
            ASYNC_OPERATION_PROGRESS_HANDLER,
            ASYNC_OPERATION_WITH_PROGRESS_COMPLETED_HANDLER,
        ];
        for piid in wrong_2arg_with_1_or_3 {
            assert_eq!(known_generic_piid_arity(piid), Some(2));
            for base in [table.generic(piid, 1), table.interface(piid)] {
                let bad_1 = table.parameterized(&base, &[table.i32_type()]);
                assert_eq!(table.try_iid_kind_pure(bad_1.kind()), None);
                assert!(!table.is_valid_closed_winrt_type_kind(bad_1.kind(), 0));
                assert!(bad_1.iid().is_some());
                assert_eq!(table.try_iid_kind_pure(bad_1.kind()), None);
            }
            let bad_3 = table.parameterized(
                &table.generic(piid, 3),
                &[table.i32_type(), table.i32_type(), table.i32_type()],
            );
            assert_eq!(table.try_iid_kind_pure(bad_3.kind()), None);
            assert!(bad_3.iid().is_some());
            assert_eq!(table.try_iid_kind_pure(bad_3.kind()), None);

            // Valid 2-arg instantiation succeeds.
            let ok = table.parameterized(
                &table.generic(piid, 2),
                &[table.hstring(), table.i32_type()],
            );
            assert!(table.try_iid_kind_pure(ok.kind()).is_some());
            assert!(table.is_valid_closed_winrt_type_kind(ok.kind(), 0));
            assert!(table.try_closed_signature_string_kind(ok.kind()).is_ok());
        }

        // Built-in non-generic WinRT IIDs cannot be parameterized.
        for non_generic in [
            IASYNC_ACTION,
            ASYNC_ACTION_COMPLETED_HANDLER,
            IVECTOR_CHANGED_EVENT_ARGS,
        ] {
            assert_eq!(known_generic_piid_arity(non_generic), Some(0));
            let bad = table.parameterized(&table.generic(non_generic, 1), &[table.i32_type()]);
            assert_eq!(table.try_iid_kind_pure(bad.kind()), None);
            assert!(!table.is_valid_closed_winrt_type_kind(bad.kind(), 0));
            assert!(bad.iid().is_some());
            assert_eq!(table.try_iid_kind_pure(bad.kind()), None);
        }

        // Third-party custom generic PIIDs continue working with their own declared arities,
        // while still rejecting mismatched declared vs supplied counts.
        let custom_piid = GUID::from_u128(0xabcd_1234_5678_90ab_cdef_0123_4567_89ab);
        assert_eq!(known_generic_piid_arity(custom_piid), None);
        let custom_ok = table.parameterized(
            &table.generic(custom_piid, 2),
            &[table.i32_type(), table.u32_type()],
        );
        assert!(table.try_iid_kind_pure(custom_ok.kind()).is_some());
        assert!(table.is_valid_closed_winrt_type_kind(custom_ok.kind(), 0));
        assert!(
            table
                .try_closed_signature_string_kind(custom_ok.kind())
                .is_ok()
        );

        let custom_mismatch =
            table.parameterized(&table.generic(custom_piid, 2), &[table.i32_type()]);
        assert_eq!(table.try_iid_kind_pure(custom_mismatch.kind()), None);
        assert!(!table.is_valid_closed_winrt_type_kind(custom_mismatch.kind(), 0));

        // Nested wrong-arity, array-leaf, and invalid-base descriptors must NEVER panic on
        // public `.iid()`, while still failing strict `try_iid_kind_pure` / closed checks
        // both before and after calling `.iid()`.
        let u = table.i32_type();
        let bad = table.parameterized(&table.generic(IVECTOR, 2), &[u.clone(), u.clone()]);
        let wrap = |t: &crate::TypeHandle| {
            table.parameterized(&table.generic(IVECTOR, 1), std::slice::from_ref(t))
        };
        let wrap1 = wrap(&bad);
        let wrap2 = wrap(&wrap1);
        let struct_with_bad = table.struct_type("Test.NestedBadInStruct", &[bad.clone()]);
        let wrap_struct_bad = wrap(&struct_with_bad);
        let async_wrap_bad = table.async_operation(&wrap1);
        let async_prog_wrap_bad = table.async_action_with_progress(&wrap1);
        let async_op_prog_wrap_bad = table.async_operation_with_progress(&u, &wrap1);
        let rc_wrap_bad = table.runtime_class("Test.NestedBadRc".into(), &wrap2);
        let bad_array_leaf = table.parameterized(&table.generic(IVECTOR, 1), &[table.array(&u)]);
        let wrap_array_leaf = wrap(&bad_array_leaf);
        let bad_base = table.parameterized(&u, std::slice::from_ref(&u));
        let wrap_bad_base = wrap(&bad_base);

        // Permissive nested wrong-arity descriptors compute an uncached fallback IID without panicking.
        for nested_permissive in [
            &wrap1,
            &wrap2,
            &wrap_struct_bad,
            &async_wrap_bad,
            &async_prog_wrap_bad,
            &async_op_prog_wrap_bad,
            &rc_wrap_bad,
        ] {
            assert_eq!(table.try_iid_kind_pure(nested_permissive.kind()), None);
            assert!(!table.is_valid_closed_winrt_type_kind(nested_permissive.kind(), 0));
            assert!(
                table
                    .try_closed_signature_string_kind(nested_permissive.kind())
                    .is_err()
            );
            assert!(nested_permissive.iid().is_some());
            // Cache remains unpoisoned after `.iid()`.
            assert_eq!(table.try_iid_kind_pure(nested_permissive.kind()), None);
            assert!(!table.is_valid_closed_winrt_type_kind(nested_permissive.kind(), 0));
        }

        // Unformattable / invalid-base descriptors return `None` from `.iid()` without panicking.
        for unformattable in [&bad_array_leaf, &wrap_array_leaf, &bad_base, &wrap_bad_base] {
            assert_eq!(table.try_iid_kind_pure(unformattable.kind()), None);
            assert!(!table.is_valid_closed_winrt_type_kind(unformattable.kind(), 0));
            assert_eq!(unformattable.iid(), None);
            assert_eq!(table.try_iid_kind_pure(unformattable.kind()), None);
        }
    }
}
