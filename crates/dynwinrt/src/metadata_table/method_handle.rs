// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Arc;

use windows_core::Interface;

use crate::value::WinRTValue;

use super::MetadataTable;

/// An owning, bound method handle sharing its immutable prepared ABI plan.
#[derive(Clone)]
pub struct MethodHandle {
    // Keep even zero-parameter methods' registry alive.
    table: Arc<MetadataTable>,
    interface_iid: windows_core::GUID,
    is_closable_close: bool,
    is_memory_buffer_create_reference: bool,
    pub(crate) index: u32,
    method: Arc<crate::native_call::PreparedMethod>,
}

impl std::fmt::Debug for MethodHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MethodHandle")
            .field("interface_iid", &self.interface_iid)
            .field("vtable_index", &self.method.index)
            .field("index", &self.index)
            .finish()
    }
}

impl MethodHandle {
    #[inline]
    pub(crate) fn new(
        table: Arc<MetadataTable>,
        interface_iid: windows_core::GUID,
        index: u32,
        method: Arc<crate::native_call::PreparedMethod>,
    ) -> Self {
        let vtable_index = method.index;
        let is_closable_close =
            vtable_index == 6 && interface_iid == crate::memory_buffer::IID_ICLOSABLE;
        let is_memory_buffer_create_reference =
            vtable_index == 6 && interface_iid == crate::memory_buffer::IID_IMEMORY_BUFFER;
        MethodHandle {
            table,
            interface_iid,
            is_closable_close,
            is_memory_buffer_create_reference,
            index,
            method,
        }
    }

    /// Bind a private `MethodHandle` directly to vtable `slot` from a
    /// `MethodSignature` without registering in the global IID table.
    ///
    /// Used when callers (such as composable `super()` base dispatch) require
    /// exact WinMD parameter order independent of any prior first-wins
    /// `MetadataTable::register_interface` registration for the same IID.
    pub fn from_signature(
        table: Arc<MetadataTable>,
        slot: usize,
        signature: crate::signature::MethodSignature,
    ) -> Self {
        signature.assert_parameter_owners(&table, "MethodHandle::from_signature");
        let method = signature.build_prepared(slot);
        MethodHandle {
            table,
            interface_iid: windows_core::GUID::zeroed(),
            is_closable_close: false,
            is_memory_buffer_create_reference: false,
            index: u32::MAX,
            method,
        }
    }

    /// IID of the interface on which this method handle was registered.
    pub fn interface_iid(&self) -> windows_core::GUID {
        self.interface_iid
    }

    /// COM vtable index of this method (6 = first user method after `IInspectable`).
    pub fn vtable_index(&self) -> usize {
        self.method.index
    }

    /// Caller-supplied slots in argument order, including FillArray buffers.
    pub fn in_param_types(&self) -> impl Iterator<Item = super::TypeHandle> + '_ {
        self.method
            .parameters
            .iter()
            .filter(|p| p.input_index.is_some())
            .map(|p| self.table.make(p.typ))
    }

    /// Number of declared WinRT output parameters on this method.
    pub fn out_count(&self) -> usize {
        self.method.out_count
    }

    /// Whether the declared signature is exactly `() -> HSTRING`.
    pub fn is_hstring_getter(&self) -> bool {
        matches!(self.method.parameters.as_ref(), [parameter]
            if parameter.kind == crate::native_call::ParamKind::Out
                && parameter.typ == super::TypeKind::HString)
    }

    /// True when this method handle targets `Windows.Foundation.IMemoryBuffer::CreateReference`.
    pub fn is_memory_buffer_create_reference(&self) -> bool {
        self.is_memory_buffer_create_reference
    }

    #[inline]
    fn enter_close_guard(
        &self,
        obj: *mut std::ffi::c_void,
    ) -> crate::result::Result<Option<crate::memory_buffer::MemoryBufferCloseGuard>> {
        if self.is_closable_close {
            Self::enter_close_guard_slow(obj)
        } else {
            Ok(None)
        }
    }

    #[cold]
    fn enter_close_guard_slow(
        obj: *mut std::ffi::c_void,
    ) -> crate::result::Result<Option<crate::memory_buffer::MemoryBufferCloseGuard>> {
        if let Some(object) = unsafe { windows_core::IUnknown::from_raw_borrowed(&obj) } {
            Ok(Some(crate::memory_buffer::enter_memory_buffer_close_guard(
                object,
            )?))
        } else {
            Ok(None)
        }
    }

    /// Invoke this method on the given COM object with the provided arguments.
    #[inline]
    pub fn invoke(
        &self,
        obj: *mut std::ffi::c_void,
        args: &[WinRTValue],
    ) -> crate::result::Result<Vec<WinRTValue>> {
        let _close_guard = self.enter_close_guard(obj)?;
        self.method
            .call_dynamic(&self.table, obj, args)
            .map_err(crate::result::Error::WindowsError)
    }

    /// Invoke a 0-output or 1-output method without allocating a `Vec<WinRTValue>` on direct paths.
    ///
    /// Rejects methods with more than one output parameter before touching the COM vtable.
    #[inline]
    pub fn invoke_single(
        &self,
        obj: *mut std::ffi::c_void,
        args: &[WinRTValue],
    ) -> crate::result::Result<Option<WinRTValue>> {
        let _close_guard = self.enter_close_guard(obj)?;
        self.method
            .call_dynamic_single(&self.table, obj, args)
            .map_err(crate::result::Error::WindowsError)
    }

    // --- Fast getter paths: zero Vec/WinRTValue allocation ---

    pub fn call_getter_i32(&self, obj: *mut std::ffi::c_void) -> crate::result::Result<i32> {
        self.method
            .call_getter_i32(obj)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_getter_u32(&self, obj: *mut std::ffi::c_void) -> crate::result::Result<u32> {
        self.method
            .call_getter_u32(obj)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_getter_i64(&self, obj: *mut std::ffi::c_void) -> crate::result::Result<i64> {
        self.method
            .call_getter_i64(obj)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_getter_u64(&self, obj: *mut std::ffi::c_void) -> crate::result::Result<u64> {
        self.method
            .call_getter_u64(obj)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_getter_f32(&self, obj: *mut std::ffi::c_void) -> crate::result::Result<f32> {
        self.method
            .call_getter_f32(obj)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_getter_f64(&self, obj: *mut std::ffi::c_void) -> crate::result::Result<f64> {
        self.method
            .call_getter_f64(obj)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_getter_bool(&self, obj: *mut std::ffi::c_void) -> crate::result::Result<bool> {
        self.method
            .call_getter_bool(obj)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_getter_hstring(
        &self,
        obj: *mut std::ffi::c_void,
    ) -> crate::result::Result<windows_core::HSTRING> {
        self.method
            .call_getter_hstring(obj)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_getter_object(
        &self,
        obj: *mut std::ffi::c_void,
    ) -> crate::result::Result<WinRTValue> {
        self.method
            .call_getter_object(&self.table, obj)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_setter_hstring(
        &self,
        obj: *mut std::ffi::c_void,
        value: &windows_core::HSTRING,
    ) -> crate::result::Result<()> {
        self.method
            .call_setter_hstring(obj, value)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_setter_bool(
        &self,
        obj: *mut std::ffi::c_void,
        value: bool,
    ) -> crate::result::Result<()> {
        self.method
            .call_setter_bool(obj, value)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_setter_i32(
        &self,
        obj: *mut std::ffi::c_void,
        value: i32,
    ) -> crate::result::Result<()> {
        self.method
            .call_setter_i32(obj, value)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_setter_u32(
        &self,
        obj: *mut std::ffi::c_void,
        value: u32,
    ) -> crate::result::Result<()> {
        self.method
            .call_setter_u32(obj, value)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_setter_i64(
        &self,
        obj: *mut std::ffi::c_void,
        value: i64,
    ) -> crate::result::Result<()> {
        self.method
            .call_setter_i64(obj, value)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_setter_u64(
        &self,
        obj: *mut std::ffi::c_void,
        value: u64,
    ) -> crate::result::Result<()> {
        self.method
            .call_setter_u64(obj, value)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_setter_f32(
        &self,
        obj: *mut std::ffi::c_void,
        value: f32,
    ) -> crate::result::Result<()> {
        self.method
            .call_setter_f32(obj, value)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_setter_f64(
        &self,
        obj: *mut std::ffi::c_void,
        value: f64,
    ) -> crate::result::Result<()> {
        self.method
            .call_setter_f64(obj, value)
            .map_err(crate::result::Error::WindowsError)
    }

    pub fn call_setter_object(
        &self,
        obj: *mut std::ffi::c_void,
        value: &WinRTValue,
    ) -> crate::result::Result<()> {
        self.method
            .call_setter_object(&self.table, obj, value)
            .map_err(crate::result::Error::WindowsError)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        MethodSignature, TypeHandle,
        native_call::{PreparedCall, PreparedMethod},
    };
    use windows::Foundation::IUriRuntimeClassFactory;
    use windows_core::Interface;

    #[test]
    fn bound_handles_share_and_release_prepared_calls() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<PreparedCall>();
        assert_send_sync::<PreparedMethod>();
        assert_send_sync::<MetadataTable>();
        assert_send_sync::<TypeHandle>();
        assert_send_sync::<MethodHandle>();
        assert_send_sync::<crate::signature::Method>();

        let table = MetadataTable::new();
        let weak_table = Arc::downgrade(&table);
        let interface = table
            .register_interface("IUriRuntimeClassFactory", IUriRuntimeClassFactory::IID)
            .add_method(
                "CreateUri",
                MethodSignature::new(&table)
                    .add_in(table.hstring())
                    .add_out(table.object()),
            );
        let first = interface.method(6).unwrap();
        let clone = first.clone();
        let second = interface.method_by_name("CreateUri").unwrap();
        let third = interface.method(6).unwrap();
        // Zero-alloc rebind: repeated slot and name lookups share the exact same Arc<PreparedMethod>.
        assert!(Arc::ptr_eq(&first.method, &clone.method));
        assert!(Arc::ptr_eq(&first.method, &second.method));
        assert!(Arc::ptr_eq(&first.method, &third.method));
        assert!(Arc::ptr_eq(
            first.method.prepared_call(),
            second.method.prepared_call()
        ));
        let weak_method = Arc::downgrade(&first.method);
        let weak_plan = Arc::downgrade(first.method.prepared_call());
        drop(interface);
        drop(table);
        drop(first);
        drop(second);
        drop(third);
        assert!(weak_table.upgrade().is_some());
        assert!(weak_method.upgrade().is_some());
        assert!(weak_plan.upgrade().is_some());
        drop(clone);
        assert!(weak_table.upgrade().is_none());
        assert!(weak_method.upgrade().is_none());
        assert!(weak_plan.upgrade().is_none());
    }

    #[test]
    fn from_signature_builds_standalone_prepared_method_without_table_cycle() {
        let table = MetadataTable::new();
        let weak_table = Arc::downgrade(&table);
        let handle = MethodHandle::from_signature(
            Arc::clone(&table),
            19,
            MethodSignature::new(&table).add_out(table.i32_type()),
        );
        assert_eq!(handle.vtable_index(), 19);
        assert_eq!(handle.out_count(), 1);
        assert_eq!(handle.interface_iid(), windows_core::GUID::zeroed());
        let weak_method = Arc::downgrade(&handle.method);
        drop(table);
        assert!(weak_table.upgrade().is_some());
        assert!(weak_method.upgrade().is_some());
        drop(handle);
        assert!(weak_table.upgrade().is_none());
        assert!(weak_method.upgrade().is_none());
    }
}
