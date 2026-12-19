use super::*;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use mousecraft_core::config::KeyMode;
use mousecraft_core::{
    Action, AppInfo, Button, Config, Disposition, Engine, InputEvent, Key, OutputEvent, Timestamp,
    WheelAxis,
};
use mousecraft_platform::{BackendStatus, Control, DeviceDescriptor, Hooks};

use crate::state::DaemonHooks;

static UNIQUE: AtomicU64 = AtomicU64::new(0);
static ENV_LOCK: Mutex<()> = Mutex::new(());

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

fn ctrl_hold_config() -> Config {
    let mut config = Config::default();
    config.profiles[0].layers[0].bindings.insert(
        Button::Back,
        Action::Keys {
            keys: vec![Key::Ctrl],
            mode: KeyMode::Hold,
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

struct Fixture {
    shared: Arc<Shared>,
    control: FakeControl,
    dir: PathBuf,
    handler: Arc<DaemonHandler>,
    hooks: Arc<Mutex<DaemonHooks>>,
}

fn fixture(config: Config, tag: &str) -> Fixture {
    let dir = temp_dir(tag);
    let path = dir.join("config.toml");
    let shared = Shared::new(Engine::new(config), path.clone(), None);
    let control = FakeControl::new();
    shared.set_control(Arc::new(control.clone()));
    let hooks = Arc::new(Mutex::new(DaemonHooks::new(shared.clone())));
    let handler = Arc::new(DaemonHandler::new(shared.clone(), hooks.clone()));
    Fixture {
        shared,
        control,
        dir,
        handler,
        hooks,
    }
}

fn request(handler: &DaemonHandler, body: RequestBody) -> Result<ResponseBody, IpcError> {
    handler.handle(ConnectionId(1), body)
}

fn request_on(
    handler: &DaemonHandler,
    conn: ConnectionId,
    body: RequestBody,
) -> Result<ResponseBody, IpcError> {
    handler.handle(conn, body)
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

fn wait_until_capture_inactive(shared: &Shared) {
    let start = Instant::now();
    while shared.capture.is_active() {
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "capture did not become inactive"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn hello_reports_version_and_rejects_other_protocols() {
    let f = fixture(Config::default(), "hello");
    assert_eq!(
        request(
            &f.handler,
            RequestBody::Hello {
                protocol: PROTOCOL_VERSION
            }
        ),
        Ok(ResponseBody::Hello {
            protocol: PROTOCOL_VERSION,
            daemon_version: env!("CARGO_PKG_VERSION").to_string(),
        })
    );
    let rejected = request(&f.handler, RequestBody::Hello { protocol: 99 }).unwrap_err();
    assert_eq!(rejected.code, ErrorCode::Unsupported);
    let _ = std::fs::remove_dir_all(f.dir);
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
    let hooks = Arc::new(Mutex::new(DaemonHooks::new(shared.clone())));
    let handler = DaemonHandler::new(shared, hooks);
    match request(&handler, RequestBody::GetStatus).unwrap() {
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
    let hooks = Arc::new(Mutex::new(DaemonHooks::new(shared.clone())));
    let handler = DaemonHandler::new(shared, hooks);

    match request(&handler, RequestBody::GetStatus).unwrap() {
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
        request(
            &handler,
            RequestBody::SetConfig {
                config: Config::default()
            }
        ),
        Ok(ResponseBody::Ok)
    );
    match request(&handler, RequestBody::GetStatus).unwrap() {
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
    let f = fixture(config_with_back_button(), "invalid");
    let initial = f.shared.engine.lock().unwrap().config().clone();
    let invalid = Config {
        version: 999,
        ..Config::default()
    };
    let error = request(&f.handler, RequestBody::SetConfig { config: invalid }).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidConfig);
    assert!(!f.shared.config_path.exists());
    assert_eq!(f.control.snapshot().refresh_count, 0);
    assert!(f.control.snapshot().injected.is_empty());
    assert_eq!(*f.shared.engine.lock().unwrap().config(), initial);
    let _ = std::fs::remove_dir_all(f.dir);
}

#[test]
fn valid_set_config_saves_applies_releases_and_refreshes() {
    let f = fixture(config_with_back_button(), "valid");
    let (disposition, events) = f.hooks.lock().unwrap().on_input(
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
        request(
            &f.handler,
            RequestBody::SetConfig {
                config: new_config.clone()
            }
        ),
        Ok(ResponseBody::Ok)
    );
    assert_eq!(Config::load(&f.shared.config_path).unwrap(), new_config);
    assert_eq!(*f.shared.engine.lock().unwrap().config(), new_config);
    let state = f.control.snapshot();
    assert_eq!(state.refresh_count, 1);
    assert_eq!(
        state.injected,
        vec![vec![OutputEvent::Button {
            button: Button::Right,
            pressed: false
        }]]
    );
    drop(state);
    match request(&f.handler, RequestBody::GetConfig).unwrap() {
        ResponseBody::Config { config } => assert_eq!(config, new_config),
        other => panic!("unexpected response {other:?}"),
    }
    let _ = std::fs::remove_dir_all(f.dir);
}

#[test]
fn set_config_save_failure_does_not_apply() {
    let f = fixture(config_with_back_button(), "savefail");
    let initial = f.shared.engine.lock().unwrap().config().clone();
    std::fs::create_dir_all(&f.shared.config_path).unwrap();
    let error = match request(
        &f.handler,
        RequestBody::SetConfig {
            config: Config::default(),
        },
    ) {
        Err(error) => error,
        Ok(other) => panic!("expected save error, got {other:?}"),
    };
    assert_eq!(error.code, ErrorCode::Io);
    assert_eq!(*f.shared.engine.lock().unwrap().config(), initial);
    assert_eq!(f.control.snapshot().refresh_count, 0);
    assert!(f.control.snapshot().injected.is_empty());
    let _ = std::fs::remove_dir_all(f.dir);
}

#[test]
fn set_paused_releases_held_buttons_and_updates_status() {
    let f = fixture(config_with_back_button(), "paused");
    f.hooks.lock().unwrap().on_input(
        InputEvent::ButtonDown(Button::Back),
        Timestamp::from_micros(1),
    );
    assert_eq!(
        request(&f.handler, RequestBody::SetPaused { paused: true }),
        Ok(ResponseBody::Ok)
    );
    assert!(f.shared.engine.lock().unwrap().is_paused());
    let state = f.control.snapshot();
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
    match request(&f.handler, RequestBody::GetStatus).unwrap() {
        ResponseBody::Status(status) => assert!(status.paused),
        other => panic!("unexpected response {other:?}"),
    }
    assert_eq!(
        request(&f.handler, RequestBody::SetPaused { paused: false }),
        Ok(ResponseBody::Ok)
    );
    assert!(!f.shared.engine.lock().unwrap().is_paused());
    let _ = std::fs::remove_dir_all(f.dir);
}

#[test]
fn list_devices_marks_grabbed_devices() {
    let f = fixture(Config::default(), "devices");
    {
        let mut state = f.control.snapshot();
        state.devices = vec![
            DeviceDescriptor {
                name: "Mouse A".into(),
                path: "/dev/input/event0".into(),
                vendor_id: 1,
                product_id: 2,
                is_pointer: true,
                is_key_node: false,
            },
            DeviceDescriptor {
                name: "Mouse B".into(),
                path: "/dev/input/event1".into(),
                vendor_id: 3,
                product_id: 4,
                is_pointer: true,
                is_key_node: false,
            },
            DeviceDescriptor {
                name: "Keyboard".into(),
                path: "/dev/input/event2".into(),
                vendor_id: 5,
                product_id: 6,
                is_pointer: false,
                is_key_node: false,
            },
        ];
        state.status.grabbed_devices = vec!["/dev/input/event0".into()];
    }
    match request(&f.handler, RequestBody::ListDevices).unwrap() {
        ResponseBody::Devices { devices } => {
            assert_eq!(devices.len(), 2);
            assert_eq!(devices[0].name, "Mouse A");
            assert!(devices[0].grabbed);
            assert!(!devices[1].grabbed);
            assert_eq!(devices[1].vendor_id, 3);
        }
        other => panic!("unexpected response {other:?}"),
    }
    let _ = std::fs::remove_dir_all(f.dir);
}

#[test]
fn recent_apps_returns_last_focused_apps() {
    let f = fixture(Config::default(), "recent");
    for process in ["firefox", "kitty"] {
        f.hooks.lock().unwrap().on_active_app(
            AppInfo {
                process_name: process.into(),
                window_class: None,
                title: None,
            },
            Timestamp::default(),
        );
    }
    match request(&f.handler, RequestBody::RecentApps).unwrap() {
        ResponseBody::RecentApps { apps } => {
            assert_eq!(apps.len(), 2);
            assert_eq!(apps[0].process_name, "kitty");
            assert_eq!(apps[1].process_name, "firefox");
        }
        other => panic!("unexpected response {other:?}"),
    }
    let _ = std::fs::remove_dir_all(f.dir);
}

#[test]
fn capture_button_reports_next_press_without_acting() {
    let f = fixture(config_with_back_button(), "capture");
    let capture_handler = f.handler.clone();
    let waiting = std::thread::spawn(move || {
        request_on(
            &capture_handler,
            ConnectionId(5),
            RequestBody::CaptureButton { timeout_ms: 2000 },
        )
    });
    wait_until_capture_active(&f.shared);
    let (disposition, events) = f.hooks.lock().unwrap().on_input(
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
    // The release of the captured press is also consumed, never reaching the OS.
    let (disposition, events) = f.hooks.lock().unwrap().on_input(
        InputEvent::ButtonUp(Button::Back),
        Timestamp::from_micros(2),
    );
    assert_eq!(disposition, Disposition::Consume);
    assert!(events.is_empty());
    // The next press behaves normally again.
    let (disposition, events) = f.hooks.lock().unwrap().on_input(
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
    let _ = std::fs::remove_dir_all(f.dir);
}

#[test]
fn capture_includes_wheel_and_times_out() {
    let f = fixture(config_with_back_button(), "capture-wheel");
    let capture_handler = f.handler.clone();
    let waiting = std::thread::spawn(move || {
        request_on(
            &capture_handler,
            ConnectionId(6),
            RequestBody::CaptureButton { timeout_ms: 2000 },
        )
    });
    wait_until_capture_active(&f.shared);
    let (disposition, events) = f.hooks.lock().unwrap().on_input(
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
        request(&f.handler, RequestBody::CaptureButton { timeout_ms: 25 }).unwrap(),
        ResponseBody::Captured { button: None }
    );
    assert!(start.elapsed() >= Duration::from_millis(15));
    assert!(!f.shared.capture.is_active());
    let _ = std::fs::remove_dir_all(f.dir);
}

#[test]
fn capture_started_while_button_is_held_does_not_capture_release() {
    let f = fixture(config_with_back_button(), "capture-held");
    let mut hooks = f.hooks.lock().unwrap();
    let (_, press) = hooks.on_input(
        InputEvent::ButtonDown(Button::Back),
        Timestamp::from_micros(1),
    );
    assert_eq!(
        press,
        vec![OutputEvent::Button {
            button: Button::Right,
            pressed: true
        }]
    );
    drop(hooks);

    let capture_handler = f.handler.clone();
    let waiting = std::thread::spawn(move || {
        request_on(
            &capture_handler,
            ConnectionId(7),
            RequestBody::CaptureButton { timeout_ms: 2000 },
        )
    });
    wait_until_capture_active(&f.shared);
    let (disposition, events) = f.hooks.lock().unwrap().on_input(
        InputEvent::ButtonUp(Button::Back),
        Timestamp::from_micros(2),
    );
    assert_eq!(disposition, Disposition::Consume);
    assert_eq!(
        events,
        vec![OutputEvent::Button {
            button: Button::Right,
            pressed: false
        }]
    );
    assert!(f.shared.capture.is_active());
    // Another button press is still captured.
    let (disposition, events) = f.hooks.lock().unwrap().on_input(
        InputEvent::ButtonDown(Button::Forward),
        Timestamp::from_micros(3),
    );
    assert_eq!(disposition, Disposition::Consume);
    assert!(events.is_empty());
    assert_eq!(
        waiting.join().unwrap().unwrap(),
        ResponseBody::Captured {
            button: Some(Button::Forward)
        }
    );
    let _ = std::fs::remove_dir_all(f.dir);
}

#[test]
fn concurrent_capture_returns_busy() {
    let f = fixture(config_with_back_button(), "capture-busy");
    let capture_handler = f.handler.clone();
    let waiting = std::thread::spawn(move || {
        request_on(
            &capture_handler,
            ConnectionId(8),
            RequestBody::CaptureButton { timeout_ms: 2000 },
        )
    });
    wait_until_capture_active(&f.shared);
    let error = request(&f.handler, RequestBody::CaptureButton { timeout_ms: 100 }).unwrap_err();
    assert_eq!(error.code, ErrorCode::Busy);
    f.hooks
        .lock()
        .unwrap()
        .on_input(InputEvent::ButtonDown(Button::Back), Timestamp::default());
    assert_eq!(
        waiting.join().unwrap().unwrap(),
        ResponseBody::Captured {
            button: Some(Button::Back)
        }
    );
    assert!(!f.shared.capture.is_active());
    let _ = std::fs::remove_dir_all(f.dir);
}

#[test]
fn disconnected_cancels_capture_and_clamps_long_timeout() {
    let f = fixture(config_with_back_button(), "capture-cancel");
    let capture_handler = f.handler.clone();
    let waiting = std::thread::spawn(move || {
        request_on(
            &capture_handler,
            ConnectionId(9),
            RequestBody::CaptureButton {
                timeout_ms: u32::MAX,
            },
        )
    });
    wait_until_capture_active(&f.shared);
    // Disconnecting a different connection must not cancel this capture.
    f.handler.disconnected(ConnectionId(10));
    assert!(f.shared.capture.is_active());
    let start = Instant::now();
    f.handler.disconnected(ConnectionId(9));
    assert_eq!(
        waiting.join().unwrap().unwrap(),
        ResponseBody::Captured { button: None }
    );
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(!f.shared.capture.is_active());
    let _ = std::fs::remove_dir_all(f.dir);
}

#[test]
fn capture_request_after_disconnect_does_not_arm() {
    let f = fixture(config_with_back_button(), "capture-closed-conn");
    f.handler.disconnected(ConnectionId(55));
    let start = Instant::now();
    assert_eq!(
        request_on(
            &f.handler,
            ConnectionId(55),
            RequestBody::CaptureButton { timeout_ms: 30_000 }
        )
        .unwrap(),
        ResponseBody::Captured { button: None }
    );
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(!f.shared.capture.is_active());
    let _ = std::fs::remove_dir_all(f.dir);
}

#[test]
fn queued_capture_is_not_armed_after_client_disconnects() {
    let env = SocketEnv::new("capture-queued-closed");
    let f = fixture(ctrl_hold_config(), "capture-queued-closed");
    let _bus = mousecraft_ipc::serve(f.handler.clone()).unwrap();
    let mut raw = raw_connect(&env.path);
    let line = |id: u64| {
        format!("{{\"id\":{id},\"body\":{{\"type\":\"capture_button\",\"timeout_ms\":3000}}}}\n")
    };
    raw.write_all(format!("{}{}", line(1), line(2)).as_bytes())
        .unwrap();
    wait_until_capture_active(&f.shared);
    std::thread::sleep(Duration::from_millis(50));
    drop(raw);
    wait_until_capture_inactive(&f.shared);
    std::thread::sleep(Duration::from_millis(150));
    assert!(!f.shared.capture.is_active());
    let _ = std::fs::remove_dir_all(f.dir);
}

/// Backend semantics: the input thread holds the Hooks lock across `on_input` and
/// `Control::inject`. An IPC SetConfig must wait for the Hooks lock before releasing
/// held outputs, so its release cannot overtake the press.
#[test]
fn set_config_release_does_not_overtake_press_and_leave_ctrl_stuck() {
    let f = fixture(ctrl_hold_config(), "overtake");
    let (locked_tx, locked_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    let input_hooks = f.hooks.clone();
    let input_control = f.control.clone();
    let input = std::thread::spawn(move || {
        let mut hooks = input_hooks.lock().unwrap();
        let (_, press) = hooks.on_input(
            InputEvent::ButtonDown(Button::Back),
            Timestamp::from_micros(1),
        );
        locked_tx.send(()).unwrap();
        go_rx.recv().unwrap();
        input_control.inject(press);
        drop(hooks);
    });
    locked_rx.recv().unwrap();

    let set_handler = f.handler.clone();
    let setter = std::thread::spawn(move || {
        request(
            &set_handler,
            RequestBody::SetConfig {
                config: Config::default(),
            },
        )
    });
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        f.control.snapshot().injected.is_empty(),
        "SetConfig must wait for the Hooks lock before injecting releases"
    );
    go_tx.send(()).unwrap();
    input.join().unwrap();
    assert_eq!(setter.join().unwrap().unwrap(), ResponseBody::Ok);

    let injected = f.control.snapshot().injected.clone();
    assert_eq!(
        injected,
        vec![
            vec![OutputEvent::Key {
                key: Key::Ctrl,
                pressed: true
            }],
            vec![OutputEvent::Key {
                key: Key::Ctrl,
                pressed: false
            }],
        ]
    );
    let (disposition, events) = f.hooks.lock().unwrap().on_input(
        InputEvent::ButtonUp(Button::Back),
        Timestamp::from_micros(2),
    );
    assert_eq!(disposition, Disposition::Consume);
    assert!(events.is_empty());
    let _ = std::fs::remove_dir_all(f.dir);
}

struct SocketEnv {
    _guard: std::sync::MutexGuard<'static, ()>,
    path: String,
}

impl SocketEnv {
    fn new(tag: &str) -> Self {
        let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let n = UNIQUE.fetch_add(1, Ordering::Relaxed);
        #[cfg(unix)]
        let path = {
            let dir = std::env::temp_dir().join(format!(
                "mousecraftd-ipc-test-{}-{tag}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            dir.join("mousecraft.sock").to_string_lossy().into_owned()
        };
        #[cfg(windows)]
        let path = format!(
            r"\\.\pipe\mousecraftd-test-{}-{tag}-{n}",
            std::process::id()
        );
        #[cfg(not(any(unix, windows)))]
        let path = format!("mousecraftd-test-{}-{tag}-{n}.sock", std::process::id());
        // SAFETY: environment tests are serialized with ENV_LOCK.
        unsafe {
            std::env::set_var("MOUSECRAFT_SOCKET", &path);
        }
        SocketEnv {
            _guard: guard,
            path,
        }
    }
}

impl Drop for SocketEnv {
    fn drop(&mut self) {
        // SAFETY: the ENV_LOCK guard is still held until after this drop body.
        unsafe {
            std::env::remove_var("MOUSECRAFT_SOCKET");
        }
        #[cfg(unix)]
        if let Some(parent) = std::path::Path::new(&self.path).parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }
}

fn raw_connect(path: &str) -> interprocess::local_socket::Stream {
    use interprocess::local_socket::{ConnectOptions, GenericFilePath, ToFsName as _};
    let name = path.to_fs_name::<GenericFilePath>().unwrap();
    ConnectOptions::new().name(name).connect_sync().unwrap()
}

#[test]
fn client_disconnect_cancels_armed_capture() {
    let env = SocketEnv::new("capture-disconnect");
    let f = fixture(ctrl_hold_config(), "capture-disconnect");
    let _bus = mousecraft_ipc::serve(f.handler.clone()).unwrap();
    let mut raw = raw_connect(&env.path);
    raw.write_all(b"{\"id\":1,\"body\":{\"type\":\"capture_button\",\"timeout_ms\":4000000000}}\n")
        .unwrap();
    wait_until_capture_active(&f.shared);
    drop(raw);
    wait_until_capture_inactive(&f.shared);
    // The press is not swallowed for the gone client: it reaches the engine.
    let (disposition, events) = f.hooks.lock().unwrap().on_input(
        InputEvent::ButtonDown(Button::Back),
        Timestamp::from_micros(1),
    );
    assert_eq!(disposition, Disposition::Consume);
    assert_eq!(
        events,
        vec![OutputEvent::Key {
            key: Key::Ctrl,
            pressed: true
        }]
    );
    let _ = std::fs::remove_dir_all(f.dir);
}

#[test]
fn client_request_deadline_cancels_armed_capture() {
    let _env = SocketEnv::new("capture-deadline");
    let f = fixture(ctrl_hold_config(), "capture-deadline");
    let _bus = mousecraft_ipc::serve(f.handler.clone()).unwrap();
    let mut client = mousecraft_ipc::Client::connect().unwrap();
    client.set_timeout(Some(Duration::from_millis(150)));
    let start = Instant::now();
    let error = client
        .request(RequestBody::CaptureButton { timeout_ms: 5000 })
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(2));
    wait_until_capture_inactive(&f.shared);
    let _ = std::fs::remove_dir_all(f.dir);
}
