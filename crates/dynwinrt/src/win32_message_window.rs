// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Hidden top-level windows with one owning pump per window. No host code runs
//! in a window procedure, including during synchronous, reentrant sends.

use super::{Cleanup, OwnedResource, OwnedResourceAsyncLease, SystemModule, invalid_argument};
use crate::result::{Error, Result};
use std::{
    cell::RefCell,
    collections::HashSet,
    ffi::c_void,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
};
use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
    UI::WindowsAndMessaging::{
        MSG, TPM_BOTTOMALIGN, TPM_CENTERALIGN, TPM_HORNEGANIMATION, TPM_HORPOSANIMATION,
        TPM_LAYOUTRTL, TPM_NOANIMATION, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTALIGN,
        TPM_RIGHTBUTTON, TPM_VCENTERALIGN, TPM_VERNEGANIMATION, TPM_VERPOSANIMATION, WM_APP,
        WM_CANCELMODE, WM_CLOSE, WM_NCDESTROY, WM_NULL, WM_QUIT, WM_TIMER, WM_USER, WNDCLASSW,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
    },
};
use windows_core::PCWSTR;

pub const QUEUE_CAPACITY: usize = 256;
const TRACK_MENU: u32 = WM_USER + 0x7000;
const ALLOWED_FLAGS: u32 = TPM_RIGHTBUTTON.0
    | TPM_CENTERALIGN.0
    | TPM_RIGHTALIGN.0
    | TPM_VCENTERALIGN.0
    | TPM_BOTTOMALIGN.0
    | TPM_HORPOSANIMATION.0
    | TPM_HORNEGANIMATION.0
    | TPM_VERPOSANIMATION.0
    | TPM_VERNEGANIMATION.0
    | TPM_NOANIMATION.0
    | TPM_LAYOUTRTL.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowMessage {
    pub hwnd: usize,
    pub message: u32,
    pub wparam: usize,
    pub lparam: isize,
}

// Use the SDK's layouts but resolve every UI entry point only on first use.
macro_rules! window_api {
    ($user:ident, $kernel:ident; $($field:ident: $dll:ident.$name:literal => $signature:ty),+ $(,)?) => {
        struct Api { $($field: $signature),+ }
        impl Api {
            fn load() -> Result<Self> {
                let $user = unsafe { SystemModule::cached("user32.dll")? };
                let $kernel = unsafe { SystemModule::cached("kernel32.dll")? };
                Ok(Self {
                    $($field: unsafe {
                        std::mem::transmute::<*mut c_void, $signature>(
                            $dll.export($name)?
                        )
                    }),+
                })
            }
        }
    };
}

pub(super) use window_api;

window_api! {
    user, kernel;
    module: kernel.c"GetModuleHandleW" => unsafe extern "system" fn(PCWSTR) -> HINSTANCE,
    thread_id: kernel.c"GetCurrentThreadId" => unsafe extern "system" fn() -> u32,
    register: user.c"RegisterClassW" => unsafe extern "system" fn(*const WNDCLASSW) -> u16,
    unregister: user.c"UnregisterClassW" => unsafe extern "system" fn(PCWSTR, HINSTANCE) -> i32,
    create: user.c"CreateWindowExW" => unsafe extern "system" fn(u32, PCWSTR, PCWSTR, u32, i32, i32, i32, i32, HWND, *mut c_void, HINSTANCE, *const c_void) -> HWND,
    destroy: user.c"DestroyWindow" => unsafe extern "system" fn(HWND) -> i32,
    default_proc: user.c"DefWindowProcW" => unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    get: user.c"GetMessageW" => unsafe extern "system" fn(*mut MSG, HWND, u32, u32) -> i32,
    translate: user.c"TranslateMessage" => unsafe extern "system" fn(*const MSG) -> i32,
    dispatch: user.c"DispatchMessageW" => unsafe extern "system" fn(*const MSG) -> LRESULT,
    quit: user.c"PostQuitMessage" => unsafe extern "system" fn(i32),
    post: user.c"PostMessageW" => unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> i32,
    notify: user.c"SendNotifyMessageW" => unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> i32,
    foreground: user.c"SetForegroundWindow" => unsafe extern "system" fn(HWND) -> i32,
    track: user.c"TrackPopupMenuEx" => unsafe extern "system" fn(usize, u32, i32, i32, HWND, *const c_void) -> i32,
    end_menu: user.c"EndMenu" => unsafe extern "system" fn() -> i32,
    wake: user.c"PostThreadMessageW" => unsafe extern "system" fn(u32, u32, WPARAM, LPARAM) -> i32,
    register_message: user.c"RegisterWindowMessageW" => unsafe extern "system" fn(PCWSTR) -> u32,
}

static API: OnceLock<Api> = OnceLock::new();

#[derive(Default)]
struct Shared {
    subscriptions: Mutex<HashSet<u32>>,
    stopped: AtomicBool,
    popup: Mutex<Option<Popup>>,
}

struct Popup {
    cancelled: Arc<AtomicBool>,
    pending: Option<MenuCall>,
}

struct MenuCall {
    menu: OwnedResourceAsyncLease,
    x: i32,
    y: i32,
    flags: u32,
    reply: SyncSender<u32>,
}

pub struct PopupMenuRequest {
    shared: Arc<Shared>,
    hwnd: usize,
    cancelled: Arc<AtomicBool>,
    result: Mutex<Receiver<u32>>,
}

impl PopupMenuRequest {
    pub fn try_wait(&self) -> Result<Option<u32>> {
        let result = self.result.lock().unwrap_or_else(|e| e.into_inner());
        match result.try_recv() {
            Ok(command) => Ok(Some(command)),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => Err(invalid_argument(
                "message window closed before menu completion",
            )),
        }
    }

    pub fn wait(&self) -> Result<u32> {
        self.result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recv()
            .map_err(|_| invalid_argument("message window closed before menu completion"))
    }

    pub fn cancel(&self) -> Result<()> {
        self.shared.cancel_popup(self.hwnd, Some(&self.cancelled))
    }
}

impl Drop for PopupMenuRequest {
    fn drop(&mut self) {
        let _ = self.cancel();
    }
}

impl Shared {
    fn cancel_popup(&self, hwnd: usize, request: Option<&Arc<AtomicBool>>) -> Result<()> {
        let slot = self.popup.lock().unwrap_or_else(|e| e.into_inner());
        let Some(popup) = slot.as_ref() else {
            return Ok(());
        };
        if request.is_some_and(|id| !Arc::ptr_eq(id, &popup.cancelled)) {
            return Ok(());
        }
        popup.cancelled.store(true, Ordering::Release);
        if popup.pending.is_none() {
            let api = API.get().expect("published window API");
            let hwnd = HWND(hwnd as *mut _);
            // A saturated posted-message queue must not strand a modal pump.
            unsafe {
                if (api.post)(hwnd, WM_CANCELMODE, WPARAM(0), LPARAM(0)) == 0
                    && (api.notify)(hwnd, WM_CANCELMODE, WPARAM(0), LPARAM(0)) == 0
                {
                    return Err(last_error());
                }
            }
        }
        Ok(())
    }

    fn track(&self, api: &Api, hwnd: HWND) {
        let (call, cancelled) = {
            let mut slot = self.popup.lock().unwrap_or_else(|e| e.into_inner());
            let Some(popup) = slot.as_mut() else { return };
            let Some(call) = popup.pending.take() else {
                return;
            };
            (call, popup.cancelled.clone())
        };
        // USER32 runs a nested message loop. Hold neither a lock nor a TLS
        // borrow across these calls; only the pump owns the transferred lease.
        let stopping = || cancelled.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire);
        if !stopping() {
            unsafe { (api.foreground)(hwnd) };
        }
        let command = if stopping() {
            0
        } else {
            unsafe {
                let command = (api.track)(
                    call.menu.raw(),
                    call.flags | TPM_RETURNCMD.0 | TPM_NONOTIFY.0,
                    call.x,
                    call.y,
                    hwnd,
                    std::ptr::null(),
                );
                (api.post)(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
                command as u32
            }
        };
        drop(call.menu);
        self.popup.lock().unwrap_or_else(|e| e.into_inner()).take();
        let _ = call.reply.send(command);
    }
}

struct Dispatch {
    hwnd: HWND,
    shared: Arc<Shared>,
    sender: SyncSender<WindowMessage>,
}

thread_local! {
    // Never trust a pointer supplied by the caller of CreateWindowExW.
    static OWNER: RefCell<Option<Dispatch>> = const { RefCell::new(None) };
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let Some(api) = API.get() else {
        return LRESULT(0);
    };
    let destroyed = OWNER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(owner) = slot.as_ref().filter(|owner| owner.hwnd == hwnd) else {
            return false;
        };
        if message == WM_NCDESTROY {
            owner.shared.stopped.store(true, Ordering::Release);
            slot.take();
            return true;
        }
        if owner
            .shared
            .subscriptions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&message)
        {
            // Drop newest on overflow rather than blocking a synchronous sender.
            let _ = owner.sender.try_send(WindowMessage {
                hwnd: hwnd.0 as usize,
                message,
                wparam: w.0,
                lparam: l.0,
            });
        }
        false
    });
    if destroyed {
        unsafe { (api.quit)(0) };
    }
    if message == WM_CANCELMODE
        && OWNER.with(|slot| {
            slot.borrow()
                .as_ref()
                .is_some_and(|owner| owner.hwnd == hwnd)
        })
    {
        unsafe { (api.end_menu)() };
    }
    unsafe { (api.default_proc)(hwnd, message, w, l) }
}

fn last_error() -> Error {
    Error::WindowsError(windows_core::Error::from_thread())
}

fn pump(
    api: &Api,
    shared: Arc<Shared>,
    sender: SyncSender<WindowMessage>,
    ready: SyncSender<(usize, u32)>,
) -> Result<()> {
    let id = unsafe { (api.thread_id)() };
    let name: Vec<_> = format!("dynwinrt.MessageWindow.{id}\0")
        .encode_utf16()
        .collect();
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: unsafe { (api.module)(PCWSTR::null()) },
        lpszClassName: PCWSTR(name.as_ptr()),
        ..Default::default()
    };
    if class.hInstance.0.is_null() || unsafe { (api.register)(&class) } == 0 {
        return Err(last_error());
    }
    let result = (|| {
        let hwnd = unsafe {
            (api.create)(
                (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE).0,
                class.lpszClassName,
                PCWSTR::null(),
                WS_OVERLAPPED.0,
                0,
                0,
                0,
                0,
                HWND::default(),
                std::ptr::null_mut(),
                class.hInstance,
                std::ptr::null(),
            )
        };
        if hwnd.0.is_null() {
            return Err(last_error());
        }
        OWNER.set(Some(Dispatch {
            hwnd,
            shared: shared.clone(),
            sender,
        }));
        let mut result = Ok(());
        if ready.send((hwnd.0 as usize, id)).is_ok() {
            while !shared.stopped.load(Ordering::Acquire) {
                let mut msg = MSG::default();
                match unsafe { (api.get)(&mut msg, HWND::default(), 0, 0) } {
                    -1 => {
                        result = Err(last_error());
                        break;
                    }
                    0 => break,
                    _ => {}
                }
                // Only the outer loop can start tracking, never a nested send.
                if msg.message == TRACK_MENU && msg.hwnd == hwnd {
                    shared.track(api, hwnd);
                    continue;
                }
                // DispatchMessage interprets WM_TIMER.lParam as a function pointer.
                if msg.message != WM_TIMER || msg.lParam.0 == 0 {
                    unsafe {
                        (api.translate)(&msg);
                        (api.dispatch)(&msg);
                    }
                }
            }
        }
        shared.stopped.store(true, Ordering::Release);
        let popup = shared
            .popup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(call) = popup.and_then(|p| p.pending) {
            drop(call.menu);
            let _ = call.reply.send(0);
        }
        if OWNER.with(|slot| slot.borrow().is_some()) && unsafe { (api.destroy)(hwnd) } == 0 {
            return Err(last_error());
        }
        result
    })();
    if unsafe { (api.unregister)(class.lpszClassName, class.hInstance) } == 0 {
        return Err(last_error());
    }
    result
}

pub struct Win32MessageWindow {
    api: &'static Api,
    shared: Arc<Shared>,
    hwnd: usize,
    thread_id: u32,
    thread: Mutex<Option<JoinHandle<Result<()>>>>,
}

fn join(thread: JoinHandle<Result<()>>) -> Result<()> {
    thread
        .join()
        .map_err(|_| invalid_argument("message pump panicked"))?
}

impl Win32MessageWindow {
    /// The receiver retains at most QUEUE_CAPACITY records and disconnects on close.
    pub fn new() -> Result<(Self, Receiver<WindowMessage>)> {
        if API.get().is_none() {
            let _ = API.set(Api::load()?);
        }
        let api = API.get().expect("published window API");
        let shared = Arc::new(Shared::default());
        let owner = shared.clone();
        let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
        let (ready, started) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("dynwinrt-window".into())
            .spawn(move || pump(api, owner, sender, ready))
            .map_err(|e| invalid_argument(&e.to_string()))?;
        let Ok((hwnd, thread_id)) = started.recv() else {
            join(thread)?;
            return Err(invalid_argument("message pump failed to start"));
        };
        Ok((
            Self {
                api,
                shared,
                hwnd,
                thread_id,
                thread: Mutex::new(Some(thread)),
            },
            receiver,
        ))
    }

    pub fn closed(&self) -> bool {
        self.shared.stopped.load(Ordering::Acquire)
    }

    /// Borrowed HWND, valid only while this window is open.
    pub fn hwnd(&self) -> Result<usize> {
        if self.closed() {
            return Err(invalid_argument("message window is closed"));
        }
        Ok(self.hwnd)
    }

    fn subscription(&self, message: u32, enabled: bool) -> Result<()> {
        self.hwnd()?;
        if matches!(
            message,
            WM_NULL | WM_CLOSE | WM_QUIT | WM_NCDESTROY | TRACK_MENU
        ) || message > 0xffff
        {
            return Err(invalid_argument("invalid or reserved window message"));
        }
        let mut ids = self
            .shared
            .subscriptions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if enabled {
            ids.insert(message);
        } else {
            ids.remove(&message);
        }
        Ok(())
    }

    pub fn subscribe(&self, message: u32) -> Result<()> {
        self.subscription(message, true)
    }
    pub fn unsubscribe(&self, message: u32) -> Result<()> {
        self.subscription(message, false)
    }

    pub fn register_window_message(&self, name: &str) -> Result<u32> {
        self.hwnd()?;
        if name.is_empty() || name.contains('\0') || name.encode_utf16().count() > 255 {
            return Err(invalid_argument("invalid window message name"));
        }
        let name: Vec<_> = name.encode_utf16().chain([0]).collect();
        let id = unsafe { (self.api.register_message)(PCWSTR(name.as_ptr())) };
        if id == 0 {
            return Err(last_error());
        }
        Ok(id)
    }

    /// Only application/registered messages; system messages can require pointers.
    pub fn post_message(&self, message: u32, wparam: usize, lparam: isize) -> Result<()> {
        let hwnd = HWND(self.hwnd()? as *mut _);
        if !(WM_APP..=0xffff).contains(&message) {
            return Err(invalid_argument(
                "expected application or registered message",
            ));
        }
        if unsafe { (self.api.post)(hwnd, message, WPARAM(wparam), LPARAM(lparam)) } == 0 {
            return Err(last_error());
        }
        Ok(())
    }

    /// Reserve a managed menu before returning to the host. Wait off the host
    /// event loop; dropping the request also dismisses its own menu.
    pub fn track_popup_menu(
        &self,
        menu: &Arc<OwnedResource>,
        x: i32,
        y: i32,
        flags: u32,
    ) -> Result<PopupMenuRequest> {
        if flags & !ALLOWED_FLAGS != 0 {
            return Err(invalid_argument("unsupported popup menu flags"));
        }
        let mut slot = self.shared.popup.lock().unwrap_or_else(|e| e.into_inner());
        let hwnd = self.hwnd()?;
        if slot.is_some() {
            return Err(invalid_argument(
                "message window is busy tracking a popup menu",
            ));
        }
        let menu = menu.async_lease(Cleanup::DestroyMenu)?;
        let (reply, result) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        *slot = Some(Popup {
            cancelled: cancelled.clone(),
            pending: Some(MenuCall {
                menu,
                x,
                y,
                flags,
                reply,
            }),
        });
        if unsafe { (self.api.post)(HWND(hwnd as *mut _), TRACK_MENU, WPARAM(0), LPARAM(0)) } == 0 {
            let error = last_error();
            slot.take();
            return Err(error);
        }
        Ok(PopupMenuRequest {
            shared: self.shared.clone(),
            hwnd,
            cancelled,
            result: Mutex::new(result),
        })
    }

    pub fn close(&self) -> Result<()> {
        let mut thread = self.thread.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = thread.take() {
            self.shared.stopped.store(true, Ordering::Release);
            if let Err(error) = self.shared.cancel_popup(self.hwnd, None) {
                *thread = Some(handle);
                return Err(error);
            }
            // A full queue already wakes GetMessage. The flag stops even a
            // saturated pump before its next wait.
            if !handle.is_finished() {
                unsafe { (self.api.wake)(self.thread_id, WM_NULL, WPARAM(0), LPARAM(0)) };
            }
            join(handle)?;
        }
        Ok(())
    }
}

impl Drop for Win32MessageWindow {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, IsWindowVisible};

    #[test]
    fn modal_menu_dismissal_and_shutdown_release_the_lease() {
        use windows::Win32::UI::WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, GUI_POPUPMENUMODE, GUITHREADINFO, GetGUIThreadInfo,
            MF_STRING, TPM_RECURSE,
        };
        let raw = unsafe { CreatePopupMenu().unwrap() };
        let menu = unsafe { OwnedResource::adopt(raw.0 as usize, Cleanup::DestroyMenu).unwrap() };
        unsafe { AppendMenuW(raw, MF_STRING, 42, windows_core::w!("Test")).unwrap() };
        let (window, _) = Win32MessageWindow::new().unwrap();
        assert!(window.subscribe(TRACK_MENU).is_err());
        assert!(window.post_message(TRACK_MENU, 0, 0).is_err());
        assert!(window.track_popup_menu(&menu, 0, 0, TPM_RECURSE.0).is_err());
        for closing in [false, true] {
            let request = Arc::new(
                window
                    .track_popup_menu(&menu, 10, 10, TPM_NOANIMATION.0)
                    .unwrap(),
            );
            let waiter = request.clone();
            let thread = thread::spawn(move || waiter.wait());
            // TPM_NONOTIFY suppresses WM_ENTERMENULOOP. Observe USER32's
            // actual modal state rather than merely seeing the queued lease.
            let mut gui = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                unsafe { GetGUIThreadInfo(window.thread_id, &mut gui).unwrap() };
                if gui.flags.contains(GUI_POPUPMENUMODE) {
                    break;
                }
                assert!(
                    !thread.is_finished() && std::time::Instant::now() < deadline,
                    "popup did not enter modal tracking: {:?}",
                    gui.flags
                );
                thread::sleep(Duration::from_millis(5));
            }
            assert!(menu.close().is_err());
            assert!(window.track_popup_menu(&menu, 0, 0, 0).is_err());
            if closing {
                window.close().unwrap();
            } else {
                request.cancel().unwrap();
            }
            assert_eq!(thread.join().unwrap().unwrap(), 0);
            assert!(!menu.has_async_leases());
        }
        menu.close().unwrap();
        let (other, _) = Win32MessageWindow::new().unwrap();
        assert!(other.track_popup_menu(&menu, 0, 0, 0).is_err());
    }

    #[test]
    fn subscribed_messages_preserve_pointer_width_and_order() {
        let (window, rx) = Win32MessageWindow::new().unwrap();
        let hwnd = window.hwnd().unwrap();
        let app = WM_APP + 1;
        let registered = window.register_window_message("dynwinrt-test-msg").unwrap();
        assert!(registered >= 0xc000);
        assert!(window.register_window_message("bad\0name").is_err());
        assert!(window.subscribe(WM_QUIT).is_err());
        assert!(window.post_message(WM_TIMER, 0, 1).is_err());
        window.subscribe(app).unwrap();
        window.subscribe(registered).unwrap();
        window.post_message(app + 1, 0, 0).unwrap();
        window.post_message(app, usize::MAX, isize::MIN).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            WindowMessage {
                hwnd,
                message: app,
                wparam: usize::MAX,
                lparam: isize::MIN
            }
        );
        window.unsubscribe(app).unwrap();
        window.post_message(app, 0, 0).unwrap();
        window.post_message(registered, 42, -7).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            WindowMessage {
                hwnd,
                message: registered,
                wparam: 42,
                lparam: -7
            }
        );
        window.close().unwrap();
        window.close().unwrap();
        assert!(window.closed());
        assert!(window.hwnd().is_err());
        assert!(window.subscribe(app).is_err());
        assert!(window.unsubscribe(app).is_err());
        assert!(window.register_window_message("closed").is_err());
        assert!(window.post_message(app, 0, 0).is_err());
    }

    #[test]
    fn drop_joins_hidden_window_even_with_a_stalled_receiver() {
        for _ in 0..12 {
            let (window, rx) = Win32MessageWindow::new().unwrap();
            let hwnd = HWND(window.hwnd().unwrap() as *mut _);
            assert!(unsafe { IsWindow(Some(hwnd)) }.as_bool());
            assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
            window.subscribe(WM_APP).unwrap();
            for i in 0..QUEUE_CAPACITY * 2 {
                window.post_message(WM_APP, i, 0).unwrap();
            }
            drop(window);
            assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
            assert!(rx.into_iter().count() <= QUEUE_CAPACITY);
        }
    }
}
