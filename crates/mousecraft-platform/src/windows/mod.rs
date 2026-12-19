//! Windows backend: WH_MOUSE_LL and WH_KEYBOARD_LL hooks + SendInput +
//! foreground-window events. See docs/ARCHITECTURE.md, "Windows backend".
//!
//! Everything runs on the thread that calls [`run`]: the low-level hooks and the
//! foreground-window callback are delivered while that thread pumps messages, and
//! `Hooks::on_tick` runs between pumps, woken by a high-resolution waitable timer.
//!
//! The hook callbacks only ask `Hooks` what to do and queue the output; `SendInput`
//! and process creation happen on an injector thread. That keeps the callbacks short
//! (Windows silently drops slow hooks) and leaves the hook thread free to answer
//! the hooks while input is being injected.
//!
//! The hook thread never blocks on the `Hooks` lock. The mouse hook waits for it
//! briefly; if it stays busy, events pass, except releases of consumed buttons, and
//! releases are fed later. Keyboard autorepeats never reach `Hooks`. When physical
//! releases may never arrive (lock screen, secure desktop, session switch) running
//! macros are stopped and consumed buttons are released on the engine's behalf; an
//! elevated window taking the focus or a hook-thread stall only releases buttons
//! on the engine's behalf, so a Toggle macro keeps running (a stall keeps a passed
//! button the system still reports down). An Up the system waits for is never swallowed unless
//! a binding still holds the button. The mouse hook is reinstalled when it seems to
//! have been removed; the keyboard hook exists while `Hooks::wants_keys()` is true
//! or a consumed key waits for its Up.
//!
//! Limits:
//! - Without admin rights the hooks do not see input aimed at elevated windows, and
//!   `SendInput` cannot reach them. Releases lost that way are sent again once the
//!   focus is back on a window we can reach.
//! - Windows does not say which device sent a key, so a key trigger also fires from
//!   the keyboard. The hooks see every mouse and keyboard, so `Hooks::wants_device`
//!   is never called and [`Control::list_devices`] is empty.
//! - A release that is sent again can lift a key the user is holding physically.
//! - A burst of scroll is capped: see `output::MAX_WHEEL_PER_BATCH`.
//! - Extra1..Extra11 have no Windows equivalent and are ignored on input and output.
//! - `Spawn` runs `argv` without a shell, except that Windows runs a `.bat` or
//!   `.cmd` `argv[0]` through `cmd.exe`, which interprets the arguments.

mod app;
mod buttons;
mod health;
mod hook;
mod inject;
mod keys;
mod map;
mod output;
mod session;

use std::collections::BTreeSet;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use mousecraft_core::{Button, OutputEvent, Timestamp};
use windows_sys::Win32::Foundation::{HANDLE, WAIT_FAILED};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CancelWaitableTimer, CreateEventW,
    CreateWaitableTimerExW, INFINITE, SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetCursorPos, GetForegroundWindow, MSG, MWMO_INPUTAVAILABLE,
    MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage,
};

use self::health::{Fault, Health, Recovery, STALL, Sample};
use self::hook::{KeyboardHook, MouseHook, State, StateGuard};
use self::output::{Batch, Message};
use self::session::{EventHook, Priority, SessionWindow};
use crate::{BackendStatus, Control, DeviceDescriptor, Hooks, PlatformError};

/// `dwExtraInfo` of every event this backend injects ("mcra" in ASCII).
pub const MOUSECRAFT_SIGNATURE: usize = 0x6D63_7261;

/// State shared with other threads through [`Control`].
struct Shared {
    /// Output for the injector thread.
    output: Sender<Message>,
    /// Auto-reset event that wakes the hook thread.
    wake: OwnedHandle,
    stop: AtomicBool,
    status: Mutex<BackendStatus>,
    /// Buttons the queued output leaves pressed.
    held: Mutex<BTreeSet<Button>>,
}

impl Shared {
    fn push_input(&self, events: Vec<OutputEvent>) {
        self.push_batch(Batch::input(events));
    }

    fn push_app(&self, events: Vec<OutputEvent>) {
        self.push_batch(Batch::app(events));
    }

    fn push_inject(&self, events: Vec<OutputEvent>) {
        self.push_batch(Batch::inject(events));
    }

    fn push_other(&self, events: Vec<OutputEvent>) {
        self.push_batch(Batch::other(events));
    }

    fn push_tick(&self, events: Vec<OutputEvent>, due: Instant) {
        self.push_batch(Batch::tick(events, due));
    }

    fn push_batch(&self, batch: Batch) {
        if batch.events.is_empty() {
            return;
        }
        let mut held = lock(&self.held);
        for event in &batch.events {
            match *event {
                OutputEvent::Button {
                    button,
                    pressed: true,
                } => {
                    held.insert(button);
                }
                OutputEvent::Button { button, .. } => {
                    held.remove(&button);
                }
                OutputEvent::Key { key, pressed: true } => {
                    held.insert(Button::Key(key));
                }
                OutputEvent::Key { key, .. } => {
                    held.remove(&Button::Key(key));
                }
                _ => {}
            }
        }
        drop(held);
        self.send(Message::Events(batch));
    }

    fn output_holds(&self, button: Button) -> bool {
        lock(&self.held).contains(&button)
    }

    /// Whether our output holds the key whose virtual key is `vk`.
    fn output_holds_vk(&self, vk: u16) -> bool {
        lock(&self.held).iter().any(|button| match *button {
            Button::Key(key) => map::output_vk(key) == vk,
            _ => false,
        })
    }

    /// The physical Up passed: whatever output held this button no longer does.
    fn forget_held(&self, button: Button) {
        lock(&self.held).remove(&button);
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
    fn refresh_devices(&self) {
        // The hook thread re-reads `wants_keys` when it wakes.
        self.signal();
    }

    fn inject(&self, events: Vec<OutputEvent>) {
        self.push_inject(events);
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

/// Messages handled before due ticks get their turn.
const MESSAGES_PER_PUMP: usize = 64;

fn pump_messages() {
    let mut message = MSG::default();
    for _ in 0..MESSAGES_PER_PUMP {
        // SAFETY: `message` is a valid MSG. Hook callbacks run inside `PeekMessageW`.
        unsafe {
            if PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) == 0 {
                return;
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// Note a stall if the hook thread was busy since `mark` for too long.
fn lap(health: &mut Health, mark: &mut Instant) {
    if mark.elapsed() > STALL {
        health.stall();
    }
    *mark = Instant::now();
}

fn sample(state: &State) -> Option<Sample> {
    let mut input = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    let mut cursor = Default::default();
    // SAFETY: valid out pointers, with `cbSize` set.
    let ok = unsafe { GetLastInputInfo(&mut input) != 0 && GetCursorPos(&mut cursor) != 0 };
    ok.then(|| Sample {
        input_tick: input.dwTime,
        cursor: (cursor.x, cursor.y),
        callbacks: state.callbacks.get(),
    })
}

struct Recover<'a> {
    state: &'a State,
    mouse_hook: &'a mut MouseHook,
    keyboard_hook: &'a mut Option<KeyboardHook>,
    session: &'a mut SessionWindow,
}

impl Recovery for Recover<'_> {
    fn install_hook(&mut self) -> bool {
        match MouseHook::install() {
            Ok(hook) => {
                log::debug!("mouse hook reinstalled");
                *self.mouse_hook = hook;
                true
            }
            Err(error) => {
                log::warn!("cannot reinstall the mouse hook: {error}");
                false
            }
        }
    }

    fn install_keyboard_hook(&mut self) -> bool {
        match KeyboardHook::install() {
            Ok(hook) => {
                if self.keyboard_hook.is_none() {
                    self.state.keys.borrow_mut().reset();
                }
                log::debug!("keyboard hook installed");
                *self.keyboard_hook = Some(hook);
                true
            }
            Err(error) => {
                log::warn!("cannot install the keyboard hook: {error}");
                false
            }
        }
    }

    fn remove_keyboard_hook(&mut self) {
        *self.keyboard_hook = None;
        self.state.keys.borrow_mut().reset();
        self.state.router.borrow_mut().remove_keyboard_hook();
        self.state.shared.signal();
    }

    fn release_buttons(&mut self) {
        self.state.release_stall();
    }

    fn register_session(&mut self) -> bool {
        self.session.register()
    }

    fn warn(&mut self, fault: Fault, active: bool) {
        let text = match fault {
            Fault::Hook => "the mouse hook is missing; retrying",
            Fault::Keyboard => "the keyboard hook is missing; retrying",
            Fault::Session => "cannot watch for the lock screen; a button held then may stay held",
        };
        let mut status = lock(&self.state.shared.status);
        status.warnings.retain(|warning| warning != text);
        if active {
            status.warnings.push(text.into());
        }
    }
}

fn event_loop(
    state: &State,
    timer: &OwnedHandle,
    recover: &mut Recover<'_>,
) -> Result<(), PlatformError> {
    let handles: [HANDLE; 2] = [state.shared.wake.as_raw_handle(), timer.as_raw_handle()];
    let mut health = Health::new(Instant::now());
    // The watched process and its hook.
    let mut titles: (u32, Option<EventHook>) = (0, None);
    let mut mark = Instant::now();
    loop {
        lap(&mut health, &mut mark);
        pump_messages();
        if state.shared.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        lap(&mut health, &mut mark);

        let now = Instant::now();
        health.run(now, recover);
        let wanted = state
            .try_hooks()
            .map(|locked| locked.hooks.wants_keys())
            .unwrap_or_else(|| health.keyboard_wanted())
            || state.router.borrow().has_consumed_key();
        health.sync_keyboard(now, wanted, recover);
        if health.sample_due(now) {
            health.observe(now, sample(state), recover);
        }
        let pid = state.title_pid.get();
        if pid != titles.0 {
            titles = (
                pid,
                (pid != 0).then(|| EventHook::name_change(pid)).flatten(),
            );
        }
        if state.title_due.get().is_some_and(|due| due <= now) {
            state.refresh_title();
        }

        let mut wait = health.idle(now);
        match state.try_hooks() {
            // Another thread has the lock: look again shortly, still pumping.
            None => wait = Duration::from_millis(1),
            Some(mut locked) => {
                let stop = state.take_stop_macros(&mut locked);
                state.shared.push_other(stop);
                state.router.borrow_mut().drain(&mut locked);
                let now = state.now();
                match locked.hooks.next_deadline() {
                    Some(due) if due <= now => {
                        let due_at = state.instant(due);
                        let output = locked.hooks.on_tick(now);
                        state.shared.push_tick(output, due_at);
                        state.retry();
                        continue;
                    }
                    Some(due) => {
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
            wait = wait.min(due.saturating_duration_since(Instant::now()));
        }
        let timeout = u32::try_from(wait.as_millis() + 1).unwrap_or(INFINITE);

        lap(&mut health, &mut mark);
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
        // Idle time is no stall, but waking long after we asked to is.
        if mark.elapsed() > Duration::from_millis(timeout.into()) + STALL {
            health.stall();
        }
        mark = Instant::now();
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
        held: Mutex::default(),
    });
    let state = Rc::new(State::new(hooks, shared.clone()));

    let _state = StateGuard::set(state.clone())?;
    let _priority = Priority::raise();
    let focus_hook = EventHook::foreground();
    let desktop_hook = EventHook::desktop_switch();
    let mut session = SessionWindow::create();
    {
        let mut status = lock(&shared.status);
        status.app_detection = focus_hook.is_some();
        if focus_hook.is_none() {
            status.warnings.push(
                "cannot watch the foreground window; only the Default profile applies".into(),
            );
        }
        if desktop_hook.is_none() {
            status.warnings.push(
                "cannot watch for the secure desktop; a button held then may stay held".into(),
            );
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

    let mut keyboard_hook: Option<KeyboardHook> = None;
    let mut recover = Recover {
        state: &state,
        mouse_hook: &mut mouse_hook,
        keyboard_hook: &mut keyboard_hook,
        session: &mut session,
    };
    event_loop(&state, &timer, &mut recover)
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
