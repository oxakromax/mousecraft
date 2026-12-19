//! OS backends: capture mouse buttons/wheel, inject output, report the focused app.
//!
//! The daemon implements [`Hooks`] (normally by wrapping a `mousecraft_core::Engine`)
//! and calls [`run`], which blocks on the platform event loop.
//!
//! Contract for every backend:
//! - Only button and wheel events reach `Hooks::on_input`; pointer motion and
//!   everything else is forwarded untouched with no added latency.
//! - Events the backend itself injects never reach `on_input` (no feedback loops).
//! - `on_input` returns quickly; it runs inside the input path.
//! - After each `on_input`/`on_tick`/`on_active_app` the backend reads
//!   `next_deadline()` and calls `on_tick(now)` once `now >= deadline`, with a timer
//!   precise to about 1 ms. Timestamps come from one monotonic clock (µs).
//! - Output is injected in order. Wheel deltas follow `mousecraft_core::input` docs.
//! - `OutputEvent::Spawn` is started detached (no shell, no window on Windows).

use std::sync::{Arc, Mutex};

use mousecraft_core::{AppInfo, Disposition, InputEvent, OutputEvent, Timestamp};

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(windows)]
pub mod windows;

pub trait Hooks: Send + 'static {
    fn on_input(&mut self, event: InputEvent, now: Timestamp) -> (Disposition, Vec<OutputEvent>);
    fn on_tick(&mut self, now: Timestamp) -> Vec<OutputEvent>;
    fn next_deadline(&self) -> Option<Timestamp>;
    fn on_active_app(&mut self, app: AppInfo, now: Timestamp) -> Vec<OutputEvent>;
    /// Linux: decides which devices to grab. Called at start, on hotplug and after
    /// [`Control::refresh_devices`].
    fn wants_device(&self, device: &DeviceDescriptor) -> bool;
    /// The config binds at least one `Button::Key`, or a capture is waiting. Linux
    /// also grabs allowed key nodes of mice; Windows installs the keyboard hook.
    fn wants_keys(&self) -> bool;
    /// Stop every running macro and release what they hold. Backends call it when
    /// the session becomes inactive or locked, and when a grabbed device disappears,
    /// and inject the result before releasing the `Hooks` lock.
    fn stop_macros(&mut self, now: Timestamp) -> Vec<OutputEvent>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceDescriptor {
    pub name: String,
    /// `/dev/input/eventN` on Linux.
    pub path: String,
    pub vendor_id: u16,
    pub product_id: u16,
    /// The device reports at least one of BTN_LEFT..=BTN_TASK or a wheel.
    pub is_pointer: bool,
    /// The keyboard node of a gaming mouse. Backends set at most one of
    /// `is_pointer` and `is_key_node`. Linux reports key nodes; Windows does not
    /// detect them yet and always reports `false`.
    pub is_key_node: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BackendStatus {
    pub grabbed_devices: Vec<String>,
    pub app_detection: bool,
    pub warnings: Vec<String>,
}

/// Handle to a running backend, usable from other threads (IPC).
pub trait Control: Send + Sync {
    /// Re-run `wants_device` on every device (after a config change).
    fn refresh_devices(&self);
    /// Inject events now, outside the input path (e.g. releases returned by
    /// `Engine::set_config`). Must be safe to call from any thread.
    /// Callers that get outputs from `Engine::set_config`/`set_paused` must call
    /// this before releasing the `Hooks` lock.
    fn inject(&self, events: Vec<OutputEvent>);
    /// Ask the timer loop to re-read `next_deadline()`.
    fn wake(&self);
    fn status(&self) -> BackendStatus;
    fn list_devices(&self) -> Vec<DeviceDescriptor>;
    /// Stop: release grabs, remove hooks, destroy virtual devices, make `run` return.
    fn shutdown(&self);
}

#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    #[error("permission denied: {0}")]
    Permission(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

/// Start the backend. `on_ready` receives the [`Control`] handle before the loop
/// starts. Blocks until `Control::shutdown`.
pub fn run(
    hooks: Arc<Mutex<dyn Hooks>>,
    on_ready: Box<dyn FnOnce(Arc<dyn Control>) + Send>,
) -> Result<(), PlatformError> {
    #[cfg(target_os = "linux")]
    return linux::run(hooks, on_ready);
    #[cfg(windows)]
    return windows::run(hooks, on_ready);
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (hooks, on_ready);
        Err(PlatformError::Other("unsupported platform".into()))
    }
}
