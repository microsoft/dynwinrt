// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(unsafe_op_in_unsafe_fn)]

//! Synthetic WinRT composable factory and inner object for unit/integration
//! tests across Rust Core and language bindings without requiring WinAppSDK.

use core::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::System::Com::CoTaskMemAlloc;
use windows_core::{GUID, HRESULT, HSTRING, IInspectable, IUnknown, Interface};

use crate::com_helpers::{E_FAIL, E_NOINTERFACE, E_POINTER, IInspectableVtbl, S_OK};

const E_INVALIDARG: HRESULT = HRESULT(0x80070057u32 as i32);
const E_ACCESSDENIED: HRESULT = HRESULT(0x80070005u32 as i32);
const E_OUTOFMEMORY: HRESULT = HRESULT(0x8007000Eu32 as i32);

pub const IID_COMPOSABLE_PANEL: GUID = GUID::from_u128(0x7a2b1c3d_4e5f_4a6b_8c7d_9e0f1a2b3c4d);
pub const IID_PANEL_OVERRIDES: GUID = GUID::from_u128(0x8b3c2d4e_5f60_4b7c_9d8e_0f1a2b3c4d5e);
pub const IID_PANEL_FACTORY: GUID = GUID::from_u128(0x9c4d3e5f_6071_4c8d_ae9f_1a2b3c4d5e6f);

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AbiSize {
    pub width: f32,
    pub height: f32,
}

#[derive(Default)]
pub struct ComposableFixtureMetrics {
    pub inner_drops: AtomicUsize,
    pub base_measure_calls: AtomicUsize,
    pub base_arrange_calls: AtomicUsize,
    pub base_apply_template_calls: AtomicUsize,
    pub base_go_to_state_calls: AtomicUsize,
    pub base_slot15_calls: AtomicUsize,
    pub base_array_calls: AtomicUsize,
    pub base_object_calls: AtomicUsize,
    pub forward_hook: Mutex<Option<Box<dyn FnMut() + Send>>>,
    pub qi_hook: Mutex<Option<Box<dyn FnMut() + Send>>>,
    pub qi_calls: AtomicUsize,
    pub inner_exposes_agile_and_marshal: AtomicBool,
}

impl ComposableFixtureMetrics {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
}

#[repr(C)]
struct PanelVtbl {
    base: IInspectableVtbl,
    get_tag: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    trigger_measure: unsafe extern "system" fn(*mut c_void, AbiSize, *mut AbiSize) -> HRESULT,
    trigger_arrange: unsafe extern "system" fn(*mut c_void, AbiSize, *mut AbiSize) -> HRESULT,
    trigger_apply_template: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    trigger_go_to_state:
        unsafe extern "system" fn(*mut c_void, *mut c_void, u8, *mut u8) -> HRESULT,
    trigger_slot15:
        unsafe extern "system" fn(*mut c_void, i32, *mut c_void, *mut *mut c_void) -> HRESULT,
    trigger_transform_array:
        unsafe extern "system" fn(*mut c_void, u32, *const i32, *mut u32, *mut *mut i32) -> HRESULT,
    trigger_echo_object:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct PanelOverridesVtbl {
    base: IInspectableVtbl,
    measure_override: unsafe extern "system" fn(*mut c_void, AbiSize, *mut AbiSize) -> HRESULT,
    arrange_override: unsafe extern "system" fn(*mut c_void, AbiSize, *mut AbiSize) -> HRESULT,
    on_apply_template: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    go_to_element_state_core:
        unsafe extern "system" fn(*mut c_void, *mut c_void, u8, *mut u8) -> HRESULT,
    reserved_10: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
    reserved_11: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
    reserved_12: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
    reserved_13: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
    reserved_14: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
    format_at_slot_15:
        unsafe extern "system" fn(*mut c_void, i32, *mut c_void, *mut *mut c_void) -> HRESULT,
    transform_array:
        unsafe extern "system" fn(*mut c_void, u32, *const i32, *mut u32, *mut *mut i32) -> HRESULT,
    echo_object: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT,
    fill_and_split:
        unsafe extern "system" fn(*mut c_void, *mut i32, u32, *mut i32, i32, *mut u8) -> HRESULT,
}

#[repr(C)]
struct PanelFactoryVtbl {
    base: IInspectableVtbl,
    create_instance: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *mut *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT,
    create_instance_with_tag: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT,
}

#[repr(C)]
struct MockComposableInner {
    nondelegating_vtable: *const IInspectableVtbl,
    panel_vtable: *const PanelVtbl,
    overrides_vtable: *const PanelOverridesVtbl,
    ref_count: windows_core::imp::RefCount,
    /// Non-owning controlling outer (or self when unaggregated).
    outer: *mut c_void,
    aggregated: bool,
    tag: HSTRING,
    metrics: Arc<ComposableFixtureMetrics>,
}

impl Drop for MockComposableInner {
    fn drop(&mut self) {
        self.metrics.inner_drops.fetch_add(1, Ordering::SeqCst);
    }
}

impl MockComposableInner {
    const NONDELEGATING_VTBL: IInspectableVtbl = IInspectableVtbl {
        base: windows_core::IUnknown_Vtbl {
            QueryInterface: Self::nd_qi,
            AddRef: Self::nd_add_ref,
            Release: Self::nd_release,
        },
        get_iids: Self::get_iids,
        get_runtime_class_name: Self::get_runtime_class_name,
        get_trust_level: Self::get_trust_level,
    };

    const PANEL_VTBL: PanelVtbl = PanelVtbl {
        base: IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::panel_qi,
                AddRef: Self::panel_add_ref,
                Release: Self::panel_release,
            },
            get_iids: Self::get_iids,
            get_runtime_class_name: Self::get_runtime_class_name,
            get_trust_level: Self::get_trust_level,
        },
        get_tag: Self::get_tag,
        trigger_measure: Self::trigger_measure,
        trigger_arrange: Self::trigger_arrange,
        trigger_apply_template: Self::trigger_apply_template,
        trigger_go_to_state: Self::trigger_go_to_state,
        trigger_slot15: Self::trigger_slot15,
        trigger_transform_array: Self::trigger_transform_array,
        trigger_echo_object: Self::trigger_echo_object,
    };

    const OVERRIDES_VTBL: PanelOverridesVtbl = PanelOverridesVtbl {
        base: IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::overrides_qi,
                AddRef: Self::overrides_add_ref,
                Release: Self::overrides_release,
            },
            get_iids: Self::get_iids,
            get_runtime_class_name: Self::get_runtime_class_name,
            get_trust_level: Self::get_trust_level,
        },
        measure_override: Self::base_measure_override,
        arrange_override: Self::base_arrange_override,
        on_apply_template: Self::base_on_apply_template,
        go_to_element_state_core: Self::base_go_to_element_state_core,
        reserved_10: Self::base_reserved::<10>,
        reserved_11: Self::base_reserved::<11>,
        reserved_12: Self::base_reserved::<12>,
        reserved_13: Self::base_reserved::<13>,
        reserved_14: Self::base_reserved::<14>,
        format_at_slot_15: Self::base_format_at_slot_15,
        transform_array: Self::base_transform_array,
        echo_object: Self::base_echo_object,
        fill_and_split: Self::base_fill_and_split,
    };

    unsafe fn create(
        outer: *mut c_void,
        tag: HSTRING,
        metrics: Arc<ComposableFixtureMetrics>,
    ) -> (*mut c_void, *mut c_void) {
        let aggregated = !outer.is_null();
        let boxed = Box::new(Self {
            nondelegating_vtable: &Self::NONDELEGATING_VTBL,
            panel_vtable: &Self::PANEL_VTBL,
            overrides_vtable: &Self::OVERRIDES_VTBL,
            ref_count: windows_core::imp::RefCount::new(1),
            outer,
            aggregated,
            tag,
            metrics,
        });
        let raw = Box::into_raw(boxed);
        if !aggregated {
            (*raw).outer = raw.cast();
        }
        let panel_ptr = (&*raw).panel_ptr();
        Self::delegate_add_ref(&*raw);
        (raw.cast(), panel_ptr)
    }

    unsafe fn from_nd(this: *mut c_void) -> &'static Self {
        &*(this as *const Self)
    }

    unsafe fn from_panel(this: *mut c_void) -> &'static Self {
        &*((this as *const *const c_void).sub(1) as *const Self)
    }

    unsafe fn from_overrides(this: *mut c_void) -> &'static Self {
        &*((this as *const *const c_void).sub(2) as *const Self)
    }

    unsafe fn panel_ptr(&self) -> *mut c_void {
        (self as *const Self as *mut *mut c_void).add(1).cast()
    }

    unsafe fn overrides_ptr(&self) -> *mut c_void {
        (self as *const Self as *mut *mut c_void).add(2).cast()
    }

    unsafe fn delegate_qi(&self, iid: *const GUID, result: *mut *mut c_void) -> HRESULT {
        if self.aggregated {
            let vtable = *(self.outer as *const *const windows_core::IUnknown_Vtbl);
            ((*vtable).QueryInterface)(self.outer, iid, result)
        } else {
            Self::nd_qi(self as *const Self as *mut c_void, iid, result)
        }
    }

    unsafe fn delegate_add_ref(&self) -> u32 {
        if self.aggregated {
            let vtable = *(self.outer as *const *const windows_core::IUnknown_Vtbl);
            ((*vtable).AddRef)(self.outer)
        } else {
            self.ref_count.add_ref()
        }
    }

    unsafe fn delegate_release(&self) -> u32 {
        if self.aggregated {
            let vtable = *(self.outer as *const *const windows_core::IUnknown_Vtbl);
            ((*vtable).Release)(self.outer)
        } else {
            Self::nd_release(self as *const Self as *mut c_void)
        }
    }

    unsafe extern "system" fn nd_qi(
        this: *mut c_void,
        iid: *const GUID,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if iid.is_null() || result.is_null() {
            return E_POINTER;
        }
        *result = ptr::null_mut();
        let inner = Self::from_nd(this);
        inner.metrics.qi_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(mut hook) = inner.metrics.qi_hook.lock().unwrap().take() {
            hook();
        }
        if *iid == IUnknown::IID || *iid == IInspectable::IID {
            *result = this;
            inner.ref_count.add_ref();
            S_OK
        } else if *iid == IID_COMPOSABLE_PANEL {
            *result = inner.panel_ptr();
            inner.delegate_add_ref();
            S_OK
        } else if *iid == IID_PANEL_OVERRIDES {
            *result = inner.overrides_ptr();
            inner.delegate_add_ref();
            S_OK
        } else if inner
            .metrics
            .inner_exposes_agile_and_marshal
            .load(Ordering::Acquire)
            && *iid == windows_core::imp::IAgileObject::IID
        {
            *result = inner.panel_ptr();
            inner.delegate_add_ref();
            S_OK
        } else if inner
            .metrics
            .inner_exposes_agile_and_marshal
            .load(Ordering::Acquire)
            && *iid == windows_core::imp::IMarshal::IID
        {
            inner.delegate_add_ref();
            windows_core::imp::marshaler(IUnknown::from_raw(inner.panel_ptr()), result)
        } else {
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn nd_add_ref(this: *mut c_void) -> u32 {
        Self::from_nd(this).ref_count.add_ref()
    }

    unsafe extern "system" fn nd_release(this: *mut c_void) -> u32 {
        let inner = Self::from_nd(this);
        let remaining = inner.ref_count.release();
        if remaining == 0 {
            drop(Box::from_raw(this as *mut Self));
        }
        remaining
    }

    unsafe extern "system" fn panel_qi(
        this: *mut c_void,
        iid: *const GUID,
        result: *mut *mut c_void,
    ) -> HRESULT {
        Self::from_panel(this).delegate_qi(iid, result)
    }

    unsafe extern "system" fn panel_add_ref(this: *mut c_void) -> u32 {
        Self::from_panel(this).delegate_add_ref()
    }

    unsafe extern "system" fn panel_release(this: *mut c_void) -> u32 {
        Self::from_panel(this).delegate_release()
    }

    unsafe extern "system" fn overrides_qi(
        this: *mut c_void,
        iid: *const GUID,
        result: *mut *mut c_void,
    ) -> HRESULT {
        Self::from_overrides(this).delegate_qi(iid, result)
    }

    unsafe extern "system" fn overrides_add_ref(this: *mut c_void) -> u32 {
        Self::from_overrides(this).delegate_add_ref()
    }

    unsafe extern "system" fn overrides_release(this: *mut c_void) -> u32 {
        Self::from_overrides(this).delegate_release()
    }

    unsafe extern "system" fn get_iids(
        _this: *mut c_void,
        count: *mut u32,
        result: *mut *mut GUID,
    ) -> HRESULT {
        if count.is_null() || result.is_null() {
            return E_POINTER;
        }
        let allocated = CoTaskMemAlloc(2 * std::mem::size_of::<GUID>()) as *mut GUID;
        if allocated.is_null() {
            return E_OUTOFMEMORY;
        }
        allocated.write(IID_COMPOSABLE_PANEL);
        allocated.add(1).write(IID_PANEL_OVERRIDES);
        *count = 2;
        *result = allocated;
        S_OK
    }

    unsafe extern "system" fn get_runtime_class_name(
        _this: *mut c_void,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        result
            .cast::<HSTRING>()
            .write(HSTRING::from("Tests.ComposablePanel"));
        S_OK
    }

    unsafe extern "system" fn get_trust_level(_this: *mut c_void, result: *mut i32) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        *result = 0;
        S_OK
    }

    unsafe fn query_outer_overrides(&self) -> std::result::Result<IUnknown, HRESULT> {
        let mut overrides = ptr::null_mut();
        let hr = self.delegate_qi(&IID_PANEL_OVERRIDES, &mut overrides);
        if hr.is_err() {
            if !overrides.is_null() {
                drop(IUnknown::from_raw(overrides));
            }
            return Err(hr);
        }
        if overrides.is_null() {
            return Err(E_NOINTERFACE);
        }
        Ok(IUnknown::from_raw(overrides))
    }

    unsafe extern "system" fn get_tag(this: *mut c_void, result: *mut *mut c_void) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        let inner = Self::from_panel(this);
        result.cast::<HSTRING>().write(inner.tag.clone());
        S_OK
    }

    unsafe extern "system" fn trigger_measure(
        this: *mut c_void,
        available: AbiSize,
        result: *mut AbiSize,
    ) -> HRESULT {
        let inner = Self::from_panel(this);
        let overrides = match inner.query_outer_overrides() {
            Ok(o) => o,
            Err(hr) => return hr,
        };
        let vtable = *(overrides.as_raw() as *const *const PanelOverridesVtbl);
        ((*vtable).measure_override)(overrides.as_raw(), available, result)
    }

    unsafe extern "system" fn trigger_arrange(
        this: *mut c_void,
        final_size: AbiSize,
        result: *mut AbiSize,
    ) -> HRESULT {
        let inner = Self::from_panel(this);
        let overrides = match inner.query_outer_overrides() {
            Ok(o) => o,
            Err(hr) => return hr,
        };
        let vtable = *(overrides.as_raw() as *const *const PanelOverridesVtbl);
        ((*vtable).arrange_override)(overrides.as_raw(), final_size, result)
    }

    unsafe extern "system" fn trigger_apply_template(this: *mut c_void) -> HRESULT {
        let inner = Self::from_panel(this);
        let overrides = match inner.query_outer_overrides() {
            Ok(o) => o,
            Err(hr) => return hr,
        };
        let vtable = *(overrides.as_raw() as *const *const PanelOverridesVtbl);
        ((*vtable).on_apply_template)(overrides.as_raw())
    }

    unsafe extern "system" fn trigger_go_to_state(
        this: *mut c_void,
        state_name: *mut c_void,
        use_transitions: u8,
        result: *mut u8,
    ) -> HRESULT {
        let inner = Self::from_panel(this);
        let overrides = match inner.query_outer_overrides() {
            Ok(o) => o,
            Err(hr) => return hr,
        };
        let vtable = *(overrides.as_raw() as *const *const PanelOverridesVtbl);
        ((*vtable).go_to_element_state_core)(
            overrides.as_raw(),
            state_name,
            use_transitions,
            result,
        )
    }

    unsafe extern "system" fn trigger_slot15(
        this: *mut c_void,
        code: i32,
        text: *mut c_void,
        result: *mut *mut c_void,
    ) -> HRESULT {
        let inner = Self::from_panel(this);
        let overrides = match inner.query_outer_overrides() {
            Ok(o) => o,
            Err(hr) => return hr,
        };
        let vtable = *(overrides.as_raw() as *const *const PanelOverridesVtbl);
        ((*vtable).format_at_slot_15)(overrides.as_raw(), code, text, result)
    }

    unsafe extern "system" fn trigger_transform_array(
        this: *mut c_void,
        len: u32,
        data: *const i32,
        out_len: *mut u32,
        out_data: *mut *mut i32,
    ) -> HRESULT {
        let inner = Self::from_panel(this);
        let overrides = match inner.query_outer_overrides() {
            Ok(o) => o,
            Err(hr) => return hr,
        };
        let vtable = *(overrides.as_raw() as *const *const PanelOverridesVtbl);
        ((*vtable).transform_array)(overrides.as_raw(), len, data, out_len, out_data)
    }

    unsafe extern "system" fn trigger_echo_object(
        this: *mut c_void,
        input: *mut c_void,
        result: *mut *mut c_void,
    ) -> HRESULT {
        let inner = Self::from_panel(this);
        let overrides = match inner.query_outer_overrides() {
            Ok(o) => o,
            Err(hr) => return hr,
        };
        let vtable = *(overrides.as_raw() as *const *const PanelOverridesVtbl);
        ((*vtable).echo_object)(overrides.as_raw(), input, result)
    }

    // --- Base virtual implementations on `inner` ---

    unsafe extern "system" fn base_measure_override(
        this: *mut c_void,
        available: AbiSize,
        result: *mut AbiSize,
    ) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        let inner = Self::from_overrides(this);
        inner
            .metrics
            .base_measure_calls
            .fetch_add(1, Ordering::SeqCst);
        if let Some(mut hook) = inner.metrics.forward_hook.lock().unwrap().take() {
            hook();
        }
        *result = AbiSize {
            width: available.width * 0.5,
            height: available.height * 0.5,
        };
        S_OK
    }

    unsafe extern "system" fn base_arrange_override(
        this: *mut c_void,
        final_size: AbiSize,
        result: *mut AbiSize,
    ) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        let inner = Self::from_overrides(this);
        inner
            .metrics
            .base_arrange_calls
            .fetch_add(1, Ordering::SeqCst);
        if let Some(mut hook) = inner.metrics.forward_hook.lock().unwrap().take() {
            hook();
        }
        *result = AbiSize {
            width: final_size.width + 1.0,
            height: final_size.height + 2.0,
        };
        S_OK
    }

    unsafe extern "system" fn base_on_apply_template(this: *mut c_void) -> HRESULT {
        let inner = Self::from_overrides(this);
        inner
            .metrics
            .base_apply_template_calls
            .fetch_add(1, Ordering::SeqCst);
        if let Some(mut hook) = inner.metrics.forward_hook.lock().unwrap().take() {
            hook();
        }
        S_OK
    }

    unsafe extern "system" fn base_go_to_element_state_core(
        this: *mut c_void,
        state_name: *mut c_void,
        use_transitions: u8,
        result: *mut u8,
    ) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        let inner = Self::from_overrides(this);
        inner
            .metrics
            .base_go_to_state_calls
            .fetch_add(1, Ordering::SeqCst);
        let borrowed = &*ptr::from_ref(&state_name).cast::<HSTRING>();
        *result = u8::from(use_transitions != 0 && !borrowed.is_empty());
        S_OK
    }

    unsafe extern "system" fn base_reserved<const SLOT: i32>(
        _this: *mut c_void,
        result: *mut i32,
    ) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        *result = SLOT;
        S_OK
    }

    unsafe extern "system" fn base_format_at_slot_15(
        this: *mut c_void,
        code: i32,
        text: *mut c_void,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        let inner = Self::from_overrides(this);
        inner
            .metrics
            .base_slot15_calls
            .fetch_add(1, Ordering::SeqCst);
        let borrowed = &*ptr::from_ref(&text).cast::<HSTRING>();
        let formatted = format!("base:{code}:{borrowed}");
        result.cast::<HSTRING>().write(HSTRING::from(formatted));
        S_OK
    }

    unsafe extern "system" fn base_transform_array(
        this: *mut c_void,
        len: u32,
        data: *const i32,
        out_len: *mut u32,
        out_data: *mut *mut i32,
    ) -> HRESULT {
        if out_len.is_null() || out_data.is_null() {
            return E_POINTER;
        }
        *out_len = 0;
        *out_data = ptr::null_mut();
        let inner = Self::from_overrides(this);
        inner
            .metrics
            .base_array_calls
            .fetch_add(1, Ordering::SeqCst);
        if len == 0 {
            return S_OK;
        }
        if data.is_null() {
            return E_POINTER;
        }
        let bytes = (len as usize) * std::mem::size_of::<i32>();
        let alloc = CoTaskMemAlloc(bytes) as *mut i32;
        if alloc.is_null() {
            return E_OUTOFMEMORY;
        }
        for i in 0..(len as usize) {
            alloc.add(i).write((*data.add(i)).wrapping_mul(2));
        }
        *out_len = len;
        *out_data = alloc;
        S_OK
    }

    unsafe extern "system" fn base_echo_object(
        this: *mut c_void,
        input: *mut c_void,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        *result = ptr::null_mut();
        let inner = Self::from_overrides(this);
        inner
            .metrics
            .base_object_calls
            .fetch_add(1, Ordering::SeqCst);
        if !input.is_null() {
            let borrowed = IUnknown::from_raw_borrowed(&input).unwrap();
            let owned = borrowed.clone();
            *result = owned.into_raw();
        }
        S_OK
    }

    unsafe extern "system" fn base_fill_and_split(
        _this: *mut c_void,
        out_count: *mut i32,
        buf_len: u32,
        buf_ptr: *mut i32,
        scale: i32,
        result: *mut u8,
    ) -> HRESULT {
        if out_count.is_null() || result.is_null() || (buf_len > 0 && buf_ptr.is_null()) {
            return E_POINTER;
        }
        *out_count = buf_len as i32;
        for i in 0..(buf_len as usize) {
            buf_ptr.add(i).write((i as i32).wrapping_mul(scale));
        }
        *result = 1;
        S_OK
    }
}

#[repr(C)]
struct MockPanelFactory {
    vtable: *const PanelFactoryVtbl,
    ref_count: windows_core::imp::RefCount,
    protected_only: bool,
    metrics: Arc<ComposableFixtureMetrics>,
}

impl MockPanelFactory {
    const VTABLE: PanelFactoryVtbl = PanelFactoryVtbl {
        base: IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi,
                AddRef: Self::add_ref,
                Release: Self::release,
            },
            get_iids: Self::get_iids,
            get_runtime_class_name: Self::get_runtime_class_name,
            get_trust_level: Self::get_trust_level,
        },
        create_instance: Self::create_instance,
        create_instance_with_tag: Self::create_instance_with_tag,
    };

    unsafe fn from_ptr(this: *mut c_void) -> &'static Self {
        &*(this as *const Self)
    }

    unsafe extern "system" fn qi(
        this: *mut c_void,
        iid: *const GUID,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if iid.is_null() || result.is_null() {
            return E_POINTER;
        }
        *result = ptr::null_mut();
        if *iid == IUnknown::IID || *iid == IInspectable::IID || *iid == IID_PANEL_FACTORY {
            *result = this;
            Self::from_ptr(this).ref_count.add_ref();
            S_OK
        } else {
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        Self::from_ptr(this).ref_count.add_ref()
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        let remaining = Self::from_ptr(this).ref_count.release();
        if remaining == 0 {
            drop(Box::from_raw(this as *mut Self));
        }
        remaining
    }

    unsafe extern "system" fn get_iids(
        _this: *mut c_void,
        count: *mut u32,
        result: *mut *mut GUID,
    ) -> HRESULT {
        if count.is_null() || result.is_null() {
            return E_POINTER;
        }
        *count = 0;
        *result = ptr::null_mut();
        S_OK
    }

    unsafe extern "system" fn get_runtime_class_name(
        _this: *mut c_void,
        result: *mut *mut c_void,
    ) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        *result = ptr::null_mut();
        S_OK
    }

    unsafe extern "system" fn get_trust_level(_this: *mut c_void, result: *mut i32) -> HRESULT {
        if result.is_null() {
            return E_POINTER;
        }
        *result = 0;
        S_OK
    }

    unsafe fn create_common(
        factory: &Self,
        tag: HSTRING,
        outer: *mut c_void,
        inner_out: *mut *mut c_void,
        instance_out: *mut *mut c_void,
    ) -> HRESULT {
        if inner_out.is_null() || instance_out.is_null() {
            return E_POINTER;
        }
        *inner_out = ptr::null_mut();
        *instance_out = ptr::null_mut();
        if factory.protected_only && outer.is_null() {
            return E_ACCESSDENIED;
        }
        let mut controlling_outer = ptr::null_mut();
        if !outer.is_null() {
            let Some(borrowed_outer) = IUnknown::from_raw_borrowed(&outer) else {
                return E_INVALIDARG;
            };
            let hr = borrowed_outer.query(&IUnknown::IID, &mut controlling_outer);
            if hr.is_err() || controlling_outer.is_null() {
                return if hr.is_err() { hr } else { E_FAIL };
            }
            drop(IUnknown::from_raw(controlling_outer));
        }
        let (inner, instance) =
            MockComposableInner::create(controlling_outer, tag, factory.metrics.clone());
        *inner_out = inner;
        *instance_out = instance;
        S_OK
    }

    unsafe extern "system" fn create_instance(
        this: *mut c_void,
        outer: *mut c_void,
        inner_out: *mut *mut c_void,
        instance_out: *mut *mut c_void,
    ) -> HRESULT {
        Self::create_common(
            Self::from_ptr(this),
            HSTRING::from("default"),
            outer,
            inner_out,
            instance_out,
        )
    }

    unsafe extern "system" fn create_instance_with_tag(
        this: *mut c_void,
        tag: *mut c_void,
        outer: *mut c_void,
        inner_out: *mut *mut c_void,
        instance_out: *mut *mut c_void,
    ) -> HRESULT {
        let tag = (&*ptr::from_ref(&tag).cast::<HSTRING>()).clone();
        Self::create_common(Self::from_ptr(this), tag, outer, inner_out, instance_out)
    }
}

/// Create a synthetic composable factory implementing `IID_PANEL_FACTORY`.
pub fn create_mock_panel_factory(
    protected_only: bool,
    metrics: Arc<ComposableFixtureMetrics>,
) -> IUnknown {
    let factory = Box::new(MockPanelFactory {
        vtable: &MockPanelFactory::VTABLE,
        ref_count: windows_core::imp::RefCount::new(1),
        protected_only,
        metrics,
    });
    unsafe { IUnknown::from_raw(Box::into_raw(factory).cast()) }
}
