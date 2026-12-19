//! Manual testing helper: print every button/wheel event and focus change the backend sees
//! for a device whose name contains the given substring, and pass everything through.
//!
//! Usage: `cargo run -p mousecraft-platform --example linux_echo -- "<device name substring>"`

use std::sync::{Arc, Mutex};

use mousecraft_core::{AppInfo, Disposition, InputEvent, OutputEvent, Timestamp};
use mousecraft_platform::{DeviceDescriptor, Hooks};

struct EchoHooks {
    filter: String,
}

impl Hooks for EchoHooks {
    fn on_input(&mut self, event: InputEvent, now: Timestamp) -> (Disposition, Vec<OutputEvent>) {
        println!("input t={}: {event:?}", now.as_micros());
        (Disposition::Pass, Vec::new())
    }

    fn on_tick(&mut self, _now: Timestamp) -> Vec<OutputEvent> {
        Vec::new()
    }

    fn next_deadline(&self) -> Option<Timestamp> {
        None
    }

    fn on_active_app(&mut self, app: AppInfo, now: Timestamp) -> Vec<OutputEvent> {
        println!("active app t={}: {app:?}", now.as_micros());
        Vec::new()
    }

    fn wants_device(&self, device: &DeviceDescriptor) -> bool {
        device.name.contains(&self.filter)
    }

    fn wants_keys(&self) -> bool {
        false
    }

    fn stop_macros(&mut self, _now: Timestamp) -> Vec<OutputEvent> {
        Vec::new()
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let filter = std::env::args().nth(1).unwrap_or_else(|| {
        eprintln!("usage: linux_echo <device name substring>");
        std::process::exit(2);
    });

    let hooks = Arc::new(Mutex::new(EchoHooks {
        filter: filter.clone(),
    }));

    mousecraft_platform::run(
        hooks,
        Box::new(|control| {
            println!("ready: status={:?}", control.status());
            for device in control.list_devices() {
                println!("device: {device:?}");
            }
        }),
    )?;
    Ok(())
}
