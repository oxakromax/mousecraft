//! Delivers [`OutputEvent`]s: `SendInput` for input, detached processes for `Spawn`.

use std::collections::HashMap;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mousecraft_core::{Key, OutputEvent};
use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, SendInput, VIRTUAL_KEY,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use super::{app, map};

/// Scroll queued longer ago than this is dropped, so a backlog cannot overshoot.
const MAX_WHEEL_AGE: Duration = Duration::from_millis(100);

/// What the injector thread is asked to do.
pub(super) enum Message {
    /// Deliver these events, queued at this time.
    Events(Instant, Vec<OutputEvent>),
    /// Send again the releases that did not take effect.
    Retry,
    Stop,
}

/// The thread that calls `SendInput`.
///
/// It must not be the hook thread: a thread blocked in `SendInput` cannot answer
/// the low-level hook, so while it injects, Windows would stall every other event
/// for the hook timeout and then deliver it without asking us (lost releases).
pub(super) struct InjectorThread {
    sender: Sender<Message>,
    thread: Option<JoinHandle<()>>,
}

impl InjectorThread {
    pub fn start() -> std::io::Result<(Self, Sender<Message>)> {
        let (sender, messages) = mpsc::channel::<Message>();
        let thread = thread::Builder::new()
            .name("mousecraft-inject".into())
            .spawn(move || {
                let mut injector = Injector::default();
                while let Ok(first) = messages.recv() {
                    // Take everything that is waiting and send it as one batch.
                    let mut queued = Vec::new();
                    let (mut retry, mut stop) = (false, false);
                    for message in std::iter::once(first).chain(messages.try_iter()) {
                        match message {
                            Message::Events(at, events) => queued.push((at, events)),
                            Message::Retry => retry = true,
                            Message::Stop => stop = true,
                        }
                    }
                    if retry {
                        injector.retry();
                    }
                    injector.inject(coalesce(queued, Instant::now()));
                    if stop {
                        break;
                    }
                }
            })?;
        let handle = Self {
            sender: sender.clone(),
            thread: Some(thread),
        };
        Ok((handle, sender))
    }
}

/// Delivers what is queued, releases what is held and stops. Drop this only after
/// the hooks are removed: nothing would answer them while this waits.
impl Drop for InjectorThread {
    fn drop(&mut self) {
        let _ = self.sender.send(Message::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Join queued batches: adjacent scrolls on one axis become one event, and scroll
/// older than [`MAX_WHEEL_AGE`] is dropped. Everything else is kept, in order.
fn coalesce(queued: Vec<(Instant, Vec<OutputEvent>)>, now: Instant) -> Vec<OutputEvent> {
    let mut output: Vec<OutputEvent> = Vec::new();
    for (at, events) in queued {
        let stale = now.saturating_duration_since(at) > MAX_WHEEL_AGE;
        for event in events {
            let OutputEvent::Wheel { axis, delta } = event else {
                output.push(event);
                continue;
            };
            if stale {
                continue;
            }
            match output.last_mut() {
                Some(OutputEvent::Wheel {
                    axis: previous,
                    delta: total,
                }) if *previous == axis => {
                    *total = total.saturating_add(delta);
                    if *total == 0 {
                        output.pop();
                    }
                }
                _ => output.push(event),
            }
        }
    }
    output
}

/// Injects output and remembers what it holds down, so that nothing stays stuck
/// when the backend stops.
#[derive(Default)]
struct Injector {
    /// Release events for everything currently held, in press order.
    held: Vec<OutputEvent>,
    /// Releases that may not have taken effect (UIPI, secure desktop).
    pending: Vec<OutputEvent>,
    /// Virtual key and scan code each key was last pressed with: the release must
    /// use the same ones even if the layout changed in between.
    keys: HashMap<Key, (VIRTUAL_KEY, u16)>,
}

impl Injector {
    fn inject(&mut self, events: impl IntoIterator<Item = OutputEvent>) {
        let mut batch = Vec::new();
        let mut releases = Vec::new();
        let mut layout = None;
        for event in events {
            if let OutputEvent::Spawn { argv } = event {
                self.flush(&mut batch, &mut releases);
                spawn(argv);
                continue;
            }
            let keys = &mut self.keys;
            let input = map::input_for(&event, |key, pressed| {
                if !pressed && let Some(&codes) = keys.get(&key) {
                    return codes;
                }
                let layout = *layout.get_or_insert_with(map::foreground_layout);
                let codes = map::resolve_key(key, layout);
                keys.insert(key, codes);
                codes
            });
            let Some(input) = input else {
                log::debug!("no Windows equivalent for {event:?}");
                continue;
            };
            track(&mut self.held, &event);
            match release_of(&event) {
                Some((release, false)) => releases.push(release),
                // Pressed again: an older release must not undo it.
                Some((release, true)) => {
                    self.pending.retain(|other| *other != release);
                    releases.retain(|other| *other != release);
                }
                None => {}
            }
            batch.push(input);
        }
        self.flush(&mut batch, &mut releases);
    }

    /// Send `batch`, then remember the `releases` in it that did not take effect.
    fn flush(&mut self, batch: &mut Vec<INPUT>, releases: &mut Vec<OutputEvent>) {
        send(batch);
        if releases.is_empty() {
            return;
        }
        // UIPI failures are not reported by `SendInput`, and `GetAsyncKeyState`
        // reads 0 while a higher-integrity window has the focus.
        let blocked = foreground_blocked();
        for release in releases.drain(..) {
            if (blocked || self.is_down(&release)) && !self.pending.contains(&release) {
                self.pending.push(release);
            }
        }
    }

    fn retry(&mut self) {
        if self.pending.is_empty() || foreground_blocked() {
            return;
        }
        let mut releases = std::mem::take(&mut self.pending);
        // What has been released since needs no second release.
        releases.retain(|release| self.is_down(release));
        self.inject(releases);
    }

    fn is_down(&self, event: &OutputEvent) -> bool {
        let vk = match *event {
            OutputEvent::Button { button, .. } => map::button_vk(button),
            OutputEvent::Key { key, .. } => self.keys.get(&key).map(|codes| codes.0),
            _ => None,
        };
        // SAFETY: no pointers. The high bit, the sign, says the key is down.
        vk.is_some_and(|vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0)
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.retry();
        let releases: Vec<_> = self.held.drain(..).rev().collect();
        self.inject(releases);
    }
}

fn foreground_blocked() -> bool {
    // SAFETY: no arguments.
    app::is_higher_integrity(unsafe { GetForegroundWindow() })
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

/// Keep `held` (release events) up to date with `event`.
fn track(held: &mut Vec<OutputEvent>, event: &OutputEvent) {
    let Some((release, pressed)) = release_of(event) else {
        return;
    };
    held.retain(|other| *other != release);
    if pressed {
        held.push(release);
    }
}

fn send(batch: &mut Vec<INPUT>) {
    if batch.is_empty() {
        return;
    }
    // SAFETY: `batch` holds `len` initialised INPUT records of the given size.
    let sent = unsafe {
        SendInput(
            batch.len() as u32,
            batch.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    if sent as usize != batch.len() {
        // Typically an elevated window has the focus (UIPI).
        log::debug!(
            "SendInput delivered {sent} of {} events: {}",
            batch.len(),
            std::io::Error::last_os_error()
        );
    }
    batch.clear();
}

/// Start `argv` without a shell or a console window. Runs on its own thread because
/// process creation can take long enough to make the mouse hook time out.
fn spawn(argv: Vec<String>) {
    std::thread::spawn(move || {
        let Some((program, args)) = argv.split_first() else {
            return;
        };
        let started = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // A hidden console (rather than none) keeps grandchildren windowless.
            .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
            .spawn();
        if let Err(error) = started {
            log::warn!("cannot start {program}: {error}");
        }
    });
}

#[cfg(test)]
mod tests {
    use mousecraft_core::{Button, Key, WheelAxis};

    use super::*;

    fn key(key: Key, pressed: bool) -> OutputEvent {
        OutputEvent::Key { key, pressed }
    }

    #[test]
    fn tracks_what_is_held() {
        let mut held = Vec::new();
        let button = |pressed| OutputEvent::Button {
            button: Button::Left,
            pressed,
        };
        for event in [
            key(Key::Ctrl, true),
            button(true),
            key(Key::Ctrl, true),
            key(Key::A, true),
            key(Key::A, false),
            OutputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: 120,
            },
        ] {
            track(&mut held, &event);
        }
        assert_eq!(held, [button(false), key(Key::Ctrl, false)]);
        track(&mut held, &button(false));
        track(&mut held, &key(Key::Ctrl, false));
        assert!(held.is_empty());
    }

    #[test]
    fn coalesces_scroll_and_drops_the_stale_part() {
        let wheel = |axis, delta| OutputEvent::Wheel { axis, delta };
        let (v, h) = (WheelAxis::Vertical, WheelAxis::Horizontal);
        let start = Instant::now();
        let now = start + Duration::from_millis(500);
        let queued = vec![
            (start, vec![wheel(v, 99), key(Key::A, true)]),
            (now, vec![wheel(v, 1), wheel(v, 2), wheel(h, 3)]),
            (now, vec![wheel(h, -3), key(Key::A, false), wheel(v, 4)]),
        ];
        assert_eq!(
            coalesce(queued, now),
            [
                key(Key::A, true),
                wheel(v, 3),
                key(Key::A, false),
                wheel(v, 4)
            ]
        );
    }
}
