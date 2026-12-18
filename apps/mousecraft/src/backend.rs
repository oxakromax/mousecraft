//! Data access for the settings window. Every method blocks, so the UI only
//! calls them from background tasks.

use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use futures::channel::mpsc::UnboundedSender;
use mousecraft_core::config::{ConfigError, default_path};
use mousecraft_core::{AppInfo, Button, Config};
use mousecraft_ipc::{Client, IpcError, RequestBody, ResponseBody, Status};

pub mod demo;

/// Why a backend call failed. `Lang::backend_error` turns it into text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    NotRunning,
    /// The daemon did not answer in time.
    NotResponding,
    /// An answer of the wrong kind from the daemon.
    Unexpected(String),
    /// A bug: the call panicked.
    Panicked(String),
    /// A message from the daemon or `mousecraft-core`, shown as it is.
    Message(String),
}

pub type Result<T> = std::result::Result<T, BackendError>;

/// Run `call`, turning a panic into an error so the window survives it.
pub fn guard<T>(call: impl FnOnce() -> T) -> Result<T> {
    catch_unwind(AssertUnwindSafe(call)).map_err(|panic| {
        let text = panic
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        BackendError::Panicked(text)
    })
}

pub fn lock(session: &Mutex<Session>) -> MutexGuard<'_, Session> {
    session
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    /// Talking to the running daemon.
    Ipc,
    /// The daemon is down: the config file is edited directly.
    File,
    /// In-memory sample data.
    Demo,
}

pub trait Backend: Send {
    fn kind(&self) -> BackendKind;
    fn load(&mut self) -> Result<Config>;
    fn save(&mut self, config: &Config) -> Result<()>;
    /// `None` when there is no daemon.
    fn status(&mut self) -> Result<Option<Status>>;
    fn set_paused(&mut self, paused: bool) -> Result<()>;
    fn recent_apps(&mut self) -> Result<Vec<AppInfo>>;
    /// Wait for the next physical button press. `None` on timeout.
    fn capture_button(&mut self, timeout_ms: u32) -> Result<Option<Button>>;
}

/// The daemon, over one connection that is remade when it dies. A request that
/// timed out leaves the connection unusable, so it is dropped with it.
#[derive(Default)]
pub struct IpcBackend {
    client: Option<Client>,
}

impl IpcBackend {
    fn client(&mut self) -> io::Result<&mut Client> {
        let client = match self.client.take() {
            Some(client) => client,
            None => Client::connect()?,
        };
        Ok(self.client.insert(client))
    }

    fn send(
        &mut self,
        body: RequestBody,
    ) -> io::Result<std::result::Result<ResponseBody, IpcError>> {
        let answer = self.client()?.request(body);
        if answer.is_err() {
            self.client = None;
        }
        answer
    }

    fn request(&mut self, body: RequestBody) -> Result<ResponseBody> {
        let reused = self.client.is_some();
        let answer = match self.send(body.clone()) {
            // The daemon may have restarted since the last request. Every
            // request can safely be sent again.
            Err(e) if reused && e.kind() != io::ErrorKind::TimedOut => self.send(body),
            answer => answer,
        };
        answer
            .map_err(io_error)?
            .map_err(|e| BackendError::Message(e.message))
    }
}

fn io_error(error: io::Error) -> BackendError {
    match error.kind() {
        io::ErrorKind::TimedOut => BackendError::NotResponding,
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => BackendError::NotRunning,
        _ => BackendError::Message(error.to_string()),
    }
}

fn unexpected(response: ResponseBody) -> BackendError {
    BackendError::Unexpected(format!("{response:?}"))
}

impl Backend for IpcBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Ipc
    }

    fn load(&mut self) -> Result<Config> {
        match self.request(RequestBody::GetConfig)? {
            ResponseBody::Config { config } => Ok(config),
            other => Err(unexpected(other)),
        }
    }

    fn save(&mut self, config: &Config) -> Result<()> {
        let config = config.clone();
        match self.request(RequestBody::SetConfig { config })? {
            ResponseBody::Ok => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    fn status(&mut self) -> Result<Option<Status>> {
        match self.request(RequestBody::GetStatus)? {
            ResponseBody::Status(status) => Ok(Some(status)),
            other => Err(unexpected(other)),
        }
    }

    fn set_paused(&mut self, paused: bool) -> Result<()> {
        match self.request(RequestBody::SetPaused { paused })? {
            ResponseBody::Ok => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    fn recent_apps(&mut self) -> Result<Vec<AppInfo>> {
        match self.request(RequestBody::RecentApps)? {
            ResponseBody::RecentApps { apps } => Ok(apps),
            other => Err(unexpected(other)),
        }
    }

    fn capture_button(&mut self, timeout_ms: u32) -> Result<Option<Button>> {
        let timeout = Duration::from_millis(timeout_ms.into()) + Duration::from_secs(2);
        self.client().map_err(io_error)?.set_timeout(Some(timeout));
        match self.request(RequestBody::CaptureButton { timeout_ms })? {
            ResponseBody::Captured { button } => Ok(button),
            other => Err(unexpected(other)),
        }
    }
}

/// Copy the file at `path` to `<path>.bak`, or `.bak.2`, `.bak.3`... so no
/// earlier copy is lost. `None` if there is no file.
pub fn backup(path: &Path) -> Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }
    let failed = |e: io::Error| BackendError::Message(format!("{}: {e}", path.display()));
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    let mut target = PathBuf::from(&name);
    let mut n = 1;
    while target.exists() {
        n += 1;
        let mut next = name.clone();
        next.push(format!(".{n}"));
        target = next.into();
    }
    std::fs::copy(path, &target).map_err(failed)?;
    Ok(Some(target))
}

pub struct FileBackend {
    path: PathBuf,
}

impl FileBackend {
    pub fn new() -> Self {
        Self {
            path: default_path(),
        }
    }
}

impl Backend for FileBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::File
    }

    fn load(&mut self) -> Result<Config> {
        match Config::load(&self.path) {
            Ok(config) => Ok(config),
            Err(ConfigError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(Config::default())
            }
            Err(e) => Err(BackendError::Message(e.to_string())),
        }
    }

    fn save(&mut self, config: &Config) -> Result<()> {
        config
            .save(&self.path)
            .map_err(|e| BackendError::Message(e.to_string()))
    }

    fn status(&mut self) -> Result<Option<Status>> {
        Ok(None)
    }

    fn set_paused(&mut self, _: bool) -> Result<()> {
        Err(BackendError::NotRunning)
    }

    fn recent_apps(&mut self) -> Result<Vec<AppInfo>> {
        Ok(Vec::new())
    }

    fn capture_button(&mut self, _: u32) -> Result<Option<Button>> {
        Err(BackendError::NotRunning)
    }
}

/// What one refresh saw.
pub struct Snapshot {
    pub kind: BackendKind,
    pub status: Option<Status>,
    pub config: Result<Config>,
}

/// The backend in use: the daemon while [`monitor`] is connected to it, the
/// config file otherwise.
pub struct Session {
    backend: Box<dyn Backend>,
}

impl Session {
    pub fn demo() -> Self {
        Self {
            backend: Box::new(demo::DemoBackend::new()),
        }
    }

    pub fn auto() -> Self {
        Self {
            backend: Box::new(FileBackend::new()),
        }
    }

    #[cfg(test)]
    pub fn with(backend: Box<dyn Backend>) -> Self {
        Self { backend }
    }

    pub fn backend(&mut self) -> &mut dyn Backend {
        self.backend.as_mut()
    }

    pub fn set_link(&mut self, up: bool) {
        match (up, self.backend.kind()) {
            (true, BackendKind::File) => self.backend = Box::new(IpcBackend::default()),
            (false, BackendKind::Ipc) => self.backend = Box::new(FileBackend::new()),
            _ => {}
        }
    }

    pub fn snapshot(&mut self) -> Result<Snapshot> {
        Ok(Snapshot {
            kind: self.backend.kind(),
            status: self.backend.status()?,
            config: self.backend.load(),
        })
    }
}

/// A connection of its own for `CaptureButton`, which blocks for seconds and
/// must not hold up the shared one. Dropping it cancels the capture.
pub fn connect_for_capture(kind: BackendKind) -> Result<Box<dyn Backend>> {
    match kind {
        BackendKind::Demo => Ok(Box::new(demo::DemoBackend::new())),
        BackendKind::File => Err(BackendError::NotRunning),
        BackendKind::Ipc => Ok(Box::new(IpcBackend::default())),
    }
}

/// What [`monitor`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    /// Subscribed to the daemon.
    Up,
    /// Something may have changed in the daemon.
    Changed,
    /// No daemon. Sent again after every failed attempt to reach it, so the
    /// config file is re-read too.
    Down,
}

/// The daemon only announces pause, focus and config changes, so the status
/// (layer, warnings) is also read again after this many quiet seconds.
const RESYNC_SECS: u32 = 10;
const MAX_BACKOFF: Duration = Duration::from_secs(8);

/// Follow the daemon on a thread of its own, reconnecting with backoff, until
/// the receiver is dropped.
pub fn monitor(events: UnboundedSender<Link>) {
    std::thread::spawn(move || {
        let first = Duration::from_millis(500);
        let mut backoff = first;
        loop {
            if let Ok(mut subscription) = Client::connect().and_then(Client::subscribe) {
                backoff = first;
                if events.unbounded_send(Link::Up).is_err() {
                    return;
                }
                let mut quiet = 0;
                loop {
                    let changed = match subscription.recv(Duration::from_secs(1)) {
                        Ok(Some(_)) => true,
                        Ok(None) => {
                            quiet += 1;
                            quiet >= RESYNC_SECS
                        }
                        Err(_) => break,
                    };
                    if events.is_closed() {
                        return;
                    }
                    if changed {
                        quiet = 0;
                        if events.unbounded_send(Link::Changed).is_err() {
                            return;
                        }
                    }
                }
            }
            if events.unbounded_send(Link::Down).is_err() {
                return;
            }
            std::thread::sleep(backoff);
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backups_never_replace_an_earlier_one() {
        let dir = std::env::temp_dir().join(format!("mousecraft-backup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        assert_eq!(backup(&path), Ok(None));
        std::fs::write(&path, "one").unwrap();
        assert_eq!(backup(&path), Ok(Some(dir.join("config.toml.bak"))));
        std::fs::write(&path, "two").unwrap();
        assert_eq!(backup(&path), Ok(Some(dir.join("config.toml.bak.2"))));
        assert_eq!(
            std::fs::read_to_string(dir.join("config.toml.bak")).unwrap(),
            "one"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
