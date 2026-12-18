//! What the injector thread does with queued output: batching, scroll limits,
//! and releases that did not take effect. Pure, over [`Os`].

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use mousecraft_core::{OutputEvent, WheelAxis};

/// How often releases that did not take effect are tried again.
pub(super) const RETRY_EVERY: Duration = Duration::from_millis(100);
/// Scroll units per axis that one batch may carry, unless a single event is
/// larger: ten notches, about 100 ms of very fast scrolling.
pub(super) const MAX_WHEEL_PER_BATCH: u64 = 1_200;
/// `WM_MOUSEWHEEL` carries a signed 16-bit delta.
const MAX_WHEEL_PER_EVENT: u64 = 32_760;

/// What the injector needs from the system.
pub(super) trait Os {
    /// Deliver `events` (no `Spawn`); returns how many, from the start, went out.
    fn send(&mut self, events: &[OutputEvent]) -> usize;
    /// Whether the system holds the button or key of `event` down.
    fn is_down(&mut self, event: &OutputEvent) -> bool;
    /// Whether the focused window is out of reach (UIPI, no window).
    fn blocked(&mut self) -> bool;
    fn spawn(&mut self, argv: Vec<String>);
}

/// What the injector thread is asked to do.
pub(super) enum Message {
    Events(Vec<OutputEvent>),
    /// Send again the releases that did not take effect.
    Retry,
    Stop,
}

/// Handle messages until [`Message::Stop`], sending everything that is waiting as
/// one batch and retrying pending releases on a timer.
pub(super) fn serve<O: Os>(messages: &Receiver<Message>, injector: &mut Injector<O>) {
    loop {
        let first = if injector.has_pending() {
            match messages.recv_timeout(RETRY_EVERY) {
                Ok(message) => message,
                Err(RecvTimeoutError::Timeout) => Message::Retry,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match messages.recv() {
                Ok(message) => message,
                Err(_) => return,
            }
        };
        let mut queued = Vec::new();
        let (mut retry, mut stop) = (false, false);
        for message in std::iter::once(first).chain(messages.try_iter()) {
            match message {
                Message::Events(events) => queued.extend(events),
                Message::Retry => retry = true,
                Message::Stop => stop = true,
            }
        }
        if retry {
            injector.retry();
        }
        injector.inject(coalesce(queued));
        if stop {
            return;
        }
    }
}

fn axis_index(axis: WheelAxis) -> usize {
    match axis {
        WheelAxis::Vertical => 0,
        WheelAxis::Horizontal => 1,
    }
}

/// Merge adjacent scrolls on one axis, cap the scroll of the batch (a backlog, such
/// as the engine catching up after a stall, must not overshoot) and keep each event
/// within the range of the message. Everything else is kept, in order.
pub(super) fn coalesce(events: Vec<OutputEvent>) -> Vec<OutputEvent> {
    let mut budget = [MAX_WHEEL_PER_BATCH; 2];
    for event in &events {
        if let OutputEvent::Wheel { axis, delta } = *event {
            let budget = &mut budget[axis_index(axis)];
            *budget = (*budget).max(u64::from(delta.unsigned_abs()));
        }
    }
    let mut output = Vec::new();
    let mut run: Option<(WheelAxis, i64)> = None;
    let mut flush = |run: &mut Option<(WheelAxis, i64)>, output: &mut Vec<OutputEvent>| {
        let Some((axis, total)) = run.take() else {
            return;
        };
        let budget = &mut budget[axis_index(axis)];
        let mut left = total.unsigned_abs().min(*budget);
        *budget -= left;
        while left > 0 {
            let step = left.min(MAX_WHEEL_PER_EVENT);
            left -= step;
            let delta = step as i32 * if total < 0 { -1 } else { 1 };
            output.push(OutputEvent::Wheel { axis, delta });
        }
    };
    for event in events {
        let OutputEvent::Wheel { axis, delta } = event else {
            flush(&mut run, &mut output);
            output.push(event);
            continue;
        };
        match &mut run {
            Some((previous, total)) if *previous == axis => *total += i64::from(delta),
            _ => {
                flush(&mut run, &mut output);
                run = Some((axis, i64::from(delta)));
            }
        }
    }
    flush(&mut run, &mut output);
    output
}

/// For a button or key event: its release, and whether the event is a press.
fn release_of(event: &OutputEvent) -> Option<(OutputEvent, bool)> {
    match *event {
        OutputEvent::Button { button, pressed } => Some((
            OutputEvent::Button {
                button,
                pressed: false,
            },
            pressed,
        )),
        OutputEvent::Key { key, pressed } => Some((
            OutputEvent::Key {
                key,
                pressed: false,
            },
            pressed,
        )),
        _ => None,
    }
}

/// A release that may not have taken effect.
struct Owed {
    release: OutputEvent,
    /// It never went out; otherwise it did, and may have been discarded.
    unsent: bool,
}

/// Injects output and remembers what it holds down, so that nothing stays stuck.
///
/// A retried release can lift a key the user is holding physically: telling the two
/// apart would take a keyboard hook.
pub(super) struct Injector<O: Os> {
    pub os: O,
    /// Release events for everything currently held, in press order.
    held: Vec<OutputEvent>,
    owed: Vec<Owed>,
}

impl<O: Os> Injector<O> {
    pub fn new(os: O) -> Self {
        Self {
            os,
            held: Vec::new(),
            owed: Vec::new(),
        }
    }

    pub fn has_pending(&self) -> bool {
        !self.owed.is_empty()
    }

    pub fn inject(&mut self, events: impl IntoIterator<Item = OutputEvent>) {
        let mut batch = Vec::new();
        for event in events {
            if let OutputEvent::Spawn { argv } = event {
                self.flush(&mut batch);
                self.os.spawn(argv);
                continue;
            }
            if let Some((release, pressed)) = release_of(&event) {
                self.held.retain(|other| *other != release);
                if pressed {
                    // Pressed again: an older release must not undo it.
                    self.owed.retain(|owed| owed.release != release);
                    self.held.push(release);
                }
            }
            batch.push(event);
        }
        self.flush(&mut batch);
    }

    /// Send `batch`, then remember the releases in it that did not take effect.
    fn flush(&mut self, batch: &mut Vec<OutputEvent>) {
        if batch.is_empty() {
            return;
        }
        let sent = self.os.send(batch);
        let mut releases: Vec<(usize, OutputEvent)> = Vec::new();
        for (index, event) in batch.drain(..).enumerate() {
            if let Some((release, pressed)) = release_of(&event) {
                releases.retain(|(_, other)| *other != release);
                if !pressed {
                    releases.push((index, release));
                }
            }
        }
        if releases.is_empty() {
            return;
        }
        // UIPI failures are not reported by `SendInput`, and `GetAsyncKeyState`
        // reads 0 while a higher-integrity window has the focus.
        let blocked = self.os.blocked();
        for (index, release) in releases {
            let unsent = index >= sent;
            if unsent || blocked || self.os.is_down(&release) {
                self.owed.retain(|owed| owed.release != release);
                self.owed.push(Owed { release, unsent });
            }
        }
    }

    pub fn retry(&mut self) {
        if self.owed.is_empty() || self.os.blocked() {
            return;
        }
        let owed = std::mem::take(&mut self.owed);
        let mut releases = Vec::new();
        for Owed { release, unsent } in owed {
            // One that went out and no longer reads as down took effect. One that
            // never went out is sent regardless: the reading is 0 on a desktop
            // that is not ours.
            if unsent || self.os.is_down(&release) {
                releases.push(release);
            }
        }
        self.inject(releases);
    }
}

impl<O: Os> Drop for Injector<O> {
    fn drop(&mut self) {
        self.retry();
        let releases: Vec<_> = self.held.drain(..).rev().collect();
        self.inject(releases);
    }
}
