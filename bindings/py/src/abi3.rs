// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Optional CPython exports, without adding a versioned DLL dependency.

use std::ffi::c_int;
use std::sync::LazyLock;

use pyo3::ffi::{PyGILState_GetThisThreadState, PyObject};
use windows::Win32::Foundation::{GetLastError, HMODULE, SetLastError};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleHandleExW, GetProcAddress,
};
use windows::core::{PCWSTR, s};

type InterpreterCheck = unsafe extern "C" fn() -> c_int;
type GetOptionalAttr =
    unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut *mut PyObject) -> c_int;
type GetRef = unsafe extern "C" fn(*mut PyObject, *mut *mut PyObject) -> c_int;

#[derive(Default)]
pub(crate) struct Exports {
    pub(crate) gil_check: Option<InterpreterCheck>,
    pub(crate) is_finalizing: Option<InterpreterCheck>,
    pub(crate) get_optional_attr: Option<GetOptionalAttr>,
    pub(crate) weakref_get_ref: Option<GetRef>,
}

pub(crate) static API: LazyLock<Exports> = LazyLock::new(|| {
    // python3.dll forwards the imported function to the active interpreter.
    // The import keeps that module alive for the lifetime of this extension.
    let mut module = HMODULE::default();
    unsafe {
        let saved = GetLastError();
        let exports = if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(PyGILState_GetThisThreadState as *const () as *const u16),
            &mut module,
        )
        .is_ok()
        {
            // Each signature matches the corresponding CPython C declaration.
            Exports {
                gil_check: GetProcAddress(module, s!("PyGILState_Check"))
                    .map(|f| std::mem::transmute::<_, InterpreterCheck>(f)),
                is_finalizing: GetProcAddress(module, s!("Py_IsFinalizing"))
                    .map(|f| std::mem::transmute::<_, InterpreterCheck>(f)),
                get_optional_attr: GetProcAddress(module, s!("PyObject_GetOptionalAttr"))
                    .map(|f| std::mem::transmute::<_, GetOptionalAttr>(f)),
                weakref_get_ref: GetProcAddress(module, s!("PyWeakref_GetRef"))
                    .map(|f| std::mem::transmute::<_, GetRef>(f)),
            }
        } else {
            Exports::default()
        };
        SetLastError(saved);
        exports
    }
});
