//! Linux backend: evdev grab + uinput injection + KWin active-window script.
//! See docs/ARCHITECTURE.md, "Linux backend".

use std::sync::{Arc, Mutex};

use crate::{Control, Hooks, PlatformError};

pub fn run(
    hooks: Arc<Mutex<dyn Hooks>>,
    on_ready: Box<dyn FnOnce(Arc<dyn Control>) + Send>,
) -> Result<(), PlatformError> {
    let _ = (hooks, on_ready);
    todo!("Linux backend task")
}
