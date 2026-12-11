// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::{atomic::Ordering, Arc, Mutex};

use dynwinrt::{
  composition_test_fixture::{
    create_mock_panel_factory, AbiSize, ComposableFixtureMetrics, IID_COMPOSABLE_PANEL,
    IID_PANEL_FACTORY, IID_PANEL_OVERRIDES,
  },
  WinRTValue,
};
use napi_derive::napi;
use windows::core::{self as windows_core, Interface, GUID, HRESULT};

use crate::{winrt_composition, DynWinRTValue, WinGUID};

static RETAINED_PANEL: Mutex<Option<WinRTValue>> = Mutex::new(None);

#[repr(C)]
struct PanelTestVtbl {
  base: [usize; 6], // IInspectable (QueryInterface, AddRef, Release, GetIids, GetRuntimeClassName, GetTrustLevel)
  get_tag:
    unsafe extern "system" fn(*mut core::ffi::c_void, *mut *mut core::ffi::c_void) -> HRESULT,
  trigger_measure:
    unsafe extern "system" fn(*mut core::ffi::c_void, AbiSize, *mut AbiSize) -> HRESULT,
  trigger_arrange:
    unsafe extern "system" fn(*mut core::ffi::c_void, AbiSize, *mut AbiSize) -> HRESULT,
  trigger_apply_template: unsafe extern "system" fn(*mut core::ffi::c_void) -> HRESULT,
}

#[napi(object)]
pub struct WinRtCompositionTestStats {
  pub live_controls: u32,
  pub finalized_callbacks: u32,
  pub environment_disconnects: u32,
}

#[napi]
pub fn winrt_composition_test_stats() -> WinRtCompositionTestStats {
  WinRtCompositionTestStats {
    live_controls: winrt_composition::live_control_count(),
    finalized_callbacks: winrt_composition::FINALIZED_CALLBACKS.load(Ordering::Relaxed) as u32,
    environment_disconnects: winrt_composition::ENV_DISCONNECTS.load(Ordering::Relaxed) as u32,
  }
}

#[napi(object)]
pub struct WinRtCompositionMeasureResult {
  pub hresult: i32,
  pub width: f64,
  pub height: f64,
}

#[napi(object)]
pub struct WinRtCompositionInterfaceProbe {
  pub has_agile_object: bool,
  pub has_marshal: bool,
  pub has_weak_reference_source: bool,
  pub foreign_weak_resolve_hresult: i32,
}

struct SendUnknown(windows_core::IUnknown);
unsafe impl Send for SendUnknown {}
impl SendUnknown {
  fn into_inner(self) -> windows_core::IUnknown {
    self.0
  }
}

#[napi]
pub fn winrt_composition_test_probe_interfaces(
  value: &DynWinRTValue,
) -> napi::Result<WinRtCompositionInterfaceProbe> {
  use windows::Win32::System::WinRT::{IWeakReference, IWeakReferenceSource};

  let object = value
    .checked_winrt_value()?
    .as_object()
    .ok_or_else(|| napi::Error::from_reason("Expected a WinRT object"))?;

  let query_ok = |iid: &GUID| -> bool {
    let mut ptr = std::ptr::null_mut();
    let hr = unsafe { object.query(iid, &mut ptr) };
    if !ptr.is_null() {
      unsafe { drop(windows_core::IUnknown::from_raw(ptr)) };
    }
    hr.is_ok()
  };

  let has_agile_object = query_ok(&windows_core::imp::IAgileObject::IID);
  let has_marshal = query_ok(&windows_core::imp::IMarshal::IID);

  let mut weak_src_ptr = std::ptr::null_mut();
  let has_weak_reference_source =
    unsafe { object.query(&IWeakReferenceSource::IID, &mut weak_src_ptr) }.is_ok()
      && !weak_src_ptr.is_null();

  let foreign_weak_resolve_hresult = if has_weak_reference_source {
    let weak_src: IWeakReferenceSource = unsafe { IWeakReferenceSource::from_raw(weak_src_ptr) };
    let weak_ref: IWeakReference =
      unsafe { weak_src.GetWeakReference() }.map_err(|e| napi::Error::from_reason(e.message()))?;
    let send_weak = SendUnknown(weak_ref.into());
    std::thread::spawn(move || {
      let weak_ref: IWeakReference = send_weak.into_inner().cast().unwrap();
      match unsafe { weak_ref.Resolve::<windows_core::IInspectable>() } {
        Ok(_) => 0,
        Err(err) => err.code().0,
      }
    })
    .join()
    .map_err(|_| napi::Error::from_reason("Foreign weak resolve thread panicked"))?
  } else {
    -1
  };

  Ok(WinRtCompositionInterfaceProbe {
    has_agile_object,
    has_marshal,
    has_weak_reference_source,
    foreign_weak_resolve_hresult,
  })
}

fn query_panel_interface(value: &WinRTValue) -> napi::Result<windows_core::IUnknown> {
  let object = value
    .as_object()
    .ok_or_else(|| napi::Error::from_reason("Expected a WinRT object"))?;
  let mut ptr = std::ptr::null_mut();
  unsafe { object.query(&IID_COMPOSABLE_PANEL, &mut ptr) }
    .ok()
    .map_err(|error| napi::Error::from_reason(error.message()))?;
  if ptr.is_null() {
    return Err(napi::Error::from_reason(
      "QueryInterface(IPanel) returned null",
    ));
  }
  Ok(unsafe { windows_core::IUnknown::from_raw(ptr) })
}

#[napi]
pub fn winrt_composition_test_retain(value: &DynWinRTValue) -> napi::Result<()> {
  let winrt = value.checked_winrt_value()?.clone();
  let panel = query_panel_interface(&winrt)?;
  let previous = RETAINED_PANEL
    .lock()
    .unwrap()
    .replace(WinRTValue::Object(panel));
  drop(previous);
  Ok(())
}

#[napi]
pub fn winrt_composition_test_trigger_apply_template(
  foreign_thread: Option<bool>,
) -> napi::Result<i32> {
  let value = RETAINED_PANEL
    .lock()
    .unwrap()
    .clone()
    .ok_or_else(|| napi::Error::from_reason("No retained composable panel"))?;
  let invoke = move || {
    let raw = value.as_object().unwrap().as_raw();
    let vtable = unsafe { *raw.cast::<*const PanelTestVtbl>() };
    unsafe { ((*vtable).trigger_apply_template)(raw) }.0
  };
  if foreign_thread.unwrap_or(false) {
    std::thread::spawn(invoke)
      .join()
      .map_err(|_| napi::Error::from_reason("TriggerApplyTemplate thread panicked"))
  } else {
    Ok(invoke())
  }
}

#[napi]
pub fn winrt_composition_test_trigger_measure(
  width: f64,
  height: f64,
  foreign_thread: Option<bool>,
) -> napi::Result<WinRtCompositionMeasureResult> {
  let value = RETAINED_PANEL
    .lock()
    .unwrap()
    .clone()
    .ok_or_else(|| napi::Error::from_reason("No retained composable panel"))?;
  let input = AbiSize {
    width: width as f32,
    height: height as f32,
  };
  let invoke = move || {
    let raw = value.as_object().unwrap().as_raw();
    let vtable = unsafe { *raw.cast::<*const PanelTestVtbl>() };
    let mut out = AbiSize {
      width: 0.0,
      height: 0.0,
    };
    let hr = unsafe { ((*vtable).trigger_measure)(raw, input, &mut out) }.0;
    WinRtCompositionMeasureResult {
      hresult: hr,
      width: f64::from(out.width),
      height: f64::from(out.height),
    }
  };
  if foreign_thread.unwrap_or(false) {
    std::thread::spawn(invoke)
      .join()
      .map_err(|_| napi::Error::from_reason("TriggerMeasure thread panicked"))
  } else {
    Ok(invoke())
  }
}

#[napi]
pub fn winrt_composition_test_release_retained(foreign_thread: Option<bool>) -> napi::Result<()> {
  let value = RETAINED_PANEL.lock().unwrap().take();
  if foreign_thread.unwrap_or(false) {
    std::thread::spawn(move || drop(value))
      .join()
      .map_err(|_| napi::Error::from_reason("Retained release thread panicked"))?;
  } else {
    drop(value);
  }
  Ok(())
}

native_class! {
  pub struct TestComposablePanelFixture {
    protected_only: bool,
    metrics: Arc<ComposableFixtureMetrics>,
  }
}

#[napi]
impl TestComposablePanelFixture {
  #[napi(constructor)]
  pub fn new(protected_only: Option<bool>, inner_exposes_agile_and_marshal: Option<bool>) -> Self {
    let metrics = ComposableFixtureMetrics::new();
    if inner_exposes_agile_and_marshal.unwrap_or(false) {
      metrics
        .inner_exposes_agile_and_marshal
        .store(true, Ordering::SeqCst);
    }
    Self {
      protected_only: protected_only.unwrap_or(true),
      metrics,
    }
  }

  #[napi]
  pub fn factory(&self) -> DynWinRTValue {
    let factory = create_mock_panel_factory(self.protected_only, self.metrics.clone());
    DynWinRTValue::new(WinRTValue::Object(factory))
  }

  #[napi]
  pub fn iid_panel() -> WinGUID {
    WinGUID(IID_COMPOSABLE_PANEL)
  }

  #[napi]
  pub fn iid_overrides() -> WinGUID {
    WinGUID(IID_PANEL_OVERRIDES)
  }

  #[napi]
  pub fn iid_factory() -> WinGUID {
    WinGUID(IID_PANEL_FACTORY)
  }

  #[napi(getter)]
  pub fn inner_drops(&self) -> u32 {
    self.metrics.inner_drops.load(Ordering::SeqCst) as u32
  }

  #[napi(getter)]
  pub fn base_measure_calls(&self) -> u32 {
    self.metrics.base_measure_calls.load(Ordering::SeqCst) as u32
  }

  #[napi(getter)]
  pub fn base_arrange_calls(&self) -> u32 {
    self.metrics.base_arrange_calls.load(Ordering::SeqCst) as u32
  }

  #[napi(getter)]
  pub fn base_apply_template_calls(&self) -> u32 {
    self
      .metrics
      .base_apply_template_calls
      .load(Ordering::SeqCst) as u32
  }

  #[napi(getter)]
  pub fn base_go_to_state_calls(&self) -> u32 {
    self.metrics.base_go_to_state_calls.load(Ordering::SeqCst) as u32
  }

  #[napi(getter)]
  pub fn base_slot15_calls(&self) -> u32 {
    self.metrics.base_slot15_calls.load(Ordering::SeqCst) as u32
  }

  #[napi(getter)]
  pub fn base_array_calls(&self) -> u32 {
    self.metrics.base_array_calls.load(Ordering::SeqCst) as u32
  }

  #[napi(getter)]
  pub fn base_object_calls(&self) -> u32 {
    self.metrics.base_object_calls.load(Ordering::SeqCst) as u32
  }
}
