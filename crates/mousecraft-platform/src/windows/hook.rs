//! The hook thread's state and the callbacks Windows delivers on it.
//!
//! Nothing here blocks on the `Hooks` lock: a blocked hook thread cannot answer
//! the hook, and Windows then lets input through and may remove the hook.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use mousecraft_core::{AppInfo, Disposition, InputEvent, Timestamp};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, HC_ACTION, HHOOK, MSLLHOOKSTRUCT, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_MOUSE_LL,
};

use super::buttons::{Buttons, Route};
use super::inject::Message;
use super::{Shared, app, map};
use crate::{Hooks, PlatformError};

/// How long the mouse hook waits for the `Hooks` lock.
const LOCK_WAIT: Duration = Duration::from_millis(5);
/// How long title changes are collected before the new title is read.
const TITLE_DEBOUNCE: Duration = Duration::from_millis(100);

type Guard<'a> = MutexGuard<'a, dyn Hooks + 'static>;

/// Waiting to be given to `Hooks`, in order.
enum Pending {
    Input(InputEvent),
    App(AppInfo),
}

/// What the callbacks need; lives on the hook thread.
pub(super) struct State {
    hooks: Arc<Mutex<dyn Hooks>>,
    pub shared: Arc<Shared>,
    epoch: Instant,
    buttons: RefCell<Buttons>,
    pending: RefCell<VecDeque<Pending>>,
    /// The hook thread stopped answering for a while.
    pub stalled: Cell<bool>,
    window: Cell<HWND>,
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
            buttons: RefCell::default(),
            pending: RefCell::default(),
            stalled: Cell::new(false),
            window: Cell::new(null_mut()),
            reported: RefCell::default(),
            title_due: Cell::new(None),
        }
    }

    pub fn now(&self) -> Timestamp {
        Timestamp::from_micros(self.epoch.elapsed().as_micros() as u64)
    }

    pub fn try_hooks(&self) -> Option<Guard<'_>> {
        match self.hooks.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    fn hooks_within(&self, limit: Duration) -> Option<Guard<'_>> {
        let start = Instant::now();
        loop {
            if let Some(guard) = self.try_hooks() {
                return Some(guard);
            }
            if start.elapsed() >= limit {
                return None;
            }
            thread::sleep(Duration::from_micros(250));
        }
    }

    /// Feed one event. The output is queued before the caller releases the lock,
    /// so it cannot be overtaken by output of a later configuration change.
    fn feed(&self, hooks: &mut Guard<'_>, event: InputEvent) -> Disposition {
        let (disposition, output) = hooks.on_input(event, self.now());
        self.shared.push(output);
        self.buttons.borrow_mut().record(event, disposition);
        disposition
    }

    /// Give `Hooks` everything that was waiting for the lock.
    pub fn drain(&self, hooks: &mut Guard<'_>) {
        loop {
            // Not `while let`: the borrow must end before `Hooks` runs.
            let next = self.pending.borrow_mut().pop_front();
            match next {
                Some(Pending::Input(event)) => {
                    self.feed(hooks, event);
                }
                Some(Pending::App(info)) => {
                    let output = hooks.on_active_app(info, self.now());
                    self.shared.push(output);
                }
                None => return,
            }
        }
    }

    fn queue(&self, pending: Pending) {
        self.pending.borrow_mut().push_back(pending);
        self.shared.signal();
    }

    /// A physical event from the mouse hook.
    fn on_input(&self, event: InputEvent) -> Disposition {
        let mut hooks = self.hooks_within(LOCK_WAIT);
        let route = self.buttons.borrow_mut().route(event, hooks.is_none());
        let disposition = match route {
            Route::Feed => match hooks.as_mut() {
                Some(hooks) => {
                    self.drain(hooks);
                    let missed = self.buttons.borrow_mut().missed_release(event);
                    if let Some(release) = missed {
                        self.feed(hooks, release);
                    }
                    self.feed(hooks, event)
                }
                None => Disposition::Pass,
            },
            Route::Defer => {
                self.queue(Pending::Input(event));
                Disposition::Consume
            }
            Route::Swallow => Disposition::Consume,
            Route::Pass => {
                // A press that passes unfed still shows that a release was lost.
                let missed = self.buttons.borrow_mut().missed_release(event);
                if let Some(release) = missed {
                    self.queue(Pending::Input(release));
                }
                Disposition::Pass
            }
        };
        drop(hooks);
        // Wake even without output: the deadline may have changed.
        self.shared.signal();
        disposition
    }

    /// Release every consumed button: the physical releases may not reach us.
    pub fn release_consumed(&self) {
        let releases = self.buttons.borrow_mut().release_all();
        for release in releases {
            self.queue(Pending::Input(release));
        }
    }

    /// The foreground window changed.
    pub fn on_focus(&self, window: HWND) {
        self.window.set(window);
        self.title_due.set(None);
        if app::is_higher_integrity(window) {
            self.release_consumed();
        }
        self.report(app::app_info(window), true);
        self.shared.send(Message::Retry);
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
            self.queue(Pending::App(info));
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
        // Our own output, sent by the injector thread, must not be remapped again.
        if !map::is_own_event(data.flags, data.dwExtraInfo)
            && let Some(event) = map::mouse_event(wparam as u32, data.mouseData)
        {
            // A panic must not cross the FFI boundary; on panic the event passes.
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
