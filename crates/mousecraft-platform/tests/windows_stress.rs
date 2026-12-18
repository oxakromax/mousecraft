//! Temporary diagnostic: does the hook lose events while the backend injects?
#![cfg(windows)]

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use mousecraft_core::{AppInfo, Disposition, InputEvent, OutputEvent, Timestamp, WheelAxis};
use mousecraft_platform::{Control, DeviceDescriptor, Hooks, run};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::XBUTTON1;

#[derive(Default)]
struct Fake {
    buttons: usize,
    echo: bool,
    slowest_call: Duration,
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
    let start = Instant::now();
    unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
    let took = start.elapsed();
    if took > Duration::from_millis(50) {
        println!("slow SendInput: {took:?}");
    }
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
    let mut lost = Vec::new();
    for echo in [false, true] {
        {
            let mut fake = fake.lock().unwrap();
            fake.buttons = 0;
            fake.echo = echo;
        }
        for _ in 0..500 {
            send(MOUSEEVENTF_XDOWN);
            send(MOUSEEVENTF_XUP);
            thread::sleep(Duration::from_millis(2));
        }
        thread::sleep(Duration::from_millis(500));
        let got = fake.lock().unwrap().buttons;
        println!("backend injecting: {echo}; received {got} of 1000");
        lost.push(1000 - got);
    }
    let _ = fake.lock().unwrap().slowest_call;
    control.shutdown();
    backend.join().unwrap().unwrap();
    assert_eq!(lost, [0, 0]);
}
