//! Watches the logind session's `Active` and `LockedHint` properties so input can be
//! released while the session is switched away and macros stop when it locks.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

const LOGIND_BUS_NAME: &str = "org.freedesktop.login1";
const LOGIND_MANAGER_PATH: &str = "/org/freedesktop/login1";
const LOGIND_MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";
const LOGIND_SESSION_IFACE: &str = "org.freedesktop.login1.Session";
const DBUS_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) trait LogindSink: Send + Sync {
    fn session_active(&self, active: bool);
    fn session_locked(&self, locked: bool);
    /// Session watching is unavailable.
    fn warning(&self, message: String);
}

struct LogindCore {
    sink: Arc<dyn LogindSink>,
    stop: AtomicBool,
    connections: Mutex<Vec<Connection>>,
}

impl LogindCore {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

pub(crate) struct LogindWatcher {
    core: Arc<LogindCore>,
}

impl LogindWatcher {
    /// Spawn the session watcher; all D-Bus work happens on its thread.
    pub(crate) fn start(sink: Arc<dyn LogindSink>) -> Self {
        let core = Arc::new(LogindCore {
            sink,
            stop: AtomicBool::new(false),
            connections: Mutex::new(Vec::new()),
        });
        let thread_core = core.clone();
        let _ = std::thread::Builder::new()
            .name("mousecraft-logind".into())
            .spawn(move || watch_thread(thread_core));
        Self { core }
    }

    pub(crate) fn shutdown(&self) {
        self.core.stop.store(true, Ordering::SeqCst);
        let connections = std::mem::take(
            &mut *self
                .core
                .connections
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        // Closing the socket unblocks the signal iterator; do it off the main thread
        // so shutdown never waits on D-Bus.
        let _ = std::thread::Builder::new()
            .name("mousecraft-logind-close".into())
            .spawn(move || {
                for connection in connections {
                    let _ = connection.close();
                }
            });
    }
}

fn system_connection() -> zbus::Result<Connection> {
    zbus::blocking::connection::Builder::system()?
        .method_timeout(DBUS_TIMEOUT)
        .build()
}

fn manager_call(
    conn: &Connection,
    method: &str,
    body: &(impl zbus::export::serde::Serialize + zbus::zvariant::DynamicType),
) -> Option<String> {
    let reply = conn
        .call_method(
            Some(LOGIND_BUS_NAME),
            LOGIND_MANAGER_PATH,
            Some(LOGIND_MANAGER_IFACE),
            method,
            body,
        )
        .ok()?;
    let path: zbus::zvariant::OwnedObjectPath = reply.body().deserialize().ok()?;
    Some(path.as_str().to_string())
}

fn session_path(conn: &Connection) -> Option<String> {
    if let Ok(id) = std::env::var("XDG_SESSION_ID")
        && !id.is_empty()
        && let Some(path) = manager_call(conn, "GetSession", &(id.as_str(),))
    {
        return Some(path);
    }
    let pid = std::process::id();
    manager_call(conn, "GetSessionByPID", &(pid,)).or_else(|| display_session_path(conn))
}

/// The user's graphical session: a process under the user manager belongs to no session.
fn display_session_path(conn: &Connection) -> Option<String> {
    let uid = rustix::process::getuid().as_raw();
    let user = manager_call(conn, "GetUser", &(uid,))?;
    let proxy =
        zbus::blocking::Proxy::new(conn, LOGIND_BUS_NAME, user, "org.freedesktop.login1.User")
            .ok()?;
    let (id, path) = proxy
        .get_property::<(String, zbus::zvariant::OwnedObjectPath)>("Display")
        .ok()?;
    (!id.is_empty()).then(|| path.as_str().to_string())
}

fn get_active(conn: &Connection, path: &str) -> Option<bool> {
    let proxy =
        zbus::blocking::Proxy::new(conn, LOGIND_BUS_NAME, path, LOGIND_SESSION_IFACE).ok()?;
    proxy.get_property::<bool>("Active").ok()
}

fn get_locked(conn: &Connection, path: &str) -> Option<bool> {
    let proxy =
        zbus::blocking::Proxy::new(conn, LOGIND_BUS_NAME, path, LOGIND_SESSION_IFACE).ok()?;
    proxy.get_property::<bool>("LockedHint").ok()
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SessionChanges {
    pub(crate) active: Option<bool>,
    pub(crate) locked: Option<bool>,
}

pub(crate) fn parse_changes(changed: &HashMap<String, OwnedValue>) -> SessionChanges {
    let active = changed
        .get("Active")
        .and_then(|value| bool::try_from(value).ok());
    let locked = changed
        .get("LockedHint")
        .map(|value| bool::try_from(value).ok().unwrap_or(false));
    SessionChanges { active, locked }
}

impl SessionChanges {
    pub(crate) fn report(&self, sink: &dyn LogindSink) {
        if let Some(active) = self.active {
            sink.session_active(active);
        }
        if let Some(locked) = self.locked {
            sink.session_locked(locked);
        }
    }
}

fn watch_thread(core: Arc<LogindCore>) {
    if watch_session(&core).is_none() && !core.stopped() {
        core.sink.warning(
            "cannot watch the logind session; grabs stay active when you switch users or VTs"
                .to_string(),
        );
    }
}

/// Report `Active` and `LockedHint` changes until the connection closes. `None` if it cannot start.
fn watch_session(core: &LogindCore) -> Option<()> {
    let conn = system_connection().ok()?;
    core.connections
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(conn.clone());

    let path = session_path(&conn)?;
    let props = zbus::blocking::Proxy::new(
        &conn,
        LOGIND_BUS_NAME,
        path.as_str(),
        "org.freedesktop.DBus.Properties",
    )
    .ok()?;
    let mut changes = props
        .receive_signal_with_args("PropertiesChanged", &[(0, LOGIND_SESSION_IFACE)])
        .ok()?;

    if let Some(active) = get_active(&conn, &path) {
        core.sink.session_active(active);
    }
    core.sink
        .session_locked(get_locked(&conn, &path).unwrap_or(false));

    while !core.stopped() {
        let Some(message) = changes.next() else {
            break;
        };
        let Ok((interface, changed, _invalidated)) =
            message
                .body()
                .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
        else {
            continue;
        };
        if interface != LOGIND_SESSION_IFACE {
            continue;
        }
        parse_changes(&changed).report(core.sink.as_ref());
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs a running logind on the system bus"]
    fn live_logind_session_property() {
        let conn = system_connection().expect("system bus connection");
        let path = session_path(&conn).expect("logind session path");
        let active = get_active(&conn, &path);
        eprintln!("logind session {path} active={active:?}");
        assert!(active.is_some(), "should read the Active property");
    }
}
