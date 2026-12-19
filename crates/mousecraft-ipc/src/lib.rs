//! Local IPC between the daemon (`mousecraftd`) and the settings app (`mousecraft`).
//!
//! Transport: a local socket from the `interprocess` crate — a Unix socket at
//! `$XDG_RUNTIME_DIR/mousecraft.sock` on Linux (or `/tmp/mousecraft-<uid>/mousecraft.sock`
//! when `XDG_RUNTIME_DIR` is unset, in a private 0700 directory owned by the current
//! user), the named pipe `\\.\pipe\mousecraft-<username>` on Windows. The
//! `MOUSECRAFT_SOCKET` environment variable overrides the path on both platforms.
//! Framing: one JSON object per line (UTF-8, `\n`-terminated, at most 1 MiB per
//! line). The client sends a [`Request`] and reads [`ServerMessage`]s until it gets
//! the `Response` with the same `id`; `Event`s may arrive in between once the client
//! sent `Subscribe`.
//!
//! Security: on Unix the socket is mode 0600, the server checks `SO_PEERCRED` and
//! drops connections from other users, the client checks the server's uid, and an
//! exclusive `flock` on `<socket>.lock` is held for the daemon's lifetime so two
//! daemons cannot race stale-socket replacement. On Windows the named pipe gets a
//! protected DACL granting only the current user's SID (and SYSTEM), and both sides
//! verify that the peer process belongs to the current user.
//!
//! Client timeouts: a [`Client`] runs a reader thread feeding complete lines into a
//! channel; each request has one deadline (default 10 s) rather than a per-read
//! timeout, so this works identically on Unix sockets and Windows named pipes.
//! A timed-out request returns an `io::Error` of kind `TimedOut`, the client closes
//! the connection, and later requests fail fast with `NotConnected`. Use
//! [`Client::subscribe`] to turn a client into a [`Subscription`] that receives
//! `Event`s with [`Subscription::recv`]; `request()` keeps skipping `Event`s.
//!
//! Server: at most 32 concurrent connections are served (extra connections are
//! dropped with a log line); each connection runs a reader, a worker that calls the
//! [`RequestHandler`], and a writer so events can be sent while a request is being
//! handled. A JSON line with a valid `id` but an unknown/invalid body receives a
//! `BadRequest` response; a line that is not valid JSON (or has no usable `id`)
//! closes the connection. On Windows an idle connection's reader thread stays
//! blocked until the client disconnects or the connection is closed.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use interprocess::local_socket::traits::{ListenerExt as _, StreamCommon as _};
use interprocess::local_socket::{
    ConnectOptions, GenericFilePath, Listener, ListenerOptions, Stream as LocalSocketStream,
    ToFsName as _,
};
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
    /// `timeout_ms` is clamped to 30 000 ms by the daemon. The client's request
    /// timeout must be larger than the effective `timeout_ms`: callers should set
    /// it with [`Client::set_timeout`] to `timeout_ms + 2 s`.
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
    /// Human-readable problems, e.g. missing permissions on /dev/uinput. When
    /// `config_error` is `Some`, the same message is also included here.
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

/// Identifies one accepted IPC connection for a [`RequestHandler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConnectionId(pub u64);

/// Maximum payload of one JSON line (not counting the trailing newline).
const MAX_LINE_BYTES: usize = 1024 * 1024;
const READ_CHUNK_BYTES: usize = 8192;
/// Capacity of the per-connection outbound queue (responses + events).
const CONNECTION_QUEUE_CAPACITY: usize = 64;
/// Bounded queue of pending requests per connection.
const REQUEST_QUEUE_CAPACITY: usize = 16;
/// Maximum number of concurrent connections.
const MAX_CONNECTIONS: usize = 32;
const DEFAULT_CLIENT_TIMEOUT: Duration = Duration::from_secs(10);
const CLIENT_READER_QUEUE_CAPACITY: usize = 64;
const WRITER_POLL_INTERVAL: Duration = Duration::from_millis(100);

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn line_too_long() -> io::Error {
    invalid_data(format!("message line exceeds {MAX_LINE_BYTES} bytes"))
}

fn not_connected() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        "IPC connection is no longer usable after a timeout or I/O error",
    )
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
        if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR")
            && !dir.is_empty()
        {
            return std::path::PathBuf::from(dir)
                .join("mousecraft.sock")
                .to_string_lossy()
                .into_owned();
        }
        fallback_runtime_dir()
            .join("mousecraft.sock")
            .to_string_lossy()
            .into_owned()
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

/// Resolve the socket path and, for the Unix fallback directory, make sure it is
/// private. `create_dir` is true for the server (create it 0700) and false for the
/// client (verify an existing directory, but do not create it).
fn prepare_socket_path(create_dir: bool) -> io::Result<String> {
    if let Ok(overridden) = std::env::var("MOUSECRAFT_SOCKET")
        && !overridden.is_empty()
    {
        return Ok(overridden);
    }
    #[cfg(unix)]
    {
        if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR")
            && !dir.is_empty()
        {
            return Ok(std::path::PathBuf::from(dir)
                .join("mousecraft.sock")
                .to_string_lossy()
                .into_owned());
        }
        let uid = current_euid();
        let dir = fallback_runtime_dir();
        if create_dir {
            ensure_user_dir(&dir, uid)?;
        } else {
            verify_user_dir_if_present(&dir, uid)?;
        }
        Ok(dir.join("mousecraft.sock").to_string_lossy().into_owned())
    }
    #[cfg(windows)]
    {
        let _ = create_dir;
        Ok(socket_name())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = create_dir;
        Ok(socket_name())
    }
}

#[cfg(unix)]
fn current_euid() -> u32 {
    // SAFETY: geteuid() has no preconditions.
    unsafe { libc::geteuid() }
}

#[cfg(unix)]
fn fallback_runtime_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(format!("/tmp/mousecraft-{}", current_euid()))
}

#[cfg(unix)]
fn check_user_dir(path: &std::path::Path, meta: &std::fs::Metadata, uid: u32) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    if !meta.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to use IPC runtime path {}: not a directory",
                path.display()
            ),
        ));
    }
    if meta.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to use IPC runtime directory {}: owned by uid {}, expected {}",
                path.display(),
                meta.uid(),
                uid
            ),
        ));
    }
    if meta.permissions().mode() & 0o777 != 0o700 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to use IPC runtime directory {}: mode {:04o}, expected 0700",
                path.display(),
                meta.permissions().mode() & 0o777
            ),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn ensure_user_dir(path: &std::path::Path, uid: u32) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};

    match std::fs::symlink_metadata(path) {
        Ok(meta) => check_user_dir(path, &meta, uid),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            let created = match builder.create(path) {
                Ok(()) => true,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
                Err(error) => return Err(error),
            };
            if created {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
            }
            let meta = std::fs::symlink_metadata(path)?;
            check_user_dir(path, &meta, uid)
        }
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn verify_user_dir_if_present(path: &std::path::Path, uid: u32) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => check_user_dir(path, &meta, uid),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn fs_name(path: &str) -> io::Result<interprocess::local_socket::Name<'_>> {
    path.to_fs_name::<GenericFilePath>()
        .map_err(|e| invalid_data(format!("invalid socket name {path:?}: {e}")))
}

/// Interrupt blocked reads/writes on a stream. On Unix this shuts down the socket;
/// on Windows it cancels pending named-pipe I/O and disconnects the pipe instance.
fn shutdown_stream(stream: &LocalSocketStream) {
    #[cfg(unix)]
    {
        use std::os::fd::{AsFd as _, AsRawFd as _};

        let LocalSocketStream::UdSocket(socket) = stream;
        let fd = socket.as_fd().as_raw_fd();
        // SAFETY: fd is a valid open socket for the duration of the call.
        unsafe {
            libc::shutdown(fd, libc::SHUT_RDWR);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::{AsHandle as _, AsRawHandle as _};
        use windows_sys::Win32::System::IO::CancelIoEx;
        use windows_sys::Win32::System::Pipes::DisconnectNamedPipe;

        let LocalSocketStream::NamedPipe(pipe) = stream;
        let handle = pipe.as_handle().as_raw_handle();
        // SAFETY: handle is a valid open pipe handle; null overlapped cancels all.
        unsafe {
            CancelIoEx(handle, std::ptr::null());
            DisconnectNamedPipe(handle);
        }
    }
}

fn verify_peer_credentials(stream: &LocalSocketStream) -> io::Result<()> {
    #[cfg(unix)]
    {
        let creds = stream.peer_creds()?;
        let peer_uid = creds.euid().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "cannot determine IPC peer uid",
            )
        })?;
        let our_uid = current_euid();
        if peer_uid != our_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("IPC peer uid {peer_uid} does not match current uid {our_uid}"),
            ));
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        let creds = stream.peer_creds()?;
        let peer_pid = creds.pid().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "cannot determine IPC peer process id",
            )
        })?;
        let peer_sid = process_user_sid_string(peer_pid)?;
        let our_sid = current_user_sid_string()?;
        if peer_sid != our_sid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("IPC peer user {peer_sid} does not match current user {our_sid}"),
            ));
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = stream;
        Ok(())
    }
}

#[cfg(windows)]
fn current_user_sid_string() -> io::Result<String> {
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    // SAFETY: GetCurrentProcess returns a pseudo handle valid for the process.
    token_user_sid_string(unsafe { GetCurrentProcess() })
}

#[cfg(windows)]
fn process_user_sid_string(pid: u32) -> io::Result<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    // SAFETY: OpenProcess with a query access right; no handle inheritance.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() || process == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let result = token_user_sid_string(process);
    // SAFETY: process is an owned handle returned by OpenProcess.
    unsafe {
        CloseHandle(process);
    }
    result
}

#[cfg(windows)]
fn token_user_sid_string(process: windows_sys::Win32::Foundation::HANDLE) -> io::Result<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::OpenProcessToken;

    // SAFETY: all pointers are valid for the duration of the calls; handles owned
    // here are closed before returning.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = (|| -> io::Result<String> {
            let mut needed: u32 = 0;
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
            if needed == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut buffer = vec![0u64; (needed as usize).div_ceil(std::mem::size_of::<u64>())];
            if GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let token_user = &*(buffer.as_ptr().cast::<TOKEN_USER>());
            let mut raw_sid: windows_sys::core::PWSTR = std::ptr::null_mut();
            if ConvertSidToStringSidW(token_user.User.Sid, &mut raw_sid) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut len = 0usize;
            while *raw_sid.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(raw_sid, len);
            let sid = String::from_utf16_lossy(slice);
            LocalFree(raw_sid as *mut core::ffi::c_void);
            Ok(sid)
        })();
        CloseHandle(token);
        result
    }
}

#[cfg(windows)]
fn pipe_security_descriptor()
-> io::Result<interprocess::os::windows::security_descriptor::SecurityDescriptor> {
    let sid = current_user_sid_string()?;
    let sddl = format!("D:P(A;;FA;;;{sid})(A;;FA;;;SY)");
    let wide = widestring::U16CString::from_str(&sddl).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "security descriptor string contains NUL",
        )
    })?;
    interprocess::os::windows::security_descriptor::SecurityDescriptor::deserialize(wide.as_ucstr())
}

fn listener_options() -> io::Result<ListenerOptions<'static>> {
    let options = ListenerOptions::new().reclaim_name(true);
    #[cfg(unix)]
    {
        use interprocess::os::unix::local_socket::ListenerOptionsExt as _;
        Ok(options.mode(0o600))
    }
    #[cfg(windows)]
    {
        use interprocess::os::windows::local_socket::ListenerOptionsExt as _;
        Ok(options.security_descriptor(pipe_security_descriptor()?))
    }
    #[cfg(not(any(unix, windows)))]
    {
        Ok(options)
    }
}

/// Read one newline-terminated line of at most [`MAX_LINE_BYTES`] bytes.
///
/// `pending` keeps bytes read past the previous line across calls. A blocking
/// reader is expected; interruptions are retried. Timeouts for the client are
/// enforced by `recv_timeout` on the reader thread's channel instead.
fn read_line_limited<R: Read>(
    reader: &mut R,
    pending: &mut Vec<u8>,
    closing: Option<&AtomicBool>,
) -> io::Result<Option<Vec<u8>>> {
    let mut chunk = [0u8; READ_CHUNK_BYTES];
    loop {
        if closing.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Ok(None);
        }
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
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "connection closed in the middle of a line",
                ));
            }
            Ok(n) => {
                if closing.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                    return Ok(None);
                }
                pending.extend_from_slice(&chunk[..n]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                if closing.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                    return Ok(None);
                }
                return Err(error);
            }
        }
    }
}

fn write_json_line<W: Write, T: Serialize>(writer: &mut W, value: &T) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|e| invalid_data(format!("cannot serialize message: {e}")))?;
    bytes.push(b'\n');
    writer.write_all(&bytes)?;
    writer.flush()
}

fn parse_server_message(line: &[u8]) -> io::Result<ServerMessage> {
    serde_json::from_slice(line).map_err(|e| invalid_data(format!("invalid server message: {e}")))
}

enum ParsedRequest {
    Request(Request),
    BadRequest { id: u64, message: String },
    Close,
}

fn parse_request_line(line: &[u8]) -> ParsedRequest {
    let value: serde_json::Value = match serde_json::from_slice(line) {
        Ok(value) => value,
        Err(_) => return ParsedRequest::Close,
    };
    let id = value.get("id").and_then(serde_json::Value::as_u64);
    match serde_json::from_value::<Request>(value) {
        Ok(request) => ParsedRequest::Request(request),
        Err(error) => match id {
            Some(id) => ParsedRequest::BadRequest {
                id,
                message: error.to_string(),
            },
            None => ParsedRequest::Close,
        },
    }
}

/// Shared low-level connection used by [`Client`] and [`Subscription`].
struct Connection {
    stream: Mutex<Option<Arc<LocalSocketStream>>>,
    lines: mpsc::Receiver<io::Result<Vec<u8>>>,
    closing: Arc<AtomicBool>,
    reader: Option<std::thread::JoinHandle<()>>,
    next_id: u64,
    timeout: Option<Duration>,
    usable: bool,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.close();
    }
}

impl Connection {
    fn connect() -> io::Result<Self> {
        let socket = prepare_socket_path(false)?;
        let name = fs_name(&socket)?;
        let stream = ConnectOptions::new().name(name).connect_sync()?;
        let stream = Arc::new(stream);
        if let Err(error) = verify_peer_credentials(&stream) {
            shutdown_stream(&stream);
            return Err(error);
        }
        let closing = Arc::new(AtomicBool::new(false));
        let (lines, reader) = spawn_client_reader(stream.clone(), closing.clone())?;
        Ok(Connection {
            stream: Mutex::new(Some(stream)),
            lines,
            closing,
            reader: Some(reader),
            next_id: 1,
            timeout: Some(DEFAULT_CLIENT_TIMEOUT),
            usable: true,
        })
    }

    fn close(&mut self) {
        self.usable = false;
        self.closing.store(true, Ordering::SeqCst);
        while self.lines.try_recv().is_ok() {}
        let stream = self
            .stream
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(stream) = stream {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                shutdown_stream(&stream);
                let finished = self
                    .reader
                    .as_ref()
                    .is_none_or(|reader| reader.is_finished());
                if finished || Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            drop(stream);
        }
        if let Some(reader) = self.reader.take() {
            if reader.is_finished() {
                let _ = reader.join();
            } else {
                // Do not block shutdown forever if the OS refused to cancel the read.
                drop(reader);
            }
        }
    }

    fn request(&mut self, body: RequestBody) -> io::Result<Result<ResponseBody, IpcError>> {
        if !self.usable {
            return Err(not_connected());
        }
        if self.timeout == Some(Duration::ZERO) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "request timeout must be greater than zero",
            ));
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let stream = self
            .stream
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(stream) = stream else {
            self.close();
            return Err(not_connected());
        };
        if let Err(error) = write_json_line(&mut &*stream, &Request { id, body }) {
            self.close();
            return Err(error);
        }
        drop(stream);
        let deadline = self.timeout.map(|timeout| Instant::now() + timeout);
        let result = self.read_response(id, deadline);
        match result {
            Ok(response) => Ok(response),
            Err(error) => {
                let timed_out = matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                );
                self.close();
                if timed_out {
                    Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("IPC request timed out: {error}"),
                    ))
                } else {
                    Err(error)
                }
            }
        }
    }

    fn read_response(
        &mut self,
        id: u64,
        deadline: Option<Instant>,
    ) -> io::Result<Result<ResponseBody, IpcError>> {
        loop {
            let line = match deadline {
                Some(deadline) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "IPC request timed out",
                        ));
                    }
                    match self
                        .lines
                        .recv_timeout(deadline.saturating_duration_since(now))
                    {
                        Ok(item) => item?,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "IPC request timed out",
                            ));
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "daemon closed the connection",
                            ));
                        }
                    }
                }
                None => match self.lines.recv() {
                    Ok(item) => item?,
                    Err(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "daemon closed the connection",
                        ));
                    }
                },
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

type ClientReader = (
    mpsc::Receiver<io::Result<Vec<u8>>>,
    std::thread::JoinHandle<()>,
);

fn spawn_client_reader(
    stream: Arc<LocalSocketStream>,
    closing: Arc<AtomicBool>,
) -> io::Result<ClientReader> {
    let (tx, rx) = mpsc::sync_channel(CLIENT_READER_QUEUE_CAPACITY);
    let reader = std::thread::Builder::new()
        .name("mousecraft-ipc-client-reader".to_string())
        .spawn(move || {
            let mut pending = Vec::new();
            loop {
                if closing.load(Ordering::Acquire) {
                    break;
                }
                let item = match read_line_limited(&mut &*stream, &mut pending, Some(&closing)) {
                    Ok(Some(line)) => Ok(line),
                    Ok(None) => {
                        if closing.load(Ordering::Acquire) {
                            break;
                        }
                        Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "daemon closed the connection",
                        ))
                    }
                    Err(error) => {
                        if closing.load(Ordering::Acquire) {
                            break;
                        }
                        Err(error)
                    }
                };
                let failed = item.is_err();
                if tx.send(item).is_err() || failed {
                    break;
                }
            }
        })?;
    Ok((rx, reader))
}

/// Blocking client used by the settings app (it runs these on a background thread).
///
/// Requests have a read/write deadline (default `Some(10 s)`). A timed-out request
/// returns `ErrorKind::TimedOut`, closes the connection, and later requests fail
/// fast with `ErrorKind::NotConnected`.
pub struct Client {
    conn: Connection,
}

impl Client {
    /// Connect and exchange `Hello`. Errors if the daemon is not running or speaks
    /// another protocol version.
    pub fn connect() -> io::Result<Self> {
        let mut client = Client {
            conn: Connection::connect()?,
        };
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
            Err(error) => Err(io::Error::other(format!(
                "daemon rejected Hello: {}",
                error.message
            ))),
        }
    }

    /// Set the deadline used for each request. The default is `Some(10 s)`;
    /// `None` disables the timeout.
    ///
    /// A zero duration is rejected: requests return `ErrorKind::InvalidInput`
    /// until a non-zero timeout (or `None`) is set. For a long-running request such
    /// as `CaptureButton { timeout_ms }` the timeout must be larger than
    /// `timeout_ms`; callers should set it to `timeout_ms + 2 s`.
    pub fn set_timeout(&mut self, timeout: Option<Duration>) {
        self.conn.timeout = timeout;
    }

    pub fn request(&mut self, body: RequestBody) -> io::Result<Result<ResponseBody, IpcError>> {
        self.conn.request(body)
    }

    /// A handle that closes this client's connection from another thread,
    /// unblocking a request in progress.
    pub fn cancel_handle(&self) -> io::Result<CancelHandle> {
        let stream = self
            .conn
            .stream
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or_else(not_connected)?;
        Ok(CancelHandle { stream })
    }

    /// Send `Subscribe` and turn this client into an event [`Subscription`].
    pub fn subscribe(mut self) -> io::Result<Subscription> {
        match self.conn.request(RequestBody::Subscribe)? {
            Ok(ResponseBody::Ok) => Ok(Subscription { conn: self.conn }),
            Ok(other) => Err(invalid_data(format!(
                "unexpected response to Subscribe: {other:?}"
            ))),
            Err(error) => Err(io::Error::other(format!(
                "daemon rejected Subscribe: {}",
                error.message
            ))),
        }
    }
}

/// Closes a [`Client`] connection from another thread.
#[derive(Clone)]
pub struct CancelHandle {
    stream: Arc<LocalSocketStream>,
}

impl CancelHandle {
    /// Stop the connection. A request waiting on it returns an I/O error.
    pub fn cancel(&self) {
        shutdown_stream(&self.stream);
    }
}

/// Event stream returned by [`Client::subscribe`].
pub struct Subscription {
    conn: Connection,
}

impl Subscription {
    /// Wait for the next event. Returns `Ok(None)` if `timeout` elapses without an
    /// event; the subscription remains usable in that case.
    pub fn recv(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
        if !self.conn.usable {
            return Err(not_connected());
        }
        match self.conn.lines.recv_timeout(timeout) {
            Ok(Ok(line)) => match parse_server_message(&line) {
                Ok(ServerMessage::Event { event }) => Ok(Some(event)),
                Ok(ServerMessage::Response { .. }) => {
                    self.conn.close();
                    Err(invalid_data("unexpected response on a subscription"))
                }
                Err(error) => {
                    self.conn.close();
                    Err(error)
                }
            },
            Ok(Err(error)) => {
                self.conn.close();
                Err(error)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.conn.close();
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "daemon closed the connection",
                ))
            }
        }
    }
}

/// Daemon side. `handler` is called for every request from the connection's worker
/// thread. Events pushed through the returned [`EventBus`] go to every subscribed
/// connection. [`RequestHandler::disconnected`] is called when a connection ends.
pub trait RequestHandler: Send + Sync + 'static {
    fn handle(&self, conn: ConnectionId, body: RequestBody) -> Result<ResponseBody, IpcError>;
    fn disconnected(&self, _conn: ConnectionId) {}
}

struct DropNotice {
    id: u64,
    closed: Arc<AtomicBool>,
    on_drop: Arc<dyn Fn() + Send + Sync>,
}

struct Subscriber {
    id: u64,
    tx: mpsc::SyncSender<ServerMessage>,
    closed: Arc<AtomicBool>,
    on_drop: Arc<dyn Fn() + Send + Sync>,
}

struct EventBusInner {
    subscribers: Mutex<Vec<Subscriber>>,
    next_id: AtomicU64,
    dropped_tx: mpsc::Sender<DropNotice>,
}

#[derive(Clone)]
pub struct EventBus {
    inner: Arc<EventBusInner>,
}

impl EventBus {
    fn new() -> Self {
        let (dropped_tx, dropped_rx) = mpsc::channel::<DropNotice>();
        let _ = std::thread::Builder::new()
            .name("mousecraft-ipc-reaper".to_string())
            .spawn(move || {
                while let Ok(notice) = dropped_rx.recv() {
                    log::warn!(
                        "dropping slow IPC subscriber {} because its event queue is full",
                        notice.id
                    );
                    notice.closed.store(true, Ordering::Release);
                    (notice.on_drop)();
                }
            });
        EventBus {
            inner: Arc::new(EventBusInner {
                subscribers: Mutex::new(Vec::new()),
                next_id: AtomicU64::new(1),
                dropped_tx,
            }),
        }
    }

    fn subscribe(
        &self,
        tx: mpsc::SyncSender<ServerMessage>,
        closed: Arc<AtomicBool>,
        on_drop: Arc<dyn Fn() + Send + Sync>,
    ) -> u64 {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let mut subscribers = self
            .inner
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        subscribers.push(Subscriber {
            id,
            tx,
            closed,
            on_drop,
        });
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

    /// Fan out `event` to every subscriber without blocking. This is called from the
    /// input hook path under the daemon's Hooks lock, so it only does `try_send` and
    /// never logs or performs blocking calls while holding the subscribers lock.
    pub fn publish(&self, event: Event) {
        let dropped = {
            let mut subscribers = self
                .inner
                .subscribers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut dropped = Vec::new();
            subscribers.retain(|subscriber| {
                match subscriber.tx.try_send(ServerMessage::Event {
                    event: event.clone(),
                }) {
                    Ok(()) => true,
                    Err(mpsc::TrySendError::Full(_)) => {
                        subscriber.closed.store(true, Ordering::Release);
                        dropped.push(DropNotice {
                            id: subscriber.id,
                            closed: subscriber.closed.clone(),
                            on_drop: subscriber.on_drop.clone(),
                        });
                        false
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => false,
                }
            });
            dropped
        };
        for notice in dropped {
            let _ = self.inner.dropped_tx.send(notice);
        }
    }
}

struct ActiveConnectionGuard(Arc<AtomicUsize>);

impl Drop for ActiveConnectionGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Bind the socket and serve on background threads. Fails if another daemon is
/// already listening (a stale Unix socket file with no listener is replaced).
pub fn serve(handler: Arc<dyn RequestHandler>) -> io::Result<EventBus> {
    let (listener, lock_file) = create_listener()?;
    let bus = EventBus::new();
    let accept_handler = handler.clone();
    let accept_bus = bus.clone();
    let active_connections = Arc::new(AtomicUsize::new(0));
    let next_connection_id = Arc::new(AtomicU64::new(1));
    std::thread::Builder::new()
        .name("mousecraft-ipc-accept".to_string())
        .spawn(move || {
            let _lock_file = lock_file;
            for connection in listener.incoming() {
                match connection {
                    Ok(stream) => {
                        let current = active_connections.fetch_add(1, Ordering::SeqCst);
                        if current >= MAX_CONNECTIONS {
                            active_connections.fetch_sub(1, Ordering::SeqCst);
                            log::warn!(
                                "refusing IPC connection: limit of {MAX_CONNECTIONS} active connections reached"
                            );
                            shutdown_stream(&stream);
                            continue;
                        }
                        let guard = ActiveConnectionGuard(active_connections.clone());
                        let connection_id = ConnectionId(
                            next_connection_id.fetch_add(1, Ordering::Relaxed),
                        );
                        let handler = accept_handler.clone();
                        let bus = accept_bus.clone();
                        let spawned = std::thread::Builder::new()
                            .name("mousecraft-ipc-connection".to_string())
                            .spawn(move || {
                                let _guard = guard;
                                handle_connection(stream, handler, bus, connection_id);
                            });
                        if let Err(error) = spawned {
                            log::error!("cannot spawn IPC connection thread: {error}");
                        }
                    }
                    Err(error) => {
                        log::warn!("IPC accept failed: {error}");
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        })?;
    Ok(bus)
}

fn create_listener() -> io::Result<(Listener, Option<std::fs::File>)> {
    let socket = prepare_socket_path(true)?;
    #[cfg(unix)]
    let lock_file = Some(acquire_socket_lock(&socket)?);
    #[cfg(not(unix))]
    let lock_file = None;

    let name = fs_name(&socket)?;
    let listener = match listener_options()?.name(name).create_sync() {
        Ok(listener) => listener,
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
            #[cfg(unix)]
            {
                match classify_socket_path(&socket) {
                    SocketPathState::Stale => {
                        match std::fs::remove_file(&socket) {
                            Ok(()) => {}
                            Err(remove_error) if remove_error.kind() == io::ErrorKind::NotFound => {
                            }
                            Err(remove_error) => return Err(remove_error),
                        }
                        let name = fs_name(&socket)?;
                        listener_options()?.name(name).create_sync()?
                    }
                    SocketPathState::NotSocket => {
                        return Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            format!("IPC socket path {socket} exists and is not a socket"),
                        ));
                    }
                    SocketPathState::Live => return Err(error),
                }
            }
            #[cfg(not(unix))]
            {
                return Err(error);
            }
        }
        #[cfg(windows)]
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("another mousecraftd is already listening on {socket}"),
            ));
        }
        Err(error) => return Err(error),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok((listener, lock_file))
}

#[cfg(unix)]
fn acquire_socket_lock(socket: &str) -> io::Result<std::fs::File> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    let lock_path = format!("{socket}.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)?;
    loop {
        // SAFETY: file owns a valid open file descriptor for the call.
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            return Ok(file);
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if error.kind() == io::ErrorKind::WouldBlock
            || error.raw_os_error() == Some(libc::EAGAIN)
            || error.raw_os_error() == Some(libc::EWOULDBLOCK)
        {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("another mousecraftd is already running (lock {lock_path} is held)"),
            ));
        }
        return Err(error);
    }
}

#[cfg(unix)]
enum SocketPathState {
    Stale,
    Live,
    NotSocket,
}

#[cfg(unix)]
fn classify_socket_path(path: &str) -> SocketPathState {
    use std::os::unix::fs::FileTypeExt as _;

    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return SocketPathState::Stale,
        Err(_) => return SocketPathState::Live,
    };
    if !metadata.file_type().is_socket() {
        return SocketPathState::NotSocket;
    }
    match socket_accepts_connection(path) {
        Some(false) => SocketPathState::Stale,
        _ => SocketPathState::Live,
    }
}

#[cfg(unix)]
fn socket_accepts_connection(path: &str) -> Option<bool> {
    let name = fs_name(path).ok()?;
    match ConnectOptions::new().name(name).connect_sync() {
        Ok(_stream) => Some(true),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::NotFound
                    | io::ErrorKind::TimedOut
            ) =>
        {
            Some(false)
        }
        Err(_) => None,
    }
}

fn handle_connection(
    stream: LocalSocketStream,
    handler: Arc<dyn RequestHandler>,
    bus: EventBus,
    conn_id: ConnectionId,
) {
    let stream = Arc::new(stream);
    if let Err(error) = verify_peer_credentials(&stream) {
        log::warn!("dropping IPC connection {conn_id:?}: {error}");
        shutdown_stream(&stream);
        handler.disconnected(conn_id);
        return;
    }

    let closed = Arc::new(AtomicBool::new(false));
    let (out_tx, out_rx) = mpsc::sync_channel::<ServerMessage>(CONNECTION_QUEUE_CAPACITY);
    let (req_tx, req_rx) = mpsc::sync_channel::<Request>(REQUEST_QUEUE_CAPACITY);
    let subscription: Arc<Mutex<Option<u64>>> = Arc::new(Mutex::new(None));

    let writer_stream = stream.clone();
    let writer_closed = closed.clone();
    let writer = std::thread::Builder::new()
        .name("mousecraft-ipc-writer".to_string())
        .spawn(move || {
            while !writer_closed.load(Ordering::Acquire) {
                match out_rx.recv_timeout(WRITER_POLL_INTERVAL) {
                    Ok(message) => {
                        if writer_closed.load(Ordering::Acquire) {
                            break;
                        }
                        if let Err(error) = write_json_line(&mut &*writer_stream, &message) {
                            log::debug!("IPC write to {conn_id:?} failed: {error}");
                            writer_closed.store(true, Ordering::Release);
                            shutdown_stream(&writer_stream);
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .ok();

    let worker_handler = handler.clone();
    let worker_bus = bus.clone();
    let worker_out = out_tx.clone();
    let worker_closed = closed.clone();
    let worker_stream = stream.clone();
    let worker_subscription = subscription.clone();
    let worker = std::thread::Builder::new()
        .name("mousecraft-ipc-worker".to_string())
        .spawn(move || {
            for request in req_rx {
                if worker_closed.load(Ordering::Acquire) {
                    break;
                }
                let is_subscribe = matches!(&request.body, RequestBody::Subscribe);
                let result = worker_handler.handle(conn_id, request.body);
                if is_subscribe && result.is_ok() && !worker_closed.load(Ordering::Acquire) {
                    let drop_stream = worker_stream.clone();
                    let on_drop: Arc<dyn Fn() + Send + Sync> =
                        Arc::new(move || shutdown_stream(&drop_stream));
                    let mut guard = worker_subscription
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if guard.is_none() {
                        let sub_id = worker_bus.subscribe(
                            worker_out.clone(),
                            worker_closed.clone(),
                            on_drop,
                        );
                        if worker_closed.load(Ordering::Acquire) {
                            worker_bus.unsubscribe(sub_id);
                        } else {
                            *guard = Some(sub_id);
                        }
                    }
                }
                let response = ServerMessage::Response {
                    id: request.id,
                    result,
                };
                match worker_out.try_send(response) {
                    Ok(()) => {}
                    Err(mpsc::TrySendError::Full(_)) => {
                        log::warn!(
                            "dropping IPC connection {conn_id:?} whose outbound queue is full"
                        );
                        worker_closed.store(true, Ordering::Release);
                        shutdown_stream(&worker_stream);
                        break;
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => break,
                }
            }
        })
        .ok();

    let mut pending = Vec::new();
    loop {
        if closed.load(Ordering::Acquire) {
            break;
        }
        let line = match read_line_limited(&mut &*stream, &mut pending, None) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(error) => {
                log::debug!("IPC read on {conn_id:?} failed: {error}");
                break;
            }
        };
        match parse_request_line(&line) {
            ParsedRequest::Request(request) => match req_tx.try_send(request) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(_)) => {
                    log::warn!(
                        "dropping IPC connection {conn_id:?} with too many pipelined requests"
                    );
                    break;
                }
                Err(mpsc::TrySendError::Disconnected(_)) => break,
            },
            ParsedRequest::BadRequest { id, message } => {
                let response = ServerMessage::Response {
                    id,
                    result: Err(IpcError {
                        code: ErrorCode::BadRequest,
                        message,
                    }),
                };
                match out_tx.try_send(response) {
                    Ok(()) => {}
                    Err(mpsc::TrySendError::Full(_)) => break,
                    Err(mpsc::TrySendError::Disconnected(_)) => break,
                }
            }
            ParsedRequest::Close => {
                log::debug!("closing IPC connection {conn_id:?}: unparseable request line");
                break;
            }
        }
    }

    closed.store(true, Ordering::Release);
    shutdown_stream(&stream);
    handler.disconnected(conn_id);
    if let Some(id) = subscription
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
    {
        bus.unsubscribe(id);
    }
    drop(req_tx);
    drop(out_tx);
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    let _ = worker;
}

#[cfg(test)]
mod tests;
