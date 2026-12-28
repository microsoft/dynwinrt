// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{
  ffi::c_void,
  sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering},
};

use napi::bindgen_prelude::{BigInt, Function};
use napi_derive::napi;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::{
  Audio::{IMMDevice, IMMDevice_Vtbl, DEVICE_STATE, WAVEFORMATEX},
  DeviceManager::{
    IMDSPDeviceControl, IMDSPDeviceControl_Vtbl, IWMDMDeviceControl, IWMDMDeviceControl_Vtbl,
  },
};
use windows::{
  core::{IUnknown, IUnknown_Vtbl, Interface, BOOL, GUID, HRESULT, PCWSTR, PWSTR},
  Win32::System::{
    Com::{StructuredStorage::PROPVARIANT, CLSCTX, SAFEARRAY, STGM},
    Ole::{IOleCache, IOleCache2, IOleCache2_Vtbl, IOleCache_Vtbl, UPDFCACHE_FLAGS},
    Variant::VARIANT,
    Wmi::{
      IWbemCallResult_Vtbl, IWbemClassObject_Vtbl, IWbemServices_Vtbl, WBEM_COMPARISON_FLAG,
      WBEM_CONDITION_FLAG_TYPE, WBEM_GENERIC_FLAG_TYPE,
    },
  },
};

use crate::DynWinRTValue;

const IID_IWBEM_SERVICES: GUID = GUID::from_u128(0x9556dc99_828c_11cf_a37e_00aa003240c7);
const IID_IWBEM_CALL_RESULT: GUID = GUID::from_u128(0x44aca675_e8fc_11d0_a07c_00c04fb68820);
const IID_IWBEM_CLASS_OBJECT: GUID = GUID::from_u128(0xdc12a681_737f_11cf_884d_00aa004b2e24);
const IID_ITHUMBNAIL_PROVIDER: GUID = GUID::from_u128(0xe357fccd_a995_4576_b01f_234630154e96);
const IID_IDATA_OBJECT: GUID = GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);
const IID_IAUDIO_CLIENT: GUID = GUID::from_u128(0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2);
const IID_IWINML_EVALUATION_CONTEXT: GUID = GUID::from_u128(0x95848f9e_583d_4054_af12_916387cd8426);
const IID_IWIC_BITMAP_ENCODER: GUID = GUID::from_u128(0x00000103_a8f2_4877_ba0a_fd2b6645fb94);
const IID_IPROPERTY_BAG_2: GUID = GUID::from_u128(0x22f55882_280b_11d0_a8a9_00a0c90c2004);
const E_NOINTERFACE: HRESULT = HRESULT(0x80004002u32 as i32);
const E_POINTER: HRESULT = HRESULT(0x80004003u32 as i32);
const E_NOTIMPL: HRESULT = HRESULT(0x80004001u32 as i32);

static QUERY_INTERFACE_CALLS: AtomicU32 = AtomicU32::new(0);
static ADD_REF_CALLS: AtomicU32 = AtomicU32::new(0);
static RELEASE_CALLS: AtomicU32 = AtomicU32::new(0);
static OPEN_NAMESPACE_CALLS: AtomicU32 = AtomicU32::new(0);
static OPEN_NAMESPACE_WORKING_SLOT_NULL: AtomicU32 = AtomicU32::new(0);
static OPEN_NAMESPACE_WORKING_ARGUMENT_NULL: AtomicU32 = AtomicU32::new(0);
static OPEN_NAMESPACE_RESULT_SLOT_NULL: AtomicU32 = AtomicU32::new(0);
static OPEN_NAMESPACE_RESULT_ARGUMENT_NULL: AtomicU32 = AtomicU32::new(0);
static OPEN_NAMESPACE_CONTEXT_ARGUMENT_NULL: AtomicU32 = AtomicU32::new(0);
static OPEN_NAMESPACE_LAST_FLAGS: AtomicI32 = AtomicI32::new(0);
static WMI_CONDITIONAL_MODE: AtomicI32 = AtomicI32::new(0);
static GET_OBJECT_CALLS: AtomicU32 = AtomicU32::new(0);
static PUT_CLASS_CALLS: AtomicU32 = AtomicU32::new(0);
static DELETE_CLASS_CALLS: AtomicU32 = AtomicU32::new(0);
static PUT_INSTANCE_CALLS: AtomicU32 = AtomicU32::new(0);
static DELETE_INSTANCE_CALLS: AtomicU32 = AtomicU32::new(0);
static EXEC_METHOD_CALLS: AtomicU32 = AtomicU32::new(0);
static QUERY_OBJECT_SINK_CALLS: AtomicU32 = AtomicU32::new(0);
static LAST_FLAGS: AtomicI32 = AtomicI32::new(0);
static CURRENT_REF_COUNT: AtomicU32 = AtomicU32::new(0);
static CLASS_OBJECT_END_ENUMERATION_CALLS: AtomicU32 = AtomicU32::new(0);
static CALL_RESULT_GET_STATUS_CALLS: AtomicU32 = AtomicU32::new(0);
static LAST_OUTPUT_ADDRESS: AtomicUsize = AtomicUsize::new(0);
static AUDIO_IS_FORMAT_SUPPORTED_CALLS: AtomicU32 = AtomicU32::new(0);
static AUDIO_INITIALIZE_CALLS: AtomicU32 = AtomicU32::new(0);
static AUDIO_GET_MIX_FORMAT_CALLS: AtomicU32 = AtomicU32::new(0);
static AUDIO_GET_SERVICE_CALLS: AtomicU32 = AtomicU32::new(0);
static AUDIO_LAST_SHARE_MODE: AtomicI32 = AtomicI32::new(0);
static AUDIO_LAST_FORMAT_TAG: AtomicU32 = AtomicU32::new(0);
static AUDIO_FORMAT_SUPPORT_MODE: AtomicI32 = AtomicI32::new(0);
static AUDIO_GET_SERVICE_MODE: AtomicI32 = AtomicI32::new(0);
static AUDIO_ADD_REF_CALLS: AtomicU32 = AtomicU32::new(0);
static AUDIO_RELEASE_CALLS: AtomicU32 = AtomicU32::new(0);
static AUDIO_CURRENT_REF_COUNT: AtomicU32 = AtomicU32::new(0);
static MM_DEVICE_ACTIVATE_CALLS: AtomicU32 = AtomicU32::new(0);
static MM_DEVICE_VALIDATED_ACTIVATE_CALLS: AtomicU32 = AtomicU32::new(0);
static MM_DEVICE_ACTIVATE_MODE: AtomicI32 = AtomicI32::new(0);
static MM_DEVICE_RETURNED_AUDIO_OBJECTS: AtomicU32 = AtomicU32::new(0);
static MM_DEVICE_GET_ID_CALLS: AtomicU32 = AtomicU32::new(0);
static MM_DEVICE_ADD_REF_CALLS: AtomicU32 = AtomicU32::new(0);
static MM_DEVICE_RELEASE_CALLS: AtomicU32 = AtomicU32::new(0);
static MM_DEVICE_CURRENT_REF_COUNT: AtomicU32 = AtomicU32::new(0);
static EVALUATION_BIND_VALUE_CALLS: AtomicU32 = AtomicU32::new(0);
static EVALUATION_GET_VALUE_CALLS: AtomicU32 = AtomicU32::new(0);
static EVALUATION_OUTPUT_MODE: AtomicI32 = AtomicI32::new(0);
static EVALUATION_CURRENT_REF_COUNT: AtomicU32 = AtomicU32::new(0);
static THUMBNAIL_CALLS: AtomicU32 = AtomicU32::new(0);
static THUMBNAIL_CURRENT_REF_COUNT: AtomicU32 = AtomicU32::new(0);
static DATA_OBJECT_GET_DATA_CALLS: AtomicU32 = AtomicU32::new(0);
static DATA_OBJECT_GET_DATA_HERE_CALLS: AtomicU32 = AtomicU32::new(0);
static DATA_OBJECT_QUERY_GET_DATA_CALLS: AtomicU32 = AtomicU32::new(0);
static DATA_OBJECT_CANONICAL_CALLS: AtomicU32 = AtomicU32::new(0);
static DATA_OBJECT_CANONICAL_MODE: AtomicI32 = AtomicI32::new(0);
static DATA_OBJECT_SET_DATA_CALLS: AtomicU32 = AtomicU32::new(0);
static DATA_OBJECT_LAST_SET_RELEASE: AtomicI32 = AtomicI32::new(-1);
static DATA_OBJECT_LAST_OUTPUT_HANDLE: AtomicUsize = AtomicUsize::new(0);
static DATA_OBJECT_LAST_GET_DATA_HERE_HANDLE: AtomicUsize = AtomicUsize::new(0);
static DATA_OBJECT_LAST_SET_DATA_HANDLE: AtomicUsize = AtomicUsize::new(0);
static DATA_OBJECT_CURRENT_REF_COUNT: AtomicU32 = AtomicU32::new(0);
static OLE_CACHE_SET_DATA_CALLS: AtomicU32 = AtomicU32::new(0);
static OLE_CACHE_BORROWED_INPUT_CALLS: AtomicU32 = AtomicU32::new(0);
static OLE_CACHE_LAST_SET_RELEASE: AtomicI32 = AtomicI32::new(-1);
static OLE_CACHE_LAST_SET_DATA_HANDLE: AtomicUsize = AtomicUsize::new(0);
static OLE_CACHE_CURRENT_REF_COUNT: AtomicU32 = AtomicU32::new(0);

#[repr(C)]
struct GeneratedIWbemServicesFake {
  services_vtable: *const IWbemServices_Vtbl,
  class_object_vtable: *const IWbemClassObject_Vtbl,
  call_result_vtable: *const IWbemCallResult_Vtbl,
  references: AtomicU32,
}

unsafe fn owner_from_class_object(this: *mut c_void) -> *mut GeneratedIWbemServicesFake {
  unsafe {
    this
      .cast::<u8>()
      .sub(std::mem::offset_of!(
        GeneratedIWbemServicesFake,
        class_object_vtable
      ))
      .cast()
  }
}

unsafe fn owner_from_call_result(this: *mut c_void) -> *mut GeneratedIWbemServicesFake {
  unsafe {
    this
      .cast::<u8>()
      .sub(std::mem::offset_of!(
        GeneratedIWbemServicesFake,
        call_result_vtable
      ))
      .cast()
  }
}

unsafe fn services_pointer(owner: *mut GeneratedIWbemServicesFake) -> *mut c_void {
  owner.cast()
}

unsafe fn class_object_pointer(owner: *mut GeneratedIWbemServicesFake) -> *mut c_void {
  unsafe { std::ptr::addr_of_mut!((*owner).class_object_vtable).cast() }
}

unsafe fn call_result_pointer(owner: *mut GeneratedIWbemServicesFake) -> *mut c_void {
  unsafe { std::ptr::addr_of_mut!((*owner).call_result_vtable).cast() }
}

unsafe fn query_interface_owner(
  owner: *mut GeneratedIWbemServicesFake,
  iid: *const GUID,
  result: *mut *mut c_void,
) -> HRESULT {
  QUERY_INTERFACE_CALLS.fetch_add(1, Ordering::SeqCst);
  if iid.is_null() || result.is_null() {
    return E_POINTER;
  }
  unsafe {
    *result = std::ptr::null_mut();
    *result = if *iid == IUnknown::IID || *iid == IID_IWBEM_SERVICES {
      services_pointer(owner)
    } else if *iid == IID_IWBEM_CLASS_OBJECT {
      class_object_pointer(owner)
    } else if *iid == IID_IWBEM_CALL_RESULT {
      call_result_pointer(owner)
    } else {
      return E_NOINTERFACE;
    };
    add_ref_owner(owner);
  }
  HRESULT(0)
}

unsafe extern "system" fn services_query_interface(
  this: *mut c_void,
  iid: *const GUID,
  result: *mut *mut c_void,
) -> HRESULT {
  unsafe { query_interface_owner(this.cast(), iid, result) }
}

unsafe extern "system" fn class_object_query_interface(
  this: *mut c_void,
  iid: *const GUID,
  result: *mut *mut c_void,
) -> HRESULT {
  unsafe { query_interface_owner(owner_from_class_object(this), iid, result) }
}

unsafe extern "system" fn call_result_query_interface(
  this: *mut c_void,
  iid: *const GUID,
  result: *mut *mut c_void,
) -> HRESULT {
  unsafe { query_interface_owner(owner_from_call_result(this), iid, result) }
}

unsafe fn add_ref_owner(owner: *mut GeneratedIWbemServicesFake) -> u32 {
  ADD_REF_CALLS.fetch_add(1, Ordering::SeqCst);
  let object = unsafe { &*owner };
  let count = object.references.fetch_add(1, Ordering::SeqCst) + 1;
  CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  count
}

unsafe extern "system" fn services_add_ref(this: *mut c_void) -> u32 {
  unsafe { add_ref_owner(this.cast()) }
}

unsafe extern "system" fn class_object_add_ref(this: *mut c_void) -> u32 {
  unsafe { add_ref_owner(owner_from_class_object(this)) }
}

unsafe extern "system" fn call_result_add_ref(this: *mut c_void) -> u32 {
  unsafe { add_ref_owner(owner_from_call_result(this)) }
}

unsafe fn release_owner(owner: *mut GeneratedIWbemServicesFake) -> u32 {
  RELEASE_CALLS.fetch_add(1, Ordering::SeqCst);
  let object = unsafe { &*owner };
  let count = object.references.fetch_sub(1, Ordering::SeqCst) - 1;
  CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  if count == 0 {
    unsafe {
      drop(Box::from_raw(owner));
    }
  }
  count
}

thread_local! {
  static ON_SERVICES_RELEASE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

#[napi]
pub fn with_test_wbem_release(
  on_release: Function<'static, (), ()>,
  run: Function<'_, (), ()>,
) -> napi::Result<()> {
  // Keep the local N-API handle strictly within this synchronous call, even on unwind.
  struct Reset;
  impl Drop for Reset {
    fn drop(&mut self) {
      ON_SERVICES_RELEASE.take();
    }
  }
  let _reset = Reset;
  let result = std::rc::Rc::new(std::cell::Cell::new(Ok(())));
  let captured = result.clone();
  ON_SERVICES_RELEASE.set(Some(Box::new(move || captured.set(on_release.call(())))));
  run.call(())?;
  result.replace(Ok(()))
}

unsafe extern "system" fn services_release(this: *mut c_void) -> u32 {
  if let Some(hook) = ON_SERVICES_RELEASE.take() {
    hook();
  }
  unsafe { release_owner(this.cast()) }
}

unsafe extern "system" fn class_object_release(this: *mut c_void) -> u32 {
  unsafe { release_owner(owner_from_class_object(this)) }
}

unsafe extern "system" fn call_result_release(this: *mut c_void) -> u32 {
  unsafe { release_owner(owner_from_call_result(this)) }
}

#[derive(Clone, Copy)]
enum WbemOutputView {
  Services,
  ClassObject,
  CallResult,
}

unsafe fn write_owned_view(
  owner: *mut GeneratedIWbemServicesFake,
  output: *mut *mut c_void,
  view: WbemOutputView,
) {
  unsafe {
    add_ref_owner(owner);
    *output = match view {
      WbemOutputView::Services => services_pointer(owner),
      WbemOutputView::ClassObject => class_object_pointer(owner),
      WbemOutputView::CallResult => call_result_pointer(owner),
    };
  }
}

unsafe extern "system" fn open_namespace(
  this: *mut c_void,
  _namespace: *mut c_void,
  flags: WBEM_GENERIC_FLAG_TYPE,
  context: *mut c_void,
  working_namespace: *mut *mut c_void,
  result: *mut *mut c_void,
) -> HRESULT {
  OPEN_NAMESPACE_CALLS.fetch_add(1, Ordering::SeqCst);
  OPEN_NAMESPACE_LAST_FLAGS.store(flags.0, Ordering::SeqCst);
  OPEN_NAMESPACE_CONTEXT_ARGUMENT_NULL.store(u32::from(context.is_null()), Ordering::SeqCst);
  OPEN_NAMESPACE_WORKING_ARGUMENT_NULL
    .store(u32::from(working_namespace.is_null()), Ordering::SeqCst);
  let working_is_null = working_namespace.is_null() || unsafe { (*working_namespace).is_null() };
  OPEN_NAMESPACE_WORKING_SLOT_NULL.store(u32::from(working_is_null), Ordering::SeqCst);
  OPEN_NAMESPACE_RESULT_ARGUMENT_NULL.store(u32::from(result.is_null()), Ordering::SeqCst);
  let result_is_null = result.is_null() || unsafe { (*result).is_null() };
  OPEN_NAMESPACE_RESULT_SLOT_NULL.store(u32::from(result_is_null), Ordering::SeqCst);
  if !context.is_null()
    || (!working_namespace.is_null() && !working_is_null)
    || (!result.is_null() && !result_is_null)
  {
    return E_POINTER;
  }
  let owner = this.cast::<GeneratedIWbemServicesFake>();
  match WMI_CONDITIONAL_MODE.load(Ordering::SeqCst) {
    0 if flags.0 == 0 && !working_namespace.is_null() && result.is_null() => {
      unsafe { write_owned_view(owner, working_namespace, WbemOutputView::Services) };
      HRESULT(0)
    }
    1 if flags.0 == 0x10 && working_namespace.is_null() && !result.is_null() => {
      unsafe { write_owned_view(owner, result, WbemOutputView::CallResult) };
      HRESULT(0)
    }
    -1 => {
      if !working_namespace.is_null() {
        unsafe { write_owned_view(owner, working_namespace, WbemOutputView::Services) };
      }
      if !result.is_null() {
        unsafe { write_owned_view(owner, result, WbemOutputView::CallResult) };
      }
      HRESULT(0x80004005u32 as i32)
    }
    _ => E_NOTIMPL,
  }
}

unsafe fn complete_conditional_call(
  this: *mut c_void,
  flags: WBEM_GENERIC_FLAG_TYPE,
  context: *mut c_void,
  synchronous_output: *mut *mut c_void,
  semisynchronous_output: *mut *mut c_void,
  synchronous_view: Option<WbemOutputView>,
) -> HRESULT {
  if !context.is_null()
    || (!synchronous_output.is_null() && unsafe { !(*synchronous_output).is_null() })
    || (!semisynchronous_output.is_null() && unsafe { !(*semisynchronous_output).is_null() })
  {
    return E_POINTER;
  }
  let owner = this.cast::<GeneratedIWbemServicesFake>();
  match WMI_CONDITIONAL_MODE.load(Ordering::SeqCst) {
    0 if flags.0 == 0
      && semisynchronous_output.is_null()
      && (synchronous_view.is_some() == !synchronous_output.is_null()) =>
    {
      if let Some(view) = synchronous_view {
        unsafe { write_owned_view(owner, synchronous_output, view) };
      }
      HRESULT(0)
    }
    1 if flags.0 == 0x10 && synchronous_output.is_null() && !semisynchronous_output.is_null() => {
      unsafe {
        write_owned_view(owner, semisynchronous_output, WbemOutputView::CallResult);
      }
      HRESULT(0)
    }
    -1 => {
      if !synchronous_output.is_null() {
        if let Some(view) = synchronous_view {
          unsafe { write_owned_view(owner, synchronous_output, view) };
        }
      }
      if !semisynchronous_output.is_null() {
        unsafe {
          write_owned_view(owner, semisynchronous_output, WbemOutputView::CallResult);
        }
      }
      HRESULT(0x80004005u32 as i32)
    }
    _ => E_NOTIMPL,
  }
}

unsafe extern "system" fn get_object(
  this: *mut c_void,
  object_path: *mut c_void,
  flags: WBEM_GENERIC_FLAG_TYPE,
  context: *mut c_void,
  object: *mut *mut c_void,
  result: *mut *mut c_void,
) -> HRESULT {
  GET_OBJECT_CALLS.fetch_add(1, Ordering::SeqCst);
  if object_path.is_null() {
    return E_POINTER;
  }
  unsafe {
    complete_conditional_call(
      this,
      flags,
      context,
      object,
      result,
      Some(WbemOutputView::ClassObject),
    )
  }
}

unsafe extern "system" fn put_class(
  this: *mut c_void,
  object: *mut c_void,
  flags: WBEM_GENERIC_FLAG_TYPE,
  context: *mut c_void,
  result: *mut *mut c_void,
) -> HRESULT {
  PUT_CLASS_CALLS.fetch_add(1, Ordering::SeqCst);
  if object.is_null() {
    return E_POINTER;
  }
  unsafe { complete_conditional_call(this, flags, context, std::ptr::null_mut(), result, None) }
}

unsafe extern "system" fn delete_class(
  this: *mut c_void,
  class_name: *mut c_void,
  flags: WBEM_GENERIC_FLAG_TYPE,
  context: *mut c_void,
  result: *mut *mut c_void,
) -> HRESULT {
  DELETE_CLASS_CALLS.fetch_add(1, Ordering::SeqCst);
  if class_name.is_null() {
    return E_POINTER;
  }
  unsafe { complete_conditional_call(this, flags, context, std::ptr::null_mut(), result, None) }
}

unsafe extern "system" fn put_instance(
  this: *mut c_void,
  instance: *mut c_void,
  flags: WBEM_GENERIC_FLAG_TYPE,
  context: *mut c_void,
  result: *mut *mut c_void,
) -> HRESULT {
  PUT_INSTANCE_CALLS.fetch_add(1, Ordering::SeqCst);
  if instance.is_null() {
    return E_POINTER;
  }
  unsafe { complete_conditional_call(this, flags, context, std::ptr::null_mut(), result, None) }
}

unsafe extern "system" fn delete_instance(
  this: *mut c_void,
  object_path: *mut c_void,
  flags: WBEM_GENERIC_FLAG_TYPE,
  context: *mut c_void,
  result: *mut *mut c_void,
) -> HRESULT {
  DELETE_INSTANCE_CALLS.fetch_add(1, Ordering::SeqCst);
  if object_path.is_null() {
    return E_POINTER;
  }
  unsafe { complete_conditional_call(this, flags, context, std::ptr::null_mut(), result, None) }
}

unsafe extern "system" fn exec_method(
  this: *mut c_void,
  object_path: *mut c_void,
  method_name: *mut c_void,
  flags: WBEM_GENERIC_FLAG_TYPE,
  context: *mut c_void,
  input: *mut c_void,
  output: *mut *mut c_void,
  result: *mut *mut c_void,
) -> HRESULT {
  EXEC_METHOD_CALLS.fetch_add(1, Ordering::SeqCst);
  if object_path.is_null() || method_name.is_null() || input.is_null() {
    return E_POINTER;
  }
  unsafe {
    complete_conditional_call(
      this,
      flags,
      context,
      output,
      result,
      Some(WbemOutputView::ClassObject),
    )
  }
}

unsafe extern "system" fn unimplemented_wbem_async_single(
  _this: *mut c_void,
  _value: *mut c_void,
  _flags: WBEM_GENERIC_FLAG_TYPE,
  _context: *mut c_void,
  _response_handler: *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn unimplemented_wbem_enum(
  _this: *mut c_void,
  _filter: *mut c_void,
  _flags: WBEM_GENERIC_FLAG_TYPE,
  _context: *mut c_void,
  _result: *mut *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn unimplemented_wbem_query(
  _this: *mut c_void,
  _query_language: *mut c_void,
  _query: *mut c_void,
  _flags: WBEM_GENERIC_FLAG_TYPE,
  _context: *mut c_void,
  _result: *mut *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn unimplemented_wbem_query_async(
  _this: *mut c_void,
  _query_language: *mut c_void,
  _query: *mut c_void,
  _flags: WBEM_GENERIC_FLAG_TYPE,
  _context: *mut c_void,
  _response_handler: *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn unimplemented_wbem_exec_method_async(
  _this: *mut c_void,
  _object_path: *mut c_void,
  _method_name: *mut c_void,
  _flags: WBEM_GENERIC_FLAG_TYPE,
  _context: *mut c_void,
  _input: *mut c_void,
  _response_handler: *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn cancel_async_call(_this: *mut c_void, _sink: *mut c_void) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn query_object_sink(
  _this: *mut c_void,
  flags: WBEM_GENERIC_FLAG_TYPE,
  result: *mut *mut c_void,
) -> HRESULT {
  if result.is_null() {
    return E_POINTER;
  }
  QUERY_OBJECT_SINK_CALLS.fetch_add(1, Ordering::SeqCst);
  LAST_FLAGS.store(flags.0, Ordering::SeqCst);
  unsafe {
    *result = std::ptr::null_mut();
  }
  LAST_OUTPUT_ADDRESS.store(0, Ordering::SeqCst);
  E_NOTIMPL
}

static SERVICES_VTABLE: IWbemServices_Vtbl = IWbemServices_Vtbl {
  base__: IUnknown_Vtbl {
    QueryInterface: services_query_interface,
    AddRef: services_add_ref,
    Release: services_release,
  },
  OpenNamespace: open_namespace,
  CancelAsyncCall: cancel_async_call,
  QueryObjectSink: query_object_sink,
  GetObject: get_object,
  GetObjectAsync: unimplemented_wbem_async_single,
  PutClass: put_class,
  PutClassAsync: unimplemented_wbem_async_single,
  DeleteClass: delete_class,
  DeleteClassAsync: unimplemented_wbem_async_single,
  CreateClassEnum: unimplemented_wbem_enum,
  CreateClassEnumAsync: unimplemented_wbem_async_single,
  PutInstance: put_instance,
  PutInstanceAsync: unimplemented_wbem_async_single,
  DeleteInstance: delete_instance,
  DeleteInstanceAsync: unimplemented_wbem_async_single,
  CreateInstanceEnum: unimplemented_wbem_enum,
  CreateInstanceEnumAsync: unimplemented_wbem_async_single,
  ExecQuery: unimplemented_wbem_query,
  ExecQueryAsync: unimplemented_wbem_query_async,
  ExecNotificationQuery: unimplemented_wbem_query,
  ExecNotificationQueryAsync: unimplemented_wbem_query_async,
  ExecMethod: exec_method,
  ExecMethodAsync: unimplemented_wbem_exec_method_async,
};

unsafe extern "system" fn class_object_out(
  _this: *mut c_void,
  _result: *mut *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn class_object_get(
  _this: *mut c_void,
  _name: PCWSTR,
  _flags: i32,
  _value: *mut VARIANT,
  _kind: *mut i32,
  _flavor: *mut i32,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn class_object_put(
  _this: *mut c_void,
  _name: PCWSTR,
  _flags: i32,
  _value: *const VARIANT,
  _kind: i32,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn class_object_name(_this: *mut c_void, _name: PCWSTR) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn class_object_get_names(
  _this: *mut c_void,
  _qualifier_name: PCWSTR,
  _flags: WBEM_CONDITION_FLAG_TYPE,
  _qualifier_value: *const VARIANT,
  _names: *mut *mut SAFEARRAY,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn class_object_flags(_this: *mut c_void, _flags: i32) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn class_object_next(
  _this: *mut c_void,
  _flags: i32,
  _name: *mut *mut c_void,
  _value: *mut VARIANT,
  _kind: *mut i32,
  _flavor: *mut i32,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn class_object_end_enumeration(_this: *mut c_void) -> HRESULT {
  CLASS_OBJECT_END_ENUMERATION_CALLS.fetch_add(1, Ordering::SeqCst);
  HRESULT(0)
}

unsafe extern "system" fn class_object_named_out(
  _this: *mut c_void,
  _name: PCWSTR,
  _result: *mut *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn class_object_flags_out(
  _this: *mut c_void,
  _flags: i32,
  _result: *mut *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn class_object_compare(
  _this: *mut c_void,
  _flags: WBEM_COMPARISON_FLAG,
  _other: *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn class_object_get_method(
  _this: *mut c_void,
  _name: PCWSTR,
  _flags: i32,
  _input: *mut *mut c_void,
  _output: *mut *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn class_object_put_method(
  _this: *mut c_void,
  _name: PCWSTR,
  _flags: i32,
  _input: *mut c_void,
  _output: *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn class_object_next_method(
  _this: *mut c_void,
  _flags: i32,
  _name: *mut *mut c_void,
  _input: *mut *mut c_void,
  _output: *mut *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn class_object_end_method_enumeration(_this: *mut c_void) -> HRESULT {
  E_NOTIMPL
}

static CLASS_OBJECT_VTABLE: IWbemClassObject_Vtbl = IWbemClassObject_Vtbl {
  base__: IUnknown_Vtbl {
    QueryInterface: class_object_query_interface,
    AddRef: class_object_add_ref,
    Release: class_object_release,
  },
  GetQualifierSet: class_object_out,
  Get: class_object_get,
  Put: class_object_put,
  Delete: class_object_name,
  GetNames: class_object_get_names,
  BeginEnumeration: class_object_flags,
  Next: class_object_next,
  EndEnumeration: class_object_end_enumeration,
  GetPropertyQualifierSet: class_object_named_out,
  Clone: class_object_out,
  GetObjectText: class_object_flags_out,
  SpawnDerivedClass: class_object_flags_out,
  SpawnInstance: class_object_flags_out,
  CompareTo: class_object_compare,
  GetPropertyOrigin: class_object_named_out,
  InheritsFrom: class_object_name,
  GetMethod: class_object_get_method,
  PutMethod: class_object_put_method,
  DeleteMethod: class_object_name,
  BeginMethodEnumeration: class_object_flags,
  NextMethod: class_object_next_method,
  EndMethodEnumeration: class_object_end_method_enumeration,
  GetMethodQualifierSet: class_object_named_out,
  GetMethodOrigin: class_object_named_out,
};

unsafe extern "system" fn call_result_object(
  _this: *mut c_void,
  _timeout: i32,
  _result: *mut *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn call_result_get_status(
  _this: *mut c_void,
  _timeout: i32,
  status: *mut i32,
) -> HRESULT {
  if status.is_null() {
    return E_POINTER;
  }
  CALL_RESULT_GET_STATUS_CALLS.fetch_add(1, Ordering::SeqCst);
  unsafe {
    *status = 0;
  }
  HRESULT(0)
}

static CALL_RESULT_VTABLE: IWbemCallResult_Vtbl = IWbemCallResult_Vtbl {
  base__: IUnknown_Vtbl {
    QueryInterface: call_result_query_interface,
    AddRef: call_result_add_ref,
    Release: call_result_release,
  },
  GetResultObject: call_result_object,
  GetResultString: call_result_object,
  GetResultServices: call_result_object,
  GetCallStatus: call_result_get_status,
};

#[napi(object)]
pub struct GeneratedUnsafeComStats {
  pub query_interface_calls: u32,
  pub add_ref_calls: u32,
  pub release_calls: u32,
  pub open_namespace_calls: u32,
  pub open_namespace_working_slot_null: bool,
  pub open_namespace_working_argument_null: bool,
  pub open_namespace_result_slot_null: bool,
  pub open_namespace_result_argument_null: bool,
  pub open_namespace_context_argument_null: bool,
  pub open_namespace_last_flags: i32,
  pub get_object_calls: u32,
  pub put_class_calls: u32,
  pub delete_class_calls: u32,
  pub put_instance_calls: u32,
  pub delete_instance_calls: u32,
  pub exec_method_calls: u32,
  pub query_object_sink_calls: u32,
  pub last_flags: i32,
  pub current_ref_count: u32,
  pub last_output_address: u32,
  pub class_object_end_enumeration_calls: u32,
  pub call_result_get_status_calls: u32,
}

#[napi]
pub fn create_test_callee_array(
  kind: String,
  status: i32,
  mode: String,
) -> napi::Result<DynWinRTValue> {
  let (object, _) = dynwinrt::com::callee_fixture::create(&kind, status, &mode)
    .map_err(|error| napi::Error::from_reason(error.to_string()))?;
  crate::com::apartment_bound_com_object(object)
}

#[napi]
pub fn create_test_wbem_enumerator(status: i32, fetched: u32) -> napi::Result<DynWinRTValue> {
  crate::com::apartment_bound_com_object(dynwinrt::com::wbem_fixture::create(status, fetched).0)
}

#[napi]
pub fn create_generated_iwbem_services_fake() -> napi::Result<DynWinRTValue> {
  QUERY_INTERFACE_CALLS.store(0, Ordering::SeqCst);
  ADD_REF_CALLS.store(0, Ordering::SeqCst);
  RELEASE_CALLS.store(0, Ordering::SeqCst);
  OPEN_NAMESPACE_CALLS.store(0, Ordering::SeqCst);
  WMI_CONDITIONAL_MODE.store(0, Ordering::SeqCst);
  OPEN_NAMESPACE_WORKING_SLOT_NULL.store(0, Ordering::SeqCst);
  OPEN_NAMESPACE_WORKING_ARGUMENT_NULL.store(0, Ordering::SeqCst);
  OPEN_NAMESPACE_RESULT_SLOT_NULL.store(0, Ordering::SeqCst);
  OPEN_NAMESPACE_RESULT_ARGUMENT_NULL.store(0, Ordering::SeqCst);
  OPEN_NAMESPACE_CONTEXT_ARGUMENT_NULL.store(0, Ordering::SeqCst);
  OPEN_NAMESPACE_LAST_FLAGS.store(0, Ordering::SeqCst);
  GET_OBJECT_CALLS.store(0, Ordering::SeqCst);
  PUT_CLASS_CALLS.store(0, Ordering::SeqCst);
  DELETE_CLASS_CALLS.store(0, Ordering::SeqCst);
  PUT_INSTANCE_CALLS.store(0, Ordering::SeqCst);
  DELETE_INSTANCE_CALLS.store(0, Ordering::SeqCst);
  EXEC_METHOD_CALLS.store(0, Ordering::SeqCst);
  QUERY_OBJECT_SINK_CALLS.store(0, Ordering::SeqCst);
  LAST_FLAGS.store(0, Ordering::SeqCst);
  CURRENT_REF_COUNT.store(1, Ordering::SeqCst);
  LAST_OUTPUT_ADDRESS.store(0, Ordering::SeqCst);
  CLASS_OBJECT_END_ENUMERATION_CALLS.store(0, Ordering::SeqCst);
  CALL_RESULT_GET_STATUS_CALLS.store(0, Ordering::SeqCst);

  let object = Box::new(GeneratedIWbemServicesFake {
    services_vtable: &SERVICES_VTABLE,
    class_object_vtable: &CLASS_OBJECT_VTABLE,
    call_result_vtable: &CALL_RESULT_VTABLE,
    references: AtomicU32::new(1),
  });
  let unknown = unsafe { IUnknown::from_raw(Box::into_raw(object).cast()) };
  crate::com::apartment_bound_com_object(unknown)
}

#[napi]
pub fn probe_generated_iwbem_services_unimplemented_slots(
  value: &DynWinRTValue,
) -> napi::Result<()> {
  let raw_guard = value.borrow_object_raw("IWbemServices probe requires a managed COM object")?;
  let raw = raw_guard.as_raw();
  let vtable = unsafe { *(raw.cast::<*const IWbemServices_Vtbl>()) };
  let mut object_sink = std::ptr::null_mut();
  let query_object_sink =
    unsafe { ((*vtable).QueryObjectSink)(raw, WBEM_GENERIC_FLAG_TYPE(0), &mut object_sink) };
  let get_object_async = unsafe {
    ((*vtable).GetObjectAsync)(
      raw,
      std::ptr::null_mut(),
      WBEM_GENERIC_FLAG_TYPE(0),
      std::ptr::null_mut(),
      std::ptr::null_mut(),
    )
  };
  let exec_method_async = unsafe {
    ((*vtable).ExecMethodAsync)(
      raw,
      std::ptr::null_mut(),
      std::ptr::null_mut(),
      WBEM_GENERIC_FLAG_TYPE(0),
      std::ptr::null_mut(),
      std::ptr::null_mut(),
      std::ptr::null_mut(),
    )
  };
  if query_object_sink != E_NOTIMPL
    || !object_sink.is_null()
    || get_object_async != E_NOTIMPL
    || exec_method_async != E_NOTIMPL
  {
    return Err(napi::Error::from_reason(
      "IWbemServices unimplemented slot probe returned an unexpected HRESULT",
    ));
  }
  Ok(())
}

#[napi]
pub fn generated_unsafe_com_stats() -> GeneratedUnsafeComStats {
  GeneratedUnsafeComStats {
    query_interface_calls: QUERY_INTERFACE_CALLS.load(Ordering::SeqCst),
    add_ref_calls: ADD_REF_CALLS.load(Ordering::SeqCst),
    release_calls: RELEASE_CALLS.load(Ordering::SeqCst),
    open_namespace_calls: OPEN_NAMESPACE_CALLS.load(Ordering::SeqCst),
    open_namespace_working_slot_null: OPEN_NAMESPACE_WORKING_SLOT_NULL.load(Ordering::SeqCst) != 0,
    open_namespace_working_argument_null: OPEN_NAMESPACE_WORKING_ARGUMENT_NULL
      .load(Ordering::SeqCst)
      != 0,
    open_namespace_result_slot_null: OPEN_NAMESPACE_RESULT_SLOT_NULL.load(Ordering::SeqCst) != 0,
    open_namespace_result_argument_null: OPEN_NAMESPACE_RESULT_ARGUMENT_NULL.load(Ordering::SeqCst)
      != 0,
    open_namespace_context_argument_null: OPEN_NAMESPACE_CONTEXT_ARGUMENT_NULL
      .load(Ordering::SeqCst)
      != 0,
    open_namespace_last_flags: OPEN_NAMESPACE_LAST_FLAGS.load(Ordering::SeqCst),
    get_object_calls: GET_OBJECT_CALLS.load(Ordering::SeqCst),
    put_class_calls: PUT_CLASS_CALLS.load(Ordering::SeqCst),
    delete_class_calls: DELETE_CLASS_CALLS.load(Ordering::SeqCst),
    put_instance_calls: PUT_INSTANCE_CALLS.load(Ordering::SeqCst),
    delete_instance_calls: DELETE_INSTANCE_CALLS.load(Ordering::SeqCst),
    exec_method_calls: EXEC_METHOD_CALLS.load(Ordering::SeqCst),
    query_object_sink_calls: QUERY_OBJECT_SINK_CALLS.load(Ordering::SeqCst),
    last_flags: LAST_FLAGS.load(Ordering::SeqCst),
    current_ref_count: CURRENT_REF_COUNT.load(Ordering::SeqCst),
    last_output_address: LAST_OUTPUT_ADDRESS.load(Ordering::SeqCst) as u32,
    class_object_end_enumeration_calls: CLASS_OBJECT_END_ENUMERATION_CALLS.load(Ordering::SeqCst),
    call_result_get_status_calls: CALL_RESULT_GET_STATUS_CALLS.load(Ordering::SeqCst),
  }
}

#[napi]
pub fn set_generated_iwbem_services_conditional_mode(mode: i32) -> napi::Result<()> {
  if !matches!(mode, -1..=1) {
    return Err(napi::Error::from_reason(
      "IWbemServices conditional test mode must be -1, 0, or 1",
    ));
  }
  WMI_CONDITIONAL_MODE.store(mode, Ordering::SeqCst);
  Ok(())
}

#[repr(C)]
struct GeneratedThumbnailProviderVtbl {
  base__: IUnknown_Vtbl,
  get_thumbnail: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void, *mut i32) -> HRESULT,
}

#[repr(C)]
struct GeneratedThumbnailProviderFake {
  vtable: *const GeneratedThumbnailProviderVtbl,
  references: AtomicU32,
}

unsafe extern "system" fn thumbnail_query_interface(
  this: *mut c_void,
  iid: *const GUID,
  result: *mut *mut c_void,
) -> HRESULT {
  if iid.is_null() || result.is_null() {
    return E_POINTER;
  }
  unsafe {
    *result = std::ptr::null_mut();
    if *iid != IUnknown::IID && *iid != IID_ITHUMBNAIL_PROVIDER {
      return E_NOINTERFACE;
    }
    *result = this;
    thumbnail_add_ref(this);
  }
  HRESULT(0)
}

unsafe extern "system" fn thumbnail_add_ref(this: *mut c_void) -> u32 {
  let object = unsafe { &*this.cast::<GeneratedThumbnailProviderFake>() };
  let count = object.references.fetch_add(1, Ordering::SeqCst) + 1;
  THUMBNAIL_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  count
}

unsafe extern "system" fn thumbnail_release(this: *mut c_void) -> u32 {
  let object = unsafe { &*this.cast::<GeneratedThumbnailProviderFake>() };
  let count = object.references.fetch_sub(1, Ordering::SeqCst) - 1;
  THUMBNAIL_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  if count == 0 {
    unsafe {
      drop(Box::from_raw(this.cast::<GeneratedThumbnailProviderFake>()));
    }
  }
  count
}

unsafe extern "system" fn get_thumbnail(
  _this: *mut c_void,
  size: u32,
  bitmap: *mut *mut c_void,
  alpha_type: *mut i32,
) -> HRESULT {
  THUMBNAIL_CALLS.fetch_add(1, Ordering::SeqCst);
  if size == 0 || bitmap.is_null() || alpha_type.is_null() {
    return E_POINTER;
  }
  if unsafe { !(*bitmap).is_null() } {
    return E_POINTER;
  }
  let bitmap_value = unsafe { windows::Win32::Graphics::Gdi::CreateBitmap(1, 1, 1, 1, None) };
  if bitmap_value.is_invalid() {
    return HRESULT(0x80004005u32 as i32);
  }
  unsafe {
    *bitmap = bitmap_value.0;
    *alpha_type = 2;
  }
  HRESULT(0)
}

static THUMBNAIL_VTABLE: GeneratedThumbnailProviderVtbl = GeneratedThumbnailProviderVtbl {
  base__: IUnknown_Vtbl {
    QueryInterface: thumbnail_query_interface,
    AddRef: thumbnail_add_ref,
    Release: thumbnail_release,
  },
  get_thumbnail,
};

#[napi(object)]
pub struct GeneratedThumbnailProviderStats {
  pub calls: u32,
  pub current_ref_count: u32,
}

#[napi]
pub fn create_generated_thumbnail_provider_fake() -> napi::Result<DynWinRTValue> {
  THUMBNAIL_CALLS.store(0, Ordering::SeqCst);
  THUMBNAIL_CURRENT_REF_COUNT.store(1, Ordering::SeqCst);
  let object = Box::new(GeneratedThumbnailProviderFake {
    vtable: &THUMBNAIL_VTABLE,
    references: AtomicU32::new(1),
  });
  let unknown = unsafe { IUnknown::from_raw(Box::into_raw(object).cast()) };
  crate::com::apartment_bound_com_object(unknown)
}

#[napi]
pub fn generated_thumbnail_provider_stats() -> GeneratedThumbnailProviderStats {
  GeneratedThumbnailProviderStats {
    calls: THUMBNAIL_CALLS.load(Ordering::SeqCst),
    current_ref_count: THUMBNAIL_CURRENT_REF_COUNT.load(Ordering::SeqCst),
  }
}

#[repr(C)]
struct GeneratedDataObjectVtbl {
  base__: IUnknown_Vtbl,
  get_data: unsafe extern "system" fn(
    *mut c_void,
    *const windows::Win32::System::Com::FORMATETC,
    *mut windows::Win32::System::Com::STGMEDIUM,
  ) -> HRESULT,
  get_data_here: unsafe extern "system" fn(
    *mut c_void,
    *const windows::Win32::System::Com::FORMATETC,
    *mut windows::Win32::System::Com::STGMEDIUM,
  ) -> HRESULT,
  query_get_data: unsafe extern "system" fn(
    *mut c_void,
    *const windows::Win32::System::Com::FORMATETC,
  ) -> HRESULT,
  get_canonical_format_etc: unsafe extern "system" fn(
    *mut c_void,
    *const windows::Win32::System::Com::FORMATETC,
    *mut windows::Win32::System::Com::FORMATETC,
  ) -> HRESULT,
  set_data: unsafe extern "system" fn(
    *mut c_void,
    *const windows::Win32::System::Com::FORMATETC,
    *const windows::Win32::System::Com::STGMEDIUM,
    i32,
  ) -> HRESULT,
  enum_format_etc: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
  d_advise: unsafe extern "system" fn(
    *mut c_void,
    *const windows::Win32::System::Com::FORMATETC,
    u32,
    *mut c_void,
    *mut u32,
  ) -> HRESULT,
  d_unadvise: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
  enum_d_advise: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct GeneratedDataObjectFake {
  vtable: *const GeneratedDataObjectVtbl,
  references: AtomicU32,
}

unsafe extern "system" fn data_object_query_interface(
  this: *mut c_void,
  iid: *const GUID,
  result: *mut *mut c_void,
) -> HRESULT {
  if iid.is_null() || result.is_null() {
    return E_POINTER;
  }
  unsafe {
    *result = std::ptr::null_mut();
    if *iid != IUnknown::IID && *iid != IID_IDATA_OBJECT {
      return E_NOINTERFACE;
    }
    *result = this;
    data_object_add_ref(this);
  }
  HRESULT(0)
}

unsafe extern "system" fn data_object_add_ref(this: *mut c_void) -> u32 {
  let object = unsafe { &*this.cast::<GeneratedDataObjectFake>() };
  let count = object.references.fetch_add(1, Ordering::SeqCst) + 1;
  DATA_OBJECT_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  count
}

unsafe extern "system" fn data_object_release(this: *mut c_void) -> u32 {
  let object = unsafe { &*this.cast::<GeneratedDataObjectFake>() };
  let count = object.references.fetch_sub(1, Ordering::SeqCst) - 1;
  DATA_OBJECT_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  if count == 0 {
    unsafe {
      drop(Box::from_raw(this.cast::<GeneratedDataObjectFake>()));
    }
  }
  count
}

fn valid_hglobal_format(format: *const windows::Win32::System::Com::FORMATETC) -> bool {
  valid_data_format(format, windows::Win32::System::Com::TYMED_HGLOBAL)
}

fn valid_data_format(
  format: *const windows::Win32::System::Com::FORMATETC,
  tymed: windows::Win32::System::Com::TYMED,
) -> bool {
  !format.is_null()
    && unsafe {
      (*format).cfFormat == 13
        && (*format).ptd.is_null()
        && (*format).dwAspect == 1
        && (*format).lindex == -1
        && (*format).tymed == tymed.0 as u32
    }
}

unsafe fn write_hglobal_bytes(
  medium: *mut windows::Win32::System::Com::STGMEDIUM,
  bytes: &[u8],
) -> HRESULT {
  if medium.is_null() || unsafe { (*medium).tymed != 0 } {
    return E_POINTER;
  }
  let handle = match unsafe {
    windows::Win32::System::Memory::GlobalAlloc(
      windows::Win32::System::Memory::GMEM_MOVEABLE | windows::Win32::System::Memory::GMEM_ZEROINIT,
      bytes.len(),
    )
  } {
    Ok(handle) => handle,
    Err(_) => return HRESULT(0x8007000eu32 as i32),
  };
  let data = unsafe { windows::Win32::System::Memory::GlobalLock(handle) };
  if data.is_null() {
    unsafe {
      let _ = windows::Win32::Foundation::GlobalFree(Some(handle));
    }
    return HRESULT(0x8007000eu32 as i32);
  }
  unsafe {
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast::<u8>(), bytes.len());
    let _ = windows::Win32::System::Memory::GlobalUnlock(handle);
    medium.write(windows::Win32::System::Com::STGMEDIUM {
      tymed: windows::Win32::System::Com::TYMED_HGLOBAL.0 as u32,
      u: windows::Win32::System::Com::STGMEDIUM_0 { hGlobal: handle },
      pUnkForRelease: std::mem::ManuallyDrop::new(None),
    });
  }
  DATA_OBJECT_LAST_OUTPUT_HANDLE.store(handle.0.addr(), Ordering::SeqCst);
  HRESULT(0)
}

unsafe fn read_hglobal_bytes(
  medium: *const windows::Win32::System::Com::STGMEDIUM,
) -> Option<Vec<u8>> {
  if medium.is_null()
    || unsafe { (*medium).tymed } != windows::Win32::System::Com::TYMED_HGLOBAL.0 as u32
  {
    return None;
  }
  let handle = unsafe { (*medium).u.hGlobal };
  let size = unsafe { windows::Win32::System::Memory::GlobalSize(handle) };
  let data = unsafe { windows::Win32::System::Memory::GlobalLock(handle) };
  if size > 0 && data.is_null() {
    return None;
  }
  let bytes = if size == 0 {
    Vec::new()
  } else {
    unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size) }.to_vec()
  };
  if !data.is_null() {
    unsafe {
      let _ = windows::Win32::System::Memory::GlobalUnlock(handle);
    }
  }
  Some(bytes)
}

fn hglobal_handle_released(address: usize) -> bool {
  address != 0
    && unsafe {
      windows::Win32::System::Memory::GlobalSize(windows::Win32::Foundation::HGLOBAL(
        std::ptr::with_exposed_provenance_mut(address),
      ))
    } == 0
}

unsafe extern "system" fn data_object_get_data(
  _this: *mut c_void,
  format: *const windows::Win32::System::Com::FORMATETC,
  medium: *mut windows::Win32::System::Com::STGMEDIUM,
) -> HRESULT {
  DATA_OBJECT_GET_DATA_CALLS.fetch_add(1, Ordering::SeqCst);
  use windows::Win32::System::Com::{
    CoTaskMemAlloc, StructuredStorage::CreateStreamOnHGlobal, TYMED_FILE, TYMED_ISTREAM,
  };
  if medium.is_null() || unsafe { (*medium).tymed != 0 } {
    return E_POINTER;
  }
  if valid_data_format(format, TYMED_ISTREAM) {
    let stream = match unsafe { CreateStreamOnHGlobal(Default::default(), true) } {
      Ok(stream) => stream,
      Err(error) => return error.code(),
    };
    unsafe {
      (*medium).u.pstm = std::mem::ManuallyDrop::new(Some(stream));
      (*medium).tymed = TYMED_ISTREAM.0 as u32;
    }
    return HRESULT(0);
  }
  if valid_data_format(format, TYMED_FILE) {
    let Ok(directory) = std::env::current_dir() else {
      return E_FAIL;
    };
    let path = directory.join(format!("data-object-{}.bin", std::process::id()));
    let Some(name) = path.to_str() else {
      return E_FAIL;
    };
    let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
    if std::fs::File::create_new(&path).is_err() {
      return E_FAIL;
    }
    let output = unsafe { CoTaskMemAlloc(std::mem::size_of_val(wide.as_slice())) }.cast::<u16>();
    if output.is_null() {
      let _ = std::fs::remove_file(path);
      return HRESULT(0x8007000eu32 as i32);
    }
    unsafe {
      std::ptr::copy_nonoverlapping(wide.as_ptr(), output, wide.len());
      (*medium).u.lpszFileName = PWSTR(output);
      (*medium).tymed = TYMED_FILE.0 as u32;
    }
    return HRESULT(0);
  }
  if !valid_hglobal_format(format) {
    return HRESULT(0x80040064u32 as i32);
  }
  unsafe { write_hglobal_bytes(medium, &[1, 2, 3, 4]) }
}

unsafe extern "system" fn data_object_get_data_here(
  _this: *mut c_void,
  format: *const windows::Win32::System::Com::FORMATETC,
  medium: *mut windows::Win32::System::Com::STGMEDIUM,
) -> HRESULT {
  DATA_OBJECT_GET_DATA_HERE_CALLS.fetch_add(1, Ordering::SeqCst);
  if !valid_hglobal_format(format) {
    return HRESULT(0x80040064u32 as i32);
  }
  let Some(mut bytes) = (unsafe { read_hglobal_bytes(medium) }) else {
    return HRESULT(0x80040069u32 as i32);
  };
  if bytes.len() < 4 {
    return HRESULT(0x80030070u32 as i32);
  }
  bytes[..4].copy_from_slice(&[9, 8, 7, 6]);
  let handle = unsafe { (*medium).u.hGlobal };
  DATA_OBJECT_LAST_GET_DATA_HERE_HANDLE.store(handle.0.addr(), Ordering::SeqCst);
  let data = unsafe { windows::Win32::System::Memory::GlobalLock(handle) };
  unsafe {
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast::<u8>(), bytes.len());
    let _ = windows::Win32::System::Memory::GlobalUnlock(handle);
  }
  HRESULT(0)
}

unsafe extern "system" fn data_object_query_get_data(
  _this: *mut c_void,
  format: *const windows::Win32::System::Com::FORMATETC,
) -> HRESULT {
  DATA_OBJECT_QUERY_GET_DATA_CALLS.fetch_add(1, Ordering::SeqCst);
  if valid_hglobal_format(format) {
    HRESULT(0)
  } else {
    HRESULT(0x80040064u32 as i32)
  }
}

unsafe extern "system" fn data_object_get_canonical_format_etc(
  _this: *mut c_void,
  input: *const windows::Win32::System::Com::FORMATETC,
  output: *mut windows::Win32::System::Com::FORMATETC,
) -> HRESULT {
  DATA_OBJECT_CANONICAL_CALLS.fetch_add(1, Ordering::SeqCst);
  if !valid_hglobal_format(input) || output.is_null() {
    return E_POINTER;
  }
  let mode = DATA_OBJECT_CANONICAL_MODE.load(Ordering::SeqCst);
  match mode {
    -1 => return HRESULT(0x80004005u32 as i32),
    2 => return HRESULT(0x40130),
    3 => {
      // DATA_S_SAMEFORMATETC must not decode these invalid scalar fields.
      unsafe {
        output.write(windows::Win32::System::Com::FORMATETC {
          cfFormat: 0,
          ptd: std::ptr::null_mut(),
          dwAspect: u32::MAX,
          lindex: i32::MIN,
          tymed: u32::MAX,
        });
      }
      return HRESULT(0x40130);
    }
    _ => {}
  }
  unsafe {
    output.write(windows::Win32::System::Com::FORMATETC {
      cfFormat: 1,
      ptd: std::ptr::null_mut(),
      dwAspect: 4,
      lindex: 7,
      tymed: match mode {
        0 => 0,
        1 => u32::MAX,
        _ => windows::Win32::System::Com::TYMED_HGLOBAL.0 as u32,
      },
    });
  }
  HRESULT(if mode == 4 { 1 } else { 0 })
}

unsafe extern "system" fn data_object_set_data(
  _this: *mut c_void,
  format: *const windows::Win32::System::Com::FORMATETC,
  medium: *const windows::Win32::System::Com::STGMEDIUM,
  release_medium: i32,
) -> HRESULT {
  DATA_OBJECT_SET_DATA_CALLS.fetch_add(1, Ordering::SeqCst);
  DATA_OBJECT_LAST_SET_RELEASE.store(release_medium, Ordering::SeqCst);
  use windows::Win32::System::Com::{TYMED_FILE, TYMED_ISTREAM};
  if release_medium == 0 && !medium.is_null() {
    let medium = unsafe { &*medium };
    if valid_data_format(format, TYMED_FILE)
      && medium.tymed == TYMED_FILE.0 as u32
      && unsafe { medium.u.lpszFileName.to_string() }
        .is_ok_and(|path| std::path::Path::new(&path).is_file())
    {
      return HRESULT(0);
    }
    if valid_data_format(format, TYMED_ISTREAM)
      && medium.tymed == TYMED_ISTREAM.0 as u32
      && unsafe { &medium.u.pstm }
        .as_ref()
        .is_some_and(|stream| unsafe { stream.SetSize(12) }.is_ok())
    {
      return HRESULT(0);
    }
  }
  if !medium.is_null()
    && unsafe { (*medium).tymed } == windows::Win32::System::Com::TYMED_HGLOBAL.0 as u32
  {
    DATA_OBJECT_LAST_SET_DATA_HANDLE
      .store(unsafe { (*medium).u.hGlobal }.0.addr(), Ordering::SeqCst);
  }
  if !valid_hglobal_format(format)
    || release_medium != 0
    || unsafe { read_hglobal_bytes(medium) }.as_deref() != Some(&[5, 6, 7, 8])
  {
    return HRESULT(0x80070057u32 as i32);
  }
  HRESULT(0)
}

unsafe extern "system" fn data_object_enum_format_etc(
  _this: *mut c_void,
  _direction: u32,
  _result: *mut *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn data_object_d_advise(
  _this: *mut c_void,
  _format: *const windows::Win32::System::Com::FORMATETC,
  _flags: u32,
  _sink: *mut c_void,
  _connection: *mut u32,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn data_object_d_unadvise(_this: *mut c_void, _connection: u32) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn data_object_enum_d_advise(
  _this: *mut c_void,
  _result: *mut *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

static DATA_OBJECT_VTABLE: GeneratedDataObjectVtbl = GeneratedDataObjectVtbl {
  base__: IUnknown_Vtbl {
    QueryInterface: data_object_query_interface,
    AddRef: data_object_add_ref,
    Release: data_object_release,
  },
  get_data: data_object_get_data,
  get_data_here: data_object_get_data_here,
  query_get_data: data_object_query_get_data,
  get_canonical_format_etc: data_object_get_canonical_format_etc,
  set_data: data_object_set_data,
  enum_format_etc: data_object_enum_format_etc,
  d_advise: data_object_d_advise,
  d_unadvise: data_object_d_unadvise,
  enum_d_advise: data_object_enum_d_advise,
};

#[napi(object)]
pub struct GeneratedDataObjectStats {
  pub get_data_calls: u32,
  pub get_data_here_calls: u32,
  pub query_get_data_calls: u32,
  pub canonical_calls: u32,
  pub set_data_calls: u32,
  pub last_set_release: i32,
  pub output_released: bool,
  pub get_data_here_input_released: bool,
  pub set_data_input_released: bool,
  pub current_ref_count: u32,
}

#[napi]
pub fn create_generated_data_object_fake() -> napi::Result<DynWinRTValue> {
  DATA_OBJECT_GET_DATA_CALLS.store(0, Ordering::SeqCst);
  DATA_OBJECT_GET_DATA_HERE_CALLS.store(0, Ordering::SeqCst);
  DATA_OBJECT_QUERY_GET_DATA_CALLS.store(0, Ordering::SeqCst);
  DATA_OBJECT_CANONICAL_CALLS.store(0, Ordering::SeqCst);
  DATA_OBJECT_CANONICAL_MODE.store(0, Ordering::SeqCst);
  DATA_OBJECT_SET_DATA_CALLS.store(0, Ordering::SeqCst);
  DATA_OBJECT_LAST_SET_RELEASE.store(-1, Ordering::SeqCst);
  DATA_OBJECT_LAST_OUTPUT_HANDLE.store(0, Ordering::SeqCst);
  DATA_OBJECT_LAST_GET_DATA_HERE_HANDLE.store(0, Ordering::SeqCst);
  DATA_OBJECT_LAST_SET_DATA_HANDLE.store(0, Ordering::SeqCst);
  DATA_OBJECT_CURRENT_REF_COUNT.store(1, Ordering::SeqCst);
  let object = Box::new(GeneratedDataObjectFake {
    vtable: &DATA_OBJECT_VTABLE,
    references: AtomicU32::new(1),
  });
  let unknown = unsafe { IUnknown::from_raw(Box::into_raw(object).cast()) };
  crate::com::apartment_bound_com_object(unknown)
}

#[napi]
pub fn set_generated_data_object_canonical_mode(mode: i32) -> napi::Result<()> {
  if !matches!(mode, -1..=4) {
    return Err(napi::Error::from_reason(
      "IDataObject canonical test mode must be between -1 and 4",
    ));
  }
  DATA_OBJECT_CANONICAL_MODE.store(mode, Ordering::SeqCst);
  Ok(())
}

#[napi]
pub fn generated_data_object_stats() -> GeneratedDataObjectStats {
  GeneratedDataObjectStats {
    get_data_calls: DATA_OBJECT_GET_DATA_CALLS.load(Ordering::SeqCst),
    get_data_here_calls: DATA_OBJECT_GET_DATA_HERE_CALLS.load(Ordering::SeqCst),
    query_get_data_calls: DATA_OBJECT_QUERY_GET_DATA_CALLS.load(Ordering::SeqCst),
    canonical_calls: DATA_OBJECT_CANONICAL_CALLS.load(Ordering::SeqCst),
    set_data_calls: DATA_OBJECT_SET_DATA_CALLS.load(Ordering::SeqCst),
    last_set_release: DATA_OBJECT_LAST_SET_RELEASE.load(Ordering::SeqCst),
    output_released: hglobal_handle_released(DATA_OBJECT_LAST_OUTPUT_HANDLE.load(Ordering::SeqCst)),
    get_data_here_input_released: hglobal_handle_released(
      DATA_OBJECT_LAST_GET_DATA_HERE_HANDLE.load(Ordering::SeqCst),
    ),
    set_data_input_released: hglobal_handle_released(
      DATA_OBJECT_LAST_SET_DATA_HANDLE.load(Ordering::SeqCst),
    ),
    current_ref_count: DATA_OBJECT_CURRENT_REF_COUNT.load(Ordering::SeqCst),
  }
}

#[repr(C)]
struct GeneratedOleCacheFake {
  vtable: *const IOleCache2_Vtbl,
  references: AtomicU32,
}

unsafe extern "system" fn ole_cache_query_interface(
  this: *mut c_void,
  iid: *const GUID,
  result: *mut *mut c_void,
) -> HRESULT {
  if iid.is_null() || result.is_null() {
    return E_POINTER;
  }
  unsafe {
    *result = std::ptr::null_mut();
    if *iid != IUnknown::IID && *iid != IOleCache::IID && *iid != IOleCache2::IID {
      return E_NOINTERFACE;
    }
    *result = this;
    ole_cache_add_ref(this);
  }
  HRESULT(0)
}

unsafe extern "system" fn ole_cache_add_ref(this: *mut c_void) -> u32 {
  let object = unsafe { &*this.cast::<GeneratedOleCacheFake>() };
  let count = object.references.fetch_add(1, Ordering::SeqCst) + 1;
  OLE_CACHE_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  count
}

unsafe extern "system" fn ole_cache_release(this: *mut c_void) -> u32 {
  let object = unsafe { &*this.cast::<GeneratedOleCacheFake>() };
  let count = object.references.fetch_sub(1, Ordering::SeqCst) - 1;
  OLE_CACHE_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  if count == 0 {
    unsafe {
      drop(Box::from_raw(this.cast::<GeneratedOleCacheFake>()));
    }
  }
  count
}

unsafe extern "system" fn ole_cache_cache(
  _this: *mut c_void,
  _format: *const windows::Win32::System::Com::FORMATETC,
  _flags: u32,
  _connection: *mut u32,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn ole_cache_uncache(_this: *mut c_void, _connection: u32) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn ole_cache_enum_cache(
  _this: *mut c_void,
  _result: *mut *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn ole_cache_init_cache(
  _this: *mut c_void,
  _data_object: *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn ole_cache_set_data(
  _this: *mut c_void,
  format: *const windows::Win32::System::Com::FORMATETC,
  medium: *const windows::Win32::System::Com::STGMEDIUM,
  release_medium: BOOL,
) -> HRESULT {
  OLE_CACHE_SET_DATA_CALLS.fetch_add(1, Ordering::SeqCst);
  OLE_CACHE_LAST_SET_RELEASE.store(release_medium.0, Ordering::SeqCst);
  // Reject ownership transfer before touching the borrowed allocation.
  if release_medium.0 != 0 {
    return HRESULT(0x80070057u32 as i32);
  }
  if !valid_hglobal_format(format)
    || medium.is_null()
    || unsafe { (*medium).pUnkForRelease.is_some() }
    || unsafe { read_hglobal_bytes(medium) }.as_deref() != Some(&[5, 6, 7, 8])
  {
    return HRESULT(0x80070057u32 as i32);
  }
  OLE_CACHE_LAST_SET_DATA_HANDLE.store(unsafe { (*medium).u.hGlobal }.0.addr(), Ordering::SeqCst);
  OLE_CACHE_BORROWED_INPUT_CALLS.fetch_add(1, Ordering::SeqCst);
  HRESULT(0)
}

unsafe extern "system" fn ole_cache_update_cache(
  _this: *mut c_void,
  _data_object: *mut c_void,
  _flags: UPDFCACHE_FLAGS,
  _reserved: *const c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn ole_cache_discard_cache(_this: *mut c_void, _options: u32) -> HRESULT {
  E_NOTIMPL
}

static OLE_CACHE_VTABLE: IOleCache2_Vtbl = IOleCache2_Vtbl {
  base__: IOleCache_Vtbl {
    base__: IUnknown_Vtbl {
      QueryInterface: ole_cache_query_interface,
      AddRef: ole_cache_add_ref,
      Release: ole_cache_release,
    },
    Cache: ole_cache_cache,
    Uncache: ole_cache_uncache,
    EnumCache: ole_cache_enum_cache,
    InitCache: ole_cache_init_cache,
    SetData: ole_cache_set_data,
  },
  UpdateCache: ole_cache_update_cache,
  DiscardCache: ole_cache_discard_cache,
};

#[napi(object)]
pub struct GeneratedOleCacheStats {
  pub set_data_calls: u32,
  pub borrowed_input_calls: u32,
  pub last_set_release: i32,
  pub set_data_input_released: bool,
  pub current_ref_count: u32,
}

#[napi]
pub fn create_generated_ole_cache_fake() -> napi::Result<DynWinRTValue> {
  OLE_CACHE_SET_DATA_CALLS.store(0, Ordering::SeqCst);
  OLE_CACHE_BORROWED_INPUT_CALLS.store(0, Ordering::SeqCst);
  OLE_CACHE_LAST_SET_RELEASE.store(-1, Ordering::SeqCst);
  OLE_CACHE_LAST_SET_DATA_HANDLE.store(0, Ordering::SeqCst);
  OLE_CACHE_CURRENT_REF_COUNT.store(1, Ordering::SeqCst);
  let object = Box::new(GeneratedOleCacheFake {
    vtable: &OLE_CACHE_VTABLE,
    references: AtomicU32::new(1),
  });
  let unknown = unsafe { IUnknown::from_raw(Box::into_raw(object).cast()) };
  crate::com::apartment_bound_com_object(unknown)
}

#[napi]
pub fn generated_ole_cache_stats() -> GeneratedOleCacheStats {
  GeneratedOleCacheStats {
    set_data_calls: OLE_CACHE_SET_DATA_CALLS.load(Ordering::SeqCst),
    borrowed_input_calls: OLE_CACHE_BORROWED_INPUT_CALLS.load(Ordering::SeqCst),
    last_set_release: OLE_CACHE_LAST_SET_RELEASE.load(Ordering::SeqCst),
    set_data_input_released: hglobal_handle_released(
      OLE_CACHE_LAST_SET_DATA_HANDLE.load(Ordering::SeqCst),
    ),
    current_ref_count: OLE_CACHE_CURRENT_REF_COUNT.load(Ordering::SeqCst),
  }
}

struct DeviceControlCounters {
  record_calls: AtomicU32,
  null_format_calls: AtomicU32,
  explicit_format_calls: AtomicU32,
  add_ref_calls: AtomicU32,
  release_calls: AtomicU32,
  current_ref_count: AtomicU32,
}

impl DeviceControlCounters {
  const fn new() -> Self {
    Self {
      record_calls: AtomicU32::new(0),
      null_format_calls: AtomicU32::new(0),
      explicit_format_calls: AtomicU32::new(0),
      add_ref_calls: AtomicU32::new(0),
      release_calls: AtomicU32::new(0),
      current_ref_count: AtomicU32::new(0),
    }
  }

  fn reset(&self) {
    for counter in [
      &self.record_calls,
      &self.null_format_calls,
      &self.explicit_format_calls,
      &self.add_ref_calls,
      &self.release_calls,
    ] {
      counter.store(0, Ordering::SeqCst);
    }
    self.current_ref_count.store(1, Ordering::SeqCst);
  }

  fn snapshot(&self) -> GeneratedDeviceControlStats {
    GeneratedDeviceControlStats {
      record_calls: self.record_calls.load(Ordering::SeqCst),
      null_format_calls: self.null_format_calls.load(Ordering::SeqCst),
      explicit_format_calls: self.explicit_format_calls.load(Ordering::SeqCst),
      add_ref_calls: self.add_ref_calls.load(Ordering::SeqCst),
      release_calls: self.release_calls.load(Ordering::SeqCst),
      current_ref_count: self.current_ref_count.load(Ordering::SeqCst),
    }
  }
}

static MDSP_DEVICE_CONTROL_COUNTERS: DeviceControlCounters = DeviceControlCounters::new();
static WMDM_DEVICE_CONTROL_COUNTERS: DeviceControlCounters = DeviceControlCounters::new();

#[repr(C)]
struct GeneratedDeviceControlFake {
  vtable: *const IUnknown_Vtbl,
  iid: GUID,
  references: AtomicU32,
  counters: &'static DeviceControlCounters,
}

unsafe extern "system" fn device_control_query_interface(
  this: *mut c_void,
  iid: *const GUID,
  result: *mut *mut c_void,
) -> HRESULT {
  if iid.is_null() || result.is_null() {
    return E_POINTER;
  }
  unsafe {
    *result = std::ptr::null_mut();
    let object = &*this.cast::<GeneratedDeviceControlFake>();
    if *iid != IUnknown::IID && *iid != object.iid {
      return E_NOINTERFACE;
    }
    *result = this;
    device_control_add_ref(this);
  }
  HRESULT(0)
}

unsafe extern "system" fn device_control_add_ref(this: *mut c_void) -> u32 {
  let object = unsafe { &*this.cast::<GeneratedDeviceControlFake>() };
  object.counters.add_ref_calls.fetch_add(1, Ordering::SeqCst);
  let count = object.references.fetch_add(1, Ordering::SeqCst) + 1;
  object
    .counters
    .current_ref_count
    .store(count, Ordering::SeqCst);
  count
}

unsafe extern "system" fn device_control_release(this: *mut c_void) -> u32 {
  let object = unsafe { &*this.cast::<GeneratedDeviceControlFake>() };
  object.counters.release_calls.fetch_add(1, Ordering::SeqCst);
  let count = object.references.fetch_sub(1, Ordering::SeqCst) - 1;
  object
    .counters
    .current_ref_count
    .store(count, Ordering::SeqCst);
  if count == 0 {
    unsafe {
      drop(Box::from_raw(this.cast::<GeneratedDeviceControlFake>()));
    }
  }
  count
}

unsafe extern "system" fn device_control_get_u32(_this: *mut c_void, _value: *mut u32) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn device_control_no_args(_this: *mut c_void) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn device_control_record(
  this: *mut c_void,
  format: *const WAVEFORMATEX,
) -> HRESULT {
  let counters = unsafe { &*this.cast::<GeneratedDeviceControlFake>() }.counters;
  counters.record_calls.fetch_add(1, Ordering::SeqCst);
  if format.is_null() {
    counters.null_format_calls.fetch_add(1, Ordering::SeqCst);
    return HRESULT(0);
  }
  // WAVEFORMATEX is packed; copy the header without forming aligned field references.
  let header = unsafe { format.read_unaligned() };
  if header.wFormatTag != 1
    || header.nChannels != 2
    || header.nSamplesPerSec != 48_000
    || header.nAvgBytesPerSec != 192_000
    || header.nBlockAlign != 4
    || header.wBitsPerSample != 16
    || header.cbSize != 0
  {
    return HRESULT(0x80070057u32 as i32);
  }
  counters
    .explicit_format_calls
    .fetch_add(1, Ordering::SeqCst);
  HRESULT(0)
}

unsafe extern "system" fn device_control_seek(
  _this: *mut c_void,
  _mode: u32,
  _offset: i32,
) -> HRESULT {
  E_NOTIMPL
}

static MDSP_DEVICE_CONTROL_VTABLE: IMDSPDeviceControl_Vtbl = IMDSPDeviceControl_Vtbl {
  base__: IUnknown_Vtbl {
    QueryInterface: device_control_query_interface,
    AddRef: device_control_add_ref,
    Release: device_control_release,
  },
  GetDCStatus: device_control_get_u32,
  GetCapabilities: device_control_get_u32,
  Play: device_control_no_args,
  Record: device_control_record,
  Pause: device_control_no_args,
  Resume: device_control_no_args,
  Stop: device_control_no_args,
  Seek: device_control_seek,
};

static WMDM_DEVICE_CONTROL_VTABLE: IWMDMDeviceControl_Vtbl = IWMDMDeviceControl_Vtbl {
  base__: IUnknown_Vtbl {
    QueryInterface: device_control_query_interface,
    AddRef: device_control_add_ref,
    Release: device_control_release,
  },
  GetStatus: device_control_get_u32,
  GetCapabilities: device_control_get_u32,
  Play: device_control_no_args,
  Record: device_control_record,
  Pause: device_control_no_args,
  Resume: device_control_no_args,
  Stop: device_control_no_args,
  Seek: device_control_seek,
};

fn create_generated_device_control_fake(
  vtable: &'static IUnknown_Vtbl,
  iid: GUID,
  counters: &'static DeviceControlCounters,
) -> napi::Result<DynWinRTValue> {
  counters.reset();
  // Each object has its own full SDK vtable and advertises only its matching IID.
  let object = Box::new(GeneratedDeviceControlFake {
    vtable,
    iid,
    references: AtomicU32::new(1),
    counters,
  });
  let unknown = unsafe { IUnknown::from_raw(Box::into_raw(object).cast()) };
  crate::com::apartment_bound_com_object(unknown)
}

#[napi(object)]
pub struct GeneratedDeviceControlStats {
  pub record_calls: u32,
  pub null_format_calls: u32,
  pub explicit_format_calls: u32,
  pub add_ref_calls: u32,
  pub release_calls: u32,
  pub current_ref_count: u32,
}

#[napi]
pub fn create_generated_mdsp_device_control_fake() -> napi::Result<DynWinRTValue> {
  create_generated_device_control_fake(
    &MDSP_DEVICE_CONTROL_VTABLE.base__,
    IMDSPDeviceControl::IID,
    &MDSP_DEVICE_CONTROL_COUNTERS,
  )
}

#[napi]
pub fn create_generated_wmdm_device_control_fake() -> napi::Result<DynWinRTValue> {
  create_generated_device_control_fake(
    &WMDM_DEVICE_CONTROL_VTABLE.base__,
    IWMDMDeviceControl::IID,
    &WMDM_DEVICE_CONTROL_COUNTERS,
  )
}

#[napi]
pub fn generated_mdsp_device_control_stats() -> GeneratedDeviceControlStats {
  MDSP_DEVICE_CONTROL_COUNTERS.snapshot()
}

#[napi]
pub fn generated_wmdm_device_control_stats() -> GeneratedDeviceControlStats {
  WMDM_DEVICE_CONTROL_COUNTERS.snapshot()
}

#[repr(C)]
struct GeneratedAudioClientVtbl {
  base__: IUnknown_Vtbl,
  initialize:
    unsafe extern "system" fn(*mut c_void, i32, u32, i64, i64, *mut c_void, *const GUID) -> HRESULT,
  get_buffer_size: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
  get_stream_latency: unsafe extern "system" fn(*mut c_void, *mut i64) -> HRESULT,
  get_current_padding: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
  is_format_supported:
    unsafe extern "system" fn(*mut c_void, i32, *mut c_void, *mut *mut c_void) -> HRESULT,
  get_mix_format: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
  get_device_period: unsafe extern "system" fn(*mut c_void, *mut i64, *mut i64) -> HRESULT,
  start: unsafe extern "system" fn(*mut c_void) -> HRESULT,
  stop: unsafe extern "system" fn(*mut c_void) -> HRESULT,
  reset: unsafe extern "system" fn(*mut c_void) -> HRESULT,
  set_event_handle: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
  get_service: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct GeneratedAudioClientFake {
  vtable: *const GeneratedAudioClientVtbl,
  references: AtomicU32,
  supports_audio_client: bool,
}

unsafe extern "system" fn audio_query_interface(
  this: *mut c_void,
  iid: *const GUID,
  result: *mut *mut c_void,
) -> HRESULT {
  if iid.is_null() || result.is_null() {
    return E_POINTER;
  }
  unsafe {
    *result = std::ptr::null_mut();
    let object = &*this.cast::<GeneratedAudioClientFake>();
    if *iid != IUnknown::IID && (*iid != IID_IAUDIO_CLIENT || !object.supports_audio_client) {
      return E_NOINTERFACE;
    }
    *result = this;
    audio_add_ref(this);
  }
  HRESULT(0)
}

unsafe extern "system" fn audio_add_ref(this: *mut c_void) -> u32 {
  AUDIO_ADD_REF_CALLS.fetch_add(1, Ordering::SeqCst);
  let object = unsafe { &*this.cast::<GeneratedAudioClientFake>() };
  let count = object.references.fetch_add(1, Ordering::SeqCst) + 1;
  AUDIO_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  count
}

unsafe extern "system" fn audio_release(this: *mut c_void) -> u32 {
  AUDIO_RELEASE_CALLS.fetch_add(1, Ordering::SeqCst);
  let object = unsafe { &*this.cast::<GeneratedAudioClientFake>() };
  let count = object.references.fetch_sub(1, Ordering::SeqCst) - 1;
  AUDIO_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  if count == 0 {
    unsafe {
      drop(Box::from_raw(this.cast::<GeneratedAudioClientFake>()));
    }
  }
  count
}

fn valid_audio_format(format: *const c_void) -> bool {
  if format.is_null() {
    return false;
  }
  let bytes = unsafe { std::slice::from_raw_parts(format.cast::<u8>(), 18) };
  u16::from_le_bytes([bytes[0], bytes[1]]) != 0
    && u16::from_le_bytes([bytes[2], bytes[3]]) != 0
    && u32::from_le_bytes(bytes[4..8].try_into().unwrap()) != 0
    && u32::from_le_bytes(bytes[8..12].try_into().unwrap()) != 0
    && u16::from_le_bytes([bytes[12], bytes[13]]) != 0
}

unsafe fn write_audio_format(
  output: *mut *mut c_void,
  channels: u16,
  samples_per_second: u32,
  bits_per_sample: u16,
) -> HRESULT {
  if output.is_null() {
    return E_POINTER;
  }
  let block_align = channels * (bits_per_sample / 8);
  let average_bytes_per_second = samples_per_second * u32::from(block_align);
  let mut bytes = Vec::with_capacity(18);
  bytes.extend_from_slice(&1u16.to_le_bytes());
  bytes.extend_from_slice(&channels.to_le_bytes());
  bytes.extend_from_slice(&samples_per_second.to_le_bytes());
  bytes.extend_from_slice(&average_bytes_per_second.to_le_bytes());
  bytes.extend_from_slice(&block_align.to_le_bytes());
  bytes.extend_from_slice(&bits_per_sample.to_le_bytes());
  bytes.extend_from_slice(&0u16.to_le_bytes());
  let allocation = unsafe { windows::Win32::System::Com::CoTaskMemAlloc(bytes.len()) };
  if allocation.is_null() {
    return HRESULT(0x8007000eu32 as i32);
  }
  unsafe {
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), allocation.cast(), bytes.len());
    output.write(allocation);
  }
  HRESULT(0)
}

unsafe extern "system" fn audio_initialize(
  _this: *mut c_void,
  _share_mode: i32,
  _stream_flags: u32,
  _buffer_duration: i64,
  _periodicity: i64,
  format: *mut c_void,
  _session: *const GUID,
) -> HRESULT {
  if !valid_audio_format(format.cast_const()) {
    return HRESULT(0x80070057u32 as i32);
  }
  AUDIO_INITIALIZE_CALLS.fetch_add(1, Ordering::SeqCst);
  HRESULT(0)
}

unsafe extern "system" fn audio_get_u32(_this: *mut c_void, _value: *mut u32) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn audio_get_i64(_this: *mut c_void, _value: *mut i64) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn audio_is_format_supported(
  _this: *mut c_void,
  share_mode: i32,
  format: *mut c_void,
  closest: *mut *mut c_void,
) -> HRESULT {
  if !valid_audio_format(format.cast_const()) {
    return HRESULT(0x80070057u32 as i32);
  }
  if (share_mode == 0 && closest.is_null()) || (share_mode == 1 && !closest.is_null()) {
    return E_POINTER;
  }
  if !matches!(share_mode, 0 | 1) {
    return HRESULT(0x80070057u32 as i32);
  }
  AUDIO_IS_FORMAT_SUPPORTED_CALLS.fetch_add(1, Ordering::SeqCst);
  AUDIO_LAST_SHARE_MODE.store(share_mode, Ordering::SeqCst);
  AUDIO_LAST_FORMAT_TAG.store(
    unsafe { u32::from(*format.cast::<u16>()) },
    Ordering::SeqCst,
  );
  if !closest.is_null() {
    unsafe {
      *closest = std::ptr::null_mut();
    }
  }
  match AUDIO_FORMAT_SUPPORT_MODE.load(Ordering::SeqCst) {
    0 => HRESULT(0),
    1 if share_mode == 0 => {
      let result = unsafe { write_audio_format(closest, 1, 44_100, 16) };
      if result.is_ok() {
        HRESULT(1)
      } else {
        result
      }
    }
    1 => HRESULT(0x88890008u32 as i32),
    _ => HRESULT(0x80004005u32 as i32),
  }
}

unsafe extern "system" fn audio_get_mix_format(
  _this: *mut c_void,
  format: *mut *mut c_void,
) -> HRESULT {
  AUDIO_GET_MIX_FORMAT_CALLS.fetch_add(1, Ordering::SeqCst);
  unsafe { write_audio_format(format, 2, 48_000, 16) }
}

unsafe extern "system" fn audio_get_device_period(
  _this: *mut c_void,
  _default: *mut i64,
  _minimum: *mut i64,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn audio_no_args(_this: *mut c_void) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn audio_set_event_handle(
  _this: *mut c_void,
  _event: *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn audio_get_service(
  this: *mut c_void,
  _iid: *const GUID,
  result: *mut *mut c_void,
) -> HRESULT {
  if result.is_null() {
    return E_POINTER;
  }
  AUDIO_GET_SERVICE_CALLS.fetch_add(1, Ordering::SeqCst);
  let mode = AUDIO_GET_SERVICE_MODE.load(Ordering::SeqCst);
  unsafe {
    *result = std::ptr::null_mut();
    if mode == 2 {
      return HRESULT(0);
    }
    if mode == -2 {
      return HRESULT(0x80004005u32 as i32);
    }
    if mode.abs() == 3 {
      *result = windows::core::BSTR::from("stage2-bstr")
        .into_raw()
        .cast_mut()
        .cast();
      return if mode < 0 {
        HRESULT(0x80004005u32 as i32)
      } else {
        HRESULT(0)
      };
    }
    if mode.abs() == 4 {
      *result =
        windows::Win32::System::Memory::LocalAlloc(windows::Win32::System::Memory::LMEM_FIXED, 32)
          .map_or(std::ptr::null_mut(), |value| value.0);
      return if mode < 0 {
        HRESULT(0x80004005u32 as i32)
      } else {
        HRESULT(0)
      };
    }
    if mode.abs() == 5 {
      *result =
        windows::Win32::System::Memory::GlobalAlloc(windows::Win32::System::Memory::GMEM_FIXED, 32)
          .map_or(std::ptr::null_mut(), |value| value.0);
      return if mode < 0 {
        HRESULT(0x80004005u32 as i32)
      } else {
        HRESULT(0)
      };
    }
    audio_add_ref(this);
    *result = this;
  }
  if mode == 1 {
    HRESULT(0x80004005u32 as i32)
  } else {
    HRESULT(0)
  }
}

static AUDIO_VTABLE: GeneratedAudioClientVtbl = GeneratedAudioClientVtbl {
  base__: IUnknown_Vtbl {
    QueryInterface: audio_query_interface,
    AddRef: audio_add_ref,
    Release: audio_release,
  },
  initialize: audio_initialize,
  get_buffer_size: audio_get_u32,
  get_stream_latency: audio_get_i64,
  get_current_padding: audio_get_u32,
  is_format_supported: audio_is_format_supported,
  get_mix_format: audio_get_mix_format,
  get_device_period: audio_get_device_period,
  start: audio_no_args,
  stop: audio_no_args,
  reset: audio_no_args,
  set_event_handle: audio_set_event_handle,
  get_service: audio_get_service,
};

#[napi(object)]
pub struct GeneratedAudioClientStats {
  pub initialize_calls: u32,
  pub is_format_supported_calls: u32,
  pub get_mix_format_calls: u32,
  pub get_service_calls: u32,
  pub last_share_mode: i32,
  pub last_format_tag: u32,
  pub add_ref_calls: u32,
  pub release_calls: u32,
  pub current_ref_count: u32,
}

fn create_generated_audio_client_unknown(supports_audio_client: bool) -> IUnknown {
  AUDIO_INITIALIZE_CALLS.store(0, Ordering::SeqCst);
  AUDIO_IS_FORMAT_SUPPORTED_CALLS.store(0, Ordering::SeqCst);
  AUDIO_GET_MIX_FORMAT_CALLS.store(0, Ordering::SeqCst);
  AUDIO_GET_SERVICE_CALLS.store(0, Ordering::SeqCst);
  AUDIO_LAST_SHARE_MODE.store(0, Ordering::SeqCst);
  AUDIO_LAST_FORMAT_TAG.store(0, Ordering::SeqCst);
  AUDIO_FORMAT_SUPPORT_MODE.store(0, Ordering::SeqCst);
  AUDIO_GET_SERVICE_MODE.store(0, Ordering::SeqCst);
  AUDIO_ADD_REF_CALLS.store(0, Ordering::SeqCst);
  AUDIO_RELEASE_CALLS.store(0, Ordering::SeqCst);
  AUDIO_CURRENT_REF_COUNT.store(1, Ordering::SeqCst);
  let object = Box::new(GeneratedAudioClientFake {
    vtable: &AUDIO_VTABLE,
    references: AtomicU32::new(1),
    supports_audio_client,
  });
  unsafe { IUnknown::from_raw(Box::into_raw(object).cast()) }
}

#[napi]
pub fn create_generated_audio_client_fake() -> napi::Result<DynWinRTValue> {
  crate::com::apartment_bound_com_object(create_generated_audio_client_unknown(true))
}

#[napi]
pub fn set_generated_audio_client_format_support_mode(mode: i32) -> napi::Result<()> {
  if !(-1..=1).contains(&mode) {
    return Err(napi::Error::from_reason(
      "generated audio format-support mode must be -1, 0, or 1",
    ));
  }
  AUDIO_FORMAT_SUPPORT_MODE.store(mode, Ordering::SeqCst);
  Ok(())
}

#[napi]
pub fn set_generated_audio_client_get_service_mode(mode: i32) -> napi::Result<()> {
  if !(-5..=5).contains(&mode) {
    return Err(napi::Error::from_reason(
      "generated audio GetService mode must be between -5 and 5",
    ));
  }
  AUDIO_GET_SERVICE_MODE.store(mode, Ordering::SeqCst);
  Ok(())
}

#[napi]
pub fn generated_audio_client_stats() -> GeneratedAudioClientStats {
  GeneratedAudioClientStats {
    initialize_calls: AUDIO_INITIALIZE_CALLS.load(Ordering::SeqCst),
    is_format_supported_calls: AUDIO_IS_FORMAT_SUPPORTED_CALLS.load(Ordering::SeqCst),
    get_mix_format_calls: AUDIO_GET_MIX_FORMAT_CALLS.load(Ordering::SeqCst),
    get_service_calls: AUDIO_GET_SERVICE_CALLS.load(Ordering::SeqCst),
    last_share_mode: AUDIO_LAST_SHARE_MODE.load(Ordering::SeqCst),
    last_format_tag: AUDIO_LAST_FORMAT_TAG.load(Ordering::SeqCst),
    add_ref_calls: AUDIO_ADD_REF_CALLS.load(Ordering::SeqCst),
    release_calls: AUDIO_RELEASE_CALLS.load(Ordering::SeqCst),
    current_ref_count: AUDIO_CURRENT_REF_COUNT.load(Ordering::SeqCst),
  }
}

#[repr(C)]
struct GeneratedMmDeviceFake {
  vtable: *const IMMDevice_Vtbl,
  references: AtomicU32,
}

unsafe extern "system" fn mm_device_query_interface(
  this: *mut c_void,
  iid: *const GUID,
  result: *mut *mut c_void,
) -> HRESULT {
  if iid.is_null() || result.is_null() {
    return E_POINTER;
  }
  unsafe {
    *result = std::ptr::null_mut();
    if *iid != IUnknown::IID && *iid != IMMDevice::IID {
      return E_NOINTERFACE;
    }
    *result = this;
    mm_device_add_ref(this);
  }
  HRESULT(0)
}

unsafe extern "system" fn mm_device_add_ref(this: *mut c_void) -> u32 {
  MM_DEVICE_ADD_REF_CALLS.fetch_add(1, Ordering::SeqCst);
  let object = unsafe { &*this.cast::<GeneratedMmDeviceFake>() };
  let count = object.references.fetch_add(1, Ordering::SeqCst) + 1;
  MM_DEVICE_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  count
}

unsafe extern "system" fn mm_device_release(this: *mut c_void) -> u32 {
  MM_DEVICE_RELEASE_CALLS.fetch_add(1, Ordering::SeqCst);
  let object = unsafe { &*this.cast::<GeneratedMmDeviceFake>() };
  let count = object.references.fetch_sub(1, Ordering::SeqCst) - 1;
  MM_DEVICE_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  if count == 0 {
    unsafe {
      drop(Box::from_raw(this.cast::<GeneratedMmDeviceFake>()));
    }
  }
  count
}

unsafe extern "system" fn mm_device_activate(
  _this: *mut c_void,
  iid: *const GUID,
  context: CLSCTX,
  activation_params: *const PROPVARIANT,
  result: *mut *mut c_void,
) -> HRESULT {
  MM_DEVICE_ACTIVATE_CALLS.fetch_add(1, Ordering::SeqCst);
  if iid.is_null() || result.is_null() || context.0 != 1 || !activation_params.is_null() {
    return HRESULT(0x80070057u32 as i32);
  }
  if unsafe { iid.read_unaligned() } != IID_IAUDIO_CLIENT {
    return E_NOINTERFACE;
  }
  if unsafe { !(*result).is_null() } {
    return E_POINTER;
  }
  MM_DEVICE_VALIDATED_ACTIVATE_CALLS.fetch_add(1, Ordering::SeqCst);
  let mode = MM_DEVICE_ACTIVATE_MODE.load(Ordering::SeqCst);
  match mode {
    -1 => return HRESULT(0x80004005u32 as i32),
    1 => return HRESULT(0),
    _ => {}
  }
  // The negative-QI mode still returns a real object with a complete audio vtable.
  let audio = create_generated_audio_client_unknown(mode != 2);
  MM_DEVICE_RETURNED_AUDIO_OBJECTS.fetch_add(1, Ordering::SeqCst);
  unsafe {
    result.write(audio.into_raw());
  }
  HRESULT(0)
}

unsafe extern "system" fn mm_device_open_property_store(
  _this: *mut c_void,
  _access: STGM,
  _result: *mut *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn mm_device_get_id(_this: *mut c_void, result: *mut PWSTR) -> HRESULT {
  MM_DEVICE_GET_ID_CALLS.fetch_add(1, Ordering::SeqCst);
  if result.is_null() || unsafe { !(*result).0.is_null() } {
    return E_POINTER;
  }
  let id = "dynwinrt-fake-audio-endpoint"
    .encode_utf16()
    .chain(std::iter::once(0))
    .collect::<Vec<_>>();
  let allocation =
    unsafe { windows::Win32::System::Com::CoTaskMemAlloc(id.len() * std::mem::size_of::<u16>()) }
      .cast::<u16>();
  if allocation.is_null() {
    return HRESULT(0x8007000eu32 as i32);
  }
  unsafe {
    std::ptr::copy_nonoverlapping(id.as_ptr(), allocation, id.len());
    result.write(PWSTR(allocation));
  }
  HRESULT(0)
}

unsafe extern "system" fn mm_device_get_state(
  _this: *mut c_void,
  _state: *mut DEVICE_STATE,
) -> HRESULT {
  E_NOTIMPL
}

static MM_DEVICE_VTABLE: IMMDevice_Vtbl = IMMDevice_Vtbl {
  base__: IUnknown_Vtbl {
    QueryInterface: mm_device_query_interface,
    AddRef: mm_device_add_ref,
    Release: mm_device_release,
  },
  Activate: mm_device_activate,
  OpenPropertyStore: mm_device_open_property_store,
  GetId: mm_device_get_id,
  GetState: mm_device_get_state,
};

#[napi(object)]
pub struct GeneratedMmDeviceStats {
  pub activate_calls: u32,
  pub validated_activate_calls: u32,
  pub returned_audio_objects: u32,
  pub get_id_calls: u32,
  pub add_ref_calls: u32,
  pub release_calls: u32,
  pub current_ref_count: u32,
}

#[napi]
pub fn create_generated_mm_device_fake() -> napi::Result<DynWinRTValue> {
  MM_DEVICE_ACTIVATE_CALLS.store(0, Ordering::SeqCst);
  MM_DEVICE_VALIDATED_ACTIVATE_CALLS.store(0, Ordering::SeqCst);
  MM_DEVICE_ACTIVATE_MODE.store(0, Ordering::SeqCst);
  MM_DEVICE_RETURNED_AUDIO_OBJECTS.store(0, Ordering::SeqCst);
  MM_DEVICE_GET_ID_CALLS.store(0, Ordering::SeqCst);
  MM_DEVICE_ADD_REF_CALLS.store(0, Ordering::SeqCst);
  MM_DEVICE_RELEASE_CALLS.store(0, Ordering::SeqCst);
  MM_DEVICE_CURRENT_REF_COUNT.store(1, Ordering::SeqCst);
  let object = Box::new(GeneratedMmDeviceFake {
    vtable: &MM_DEVICE_VTABLE,
    references: AtomicU32::new(1),
  });
  let unknown = unsafe { IUnknown::from_raw(Box::into_raw(object).cast()) };
  crate::com::apartment_bound_com_object(unknown)
}

#[napi]
pub fn set_generated_mm_device_activate_mode(mode: i32) -> napi::Result<()> {
  if !(-1..=2).contains(&mode) {
    return Err(napi::Error::from_reason(
      "generated IMMDevice Activate mode must be -1, 0, 1, or 2",
    ));
  }
  MM_DEVICE_ACTIVATE_MODE.store(mode, Ordering::SeqCst);
  Ok(())
}

#[napi]
pub fn generated_mm_device_stats() -> GeneratedMmDeviceStats {
  GeneratedMmDeviceStats {
    activate_calls: MM_DEVICE_ACTIVATE_CALLS.load(Ordering::SeqCst),
    validated_activate_calls: MM_DEVICE_VALIDATED_ACTIVATE_CALLS.load(Ordering::SeqCst),
    returned_audio_objects: MM_DEVICE_RETURNED_AUDIO_OBJECTS.load(Ordering::SeqCst),
    get_id_calls: MM_DEVICE_GET_ID_CALLS.load(Ordering::SeqCst),
    add_ref_calls: MM_DEVICE_ADD_REF_CALLS.load(Ordering::SeqCst),
    release_calls: MM_DEVICE_RELEASE_CALLS.load(Ordering::SeqCst),
    current_ref_count: MM_DEVICE_CURRENT_REF_COUNT.load(Ordering::SeqCst),
  }
}

#[repr(C)]
struct GeneratedEvaluationContextVtbl {
  base__: IUnknown_Vtbl,
  bind_value: unsafe extern "system" fn(*mut c_void, *const c_void) -> HRESULT,
  get_value_by_name:
    unsafe extern "system" fn(*mut c_void, *const u16, *mut *mut c_void) -> HRESULT,
  clear: unsafe extern "system" fn(*mut c_void) -> HRESULT,
}

#[repr(C)]
struct GeneratedEvaluationContextFake {
  vtable: *const GeneratedEvaluationContextVtbl,
  references: AtomicU32,
}

unsafe extern "system" fn evaluation_query_interface(
  this: *mut c_void,
  iid: *const GUID,
  result: *mut *mut c_void,
) -> HRESULT {
  if iid.is_null() || result.is_null() {
    return E_POINTER;
  }
  unsafe {
    *result = std::ptr::null_mut();
    if *iid != IUnknown::IID && *iid != IID_IWINML_EVALUATION_CONTEXT {
      return E_NOINTERFACE;
    }
    *result = this;
    evaluation_add_ref(this);
  }
  HRESULT(0)
}

unsafe extern "system" fn evaluation_add_ref(this: *mut c_void) -> u32 {
  let object = unsafe { &*this.cast::<GeneratedEvaluationContextFake>() };
  let count = object.references.fetch_add(1, Ordering::SeqCst) + 1;
  EVALUATION_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  count
}

unsafe extern "system" fn evaluation_release(this: *mut c_void) -> u32 {
  let object = unsafe { &*this.cast::<GeneratedEvaluationContextFake>() };
  let count = object.references.fetch_sub(1, Ordering::SeqCst) - 1;
  EVALUATION_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  if count == 0 {
    unsafe {
      drop(Box::from_raw(this.cast::<GeneratedEvaluationContextFake>()));
    }
  }
  count
}

unsafe extern "system" fn evaluation_bind_value(
  _this: *mut c_void,
  descriptor: *const c_void,
) -> HRESULT {
  if descriptor.is_null() {
    return E_POINTER;
  }
  EVALUATION_BIND_VALUE_CALLS.fetch_add(1, Ordering::SeqCst);
  HRESULT(0)
}

unsafe extern "system" fn evaluation_get_value_by_name(
  this: *mut c_void,
  name: *const u16,
  result: *mut *mut c_void,
) -> HRESULT {
  if name.is_null() || result.is_null() {
    return E_POINTER;
  }
  EVALUATION_GET_VALUE_CALLS.fetch_add(1, Ordering::SeqCst);
  let mode = EVALUATION_OUTPUT_MODE.load(Ordering::SeqCst);
  unsafe {
    *result = std::ptr::null_mut();
    if mode == 2 {
      return HRESULT(0);
    }
    if mode == -2 {
      return HRESULT(0x80004005u32 as i32);
    }
    if mode.abs() == 3 {
      *result = windows::core::BSTR::from("stage2-bstr")
        .into_raw()
        .cast_mut()
        .cast();
      return if mode < 0 {
        HRESULT(0x80004005u32 as i32)
      } else {
        HRESULT(0)
      };
    }
    if mode.abs() == 4 {
      *result =
        windows::Win32::System::Memory::LocalAlloc(windows::Win32::System::Memory::LMEM_FIXED, 32)
          .map_or(std::ptr::null_mut(), |value| value.0);
      return if mode < 0 {
        HRESULT(0x80004005u32 as i32)
      } else {
        HRESULT(0)
      };
    }
    if mode.abs() == 5 {
      *result =
        windows::Win32::System::Memory::GlobalAlloc(windows::Win32::System::Memory::GMEM_FIXED, 32)
          .map_or(std::ptr::null_mut(), |value| value.0);
      return if mode < 0 {
        HRESULT(0x80004005u32 as i32)
      } else {
        HRESULT(0)
      };
    }
    if mode.abs() == 6 {
      *result = windows::Win32::System::Com::CoTaskMemAlloc(16);
      if !(*result).is_null() {
        (*result).cast::<u32>().write(0xaabb_ccdd);
      }
      return if mode < 0 {
        HRESULT(0x80004005u32 as i32)
      } else if (*result).is_null() {
        HRESULT(0x8007000eu32 as i32)
      } else {
        HRESULT(0)
      };
    }
    evaluation_add_ref(this);
    *result = this;
  }
  if mode == 1 {
    HRESULT(0x80004005u32 as i32)
  } else {
    HRESULT(0)
  }
}

unsafe extern "system" fn evaluation_clear(_this: *mut c_void) -> HRESULT {
  HRESULT(0)
}

static EVALUATION_VTABLE: GeneratedEvaluationContextVtbl = GeneratedEvaluationContextVtbl {
  base__: IUnknown_Vtbl {
    QueryInterface: evaluation_query_interface,
    AddRef: evaluation_add_ref,
    Release: evaluation_release,
  },
  bind_value: evaluation_bind_value,
  get_value_by_name: evaluation_get_value_by_name,
  clear: evaluation_clear,
};

#[napi(object)]
pub struct GeneratedEvaluationContextStats {
  pub bind_value_calls: u32,
  pub get_value_calls: u32,
  pub current_ref_count: u32,
}

#[napi]
pub fn create_generated_evaluation_context_fake() -> napi::Result<DynWinRTValue> {
  EVALUATION_BIND_VALUE_CALLS.store(0, Ordering::SeqCst);
  EVALUATION_GET_VALUE_CALLS.store(0, Ordering::SeqCst);
  EVALUATION_OUTPUT_MODE.store(0, Ordering::SeqCst);
  EVALUATION_CURRENT_REF_COUNT.store(1, Ordering::SeqCst);
  let object = Box::new(GeneratedEvaluationContextFake {
    vtable: &EVALUATION_VTABLE,
    references: AtomicU32::new(1),
  });
  let unknown = unsafe { IUnknown::from_raw(Box::into_raw(object).cast()) };
  crate::com::apartment_bound_com_object(unknown)
}

#[napi]
pub fn set_generated_evaluation_context_output_mode(mode: i32) -> napi::Result<()> {
  if !(-6..=6).contains(&mode) {
    return Err(napi::Error::from_reason(
      "generated evaluation output mode must be between -6 and 6",
    ));
  }
  EVALUATION_OUTPUT_MODE.store(mode, Ordering::SeqCst);
  Ok(())
}

#[napi]
pub fn generated_evaluation_context_stats() -> GeneratedEvaluationContextStats {
  GeneratedEvaluationContextStats {
    bind_value_calls: EVALUATION_BIND_VALUE_CALLS.load(Ordering::SeqCst),
    get_value_calls: EVALUATION_GET_VALUE_CALLS.load(Ordering::SeqCst),
    current_ref_count: EVALUATION_CURRENT_REF_COUNT.load(Ordering::SeqCst),
  }
}

#[napi]
pub fn create_generated_native_cleanup_resource(kind: u32) -> napi::Result<BigInt> {
  let address = match kind {
    1 => unsafe {
      windows::Win32::System::Threading::CreateEventW(None, true, false, None)
        .map(|value| value.0 as usize)
    },
    2 => {
      let and_mask = [0xffu8; 32];
      let xor_mask = [0u8; 32];
      unsafe {
        windows::Win32::UI::WindowsAndMessaging::CreateIcon(
          None,
          16,
          16,
          1,
          1,
          and_mask.as_ptr(),
          xor_mask.as_ptr(),
        )
        .map(|value| value.0 as usize)
      }
    }
    3 => {
      let brush = unsafe {
        windows::Win32::Graphics::Gdi::CreateSolidBrush(windows::Win32::Foundation::COLORREF(
          0x0000ff,
        ))
      };
      if brush.is_invalid() {
        Err(windows::core::Error::from_thread())
      } else {
        Ok(brush.0 as usize)
      }
    }
    _ => {
      return Err(napi::Error::from_reason(
        "generated cleanup resource kind must be 1, 2, or 3",
      ));
    }
  }
  .map_err(|error| napi::Error::from_reason(error.message()))?;
  Ok(BigInt::from(address as u64))
}

// ======================================================================
// Truthful full-SDK-vtable IWICBitmapEncoder + IPropertyBag2 replacement fixture
// ======================================================================

static WIC_ENCODER_CURRENT_REF_COUNT: AtomicU32 = AtomicU32::new(0);
static WIC_CREATE_NEW_FRAME_CALLS: AtomicU32 = AtomicU32::new(0);
static WIC_REPLACEMENT_MODE: AtomicI32 = AtomicI32::new(0);
static WIC_LAST_RECEIVED_OPTIONS_ADDR: AtomicUsize = AtomicUsize::new(0);
static WIC_OLD_BAG_CURRENT_REF_COUNT: AtomicU32 = AtomicU32::new(0);
static WIC_OLD_BAG_RELEASE_CALLS: AtomicU32 = AtomicU32::new(0);
static WIC_NEW_BAG_CURRENT_REF_COUNT: AtomicU32 = AtomicU32::new(0);
static WIC_NEW_BAG_RELEASE_CALLS: AtomicU32 = AtomicU32::new(0);

#[repr(C)]
struct GeneratedPropertyBag2Vtbl {
  base__: IUnknown_Vtbl,
  read: unsafe extern "system" fn(
    *mut c_void,
    u32,
    *const c_void,
    *mut c_void,
    *mut c_void,
    *mut HRESULT,
  ) -> HRESULT,
  write: unsafe extern "system" fn(*mut c_void, u32, *const c_void, *const c_void) -> HRESULT,
  count_properties: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
  get_property_info:
    unsafe extern "system" fn(*mut c_void, u32, u32, *mut c_void, *mut u32) -> HRESULT,
  load_object:
    unsafe extern "system" fn(*mut c_void, PCWSTR, u32, *mut c_void, *mut c_void) -> HRESULT,
}

#[repr(C)]
struct GeneratedPropertyBag2Fake {
  vtable: *const GeneratedPropertyBag2Vtbl,
  references: AtomicU32,
  is_replacement: bool,
}

unsafe extern "system" fn prop_bag2_query_interface(
  this: *mut c_void,
  iid: *const GUID,
  result: *mut *mut c_void,
) -> HRESULT {
  if iid.is_null() || result.is_null() {
    return E_POINTER;
  }
  unsafe {
    *result = std::ptr::null_mut();
    if *iid != IUnknown::IID && *iid != IID_IPROPERTY_BAG_2 {
      return E_NOINTERFACE;
    }
    *result = this;
    prop_bag2_add_ref(this);
  }
  HRESULT(0)
}

unsafe extern "system" fn prop_bag2_add_ref(this: *mut c_void) -> u32 {
  let object = unsafe { &*this.cast::<GeneratedPropertyBag2Fake>() };
  let count = object.references.fetch_add(1, Ordering::SeqCst) + 1;
  if object.is_replacement {
    WIC_NEW_BAG_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  } else {
    WIC_OLD_BAG_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  }
  count
}

unsafe extern "system" fn prop_bag2_release(this: *mut c_void) -> u32 {
  let object = unsafe { &*this.cast::<GeneratedPropertyBag2Fake>() };
  let is_replacement = object.is_replacement;
  let count = object.references.fetch_sub(1, Ordering::SeqCst) - 1;
  if is_replacement {
    WIC_NEW_BAG_RELEASE_CALLS.fetch_add(1, Ordering::SeqCst);
    WIC_NEW_BAG_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  } else {
    WIC_OLD_BAG_RELEASE_CALLS.fetch_add(1, Ordering::SeqCst);
    WIC_OLD_BAG_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  }
  if count == 0 {
    unsafe {
      drop(Box::from_raw(this.cast::<GeneratedPropertyBag2Fake>()));
    }
  }
  count
}

unsafe extern "system" fn prop_bag2_read(
  _this: *mut c_void,
  _cproperties: u32,
  _ppropbag: *const c_void,
  _perrlog: *mut c_void,
  _pvarvalue: *mut c_void,
  _phrerror: *mut HRESULT,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn prop_bag2_write(
  _this: *mut c_void,
  _cproperties: u32,
  _ppropbag: *const c_void,
  _pvarvalue: *const c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn prop_bag2_count_properties(
  _this: *mut c_void,
  _pcproperties: *mut u32,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn prop_bag2_get_property_info(
  _this: *mut c_void,
  _iproperty: u32,
  _cproperties: u32,
  _ppropbag: *mut c_void,
  _pcproperties: *mut u32,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn prop_bag2_load_object(
  _this: *mut c_void,
  _pstrname: PCWSTR,
  _dwhint: u32,
  _punkobject: *mut c_void,
  _perrlog: *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

static PROP_BAG2_VTABLE: GeneratedPropertyBag2Vtbl = GeneratedPropertyBag2Vtbl {
  base__: IUnknown_Vtbl {
    QueryInterface: prop_bag2_query_interface,
    AddRef: prop_bag2_add_ref,
    Release: prop_bag2_release,
  },
  read: prop_bag2_read,
  write: prop_bag2_write,
  count_properties: prop_bag2_count_properties,
  get_property_info: prop_bag2_get_property_info,
  load_object: prop_bag2_load_object,
};

fn allocate_prop_bag2_raw(is_replacement: bool) -> *mut c_void {
  if is_replacement {
    WIC_NEW_BAG_CURRENT_REF_COUNT.store(1, Ordering::SeqCst);
  } else {
    WIC_OLD_BAG_CURRENT_REF_COUNT.store(1, Ordering::SeqCst);
  }
  let object = Box::new(GeneratedPropertyBag2Fake {
    vtable: &PROP_BAG2_VTABLE,
    references: AtomicU32::new(1),
    is_replacement,
  });
  Box::into_raw(object).cast()
}

#[repr(C)]
struct GeneratedWicBitmapEncoderVtbl {
  base__: IUnknown_Vtbl,
  initialize: unsafe extern "system" fn(*mut c_void, *mut c_void, i32) -> HRESULT,
  get_container_format: unsafe extern "system" fn(*mut c_void, *mut GUID) -> HRESULT,
  get_encoder_info: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
  set_color_contexts: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void) -> HRESULT,
  set_palette: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
  set_thumbnail: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
  set_preview: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
  create_new_frame:
    unsafe extern "system" fn(*mut c_void, *mut *mut c_void, *mut *mut c_void) -> HRESULT,
  commit: unsafe extern "system" fn(*mut c_void) -> HRESULT,
  get_metadata_query_writer: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct GeneratedWicBitmapEncoderFake {
  vtable: *const GeneratedWicBitmapEncoderVtbl,
  references: AtomicU32,
}

unsafe extern "system" fn wic_encoder_query_interface(
  this: *mut c_void,
  iid: *const GUID,
  result: *mut *mut c_void,
) -> HRESULT {
  if iid.is_null() || result.is_null() {
    return E_POINTER;
  }
  unsafe {
    *result = std::ptr::null_mut();
    if *iid != IUnknown::IID && *iid != IID_IWIC_BITMAP_ENCODER {
      return E_NOINTERFACE;
    }
    *result = this;
    wic_encoder_add_ref(this);
  }
  HRESULT(0)
}

unsafe extern "system" fn wic_encoder_add_ref(this: *mut c_void) -> u32 {
  let object = unsafe { &*this.cast::<GeneratedWicBitmapEncoderFake>() };
  let count = object.references.fetch_add(1, Ordering::SeqCst) + 1;
  WIC_ENCODER_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  count
}

unsafe extern "system" fn wic_encoder_release(this: *mut c_void) -> u32 {
  let object = unsafe { &*this.cast::<GeneratedWicBitmapEncoderFake>() };
  let count = object.references.fetch_sub(1, Ordering::SeqCst) - 1;
  WIC_ENCODER_CURRENT_REF_COUNT.store(count, Ordering::SeqCst);
  if count == 0 {
    unsafe {
      drop(Box::from_raw(this.cast::<GeneratedWicBitmapEncoderFake>()));
    }
  }
  count
}

unsafe extern "system" fn wic_encoder_initialize(
  _this: *mut c_void,
  _stream: *mut c_void,
  _cache_option: i32,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn wic_encoder_get_container_format(
  _this: *mut c_void,
  _guid: *mut GUID,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn wic_encoder_get_encoder_info(
  _this: *mut c_void,
  _info: *mut *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn wic_encoder_set_color_contexts(
  _this: *mut c_void,
  _count: u32,
  _contexts: *const *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn wic_encoder_set_palette(
  _this: *mut c_void,
  _palette: *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn wic_encoder_set_thumbnail(
  _this: *mut c_void,
  _thumbnail: *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn wic_encoder_set_preview(
  _this: *mut c_void,
  _preview: *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn wic_encoder_create_new_frame(
  _this: *mut c_void,
  pp_frame_encode: *mut *mut c_void,
  pp_encoder_options: *mut *mut c_void,
) -> HRESULT {
  if pp_frame_encode.is_null() || pp_encoder_options.is_null() {
    return E_POINTER;
  }
  WIC_CREATE_NEW_FRAME_CALLS.fetch_add(1, Ordering::SeqCst);
  let old_ptr = unsafe { *pp_encoder_options };
  WIC_LAST_RECEIVED_OPTIONS_ADDR.store(old_ptr as usize, Ordering::SeqCst);
  if old_ptr.is_null() {
    return E_POINTER;
  }
  let mode = WIC_REPLACEMENT_MODE.load(Ordering::SeqCst);
  match mode {
    // 0: consumesOld replace (S_OK) — allocates new +1 IPropertyBag2, releases caller's transferred +1, and writes replacement.
    0 => {
      let replacement = allocate_prop_bag2_raw(true);
      drop(unsafe { IUnknown::from_raw(old_ptr) });
      unsafe { *pp_encoder_options = replacement };
      HRESULT(0)
    }
    // 1: consumesOld fail after releasing old and writing dirty replacement +1 (E_FAIL).
    1 => {
      let replacement = allocate_prop_bag2_raw(true);
      drop(unsafe { IUnknown::from_raw(old_ptr) });
      unsafe { *pp_encoder_options = replacement };
      HRESULT(0x80004005u32 as i32)
    }
    // 2: preservesOld replace (S_OK) — does NOT release old, writes new +1 IPropertyBag2.
    2 => {
      let replacement = allocate_prop_bag2_raw(true);
      unsafe { *pp_encoder_options = replacement };
      HRESULT(0)
    }
    // 3: unchanged (S_OK) — leaves *pp_encoder_options untouched.
    3 => HRESULT(0),
    _ => HRESULT(0x80070057u32 as i32),
  }
}

unsafe extern "system" fn wic_encoder_commit(_this: *mut c_void) -> HRESULT {
  E_NOTIMPL
}

unsafe extern "system" fn wic_encoder_get_metadata_query_writer(
  _this: *mut c_void,
  _writer: *mut *mut c_void,
) -> HRESULT {
  E_NOTIMPL
}

static WIC_ENCODER_VTABLE: GeneratedWicBitmapEncoderVtbl = GeneratedWicBitmapEncoderVtbl {
  base__: IUnknown_Vtbl {
    QueryInterface: wic_encoder_query_interface,
    AddRef: wic_encoder_add_ref,
    Release: wic_encoder_release,
  },
  initialize: wic_encoder_initialize,
  get_container_format: wic_encoder_get_container_format,
  get_encoder_info: wic_encoder_get_encoder_info,
  set_color_contexts: wic_encoder_set_color_contexts,
  set_palette: wic_encoder_set_palette,
  set_thumbnail: wic_encoder_set_thumbnail,
  set_preview: wic_encoder_set_preview,
  create_new_frame: wic_encoder_create_new_frame,
  commit: wic_encoder_commit,
  get_metadata_query_writer: wic_encoder_get_metadata_query_writer,
};

#[napi(object)]
pub struct GeneratedWicEncoderStats {
  pub encoder_ref_count: u32,
  pub create_new_frame_calls: u32,
  pub last_received_options_addr: BigInt,
  pub old_bag_ref_count: u32,
  pub old_bag_release_calls: u32,
  pub new_bag_ref_count: u32,
  pub new_bag_release_calls: u32,
}

#[napi]
pub fn create_generated_wic_bitmap_encoder_fake() -> napi::Result<DynWinRTValue> {
  WIC_ENCODER_CURRENT_REF_COUNT.store(1, Ordering::SeqCst);
  WIC_CREATE_NEW_FRAME_CALLS.store(0, Ordering::SeqCst);
  WIC_REPLACEMENT_MODE.store(0, Ordering::SeqCst);
  WIC_LAST_RECEIVED_OPTIONS_ADDR.store(0, Ordering::SeqCst);
  WIC_OLD_BAG_CURRENT_REF_COUNT.store(0, Ordering::SeqCst);
  WIC_OLD_BAG_RELEASE_CALLS.store(0, Ordering::SeqCst);
  WIC_NEW_BAG_CURRENT_REF_COUNT.store(0, Ordering::SeqCst);
  WIC_NEW_BAG_RELEASE_CALLS.store(0, Ordering::SeqCst);
  let object = Box::new(GeneratedWicBitmapEncoderFake {
    vtable: &WIC_ENCODER_VTABLE,
    references: AtomicU32::new(1),
  });
  let unknown = unsafe { IUnknown::from_raw(Box::into_raw(object).cast()) };
  crate::com::apartment_bound_com_object(unknown)
}

#[napi]
pub fn create_generated_property_bag2_fake() -> napi::Result<DynWinRTValue> {
  let raw = allocate_prop_bag2_raw(false);
  let unknown = unsafe { IUnknown::from_raw(raw) };
  crate::com::apartment_bound_com_object(unknown)
}

#[napi]
pub fn set_generated_wic_encoder_replacement_mode(mode: i32) -> napi::Result<()> {
  if !(0..=3).contains(&mode) {
    return Err(napi::Error::from_reason(
      "generated WIC encoder replacement mode must be between 0 and 3",
    ));
  }
  WIC_REPLACEMENT_MODE.store(mode, Ordering::SeqCst);
  Ok(())
}

#[napi]
pub fn generated_wic_encoder_stats() -> GeneratedWicEncoderStats {
  GeneratedWicEncoderStats {
    encoder_ref_count: WIC_ENCODER_CURRENT_REF_COUNT.load(Ordering::SeqCst),
    create_new_frame_calls: WIC_CREATE_NEW_FRAME_CALLS.load(Ordering::SeqCst),
    last_received_options_addr: BigInt::from(
      WIC_LAST_RECEIVED_OPTIONS_ADDR.load(Ordering::SeqCst) as u64
    ),
    old_bag_ref_count: WIC_OLD_BAG_CURRENT_REF_COUNT.load(Ordering::SeqCst),
    old_bag_release_calls: WIC_OLD_BAG_RELEASE_CALLS.load(Ordering::SeqCst),
    new_bag_ref_count: WIC_NEW_BAG_CURRENT_REF_COUNT.load(Ordering::SeqCst),
    new_bag_release_calls: WIC_NEW_BAG_RELEASE_CALLS.load(Ordering::SeqCst),
  }
}
