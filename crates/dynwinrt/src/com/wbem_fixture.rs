// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! SDK vtables for deterministic partial and failed Next calls in all three hosts.

use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};
use windows::Win32::{
    Foundation::{E_INVALIDARG, E_NOTIMPL},
    System::{Com::SAFEARRAY, Variant::VARIANT, Wmi::*},
};
use windows_core::{BSTR, HRESULT, IUnknown, OutRef, PCWSTR, Ref, Result};

pub fn create(status: i32, fetched: u32) -> (IUnknown, Arc<AtomicU32>) {
    let live = Arc::new(AtomicU32::new(0));
    let rows: IEnumWbemClassObject = Rows {
        status: HRESULT(status),
        fetched,
        live: live.clone(),
    }
    .into();
    (rows.into(), live)
}

#[windows_core::implement(IEnumWbemClassObject)]
struct Rows {
    status: HRESULT,
    fetched: u32,
    live: Arc<AtomicU32>,
}

impl IEnumWbemClassObject_Impl for Rows_Impl {
    fn Next(
        &self,
        timeout: i32,
        count: u32,
        rows: *mut Option<IWbemClassObject>,
        fetched: *mut u32,
    ) -> HRESULT {
        if timeout != -1 || count != 2 || rows.is_null() || fetched.is_null() {
            return E_INVALIDARG;
        }
        // Write a reference even beyond the reported prefix to exercise tail cleanup.
        for i in 0..count {
            self.live.fetch_add(1, Ordering::Relaxed);
            unsafe {
                rows.add(i as usize)
                    .write(Some(Row(self.live.clone()).into()))
            };
        }
        unsafe { fetched.write(self.fetched) };
        self.status
    }
    fn Reset(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn NextAsync(&self, _: u32, _: Ref<IWbemObjectSink>) -> HRESULT {
        E_NOTIMPL
    }
    fn Clone(&self) -> Result<IEnumWbemClassObject> {
        Err(E_NOTIMPL.into())
    }
    fn Skip(&self, _: i32, _: u32) -> HRESULT {
        E_NOTIMPL
    }
}

#[windows_core::implement(IWbemClassObject)]
struct Row(Arc<AtomicU32>);

impl Drop for Row {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

macro_rules! unused_slots {
    ($($name:ident($($arg:ty),*) -> $ret:ty;)*) => {
        $(fn $name(&self, $(_: $arg),*) -> Result<$ret> { Err(E_NOTIMPL.into()) })*
    };
}

impl IWbemClassObject_Impl for Row_Impl {
    unused_slots! {
        GetQualifierSet() -> IWbemQualifierSet;
        Get(&PCWSTR, i32, *mut VARIANT, *mut i32, *mut i32) -> ();
        Put(&PCWSTR, i32, *const VARIANT, i32) -> ();
        Delete(&PCWSTR) -> ();
        GetNames(&PCWSTR, WBEM_CONDITION_FLAG_TYPE, *const VARIANT) -> *mut SAFEARRAY;
        BeginEnumeration(i32) -> ();
        Next(i32, *mut BSTR, *mut VARIANT, *mut i32, *mut i32) -> ();
        EndEnumeration() -> ();
        GetPropertyQualifierSet(&PCWSTR) -> IWbemQualifierSet;
        Clone() -> IWbemClassObject;
        GetObjectText(i32) -> BSTR;
        SpawnDerivedClass(i32) -> IWbemClassObject;
        SpawnInstance(i32) -> IWbemClassObject;
        CompareTo(WBEM_COMPARISON_FLAG, Ref<IWbemClassObject>) -> ();
        GetPropertyOrigin(&PCWSTR) -> BSTR;
        InheritsFrom(&PCWSTR) -> ();
        GetMethod(&PCWSTR, i32, OutRef<IWbemClassObject>, OutRef<IWbemClassObject>) -> ();
        PutMethod(&PCWSTR, i32, Ref<IWbemClassObject>, Ref<IWbemClassObject>) -> ();
        DeleteMethod(&PCWSTR) -> ();
        BeginMethodEnumeration(i32) -> ();
        NextMethod(i32, *mut BSTR, OutRef<IWbemClassObject>, OutRef<IWbemClassObject>) -> ();
        EndMethodEnumeration() -> ();
        GetMethodQualifierSet(&PCWSTR) -> IWbemQualifierSet;
        GetMethodOrigin(&PCWSTR) -> BSTR;
    }
}
