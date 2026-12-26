// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! SDK vtables for deterministic WMI enumeration and row outputs in all three hosts.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use windows::Win32::{
    Foundation::{E_FAIL, E_INVALIDARG, E_NOTIMPL},
    System::{
        Com::SAFEARRAY,
        Variant::{VARIANT, VT_I4, VT_NULL},
        Wmi::*,
    },
};
use windows_core::{BSTR, Error, HRESULT, IUnknown, OutRef, PCWSTR, Ref, Result};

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
        // The second row fails after writing outputs. Write even beyond the
        // reported prefix so partial enumerator results also test tail cleanup.
        for i in 0..count {
            let row = Row::create(&self.live, i == 1);
            unsafe { rows.add(i as usize).write(Some(row)) };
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
struct Row {
    live: Arc<AtomicU32>,
    fail: bool,
    property_seen: AtomicBool,
    method_seen: AtomicBool,
}

impl Row {
    fn create(live: &Arc<AtomicU32>, fail: bool) -> IWbemClassObject {
        live.fetch_add(1, Ordering::Relaxed);
        Self {
            live: live.clone(),
            fail,
            property_seen: AtomicBool::new(false),
            method_seen: AtomicBool::new(false),
        }
        .into()
    }

    fn child_variant(&self) -> VARIANT {
        VARIANT::from(IUnknown::from(Self::create(&self.live, false)))
    }

    fn next_status(&self, seen: &AtomicBool) -> Result<()> {
        if self.fail {
            return Err(E_FAIL.into());
        }
        if seen.swap(true, Ordering::Relaxed) {
            // The windows-rs Result<()> thunk maps Ok to S_OK and preserves
            // the exact nonzero HRESULT carried by Err, including success codes.
            return Err(Error::from_hresult(HRESULT(WBEM_S_NO_MORE_DATA.0)));
        }
        Ok(())
    }
}

impl Drop for Row {
    fn drop(&mut self) {
        self.live.fetch_sub(1, Ordering::Relaxed);
    }
}

macro_rules! unused_slots {
    ($($name:ident($($arg:ty),*) -> $ret:ty;)*) => {
        $(fn $name(&self, $(_: $arg),*) -> Result<$ret> { Err(E_NOTIMPL.into()) })*
    };
}

impl IWbemClassObject_Impl for Row_Impl {
    fn Get(
        &self,
        name: &PCWSTR,
        flags: i32,
        value: *mut VARIANT,
        ty: *mut i32,
        flavor: *mut i32,
    ) -> Result<()> {
        if name.is_null() || flags != 0 || value.is_null() || ty.is_null() || flavor.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let (result, cim) = match unsafe { name.to_string()? }.as_str() {
            "Caption" if self.fail => (self.child_variant(), CIM_OBJECT),
            "Caption" => (VARIANT::from("Windows\0fixture"), CIM_STRING),
            "Count" => (VARIANT::from(-42i32), CIM_SINT32),
            "Absent" => {
                let mut null = VARIANT::default();
                unsafe { (*null.Anonymous.Anonymous).vt = VT_NULL };
                (null, CIM_STRING)
            }
            _ => return Err(E_INVALIDARG.into()),
        };
        unsafe {
            value.write(result);
            ty.write(cim.0);
            flavor.write(WBEM_FLAVOR_ORIGIN_PROPAGATED.0);
        }
        if self.fail {
            return Err(E_FAIL.into());
        }
        Ok(())
    }

    fn Put(&self, name: &PCWSTR, flags: i32, value: *const VARIANT, ty: i32) -> Result<()> {
        if name.is_null() || flags != 0 {
            return Err(E_INVALIDARG.into());
        }
        let name = unsafe { name.to_string()? };
        match (name.as_str(), unsafe { value.as_ref() }) {
            ("NewCount", None) if ty == CIM_SINT32.0 => Ok(()),
            ("Count", Some(input))
                if ty == 0 && input.vt() == VT_I4 && i32::try_from(input)? == -42 =>
            {
                Ok(())
            }
            _ => Err(E_INVALIDARG.into()),
        }
    }

    fn Next(
        &self,
        flags: i32,
        name: *mut BSTR,
        value: *mut VARIANT,
        ty: *mut i32,
        flavor: *mut i32,
    ) -> Result<()> {
        if flags != 0 || name.is_null() || value.is_null() || ty.is_null() || flavor.is_null() {
            return Err(E_INVALIDARG.into());
        }
        // Deliberately populate owned slots even on exhaustion and failure.
        unsafe {
            name.write(BSTR::from("Child"));
            value.write(self.child_variant());
            ty.write(CIM_OBJECT.0);
            flavor.write(WBEM_FLAVOR_ORIGIN_PROPAGATED.0);
        }
        self.next_status(&self.property_seen)
    }

    fn NextMethod(
        &self,
        flags: i32,
        name: *mut BSTR,
        input: OutRef<IWbemClassObject>,
        output: OutRef<IWbemClassObject>,
    ) -> Result<()> {
        if flags != 0 || name.is_null() || input.is_null() || output.is_null() {
            return Err(E_INVALIDARG.into());
        }
        unsafe { name.write(BSTR::from("Run")) };
        input.write(Some(Row::create(&self.live, false)))?;
        output.write(Some(Row::create(&self.live, false)))?;
        self.next_status(&self.method_seen)
    }

    unused_slots! {
        GetQualifierSet() -> IWbemQualifierSet;
        Delete(&PCWSTR) -> ();
        GetNames(&PCWSTR, WBEM_CONDITION_FLAG_TYPE, *const VARIANT) -> *mut SAFEARRAY;
        BeginEnumeration(i32) -> ();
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
        EndMethodEnumeration() -> ();
        GetMethodQualifierSet(&PCWSTR) -> IWbemQualifierSet;
        GetMethodOrigin(&PCWSTR) -> BSTR;
    }
}

#[test]
fn wbem_row_releases_nested_outputs_on_exhaustion_and_failure() {
    use super::{InterfaceBase, MethodSignature, Type, Value, register_interface};
    use crate::{MetadataTable, WinRTValue, result};
    use windows_core::Interface;

    let table = MetadataTable::new();
    let long = Type::winrt(table.i32_type());
    let object = Type::winrt(table.interface(IWbemClassObject::IID));
    let next = MethodSignature::new(&table)
        .add_in(long.clone())
        .add_out(Type::bstr())
        .preserve_hresult()
        .outputs_on_success(WBEM_S_NO_MORE_DATA.0);
    let interface = register_interface(
        &table,
        "IWbemClassObject",
        IWbemClassObject::IID,
        InterfaceBase::IUnknown,
    )
    .add_method_at(
        4,
        "Get",
        MethodSignature::new(&table)
            .add_in(Type::pointer())
            .add_in(long.clone())
            .add_out(Type::variant())
            .add_out(long.clone())
            .add_out(long.clone()),
    )
    .unwrap()
    .add_method_at(
        9,
        "Next",
        next.clone()
            .add_out(Type::variant())
            .add_out(long.clone())
            .add_out(long),
    )
    .unwrap()
    .add_method_at(
        23,
        "NextMethod",
        next.add_out(object.clone()).add_out(object),
    )
    .unwrap();

    let live = Arc::new(AtomicU32::new(0));
    let flags = Value::WinRt(WinRTValue::I32(0));
    let row = Row::create(&live, false);
    for (key, vt) in [
        (
            windows_core::w!("Caption"),
            windows::Win32::System::Variant::VT_BSTR,
        ),
        (windows_core::w!("Count"), VT_I4),
        (windows_core::w!("Absent"), VT_NULL),
    ] {
        let name = Value::WinRt(WinRTValue::RawPtr(key.as_ptr().cast_mut().cast()));
        let result = unsafe {
            interface
                .method(4)
                .unwrap()
                .invoke_values_with_output_kinds(row.as_raw(), &[name, flags.clone()])
        }
        .unwrap();
        assert!(matches!(&result[0].0, Value::Variant(value) if value.vartype() == vt.0));
    }
    for (slot, children) in [(9, 1), (23, 2)] {
        let method = interface.method(slot).unwrap();
        let invoke = || unsafe {
            method.invoke_values_with_output_kinds(row.as_raw(), std::slice::from_ref(&flags))
        };
        let first = invoke().unwrap();
        assert!(matches!(
            &first[0].0,
            Value::WinRt(WinRTValue::HResult(HRESULT(0)))
        ));
        assert_eq!(live.load(Ordering::Relaxed), 1 + children);
        drop(first);
        assert_eq!(live.load(Ordering::Relaxed), 1);

        let empty = invoke().unwrap();
        assert!(matches!(&empty[0].0, Value::WinRt(WinRTValue::HResult(hr)) if hr.0 == 0x40005));
        assert_eq!(empty.len(), method.result_count());
        assert!(
            empty[1..]
                .iter()
                .all(|(value, _)| matches!(value, Value::WinRt(WinRTValue::Null)))
        );
        assert_eq!(live.load(Ordering::Relaxed), 1);
    }
    drop(row);
    let failing = Row::create(&live, true);
    let caption = windows_core::w!("Caption");
    let name = Value::WinRt(WinRTValue::RawPtr(caption.as_ptr().cast_mut().cast()));
    for (slot, args) in [
        (4, vec![name, flags.clone()]),
        (9, vec![flags.clone()]),
        (23, vec![flags]),
    ] {
        let error = unsafe {
            interface
                .method(slot)
                .unwrap()
                .invoke_values_with_output_kinds(failing.as_raw(), &args)
        }
        .unwrap_err();
        assert!(matches!(error, result::Error::WindowsError(e) if e.code() == E_FAIL));
        assert_eq!(live.load(Ordering::Relaxed), 1);
    }
    drop(failing);
    assert_eq!(live.load(Ordering::Relaxed), 0);
}
