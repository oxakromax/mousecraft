//! Active-window reporting for KDE Plasma 6 (Wayland and X11).
//!
//! The daemon owns a session-bus name and exports one object. A KWin script loaded at
//! startup calls `WindowActivated` on focus changes and once for the current window.
//! Bus ownership and the KWin script lifecycle run on background threads with short
//! D-Bus call timeouts, so a slow or absent KWin never blocks input handling or
//! shutdown.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mousecraft_core::AppInfo;
use zbus::blocking::Connection;
use zbus::blocking::fdo::DBusProxy;
use zbus::fdo::RequestNameReply;
use zbus::names::BusName;

use super::translate::Backoff;

pub(crate) const BUS_NAME: &str = "io.github.oxakromax.Mousecraft";
pub(crate) const OBJECT_PATH: &str = "/io/github/oxakromax/Mousecraft";
const KWIN_BUS_NAME: &str = "org.kde.KWin";
const KWIN_SCRIPTING_PATH: &str = "/Scripting";
const KWIN_SCRIPTING_INTERFACE: &str = "org.kde.kwin.Scripting";
const SCRIPT_PLUGIN_NAME: &str = "mousecraft";
const SCRIPT_SOURCE: &str = include_str!("../../../../packaging/linux/kwin/mousecraft.js");
const SCRIPT_FILENAME: &str = "mousecraft-kwin.js";
const DBUS_TIMEOUT: Duration = Duration::from_secs(2);
const LOAD_RETRY_FIRST: Duration = Duration::from_millis(500);
const LOAD_RETRY_MAX: Duration = Duration::from_secs(30);
/// How long shutdown waits for the script to be unloaded.
const SHUTDOWN_WAIT: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawActiveWindow {
    pub resource_class: String,
    pub caption: String,
    pub pid: i32,
}

pub(crate) trait KwinSink: Send + Sync {
    fn active_window(&self, event: RawActiveWindow);
    fn app_detection(&self, enabled: bool, warning: Option<String>);
}

enum CoordMsg {
    KwinOwner(Option<String>),
    NameOwned(bool),
    Error(String),
    Stop,
}

struct KwinCore {
    sink: Arc<dyn KwinSink>,
    stop: AtomicBool,
    owner: Mutex<Option<String>>,
    tx: Sender<CoordMsg>,
    connections: Mutex<Vec<Connection>>,
}

impl KwinCore {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn set_owner(&self, owner: Option<String>) {
        *self.owner.lock().unwrap_or_else(|e| e.into_inner()) = owner;
    }

    fn send(&self, message: CoordMsg) {
        let _ = self.tx.send(message);
    }

    fn register_connection(&self, conn: &Connection) {
        self.connections
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(conn.clone());
    }
}

struct ActiveWindowService {
    core: Arc<KwinCore>,
}

#[zbus::interface(name = "io.github.oxakromax.Mousecraft")]
impl ActiveWindowService {
    #[zbus(name = "WindowActivated")]
    fn window_activated(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        resource_class: String,
        caption: String,
        pid: i32,
    ) {
        let sender = header.sender().map(|s| s.to_string());
        let owner = self
            .core
            .owner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !sender_matches_owner(owner.as_deref(), sender.as_deref()) {
            log::debug!(
                "ignored WindowActivated from {:?} (KWin owner is {:?})",
                sender,
                owner
            );
            return;
        }
        self.core.sink.active_window(RawActiveWindow {
            resource_class,
            caption,
            pid,
        });
    }
}

fn sender_matches_owner(owner: Option<&str>, sender: Option<&str>) -> bool {
    matches!((owner, sender), (Some(owner), Some(sender)) if owner == sender)
}

/// Whether the session is a KDE Plasma session (where the KWin script can run).
pub(crate) fn desktop_is_kde() -> bool {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let kde_full = std::env::var("KDE_FULL_SESSION")
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    kde_full
        || desktop
            .split(':')
            .any(|part| part.eq_ignore_ascii_case("kde"))
}

/// Internal escape hatch for tests and headless sessions: setting this to `1` or `true`
/// disables D-Bus/KWin setup even when a KDE desktop is present.
pub(crate) fn disabled_by_env() -> bool {
    std::env::var("MOUSECRAFT_DISABLE_APP_DETECTION")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

pub(crate) fn make_app_info(
    resource_class: &str,
    caption: &str,
    _pid: i32,
    comm: Option<&str>,
) -> AppInfo {
    let comm = comm.map(str::trim).filter(|s| !s.is_empty());
    let resource_class = resource_class.trim();
    let caption = caption.trim();

    AppInfo {
        process_name: comm.unwrap_or(resource_class).to_string(),
        window_class: if resource_class.is_empty() {
            None
        } else {
            Some(resource_class.to_string())
        },
        title: if caption.is_empty() {
            None
        } else {
            Some(caption.to_string())
        },
    }
}

fn read_process_comm(pid: i32) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    let bytes = std::fs::read(format!("/proc/{pid}/comm")).ok()?;
    let text = String::from_utf8_lossy(&bytes).trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

pub(crate) fn app_info_from_event(event: &RawActiveWindow) -> AppInfo {
    let comm = read_process_comm(event.pid);
    make_app_info(
        &event.resource_class,
        &event.caption,
        event.pid,
        comm.as_deref(),
    )
}

fn script_path() -> Result<PathBuf, String> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            "XDG_RUNTIME_DIR is not set; cannot write the KWin script; per-app profiles are disabled"
                .to_string()
        })?;
    Ok(Path::new(&runtime_dir).join(SCRIPT_FILENAME))
}

fn session_connection() -> zbus::Result<Connection> {
    zbus::blocking::connection::Builder::session()?
        .method_timeout(DBUS_TIMEOUT)
        .build()
}

/// The calls of `org.kde.kwin.Scripting` we use.
trait Scripting {
    fn load(&self, path: &str) -> zbus::Result<i32>;
    fn unload(&self) -> zbus::Result<()>;
    fn start(&self) -> zbus::Result<()>;
}

fn call_scripting(
    conn: &Connection,
    method: &str,
    body: &(impl zbus::export::serde::Serialize + zbus::zvariant::DynamicType),
) -> zbus::Result<zbus::Message> {
    conn.call_method(
        Some(KWIN_BUS_NAME),
        KWIN_SCRIPTING_PATH,
        Some(KWIN_SCRIPTING_INTERFACE),
        method,
        body,
    )
}

impl Scripting for Connection {
    fn load(&self, path: &str) -> zbus::Result<i32> {
        call_scripting(self, "loadScript", &(path, SCRIPT_PLUGIN_NAME))?
            .body()
            .deserialize()
    }

    fn unload(&self) -> zbus::Result<()> {
        call_scripting(self, "unloadScript", &(SCRIPT_PLUGIN_NAME,)).map(drop)
    }

    fn start(&self) -> zbus::Result<()> {
        call_scripting(self, "start", &()).map(drop)
    }
}

fn load_kwin_script(kwin: &impl Scripting, path: &Path) -> Result<(), String> {
    std::fs::write(path, SCRIPT_SOURCE)
        .map_err(|e| format!("cannot write KWin script {}: {e}", path.display()))?;
    let path_str = path
        .to_str()
        .ok_or_else(|| "KWin script path is not valid UTF-8".to_string())?;

    let mut id = kwin
        .load(path_str)
        .map_err(|e| format!("KWin rejected the script: {e}"))?;
    if id == -1 {
        // A script of that name is still loaded, e.g. after a crash.
        let _ = kwin.unload();
        id = kwin
            .load(path_str)
            .map_err(|e| format!("KWin rejected the reloaded script: {e}"))?;
    }
    if id == -1 {
        return Err(
            "KWin returned -1 loading the mousecraft script even after unloading it".to_string(),
        );
    }
    kwin.start()
        .map_err(|e| format!("KWin could not start the script: {e}"))?;
    Ok(())
}

/// The warning to show for a state, `None` while it is fine or still unknown.
fn state_warning(
    name_owned: Option<bool>,
    kwin_running: Option<bool>,
    error: Option<&str>,
) -> Option<String> {
    let reason = if name_owned == Some(false) {
        format!("another process owns {BUS_NAME}")
    } else if kwin_running == Some(false) {
        "KWin is not running".to_string()
    } else {
        error?.to_string()
    };
    Some(format!("{reason}; per-app profiles are disabled"))
}

/// Background handle for the session-bus service and the KWin script lifecycle.
pub(crate) struct KWinBridge {
    core: Arc<KwinCore>,
    script_path: PathBuf,
    /// Signalled by the coordinator once the script is unloaded.
    unloaded: Receiver<()>,
}

impl KWinBridge {
    /// Start everything in the background; this never performs a D-Bus call.
    pub(crate) fn start(sink: Arc<dyn KwinSink>) -> Result<Self, String> {
        let script_path = script_path()?;
        let (tx, rx) = mpsc::channel();
        let core = Arc::new(KwinCore {
            sink,
            stop: AtomicBool::new(false),
            owner: Mutex::new(None),
            tx,
            connections: Mutex::new(Vec::new()),
        });

        let coord_core = core.clone();
        let coord_path = script_path.clone();
        let (unloaded_tx, unloaded) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("mousecraft-kwin-coord".into())
            .spawn(move || coordinator_thread(coord_core, rx, coord_path, unloaded_tx))
            .map_err(|e| format!("cannot start KWin coordinator thread: {e}"))?;

        let service_core = core.clone();
        std::thread::Builder::new()
            .name("mousecraft-dbus-service".into())
            .spawn(move || service_thread(service_core))
            .map_err(|e| format!("cannot start D-Bus service thread: {e}"))?;

        let watch_core = core.clone();
        std::thread::Builder::new()
            .name("mousecraft-kwin-watch".into())
            .spawn(move || watcher_thread(watch_core))
            .map_err(|e| format!("cannot start KWin watcher thread: {e}"))?;

        Ok(Self {
            core,
            script_path,
            unloaded,
        })
    }

    /// Unload the script, waiting a bounded time for it.
    pub(crate) fn shutdown(self) {
        self.core.stop.store(true, Ordering::SeqCst);
        let _ = self.core.tx.send(CoordMsg::Stop);
        let _ = self.unloaded.recv_timeout(SHUTDOWN_WAIT);
        let _ = std::fs::remove_file(&self.script_path);
    }
}

fn coordinator_thread(
    core: Arc<KwinCore>,
    rx: Receiver<CoordMsg>,
    script_path: PathBuf,
    unloaded: SyncSender<()>,
) {
    let conn = match session_connection() {
        Ok(conn) => conn,
        Err(e) => {
            core.sink.app_detection(
                false,
                state_warning(
                    None,
                    None,
                    Some(&format!(
                        "cannot connect to the session bus for KWin scripting: {e}"
                    )),
                ),
            );
            return;
        }
    };
    core.register_connection(&conn);

    let mut owner: Option<String> = None;
    let mut kwin_running: Option<bool> = None;
    let mut name_owned: Option<bool> = None;
    let mut loaded = false;
    let mut error: Option<String> = None;
    let mut backoff = Backoff::new(LOAD_RETRY_FIRST, LOAD_RETRY_MAX);
    let mut retry_at: Option<Instant> = None;
    let mut sent: (bool, Option<String>) = (false, None);

    loop {
        // Block until something happens; only a failed load needs a timeout.
        let message = match retry_at {
            Some(at) => rx.recv_timeout(at.saturating_duration_since(Instant::now())),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match message {
            Ok(CoordMsg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(CoordMsg::KwinOwner(new_owner)) => {
                kwin_running = Some(new_owner.is_some());
                if new_owner != owner {
                    owner = new_owner;
                    core.set_owner(owner.clone());
                    loaded = false;
                    error = None;
                    retry_at = None;
                    backoff.reset();
                }
            }
            Ok(CoordMsg::NameOwned(owned)) => {
                name_owned = Some(owned);
                if !owned && loaded {
                    let _ = conn.unload();
                    loaded = false;
                }
                if !owned {
                    retry_at = None;
                }
            }
            Ok(CoordMsg::Error(message)) => error = Some(message),
            Err(RecvTimeoutError::Timeout) => {}
        }

        if name_owned == Some(true)
            && owner.is_some()
            && !loaded
            && retry_at.is_none_or(|at| at <= Instant::now())
        {
            match load_kwin_script(&conn, &script_path) {
                Ok(()) => {
                    loaded = true;
                    error = None;
                    retry_at = None;
                }
                Err(message) => {
                    error = Some(message);
                    retry_at = Some(Instant::now() + backoff.next_delay());
                }
            }
        }

        let warning = if loaded {
            None
        } else {
            state_warning(name_owned, kwin_running, error.as_deref())
        };
        if (loaded, &warning) != (sent.0, &sent.1) {
            core.sink.app_detection(loaded, warning.clone());
            sent = (loaded, warning);
        }
    }

    if loaded {
        let _ = conn.unload();
    }
    let _ = std::fs::remove_file(&script_path);
    let _ = unloaded.send(());
    let connections =
        std::mem::take(&mut *core.connections.lock().unwrap_or_else(|e| e.into_inner()));
    for connection in connections {
        let _ = connection.close();
    }
}

fn service_thread(core: Arc<KwinCore>) {
    while !core.stopped() {
        if let Err(e) = serve(&core) {
            core.send(CoordMsg::Error(format!("session bus service failed: {e}")));
            return;
        }
        core.send(CoordMsg::NameOwned(false));
        if !core.stopped() {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

/// Own our bus name and serve until the connection closes. Blocks on signals.
fn serve(core: &Arc<KwinCore>) -> zbus::Result<()> {
    let conn = zbus::blocking::connection::Builder::session()?
        .serve_at(OBJECT_PATH, ActiveWindowService { core: core.clone() })?
        .method_timeout(DBUS_TIMEOUT)
        .build()?;
    core.register_connection(&conn);
    let proxy = DBusProxy::new(&conn)?;
    // Subscribe before asking, so a release in between is not missed.
    let mut changes = proxy.receive_name_owner_changed_with_args(&[(0, BUS_NAME)])?;
    let mut lost = proxy.receive_name_lost()?;
    loop {
        match conn.request_name_with_flags(BUS_NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into())
        {
            Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => break,
            Ok(_) | Err(zbus::Error::NameTaken) => {}
            Err(e) => return Err(e),
        }
        core.send(CoordMsg::NameOwned(false));
        loop {
            let Some(signal) = changes.next() else {
                return Ok(());
            };
            if signal.args()?.new_owner().is_none() {
                break;
            }
        }
    }
    core.send(CoordMsg::NameOwned(true));
    // Ends when the name is lost or the connection closes.
    let _ = lost.find(|signal| {
        signal
            .args()
            .is_ok_and(|args| args.name().as_str() == BUS_NAME)
    });
    Ok(())
}

fn watcher_thread(core: Arc<KwinCore>) {
    while !core.stopped() {
        let conn = match session_connection() {
            Ok(conn) => conn,
            Err(e) => {
                core.send(CoordMsg::Error(format!(
                    "cannot connect to the session bus to watch KWin: {e}"
                )));
                return;
            }
        };
        core.register_connection(&conn);

        match watch_kwin_owner(&core, &conn) {
            Ok(()) => {}
            Err(e) => {
                if !core.stopped() {
                    core.send(CoordMsg::Error(format!("KWin owner watch failed: {e}")));
                }
            }
        }
        if core.stopped() {
            break;
        }
        core.send(CoordMsg::KwinOwner(None));
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn watch_kwin_owner(core: &KwinCore, conn: &Connection) -> zbus::Result<()> {
    let proxy = DBusProxy::new(conn)?;
    let changes = proxy.receive_name_owner_changed_with_args(&[(0, KWIN_BUS_NAME)])?;
    let name = BusName::try_from(KWIN_BUS_NAME).map_err(zbus::Error::from)?;
    let has_owner = proxy.name_has_owner(name)?;
    let owner = if has_owner {
        let name = BusName::try_from(KWIN_BUS_NAME).map_err(zbus::Error::from)?;
        Some(proxy.get_name_owner(name)?.to_string())
    } else {
        None
    };
    core.send(CoordMsg::KwinOwner(owner));

    for signal in changes {
        let args = signal.args()?;
        let new_owner = args.new_owner().as_ref().map(|name| name.to_string());
        core.send(CoordMsg::KwinOwner(new_owner));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_info_prefers_proc_comm_and_falls_back_to_resource_class() {
        let info = make_app_info("firefox", "Mozilla Firefox", 123, Some("firefox\n"));
        assert_eq!(info.process_name, "firefox");
        assert_eq!(info.window_class.as_deref(), Some("firefox"));
        assert_eq!(info.title.as_deref(), Some("Mozilla Firefox"));

        let fallback = make_app_info("org.kde.dolphin", "", 0, None);
        assert_eq!(fallback.process_name, "org.kde.dolphin");
        assert_eq!(fallback.window_class.as_deref(), Some("org.kde.dolphin"));
        assert_eq!(fallback.title, None);

        let empty = make_app_info("", "", -1, Some("  \n"));
        assert_eq!(empty.process_name, "");
        assert_eq!(empty.window_class, None);
        assert_eq!(empty.title, None);
    }

    #[test]
    fn reads_own_process_comm() {
        let comm = read_process_comm(std::process::id() as i32);
        assert!(comm.is_some_and(|s| !s.is_empty()));
    }

    struct FakeScripting {
        ids: std::cell::RefCell<Vec<i32>>,
        calls: std::cell::RefCell<Vec<&'static str>>,
    }

    impl Scripting for FakeScripting {
        fn load(&self, _path: &str) -> zbus::Result<i32> {
            self.calls.borrow_mut().push("load");
            Ok(self.ids.borrow_mut().remove(0))
        }
        fn unload(&self) -> zbus::Result<()> {
            self.calls.borrow_mut().push("unload");
            Ok(())
        }
        fn start(&self) -> zbus::Result<()> {
            self.calls.borrow_mut().push("start");
            Ok(())
        }
    }

    #[test]
    fn a_minus_one_load_is_unloaded_and_retried_once() {
        let path = std::env::temp_dir().join(format!("mousecraft-kwin-{}.js", std::process::id()));
        let fake = |ids: &[i32]| FakeScripting {
            ids: ids.to_vec().into(),
            calls: Default::default(),
        };
        let ok = fake(&[-1, 3]);
        assert!(load_kwin_script(&ok, &path).is_ok());
        assert_eq!(*ok.calls.borrow(), ["load", "unload", "load", "start"]);
        let bad = fake(&[-1, -1]);
        assert!(load_kwin_script(&bad, &path).is_err());
        assert_eq!(*bad.calls.borrow(), ["load", "unload", "load"]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn every_disabled_state_has_a_warning() {
        assert_eq!(state_warning(None, None, None), None);
        assert_eq!(state_warning(Some(true), Some(true), None), None);
        for (name, kwin, error, part) in [
            (Some(false), Some(true), None, "another process owns"),
            (Some(true), Some(false), None, "KWin is not running"),
            (Some(true), Some(true), Some("boom"), "boom"),
        ] {
            assert!(state_warning(name, kwin, error).unwrap().contains(part));
        }
    }

    #[test]
    fn window_activated_sender_must_match_kwin_owner() {
        assert!(sender_matches_owner(Some(":1.42"), Some(":1.42")));
        assert!(!sender_matches_owner(Some(":1.42"), Some(":1.99")));
        assert!(!sender_matches_owner(Some(":1.42"), None));
        assert!(!sender_matches_owner(None, Some(":1.42")));
        assert!(!sender_matches_owner(None, None));
    }

    #[test]
    #[ignore = "loads a script into the live KDE Plasma session and unloads it"]
    fn live_kwin_reports_active_window() {
        struct ChannelSink(std::sync::mpsc::SyncSender<RawActiveWindow>);
        impl KwinSink for ChannelSink {
            fn active_window(&self, event: RawActiveWindow) {
                let _ = self.0.try_send(event);
            }
            fn app_detection(&self, _enabled: bool, _warning: Option<String>) {}
        }

        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        let sink: Arc<dyn KwinSink> = Arc::new(ChannelSink(tx));
        let bridge = KWinBridge::start(sink).expect("KWin bridge should start on KDE Plasma");
        let event = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("KWin script should report the active window on load");
        let info = app_info_from_event(&event);
        eprintln!("KWin reported event={event:?} app={info:?}");
        bridge.shutdown();
        assert!(
            !event.resource_class.is_empty() || !event.caption.is_empty(),
            "active window should carry an app id or caption"
        );
    }
}
