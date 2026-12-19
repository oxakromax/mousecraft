//! Data access for the settings window. Every method blocks, so the UI only
//! calls them from background tasks.

use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::channel::mpsc::UnboundedSender;
use mousecraft_core::config::{ConfigError, default_path};
use mousecraft_core::{AppInfo, Button, Config};
use mousecraft_ipc::{CancelHandle, Client, IpcError, RequestBody, ResponseBody, Status};

use crate::model::normalize;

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
    /// Not overwritten: there is no file at this path to copy first.
    NoBackup(PathBuf),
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
    no_retry: bool,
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
            Err(e) if !self.no_retry && reused && e.kind() != io::ErrorKind::TimedOut => {
                self.send(body)
            }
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

/// Reaches a running daemon.
pub type Dial = Box<dyn Fn() -> io::Result<Box<dyn Backend>> + Send>;

fn dial_daemon() -> io::Result<Box<dyn Backend>> {
    let client = Some(Client::connect()?);
    Ok(Box::new(IpcBackend {
        client,
        no_retry: false,
    }))
}

/// The backend in use: the daemon while [`monitor`] is connected to it, the
/// config file otherwise.
pub struct Session {
    backend: Box<dyn Backend>,
    path: PathBuf,
    dial: Dial,
}

impl Session {
    pub fn demo() -> Self {
        Self {
            backend: Box::new(demo::DemoBackend::new()),
            path: default_path(),
            dial: Box::new(dial_daemon),
        }
    }

    pub fn auto() -> Self {
        Self::file(default_path(), Box::new(dial_daemon))
    }

    /// Edits the config file at `path` until `dial` finds a daemon.
    pub fn file(path: PathBuf, dial: Dial) -> Self {
        Self {
            backend: Box::new(FileBackend { path: path.clone() }),
            path,
            dial,
        }
    }

    #[cfg(test)]
    pub fn with(backend: Box<dyn Backend>) -> Self {
        Self {
            backend,
            ..Self::file(default_path(), Box::new(dial_daemon))
        }
    }

    pub fn backend(&mut self) -> &mut dyn Backend {
        self.backend.as_mut()
    }

    pub fn set_link(&mut self, up: bool) {
        match (up, self.backend.kind()) {
            (true, BackendKind::File) => {
                self.backend = (self.dial)().unwrap_or_else(|_| Box::new(IpcBackend::default()));
            }
            (false, BackendKind::Ipc) => {
                let path = self.path.clone();
                self.backend = Box::new(FileBackend { path });
            }
            _ => {}
        }
    }

    /// Save, and say where it went. A daemon may be up before [`monitor`] has
    /// noticed, and it never reads the file again, so it is asked first: the
    /// file is only written when nothing is listening.
    fn save(&mut self, config: &Config) -> Result<BackendKind> {
        if self.backend.kind() == BackendKind::File {
            match (self.dial)() {
                Ok(daemon) => self.backend = daemon,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) => {}
                Err(e) => return Err(io_error(e)),
            }
        }
        self.backend.save(config)?;
        Ok(self.backend.kind())
    }

    /// [`Self::save`], unless that would lose something on disk the user has not
    /// agreed to lose.
    pub fn save_checked(&mut self, request: &SaveRequest) -> Result<Saved> {
        let risk = if request.daemon_rejects_file {
            Some(Risk::Invalid)
        } else {
            request
                .file
                .as_deref()
                .and_then(|path| file_risk(path, &request.known))
        };
        let mut copy = None;
        if let Some(risk) = risk {
            if !request.confirmed {
                return Ok(Saved::Ask(risk));
            }
            if let Some(path) = &request.file {
                // Nothing to copy means the daemon reads some other file.
                copy = Some(backup(path)?.ok_or_else(|| BackendError::NoBackup(path.clone()))?);
            }
        }
        let kind = self.save(&request.config)?;
        Ok(Saved::Done { kind, copy })
    }

    pub fn snapshot(&mut self) -> Result<Snapshot> {
        Ok(Snapshot {
            kind: self.backend.kind(),
            status: self.backend.status()?,
            config: self.backend.load(),
        })
    }
}

pub struct SaveRequest {
    pub config: Config,
    /// The last stored config the window knows of.
    pub known: Config,
    /// The config file, if there is one to look after.
    pub file: Option<PathBuf>,
    /// The daemon says its config file is invalid.
    pub daemon_rejects_file: bool,
    /// The user agreed to replace the file after a copy is made.
    pub confirmed: bool,
}

/// What saving would lose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Risk {
    /// The file is not a valid config.
    Invalid,
    /// The file changed behind the window's back.
    Changed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Saved {
    /// Nothing was written: the user has to agree first.
    Ask(Risk),
    Done {
        kind: BackendKind,
        copy: Option<PathBuf>,
    },
}

fn file_risk(path: &Path, known: &Config) -> Option<Risk> {
    match Config::load(path) {
        Ok(mut config) => {
            normalize(&mut config);
            (config != *known).then_some(Risk::Changed)
        }
        Err(ConfigError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => None,
        Err(_) => Some(Risk::Invalid),
    }
}

/// State shared between a capture request and the window that can cancel it.
#[derive(Default)]
pub struct CaptureState {
    cancelled: bool,
    cancel: Option<CancelHandle>,
}

impl CaptureState {
    pub fn new() -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self::default()))
    }

    fn lock(watch: &Arc<Mutex<Self>>) -> MutexGuard<'_, Self> {
        watch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn is_cancelled(watch: &Arc<Mutex<Self>>) -> bool {
        Self::lock(watch).cancelled
    }

    /// Remember the connection's cancel handle; `false` if already cancelled.
    pub fn register(watch: &Arc<Mutex<Self>>, handle: Option<CancelHandle>) -> bool {
        let mut state = Self::lock(watch);
        if state.cancelled {
            if let Some(handle) = handle {
                handle.cancel();
            }
            return false;
        }
        state.cancel = handle;
        true
    }

    pub fn cancel(watch: &Arc<Mutex<Self>>) {
        let mut state = Self::lock(watch);
        state.cancelled = true;
        if let Some(handle) = state.cancel.take() {
            handle.cancel();
        }
    }
}

/// A connection of its own for `CaptureButton`, which blocks for seconds and
/// must not hold up the shared one. Dropping or cancelling it cancels the capture.
pub fn connect_for_capture(kind: BackendKind) -> Result<(Box<dyn Backend>, Option<CancelHandle>)> {
    match kind {
        BackendKind::Demo => Ok((Box::new(demo::DemoBackend::new()), None)),
        BackendKind::File => Err(BackendError::NotRunning),
        BackendKind::Ipc => {
            let client = Client::connect().map_err(io_error)?;
            let cancel = client.cancel_handle().map_err(io_error)?;
            Ok((
                Box::new(IpcBackend {
                    client: Some(client),
                    no_retry: true,
                }),
                Some(cancel),
            ))
        }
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
/// the receiver is dropped. Sending on the returned channel makes it try again
/// right away.
pub fn monitor(events: UnboundedSender<Link>) -> mpsc::Sender<()> {
    let (wake, woken) = mpsc::channel();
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
            // Wake-ups from while it was connected mean nothing now.
            while woken.try_recv().is_ok() {}
            match woken.recv_timeout(backoff) {
                Ok(()) => backoff = first,
                Err(RecvTimeoutError::Timeout) => backoff = (backoff * 2).min(MAX_BACKOFF),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    });
    wake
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
