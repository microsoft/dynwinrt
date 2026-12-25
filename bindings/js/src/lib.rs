// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![deny(clippy::all)]
#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]
#![allow(clippy::missing_safety_doc)]

include!(concat!(env!("OUT_DIR"), "\\native_class_tag.rs"));

mod com;
pub use com::{
  co_uninitialize, enter_com_apartment, get_error_info, initialize_com, DynCom, DynComApartment,
  DynComDecimal, DynComDispatchInvokeResult, DynComDispatchParams, DynComExcepInfo,
  DynComInterface, DynComMethodHandle, DynComMethodSig, DynComNativeStruct,
  DynComNativeStructArray, DynComNativeUnion, DynComPropVariant, DynComSafeArray,
  DynComSafeArrayBound, DynComSink, DynComType, DynComUnsafe, DynComUnsafeInterface, DynComVariant,
};
mod com_raw;
pub use com_raw::{
  DynComRaw, DynComRawCleanup, DynComRawMemory, DynComRawOwnedComPointer, DynComRawPointer,
  DynComRawStructLayout, DynComRawUnionLayout,
};
mod activation_factory;
mod apartment_owners;
mod async_promise;
#[cfg(feature = "test-hooks")]
mod async_test_hooks;
mod com_borrowed;
mod com_completion;
#[cfg(feature = "test-hooks")]
mod com_completion_test_hooks;
mod com_input;
mod diagnostics;
pub use diagnostics::get_runtime_diagnostics;
#[cfg(feature = "test-hooks")]
mod generated_unsafe_test_hooks;
mod js_storage;
mod managed_tsfn;
mod scheduled_start;
mod win32;
mod win32_subsystem;
pub use win32::{
  DynWin32, DynWin32CallResult, DynWin32Function, DynWin32FunctionSpec, DynWin32NativeStruct,
  DynWin32ParameterSpec, DynWin32Resource, DynWin32Unsafe, DynWin32Value,
};
pub use win32_subsystem::DynWin32SubsystemContext;
mod winrt_delegate_method;
pub use winrt_delegate_method::DynWinRtDelegateMethod;
mod winrt_implementation;
pub use winrt_implementation::{
  DynWinRtImplementation, DynWinRtImplementationMethod, DynWinRtInterfacePlan,
};
mod winrt_composition;
pub use winrt_composition::{
  DynWinRtCompositionOwner, DynWinRtCompositionResult, DynWinRtOverrideInterfaceSpec,
};
#[cfg(feature = "test-hooks")]
mod tsfn_test_hooks;
#[cfg(feature = "test-hooks")]
mod winrt_composition_test_hooks;
#[cfg(feature = "test-hooks")]
mod winrt_implementation_test_hooks;

mod byte_view;
pub use byte_view::with_byte_view;
mod initialization;
pub use initialization::{
  add_component_dll_directory, component_dll_directories, enter_ro_apartment, enter_winappsdk,
  get_winappsdk_resource_pri_path, init_winappsdk, ro_initialize, ro_uninitialize,
  shutdown_winappsdk, DynWinRtApartment, DynWinRtWinAppSdkContext, RO_INIT_MULTITHREADED,
  RO_INIT_SINGLETHREADED,
};
pub(crate) use initialization::{
  attach_symbol_dispose, set_winui_dispatcher_loop_active, winui_dispatcher_loop_exited,
};
mod interop;
pub use interop::{
  create_graphics_capture_item_for_monitor, create_graphics_capture_item_for_window,
  get_data_transfer_manager_for_window, get_display_id_from_monitor, get_for_window,
  get_icon_from_icon_id, get_icon_id_from_icon, get_monitor_from_display_id,
  get_system_media_transport_controls_for_window, get_window_from_window_id,
  get_window_id_from_window, get_window_native_handle, initialize_with_window,
  show_share_ui_for_window, unwrap_native_value,
};
mod js_numbers;
mod native_class_ref;
#[cfg(feature = "test-hooks")]
mod native_class_test_hooks;
mod property_value;
pub use property_value::{to_winrt_object, to_winrt_object_with_ownership, unbox_object};
mod utf16;
mod winrt_types;
pub(crate) use winrt_types::TABLE;
pub use winrt_types::{DynWinRTType, WinGUID};
mod winrt_methods;
pub use winrt_methods::{
  raw_get_i32, raw_get_string, DynWinRTFactoryMethodHandle, DynWinRTMethodHandle, DynWinRTMethodSig,
};
mod value;
pub(crate) use value::com_value;
pub use value::{same_winrt_object, DynWinRTValue};
mod winrt_array;
pub use winrt_array::DynWinRTArray;
mod winrt_struct;
pub use winrt_struct::DynWinRTStruct;
mod system;
pub use system::{get_computer_name, get_windows_directory, has_package_identity};
mod benchmarks;
pub use benchmarks::{RustStaticBench, StaticObj, StaticUri};
mod direct_callback;
pub(crate) use direct_callback::{
  create_direct_callback_resources, invoke_direct_js_callback_catching, napi_status,
  DirectJsCallback,
};
mod winrt_delegate;
pub use winrt_delegate::DynWinRtDelegate;
mod winrt_element_factory;
pub use winrt_element_factory::DynWinRtElementFactory;
#[cfg(test)]
mod js_boundary_tests;
mod winrt_error;
