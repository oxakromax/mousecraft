//! Shared daemon state: the engine, capture slot, recent apps, backend handle and
//! the `Hooks` implementation used by the platform backend.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use mousecraft_core::{
    AppInfo, Button, Disposition, Engine, InputEvent, OutputEvent, Timestamp, WheelAxis,
};
use mousecraft_ipc::{ConnectionId, Event, EventBus, Status};
use mousecraft_platform::{Control, DeviceDescriptor, Hooks};

pub const MAX_RECENT_APPS: usize = 30;
pub const MAX_CAPTURE_TIMEOUT_MS: u32 = 30_000;

pub fn clamp_capture_timeout(timeout_ms: u32) -> u32 {
    timeout_ms.min(MAX_CAPTURE_TIMEOUT_MS)
}

/// One in-flight `CaptureButton` request.
#[derive(Debug, Default)]
struct CaptureState {
    active: Option<ConnectionId>,
    completed: bool,
    cancelled: bool,
    button: Option<Button>,
    closed_connections: HashSet<ConnectionId>,
}

/// Coordinates a `CaptureButton` IPC request with the input thread.
#[derive(Debug, Default)]
pub struct Capture {
    state: Mutex<CaptureState>,
    changed: Condvar,
    /// A capture is armed. Read by `wants_keys` without taking the mutex.
    pending: AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureError {
    Busy,
}

impl Capture {
    pub fn new() -> Self {
        Self::default()
    }

    /// Called from the input thread for a physical button press. Returns whether
    /// the press was consumed by a pending capture.
    pub fn try_capture(&self, button: Button) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.active.is_some() && !state.completed && !state.cancelled {
            state.button = Some(button);
            state.completed = true;
            self.changed.notify_all();
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    pub fn is_active(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .active
            .is_some()
    }

    pub fn is_pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }

    /// Wait for the next press, or `None` after the clamped `timeout_ms` or when
    /// the owning connection disconnects. `pending_changed` runs, without the
    /// capture lock, once the capture is armed and again once it is over.
    pub fn wait(
        &self,
        conn: ConnectionId,
        timeout_ms: u32,
        pending_changed: impl Fn(),
    ) -> Result<Option<Button>, CaptureError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.closed_connections.remove(&conn) {
            return Ok(None);
        }
        if state.active.is_some() {
            return Err(CaptureError::Busy);
        }
        state.active = Some(conn);
        state.completed = false;
        state.cancelled = false;
        state.button = None;
        self.pending.store(true, Ordering::SeqCst);
        drop(state);
        pending_changed();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let timeout_ms = clamp_capture_timeout(timeout_ms);
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        let button = loop {
            if state.completed {
                state.closed_connections.remove(&conn);
                break state.button.take();
            }
            if state.cancelled {
                state.closed_connections.remove(&conn);
                break None;
            }
            let now = Instant::now();
            if now >= deadline {
                break None;
            }
            let remaining = deadline.saturating_duration_since(now);
            let (guard, _) = self
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
        };
        state.active = None;
        state.completed = false;
        state.cancelled = false;
        self.pending.store(false, Ordering::SeqCst);
        drop(state);
        pending_changed();
        Ok(button)
    }

    /// Mark `conn` closed for capture purposes and cancel its armed capture, if
    /// any. Returns whether an armed capture was cancelled. Checking the closed
    /// set and arming happen under the same mutex, so a request whose worker starts
    /// after the connection closed cannot arm a capture.
    pub fn connection_closed(&self, conn: ConnectionId) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.closed_connections.insert(conn);
        if state.active == Some(conn) {
            state.cancelled = true;
            self.changed.notify_all();
            true
        } else {
            false
        }
    }
}

/// Everything shared between the input hooks, the IPC handler and the main thread.
pub struct Shared {
    pub engine: Mutex<Engine>,
    pub active_app: Mutex<Option<AppInfo>>,
    recent_apps: Mutex<Vec<AppInfo>>,
    pub capture: Capture,
    /// The config binds a key trigger. Updated whenever the config is replaced.
    binds_keys: AtomicBool,
    pub config_path: PathBuf,
    config_error: Mutex<Option<String>>,
    events: Mutex<Option<EventBus>>,
    control: Mutex<Option<Arc<dyn Control>>>,
    started: Instant,
    pub shutdown_started: AtomicBool,
    shutdown_done: AtomicBool,
}

impl Shared {
    pub fn new(engine: Engine, config_path: PathBuf, config_error: Option<String>) -> Arc<Self> {
        let binds_keys = AtomicBool::new(has_key_trigger(&engine));
        Arc::new(Self {
            binds_keys,
            engine: Mutex::new(engine),
            active_app: Mutex::new(None),
            recent_apps: Mutex::new(Vec::new()),
            capture: Capture::new(),
            config_path,
            config_error: Mutex::new(config_error),
            events: Mutex::new(None),
            control: Mutex::new(None),
            started: Instant::now(),
            shutdown_started: AtomicBool::new(false),
            shutdown_done: AtomicBool::new(false),
        })
    }

    /// Whether the backend has to watch keys; see `Hooks::wants_keys`.
    pub fn wants_keys(&self) -> bool {
        self.binds_keys.load(Ordering::SeqCst) || self.capture.is_pending()
    }

    /// Wait for a `CaptureButton` request, refreshing the devices when arming or
    /// ending it can change which ones are wanted.
    pub fn capture_button(
        &self,
        conn: ConnectionId,
        timeout_ms: u32,
    ) -> Result<Option<Button>, CaptureError> {
        self.capture.wait(conn, timeout_ms, || {
            // A config with key triggers already wants every mouse and its key
            // node. Without one, the capture adds key nodes, and with nothing
            // bound at all the pointers too.
            if !self.binds_keys.load(Ordering::SeqCst)
                && let Some(control) = self.control()
            {
                control.refresh_devices();
            }
        })
    }

    pub fn now(&self) -> Timestamp {
        Timestamp::from_micros(self.started.elapsed().as_micros() as u64)
    }

    pub fn set_event_bus(&self, bus: EventBus) {
        let mut events = self
            .events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *events = Some(bus);
    }

    pub fn publish(&self, event: Event) {
        let bus = self
            .events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(bus) = bus {
            bus.publish(event);
        }
    }

    pub fn set_control(&self, control: Arc<dyn Control>) {
        let mut slot = self
            .control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = Some(control);
    }

    pub fn control(&self) -> Option<Arc<dyn Control>> {
        self.control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn clear_config_error(&self) {
        let mut error = self
            .config_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *error = None;
    }

    pub fn status(&self) -> Status {
        let (paused, active_profile, active_layer) = {
            let engine = self
                .engine
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (
                engine.is_paused(),
                engine.active_profile().to_string(),
                engine.active_layer(),
            )
        };
        let active_app = self
            .active_app
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let backend = self
            .control()
            .map(|control| control.status())
            .unwrap_or_default();
        let config_error = self
            .config_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut warnings = Vec::new();
        if let Some(error) = &config_error {
            warnings.push(error.clone());
        }
        warnings.extend(backend.warnings);

        Status {
            daemon_version: env!("CARGO_PKG_VERSION").to_string(),
            paused,
            active_profile,
            active_layer,
            active_app,
            grabbed_devices: backend.grabbed_devices,
            app_detection: backend.app_detection,
            warnings,
            config_error,
        }
    }

    pub fn record_recent(&self, app: AppInfo) {
        let mut recent = self
            .recent_apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let key = app_key(&app);
        recent.retain(|existing| app_key(existing) != key);
        recent.insert(0, app);
        recent.truncate(MAX_RECENT_APPS);
    }

    pub fn recent_apps(&self) -> Vec<AppInfo> {
        self.recent_apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

fn has_key_trigger(engine: &Engine) -> bool {
    engine.bound_buttons().iter().any(|button| button.is_key())
}

fn app_key(app: &AppInfo) -> (String, Option<String>) {
    (
        app.process_name.to_lowercase(),
        app.window_class.as_ref().map(|class| class.to_lowercase()),
    )
}

/// Ask the backend to shut down, at most once. Under the Hooks lock this pauses
/// the engine, injects the release events, and then shuts the backend down.
pub fn request_shutdown(shared: &Shared, hooks: &Mutex<DaemonHooks>) {
    if shared.shutdown_started.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(control) = shared.control() {
        shutdown_with_control(shared, hooks, &control);
    }
}

/// Release everything the engine holds under the Hooks lock, inject the releases,
/// and ask the backend to stop. Used by `request_shutdown` and by the `on_ready`
/// path when a signal arrived before the backend control existed.
pub fn shutdown_with_control(
    shared: &Shared,
    hooks: &Mutex<DaemonHooks>,
    control: &Arc<dyn Control>,
) {
    if shared.shutdown_done.swap(true, Ordering::SeqCst) {
        return;
    }
    let mut hooks = hooks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let releases = hooks.set_paused(true, shared.now());
    control.inject(releases);
    control.shutdown();
}

/// `Hooks` implementation wrapping the engine plus capture and app tracking.
pub struct DaemonHooks {
    shared: Arc<Shared>,
    swallow_up: BTreeSet<Button>,
}

impl DaemonHooks {
    pub fn new(shared: Arc<Shared>) -> Self {
        DaemonHooks {
            shared,
            swallow_up: BTreeSet::new(),
        }
    }

    /// Replace the config while the caller holds the Hooks lock.
    pub fn set_config(
        &mut self,
        config: mousecraft_core::Config,
        now: Timestamp,
    ) -> Vec<OutputEvent> {
        let mut engine = self
            .shared
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let releases = engine.set_config(config, now);
        self.shared
            .binds_keys
            .store(has_key_trigger(&engine), Ordering::SeqCst);
        releases
    }

    /// Pause/unpause while the caller holds the Hooks lock.
    pub fn set_paused(&mut self, paused: bool, now: Timestamp) -> Vec<OutputEvent> {
        let mut engine = self
            .shared
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        engine.set_paused(paused, now)
    }
}

fn wheel_button(axis: WheelAxis, delta: i32) -> Button {
    match (axis, delta > 0) {
        (WheelAxis::Vertical, true) => Button::WheelUp,
        (WheelAxis::Vertical, false) => Button::WheelDown,
        (WheelAxis::Horizontal, true) => Button::WheelRight,
        (WheelAxis::Horizontal, false) => Button::WheelLeft,
    }
}

impl Hooks for DaemonHooks {
    fn on_input(&mut self, event: InputEvent, now: Timestamp) -> (Disposition, Vec<OutputEvent>) {
        if let InputEvent::ButtonUp(button) = event
            && self.swallow_up.remove(&button)
        {
            return (Disposition::Consume, Vec::new());
        }
        if let InputEvent::ButtonDown(button) = event {
            // The release of a captured press never came: its device was ungrabbed
            // when the capture ended. Do not swallow this press's release.
            self.swallow_up.remove(&button);
        }
        let captured = match event {
            InputEvent::ButtonDown(button) => self.shared.capture.try_capture(button),
            InputEvent::Wheel { axis, delta } if delta != 0 => {
                self.shared.capture.try_capture(wheel_button(axis, delta))
            }
            _ => false,
        };
        if captured {
            if let InputEvent::ButtonDown(button) = event {
                // The press was swallowed by the capture; also swallow its release.
                self.swallow_up.insert(button);
            }
            return (Disposition::Consume, Vec::new());
        }
        let mut engine = self
            .shared
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let output = engine.handle(event, now);
        (output.disposition, output.events)
    }

    fn on_tick(&mut self, now: Timestamp) -> Vec<OutputEvent> {
        let mut engine = self
            .shared
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        engine.tick(now)
    }

    fn next_deadline(&self) -> Option<Timestamp> {
        let engine = self
            .shared
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        engine.next_deadline()
    }

    fn on_active_app(&mut self, app: AppInfo, now: Timestamp) -> Vec<OutputEvent> {
        let releases = self
            .shared
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_active_app(&app, now);
        {
            let mut active = self
                .shared
                .active_app
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *active = Some(app.clone());
        }
        self.shared.record_recent(app.clone());
        self.shared.publish(Event::ActiveApp { app });
        releases
    }

    fn wants_device(&self, device: &DeviceDescriptor) -> bool {
        let wants_keys = self.wants_keys();
        let eligible = device.is_pointer || (device.is_key_node && wants_keys);
        if !eligible || device.name.starts_with("mousecraft:") {
            return false;
        }
        let engine = self
            .shared
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let filter = &engine.config().devices;
        let name = device.name.to_lowercase();
        if filter
            .exclude
            .iter()
            .any(|excluded| name.contains(&excluded.to_lowercase()))
        {
            return false;
        }
        if !filter.include.is_empty() {
            return filter
                .include
                .iter()
                .any(|included| name.contains(&included.to_lowercase()));
        }
        // A key node is wanted for `wants_keys` alone. A capture has to see the
        // mouse of a user who has bound nothing yet.
        (device.is_key_node && wants_keys)
            || self.shared.capture.is_pending()
            || !engine.bound_buttons().is_empty()
    }

    fn wants_keys(&self) -> bool {
        self.shared.wants_keys()
    }

    fn stop_macros(&mut self, now: Timestamp) -> Vec<OutputEvent> {
        self.shared
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .stop_macros(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mousecraft_core::config::{Playback, SequenceStep};
    use mousecraft_core::{Action, AppMatch, Config, Layer, Profile};
    use mousecraft_platform::BackendStatus;
    use std::sync::Mutex as StdMutex;

    #[derive(Default)]
    struct FakeState {
        refresh_count: usize,
        injected: Vec<Vec<OutputEvent>>,
        wake_count: usize,
        shutdown_count: usize,
        calls: Vec<&'static str>,
        status: BackendStatus,
        devices: Vec<DeviceDescriptor>,
        /// Run at the next `refresh_devices`, as input arriving right then.
        on_refresh: Option<Box<dyn FnOnce() + Send>>,
    }

    #[derive(Clone, Default)]
    struct FakeControl {
        state: Arc<StdMutex<FakeState>>,
    }

    impl FakeControl {
        fn new() -> Self {
            Self::default()
        }

        fn snapshot(&self) -> std::sync::MutexGuard<'_, FakeState> {
            self.state.lock().unwrap_or_else(|e| e.into_inner())
        }
    }

    impl Control for FakeControl {
        fn refresh_devices(&self) {
            let on_refresh = {
                let mut state = self.snapshot();
                state.refresh_count += 1;
                state.on_refresh.take()
            };
            if let Some(on_refresh) = on_refresh {
                on_refresh();
            }
        }

        fn inject(&self, events: Vec<OutputEvent>) {
            let mut state = self.snapshot();
            state.injected.push(events);
            state.calls.push("inject");
        }

        fn wake(&self) {
            self.snapshot().wake_count += 1;
        }

        fn status(&self) -> BackendStatus {
            self.snapshot().status.clone()
        }

        fn list_devices(&self) -> Vec<DeviceDescriptor> {
            self.snapshot().devices.clone()
        }

        fn shutdown(&self) {
            let mut state = self.snapshot();
            state.shutdown_count += 1;
            state.calls.push("shutdown");
        }
    }

    fn config_with_back_button() -> Config {
        let mut config = Config::default();
        config.profiles[0].layers[0].bindings.insert(
            Button::Back,
            Action::Button {
                button: Button::Right,
            },
        );
        config.validate().unwrap();
        config
    }

    fn pointer(name: &str) -> DeviceDescriptor {
        DeviceDescriptor {
            name: name.to_string(),
            path: "/dev/input/event0".to_string(),
            vendor_id: 1,
            product_id: 2,
            is_pointer: true,
            is_key_node: false,
        }
    }

    fn shared_with(config: Config) -> (Arc<Shared>, FakeControl) {
        let shared = Shared::new(Engine::new(config), PathBuf::from("/tmp/config.toml"), None);
        let control = FakeControl::new();
        shared.set_control(Arc::new(control.clone()));
        (shared, control)
    }

    #[test]
    fn wants_device_filters_by_pointer_name_and_config() {
        let (shared, _) = shared_with(Config::default());
        let hooks = DaemonHooks::new(shared.clone());
        // No bindings anywhere: empty include grabs nothing.
        assert!(!hooks.wants_device(&pointer("Logitech G502")));

        let (shared, _) = shared_with(config_with_back_button());
        let hooks = DaemonHooks::new(shared);
        assert!(hooks.wants_device(&pointer("Logitech G502")));
        assert!(!hooks.wants_device(&pointer("mousecraft: Logitech G502")));
        let mut keyboard = pointer("Logitech Keyboard");
        keyboard.is_pointer = false;
        assert!(!hooks.wants_device(&keyboard));
    }

    #[test]
    fn wants_device_honors_include_and_exclude_case_insensitively() {
        let mut config = config_with_back_button();
        config.devices.exclude = vec!["g502".into()];
        let (shared, _) = shared_with(config);
        let mut hooks = DaemonHooks::new(shared);
        assert!(!hooks.wants_device(&pointer("Logitech G502")));
        assert!(hooks.wants_device(&pointer("Razer Basilisk")));

        let mut config = Config::default();
        config.profiles[0].layers[0]
            .bindings
            .insert(Button::Back, Action::Disabled);
        config.devices.include = vec!["RAZER".into()];
        let (shared, _) = shared_with(config);
        hooks = DaemonHooks::new(shared);
        assert!(hooks.wants_device(&pointer("Razer Basilisk")));
        assert!(!hooks.wants_device(&pointer("Logitech G502")));
    }

    #[test]
    fn wants_device_table_covers_pointer_and_key_node_flags() {
        // Each row: config, capture pending, and expected wants_device for
        // (is_pointer, is_key_node) = (false,false), (true,false), (false,true), (true,true).
        let scenarios = [
            (Config::default(), false, [false, false, false, false]),
            (Config::default(), true, [false, true, true, true]),
            (config_with_back_button(), false, [false, true, false, true]),
            (config_with_back_button(), true, [false, true, true, true]),
            (config_with_key_trigger(), false, [false, true, true, true]),
            (config_with_key_trigger(), true, [false, true, true, true]),
        ];
        let flags = [(false, false), (true, false), (false, true), (true, true)];
        for (config, pending, expected) in scenarios {
            let (shared, _) = shared_with(config);
            shared.capture.pending.store(pending, Ordering::SeqCst);
            let hooks = DaemonHooks::new(shared);
            for ((is_pointer, is_key_node), expected) in flags.into_iter().zip(expected) {
                let device = DeviceDescriptor {
                    is_pointer,
                    is_key_node,
                    ..pointer("Logitech G502")
                };
                assert_eq!(
                    hooks.wants_device(&device),
                    expected,
                    "pointer={is_pointer} key_node={is_key_node} pending={pending}"
                );
            }
        }
    }

    #[test]
    fn recent_apps_are_unique_most_recent_first_and_capped_at_30() {
        let (shared, _) = shared_with(Config::default());
        let mut hooks = DaemonHooks::new(shared.clone());
        for i in 0..35 {
            hooks.on_active_app(
                AppInfo {
                    process_name: format!("app{i}"),
                    window_class: None,
                    title: None,
                },
                Timestamp::from_micros(i as u64),
            );
        }
        let recent = shared.recent_apps();
        assert_eq!(recent.len(), 30);
        assert_eq!(recent[0].process_name, "app34");
        assert_eq!(recent[29].process_name, "app5");

        // Focusing an existing app moves it to the front and updates its title.
        hooks.on_active_app(
            AppInfo {
                process_name: "app20".into(),
                window_class: None,
                title: Some("new title".into()),
            },
            Timestamp::from_micros(100),
        );
        let recent = shared.recent_apps();
        assert_eq!(recent.len(), 30);
        assert_eq!(recent[0].process_name, "app20");
        assert_eq!(recent[0].title.as_deref(), Some("new title"));
        assert_eq!(
            recent
                .iter()
                .filter(|app| app.process_name == "app20")
                .count(),
            1
        );
    }

    #[test]
    fn shutdown_releases_held_outputs_then_shuts_down_once() {
        let (shared, control) = shared_with(config_with_back_button());
        let hooks = Arc::new(Mutex::new(DaemonHooks::new(shared.clone())));
        let (_, press) = hooks.lock().unwrap().on_input(
            InputEvent::ButtonDown(Button::Back),
            Timestamp::from_micros(1),
        );
        control.inject(press);
        {
            let mut state = control.snapshot();
            state.injected.clear();
            state.calls.clear();
        }
        request_shutdown(&shared, &hooks);
        request_shutdown(&shared, &hooks);
        let state = control.snapshot();
        assert_eq!(
            state.injected,
            vec![vec![OutputEvent::Button {
                button: Button::Right,
                pressed: false
            }]]
        );
        assert_eq!(state.calls, vec!["inject", "shutdown"]);
        assert_eq!(state.shutdown_count, 1);
    }

    #[test]
    fn capture_for_closed_connection_does_not_arm() {
        let capture = Capture::new();
        let conn = ConnectionId(77);
        assert!(!capture.connection_closed(conn));
        let start = Instant::now();
        assert_eq!(capture.wait(conn, 30_000, || {}).unwrap(), None);
        assert!(!capture.is_active());
        assert!(start.elapsed() < Duration::from_secs(1));
        // A different connection can still complete a capture.
        let other = ConnectionId(78);
        let waiter = std::thread::scope(|scope| {
            let handle = scope.spawn(|| capture.wait(other, 1_000, || {}).unwrap());
            while !capture.is_active() {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(capture.try_capture(Button::Back));
            handle.join().unwrap()
        });
        assert_eq!(waiter, Some(Button::Back));
    }

    #[test]
    fn on_active_app_returns_toggle_releases_on_profile_change() {
        let mut config = Config::default();
        config.profiles[0].layers[0].bindings.insert(
            Button::Back,
            Action::Sequence {
                steps: vec![
                    SequenceStep::ButtonDown {
                        button: Button::Right,
                    },
                    SequenceStep::Delay { ms: 50 },
                ],
                playback: Playback::Toggle,
                times: 1,
                gap_ms: 0,
            },
        );
        config.profiles.push(Profile {
            name: "App".into(),
            enabled: true,
            matches: vec![AppMatch {
                process: Some("app".into()),
                ..Default::default()
            }],
            inherit_default: true,
            layers: vec![Layer {
                name: "Layer 1".into(),
                bindings: Default::default(),
            }],
        });
        config.validate().unwrap();
        let (shared, _) = shared_with(config);
        let mut hooks = DaemonHooks::new(shared);
        let (disposition, press) = hooks.on_input(
            InputEvent::ButtonDown(Button::Back),
            Timestamp::from_micros(1),
        );
        assert_eq!(disposition, Disposition::Consume);
        assert_eq!(
            press,
            vec![OutputEvent::Button {
                button: Button::Right,
                pressed: true
            }]
        );
        hooks.on_input(
            InputEvent::ButtonUp(Button::Back),
            Timestamp::from_micros(2),
        );
        let releases = hooks.on_active_app(
            AppInfo {
                process_name: "app".into(),
                window_class: None,
                title: None,
            },
            Timestamp::from_micros(3),
        );
        assert_eq!(
            releases,
            vec![OutputEvent::Button {
                button: Button::Right,
                pressed: false
            }]
        );
    }

    #[test]
    fn a_capture_timeout_clears_pending_and_refreshes_devices() {
        let (shared, control) = shared_with(Config::default());
        let hooks = DaemonHooks::new(shared.clone());
        let mouse = pointer("Logitech G502");
        let key = key_node("Razer Naga");
        assert_eq!(shared.capture_button(ConnectionId(1), 50), Ok(None));
        assert!(!shared.capture.is_pending());
        assert!(!hooks.wants_keys());
        assert!(!hooks.wants_device(&mouse));
        assert!(!hooks.wants_device(&key));
        assert_eq!(control.snapshot().refresh_count, 2);
    }

    #[test]
    fn capture_timeout_is_clamped_to_30_seconds() {
        assert_eq!(clamp_capture_timeout(0), 0);
        assert_eq!(clamp_capture_timeout(1_000), 1_000);
        assert_eq!(clamp_capture_timeout(MAX_CAPTURE_TIMEOUT_MS), 30_000);
        assert_eq!(clamp_capture_timeout(u32::MAX), 30_000);
    }

    fn key_node(name: &str) -> DeviceDescriptor {
        DeviceDescriptor {
            is_pointer: false,
            is_key_node: true,
            ..pointer(name)
        }
    }

    fn config_with_key_trigger() -> Config {
        let mut config = Config::default();
        config.profiles[0].layers[0]
            .bindings
            .insert(Button::Key(mousecraft_core::Key::F13), Action::Disabled);
        config.validate().unwrap();
        config
    }

    #[test]
    fn key_nodes_are_wanted_only_with_key_triggers_and_a_matching_name() {
        let (shared, _) = shared_with(config_with_back_button());
        let mut hooks = DaemonHooks::new(shared);
        assert!(!hooks.wants_keys());
        assert!(!hooks.wants_device(&key_node("Razer Naga")));

        hooks.set_config(config_with_key_trigger(), Timestamp::from_micros(1));
        assert!(hooks.wants_keys());
        assert!(hooks.wants_device(&key_node("Razer Naga")));
        assert!(!hooks.wants_device(&key_node("mousecraft: Razer Naga")));

        let mut config = config_with_key_trigger();
        config.devices.include = vec!["naga".into()];
        hooks.set_config(config, Timestamp::from_micros(2));
        assert!(hooks.wants_device(&key_node("Razer Naga")));
        assert!(!hooks.wants_device(&key_node("Logitech G600")));

        hooks.set_config(config_with_back_button(), Timestamp::from_micros(3));
        assert!(!hooks.wants_keys());
    }

    #[test]
    fn capture_wants_keys_and_refreshes_devices_only_on_a_change() {
        for (config, refreshes) in [(Config::default(), 2), (config_with_key_trigger(), 0)] {
            let binds_keys = refreshes == 0;
            let (shared, control) = shared_with(config);
            let mut hooks = DaemonHooks::new(shared.clone());
            let captured = std::thread::scope(|scope| {
                let waiter = scope.spawn(|| shared.capture_button(ConnectionId(1), 30_000));
                while !shared.capture.is_active() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                assert!(hooks.wants_keys());
                assert!(hooks.wants_device(&key_node("Razer Naga")));
                let (disposition, _) = hooks.on_input(
                    InputEvent::ButtonDown(Button::Key(mousecraft_core::Key::F14)),
                    Timestamp::from_micros(1),
                );
                assert_eq!(disposition, Disposition::Consume);
                waiter.join().unwrap().unwrap()
            });
            assert_eq!(captured, Some(Button::Key(mousecraft_core::Key::F14)));
            assert_eq!(hooks.wants_keys(), binds_keys);
            assert_eq!(control.snapshot().refresh_count, refreshes);
        }
    }

    #[test]
    fn a_capture_wants_the_pointers_of_an_empty_config() {
        let (shared, control) = shared_with(Config::default());
        let hooks = DaemonHooks::new(shared.clone());
        let mouse = pointer("Logitech G502");
        assert!(!hooks.wants_device(&mouse));
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| shared.capture_button(ConnectionId(1), 30_000));
            while control.snapshot().refresh_count == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(hooks.wants_device(&mouse));
            assert!(!hooks.wants_device(&pointer("mousecraft: Logitech G502")));
            assert!(shared.capture.try_capture(Button::Back));
            assert_eq!(waiter.join().unwrap(), Ok(Some(Button::Back)));
        });
        assert!(!hooks.wants_device(&mouse));
        assert_eq!(control.snapshot().refresh_count, 2);
    }

    #[test]
    fn a_capture_still_honors_the_device_filter() {
        let mut config = Config::default();
        config.devices.exclude = vec!["g502".into()];
        let (shared, control) = shared_with(config);
        let hooks = DaemonHooks::new(shared.clone());
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| shared.capture_button(ConnectionId(1), 30_000));
            while control.snapshot().refresh_count == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(!hooks.wants_device(&pointer("Logitech G502")));
            assert!(hooks.wants_device(&pointer("Razer Basilisk")));
            assert!(shared.capture.try_capture(Button::Back));
            waiter.join().unwrap().unwrap();
        });
    }

    #[test]
    fn a_press_during_the_arming_refresh_is_captured() {
        let (shared, control) = shared_with(Config::default());
        let hooks = Arc::new(Mutex::new(DaemonHooks::new(shared.clone())));
        let input = hooks.clone();
        control.snapshot().on_refresh = Some(Box::new(move || {
            let (disposition, _) = input.lock().unwrap().on_input(
                InputEvent::ButtonDown(Button::Back),
                Timestamp::from_micros(1),
            );
            assert_eq!(disposition, Disposition::Consume);
        }));
        let captured = shared.capture_button(ConnectionId(1), 30_000);
        assert_eq!(captured, Ok(Some(Button::Back)));
    }

    #[test]
    fn a_captured_release_lost_to_the_ungrab_does_not_eat_a_later_one() {
        let (shared, control) = shared_with(Config::default());
        let hooks = Arc::new(Mutex::new(DaemonHooks::new(shared.clone())));
        let input = hooks.clone();
        control.snapshot().on_refresh = Some(Box::new(move || {
            input.lock().unwrap().on_input(
                InputEvent::ButtonDown(Button::Left),
                Timestamp::from_micros(1),
            );
        }));
        shared.capture_button(ConnectionId(1), 30_000).unwrap();
        // No ButtonUp arrives; the mouse is grabbed again later.
        let mut hooks = hooks.lock().unwrap();
        for event in [
            InputEvent::ButtonDown(Button::Left),
            InputEvent::ButtonUp(Button::Left),
        ] {
            let (disposition, _) = hooks.on_input(event, Timestamp::from_micros(2));
            assert_eq!(disposition, Disposition::Pass);
        }
    }

    #[test]
    fn stop_macros_releases_what_a_running_macro_holds() {
        let mut config = Config::default();
        config.profiles[0].layers[0].bindings.insert(
            Button::Back,
            Action::Sequence {
                steps: vec![
                    mousecraft_core::config::SequenceStep::ButtonDown {
                        button: Button::Right,
                    },
                    mousecraft_core::config::SequenceStep::Delay { ms: 50 },
                ],
                playback: mousecraft_core::config::Playback::Toggle,
                times: 1,
                gap_ms: 0,
            },
        );
        config.validate().unwrap();
        let (shared, _) = shared_with(config);
        let mut hooks = DaemonHooks::new(shared);
        hooks.on_input(
            InputEvent::ButtonDown(Button::Back),
            Timestamp::from_micros(1),
        );
        assert_eq!(
            hooks.stop_macros(Timestamp::from_micros(2)),
            vec![OutputEvent::Button {
                button: Button::Right,
                pressed: false
            }]
        );
        assert!(hooks.next_deadline().is_none());
    }
}
