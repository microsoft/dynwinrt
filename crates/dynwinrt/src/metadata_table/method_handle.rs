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
    _table: Arc<MetadataTable>,
    interface_iid: windows_core::GUID,
    vtable_index: usize,
    is_closable_close: bool,
    is_memory_buffer_create_reference: bool,
    pub(crate) index: u32,
    method: Arc<crate::signature::Method>,
}

impl std::fmt::Debug for MethodHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MethodHandle")
            .field("interface_iid", &self.interface_iid)
            .field("vtable_index", &self.vtable_index)
            .field("index", &self.index)
            .finish()
    }
}

impl MethodHandle {
    pub(crate) fn new(
        table: Arc<MetadataTable>,
        interface_iid: windows_core::GUID,
        index: u32,
    ) -> Self {
        let descriptor = table.method_ptr(index);
        // The append-only descriptor cannot move or be removed while table is alive.
        let vtable_index = unsafe { (*descriptor).vtable_index() };
        let method = Arc::new(unsafe { (*descriptor).bind(&table) });
        let is_closable_close =
            interface_iid == crate::memory_buffer::IID_ICLOSABLE && vtable_index == 6;
        let is_memory_buffer_create_reference =
            interface_iid == crate::memory_buffer::IID_IMEMORY_BUFFER && vtable_index == 6;
        MethodHandle {
            _table: table,
            interface_iid,
            vtable_index,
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
        let method = Arc::new(signature.build(slot));
        MethodHandle {
            _table: table,
            interface_iid: windows_core::GUID::zeroed(),
            vtable_index: slot,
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
        self.vtable_index
    }

    /// True when this method handle targets `Windows.Foundation.IMemoryBuffer::CreateReference`.
    pub fn is_memory_buffer_create_reference(&self) -> bool {
        self.is_memory_buffer_create_reference
    }

    /// Invoke this method on the given COM object with the provided arguments.
    pub fn invoke(
        &self,
        obj: *mut std::ffi::c_void,
        args: &[WinRTValue],
    ) -> crate::result::Result<Vec<WinRTValue>> {
        let _close_guard = if self.is_closable_close
            && let Some(object) = unsafe { windows_core::IUnknown::from_raw_borrowed(&obj) }
        {
            Some(crate::memory_buffer::enter_memory_buffer_close_guard(
                object,
            )?)
        } else {
            None
        };
        self.method
            .call_dynamic(obj, args)
            .map_err(crate::result::Error::WindowsError)
    }

    // --- Fast getter paths: zero Vec/WinRTValue allocation ---

    pub fn call_getter_i32(&self, obj: *mut std::ffi::c_void) -> crate::result::Result<i32> {
        self.method
            .call_getter_i32(obj)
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
            .call_getter_object(obj)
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MethodSignature, TypeHandle, native_call::PreparedCall};
    use windows::Foundation::IUriRuntimeClassFactory;
    use windows_core::Interface;

    #[test]
    fn bound_handles_share_and_release_prepared_calls() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<PreparedCall>();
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
        assert!(Arc::ptr_eq(&first.method, &clone.method));
        assert!(!Arc::ptr_eq(&first.method, &second.method));
        assert!(Arc::ptr_eq(
            first.method.prepared_call(),
            second.method.prepared_call()
        ));
        let weak_plan = Arc::downgrade(first.method.prepared_call());
        drop(interface);
        drop(table);
        drop(first);
        drop(second);
        assert!(weak_table.upgrade().is_some());
        assert!(weak_plan.upgrade().is_some());
        drop(clone);
        assert!(weak_table.upgrade().is_none());
        assert!(weak_plan.upgrade().is_none());
    }
}
