//! Notifications about what takes input away from us (lock screen, secure desktop,
//! session switch) and about the foreground window; thread priority.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, EVENT_OBJECT_NAMECHANGE,
    EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_FOREGROUND, HWND_MESSAGE, OBJID_WINDOW,
    RegisterClassExW, WINEVENT_OUTOFCONTEXT, WM_WTSSESSION_CHANGE, WNDCLASSEXW,
    WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT, WTS_REMOTE_DISCONNECT,
    WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};

use super::hook::current_state;

unsafe extern "system" fn event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    window: HWND,
    object: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let Some(state) = current_state() else {
            return;
        };
        match event {
            EVENT_SYSTEM_FOREGROUND if !window.is_null() => state.on_focus(window),
            EVENT_SYSTEM_DESKTOPSWITCH => state.on_desktop_switch(),
            EVENT_OBJECT_NAMECHANGE if object == OBJID_WINDOW && child == 0 => {
                state.on_name_change(window);
            }
            _ => {}
        }
    }));
}

/// An out-of-context WinEvent hook for one event.
pub(super) struct EventHook(HWINEVENTHOOK);

impl EventHook {
    pub fn foreground() -> Option<Self> {
        Self::install(EVENT_SYSTEM_FOREGROUND, 0)
    }

    pub fn desktop_switch() -> Option<Self> {
        Self::install(EVENT_SYSTEM_DESKTOPSWITCH, 0)
    }

    /// Only for one process: the event also fires for cursors, list items and
    /// status bars, too much to receive from every process.
    pub fn name_change(process: u32) -> Option<Self> {
        Self::install(EVENT_OBJECT_NAMECHANGE, process)
    }

    fn install(event: u32, process: u32) -> Option<Self> {
        // SAFETY: `event_proc` matches WINEVENTPROC; out-of-context needs no module.
        let hook = unsafe {
            SetWinEventHook(
                event,
                event,
                null_mut(),
                Some(event_proc),
                process,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        (!hook.is_null()).then_some(Self(hook))
    }
}

impl Drop for EventHook {
    fn drop(&mut self) {
        // SAFETY: installed by `install` on this thread.
        unsafe { UnhookWinEvent(self.0) };
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_WTSSESSION_CHANGE {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let Some(state) = current_state() else {
                return;
            };
            match wparam as u32 {
                WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT => {
                    state.release_consumed();
                }
                WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => state.retry(),
                _ => {}
            }
        }));
        return 0;
    }
    // SAFETY: forwarding the arguments we were given.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// A message-only window for session change notifications.
pub(super) struct SessionWindow {
    window: HWND,
    registered: bool,
}

impl SessionWindow {
    pub fn create() -> Self {
        let class: Vec<u16> = "mousecraft-session\0".encode_utf16().collect();
        // SAFETY: `class` is NUL-terminated and outlives both calls; `window_proc`
        // matches WNDPROC.
        let window = unsafe {
            let module = GetModuleHandleW(null());
            let description = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(window_proc),
                hInstance: module,
                lpszClassName: class.as_ptr(),
                ..Default::default()
            };
            // Fails if an earlier run registered it, which is fine.
            RegisterClassExW(&description);
            CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                module,
                null(),
            )
        };
        Self {
            window,
            registered: false,
        }
    }

    /// Fails early in a session, before Remote Desktop Services is up.
    pub fn register(&mut self) -> bool {
        if !self.registered && !self.window.is_null() {
            // SAFETY: the window was created on this thread.
            self.registered = unsafe {
                WTSRegisterSessionNotification(self.window, NOTIFY_FOR_THIS_SESSION) != 0
            };
        }
        self.registered
    }
}

impl Drop for SessionWindow {
    fn drop(&mut self) {
        // SAFETY: created and registered by this value on this thread.
        unsafe {
            if self.registered {
                WTSUnRegisterSessionNotification(self.window);
            }
            if !self.window.is_null() {
                DestroyWindow(self.window);
            }
        }
    }
}

/// Raises the calling thread's priority until dropped: the hook must answer even
/// when the machine is busy.
pub(super) struct Priority(i32);

impl Priority {
    pub fn raise() -> Self {
        // SAFETY: the pseudo handle of this thread needs no closing.
        unsafe {
            let previous = GetThreadPriority(GetCurrentThread());
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            Self(previous)
        }
    }
}

impl Drop for Priority {
    fn drop(&mut self) {
        // SAFETY: as in `raise`.
        unsafe { SetThreadPriority(GetCurrentThread(), self.0) };
    }
}
