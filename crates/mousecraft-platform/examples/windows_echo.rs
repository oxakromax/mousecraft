//! Try the Windows backend without the daemon: logs every mouse button and wheel
//! event and every foreground-window change.
//!
//! ```text
//! cargo run -p mousecraft-platform --example windows_echo
//! cargo run -p mousecraft-platform --example windows_echo -- --demo-scroll
//! ```
//!
//! With `--demo-scroll`, holding Back scrolls down and holding Forward scrolls up,
//! smoothly, at 240 events per second. Stop with Ctrl+C.

#[cfg(windows)]
mod echo {
    use std::sync::mpsc::{self, Sender};
    use std::sync::{Arc, Mutex};

    use mousecraft_core::{
        AppInfo, Button, Disposition, InputEvent, OutputEvent, Timestamp, WheelAxis,
    };
    use mousecraft_platform::{DeviceDescriptor, Hooks, PlatformError, run};

    const TICK_US: u64 = 1_000_000 / 240;
    /// Wheel units per tick: 16 notches per second.
    const DELTA: i32 = 8;

    struct Echo {
        /// Printing happens elsewhere: a paused console must not stall the hook.
        log: Sender<String>,
        demo: bool,
        /// The demo button held, its direction and the next tick.
        scroll: Option<(Button, i32, Timestamp)>,
    }

    fn wheel(delta: i32) -> Vec<OutputEvent> {
        vec![OutputEvent::Wheel {
            axis: WheelAxis::Vertical,
            delta,
        }]
    }

    impl Hooks for Echo {
        fn on_input(
            &mut self,
            event: InputEvent,
            now: Timestamp,
        ) -> (Disposition, Vec<OutputEvent>) {
            let _ = self.log.send(format!("{:>12} {event:?}", now.as_micros()));
            if !self.demo {
                return (Disposition::Pass, Vec::new());
            }
            match event {
                InputEvent::ButtonDown(button @ (Button::Back | Button::Forward)) => {
                    let delta = if button == Button::Back {
                        -DELTA
                    } else {
                        DELTA
                    };
                    self.scroll = Some((button, delta, now.plus_micros(TICK_US)));
                    (Disposition::Consume, wheel(delta))
                }
                InputEvent::ButtonUp(button @ (Button::Back | Button::Forward)) => {
                    if self.scroll.is_some_and(|(held, ..)| held == button) {
                        self.scroll = None;
                    }
                    (Disposition::Consume, Vec::new())
                }
                _ => (Disposition::Pass, Vec::new()),
            }
        }

        fn on_tick(&mut self, now: Timestamp) -> Vec<OutputEvent> {
            match &mut self.scroll {
                Some((_, delta, next)) if now >= *next => {
                    // Keep the cadence, but do not burst after a stall.
                    *next = next.plus_micros(TICK_US).max(now);
                    wheel(*delta)
                }
                _ => Vec::new(),
            }
        }

        fn next_deadline(&self) -> Option<Timestamp> {
            self.scroll.map(|(.., next)| next)
        }

        fn on_active_app(&mut self, app: AppInfo, now: Timestamp) -> Vec<OutputEvent> {
            let _ = self.log.send(format!("{:>12} {app:?}", now.as_micros()));
            Vec::new()
        }

        fn wants_device(&self, _: &DeviceDescriptor) -> bool {
            true
        }

        fn wants_keys(&self) -> bool {
            false
        }

        fn stop_macros(&mut self, _now: Timestamp) -> Vec<OutputEvent> {
            Vec::new()
        }
    }

    pub fn main() -> Result<(), PlatformError> {
        let demo = std::env::args().any(|arg| arg == "--demo-scroll");
        let (log, lines) = mpsc::channel::<String>();
        std::thread::spawn(move || lines.iter().for_each(|line| println!("{line}")));
        let hooks = Arc::new(Mutex::new(Echo {
            log,
            demo,
            scroll: None,
        }));
        run(
            hooks,
            Box::new(move |control| {
                println!("running (demo scroll: {demo}); Ctrl+C to stop");
                println!("{:?}", control.status());
            }),
        )
    }
}

#[cfg(windows)]
fn main() -> Result<(), mousecraft_platform::PlatformError> {
    echo::main()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("this example only runs on Windows");
}
