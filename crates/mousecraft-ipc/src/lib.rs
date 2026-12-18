//! Local IPC between the daemon (`mousecraftd`) and the settings app (`mousecraft`).
//!
//! Transport: a local socket from the `interprocess` crate — a Unix socket at
//! `$XDG_RUNTIME_DIR/mousecraft.sock` on Linux, the named pipe
//! `\\.\pipe\mousecraft-<username>` on Windows. Framing: one JSON object per line
//! (UTF-8, `\n`-terminated). The client sends a [`Request`] and reads [`ServerMessage`]s
//! until it gets the `Response` with the same `id`; `Event`s may arrive in between
//! once the client sent `Subscribe`.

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
pub fn socket_name() -> String {
    todo!("see module docs")
}

/// Blocking client used by the settings app (it runs these on a background thread).
pub struct Client {
    // private
}

impl Client {
    /// Connect and exchange `Hello`. Errors if the daemon is not running or speaks
    /// another protocol version.
    pub fn connect() -> std::io::Result<Self> {
        todo!()
    }

    pub fn request(
        &mut self,
        body: RequestBody,
    ) -> std::io::Result<Result<ResponseBody, IpcError>> {
        let _ = body;
        todo!()
    }
}

/// Daemon side. `handler` is called for every request, from the connection's thread.
/// Events pushed through the returned [`EventBus`] go to every subscribed connection.
pub trait RequestHandler: Send + Sync + 'static {
    fn handle(&self, body: RequestBody) -> Result<ResponseBody, IpcError>;
}

#[derive(Clone)]
pub struct EventBus {
    // private
}

impl EventBus {
    pub fn publish(&self, event: Event) {
        let _ = event;
        todo!()
    }
}

/// Bind the socket and serve on background threads. Fails if another daemon is
/// already listening (a stale Unix socket file with no listener is replaced).
pub fn serve(handler: std::sync::Arc<dyn RequestHandler>) -> std::io::Result<EventBus> {
    let _ = handler;
    todo!()
}
