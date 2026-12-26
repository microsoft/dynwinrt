// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! SDK-typed CoTaskMem array fixtures shared by the core and host tests.

use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};
use windows::Win32::{
    Foundation::{E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY, HWND, POINT, RECT},
    System::{
        Com::{CoTaskMemAlloc, SAFEARRAY},
        Variant::VARIANT,
    },
    UI::Accessibility::*,
};
use windows_core::{BOOL, BSTR, Error, HRESULT, IUnknown, Ref, Result};

#[derive(Clone, Copy)]
enum Mode {
    Normal,
    Empty,
    AllocatedEmpty,
    Null,
    Negative,
    Overflow,
    Hole,
}

struct Fixture {
    status: HRESULT,
    mode: Mode,
    live: Arc<AtomicU32>,
}

pub fn create(kind: &str, status: i32, mode: &str) -> Result<(IUnknown, Arc<AtomicU32>)> {
    let mode = match mode {
        "normal" => Mode::Normal,
        "empty" => Mode::Empty,
        "allocatedEmpty" => Mode::AllocatedEmpty,
        "null" => Mode::Null,
        "negative" => Mode::Negative,
        "overflow" => Mode::Overflow,
        "hole" => Mode::Hole,
        _ => return Err(E_INVALIDARG.into()),
    };
    let live = Arc::new(AtomicU32::new(0));
    let fixture = Fixture {
        status: HRESULT(status),
        mode,
        live: live.clone(),
    };
    let object: IUnknown = match kind {
        "and" => IUIAutomationAndCondition::from(And(fixture)).into(),
        "or" => IUIAutomationOrCondition::from(Or(fixture)).into(),
        "automation" => IUIAutomation::from(Automation(fixture)).into(),
        _ => return Err(E_INVALIDARG.into()),
    };
    Ok((object, live))
}

impl Fixture {
    fn write<T>(&self, out: *mut *mut T, values: Vec<T>) -> Result<i32> {
        if out.is_null() || !unsafe { out.read() }.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let count = match self.mode {
            Mode::Empty => return Ok(0),
            Mode::Null => return Ok(1),
            Mode::AllocatedEmpty => 0,
            Mode::Overflow => i32::MAX,
            Mode::Negative => -1,
            _ => values.len() as i32,
        };
        // Invalid counts never authorize reads. In particular there are no
        // initialized interface slots in the deliberately undersized allocation.
        let valid = matches!(self.mode, Mode::Normal | Mode::Hole);
        let size = if valid {
            std::mem::size_of_val(values.as_slice())
        } else {
            1
        };
        let ptr = unsafe { CoTaskMemAlloc(size) }.cast::<T>();
        if ptr.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        if valid {
            for (i, value) in values.into_iter().enumerate() {
                unsafe { ptr.add(i).write(value) };
            }
        }
        unsafe { out.write(ptr) };
        Ok(count)
    }

    fn finish<T>(&self, result: T) -> Result<T> {
        if self.status.0 == 0 {
            Ok(result)
        } else {
            Err(Error::from_hresult(self.status))
        }
    }
}

#[windows_core::implement(IUIAutomationCondition)]
struct Child(Arc<AtomicU32>);

impl IUIAutomationCondition_Impl for Child_Impl {}

impl Drop for Child {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[windows_core::implement(IUIAutomationAndCondition)]
struct And(Fixture);

#[windows_core::implement(IUIAutomationOrCondition)]
struct Or(Fixture);

macro_rules! condition {
    ($identity:ident, $implementation:ident) => {
        impl IUIAutomationCondition_Impl for $identity {}

        impl $implementation for $identity {
            fn ChildCount(&self) -> Result<i32> {
                Err(E_NOTIMPL.into())
            }
            fn GetChildren(&self) -> Result<*mut SAFEARRAY> {
                Err(E_NOTIMPL.into())
            }
            fn GetChildrenAsNativeArray(
                &self,
                out: *mut *mut Option<IUIAutomationCondition>,
                count: *mut i32,
            ) -> Result<()> {
                if count.is_null() || unsafe { count.read() } != 0 {
                    return Err(E_INVALIDARG.into());
                }
                let child = || {
                    self.0.live.fetch_add(1, Ordering::Relaxed);
                    Some(IUIAutomationCondition::from(Child(self.0.live.clone())))
                };
                let values = if matches!(self.0.mode, Mode::Hole) {
                    vec![child(), None, child()]
                } else {
                    vec![child(), child()]
                };
                unsafe { count.write(self.0.write(out, values)?) };
                self.0.finish(())
            }
        }
    };
}
condition!(And_Impl, IUIAutomationAndCondition_Impl);
condition!(Or_Impl, IUIAutomationOrCondition_Impl);

macro_rules! unused_slots {
    ($($name:ident($($arg:ty),*) -> $ret:ty;)*) => {
        $(fn $name(&self, $(_: $arg),*) -> Result<$ret> { Err(E_NOTIMPL.into()) })*
    };
}

#[windows_core::implement(IUIAutomation)]
struct Automation(Fixture);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        MetadataTable,
        com::{
            BufferAllocator, BufferCountUnit, InterfaceBase, MethodSignature, NativeStructField,
            NativeStructFieldType, NativeStructLayout, NativeStructScalar, SafeArrayBound,
            SafeArrayElementType, SafeArrayElementValue, SafeArrayValue, Type, Value,
            register_interface,
        },
        native_call::co_task_mem_test_frees,
        result,
    };
    use windows::Win32::Foundation::E_FAIL;
    use windows_core::Interface;

    fn callee(sig: MethodSignature, element: Type, count: usize) -> MethodSignature {
        sig.add_callee_allocated_buffer(
            element,
            count,
            BufferCountUnit::Elements,
            BufferAllocator::CoTaskMem,
        )
        .unwrap()
    }

    fn layout(name: &str, scalar: NativeStructScalar, fields: &[&str]) -> Arc<NativeStructLayout> {
        let typ = NativeStructFieldType::Scalar(scalar);
        let (width, align) = typ.size_alignment();
        Arc::new(
            NativeStructLayout::new(
                format!("Windows.Win32.Foundation.{name}"),
                width * fields.len(),
                align,
                fields
                    .iter()
                    .enumerate()
                    .map(|(index, name)| {
                        NativeStructField::new(*name, index * width, 1, typ.clone()).unwrap()
                    })
                    .collect(),
            )
            .unwrap(),
        )
    }

    #[test]
    fn callee_interfaces_reject_drifted_slots_types_counts_and_callbacks() {
        let table = MetadataTable::new();
        let register = |iid, slot, child, count| {
            let signature = callee(
                MethodSignature::new(&table),
                Type::winrt(table.interface(child)),
                1,
            )
            .add_out(Type::winrt(count));
            register_interface(&table, "Condition", iid, InterfaceBase::IUnknown).add_method_at(
                slot,
                "GetChildrenAsNativeArray",
                signature,
            )
        };
        let owner = IUIAutomationAndCondition::IID;
        let child = IUIAutomationCondition::IID;
        assert!(register(child, 4, child, table.i32_type()).is_err());
        assert!(register(owner, 3, child, table.i32_type()).is_err());
        assert!(register(owner, 4, owner, table.i32_type()).is_err());
        assert!(register(owner, 4, child, table.u32_type()).is_err());
        let method = register(owner, 4, child, table.i32_type())
            .unwrap()
            .method(4)
            .unwrap();
        assert!(method.0.callback_plan.libffi_signature().is_none());
    }

    #[test]
    fn callee_interface_arrays_balance_written_references_and_outer_allocation() {
        let table = MetadataTable::new();
        let signature = callee(
            MethodSignature::new(&table),
            Type::winrt(table.interface(IUIAutomationCondition::IID)),
            1,
        )
        .add_out(Type::winrt(table.i32_type()));
        for (kind, iid) in [
            ("and", IUIAutomationAndCondition::IID),
            ("or", IUIAutomationOrCondition::IID),
        ] {
            let method = register_interface(&table, kind, iid, InterfaceBase::IUnknown)
                .add_method_at(4, "GetChildrenAsNativeArray", signature.clone())
                .unwrap()
                .method(4)
                .unwrap();
            for (mode, status, expected, frees) in [
                ("normal", 0, Some(2), 1),
                ("empty", 0, Some(0), 0),
                ("allocatedEmpty", 0, Some(0), 1),
                ("normal", E_FAIL.0, None, 1),
                ("hole", E_FAIL.0, None, 1),
                ("hole", 0, None, 1),
                ("negative", 0, None, 1),
                ("overflow", 0, None, 1),
                ("overflow", E_FAIL.0, None, 1),
                ("null", 0, None, 0),
            ] {
                let (object, live) = create(kind, status, mode).unwrap();
                let before = co_task_mem_test_frees();
                let result =
                    unsafe { method.invoke_values_with_output_kinds(object.as_raw(), &[]) };
                assert_eq!(co_task_mem_test_frees() - before, frees, "{mode}");
                if let Some(count) = expected {
                    let mut results = result.unwrap();
                    assert_eq!(results.len(), 1);
                    let Value::Buffer(array) = results.remove(0).0 else {
                        panic!()
                    };
                    let items = array.into_com_values().unwrap();
                    assert_eq!(items.len(), count);
                    assert_eq!(live.load(Ordering::Relaxed) as usize, count);
                    drop(items);
                } else if status < 0 {
                    assert!(
                        matches!(result, Err(result::Error::WindowsError(e)) if e.code() == E_FAIL)
                    );
                } else {
                    assert!(result.is_err(), "{mode}");
                }
                assert_eq!(live.load(Ordering::Relaxed), 0, "{mode}");
            }
        }
    }

    #[test]
    fn callee_uia_copies_signed_scalars_and_preserves_rect_identity() {
        let table = MetadataTable::new();
        let rect = layout(
            "RECT",
            NativeStructScalar::I32,
            &["left", "top", "right", "bottom"],
        );
        let signature = |input, output| {
            callee(
                MethodSignature::new(&table).add_in(Type::typed_safe_array(input)),
                output,
                2,
            )
            .add_out(Type::winrt(table.i32_type()))
        };
        let automation = register_interface(
            &table,
            "IUIAutomation",
            IUIAutomation::IID,
            InterfaceBase::IUnknown,
        )
        .add_method_at(
            43,
            "IntSafeArrayToNativeArray",
            signature(SafeArrayElementType::I32, Type::winrt(table.i32_type())),
        )
        .unwrap()
        .add_method_at(
            46,
            "SafeArrayToRectNativeArray",
            signature(SafeArrayElementType::F64, Type::native_struct(rect.clone())),
        )
        .unwrap();
        for (slot, kind, input) in [
            (43, SafeArrayElementType::I32, SafeArrayElementValue::I32(1)),
            (
                46,
                SafeArrayElementType::F64,
                SafeArrayElementValue::F64(1.0),
            ),
        ] {
            let array =
                SafeArrayValue::new(kind, vec![SafeArrayBound::new(0, 1).unwrap()], vec![input])
                    .unwrap();
            for (mode, status) in [
                ("normal", 0),
                ("empty", 0),
                ("allocatedEmpty", 0),
                ("negative", 0),
                ("null", 0),
                ("overflow", 0),
                ("normal", E_FAIL.0),
            ] {
                let (object, _) = create("automation", status, mode).unwrap();
                let before = co_task_mem_test_frees();
                let result = unsafe {
                    automation
                        .method(slot)
                        .unwrap()
                        .invoke_values_with_output_kinds(
                            object.as_raw(),
                            &[Value::SafeArray(array.clone())],
                        )
                };
                assert_eq!(
                    co_task_mem_test_frees() - before,
                    usize::from(!matches!(mode, "empty" | "null"))
                );
                if status != 0 || matches!(mode, "negative" | "null" | "overflow") {
                    assert!(result.is_err());
                    continue;
                }
                let result = result.unwrap();
                let Value::Buffer(buffer) = &result[0].0 else {
                    panic!()
                };
                if mode != "normal" {
                    assert_eq!(buffer.count(), 0);
                    assert!(buffer.bytes().unwrap().is_empty());
                    continue;
                }
                assert_eq!(buffer.count(), 2);
                let bytes = buffer.bytes().unwrap();
                if slot == 43 {
                    assert_eq!(bytes, [(-7i32).to_ne_bytes(), 42i32.to_ne_bytes()].concat());
                } else {
                    buffer.validate_native_array_layout(&rect).unwrap();
                    let uncached = Arc::new((*rect).clone());
                    assert!(!Arc::ptr_eq(&uncached, &rect));
                    buffer.validate_native_array_layout(&uncached).unwrap();
                    let other = layout(
                        "OtherRect",
                        NativeStructScalar::I32,
                        &["left", "top", "right", "bottom"],
                    );
                    assert!(buffer.validate_native_array_layout(&other).is_err());
                    let reordered = layout(
                        "RECT",
                        NativeStructScalar::I32,
                        &["top", "left", "right", "bottom"],
                    );
                    assert!(buffer.validate_native_array_layout(&reordered).is_err());
                    assert_eq!(&bytes[28..], &80i32.to_ne_bytes());
                }
            }
        }
    }
}
impl IUIAutomation_Impl for Automation_Impl {
    fn IntSafeArrayToNativeArray(
        &self,
        input: *const SAFEARRAY,
        out: *mut *mut i32,
    ) -> Result<i32> {
        if input.is_null() {
            return Err(E_INVALIDARG.into());
        }
        self.0.finish(self.0.write(out, vec![-7, 42])?)
    }
    fn SafeArrayToRectNativeArray(
        &self,
        input: *const SAFEARRAY,
        out: *mut *mut RECT,
    ) -> Result<i32> {
        if input.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let rects = vec![
            RECT {
                left: -10,
                top: 20,
                right: 30,
                bottom: 40,
            },
            RECT {
                left: 50,
                top: 60,
                right: 70,
                bottom: 80,
            },
        ];
        self.0.finish(self.0.write(out, rects)?)
    }
    unused_slots! {
        CompareElements(Ref<IUIAutomationElement>, Ref<IUIAutomationElement>) -> BOOL;
        CompareRuntimeIds(*const SAFEARRAY, *const SAFEARRAY) -> BOOL;
        GetRootElement() -> IUIAutomationElement;
        ElementFromHandle(HWND) -> IUIAutomationElement;
        ElementFromPoint(&POINT) -> IUIAutomationElement;
        GetFocusedElement() -> IUIAutomationElement;
        GetRootElementBuildCache(Ref<IUIAutomationCacheRequest>) -> IUIAutomationElement;
        ElementFromHandleBuildCache(HWND, Ref<IUIAutomationCacheRequest>) -> IUIAutomationElement;
        ElementFromPointBuildCache(&POINT, Ref<IUIAutomationCacheRequest>) -> IUIAutomationElement;
        GetFocusedElementBuildCache(Ref<IUIAutomationCacheRequest>) -> IUIAutomationElement;
        CreateTreeWalker(Ref<IUIAutomationCondition>) -> IUIAutomationTreeWalker;
        ControlViewWalker() -> IUIAutomationTreeWalker;
        ContentViewWalker() -> IUIAutomationTreeWalker;
        RawViewWalker() -> IUIAutomationTreeWalker;
        RawViewCondition() -> IUIAutomationCondition;
        ControlViewCondition() -> IUIAutomationCondition;
        ContentViewCondition() -> IUIAutomationCondition;
        CreateCacheRequest() -> IUIAutomationCacheRequest;
        CreateTrueCondition() -> IUIAutomationCondition;
        CreateFalseCondition() -> IUIAutomationCondition;
        CreatePropertyCondition(UIA_PROPERTY_ID, &VARIANT) -> IUIAutomationCondition;
        CreatePropertyConditionEx(UIA_PROPERTY_ID, &VARIANT, PropertyConditionFlags) -> IUIAutomationCondition;
        CreateAndCondition(Ref<IUIAutomationCondition>, Ref<IUIAutomationCondition>) -> IUIAutomationCondition;
        CreateAndConditionFromArray(*const SAFEARRAY) -> IUIAutomationCondition;
        CreateAndConditionFromNativeArray(*const Option<IUIAutomationCondition>, i32) -> IUIAutomationCondition;
        CreateOrCondition(Ref<IUIAutomationCondition>, Ref<IUIAutomationCondition>) -> IUIAutomationCondition;
        CreateOrConditionFromArray(*const SAFEARRAY) -> IUIAutomationCondition;
        CreateOrConditionFromNativeArray(*const Option<IUIAutomationCondition>, i32) -> IUIAutomationCondition;
        CreateNotCondition(Ref<IUIAutomationCondition>) -> IUIAutomationCondition;
        AddAutomationEventHandler(UIA_EVENT_ID, Ref<IUIAutomationElement>, TreeScope, Ref<IUIAutomationCacheRequest>, Ref<IUIAutomationEventHandler>) -> ();
        RemoveAutomationEventHandler(UIA_EVENT_ID, Ref<IUIAutomationElement>, Ref<IUIAutomationEventHandler>) -> ();
        AddPropertyChangedEventHandlerNativeArray(Ref<IUIAutomationElement>, TreeScope, Ref<IUIAutomationCacheRequest>, Ref<IUIAutomationPropertyChangedEventHandler>, *const UIA_PROPERTY_ID, i32) -> ();
        AddPropertyChangedEventHandler(Ref<IUIAutomationElement>, TreeScope, Ref<IUIAutomationCacheRequest>, Ref<IUIAutomationPropertyChangedEventHandler>, *const SAFEARRAY) -> ();
        RemovePropertyChangedEventHandler(Ref<IUIAutomationElement>, Ref<IUIAutomationPropertyChangedEventHandler>) -> ();
        AddStructureChangedEventHandler(Ref<IUIAutomationElement>, TreeScope, Ref<IUIAutomationCacheRequest>, Ref<IUIAutomationStructureChangedEventHandler>) -> ();
        RemoveStructureChangedEventHandler(Ref<IUIAutomationElement>, Ref<IUIAutomationStructureChangedEventHandler>) -> ();
        AddFocusChangedEventHandler(Ref<IUIAutomationCacheRequest>, Ref<IUIAutomationFocusChangedEventHandler>) -> ();
        RemoveFocusChangedEventHandler(Ref<IUIAutomationFocusChangedEventHandler>) -> ();
        RemoveAllEventHandlers() -> ();
        IntNativeArrayToSafeArray(*const i32, i32) -> *mut SAFEARRAY;
        RectToVariant(&RECT) -> VARIANT;
        VariantToRect(&VARIANT) -> RECT;
        CreateProxyFactoryEntry(Ref<IUIAutomationProxyFactory>) -> IUIAutomationProxyFactoryEntry;
        ProxyFactoryMapping() -> IUIAutomationProxyFactoryMapping;
        GetPropertyProgrammaticName(UIA_PROPERTY_ID) -> BSTR;
        GetPatternProgrammaticName(UIA_PATTERN_ID) -> BSTR;
        PollForPotentialSupportedPatterns(Ref<IUIAutomationElement>, *mut *mut SAFEARRAY, *mut *mut SAFEARRAY) -> ();
        PollForPotentialSupportedProperties(Ref<IUIAutomationElement>, *mut *mut SAFEARRAY, *mut *mut SAFEARRAY) -> ();
        CheckNotSupported(&VARIANT) -> BOOL;
        ReservedNotSupportedValue() -> IUnknown;
        ReservedMixedAttributeValue() -> IUnknown;
        ElementFromIAccessible(Ref<IAccessible>, i32) -> IUIAutomationElement;
        ElementFromIAccessibleBuildCache(Ref<IAccessible>, i32, Ref<IUIAutomationCacheRequest>) -> IUIAutomationElement;
    }
}
