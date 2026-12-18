//! Windows backend: WH_MOUSE_LL hook + SendInput + foreground-window events.
//! See docs/ARCHITECTURE.md, "Windows backend".

use std::sync::{Arc, Mutex};

use crate::{Control, Hooks, PlatformError};

pub fn run(
    hooks: Arc<Mutex<dyn Hooks>>,
    on_ready: Box<dyn FnOnce(Arc<dyn Control>) + Send>,
) -> Result<(), PlatformError> {
    let _ = (hooks, on_ready);
    todo!("Windows backend task")
}
