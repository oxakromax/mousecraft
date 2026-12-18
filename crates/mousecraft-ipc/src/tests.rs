use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};

static TEST_LOCK: Mutex<()> = Mutex::new(());
static UNIQUE: AtomicU64 = AtomicU64::new(0);

fn sample_config() -> Config {
    let mut config = Config::default();
    config.profiles[0].layers[0]
        .bindings
        .insert(Button::Back, mousecraft_core::Action::Disabled);
    config.validate().unwrap();
    config
}

fn sample_status() -> Status {
    Status {
        daemon_version: "0.1.0".into(),
        paused: false,
        active_profile: "Default".into(),
        active_layer: 1,
        active_app: Some(AppInfo {
            process_name: "firefox".into(),
            window_class: Some("firefox".into()),
            title: Some("Example".into()),
        }),
        grabbed_devices: vec!["Mouse".into()],
        app_detection: true,
        warnings: vec!["warning".into()],
        config_error: Some("bad config".into()),
    }
}

fn sample_request_bodies() -> Vec<RequestBody> {
    vec![
        RequestBody::Hello {
            protocol: PROTOCOL_VERSION,
        },
        RequestBody::GetStatus,
        RequestBody::GetConfig,
        RequestBody::SetConfig {
            config: sample_config(),
        },
        RequestBody::SetPaused { paused: true },
        RequestBody::ListDevices,
        RequestBody::RecentApps,
        RequestBody::CaptureButton { timeout_ms: 500 },
        RequestBody::Subscribe,
    ]
}

fn sample_response_bodies() -> Vec<ResponseBody> {
    vec![
        ResponseBody::Hello {
            protocol: PROTOCOL_VERSION,
            daemon_version: "0.1.0".into(),
        },
        ResponseBody::Status(sample_status()),
        ResponseBody::Config {
            config: sample_config(),
        },
        ResponseBody::Ok,
        ResponseBody::Devices {
            devices: vec![DeviceInfo {
                name: "Mouse".into(),
                path: "/dev/input/event0".into(),
                vendor_id: 0x1234,
                product_id: 0x5678,
                grabbed: true,
            }],
        },
        ResponseBody::RecentApps {
            apps: vec![AppInfo {
                process_name: "firefox".into(),
                window_class: None,
                title: None,
            }],
        },
        ResponseBody::Captured {
            button: Some(Button::Back),
        },
        ResponseBody::Captured { button: None },
    ]
}

#[test]
fn request_and_response_bodies_roundtrip_json() {
    for body in sample_request_bodies() {
        let text = serde_json::to_string(&body).unwrap();
        let parsed: RequestBody = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, body, "round-trip failed for {text}");
    }
    for body in sample_response_bodies() {
        let text = serde_json::to_string(&body).unwrap();
        let parsed: ResponseBody = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, body, "round-trip failed for {text}");
    }
    for code in [
        ErrorCode::InvalidConfig,
        ErrorCode::Io,
        ErrorCode::Unsupported,
        ErrorCode::BadRequest,
        ErrorCode::Busy,
        ErrorCode::Internal,
    ] {
        let error = IpcError {
            code,
            message: "failure".into(),
        };
        let text = serde_json::to_string(&error).unwrap();
        let parsed: IpcError = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, error);
    }
    let mut value = serde_json::to_value(sample_status()).unwrap();
    value.as_object_mut().unwrap().remove("config_error");
    let old_status: Status = serde_json::from_value(value).unwrap();
    assert_eq!(old_status.config_error, None);
}

#[test]
fn events_and_messages_roundtrip_json() {
    let events = [
        Event::Status(sample_status()),
        Event::ActiveApp {
            app: AppInfo {
                process_name: "kitty".into(),
                window_class: Some("kitty".into()),
                title: Some("shell".into()),
            },
        },
        Event::ConfigChanged,
    ];
    for event in events {
        let text = serde_json::to_string(&event).unwrap();
        let parsed: Event = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, event);
    }
    let request = Request {
        id: 42,
        body: RequestBody::GetStatus,
    };
    let text = serde_json::to_string(&request).unwrap();
    assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), request);
    for message in [
        ServerMessage::Response {
            id: 42,
            result: Ok(ResponseBody::Ok),
        },
        ServerMessage::Response {
            id: 42,
            result: Err(IpcError {
                code: ErrorCode::BadRequest,
                message: "bad".into(),
            }),
        },
        ServerMessage::Event {
            event: Event::ConfigChanged,
        },
    ] {
        let text = serde_json::to_string(&message).unwrap();
        assert_eq!(
            serde_json::from_str::<ServerMessage>(&text).unwrap(),
            message
        );
    }
    let id = ConnectionId(7);
    assert_eq!(format!("{id:?}"), "ConnectionId(7)");
}

fn unique_socket_path(tag: &str) -> String {
    let n = UNIQUE.fetch_add(1, Ordering::Relaxed);
    #[cfg(unix)]
    {
        let dir = std::env::temp_dir().join(format!(
            "mousecraft-ipc-test-{}-{tag}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("mousecraft.sock").to_string_lossy().into_owned()
    }
    #[cfg(windows)]
    {
        format!(r"\\.\pipe\mousecraft-test-{}-{tag}-{n}", std::process::id())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = tag;
        format!("mousecraft-test-{}-{n}.sock", std::process::id())
    }
}

struct SocketEnv {
    _guard: std::sync::MutexGuard<'static, ()>,
    path: String,
}

impl SocketEnv {
    fn new(tag: &str) -> Self {
        let guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = unique_socket_path(tag);
        // SAFETY: all tests that touch environment variables hold TEST_LOCK.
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
        // SAFETY: the TEST_LOCK guard is still held until after this drop body.
        unsafe {
            std::env::remove_var("MOUSECRAFT_SOCKET");
        }
        #[cfg(unix)]
        if let Some(parent) = std::path::Path::new(&self.path).parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }
}

struct TestHandler;

impl RequestHandler for TestHandler {
    fn handle(&self, _conn: ConnectionId, body: RequestBody) -> Result<ResponseBody, IpcError> {
        match body {
            RequestBody::Hello { protocol } => {
                if protocol == PROTOCOL_VERSION {
                    Ok(ResponseBody::Hello {
                        protocol: PROTOCOL_VERSION,
                        daemon_version: "test".into(),
                    })
                } else {
                    Err(IpcError {
                        code: ErrorCode::Unsupported,
                        message: format!("unsupported protocol {protocol}"),
                    })
                }
            }
            RequestBody::GetStatus => Ok(ResponseBody::Status(sample_status())),
            RequestBody::GetConfig => Ok(ResponseBody::Config {
                config: sample_config(),
            }),
            RequestBody::SetConfig { config } => {
                config.validate().map_err(|e| IpcError {
                    code: ErrorCode::InvalidConfig,
                    message: e.to_string(),
                })?;
                Ok(ResponseBody::Ok)
            }
            RequestBody::SetPaused { paused } => {
                let mut status = sample_status();
                status.paused = paused;
                Ok(ResponseBody::Status(status))
            }
            RequestBody::ListDevices => Ok(ResponseBody::Devices { devices: vec![] }),
            RequestBody::RecentApps => Ok(ResponseBody::RecentApps { apps: vec![] }),
            RequestBody::CaptureButton { timeout_ms } => Ok(ResponseBody::Captured {
                button: (timeout_ms > 0).then_some(Button::Forward),
            }),
            RequestBody::Subscribe => Ok(ResponseBody::Ok),
        }
    }
}

struct SlowStatusHandler {
    delay: Duration,
}

impl RequestHandler for SlowStatusHandler {
    fn handle(&self, conn: ConnectionId, body: RequestBody) -> Result<ResponseBody, IpcError> {
        if matches!(&body, RequestBody::GetStatus) {
            std::thread::sleep(self.delay);
        }
        RequestHandler::handle(&TestHandler, conn, body)
    }
}

fn raw_connect(path: &str) -> LocalSocketStream {
    let name = fs_name(path).unwrap();
    ConnectOptions::new().name(name).connect_sync().unwrap()
}

fn write_raw_request(stream: &mut LocalSocketStream, request: &Request) {
    write_json_line(stream, request).unwrap();
}

fn read_raw_message(
    stream: &mut LocalSocketStream,
    pending: &mut Vec<u8>,
) -> io::Result<Option<ServerMessage>> {
    loop {
        let line = match read_line_limited(stream, pending, None)? {
            Some(line) => line,
            None => return Ok(None),
        };
        match parse_server_message(&line)? {
            ServerMessage::Event { .. } => continue,
            message @ ServerMessage::Response { .. } => return Ok(Some(message)),
        }
    }
}

#[test]
fn client_server_roundtrip_over_real_socket() {
    let env = SocketEnv::new("roundtrip");
    let _bus = serve(Arc::new(TestHandler)).expect("serve should bind");
    let mut client = Client::connect().expect("client should connect");
    let result = client.request(RequestBody::GetStatus).unwrap().unwrap();
    assert_eq!(result, ResponseBody::Status(sample_status()));
    let result = client
        .request(RequestBody::SetPaused { paused: true })
        .unwrap()
        .unwrap();
    match result {
        ResponseBody::Status(status) => assert!(status.paused),
        other => panic!("unexpected response {other:?}"),
    }
    let timeout_ms = 10;
    client.set_timeout(Some(Duration::from_millis(u64::from(timeout_ms) + 2_000)));
    let result = client
        .request(RequestBody::CaptureButton { timeout_ms })
        .unwrap()
        .unwrap();
    assert_eq!(
        result,
        ResponseBody::Captured {
            button: Some(Button::Forward)
        }
    );
    assert_eq!(env.path, socket_name());
}

#[test]
fn client_timeout_returns_timed_out_and_disables_connection() {
    let _env = SocketEnv::new("timeout");
    let _bus = serve(Arc::new(SlowStatusHandler {
        delay: Duration::from_millis(700),
    }))
    .unwrap();
    let mut client = Client::connect().unwrap();
    client.set_timeout(Some(Duration::from_millis(50)));
    let start = Instant::now();
    let error = client.request(RequestBody::GetStatus).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_millis(600));
    let start = Instant::now();
    let error = client.request(RequestBody::GetStatus).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotConnected);
    assert!(start.elapsed() < Duration::from_millis(200));
}

#[test]
fn zero_timeout_is_rejected_without_poisoning_connection() {
    let _env = SocketEnv::new("zero-timeout");
    let _bus = serve(Arc::new(TestHandler)).unwrap();
    let mut client = Client::connect().unwrap();
    client.set_timeout(Some(Duration::ZERO));
    let error = client.request(RequestBody::GetStatus).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    client.set_timeout(None);
    let result = client.request(RequestBody::GetStatus).unwrap().unwrap();
    assert_eq!(result, ResponseBody::Status(sample_status()));
}

#[test]
fn request_deadline_is_per_request_not_per_received_event() {
    let _env = SocketEnv::new("deadline-events");
    let bus = serve(Arc::new(SlowStatusHandler {
        delay: Duration::from_millis(500),
    }))
    .unwrap();
    let mut client = Client::connect().unwrap();
    assert_eq!(
        client.request(RequestBody::Subscribe).unwrap().unwrap(),
        ResponseBody::Ok
    );
    client.set_timeout(Some(Duration::from_millis(120)));
    let publisher = {
        let bus = bus.clone();
        std::thread::spawn(move || {
            for _ in 0..30 {
                bus.publish(Event::ConfigChanged);
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };
    let start = Instant::now();
    let error = client.request(RequestBody::GetStatus).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_millis(400));
    let _ = publisher.join();
}

#[test]
fn subscribe_receives_events_and_recv_timeout_keeps_connection_usable() {
    let _env = SocketEnv::new("subscribe");
    let bus = serve(Arc::new(TestHandler)).unwrap();
    let client = Client::connect().unwrap();
    let mut subscription = client.subscribe().unwrap();
    assert_eq!(subscription.recv(Duration::from_millis(20)).unwrap(), None);
    bus.publish(Event::ConfigChanged);
    assert_eq!(
        subscription.recv(Duration::from_secs(1)).unwrap(),
        Some(Event::ConfigChanged)
    );
    assert_eq!(subscription.recv(Duration::from_millis(20)).unwrap(), None);
    let event = Event::ActiveApp {
        app: AppInfo {
            process_name: "kitty".into(),
            window_class: None,
            title: Some("shell".into()),
        },
    };
    bus.publish(event.clone());
    assert_eq!(
        subscription.recv(Duration::from_secs(1)).unwrap(),
        Some(event)
    );
}

#[test]
fn stale_socket_is_replaced() {
    #[cfg(unix)]
    {
        let env = SocketEnv::new("stale");
        let name = fs_name(&env.path).unwrap();
        drop(
            ListenerOptions::new()
                .name(name)
                .reclaim_name(false)
                .create_sync()
                .unwrap(),
        );
        assert!(std::path::Path::new(&env.path).exists());
        let _bus = serve(Arc::new(TestHandler)).expect("stale socket should be replaced");
        let mut client = Client::connect().expect("client should connect");
        let result = client.request(RequestBody::GetStatus).unwrap().unwrap();
        assert_eq!(result, ResponseBody::Status(sample_status()));
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&env.path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(std::path::Path::new(&format!("{}.lock", env.path)).exists());
    }
}

#[test]
fn second_serve_fails_with_addr_in_use_on_every_platform() {
    let _env = SocketEnv::new("second");
    let _first = serve(Arc::new(TestHandler)).expect("first serve should bind");
    let error = match serve(Arc::new(TestHandler)) {
        Ok(_) => panic!("second serve must fail"),
        Err(error) => error,
    };
    assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
}

#[cfg(unix)]
#[test]
fn non_socket_file_at_socket_path_is_a_clear_error() {
    let env = SocketEnv::new("not-socket");
    std::fs::write(&env.path, b"not a socket").unwrap();
    let error = match serve(Arc::new(TestHandler)) {
        Ok(_) => panic!("serve must fail on a regular file"),
        Err(error) => error,
    };
    assert_ne!(error.kind(), io::ErrorKind::AddrInUse);
    assert!(
        error.to_string().contains("not a socket"),
        "unexpected error: {error}"
    );
}

#[test]
fn unknown_request_type_gets_bad_request_and_connection_continues() {
    let env = SocketEnv::new("bad-request");
    let _bus = serve(Arc::new(TestHandler)).unwrap();
    let mut stream = raw_connect(&env.path);
    let mut pending = Vec::new();
    stream
        .write_all(b"{\"id\":5,\"body\":{\"type\":\"from_the_future\"}}\n")
        .unwrap();
    match read_raw_message(&mut stream, &mut pending)
        .unwrap()
        .unwrap()
    {
        ServerMessage::Response { id, result } => {
            assert_eq!(id, 5);
            match result {
                Err(error) => assert_eq!(error.code, ErrorCode::BadRequest),
                Ok(other) => panic!("expected BadRequest, got {other:?}"),
            }
        }
        other => panic!("unexpected message {other:?}"),
    }
    write_raw_request(
        &mut stream,
        &Request {
            id: 6,
            body: RequestBody::GetStatus,
        },
    );
    match read_raw_message(&mut stream, &mut pending)
        .unwrap()
        .unwrap()
    {
        ServerMessage::Response { id, result } => {
            assert_eq!(id, 6);
            assert_eq!(result, Ok(ResponseBody::Status(sample_status())));
        }
        other => panic!("unexpected message {other:?}"),
    }
}

#[test]
fn unparseable_line_closes_connection() {
    let env = SocketEnv::new("unparseable");
    let _bus = serve(Arc::new(TestHandler)).unwrap();
    let mut stream = raw_connect(&env.path);
    stream.write_all(b"this is not json\n").unwrap();
    let mut pending = Vec::new();
    let result = read_raw_message(&mut stream, &mut pending);
    assert!(matches!(result, Ok(None) | Err(_)));
}

#[test]
fn oversized_line_is_rejected_even_when_padded_request_is_valid_json() {
    let env = SocketEnv::new("oversize");
    let _bus = serve(Arc::new(TestHandler)).unwrap();
    let mut stream = raw_connect(&env.path);
    let base = br#"{"id":1,"body":{"type":"get_status"}}"#;
    let mut line = base.to_vec();
    line.resize(MAX_LINE_BYTES + 1, b' ');
    line.push(b'\n');
    // A large write cannot complete on a pipe/socket once the server closes, so
    // spawn a writer and read the result of the request on the same stream.
    let mut pending = Vec::new();
    let _ = stream.write_all(&line);
    let result = read_raw_message(&mut stream, &mut pending);
    assert!(
        matches!(result, Ok(None) | Err(_)),
        "oversized valid request must be rejected, got {result:?}"
    );
}

#[test]
fn line_of_exactly_max_bytes_is_accepted() {
    let env = SocketEnv::new("exact-limit");
    let _bus = serve(Arc::new(TestHandler)).unwrap();
    let mut stream = raw_connect(&env.path);
    let base = br#"{"id":2,"body":{"type":"get_status"}}"#;
    let mut line = base.to_vec();
    line.resize(MAX_LINE_BYTES, b' ');
    line.push(b'\n');
    stream.write_all(&line).unwrap();
    let mut pending = Vec::new();
    match read_raw_message(&mut stream, &mut pending)
        .unwrap()
        .unwrap()
    {
        ServerMessage::Response { id, result } => {
            assert_eq!(id, 2);
            assert_eq!(result, Ok(ResponseBody::Status(sample_status())));
        }
        other => panic!("unexpected message {other:?}"),
    }
}

#[test]
fn slow_subscriber_is_dropped_without_blocking_others() {
    let bus = EventBus::new();
    let (slow_tx, slow_rx) = mpsc::sync_channel(2);
    let slow_closed = Arc::new(AtomicBool::new(false));
    let slow_dropped = Arc::new(AtomicBool::new(false));
    let dropped_flag = slow_dropped.clone();
    let slow_id = bus.subscribe(
        slow_tx,
        slow_closed.clone(),
        Arc::new(move || dropped_flag.store(true, Ordering::SeqCst)),
    );
    let (fast_tx, fast_rx) = mpsc::sync_channel(16);
    let fast_closed = Arc::new(AtomicBool::new(false));
    let fast_id = bus.subscribe(fast_tx, fast_closed.clone(), Arc::new(|| {}));

    bus.publish(Event::ConfigChanged);
    bus.publish(Event::ConfigChanged);
    bus.publish(Event::ConfigChanged);

    assert!(slow_closed.load(Ordering::Acquire));
    assert!(!fast_closed.load(Ordering::Acquire));
    assert_eq!(
        {
            let subscribers = bus.inner.subscribers.lock().unwrap();
            subscribers.iter().map(|s| s.id).collect::<Vec<_>>()
        },
        vec![fast_id]
    );
    assert_ne!(slow_id, fast_id);
    let start = Instant::now();
    while !slow_dropped.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(slow_dropped.load(Ordering::SeqCst));
    assert_eq!(
        slow_rx.try_recv().unwrap(),
        ServerMessage::Event {
            event: Event::ConfigChanged
        }
    );
    assert_eq!(
        slow_rx.try_recv().unwrap(),
        ServerMessage::Event {
            event: Event::ConfigChanged
        }
    );
    assert!(slow_rx.try_iter().next().is_none());
    let received: Vec<_> = fast_rx.try_iter().collect();
    assert_eq!(received.len(), 3);
}

#[test]
fn serve_calls_disconnected_when_a_client_leaves() {
    struct DisconnectHandler {
        last_conn: Mutex<Option<ConnectionId>>,
        disconnected: Mutex<Vec<ConnectionId>>,
    }
    impl RequestHandler for DisconnectHandler {
        fn handle(&self, conn: ConnectionId, body: RequestBody) -> Result<ResponseBody, IpcError> {
            *self.last_conn.lock().unwrap() = Some(conn);
            RequestHandler::handle(&TestHandler, conn, body)
        }
        fn disconnected(&self, conn: ConnectionId) {
            self.disconnected.lock().unwrap().push(conn);
        }
    }

    let env = SocketEnv::new("disconnect");
    let handler = Arc::new(DisconnectHandler {
        last_conn: Mutex::new(None),
        disconnected: Mutex::new(Vec::new()),
    });
    let _bus = serve(handler.clone()).unwrap();
    {
        let mut client = Client::connect().unwrap();
        client.request(RequestBody::GetStatus).unwrap().unwrap();
    }
    let start = Instant::now();
    while handler.disconnected.lock().unwrap().is_empty()
        && start.elapsed() < Duration::from_secs(2)
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    let conn = handler.last_conn.lock().unwrap().unwrap();
    assert_eq!(*handler.disconnected.lock().unwrap(), vec![conn]);
    assert_eq!(env.path, socket_name());
}

struct TrackingDisconnectHandler {
    disconnected: Arc<AtomicUsize>,
}

impl RequestHandler for TrackingDisconnectHandler {
    fn handle(&self, conn: ConnectionId, body: RequestBody) -> Result<ResponseBody, IpcError> {
        RequestHandler::handle(&TestHandler, conn, body)
    }

    fn disconnected(&self, _conn: ConnectionId) {
        self.disconnected.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn dropping_clients_ends_reader_threads_and_frees_daemon_slots() {
    let _env = SocketEnv::new("drop-client");
    let disconnected = Arc::new(AtomicUsize::new(0));
    let handler = Arc::new(TrackingDisconnectHandler {
        disconnected: disconnected.clone(),
    });
    let _bus = serve(handler).unwrap();
    for i in 0..40 {
        let client = Client::connect().unwrap();
        drop(client);
        let start = Instant::now();
        while disconnected.load(Ordering::SeqCst) < i + 1 {
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "daemon did not notice client {} closing",
                i
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let mut client = Client::connect().unwrap();
    assert_eq!(
        client.request(RequestBody::GetStatus).unwrap().unwrap(),
        ResponseBody::Status(sample_status())
    );
}

#[test]
fn connection_limit_is_enforced() {
    let env = SocketEnv::new("limit");
    let _bus = serve(Arc::new(TestHandler)).unwrap();
    let mut streams = Vec::new();
    for i in 0..MAX_CONNECTIONS {
        let mut stream = raw_connect(&env.path);
        write_raw_request(
            &mut stream,
            &Request {
                id: i as u64,
                body: RequestBody::GetStatus,
            },
        );
        let mut pending = Vec::new();
        assert!(
            read_raw_message(&mut stream, &mut pending)
                .unwrap()
                .is_some()
        );
        streams.push(stream);
    }
    let mut refused = raw_connect(&env.path);
    let write_result = write_json_line(
        &mut refused,
        &Request {
            id: 999,
            body: RequestBody::GetStatus,
        },
    );
    if write_result.is_ok() {
        let mut pending = Vec::new();
        let result = read_raw_message(&mut refused, &mut pending);
        assert!(
            matches!(result, Ok(None) | Err(_)),
            "33rd connection should be refused, got {result:?}"
        );
    }
    drop(streams);
    std::thread::sleep(Duration::from_millis(50));
}

#[cfg(unix)]
#[test]
fn fallback_runtime_dir_is_per_user_and_private() {
    use std::os::unix::fs::PermissionsExt as _;

    let guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: environment tests are serialized with TEST_LOCK.
    unsafe {
        std::env::remove_var("MOUSECRAFT_SOCKET");
        std::env::remove_var("XDG_RUNTIME_DIR");
    }
    let name = socket_name();
    let expected = format!("/tmp/mousecraft-{}/mousecraft.sock", current_euid());
    assert_eq!(name, expected);
    // SAFETY: environment tests are serialized with TEST_LOCK.
    unsafe {
        std::env::set_var("XDG_RUNTIME_DIR", "/run/user/example");
    }
    assert_eq!(socket_name(), "/run/user/example/mousecraft.sock");
    // SAFETY: environment tests are serialized with TEST_LOCK.
    unsafe {
        std::env::remove_var("XDG_RUNTIME_DIR");
    }
    drop(guard);

    let n = UNIQUE.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "mousecraft-ipc-dir-test-{}-{n}",
        std::process::id()
    ));
    ensure_user_dir(&dir, current_euid()).unwrap();
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    verify_user_dir_if_present(&dir, current_euid()).unwrap();
    assert!(verify_user_dir_if_present(&dir, current_euid() + 1).is_err());

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(ensure_user_dir(&dir, current_euid()).is_err());
    let _ = std::fs::remove_dir_all(&dir);

    let link_dir = std::env::temp_dir().join(format!(
        "mousecraft-ipc-link-test-{}-{n}",
        std::process::id()
    ));
    let real = link_dir.with_extension("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(&real, &link_dir).unwrap();
    assert!(ensure_user_dir(&link_dir, current_euid()).is_err());
    let _ = std::fs::remove_file(&link_dir);
    let _ = std::fs::remove_dir_all(&real);
}

#[cfg(windows)]
#[test]
fn pipe_has_restricted_dacl_and_peer_check_works() {
    use std::os::windows::io::{AsHandle as _, AsRawHandle as _};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
        SE_FILE_OBJECT, SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};

    let _env = SocketEnv::new("dacl");
    let _bus = serve(Arc::new(TestHandler)).unwrap();
    let client = Client::connect().unwrap();
    let stream = client.conn.stream.lock().unwrap();
    let stream = stream.as_ref().expect("client stream is open");
    let handle = match &**stream {
        LocalSocketStream::NamedPipe(pipe) => pipe.as_handle().as_raw_handle(),
        #[allow(unreachable_patterns)]
        _ => panic!("expected a named pipe stream"),
    };
    // SAFETY: handle is valid while `client` is alive; all out pointers are valid.
    let text = unsafe {
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let mut last_error = 0;
        let mut found = false;
        for object_type in [SE_KERNEL_OBJECT, SE_FILE_OBJECT] {
            let error = GetSecurityInfo(
                handle,
                object_type,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            );
            if error == 0 && !sd.is_null() {
                found = true;
                break;
            }
            last_error = error;
            if !sd.is_null() {
                LocalFree(sd);
                sd = std::ptr::null_mut();
            }
        }
        assert!(found, "GetSecurityInfo failed: {last_error}");
        let mut raw: windows_sys::core::PWSTR = std::ptr::null_mut();
        let mut len: u32 = 0;
        assert_ne!(
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut raw,
                &mut len,
            ),
            0,
            "cannot serialize pipe DACL: {}",
            io::Error::last_os_error()
        );
        let slice = std::slice::from_raw_parts(raw, len as usize);
        let text = String::from_utf16_lossy(slice)
            .trim_end_matches('\0')
            .to_string();
        LocalFree(raw as *mut core::ffi::c_void);
        LocalFree(sd);
        text
    };
    use interprocess::os::windows::security_descriptor::AsSecurityDescriptorExt as _;
    let expected = pipe_security_descriptor()
        .unwrap()
        .serialize(DACL_SECURITY_INFORMATION, |s| s.to_string_lossy())
        .unwrap();
    assert_eq!(text, expected, "pipe DACL does not match the intended one");
    assert!(
        expected.contains("SY") || expected.contains("S-1-5-18"),
        "pipe DACL is missing SYSTEM: {expected}"
    );
    assert!(
        !text.contains("S-1-1-0") && !text.contains("WD"),
        "pipe DACL grants Everyone: {text}"
    );
}
