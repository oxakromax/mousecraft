//! Windows backend: WH_MOUSE_LL hook + SendInput + foreground-window events.
//! See docs/ARCHITECTURE.md, "Windows backend".
//!
//! Everything runs on the thread that calls [`run`]: the low-level mouse hook and the
//! foreground-window callback are delivered while that thread pumps messages, and
//! `Hooks::on_tick` runs between pumps, woken by a high-resolution waitable timer.
//!
//! The hook callback only asks `Hooks` what to do and queues the output; `SendInput`
//! and process creation happen on an injector thread. That keeps the callback short
//! (Windows silently drops slow hooks) and leaves the hook thread free to answer
//! the hook while input is being injected.
//!
//! The hook thread never blocks on the `Hooks` lock. The mouse hook waits for it
//! briefly; if it stays busy, only the release of a consumed button is held back
//! and fed later, and everything else passes. When physical releases may never
//! arrive (lock screen, secure desktop, session switch, an elevated window taking
//! the focus, or the hook thread stalling) the consumed buttons are released on
//! the engine's behalf.
//!
//! Limits:
//! - Without admin rights the hook does not see input aimed at elevated windows, and
//!   `SendInput` cannot reach them. Releases lost that way are sent again once the
//!   focus is back on a window we can reach.
//! - The hook sees every mouse, so `Hooks::wants_device` is never called and
//!   [`Control::list_devices`] is empty.
//! - Extra1..Extra3 have no Windows equivalent and are ignored on output.
//! - `Spawn` runs `argv` without a shell, except that Windows runs a `.bat` or
//!   `.cmd` `argv[0]` through `cmd.exe`, which interprets the arguments.

mod app;
mod buttons;
mod hook;
mod inject;
mod map;
mod session;

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use mousecraft_core::{OutputEvent, Timestamp};
use windows_sys::Win32::Foundation::{HANDLE, WAIT_FAILED};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CancelWaitableTimer, CreateEventW,
    CreateWaitableTimerExW, INFINITE, SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetForegroundWindow, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
    PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage,
};

use self::hook::{MouseHook, State, StateGuard};
use self::inject::Message;
use self::session::{EventHook, Priority, SessionWindow};
use crate::{BackendStatus, Control, DeviceDescriptor, Hooks, PlatformError};

/// `dwExtraInfo` of every event this backend injects ("mcra" in ASCII).
pub const MOUSECRAFT_SIGNATURE: usize = 0x6D63_7261;

/// A pause this long on the hook thread means Windows may have dropped the hook
/// (its timeout is at most one second, 300 ms by default).
const STALL: Duration = Duration::from_millis(200);

/// State shared with other threads through [`Control`].
struct Shared {
    /// Output for the injector thread.
    output: Sender<Message>,
    /// Auto-reset event that wakes the hook thread.
    wake: OwnedHandle,
    stop: AtomicBool,
    status: Mutex<BackendStatus>,
}

impl Shared {
    fn push(&self, events: Vec<OutputEvent>) {
        if !events.is_empty() {
            self.send(Message::Events(Instant::now(), events));
        }
    }

    fn send(&self, message: Message) {
        // Fails only once `run` has returned, when there is nothing to inject into.
        let _ = self.output.send(message);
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

/// Note a stall if the hook thread was busy since `mark` for too long.
fn lap(state: &State, mark: &mut Instant) {
    if mark.elapsed() > STALL {
        state.stalled.set(true);
    }
    *mark = Instant::now();
}

fn event_loop(
    state: &State,
    timer: &OwnedHandle,
    mouse_hook: &mut MouseHook,
) -> Result<(), PlatformError> {
    let handles: [HANDLE; 2] = [state.shared.wake.as_raw_handle(), timer.as_raw_handle()];
    let mut mark = Instant::now();
    loop {
        lap(state, &mut mark);
        pump_messages();
        if state.shared.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        lap(state, &mut mark);

        if state.stalled.replace(false) {
            log::warn!("the hook thread stalled; reinstalling the mouse hook");
            match MouseHook::install() {
                Ok(hook) => *mouse_hook = hook,
                Err(error) => log::warn!("cannot reinstall the mouse hook: {error}"),
            }
            state.release_consumed();
        }
        if state
            .title_due
            .get()
            .is_some_and(|due| due <= Instant::now())
        {
            state.refresh_title();
        }

        let mut timeout = INFINITE;
        let mut deadline = None;
        match state.try_hooks() {
            // Another thread has the lock: look again shortly, still pumping.
            None => timeout = 1,
            Some(mut hooks) => {
                state.drain(&mut hooks);
                let now = state.now();
                match hooks.next_deadline() {
                    Some(due) if due <= now => {
                        let output = hooks.on_tick(now);
                        state.shared.push(output);
                        state.shared.send(Message::Retry);
                        continue;
                    }
                    Some(due) => {
                        deadline = Some(due);
                        let due = due_time(due, now);
                        // SAFETY: valid timer handle and due time; no completion
                        // routine.
                        if unsafe { SetWaitableTimer(handles[1], &due, 0, None, null(), 0) } == 0 {
                            return Err(std::io::Error::last_os_error().into());
                        }
                    }
                    // SAFETY: valid timer handle.
                    None => unsafe {
                        CancelWaitableTimer(handles[1]);
                    },
                }
            }
        }
        if let Some(due) = state.title_due.get() {
            let millis = due.saturating_duration_since(Instant::now()).as_millis();
            timeout = timeout.min(millis as u32 + 1);
        }

        lap(state, &mut mark);
        // SAFETY: `handles` holds two valid handles.
        let result = unsafe {
            MsgWaitForMultipleObjectsEx(
                handles.len() as u32,
                handles.as_ptr(),
                timeout,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        if result == WAIT_FAILED {
            return Err(std::io::Error::last_os_error().into());
        }
        // Idle time is no stall, but waking long after a deadline is.
        mark = Instant::now();
        if deadline
            .is_some_and(|due: Timestamp| due.plus_micros(STALL.as_micros() as u64) < state.now())
        {
            state.stalled.set(true);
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
    // Declared before the hooks so that it is dropped (delivering queued output and
    // releasing held output) after they are removed.
    let (_injector, output) = inject::InjectorThread::start()?;
    let shared = Arc::new(Shared {
        output,
        wake,
        stop: AtomicBool::new(false),
        status: Mutex::new(status),
    });
    let state = Rc::new(State::new(hooks, shared.clone()));

    let _state = StateGuard::set(state.clone())?;
    let _priority = Priority::raise();
    let focus_hook = EventHook::foreground();
    let _name_hook = EventHook::name_change();
    let desktop_hook = EventHook::desktop_switch();
    let session = SessionWindow::create();
    {
        let mut status = lock(&shared.status);
        status.app_detection = focus_hook.is_some();
        if focus_hook.is_none() {
            status.warnings.push(
                "cannot watch the foreground window; only the Default profile applies".into(),
            );
        }
        if desktop_hook.is_none() || session.is_none() {
            status
                .warnings
                .push("cannot watch for the lock screen; a button held then may stay held".into());
        }
    }

    // Before the mouse hook: a slow `on_ready` must not stall the mouse.
    on_ready(shared.clone());
    let mut mouse_hook = MouseHook::install()?;

    if focus_hook.is_some() {
        // SAFETY: no arguments.
        let window = unsafe { GetForegroundWindow() };
        if !window.is_null() {
            state.on_focus(window);
        }
    }

    event_loop(&state, &timer, &mut mouse_hook)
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
