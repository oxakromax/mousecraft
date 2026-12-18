//! Drives the real backend (hook, SendInput, timer) with fake `Hooks`. It injects
//! mouse input into the desktop session, so it is ignored by default; CI runs it.
//!
//! ```text
//! cargo test -p mousecraft-platform --test windows_backend -- --ignored
//! ```
#![cfg(windows)]

use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use mousecraft_core::{
    AppInfo, Button, Disposition, InputEvent, OutputEvent, Timestamp, WheelAxis,
};
use mousecraft_platform::windows::MOUSECRAFT_SIGNATURE;
use mousecraft_platform::{Control, DeviceDescriptor, Hooks, run};
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const TICK_US: u64 = 1_000_000 / 240;

#[derive(Default)]
struct Fake {
    inputs: Vec<InputEvent>,
    input_thread: Option<ThreadId>,
    next: Option<Timestamp>,
    ticks: Vec<(Timestamp, ThreadId)>,
}

impl Hooks for Fake {
    fn on_input(&mut self, event: InputEvent, now: Timestamp) -> (Disposition, Vec<OutputEvent>) {
        self.inputs.push(event);
        self.input_thread = Some(thread::current().id());
        let mut output = Vec::new();
        match event {
            InputEvent::ButtonDown(Button::Back) => {
                // Must not come back through `on_input`.
                output.push(OutputEvent::Wheel {
                    axis: WheelAxis::Vertical,
                    delta: 7,
                });
            }
            InputEvent::ButtonDown(Button::Forward) => self.next = Some(now),
            InputEvent::ButtonUp(Button::Forward) => self.next = None,
            _ => {}
        }
        (Disposition::Consume, output)
    }

    fn on_tick(&mut self, now: Timestamp) -> Vec<OutputEvent> {
        self.ticks.push((now, thread::current().id()));
        self.next = self.next.map(|next| next.plus_micros(TICK_US).max(now));
        Vec::new()
    }

    fn next_deadline(&self) -> Option<Timestamp> {
        self.next
    }

    fn on_active_app(&mut self, _: AppInfo, _: Timestamp) -> Vec<OutputEvent> {
        Vec::new()
    }

    fn wants_device(&self, _: &DeviceDescriptor) -> bool {
        true
    }
}

/// What a hook placed in front of the backend sees: (message, high word, ours).
static SEEN: Mutex<Vec<(u32, i16, bool)>> = Mutex::new(Vec::new());

unsafe extern "system" fn observe(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 && wparam as u32 != WM_MOUSEMOVE {
            let data = &*(lparam as *const MSLLHOOKSTRUCT);
            SEEN.lock().unwrap().push((
                wparam as u32,
                (data.mouseData >> 16) as i16,
                data.dwExtraInfo == MOUSECRAFT_SIGNATURE,
            ));
        }
        CallNextHookEx(null_mut(), code, wparam, lparam)
    }
}

fn start_observer() {
    let (ready, installed) = mpsc::channel();
    thread::spawn(move || unsafe {
        let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(observe), GetModuleHandleW(null()), 0);
        ready.send(!hook.is_null()).unwrap();
        let mut message = MSG::default();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {}
    });
    assert!(
        installed.recv().unwrap(),
        "cannot install the observer hook"
    );
}

/// Input from "somebody else": injected, but without our signature.
fn send(flags: MOUSE_EVENT_FLAGS, data: i32) {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                mouseData: data as u32,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let sent = unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
    assert_eq!(sent, 1, "{}", std::io::Error::last_os_error());
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "timed out: {what}; observer saw {:?}",
            SEEN.lock().unwrap()
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "injects input into the desktop session"]
fn hook_inject_timer_and_shutdown() {
    let fake = Arc::new(Mutex::new(Fake::default()));
    let (ready, control) = mpsc::channel::<Arc<dyn Control>>();
    let hooks: Arc<Mutex<dyn Hooks>> = fake.clone();
    let backend =
        thread::spawn(move || run(hooks, Box::new(move |control| ready.send(control).unwrap())));
    let control = control.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(control.status().app_detection);
    // The hook is installed after `on_ready`, and Windows may skip it while the
    // process is still cold: probe until it answers, then start from a clean slate.
    wait_for("the hook to answer", || {
        send(MOUSEEVENTF_WHEEL, 1);
        thread::sleep(Duration::from_millis(50));
        !fake.lock().unwrap().inputs.is_empty()
    });
    thread::sleep(Duration::from_millis(200));
    fake.lock().unwrap().inputs.clear();
    // Installed last, so it runs first and sees what the backend consumes.
    start_observer();

    send(MOUSEEVENTF_XDOWN, i32::from(XBUTTON1));
    send(MOUSEEVENTF_XUP, i32::from(XBUTTON1));
    send(MOUSEEVENTF_WHEEL, -40);
    send(MOUSEEVENTF_HWHEEL, 30);
    // No assertion here: the comparison below shows what did arrive.
    let start = Instant::now();
    while fake.lock().unwrap().inputs.len() < 4 && start.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(5));
    }

    control.inject(vec![OutputEvent::Wheel {
        axis: WheelAxis::Horizontal,
        delta: -9,
    }]);
    wait_for("own output", || {
        SEEN.lock().unwrap().iter().filter(|seen| seen.2).count() >= 2
    });
    let own: Vec<_> = SEEN
        .lock()
        .unwrap()
        .iter()
        .filter(|seen| seen.2)
        .copied()
        .collect();
    assert_eq!(own, [(WM_MOUSEWHEEL, 7, true), (WM_MOUSEHWHEEL, -9, true)]);
    assert_eq!(
        fake.lock().unwrap().inputs,
        [
            InputEvent::ButtonDown(Button::Back),
            InputEvent::ButtonUp(Button::Back),
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: -40
            },
            InputEvent::Wheel {
                axis: WheelAxis::Horizontal,
                delta: 30
            },
        ]
    );

    // Ticks at 240 Hz, on the hook thread.
    send(MOUSEEVENTF_XDOWN, i32::from(XBUTTON2));
    thread::sleep(Duration::from_millis(500));
    send(MOUSEEVENTF_XUP, i32::from(XBUTTON2));
    wait_for("release", || fake.lock().unwrap().inputs.len() >= 6);
    let count = {
        let fake = fake.lock().unwrap();
        let hook_thread = fake.input_thread.unwrap();
        assert!(fake.ticks.iter().all(|tick| tick.1 == hook_thread));
        let mut intervals: Vec<u64> = fake
            .ticks
            .windows(2)
            .map(|pair| pair[1].0.as_micros() - pair[0].0.as_micros())
            .collect();
        intervals.sort_unstable();
        let median = intervals[intervals.len() / 2];
        println!("ticks: {}, median interval: {median} us", fake.ticks.len());
        assert!((3_000..=6_000).contains(&median), "median {median} us");
        assert!(fake.ticks.len() >= 90, "{} ticks", fake.ticks.len());
        fake.ticks.len()
    };

    // A deadline set from outside is picked up after `wake`.
    {
        let mut fake = fake.lock().unwrap();
        fake.next = Some(Timestamp(0));
    }
    control.wake();
    wait_for("wake", || fake.lock().unwrap().ticks.len() > count);

    // Whatever injected output still holds down is released on shutdown, including
    // output queued right before it.
    SEEN.lock().unwrap().clear();
    control.inject(vec![OutputEvent::Button {
        button: Button::Middle,
        pressed: true,
    }]);
    control.shutdown();
    wait_for("run returns", || backend.is_finished());
    backend.join().unwrap().unwrap();
    wait_for("release on shutdown", || SEEN.lock().unwrap().len() >= 2);
    assert_eq!(
        *SEEN.lock().unwrap(),
        [(WM_MBUTTONDOWN, 0, true), (WM_MBUTTONUP, 0, true)]
    );
}
