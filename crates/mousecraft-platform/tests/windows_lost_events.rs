//! Regression test: input arriving while the backend injects must still reach
//! `Hooks`. It failed when `SendInput` ran on the hook thread. Ignored by default
//! because it injects input into the desktop session.
#![cfg(windows)]

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use mousecraft_core::{
    AppInfo, Button, Disposition, InputEvent, OutputEvent, Timestamp, WheelAxis,
};
use mousecraft_platform::{Control, DeviceDescriptor, Hooks, run};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::XBUTTON1;

#[derive(Default)]
struct Fake {
    buttons: usize,
    echo: bool,
    stop_macros_calls: usize,
}

impl Hooks for Fake {
    fn on_input(&mut self, event: InputEvent, _: Timestamp) -> (Disposition, Vec<OutputEvent>) {
        let mut output = Vec::new();
        if matches!(event, InputEvent::ButtonDown(_) | InputEvent::ButtonUp(_)) {
            self.buttons += 1;
            if self.echo {
                output.push(OutputEvent::Wheel {
                    axis: WheelAxis::Vertical,
                    delta: 1,
                });
            }
        }
        (Disposition::Consume, output)
    }
    fn on_tick(&mut self, _: Timestamp) -> Vec<OutputEvent> {
        Vec::new()
    }
    fn next_deadline(&self) -> Option<Timestamp> {
        None
    }
    fn on_active_app(&mut self, _: AppInfo, _: Timestamp) -> Vec<OutputEvent> {
        Vec::new()
    }
    fn wants_device(&self, _: &DeviceDescriptor) -> bool {
        true
    }

    fn wants_keys(&self) -> bool {
        false
    }

    fn stop_macros(&mut self, _now: Timestamp) -> Vec<OutputEvent> {
        self.stop_macros_calls += 1;
        vec![OutputEvent::Button {
            button: Button::Left,
            pressed: false,
        }]
    }
}

fn send(flags: MOUSE_EVENT_FLAGS) {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                mouseData: u32::from(XBUTTON1),
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let sent = unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
    assert_eq!(sent, 1, "{}", std::io::Error::last_os_error());
}

#[test]
#[ignore = "injects input into the desktop session"]
fn no_events_are_lost() {
    let fake = Arc::new(Mutex::new(Fake::default()));
    let (ready, control) = mpsc::channel::<Arc<dyn Control>>();
    let hooks: Arc<Mutex<dyn Hooks>> = fake.clone();
    let backend =
        thread::spawn(move || run(hooks, Box::new(move |control| ready.send(control).unwrap())));
    let control = control.recv().unwrap();
    thread::sleep(Duration::from_secs(1));
    let mut received = Vec::new();
    for echo in [false, true] {
        {
            let mut fake = fake.lock().unwrap();
            fake.buttons = 0;
            fake.echo = echo;
        }
        // A skipped hook costs its whole timeout per event: stop early then.
        let start = Instant::now();
        for _ in 0..500 {
            assert!(start.elapsed() < Duration::from_secs(30), "the hook stalls");
            send(MOUSEEVENTF_XDOWN);
            send(MOUSEEVENTF_XUP);
            thread::sleep(Duration::from_millis(2));
        }
        thread::sleep(Duration::from_millis(500));
        let got = fake.lock().unwrap().buttons;
        println!("backend injecting: {echo}; received {got} of 1000");
        received.push(got);
    }
    assert_eq!(fake.lock().unwrap().stop_macros_calls, 0);
    control.shutdown();
    backend.join().unwrap().unwrap();
    assert_eq!(received, [1000, 1000]);
}
