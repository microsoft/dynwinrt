// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Call-scoped user32 snapshots. Only these synchronous exports may receive
//! the stack context; no host callback or native pointer escapes the call.

use super::{invalid_argument, out_of_memory, resolve_single_export};
use crate::result::{Error, Result};
use std::sync::OnceLock;
use windows::Win32::Foundation::{GetLastError, RECT, SetLastError, WIN32_ERROR};
use windows_core::HRESULT;

const MAX_ENUM_ITEMS: usize = 65_536;

struct Snapshot<T> {
    items: Vec<T>,
    stopped: Option<Stop>,
}

enum Stop {
    Limit,
    Allocation,
    MissingRect,
}

impl<T> Snapshot<T> {
    fn push(&mut self, item: T) -> i32 {
        if self.items.len() == MAX_ENUM_ITEMS {
            self.stopped = Some(Stop::Limit);
            return 0;
        }
        // Keep allocation failure inside the ABI; construct errors after return.
        if self.items.try_reserve(1).is_err() {
            self.stopped = Some(Stop::Allocation);
            return 0;
        }
        self.items.push(item);
        1
    }
}

fn collect<T>(
    name: &str,
    false_if_empty: bool,
    invoke: impl FnOnce(isize) -> i32,
) -> Result<Vec<T>> {
    let mut snapshot = Snapshot::<T> {
        items: Vec::new(),
        stopped: None,
    };
    snapshot
        .items
        .try_reserve(16)
        .map_err(|_| out_of_memory(name))?;
    let context = (&raw mut snapshot) as isize;
    unsafe { SetLastError(WIN32_ERROR(0)) };
    let success = invoke(context);
    let error = unsafe { GetLastError() }.0;
    if let Some(reason) = snapshot.stopped {
        return Err(match reason {
            Stop::Limit => invalid_argument("enumeration exceeded 65536 items"),
            Stop::Allocation => out_of_memory(name),
            Stop::MissingRect => invalid_argument("missing monitor rectangle"),
        });
    }
    if success == 0 && !(false_if_empty && snapshot.items.is_empty() && error == 0) {
        let code = if error == 0 {
            HRESULT(0x80004005u32 as i32)
        } else {
            HRESULT::from_win32(error)
        };
        return Err(Error::WindowsError(windows_core::Error::new(
            code,
            format!("{name} failed (LastError {error})"),
        )));
    }
    Ok(snapshot.items)
}

type WindowProc = unsafe extern "system" fn(usize, isize) -> i32;
type MonitorProc = unsafe extern "system" fn(usize, usize, *mut RECT, isize) -> i32;

unsafe extern "system" fn window(hwnd: usize, context: isize) -> i32 {
    // SAFETY: user32 invokes callbacks serially on the calling thread before return.
    unsafe { &mut *(context as *mut Snapshot<usize>) }.push(hwnd)
}

unsafe extern "system" fn monitor(handle: usize, _: usize, rect: *mut RECT, context: isize) -> i32 {
    // SAFETY: the callback HDC and RECT are valid only for this invocation.
    let snapshot = unsafe { &mut *(context as *mut Snapshot<(usize, RECT)>) };
    if rect.is_null() {
        snapshot.stopped = Some(Stop::MissingRect);
        return 0;
    }
    snapshot.push((handle, unsafe { *rect }))
}

pub fn windows() -> Result<Vec<usize>> {
    type Api = unsafe extern "system" fn(WindowProc, isize) -> i32;
    static API: OnceLock<Api> = OnceLock::new();
    let call = resolve_single_export(&API, "user32.dll", c"EnumWindows", |p| unsafe {
        std::mem::transmute(p)
    })?;
    collect("EnumWindows", false, |ctx| unsafe { call(window, ctx) })
}

pub fn child_windows(parent: usize) -> Result<Vec<usize>> {
    type Api = unsafe extern "system" fn(usize, WindowProc, isize) -> i32;
    static API: OnceLock<Api> = OnceLock::new();
    let call = resolve_single_export(&API, "user32.dll", c"EnumChildWindows", |p| unsafe {
        std::mem::transmute(p)
    })?;
    collect("EnumChildWindows", true, |ctx| unsafe {
        call(parent, window, ctx)
    })
}

pub fn thread_windows(thread_id: u32) -> Result<Vec<usize>> {
    type Api = unsafe extern "system" fn(u32, WindowProc, isize) -> i32;
    static API: OnceLock<Api> = OnceLock::new();
    let call = resolve_single_export(&API, "user32.dll", c"EnumThreadWindows", |p| unsafe {
        std::mem::transmute(p)
    })?;
    collect("EnumThreadWindows", true, |ctx| unsafe {
        call(thread_id, window, ctx)
    })
}

pub fn display_monitors(hdc: usize, clip: Option<RECT>) -> Result<Vec<(usize, RECT)>> {
    type Api = unsafe extern "system" fn(usize, *const RECT, MonitorProc, isize) -> i32;
    static API: OnceLock<Api> = OnceLock::new();
    let call = resolve_single_export(&API, "user32.dll", c"EnumDisplayMonitors", |p| unsafe {
        std::mem::transmute(p)
    })?;
    collect("EnumDisplayMonitors", false, |ctx| unsafe {
        call(
            hdc,
            clip.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
            monitor,
            ctx,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overflow_discards_partial_results_even_if_native_reports_success() {
        let result = collect::<usize>("test", true, |ctx| unsafe {
            for i in 0..MAX_ENUM_ITEMS {
                assert_eq!(window(i, ctx), 1);
            }
            assert_eq!(window(1, ctx), 0);
            1
        });
        assert!(result.unwrap_err().message().contains("exceeded"));
    }

    #[test]
    fn monitor_bounds_are_copied_before_the_next_callback() {
        let mut rect = RECT {
            left: -200,
            ..Default::default()
        };
        let items = collect::<(usize, RECT)>("test", false, |ctx| unsafe {
            assert_eq!(monitor(1, 0, &mut rect, ctx), 1);
            rect.left = 100;
            monitor(2, 0, &mut rect, ctx)
        })
        .unwrap();
        assert_eq!(items[0].1.left, -200);
        assert_eq!(items[1].1.left, 100);
    }

    #[test]
    fn false_is_only_empty_for_specific_exports_without_error_or_items() {
        assert!(collect::<usize>("test", true, |_| 0).unwrap().is_empty());
        assert!(collect::<usize>("test", false, |_| 0).is_err());
        assert!(
            collect::<usize>("test", true, |ctx| unsafe {
                window(1, ctx);
                0
            })
            .is_err()
        );
        let err = collect::<usize>("test", true, |_| {
            unsafe { SetLastError(WIN32_ERROR(1400)) };
            0
        })
        .unwrap_err();
        assert!(err.message().contains("1400"));
    }
}
