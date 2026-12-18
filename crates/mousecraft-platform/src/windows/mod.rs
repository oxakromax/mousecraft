//! Windows backend: WH_MOUSE_LL hook + SendInput + foreground-window events.
//! See docs/ARCHITECTURE.md, "Windows backend".
//!
//! Everything runs on the thread that calls [`run`]: the low-level mouse hook and the
//! foreground-window callback are delivered while that thread pumps messages, and
//! `Hooks::on_tick` runs between pumps, woken by a high-resolution waitable timer.
//!
//! The hook callback only asks `Hooks` what to do and queues the output; `SendInput`
//! and process creation happen in the loop, after the callback has returned. That
//! keeps the callback short (Windows silently drops slow hooks), and an original
//! event that passes is delivered before anything it produced.
//!
//! Limits:
//! - Without admin rights the hook does not see input aimed at elevated windows, and
//!   `SendInput` cannot reach them.
//! - The hook sees every mouse, so `Hooks::wants_device` is never called and
//!   [`Control::list_devices`] is empty.
//! - Extra1..Extra3 have no Windows equivalent and are ignored on output.

mod app;
mod inject;
mod map;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use mousecraft_core::{Disposition, InputEvent, OutputEvent, Timestamp};
use windows_sys::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WAIT_FAILED, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CancelWaitableTimer, CreateEventW,
    CreateWaitableTimerExW, INFINITE, SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS,
};
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, EVENT_SYSTEM_FOREGROUND, GetForegroundWindow, HC_ACTION,
    HHOOK, MSG, MSLLHOOKSTRUCT, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
    PeekMessageW, QS_ALLINPUT, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
    WH_MOUSE_LL, WINEVENT_OUTOFCONTEXT,
};

use crate::{BackendStatus, Control, DeviceDescriptor, Hooks, PlatformError};

/// `dwExtraInfo` of every event this backend injects ("mcra" in ASCII).
pub const MOUSECRAFT_SIGNATURE: usize = 0x6D63_7261;

/// State shared with other threads through [`Control`].
struct Shared {
    /// Output waiting to be injected by the hook thread, in order.
    queue: Mutex<VecDeque<OutputEvent>>,
    /// Auto-reset event that wakes the hook thread.
    wake: OwnedHandle,
    stop: AtomicBool,
    status: Mutex<BackendStatus>,
}

impl Shared {
    fn push(&self, events: Vec<OutputEvent>) {
        lock(&self.queue).extend(events);
    }

    fn take(&self) -> VecDeque<OutputEvent> {
        std::mem::take(&mut *lock(&self.queue))
    }

    fn signal(&self) {
        // SAFETY: the handle is an event owned by `self`.
        unsafe { SetEvent(self.wake.as_raw_handle()) };
    }
}

impl Control for Shared {
    fn refresh_devices(&self) {}

    fn inject(&self, events: Vec<OutputEvent>) {
        self.push(events);
        self.signal();
    }

    fn wake(&self) {
        self.signal();
    }

    fn status(&self) -> BackendStatus {
        lock(&self.status).clone()
    }

    fn list_devices(&self) -> Vec<DeviceDescriptor> {
        Vec::new()
    }

    fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.signal();
    }
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the callbacks need; lives on the hook thread.
struct State {
    hooks: Arc<Mutex<dyn Hooks>>,
    shared: Arc<Shared>,
    epoch: Instant,
}

impl State {
    fn now(&self) -> Timestamp {
        Timestamp::from_micros(self.epoch.elapsed().as_micros() as u64)
    }

    fn on_input(&self, event: InputEvent) -> Disposition {
        let (disposition, output) = lock(&self.hooks).on_input(event, self.now());
        self.shared.push(output);
        // Wake even without output: the deadline may have changed.
        self.shared.signal();
        disposition
    }

    fn on_focus(&self, window: HWND) {
        let info = app::app_info(window);
        let output = lock(&self.hooks).on_active_app(info, self.now());
        self.shared.push(output);
        self.shared.signal();
    }
}

thread_local! {
    // Hook procedures carry no user data, and Windows calls them on the thread that
    // installed them.
    static STATE: RefCell<Option<Rc<State>>> = const { RefCell::new(None) };
}

fn current_state() -> Option<Rc<State>> {
    STATE.with(|state| state.borrow().clone())
}

/// Clears [`STATE`] when [`run`] ends.
struct StateGuard;

impl StateGuard {
    fn set(state: Rc<State>) -> Result<Self, PlatformError> {
        STATE.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_some() {
                return Err(PlatformError::Other(
                    "a backend is already running on this thread".into(),
                ));
            }
            *slot = Some(state);
            Ok(Self)
        })
    }
}

impl Drop for StateGuard {
    fn drop(&mut self) {
        STATE.with(|slot| slot.borrow_mut().take());
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, `lparam` points to an MSLLHOOKSTRUCT.
        let data = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        // Our own events must be filtered before touching any state: `SendInput` from
        // this thread calls the hook re-entrantly.
        if !map::is_own_event(data.flags, data.dwExtraInfo)
            && let Some(event) = map::mouse_event(wparam as u32, data.mouseData)
        {
            // A panic must not cross the FFI boundary; on panic the event passes.
            let disposition = catch_unwind(AssertUnwindSafe(|| {
                current_state().map(|state| state.on_input(event))
            }));
            if matches!(disposition, Ok(Some(Disposition::Consume))) {
                return 1;
            }
        }
    }
    // SAFETY: forwarding the arguments we were given.
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

unsafe extern "system" fn focus_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    window: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND && !window.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if let Some(state) = current_state() {
                state.on_focus(window);
            }
        }));
    }
}

struct MouseHook(HHOOK);

impl MouseHook {
    fn install() -> Result<Self, PlatformError> {
        // SAFETY: `mouse_proc` matches HOOKPROC; the module is this executable.
        let hook = unsafe {
            SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), GetModuleHandleW(null()), 0)
        };
        if hook.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self(hook))
    }
}

impl Drop for MouseHook {
    fn drop(&mut self) {
        // SAFETY: installed by `install` on this thread.
        unsafe { UnhookWindowsHookEx(self.0) };
    }
}

struct FocusHook(HWINEVENTHOOK);

impl FocusHook {
    fn install() -> Option<Self> {
        // SAFETY: `focus_proc` matches WINEVENTPROC; out-of-context needs no module.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                null_mut(),
                Some(focus_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        (!hook.is_null()).then_some(Self(hook))
    }
}

impl Drop for FocusHook {
    fn drop(&mut self) {
        // SAFETY: installed by `install` on this thread.
        unsafe { UnhookWinEvent(self.0) };
    }
}

/// Takes ownership of a handle returned by a `Create*` call.
fn owned(handle: HANDLE) -> Option<OwnedHandle> {
    // SAFETY: a non-null handle from `CreateEventW`/`CreateWaitableTimerExW` is ours.
    (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// The timer and whether it is a high-resolution one (Windows 10 1803+).
fn create_timer() -> Result<(OwnedHandle, bool), PlatformError> {
    for (flags, precise) in [(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, true), (0, false)] {
        // SAFETY: no security attributes, no name.
        let handle = unsafe { CreateWaitableTimerExW(null(), null(), flags, TIMER_ALL_ACCESS) };
        if let Some(timer) = owned(handle) {
            return Ok((timer, precise));
        }
    }
    Err(std::io::Error::last_os_error().into())
}

/// Relative due time for `SetWaitableTimer`: negative, in 100 ns units.
fn due_time(deadline: Timestamp, now: Timestamp) -> i64 {
    let micros = deadline.as_micros().saturating_sub(now.as_micros()).max(1);
    -i64::try_from(micros.saturating_mul(10)).unwrap_or(i64::MAX)
}

fn pump_messages() {
    let mut message = MSG::default();
    // SAFETY: `message` is a valid MSG. Hook callbacks run inside `PeekMessageW`.
    unsafe {
        while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn event_loop(
    state: &State,
    timer: &OwnedHandle,
    injector: &mut inject::Injector,
) -> Result<(), PlatformError> {
    let handles: [HANDLE; 2] = [state.shared.wake.as_raw_handle(), timer.as_raw_handle()];
    loop {
        pump_messages();
        injector.inject(state.shared.take());
        if state.shared.stop.load(Ordering::SeqCst) {
            return Ok(());
        }

        let deadline = lock(&state.hooks).next_deadline();
        let now = state.now();
        match deadline {
            Some(deadline) if deadline <= now => {
                let output = lock(&state.hooks).on_tick(now);
                state.shared.push(output);
                continue;
            }
            Some(deadline) => {
                let due = due_time(deadline, now);
                // SAFETY: valid timer handle and due time; no completion routine.
                if unsafe { SetWaitableTimer(handles[1], &due, 0, None, null(), 0) } == 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
            }
            // SAFETY: valid timer handle.
            None => unsafe {
                CancelWaitableTimer(handles[1]);
            },
        }

        // SAFETY: `handles` holds two valid handles.
        let result = unsafe {
            MsgWaitForMultipleObjectsEx(
                handles.len() as u32,
                handles.as_ptr(),
                INFINITE,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        if result == WAIT_FAILED {
            return Err(std::io::Error::last_os_error().into());
        }
    }
}

/// Run the backend on the calling thread until [`Control::shutdown`].
///
/// Keys and buttons still held by injected output are released before returning.
pub fn run(
    hooks: Arc<Mutex<dyn Hooks>>,
    on_ready: Box<dyn FnOnce(Arc<dyn Control>) + Send>,
) -> Result<(), PlatformError> {
    // SAFETY: unnamed auto-reset event, initially unset.
    let wake = owned(unsafe { CreateEventW(null(), 0, 0, null()) })
        .ok_or_else(std::io::Error::last_os_error)?;
    let (timer, precise_timer) = create_timer()?;

    let mut status = BackendStatus::default();
    if !precise_timer {
        status
            .warnings
            .push("high-resolution timer unavailable; smooth scrolling may stutter".into());
    }
    let shared = Arc::new(Shared {
        queue: Mutex::default(),
        wake,
        stop: AtomicBool::new(false),
        status: Mutex::new(status),
    });
    let state = Rc::new(State {
        hooks,
        shared: shared.clone(),
        epoch: Instant::now(),
    });

    // Declared before the hooks so that it is dropped (releasing held output) after
    // they are removed.
    let mut injector = inject::Injector::default();
    let _state = StateGuard::set(state.clone())?;
    let focus_hook = FocusHook::install();
    {
        let mut status = lock(&shared.status);
        status.app_detection = focus_hook.is_some();
        if focus_hook.is_none() {
            status.warnings.push(
                "cannot watch the foreground window; only the Default profile applies".into(),
            );
        }
    }

    // Before the mouse hook: a slow `on_ready` must not stall the mouse.
    on_ready(shared.clone());
    let _mouse_hook = MouseHook::install()?;

    if focus_hook.is_some() {
        // SAFETY: no arguments.
        let window = unsafe { GetForegroundWindow() };
        if !window.is_null() {
            state.on_focus(window);
        }
    }

    let result = event_loop(&state, &timer, &mut injector);
    // Output queued right before `shutdown` (e.g. releases) still goes out.
    injector.inject(shared.take());
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_time_is_relative_and_never_zero() {
        let at = Timestamp::from_micros;
        assert_eq!(due_time(at(5_000), at(1_000)), -40_000);
        assert_eq!(due_time(at(1_000), at(1_000)), -10);
        assert_eq!(due_time(at(0), at(1_000)), -10);
    }
}
