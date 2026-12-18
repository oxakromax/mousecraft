//! Local IPC between the daemon (`mousecraftd`) and the settings app (`mousecraft`).
//!
//! Transport: a local socket from the `interprocess` crate — a Unix socket at
//! `$XDG_RUNTIME_DIR/mousecraft.sock` on Linux, the named pipe
//! `\\.\pipe\mousecraft-<username>` on Windows. Framing: one JSON object per line
//! (UTF-8, `\n`-terminated). The client sends a [`Request`] and reads [`ServerMessage`]s
//! until it gets the `Response` with the same `id`; `Event`s may arrive in between
//! once the client sent `Subscribe`.

use interprocess::local_socket::ToFsName as _;
use interprocess::local_socket::traits::{ListenerExt as _, Stream as _};
use mousecraft_core::{AppInfo, Button, Config};
use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Chosen by the client, echoed in the response.
    pub id: u64,
    pub body: RequestBody,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RequestBody {
    Hello {
        protocol: u32,
    },
    GetStatus,
    GetConfig,
    /// Validate, save to disk and apply. Fails without side effects if invalid.
    SetConfig {
        config: Config,
    },
    SetPaused {
        paused: bool,
    },
    ListDevices,
    /// Apps that had focus recently (most recent first, unique, at most 30).
    RecentApps,
    /// The next physical button press (wheel included) is reported in the response
    /// instead of being acted on. Times out after `timeout_ms` with `Captured(None)`.
    ///
    /// The client's request timeout must be larger than `timeout_ms`: callers should
    /// set it with [`Client::set_timeout`] to `timeout_ms + 2 s`.
    CaptureButton {
        timeout_ms: u32,
    },
    /// Start receiving `Event`s on this connection.
    Subscribe,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerMessage {
    Response {
        id: u64,
        result: Result<ResponseBody, IpcError>,
    },
    Event {
        event: Event,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseBody {
    Hello {
        protocol: u32,
        daemon_version: String,
    },
    Status(Status),
    Config {
        config: Config,
    },
    Ok,
    Devices {
        devices: Vec<DeviceInfo>,
    },
    RecentApps {
        apps: Vec<AppInfo>,
    },
    Captured {
        button: Option<Button>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcError {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidConfig,
    Io,
    Unsupported,
    BadRequest,
    Busy,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub daemon_version: String,
    pub paused: bool,
    pub active_profile: String,
    /// 1-based.
    pub active_layer: usize,
    pub active_app: Option<AppInfo>,
    /// Devices currently taken over (Linux) or `["All mice"]` (Windows).
    pub grabbed_devices: Vec<String>,
    /// Whether per-app profiles work in this session (e.g. false outside KDE on Linux).
    pub app_detection: bool,
    /// Human-readable problems, e.g. missing permissions on /dev/uinput.
    pub warnings: Vec<String>,
    /// Set when the config file exists but could not be loaded or validated (the
    /// daemon is then running the default config). Cleared after a successful
    /// `SetConfig`; `None` otherwise.
    #[serde(default)]
    pub config_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub name: String,
    /// `/dev/input/eventN` on Linux; empty on Windows.
    pub path: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub grabbed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Status(Status),
    ActiveApp { app: AppInfo },
    ConfigChanged,
}

/// Socket/pipe name for the current user.
///
/// The `MOUSECRAFT_SOCKET` environment variable overrides the default path
/// (used by tests and by users who need a custom runtime directory).
pub fn socket_name() -> String {
    if let Ok(overridden) = std::env::var("MOUSECRAFT_SOCKET")
        && !overridden.is_empty()
    {
        return overridden;
    }
    #[cfg(unix)]
    {
        let dir = std::env::var("XDG_RUNTIME_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        dir.join("mousecraft.sock").to_string_lossy().into_owned()
    }
    #[cfg(windows)]
    {
        let user = std::env::var("USERNAME")
            .or_else(|_| std::env::var("USER"))
            .unwrap_or_else(|_| "user".to_string());
        format!(r"\\.\pipe\mousecraft-{user}")
    }
    #[cfg(not(any(unix, windows)))]
    {
        "mousecraft.sock".to_string()
    }
}

/// Maximum payload of one JSON line (not counting the trailing newline).
const MAX_LINE_BYTES: usize = 1024 * 1024;
const READ_CHUNK_BYTES: usize = 8192;
/// Capacity of the per-connection outbound queue (responses + events).
const CONNECTION_QUEUE_CAPACITY: usize = 64;
const CONNECTION_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(100);
const CONNECTION_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

fn invalid_data(message: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message.into())
}

fn line_too_long() -> std::io::Error {
    invalid_data(format!("message line exceeds {MAX_LINE_BYTES} bytes"))
}

/// Read one newline-terminated line of at most [`MAX_LINE_BYTES`] bytes.
///
/// `pending` keeps bytes read past the previous line across calls. When
/// `closed` is `Some`, read timeouts are expected and the loop keeps waiting
/// until either a full line arrives, the peer closes, or `closed` is set.
fn read_line_limited<R: std::io::Read>(
    reader: &mut R,
    pending: &mut Vec<u8>,
    closed: Option<&std::sync::atomic::AtomicBool>,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut chunk = [0u8; READ_CHUNK_BYTES];
    loop {
        if let Some(pos) = pending.iter().position(|&b| b == b'\n') {
            if pos > MAX_LINE_BYTES {
                return Err(line_too_long());
            }
            let mut line: Vec<u8> = pending.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(line));
        }
        if pending.len() > MAX_LINE_BYTES {
            return Err(line_too_long());
        }
        match reader.read(&mut chunk) {
            Ok(0) => {
                if pending.is_empty() {
                    return Ok(None);
                }
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "connection closed in the middle of a line",
                ));
            }
            Ok(n) => pending.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) && closed.is_some() =>
            {
                if closed.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire)) {
                    return Ok(None);
                }
            }
            Err(e) => return Err(e),
        }
    }
}

fn write_json_line<W: std::io::Write, T: serde::Serialize>(
    writer: &mut W,
    value: &T,
) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|e| invalid_data(format!("cannot serialize message: {e}")))?;
    bytes.push(b'\n');
    writer.write_all(&bytes)?;
    writer.flush()
}

fn parse_server_message(line: &[u8]) -> std::io::Result<ServerMessage> {
    serde_json::from_slice(line).map_err(|e| invalid_data(format!("invalid server message: {e}")))
}

const DEFAULT_CLIENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Blocking client used by the settings app (it runs these on a background thread).
pub struct Client {
    stream: interprocess::local_socket::Stream,
    next_id: u64,
    pending: Vec<u8>,
    timeout: Option<std::time::Duration>,
    usable: bool,
}

impl Client {
    /// Connect and exchange `Hello`. Errors if the daemon is not running or speaks
    /// another protocol version.
    pub fn connect() -> std::io::Result<Self> {
        let socket = socket_name();
        let name = socket
            .as_str()
            .to_fs_name::<interprocess::local_socket::GenericFilePath>()
            .map_err(|e| invalid_data(format!("invalid socket name {socket:?}: {e}")))?;
        let stream = interprocess::local_socket::ConnectOptions::new()
            .name(name)
            .connect_sync()?;
        let mut client = Client {
            stream,
            next_id: 1,
            pending: Vec::new(),
            timeout: Some(DEFAULT_CLIENT_TIMEOUT),
            usable: true,
        };
        client.apply_timeouts()?;
        match client.request(RequestBody::Hello {
            protocol: PROTOCOL_VERSION,
        })? {
            Ok(ResponseBody::Hello { protocol, .. }) if protocol == PROTOCOL_VERSION => Ok(client),
            Ok(ResponseBody::Hello { protocol, .. }) => Err(invalid_data(format!(
                "protocol version mismatch: daemon speaks {protocol}, client speaks {PROTOCOL_VERSION}"
            ))),
            Ok(other) => Err(invalid_data(format!(
                "unexpected response to Hello: {other:?}"
            ))),
            Err(error) => Err(std::io::Error::other(format!(
                "daemon rejected Hello: {}",
                error.message
            ))),
        }
    }

    /// Set the read/write timeout used for each request. The default is `Some(10 s)`.
    /// `None` disables the timeout.
    ///
    /// For a long-running request such as `CaptureButton { timeout_ms }` the timeout
    /// must be larger than `timeout_ms`; callers should set it to `timeout_ms + 2 s`.
    pub fn set_timeout(&mut self, timeout: Option<std::time::Duration>) {
        self.timeout = timeout;
        if self.usable {
            let _ = self.apply_timeouts();
        }
    }

    fn apply_timeouts(&self) -> std::io::Result<()> {
        self.stream.set_recv_timeout(self.timeout)?;
        self.stream.set_send_timeout(self.timeout)
    }

    pub fn request(
        &mut self,
        body: RequestBody,
    ) -> std::io::Result<Result<ResponseBody, IpcError>> {
        if !self.usable {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "IPC connection is no longer usable after a timeout",
            ));
        }
        if let Err(error) = self.apply_timeouts() {
            self.usable = false;
            return Err(error);
        }
        match self.request_inner(body) {
            Ok(result) => Ok(result),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                self.usable = false;
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("IPC request timed out: {error}"),
                ))
            }
            Err(error) => {
                self.usable = false;
                Err(error)
            }
        }
    }

    fn request_inner(
        &mut self,
        body: RequestBody,
    ) -> std::io::Result<Result<ResponseBody, IpcError>> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        write_json_line(&mut self.stream, &Request { id, body })?;
        loop {
            let Some(line) = read_line_limited(&mut self.stream, &mut self.pending, None)? else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "daemon closed the connection",
                ));
            };
            match parse_server_message(&line)? {
                ServerMessage::Event { .. } => continue,
                ServerMessage::Response {
                    id: response_id,
                    result,
                } => {
                    if response_id != id {
                        return Err(invalid_data(format!(
                            "response id {response_id} does not match request id {id}"
                        )));
                    }
                    return Ok(result);
                }
            }
        }
    }
}

/// Daemon side. `handler` is called for every request, from the connection's thread.
/// Events pushed through the returned [`EventBus`] go to every subscribed connection.
pub trait RequestHandler: Send + Sync + 'static {
    fn handle(&self, body: RequestBody) -> Result<ResponseBody, IpcError>;
}

struct Subscriber {
    id: u64,
    tx: std::sync::mpsc::SyncSender<ServerMessage>,
    closed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

struct EventBusInner {
    subscribers: std::sync::Mutex<Vec<Subscriber>>,
    next_id: std::sync::atomic::AtomicU64,
}

#[derive(Clone)]
pub struct EventBus {
    inner: std::sync::Arc<EventBusInner>,
}

impl EventBus {
    fn new() -> Self {
        EventBus {
            inner: std::sync::Arc::new(EventBusInner {
                subscribers: std::sync::Mutex::new(Vec::new()),
                next_id: std::sync::atomic::AtomicU64::new(1),
            }),
        }
    }

    fn subscribe(
        &self,
        tx: std::sync::mpsc::SyncSender<ServerMessage>,
        closed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> u64 {
        let id = self
            .inner
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut subscribers = self
            .inner
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        subscribers.push(Subscriber { id, tx, closed });
        id
    }

    fn unsubscribe(&self, id: u64) {
        let mut subscribers = self
            .inner
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        subscribers.retain(|subscriber| subscriber.id != id);
    }

    pub fn publish(&self, event: Event) {
        use std::sync::atomic::Ordering;
        use std::sync::mpsc::TrySendError;

        let mut subscribers = self
            .inner
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        subscribers.retain(|subscriber| {
            match subscriber.tx.try_send(ServerMessage::Event {
                event: event.clone(),
            }) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    log::warn!(
                        "dropping slow IPC subscriber {} because its event queue is full",
                        subscriber.id
                    );
                    subscriber.closed.store(true, Ordering::Release);
                    false
                }
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
    }
}

/// Bind the socket and serve on background threads. Fails if another daemon is
/// already listening (a stale Unix socket file with no listener is replaced).
pub fn serve(handler: std::sync::Arc<dyn RequestHandler>) -> std::io::Result<EventBus> {
    let listener = create_listener()?;
    let bus = EventBus::new();
    let accept_bus = bus.clone();
    std::thread::Builder::new()
        .name("mousecraft-ipc-accept".to_string())
        .spawn(move || {
            for connection in listener.incoming() {
                match connection {
                    Ok(stream) => {
                        let handler = handler.clone();
                        let bus = accept_bus.clone();
                        let spawned = std::thread::Builder::new()
                            .name("mousecraft-ipc-connection".to_string())
                            .spawn(move || handle_connection(stream, handler, bus));
                        if let Err(error) = spawned {
                            log::error!("cannot spawn IPC connection thread: {error}");
                        }
                    }
                    Err(error) => {
                        log::warn!("IPC accept failed: {error}");
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
            }
        })?;
    Ok(bus)
}

fn listener_options() -> interprocess::local_socket::ListenerOptions<'static> {
    let options = interprocess::local_socket::ListenerOptions::new().reclaim_name(true);
    #[cfg(unix)]
    let options = {
        use interprocess::os::unix::local_socket::ListenerOptionsExt as _;
        options.mode(0o600)
    };
    options
}

fn fs_name(path: &str) -> std::io::Result<interprocess::local_socket::Name<'_>> {
    path.to_fs_name::<interprocess::local_socket::GenericFilePath>()
        .map_err(|e| invalid_data(format!("invalid socket name {path:?}: {e}")))
}

fn create_listener() -> std::io::Result<interprocess::local_socket::Listener> {
    let socket = socket_name();
    let name = fs_name(&socket)?;
    let listener = match listener_options().name(name).create_sync() {
        Ok(listener) => listener,
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
            #[cfg(unix)]
            {
                if !stale_socket_can_be_replaced(&socket) {
                    return Err(error);
                }
                match std::fs::remove_file(&socket) {
                    Ok(()) => {}
                    Err(remove_error) if remove_error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(remove_error) => return Err(remove_error),
                }
                let name = fs_name(&socket)?;
                listener_options().name(name).create_sync()?
            }
            #[cfg(not(unix))]
            {
                return Err(error);
            }
        }
        Err(error) => return Err(error),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(listener)
}

#[cfg(unix)]
fn stale_socket_can_be_replaced(path: &str) -> bool {
    use std::os::unix::fs::FileTypeExt as _;

    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return true,
        Err(_) => return false,
    };
    if !metadata.file_type().is_socket() {
        return false;
    }
    socket_accepts_connection(path) == Some(false)
}

#[cfg(unix)]
fn socket_accepts_connection(path: &str) -> Option<bool> {
    use interprocess::local_socket::GenericFilePath;

    let name = path.to_fs_name::<GenericFilePath>().ok()?;
    match interprocess::local_socket::ConnectOptions::new()
        .name(name)
        .connect_sync()
    {
        Ok(_stream) => Some(true),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::TimedOut
            ) =>
        {
            Some(false)
        }
        Err(_) => None,
    }
}

fn handle_connection(
    stream: interprocess::local_socket::Stream,
    handler: std::sync::Arc<dyn RequestHandler>,
    bus: EventBus,
) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};

    let stream = Arc::new(stream);
    let _ = stream.set_recv_timeout(Some(CONNECTION_READ_TIMEOUT));
    let _ = stream.set_send_timeout(Some(CONNECTION_WRITE_TIMEOUT));

    let (tx, rx) = mpsc::sync_channel::<ServerMessage>(CONNECTION_QUEUE_CAPACITY);
    let closed = Arc::new(AtomicBool::new(false));

    let writer_stream = stream.clone();
    let writer_closed = closed.clone();
    let writer = std::thread::Builder::new()
        .name("mousecraft-ipc-writer".to_string())
        .spawn(move || {
            while !writer_closed.load(Ordering::Acquire) {
                match rx.recv_timeout(CONNECTION_READ_TIMEOUT) {
                    Ok(message) => {
                        if writer_closed.load(Ordering::Acquire) {
                            break;
                        }
                        if let Err(error) = write_json_line(&mut &*writer_stream, &message) {
                            log::debug!("IPC write failed: {error}");
                            writer_closed.store(true, Ordering::Release);
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .ok();

    let mut pending = Vec::new();
    let mut subscription: Option<u64> = None;
    loop {
        if closed.load(Ordering::Acquire) {
            break;
        }
        let line = match read_line_limited(&mut &*stream, &mut pending, Some(&closed)) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(error) => {
                log::debug!("IPC read failed: {error}");
                break;
            }
        };
        let request: Request = match serde_json::from_slice(&line) {
            Ok(request) => request,
            Err(error) => {
                log::warn!("invalid IPC request: {error}");
                break;
            }
        };
        let is_subscribe = matches!(request.body, RequestBody::Subscribe);
        let result = handler.handle(request.body);
        if is_subscribe && result.is_ok() && subscription.is_none() {
            subscription = Some(bus.subscribe(tx.clone(), closed.clone()));
        }
        let response = ServerMessage::Response {
            id: request.id,
            result,
        };
        match tx.try_send(response) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => {
                log::warn!("dropping IPC connection whose outbound queue is full");
                closed.store(true, Ordering::Release);
                break;
            }
            Err(mpsc::TrySendError::Disconnected(_)) => break,
        }
    }
    closed.store(true, Ordering::Release);
    if let Some(id) = subscription {
        bus.unsubscribe(id);
    }
    drop(tx);
    if let Some(writer) = writer {
        let _ = writer.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
        fn handle(&self, body: RequestBody) -> Result<ResponseBody, IpcError> {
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
        delay: std::time::Duration,
    }

    impl RequestHandler for SlowStatusHandler {
        fn handle(&self, body: RequestBody) -> Result<ResponseBody, IpcError> {
            if matches!(&body, RequestBody::GetStatus) {
                std::thread::sleep(self.delay);
            }
            RequestHandler::handle(&TestHandler, body)
        }
    }

    #[test]
    fn client_timeout_returns_timed_out_and_disables_connection() {
        let _env = SocketEnv::new("timeout");
        let _bus = serve(Arc::new(SlowStatusHandler {
            delay: std::time::Duration::from_millis(700),
        }))
        .unwrap();
        let mut client = Client::connect().unwrap();
        client.set_timeout(Some(std::time::Duration::from_millis(50)));
        let start = std::time::Instant::now();
        let error = client.request(RequestBody::GetStatus).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(start.elapsed() < std::time::Duration::from_millis(600));
        let start = std::time::Instant::now();
        let error = client.request(RequestBody::GetStatus).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotConnected);
        assert!(start.elapsed() < std::time::Duration::from_millis(200));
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
        client.set_timeout(Some(std::time::Duration::from_millis(
            u64::from(timeout_ms) + 2_000,
        )));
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
    fn stale_socket_is_replaced() {
        #[cfg(unix)]
        {
            use interprocess::local_socket::GenericFilePath;

            let env = SocketEnv::new("stale");
            let name = env.path.as_str().to_fs_name::<GenericFilePath>().unwrap();
            drop(
                interprocess::local_socket::ListenerOptions::new()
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
        }
    }

    #[test]
    fn second_serve_fails_while_first_is_running() {
        let _env = SocketEnv::new("second");
        let _first = serve(Arc::new(TestHandler)).expect("first serve should bind");
        let error = match serve(Arc::new(TestHandler)) {
            Ok(_) => panic!("second serve must fail"),
            Err(error) => error,
        };
        #[cfg(unix)]
        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
        let _ = error;
    }

    #[test]
    fn subscribe_receives_published_events() {
        let env = SocketEnv::new("subscribe");
        let bus = serve(Arc::new(TestHandler)).unwrap();
        let name = env
            .path
            .as_str()
            .to_fs_name::<interprocess::local_socket::GenericFilePath>()
            .unwrap();
        let mut stream = interprocess::local_socket::ConnectOptions::new()
            .name(name)
            .connect_sync()
            .unwrap();
        write_json_line(
            &mut stream,
            &Request {
                id: 7,
                body: RequestBody::Subscribe,
            },
        )
        .unwrap();
        let mut pending = Vec::new();
        let line = read_line_limited(&mut stream, &mut pending, None)
            .unwrap()
            .unwrap();
        match parse_server_message(&line).unwrap() {
            ServerMessage::Response { id, result } => {
                assert_eq!(id, 7);
                assert_eq!(result, Ok(ResponseBody::Ok));
            }
            other => panic!("unexpected message {other:?}"),
        }
        bus.publish(Event::ConfigChanged);
        let line = read_line_limited(&mut stream, &mut pending, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            parse_server_message(&line).unwrap(),
            ServerMessage::Event {
                event: Event::ConfigChanged
            }
        );
    }

    #[test]
    fn slow_subscriber_is_dropped_without_blocking_others() {
        let bus = EventBus::new();
        let (slow_tx, slow_rx) = mpsc::sync_channel(2);
        let slow_closed = Arc::new(AtomicBool::new(false));
        let slow_id = bus.subscribe(slow_tx, slow_closed.clone());
        let (fast_tx, fast_rx) = mpsc::sync_channel(16);
        let fast_closed = Arc::new(AtomicBool::new(false));
        let _fast_id = bus.subscribe(fast_tx, fast_closed.clone());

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
            vec![_fast_id]
        );
        assert_ne!(slow_id, _fast_id);
        // Slow queue holds the first two events; the third dropped the subscriber.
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
        // Fast subscriber got all three.
        let received: Vec<_> = fast_rx.try_iter().collect();
        assert_eq!(received.len(), 3);
    }

    #[test]
    fn oversized_line_is_rejected() {
        let env = SocketEnv::new("oversize");
        let _bus = serve(Arc::new(TestHandler)).unwrap();
        let name = env
            .path
            .as_str()
            .to_fs_name::<interprocess::local_socket::GenericFilePath>()
            .unwrap();
        let mut stream = interprocess::local_socket::ConnectOptions::new()
            .name(name)
            .connect_sync()
            .unwrap();
        let mut huge = vec![b'x'; MAX_LINE_BYTES + 1];
        huge.push(b'\n');
        let _ = stream.write_all(&huge);
        let mut pending = Vec::new();
        // Pin a read timeout so a broken server cannot hang the test.
        stream
            .set_recv_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let result = read_line_limited(&mut stream, &mut pending, None);
        assert!(result.is_err() || matches!(result, Ok(None)));
    }
}
