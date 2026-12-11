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
        self.try_compute_parameterized_iid(piid, type_args)
            .expect("Type has no valid WinRT signature")
    }

    pub(crate) fn try_compute_parameterized_iid(
        &self,
        piid: &GUID,
        type_args: &[TypeKind],
    ) -> crate::result::Result<GUID> {
        #[cfg(test)]
        PARAMETERIZED_IID_HASHES.set(PARAMETERIZED_IID_HASHES.get() + 1);

        let arg_sigs: crate::result::Result<Vec<String>> = type_args
            .iter()
            .map(|a| self.try_signature_string_kind(*a))
            .collect();
        let sig = pinterface_signature_from_strings(&format_guid_braced(piid), &arg_sigs?);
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
        self.try_signature_string_kind(kind)
            .expect("Type has no valid WinRT signature")
    }

    pub(crate) fn try_signature_string_kind(
        &self,
        kind: TypeKind,
    ) -> crate::result::Result<String> {
        self.try_signature_string_kind_impl(kind, true)
    }

    pub(crate) fn try_closed_signature_string_kind(
        &self,
        kind: TypeKind,
    ) -> crate::result::Result<String> {
        self.try_signature_string_kind_impl(kind, false)
    }

    fn try_signature_string_kind_impl(
        &self,
        kind: TypeKind,
        allow_open_generic: bool,
    ) -> crate::result::Result<String> {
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
                    self.try_signature_string_kind_impl(default_interface, false)?
                ))
            }
            TypeKind::Parameterized(idx) => {
                let (generic_def, args) = self.get_parameterized(idx);
                let piid = match generic_def {
                    TypeKind::Generic { piid, arity } if arity as usize == args.len() => piid,
                    TypeKind::Interface(iid) => iid,
                    _ => return Err(Self::invalid_signature(kind)),
                };
                let arg_sigs: crate::result::Result<Vec<String>> = args
                    .iter()
                    .map(|a| self.try_signature_string_kind_impl(*a, false))
                    .collect();
                Ok(pinterface_signature_from_strings(
                    &format_guid_braced(&piid),
                    &arg_sigs?,
                ))
            }
            TypeKind::IAsyncAction => Ok(format_guid_braced(&IASYNC_ACTION)),
            TypeKind::IAsyncActionWithProgress(_) => self.try_pinterface_signature(
                &IASYNC_ACTION_WITH_PROGRESS,
                &self.async_type_args(kind),
            ),
            TypeKind::IAsyncOperation(_) => {
                self.try_pinterface_signature(&IASYNC_OPERATION, &self.async_type_args(kind))
            }
            TypeKind::IAsyncOperationWithProgress(_) => self.try_pinterface_signature(
                &IASYNC_OPERATION_WITH_PROGRESS,
                &self.async_type_args(kind),
            ),
            TypeKind::Object => Ok("cinterface(IInspectable)".to_string()),
            TypeKind::HResult => Ok("i4".to_string()),
            TypeKind::Enum(idx) => {
                let name = self.get_enum_name(idx);
                let underlying =
                    self.try_signature_string_kind_impl(self.underlying_kind(kind), false)?;
                Ok(format!("enum({};{})", name, underlying))
            }
            TypeKind::Struct(idx) => {
                // Extract and release the structs read lock before recursing into
                // nested struct fields so Windows SRWLOCK cannot self-deadlock.
                let (name, field_kinds) = self.get_struct_name_and_fields(idx);
                let field_sigs: crate::result::Result<Vec<String>> = field_kinds
                    .iter()
                    .map(|k| self.try_signature_string_kind_impl(*k, false))
                    .collect();
                Ok(format!("struct({};{})", name, field_sigs?.join(";")))
            }
            _ => Err(Self::invalid_signature(kind)),
        }
    }

    fn try_pinterface_signature(
        &self,
        piid: &GUID,
        type_args: &[TypeKind],
    ) -> crate::result::Result<String> {
        let arg_sigs: crate::result::Result<Vec<String>> = type_args
            .iter()
            .map(|a| self.try_signature_string_kind_impl(*a, false))
            .collect();
        Ok(pinterface_signature_from_strings(
            &format_guid_braced(piid),
            &arg_sigs?,
        ))
    }

    pub(crate) fn iid_kind(&self, kind: TypeKind) -> Option<GUID> {
        match kind {
            TypeKind::Interface(iid) | TypeKind::Delegate(iid) => Some(iid),
            TypeKind::RuntimeClass(idx) => {
                if let Some(iid) = self.get_cached_runtime_class_iid(idx) {
                    return Some(iid);
                }
                let (_, default_interface) = self.get_runtime_class(idx);
                let iid = self.iid_kind(default_interface)?;
                Some(self.set_cached_runtime_class_iid(idx, iid))
            }
            TypeKind::IAsyncAction => Some(IASYNC_ACTION),
            TypeKind::Parameterized(idx) => {
                if let Some(iid) = self.get_cached_parameterized_iid(idx) {
                    return Some(iid);
                }
                let (generic_def, args) = self.get_parameterized(idx);
                let piid = match generic_def {
                    TypeKind::Generic { piid, .. } | TypeKind::Interface(piid) => piid,
                    _ => panic!("Parameterized base must be Generic or Interface"),
                };
                let iid = self.compute_parameterized_iid(&piid, &args);
                Some(self.set_cached_parameterized_iid(idx, iid))
            }
            TypeKind::IAsyncOperation(idx) => {
                if let Some(iid) = self.get_cached_async_unary_iid(idx) {
                    return Some(iid);
                }
                let inner = self.get_inner_type(idx);
                let iid = self.compute_parameterized_iid(&IASYNC_OPERATION, &[inner]);
                Some(self.set_cached_async_unary_iid(idx, iid))
            }
            TypeKind::IAsyncActionWithProgress(idx) => {
                if let Some(iid) = self.get_cached_async_unary_iid(idx) {
                    return Some(iid);
                }
                let inner = self.get_inner_type(idx);
                let iid = self.compute_parameterized_iid(&IASYNC_ACTION_WITH_PROGRESS, &[inner]);
                Some(self.set_cached_async_unary_iid(idx, iid))
            }
            TypeKind::IAsyncOperationWithProgress(idx) => {
                if let Some(iid) = self.get_cached_async_pair_iid(idx) {
                    return Some(iid);
                }
                let (result_type, progress_type) = self.get_inner_type_pair(idx);
                let iid = self.compute_parameterized_iid(
                    &IASYNC_OPERATION_WITH_PROGRESS,
                    &[result_type, progress_type],
                );
                Some(self.set_cached_async_pair_iid(idx, iid))
            }
            _ => None,
        }
    }

    /// Non-panicking cached IID lookup used during method preparation so malformed
    /// parameterized types fail closed instead of panicking at signature build time.
    pub(crate) fn try_iid_kind(&self, kind: TypeKind) -> crate::result::Result<Option<GUID>> {
        match kind {
            TypeKind::Interface(iid) | TypeKind::Delegate(iid) => Ok(Some(iid)),
            TypeKind::RuntimeClass(idx) => {
                if let Some(iid) = self.get_cached_runtime_class_iid(idx) {
                    return Ok(Some(iid));
                }
                let (_, default_interface) = self.get_runtime_class(idx);
                let Some(iid) = self.try_iid_kind(default_interface)? else {
                    return Ok(None);
                };
                Ok(Some(self.set_cached_runtime_class_iid(idx, iid)))
            }
            TypeKind::IAsyncAction => Ok(Some(IASYNC_ACTION)),
            TypeKind::Parameterized(idx) => {
                if let Some(iid) = self.get_cached_parameterized_iid(idx) {
                    return Ok(Some(iid));
                }
                let (generic_def, args) = self.get_parameterized(idx);
                let piid = match generic_def {
                    TypeKind::Generic { piid, arity } if arity as usize == args.len() => piid,
                    TypeKind::Interface(iid) => iid,
                    _ => return Err(Self::invalid_signature(kind)),
                };
                let iid = self.try_compute_parameterized_iid(&piid, &args)?;
                Ok(Some(self.set_cached_parameterized_iid(idx, iid)))
            }
            TypeKind::IAsyncOperation(idx) => {
                if let Some(iid) = self.get_cached_async_unary_iid(idx) {
                    return Ok(Some(iid));
                }
                let inner = self.get_inner_type(idx);
                let iid = self.try_compute_parameterized_iid(&IASYNC_OPERATION, &[inner])?;
                Ok(Some(self.set_cached_async_unary_iid(idx, iid)))
            }
            TypeKind::IAsyncActionWithProgress(idx) => {
                if let Some(iid) = self.get_cached_async_unary_iid(idx) {
                    return Ok(Some(iid));
                }
                let inner = self.get_inner_type(idx);
                let iid =
                    self.try_compute_parameterized_iid(&IASYNC_ACTION_WITH_PROGRESS, &[inner])?;
                Ok(Some(self.set_cached_async_unary_iid(idx, iid)))
            }
            TypeKind::IAsyncOperationWithProgress(idx) => {
                if let Some(iid) = self.get_cached_async_pair_iid(idx) {
                    return Ok(Some(iid));
                }
                let (result_type, progress_type) = self.get_inner_type_pair(idx);
                let iid = self.try_compute_parameterized_iid(
                    &IASYNC_OPERATION_WITH_PROGRESS,
                    &[result_type, progress_type],
                )?;
                Ok(Some(self.set_cached_async_pair_iid(idx, iid)))
            }
            _ => Ok(None),
        }
    }

    fn invalid_signature(kind: TypeKind) -> crate::result::Error {
        crate::result::Error::WindowsError(windows_core::Error::new(
            windows_core::HRESULT(0x80070057u32 as i32),
            &format!("Type {kind:?} has no valid WinRT signature"),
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
}
