//! IPC request handler for the daemon.

use std::sync::Arc;

use mousecraft_ipc::{
    DeviceInfo, ErrorCode, Event, IpcError, PROTOCOL_VERSION, RequestBody, RequestHandler,
    ResponseBody,
};

use crate::state::{CaptureError, Shared};

pub struct DaemonHandler {
    shared: Arc<Shared>,
}

impl DaemonHandler {
    pub fn new(shared: Arc<Shared>) -> Self {
        DaemonHandler { shared }
    }
}

fn error(code: ErrorCode, message: impl Into<String>) -> IpcError {
    IpcError {
        code,
        message: message.into(),
    }
}

impl RequestHandler for DaemonHandler {
    fn handle(&self, body: RequestBody) -> Result<ResponseBody, IpcError> {
        match body {
            RequestBody::Hello { protocol } => {
                if protocol == PROTOCOL_VERSION {
                    Ok(ResponseBody::Hello {
                        protocol: PROTOCOL_VERSION,
                        daemon_version: env!("CARGO_PKG_VERSION").to_string(),
                    })
                } else {
                    Err(error(
                        ErrorCode::Unsupported,
                        format!(
                            "unsupported protocol version {protocol} (expected {PROTOCOL_VERSION})"
                        ),
                    ))
                }
            }
            RequestBody::GetStatus => Ok(ResponseBody::Status(self.shared.status())),
            RequestBody::GetConfig => {
                let config = self
                    .shared
                    .engine
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .config()
                    .clone();
                Ok(ResponseBody::Config { config })
            }
            RequestBody::SetConfig { config } => {
                if let Err(validation_error) = config.validate() {
                    return Err(error(
                        ErrorCode::InvalidConfig,
                        validation_error.to_string(),
                    ));
                }
                if let Err(save_error) = config.save(&self.shared.config_path) {
                    return Err(error(ErrorCode::Io, save_error.to_string()));
                }
                let releases = {
                    let mut engine = self
                        .shared
                        .engine
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    engine.set_config(config, self.shared.now())
                };
                if let Some(control) = self.shared.control() {
                    control.inject(releases);
                    control.refresh_devices();
                }
                self.shared.clear_config_error();
                self.shared.publish(Event::ConfigChanged);
                Ok(ResponseBody::Ok)
            }
            RequestBody::SetPaused { paused } => {
                let releases = {
                    let mut engine = self
                        .shared
                        .engine
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    engine.set_paused(paused, self.shared.now())
                };
                if let Some(control) = self.shared.control() {
                    control.inject(releases);
                    control.wake();
                }
                let status = self.shared.status();
                self.shared.publish(Event::Status(status));
                Ok(ResponseBody::Ok)
            }
            RequestBody::ListDevices => {
                let (devices, grabbed) = match self.shared.control() {
                    Some(control) => (control.list_devices(), control.status().grabbed_devices),
                    None => (Vec::new(), Vec::new()),
                };
                let devices = devices
                    .into_iter()
                    .map(|device| {
                        let is_grabbed = grabbed
                            .iter()
                            .any(|name| name == &device.name || name == &device.path);
                        DeviceInfo {
                            name: device.name,
                            path: device.path,
                            vendor_id: device.vendor_id,
                            product_id: device.product_id,
                            grabbed: is_grabbed,
                        }
                    })
                    .collect();
                Ok(ResponseBody::Devices { devices })
            }
            RequestBody::RecentApps => Ok(ResponseBody::RecentApps {
                apps: self.shared.recent_apps(),
            }),
            RequestBody::CaptureButton { timeout_ms } => {
                match self.shared.capture.wait(timeout_ms) {
                    Ok(button) => Ok(ResponseBody::Captured { button }),
                    Err(CaptureError::Busy) => Err(error(
                        ErrorCode::Busy,
                        "another button capture is already in progress",
                    )),
                }
            }
            RequestBody::Subscribe => Ok(ResponseBody::Ok),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    };
    use std::time::{Duration, Instant};

    use mousecraft_core::{
        Action, AppInfo, Button, Config, Disposition, Engine, InputEvent, OutputEvent, Timestamp,
        WheelAxis,
    };
    use mousecraft_platform::{BackendStatus, Control, DeviceDescriptor, Hooks};

    use crate::state::DaemonHooks;

    static UNIQUE: AtomicU64 = AtomicU64::new(0);

    #[derive(Default)]
    struct FakeState {
        refresh_count: usize,
        injected: Vec<Vec<OutputEvent>>,
        wake_count: usize,
        shutdown_count: usize,
        status: BackendStatus,
        devices: Vec<DeviceDescriptor>,
    }

    #[derive(Clone, Default)]
    struct FakeControl {
        state: Arc<Mutex<FakeState>>,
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
            self.snapshot().refresh_count += 1;
        }
        fn inject(&self, events: Vec<OutputEvent>) {
            self.snapshot().injected.push(events);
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
            self.snapshot().shutdown_count += 1;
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

    fn temp_dir(tag: &str) -> PathBuf {
        let n = UNIQUE.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "mousecraftd-handler-test-{}-{tag}-{n}",
            std::process::id()
        ))
    }

    fn fixture(
        config: Config,
        tag: &str,
    ) -> (Arc<Shared>, FakeControl, PathBuf, Arc<DaemonHandler>) {
        let dir = temp_dir(tag);
        let path = dir.join("config.toml");
        let shared = Shared::new(Engine::new(config), path.clone(), None);
        let control = FakeControl::new();
        shared.set_control(Arc::new(control.clone()));
        let handler = Arc::new(DaemonHandler::new(shared.clone()));
        (shared, control, dir, handler)
    }

    fn wait_until_capture_active(shared: &Shared) {
        let start = Instant::now();
        while !shared.capture.is_active() {
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "capture did not become active"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn hello_reports_version_and_rejects_other_protocols() {
        let (_shared, _control, _dir, handler) = fixture(Config::default(), "hello");
        assert_eq!(
            handler.handle(RequestBody::Hello {
                protocol: PROTOCOL_VERSION
            }),
            Ok(ResponseBody::Hello {
                protocol: PROTOCOL_VERSION,
                daemon_version: env!("CARGO_PKG_VERSION").to_string(),
            })
        );
        let rejected = handler
            .handle(RequestBody::Hello { protocol: 99 })
            .unwrap_err();
        assert_eq!(rejected.code, ErrorCode::Unsupported);
    }

    #[test]
    fn status_includes_config_and_backend_warnings() {
        let dir = temp_dir("status");
        let path = dir.join("config.toml");
        let shared = Shared::new(
            Engine::new(Config::default()),
            path,
            Some("bad config warning".into()),
        );
        let control = FakeControl::new();
        control.snapshot().status = BackendStatus {
            grabbed_devices: vec!["Mouse".into()],
            app_detection: true,
            warnings: vec!["backend warning".into()],
        };
        shared.set_control(Arc::new(control));
        let handler = DaemonHandler::new(shared);
        match handler.handle(RequestBody::GetStatus).unwrap() {
            ResponseBody::Status(status) => {
                assert_eq!(status.daemon_version, env!("CARGO_PKG_VERSION"));
                assert!(!status.paused);
                assert_eq!(status.active_profile, "Default");
                assert_eq!(status.active_layer, 1);
                assert_eq!(status.grabbed_devices, vec!["Mouse"]);
                assert!(status.app_detection);
                assert_eq!(
                    status.warnings,
                    vec!["bad config warning", "backend warning"]
                );
                assert_eq!(status.config_error.as_deref(), Some("bad config warning"));
            }
            other => panic!("unexpected response {other:?}"),
        }
    }

    #[test]
    fn successful_set_config_clears_config_error() {
        let dir = temp_dir("clear-error");
        let path = dir.join("config.toml");
        let shared = Shared::new(
            Engine::new(Config::default()),
            path,
            Some("could not load config".into()),
        );
        let control = FakeControl::new();
        shared.set_control(Arc::new(control));
        let handler = DaemonHandler::new(shared);

        match handler.handle(RequestBody::GetStatus).unwrap() {
            ResponseBody::Status(status) => {
                assert_eq!(
                    status.config_error.as_deref(),
                    Some("could not load config")
                );
                assert_eq!(status.warnings, vec!["could not load config"]);
            }
            other => panic!("unexpected response {other:?}"),
        }
        assert_eq!(
            handler.handle(RequestBody::SetConfig {
                config: Config::default()
            }),
            Ok(ResponseBody::Ok)
        );
        match handler.handle(RequestBody::GetStatus).unwrap() {
            ResponseBody::Status(status) => {
                assert_eq!(status.config_error, None);
                assert!(status.warnings.is_empty());
            }
            other => panic!("unexpected response {other:?}"),
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_set_config_has_no_side_effects() {
        let initial = config_with_back_button();
        let (shared, control, dir, handler) = fixture(initial.clone(), "invalid");
        let invalid = Config {
            version: 999,
            ..Config::default()
        };
        let error = handler
            .handle(RequestBody::SetConfig { config: invalid })
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidConfig);
        assert!(!shared.config_path.exists());
        assert_eq!(control.snapshot().refresh_count, 0);
        assert!(control.snapshot().injected.is_empty());
        let current = shared.engine.lock().unwrap().config().clone();
        assert_eq!(current, initial);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn valid_set_config_saves_applies_releases_and_refreshes() {
        let initial = config_with_back_button();
        let (shared, control, dir, handler) = fixture(initial, "valid");
        let mut hooks = DaemonHooks::new(shared.clone());
        let (disposition, events) = hooks.on_input(
            InputEvent::ButtonDown(Button::Back),
            Timestamp::from_micros(1),
        );
        assert_eq!(disposition, Disposition::Consume);
        assert_eq!(
            events,
            vec![OutputEvent::Button {
                button: Button::Right,
                pressed: true
            }]
        );

        let new_config = Config::default();
        assert_eq!(
            handler.handle(RequestBody::SetConfig {
                config: new_config.clone()
            }),
            Ok(ResponseBody::Ok)
        );
        assert_eq!(Config::load(&shared.config_path).unwrap(), new_config);
        assert_eq!(*shared.engine.lock().unwrap().config(), new_config);
        let state = control.snapshot();
        assert_eq!(state.refresh_count, 1);
        assert_eq!(
            state.injected,
            vec![vec![OutputEvent::Button {
                button: Button::Right,
                pressed: false
            }]]
        );
        drop(state);
        match handler.handle(RequestBody::GetConfig).unwrap() {
            ResponseBody::Config { config } => assert_eq!(config, new_config),
            other => panic!("unexpected response {other:?}"),
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn set_config_save_failure_does_not_apply() {
        let initial = config_with_back_button();
        let (shared, control, dir, handler) = fixture(initial.clone(), "savefail");
        std::fs::create_dir_all(&shared.config_path).unwrap();
        let error = match handler.handle(RequestBody::SetConfig {
            config: Config::default(),
        }) {
            Err(error) => error,
            Ok(other) => panic!("expected save error, got {other:?}"),
        };
        assert_eq!(error.code, ErrorCode::Io);
        assert_eq!(*shared.engine.lock().unwrap().config(), initial);
        assert_eq!(control.snapshot().refresh_count, 0);
        assert!(control.snapshot().injected.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn set_paused_releases_held_buttons_and_updates_status() {
        let initial = config_with_back_button();
        let (shared, control, dir, handler) = fixture(initial, "paused");
        let mut hooks = DaemonHooks::new(shared.clone());
        hooks.on_input(
            InputEvent::ButtonDown(Button::Back),
            Timestamp::from_micros(1),
        );

        assert_eq!(
            handler.handle(RequestBody::SetPaused { paused: true }),
            Ok(ResponseBody::Ok)
        );
        assert!(shared.engine.lock().unwrap().is_paused());
        let state = control.snapshot();
        assert_eq!(state.injected.len(), 1);
        assert_eq!(
            state.injected[0],
            vec![OutputEvent::Button {
                button: Button::Right,
                pressed: false
            }]
        );
        assert_eq!(state.wake_count, 1);
        drop(state);
        match handler.handle(RequestBody::GetStatus).unwrap() {
            ResponseBody::Status(status) => assert!(status.paused),
            other => panic!("unexpected response {other:?}"),
        }

        assert_eq!(
            handler.handle(RequestBody::SetPaused { paused: false }),
            Ok(ResponseBody::Ok)
        );
        assert!(!shared.engine.lock().unwrap().is_paused());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn list_devices_marks_grabbed_devices() {
        let (_shared, control, dir, handler) = fixture(Config::default(), "devices");
        {
            let mut state = control.snapshot();
            state.devices = vec![
                DeviceDescriptor {
                    name: "Mouse A".into(),
                    path: "/dev/input/event0".into(),
                    vendor_id: 1,
                    product_id: 2,
                    is_pointer: true,
                },
                DeviceDescriptor {
                    name: "Mouse B".into(),
                    path: "/dev/input/event1".into(),
                    vendor_id: 3,
                    product_id: 4,
                    is_pointer: true,
                },
            ];
            state.status.grabbed_devices = vec!["/dev/input/event0".into()];
        }
        let response = handler.handle(RequestBody::ListDevices).unwrap();
        match response {
            ResponseBody::Devices { devices } => {
                assert_eq!(devices.len(), 2);
                assert_eq!(devices[0].name, "Mouse A");
                assert!(devices[0].grabbed);
                assert!(!devices[1].grabbed);
                assert_eq!(devices[1].vendor_id, 3);
            }
            other => panic!("unexpected response {other:?}"),
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn recent_apps_returns_last_focused_apps() {
        let (shared, _control, dir, handler) = fixture(Config::default(), "recent");
        let mut hooks = DaemonHooks::new(shared);
        for process in ["firefox", "kitty"] {
            hooks.on_active_app(
                AppInfo {
                    process_name: process.into(),
                    window_class: None,
                    title: None,
                },
                Timestamp::default(),
            );
        }
        match handler.handle(RequestBody::RecentApps).unwrap() {
            ResponseBody::RecentApps { apps } => {
                assert_eq!(apps.len(), 2);
                assert_eq!(apps[0].process_name, "kitty");
                assert_eq!(apps[1].process_name, "firefox");
            }
            other => panic!("unexpected response {other:?}"),
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn capture_button_reports_next_press_without_acting() {
        let initial = config_with_back_button();
        let (shared, _control, dir, handler) = fixture(initial, "capture");
        let mut hooks = DaemonHooks::new(shared.clone());
        let capture_handler = handler.clone();
        let waiting = std::thread::spawn(move || {
            capture_handler.handle(RequestBody::CaptureButton { timeout_ms: 2000 })
        });
        wait_until_capture_active(&shared);
        let (disposition, events) = hooks.on_input(
            InputEvent::ButtonDown(Button::Back),
            Timestamp::from_micros(1),
        );
        assert_eq!(disposition, Disposition::Consume);
        assert!(events.is_empty());
        assert_eq!(
            waiting.join().unwrap().unwrap(),
            ResponseBody::Captured {
                button: Some(Button::Back)
            }
        );
        // Release of the captured press was not remembered by the engine.
        let (disposition, events) = hooks.on_input(
            InputEvent::ButtonUp(Button::Back),
            Timestamp::from_micros(2),
        );
        assert_eq!(disposition, Disposition::Pass);
        assert!(events.is_empty());
        // The next press behaves normally again.
        let (disposition, events) = hooks.on_input(
            InputEvent::ButtonDown(Button::Back),
            Timestamp::from_micros(3),
        );
        assert_eq!(disposition, Disposition::Consume);
        assert_eq!(
            events,
            vec![OutputEvent::Button {
                button: Button::Right,
                pressed: true
            }]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn capture_button_includes_wheel_and_times_out() {
        let initial = config_with_back_button();
        let (shared, _control, dir, handler) = fixture(initial, "capture-wheel");
        let mut hooks = DaemonHooks::new(shared.clone());
        let capture_handler = handler.clone();
        let waiting = std::thread::spawn(move || {
            capture_handler.handle(RequestBody::CaptureButton { timeout_ms: 2000 })
        });
        wait_until_capture_active(&shared);
        let (disposition, events) = hooks.on_input(
            InputEvent::Wheel {
                axis: WheelAxis::Vertical,
                delta: 120,
            },
            Timestamp::from_micros(1),
        );
        assert_eq!(disposition, Disposition::Consume);
        assert!(events.is_empty());
        assert_eq!(
            waiting.join().unwrap().unwrap(),
            ResponseBody::Captured {
                button: Some(Button::WheelUp)
            }
        );

        let start = Instant::now();
        assert_eq!(
            handler
                .handle(RequestBody::CaptureButton { timeout_ms: 25 })
                .unwrap(),
            ResponseBody::Captured { button: None }
        );
        assert!(start.elapsed() >= Duration::from_millis(15));
        assert!(!shared.capture.is_active());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn concurrent_capture_returns_busy() {
        let initial = config_with_back_button();
        let (shared, _control, dir, handler) = fixture(initial, "capture-busy");
        let mut hooks = DaemonHooks::new(shared.clone());
        let capture_handler = handler.clone();
        let waiting = std::thread::spawn(move || {
            capture_handler.handle(RequestBody::CaptureButton { timeout_ms: 2000 })
        });
        wait_until_capture_active(&shared);
        let error = handler
            .handle(RequestBody::CaptureButton { timeout_ms: 100 })
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Busy);
        hooks.on_input(InputEvent::ButtonDown(Button::Back), Timestamp::default());
        assert_eq!(
            waiting.join().unwrap().unwrap(),
            ResponseBody::Captured {
                button: Some(Button::Back)
            }
        );
        assert!(!shared.capture.is_active());
        let _ = std::fs::remove_dir_all(dir);
    }
}
