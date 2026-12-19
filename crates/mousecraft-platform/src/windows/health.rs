//! Keeping the mouse hook and the session notifications alive, and what a focus
//! change means. Pure, over [`Recovery`].

use std::time::{Duration, Instant};

/// A pause this long on the hook thread means Windows may have dropped the hook
/// (its timeout is at most one second, 300 ms by default).
pub(super) const STALL: Duration = Duration::from_millis(200);
/// How often the cursor is compared with the calls the hook received.
pub(super) const SAMPLE_EVERY: Duration = Duration::from_secs(1);
/// How often a hook that looked dead may be reinstalled.
pub(super) const DEAD_REINSTALL_EVERY: Duration = Duration::from_secs(5);
/// How soon a failed installation or registration is tried again.
pub(super) const RETRY_AFTER: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fault {
    Hook,
    Keyboard,
    Session,
}

pub(super) trait Recovery {
    /// Install the mouse hook, replacing the current one.
    fn install_hook(&mut self) -> bool;
    /// Install the keyboard hook, replacing the current one.
    fn install_keyboard_hook(&mut self) -> bool;
    /// Remove the keyboard hook, if installed.
    fn remove_keyboard_hook(&mut self);
    /// Release the consumed buttons on the engine's behalf.
    fn release_buttons(&mut self);
    fn register_session(&mut self) -> bool;
    /// Report or withdraw a status warning.
    fn warn(&mut self, fault: Fault, active: bool);
}

/// What is known about input at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Sample {
    /// `GetLastInputInfo`.
    pub input_tick: u32,
    pub cursor: (i32, i32),
    /// Calls the mouse hook has received so far.
    pub callbacks: u64,
}

pub(super) struct Health {
    stalled: bool,
    hook_retry: Option<Instant>,
    keyboard_wanted: bool,
    keyboard_installed: bool,
    keyboard_retry: Option<Instant>,
    session_retry: Option<Instant>,
    sample: Option<Sample>,
    next_sample: Instant,
    dead_reinstall: Option<Instant>,
}

impl Health {
    /// The hook is installed; the session is still to be registered.
    pub fn new(now: Instant) -> Self {
        Self {
            stalled: false,
            hook_retry: None,
            keyboard_wanted: false,
            keyboard_installed: false,
            keyboard_retry: None,
            session_retry: Some(now),
            sample: None,
            next_sample: now,
            dead_reinstall: None,
        }
    }

    /// Whether the keyboard hook was wanted at the last sync.
    pub fn keyboard_wanted(&self) -> bool {
        self.keyboard_wanted
    }

    /// Install or remove the keyboard hook to match `wanted`. Failures are retried
    /// after [`RETRY_AFTER`] and reported.
    pub fn sync_keyboard(&mut self, now: Instant, wanted: bool, os: &mut impl Recovery) {
        self.keyboard_wanted = wanted;
        if !wanted {
            if self.keyboard_installed {
                os.remove_keyboard_hook();
                self.keyboard_installed = false;
            }
            self.keyboard_retry = None;
            os.warn(Fault::Keyboard, false);
            return;
        }
        if self.keyboard_installed {
            return;
        }
        if self.keyboard_retry.is_some_and(|due| now < due) {
            return;
        }
        self.install_keyboard(now, os);
    }

    fn install_keyboard(&mut self, now: Instant, os: &mut impl Recovery) {
        let installed = os.install_keyboard_hook();
        if installed {
            self.keyboard_installed = true;
        }
        self.keyboard_retry = (!installed).then(|| now + RETRY_AFTER);
        os.warn(Fault::Keyboard, !installed);
    }

    pub fn stall(&mut self) {
        self.stalled = true;
    }

    pub fn sample_due(&self, now: Instant) -> bool {
        now >= self.next_sample
    }

    /// The cursor moved and there was input, yet the hook was not called since the
    /// last sample: it was probably removed. Reinstalling a live hook is harmless,
    /// so buttons are not released (an elevated window looks the same).
    ///
    /// `sample` is `None` when it cannot be read, as on the lock screen; the next one
    /// is due a period later all the same.
    pub fn observe(&mut self, now: Instant, sample: Option<Sample>, os: &mut impl Recovery) {
        self.next_sample = now + SAMPLE_EVERY;
        let previous = std::mem::replace(&mut self.sample, sample);
        let dead = previous.zip(sample).is_some_and(|(previous, sample)| {
            sample.callbacks == previous.callbacks
                && sample.cursor != previous.cursor
                && sample.input_tick != previous.input_tick
        });
        let allowed = self
            .dead_reinstall
            .is_none_or(|last| now.saturating_duration_since(last) >= DEAD_REINSTALL_EVERY);
        if dead && allowed {
            self.dead_reinstall = Some(now);
            self.reinstall(now, os);
        }
    }

    /// Recover from a stall and retry what failed.
    pub fn run(&mut self, now: Instant, os: &mut impl Recovery) {
        if std::mem::take(&mut self.stalled) {
            self.reinstall(now, os);
            os.release_buttons();
        } else if self.hook_retry.is_some_and(|due| now >= due) {
            self.reinstall(now, os);
        }
        if self.keyboard_wanted && self.keyboard_retry.is_some_and(|due| now >= due) {
            self.install_keyboard(now, os);
        }
        if self.session_retry.is_some_and(|due| now >= due) {
            let registered = os.register_session();
            self.session_retry = (!registered).then(|| now + RETRY_AFTER);
            os.warn(Fault::Session, !registered);
        }
    }

    fn reinstall(&mut self, now: Instant, os: &mut impl Recovery) {
        let installed = os.install_hook();
        self.hook_retry = (!installed).then(|| now + RETRY_AFTER);
        os.warn(Fault::Hook, !installed);
        if self.keyboard_installed {
            self.install_keyboard(now, os);
        }
    }

    /// How long the hook thread may sleep.
    pub fn idle(&self, now: Instant) -> Duration {
        [
            self.hook_retry,
            self.keyboard_retry.filter(|_| self.keyboard_wanted),
            self.session_retry,
            Some(self.next_sample),
        ]
        .into_iter()
        .flatten()
        .min()
        .map_or(SAMPLE_EVERY, |due| due.saturating_duration_since(now))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Focus {
    /// No window: it was destroyed, or there is none.
    Gone,
    Reachable,
    /// We neither see its input nor can inject into it (UIPI).
    Higher,
}

/// What a window of process `pid` is to us, given both integrity levels. A level
/// that cannot be read counts as higher.
pub(super) fn focus(pid: u32, target: Option<u32>, own: Option<u32>) -> Focus {
    match (pid, target, own) {
        (0, ..) => Focus::Gone,
        (_, None, _) => Focus::Higher,
        (_, Some(target), Some(own)) if target > own => Focus::Higher,
        _ => Focus::Reachable,
    }
}
