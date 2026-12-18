//! Delivers [`OutputEvent`]s: `SendInput` for input, detached processes for `Spawn`.

use std::collections::HashMap;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};

use mousecraft_core::{Key, OutputEvent};
use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{INPUT, SendInput, VIRTUAL_KEY};
use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use super::health::Focus;
use super::output::{Injector, Message, Os, serve};
use super::{app, map};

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
            .spawn(move || serve(&messages, &mut Injector::new(Windows::default())))?;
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

#[derive(Default)]
struct Windows {
    /// Virtual key and scan code each key was last pressed with: the release must
    /// use the same ones even if the layout changed in between.
    keys: HashMap<Key, (VIRTUAL_KEY, u16)>,
}

impl Os for Windows {
    fn send(&mut self, events: &[OutputEvent]) -> usize {
        let mut batch = Vec::with_capacity(events.len());
        // The event each record came from.
        let mut origin = Vec::with_capacity(events.len());
        let mut layout = None;
        let swapped = map::buttons_swapped();
        for (index, event) in events.iter().enumerate() {
            let keys = &mut self.keys;
            let physical = match *event {
                OutputEvent::Button { button, pressed } => Some(OutputEvent::Button {
                    button: map::physical(button, swapped),
                    pressed,
                }),
                _ => None,
            };
            let input = map::input_for(physical.as_ref().unwrap_or(event), |key, pressed| {
                if !pressed && let Some(&codes) = keys.get(&key) {
                    return codes;
                }
                let layout = *layout.get_or_insert_with(map::foreground_layout);
                let codes = map::resolve_key(key, layout);
                keys.insert(key, codes);
                codes
            });
            match input {
                Some(input) => {
                    batch.push(input);
                    origin.push(index);
                }
                None => log::debug!("no Windows equivalent for {event:?}"),
            }
        }
        let sent = send(&batch);
        origin.get(sent).copied().unwrap_or(events.len())
    }

    fn is_down(&mut self, event: &OutputEvent) -> bool {
        match *event {
            OutputEvent::Button { button, .. } => map::button_is_down(button),
            OutputEvent::Key { key, .. } => self
                .keys
                .get(&key)
                .is_some_and(|codes| map::is_down(codes.0)),
            _ => false,
        }
    }

    fn blocked(&mut self) -> bool {
        // SAFETY: no arguments.
        app::focus(unsafe { GetForegroundWindow() }) != Focus::Reachable
    }

    fn spawn(&mut self, argv: Vec<String>) {
        spawn(argv);
    }
}

/// How many of `batch` went into the input stream.
fn send(batch: &[INPUT]) -> usize {
    if batch.is_empty() {
        return 0;
    }
    // SAFETY: `batch` holds `len` initialised INPUT records of the given size.
    let sent = unsafe {
        SendInput(
            batch.len() as u32,
            batch.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    } as usize;
    if sent != batch.len() {
        // Blocked: the secure desktop, or another thread's `BlockInput`.
        log::debug!(
            "SendInput delivered {sent} of {} events: {}",
            batch.len(),
            std::io::Error::last_os_error()
        );
    }
    sent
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
