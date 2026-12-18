//! Delivers [`OutputEvent`]s: `SendInput` for input, detached processes for `Spawn`.

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};

use mousecraft_core::OutputEvent;
use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{INPUT, SendInput};

use super::map;

/// Events to deliver, in order; `None` ends the injector thread.
pub(super) type Batch = Option<Vec<OutputEvent>>;

/// The thread that calls `SendInput`.
///
/// It must not be the hook thread: a thread blocked in `SendInput` cannot answer
/// the low-level hook, so while it injects, Windows would stall every other event
/// for the hook timeout and then deliver it without asking us (lost releases).
pub(super) struct InjectorThread {
    sender: Sender<Batch>,
    thread: Option<JoinHandle<()>>,
}

impl InjectorThread {
    pub fn start() -> std::io::Result<(Self, Sender<Batch>)> {
        let (sender, batches) = mpsc::channel::<Batch>();
        let thread = thread::Builder::new()
            .name("mousecraft-inject".into())
            .spawn(move || {
                let mut injector = Injector::default();
                while let Ok(Some(events)) = batches.recv() {
                    injector.inject(events);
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
        let _ = self.sender.send(None);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Injects output and remembers what it holds down, so that nothing stays stuck
/// when the backend stops.
#[derive(Default)]
struct Injector {
    /// Release events for everything currently held, in press order.
    held: Vec<OutputEvent>,
}

impl Injector {
    fn inject(&mut self, events: impl IntoIterator<Item = OutputEvent>) {
        let mut batch = Vec::new();
        for event in events {
            if let OutputEvent::Spawn { argv } = event {
                send(&mut batch);
                spawn(argv);
            } else if let Some(input) = map::input_for(&event) {
                track(&mut self.held, &event);
                batch.push(input);
            } else {
                log::debug!("no Windows equivalent for {event:?}");
            }
        }
        send(&mut batch);
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        let releases: Vec<_> = self.held.drain(..).rev().collect();
        self.inject(releases);
    }
}

/// Keep `held` (release events) up to date with `event`.
fn track(held: &mut Vec<OutputEvent>, event: &OutputEvent) {
    let (release, pressed) = match *event {
        OutputEvent::Button { button, pressed } => (
            OutputEvent::Button {
                button,
                pressed: false,
            },
            pressed,
        ),
        OutputEvent::Key { key, pressed } => (
            OutputEvent::Key {
                key,
                pressed: false,
            },
            pressed,
        ),
        _ => return,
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
}
