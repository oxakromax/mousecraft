//! The hook thread's state and the callbacks Windows delivers on it.
//!
//! Nothing here blocks on the `Hooks` lock: a blocked hook thread cannot answer
//! the hook, and Windows then lets input through and may remove the hook.

use std::cell::{Cell, RefCell};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use mousecraft_core::{AppInfo, Button, Disposition, InputEvent, Timestamp};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
    MSLLHOOKSTRUCT, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL,
    WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use super::buttons::{Core, Router};
use super::health::Focus;
use super::keys::{KeyAction, Keys, decode, held_before, pass_up};
use super::output::Message;
use super::{Shared, app, map};
use crate::{Hooks, PlatformError};

/// How long the mouse hook waits for the `Hooks` lock. If the lock is still busy
/// at a physical Up, the Up passes and the engine's later Consume is dropped.
const LOCK_WAIT: Duration = Duration::from_millis(5);
/// How long title changes are collected before the new title is read.
const TITLE_DEBOUNCE: Duration = Duration::from_millis(100);

type Guard<'a> = MutexGuard<'a, dyn Hooks + 'static>;

/// `Hooks` while its lock is held. Output is queued before the lock is released,
/// so it cannot be overtaken by output of a later configuration change.
pub(super) struct Locked<'a> {
    pub hooks: Guard<'a>,
    state: &'a State,
}

impl Core for Locked<'_> {
    fn input(&mut self, event: InputEvent) -> Disposition {
        let (disposition, output) = self.hooks.on_input(event, self.state.now());
        self.state.shared.push_input(output);
        disposition
    }

    fn app(&mut self, info: AppInfo) {
        let output = self.hooks.on_active_app(info, self.state.now());
        self.state.shared.push_app(output);
    }
}

/// What the callbacks need; lives on the hook thread.
pub(super) struct State {
    hooks: Arc<Mutex<dyn Hooks>>,
    pub shared: Arc<Shared>,
    epoch: Instant,
    /// Only borrowed around code that pumps no messages.
    pub router: RefCell<Router>,
    /// Keys seen down by the keyboard hook, for autorepeat detection.
    pub keys: RefCell<Keys>,
    /// Stop macros once the `Hooks` lock is available.
    stop_macros_pending: Cell<bool>,
    /// Calls the mouse hook has received.
    pub callbacks: Cell<u64>,
    window: Cell<HWND>,
    /// The process of the foreground window, whose titles are watched.
    pub title_pid: Cell<u32>,
    reported: RefCell<Option<AppInfo>>,
    /// When to read the foreground window's title again.
    pub title_due: Cell<Option<Instant>>,
}

impl State {
    pub fn new(hooks: Arc<Mutex<dyn Hooks>>, shared: Arc<Shared>) -> Self {
        Self {
            hooks,
            shared,
            epoch: Instant::now(),
            router: RefCell::default(),
            keys: RefCell::default(),
            stop_macros_pending: Cell::new(false),
            callbacks: Cell::new(0),
            window: Cell::new(null_mut()),
            title_pid: Cell::new(0),
            reported: RefCell::default(),
            title_due: Cell::new(None),
        }
    }

    pub fn now(&self) -> Timestamp {
        Timestamp::from_micros(self.epoch.elapsed().as_micros() as u64)
    }

    /// The monotonic instant of a timestamp from [`Self::now`].
    pub fn instant(&self, timestamp: Timestamp) -> Instant {
        self.epoch + Duration::from_micros(timestamp.as_micros())
    }

    pub fn try_hooks(&self) -> Option<Locked<'_>> {
        let hooks = match self.hooks.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        Some(Locked { hooks, state: self })
    }

    fn hooks_within(&self, limit: Duration) -> Option<Locked<'_>> {
        let start = Instant::now();
        loop {
            if let Some(locked) = self.try_hooks() {
                return Some(locked);
            }
            if start.elapsed() >= limit {
                return None;
            }
            thread::sleep(Duration::from_micros(250));
        }
    }

    fn route(&self, event: InputEvent, os_down: bool) -> Disposition {
        let mut locked = self.hooks_within(LOCK_WAIT);
        let core = locked.as_mut().map(|locked| locked as &mut dyn Core);
        let disposition = self.router.borrow_mut().handle(event, core, os_down);
        drop(locked);
        if disposition == Disposition::Pass
            && let InputEvent::ButtonUp(button) = event
        {
            self.shared.forget_held(button);
        }
        // Wake even without output: the deadline may have changed.
        self.shared.signal();
        disposition
    }

    /// A physical event from the mouse hook.
    fn on_input(&self, event: InputEvent) -> Disposition {
        // Read before `Hooks` runs: during the callback the system has not applied
        // this event yet (documented for the keyboard hook: "the callback function
        // is called before the asynchronous state of the key is updated"), so "down"
        // means it saw the press. A button our own output holds says nothing.
        let os_down = match event {
            InputEvent::ButtonUp(button) if !button.is_key() => {
                !self.shared.output_holds(button) && map::button_is_down(button)
            }
            _ => false,
        };
        self.route(event, os_down)
    }

    /// A physical event from the keyboard hook.
    fn on_key(&self, vk: u16, extended: bool, scan_code: u32, up: bool, time: u32) -> Disposition {
        // The callback runs before the asynchronous key state is updated, so a
        // key already down here was held before this event (and before the hook),
        // except when our own injected output is what holds it.
        let own_output = decode(vk, extended, scan_code)
            .is_some_and(|key| self.shared.output_holds(Button::Key(key)));
        let system_down = held_before(map::key_is_down(vk), own_output);
        let action = self
            .keys
            .borrow_mut()
            .event(vk, extended, scan_code, up, system_down, time);
        let up_passes = up && pass_up(map::key_is_down(vk), self.shared.output_holds_vk(vk));
        match action {
            KeyAction::Press(key) => self.on_input(InputEvent::ButtonDown(Button::Key(key))),
            KeyAction::Release(key) => {
                self.route(InputEvent::ButtonUp(Button::Key(key)), up_passes)
            }
            // Autorepeats never reach the engine; swallow them only if the press
            // was consumed.
            KeyAction::Repeat(key) => {
                if up_passes {
                    Disposition::Pass
                } else {
                    self.router.borrow_mut().repeat(Button::Key(key))
                }
            }
            KeyAction::Ignore => Disposition::Pass,
        }
    }

    /// Release every consumed button: the physical releases may not reach us.
    pub fn release_consumed(&self) {
        self.router.borrow_mut().release_all();
        self.shared.signal();
    }

    /// A stall: release consumed buttons, but keep a passed mouse button that the
    /// system still reports down.
    pub fn release_stall(&self) {
        self.router
            .borrow_mut()
            .release_all_keeping(|button| !button.is_key() && map::button_is_down(button));
        self.shared.signal();
    }

    /// Stop every running macro and scrolling, injecting what they release while
    /// the `Hooks` lock is held. If the lock is busy, the event loop does it soon.
    pub fn request_stop_macros(&self) {
        let now = self.now();
        if let Some(mut locked) = self.try_hooks() {
            let output = locked.hooks.stop_macros(now);
            self.shared.push_other(output);
        } else {
            self.stop_macros_pending.set(true);
            self.shared.signal();
        }
    }

    /// Take a pending macro stop if there is one; the caller holds the lock.
    pub fn take_stop_macros(&self, locked: &mut Locked<'_>) -> Vec<mousecraft_core::OutputEvent> {
        if self.stop_macros_pending.replace(false) {
            locked.hooks.stop_macros(self.now())
        } else {
            Vec::new()
        }
    }

    /// Input may have been taken away: stop macros, release, forget keys whose
    /// Ups are lost, and send again what got lost.
    pub fn on_desktop_switch(&self) {
        self.request_stop_macros();
        self.release_consumed();
        self.keys.borrow_mut().reset();
        self.retry();
    }

    /// The session was locked or disconnected.
    pub fn on_session_loss(&self) {
        self.request_stop_macros();
        self.release_consumed();
        self.keys.borrow_mut().reset();
    }

    pub fn retry(&self) {
        self.shared.send(Message::Retry);
    }

    /// The foreground window changed.
    pub fn on_focus(&self, window: HWND) {
        self.retry();
        let focus = app::focus(window);
        if focus == Focus::Gone {
            return;
        }
        if focus == Focus::Higher {
            self.release_consumed();
            self.keys.borrow_mut().reset();
        }
        self.window.set(window);
        self.title_pid.set(app::process_of(window));
        self.title_due.set(None);
        self.report(app::app_info(window), true);
    }

    /// The title of some window changed.
    pub fn on_name_change(&self, window: HWND) {
        if window == self.window.get() && self.title_due.get().is_none() {
            self.title_due.set(Some(Instant::now() + TITLE_DEBOUNCE));
            self.shared.signal();
        }
    }

    pub fn refresh_title(&self) {
        self.title_due.set(None);
        // SAFETY: no arguments.
        let window = unsafe { GetForegroundWindow() };
        if window == self.window.get() && !window.is_null() {
            self.report(app::app_info(window), false);
        }
    }

    fn report(&self, info: AppInfo, even_if_same: bool) {
        if even_if_same || self.reported.borrow().as_ref() != Some(&info) {
            *self.reported.borrow_mut() = Some(info.clone());
            self.router.borrow_mut().queue_app(info);
            self.shared.signal();
        }
    }
}

thread_local! {
    // Hook procedures carry no user data, and Windows calls them on the thread that
    // installed them.
    static STATE: RefCell<Option<Rc<State>>> = const { RefCell::new(None) };
}

pub(super) fn current_state() -> Option<Rc<State>> {
    STATE.with(|state| state.borrow().clone())
}

/// Clears [`STATE`] when [`run`](super::run) ends.
pub(super) struct StateGuard;

impl StateGuard {
    pub fn set(state: Rc<State>) -> Result<Self, PlatformError> {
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
        // A panic must not cross the FFI boundary; on panic the event passes.
        let count =
            || current_state().inspect(|state| state.callbacks.set(state.callbacks.get() + 1));
        let _ = std::panic::catch_unwind(count);
        // Our own output, sent by the injector thread, must not be remapped again.
        if !map::is_own_event(data.flags, data.dwExtraInfo)
            && let Some(event) = map::mouse_event(wparam as u32, data.mouseData)
        {
            let disposition = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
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

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, `lparam` points to a KBDLLHOOKSTRUCT.
        let data = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        if !map::is_own_keyboard_event(data.flags, data.dwExtraInfo) {
            let message = wparam as u32;
            let up = message == WM_KEYUP || message == WM_SYSKEYUP;
            let down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
            if up || down {
                let extended = data.flags & LLKHF_EXTENDED != 0;
                let disposition = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    current_state().map(|state| {
                        state.on_key(data.vkCode as u16, extended, data.scanCode, up, data.time)
                    })
                }));
                if matches!(disposition, Ok(Some(Disposition::Consume))) {
                    return 1;
                }
            }
        }
    }
    // SAFETY: forwarding the arguments we were given.
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

pub(super) struct MouseHook(HHOOK);

impl MouseHook {
    pub fn install() -> Result<Self, PlatformError> {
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
        // SAFETY: installed by `install` on this thread. Fails harmlessly if
        // Windows already removed the hook.
        unsafe { UnhookWindowsHookEx(self.0) };
    }
}

pub(super) struct KeyboardHook(HHOOK);

impl KeyboardHook {
    pub fn install() -> Result<Self, PlatformError> {
        // SAFETY: `keyboard_proc` matches HOOKPROC; the module is this executable.
        let hook = unsafe {
            SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(keyboard_proc),
                GetModuleHandleW(null()),
                0,
            )
        };
        if hook.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self(hook))
    }
}

impl Drop for KeyboardHook {
    fn drop(&mut self) {
        // SAFETY: installed by `install` on this thread.
        unsafe { UnhookWindowsHookEx(self.0) };
    }
}
