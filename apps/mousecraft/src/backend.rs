//! Data access for the settings window. Every method blocks, so the UI only
//! calls them from background tasks.

use std::path::PathBuf;

use mousecraft_core::config::{ConfigError, default_path};
use mousecraft_core::{AppInfo, Button, Config};
use mousecraft_ipc::{Client, RequestBody, ResponseBody, Status};

pub mod demo;

pub type Result<T> = std::result::Result<T, String>;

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
    fn start_daemon(&mut self) -> Result<()>;
}

/// Spawn `mousecraftd`, preferring the one installed next to this program.
fn spawn_daemon() -> Result<()> {
    let name = format!("mousecraftd{}", std::env::consts::EXE_SUFFIX);
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(&name)))
        .filter(|path| path.is_file());
    let mut command = std::process::Command::new(sibling.unwrap_or_else(|| name.into()));
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().map_err(|e| format!("mousecraftd: {e}"))?;
    // Reap it if it exits while this window is open.
    std::thread::spawn(move || child.wait());
    Ok(())
}

pub struct IpcBackend {
    client: Client,
}

impl IpcBackend {
    pub fn connect() -> std::io::Result<Self> {
        Ok(Self {
            client: Client::connect()?,
        })
    }

    fn request(&mut self, body: RequestBody) -> Result<ResponseBody> {
        self.client
            .request(body)
            .map_err(|e| e.to_string())?
            .map_err(|e| e.message)
    }
}

fn unexpected(response: ResponseBody) -> String {
    format!("unexpected response from mousecraftd: {response:?}")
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
        match self.request(RequestBody::CaptureButton { timeout_ms })? {
            ResponseBody::Captured { button } => Ok(button),
            other => Err(unexpected(other)),
        }
    }

    fn start_daemon(&mut self) -> Result<()> {
        Ok(())
    }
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
            Err(e) => Err(e.to_string()),
        }
    }

    fn save(&mut self, config: &Config) -> Result<()> {
        config.save(&self.path).map_err(|e| e.to_string())
    }

    fn status(&mut self) -> Result<Option<Status>> {
        Ok(None)
    }

    fn set_paused(&mut self, _: bool) -> Result<()> {
        Err("mousecraftd is not running".into())
    }

    fn recent_apps(&mut self) -> Result<Vec<AppInfo>> {
        Ok(Vec::new())
    }

    fn capture_button(&mut self, _: u32) -> Result<Option<Button>> {
        Err("mousecraftd is not running".into())
    }

    fn start_daemon(&mut self) -> Result<()> {
        spawn_daemon()
    }
}

/// What one refresh saw.
pub struct Snapshot {
    pub kind: BackendKind,
    pub status: Option<Status>,
    pub config: Result<Config>,
}

/// The backend in use, re-picked on every refresh in normal mode: the daemon if
/// it answers, the config file otherwise.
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
        // Starts on the file; the first refresh switches to IPC if it can.
        Self {
            backend: Box::new(FileBackend::new()),
        }
    }

    pub fn backend(&mut self) -> &mut dyn Backend {
        self.backend.as_mut()
    }

    pub fn refresh(&mut self) -> Snapshot {
        if self.backend.kind() == BackendKind::File
            && let Ok(ipc) = IpcBackend::connect()
        {
            self.backend = Box::new(ipc);
        }
        let status = match self.backend.status() {
            Ok(status) => status,
            Err(e) => {
                log::warn!("lost the daemon: {e}");
                self.backend = Box::new(FileBackend::new());
                None
            }
        };
        Snapshot {
            kind: self.backend.kind(),
            status,
            config: self.backend.load(),
        }
    }
}
