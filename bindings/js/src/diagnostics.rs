// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use dynwinrt::diagnostics::{CoreRuntimeDiagnostics, LiveGuard};
use napi::{
  bindgen_prelude::{JsObjectValue, Object, ToNapiValue},
  sys, Env, JsValue, Property, PropertyAttributes,
};
use napi_derive::napi;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

static VALUES: AtomicUsize = AtomicUsize::new(0);
pub(crate) static STRUCTS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static ARRAYS: AtomicUsize = AtomicUsize::new(0);
static ASYNC_OPERATIONS: AtomicUsize = AtomicUsize::new(0);
static EVENT_TOKENS: AtomicUsize = AtomicUsize::new(0);
static COM_VALUES: AtomicUsize = AtomicUsize::new(0);
pub(crate) static COM_REFERENCES: AtomicUsize = AtomicUsize::new(0);
pub(crate) static COM_VARIANTS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static COM_SAFE_ARRAYS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static COM_ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static COM_SINKS: AtomicUsize = AtomicUsize::new(0);

// COM and WinRT share a carrier, so distinguish their origin at construction,
// not by inspecting whether a COM payload has been attached yet.
pub(crate) struct ValueGuards {
  _value: LiveGuard,
  pub(crate) detail: Option<LiveGuard>,
}

impl ValueGuards {
  pub(crate) fn winrt(value: &dynwinrt::WinRTValue) -> Self {
    let detail = match value {
      dynwinrt::WinRTValue::Async(_) => Some(LiveGuard::new(&ASYNC_OPERATIONS)),
      dynwinrt::WinRTValue::Struct(data) if data.is_event_registration_token() => {
        Some(LiveGuard::new(&EVENT_TOKENS))
      }
      _ => None,
    };
    Self {
      _value: LiveGuard::new(&VALUES),
      detail,
    }
  }

  pub(crate) fn com(value: &dynwinrt::WinRTValue) -> Self {
    Self {
      _value: LiveGuard::new(&COM_VALUES),
      detail: matches!(value, dynwinrt::WinRTValue::Object(_))
        .then(|| LiveGuard::new(&COM_REFERENCES)),
    }
  }
}

// Defining own data properties (rather than assigning them) bypasses inherited
// setters, including on Object.prototype. Nothing here calls into user JS.
fn record<'env, T: ToNapiValue, const N: usize>(
  env: Env,
  fields: [(&str, T); N],
) -> napi::Result<Object<'env>> {
  let properties = fields
    .into_iter()
    .map(|(name, value)| {
      Ok(
        Property::new()
          .with_utf8_name(name)?
          .with_napi_value(&env, value)?
          .with_property_attributes(PropertyAttributes::Enumerable),
      )
    })
    .collect::<napi::Result<Vec<_>>>()?;
  let mut object = Object::new(&env)?;
  object.define_properties(&properties)?;
  napi::check_status!(unsafe { sys::napi_object_freeze(env.raw(), object.raw()) })?;
  Ok(object)
}

#[napi]
pub fn get_runtime_diagnostics<'env>(
  env: Env,
  active_projected_scopes: u32,
) -> napi::Result<Object<'env>> {
  let (managed, manual) = crate::initialization::apartment_depths();
  let core = CoreRuntimeDiagnostics::snapshot();
  let thread = [
    ("managedApartmentDepth", managed),
    ("manualWinrtApartmentDepth", manual),
    (
      "manualComApartmentDepth",
      crate::com::manual_apartment_depth(),
    ),
    ("apartmentOwnersLive", crate::apartment_owners::live_count()),
    ("activeProjectedScopes", active_projected_scopes as usize),
    (
      "cachedActivationFactories",
      crate::activation_factory::cached_count(),
    ),
  ];
  let winrt = [
    ("values", VALUES.load(Relaxed)),
    ("structs", STRUCTS.load(Relaxed)),
    ("arrays", ARRAYS.load(Relaxed)),
    ("delegates", core.delegates),
    ("eventTokens", EVENT_TOKENS.load(Relaxed)),
    ("asyncOperations", ASYNC_OPERATIONS.load(Relaxed)),
    ("asyncPendingWaits", core.async_pending_waits),
    ("memoryBufferPins", core.memory_buffer_pins),
  ];
  let com = [
    ("values", COM_VALUES.load(Relaxed)),
    ("references", COM_REFERENCES.load(Relaxed)),
    ("variants", COM_VARIANTS.load(Relaxed)),
    ("safeArrays", COM_SAFE_ARRAYS.load(Relaxed)),
    ("allocations", COM_ALLOCATIONS.load(Relaxed)),
    ("sinks", COM_SINKS.load(Relaxed)),
    (
      "pendingCompletions",
      crate::com_completion::pending_count(env),
    ),
  ];
  let win32 = [
    ("resources", core.win32_resources),
    ("allocations", core.win32_allocations),
    ("pendingIo", core.win32_pending_io),
    ("messageWindows", core.win32_message_windows),
    ("callbacks", core.win32_callbacks),
  ];
  record(
    env,
    [
      ("thread", record(env, thread.map(|(k, v)| (k, v as f64)))?),
      ("winrt", record(env, winrt.map(|(k, v)| (k, v as f64)))?),
      ("com", record(env, com.map(|(k, v)| (k, v as f64)))?),
      ("win32", record(env, win32.map(|(k, v)| (k, v as f64)))?),
    ],
  )
}
