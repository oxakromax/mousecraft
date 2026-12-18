//! Active-window reporting for KDE Plasma 6 (Wayland and X11).
//!
//! The daemon owns a session-bus name and exports one object. A KWin script loaded at
//! startup calls `WindowActivated` on focus changes and once for the current window.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mousecraft_core::AppInfo;

pub(crate) const BUS_NAME: &str = "io.github.oxakromax.Mousecraft";
pub(crate) const OBJECT_PATH: &str = "/io/github/oxakromax/Mousecraft";
const SCRIPT_PLUGIN_NAME: &str = "mousecraft";
const SCRIPT_SOURCE: &str = include_str!("../../../../packaging/linux/kwin/mousecraft.js");
const SCRIPT_FILENAME: &str = "mousecraft-kwin.js";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawActiveWindow {
    pub resource_class: String,
    pub caption: String,
    pub pid: i32,
}

pub(crate) trait ActiveWindowSink: Send + Sync {
    fn active_window(&self, event: RawActiveWindow);
}

#[derive(Clone)]
struct ActiveWindowService {
    sink: Arc<dyn ActiveWindowSink>,
}

#[zbus::interface(name = "io.github.oxakromax.Mousecraft")]
impl ActiveWindowService {
    #[zbus(name = "WindowActivated")]
    fn window_activated(&self, resource_class: String, caption: String, pid: i32) {
        self.sink.active_window(RawActiveWindow {
            resource_class,
            caption,
            pid,
        });
    }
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

/// A running KWin bridge. Dropping it without calling [`Self::shutdown`] leaves the
/// script loaded in KWin; always call `shutdown` before returning from `run`.
pub(crate) struct AppDetection {
    connection: zbus::blocking::Connection,
    script_path: PathBuf,
}

impl AppDetection {
    pub(crate) fn shutdown(self) {
        let _ = self.connection.call_method(
            Some("org.kde.KWin"),
            "/Scripting",
            Some("org.kde.kwin.Scripting"),
            "unloadScript",
            &(SCRIPT_PLUGIN_NAME,),
        );
        let _ = std::fs::remove_file(&self.script_path);
        // Dropping the connection releases the well-known bus name.
    }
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

/// Own the session-bus name, write the embedded KWin script and ask KWin to load it.
/// Returns a human-readable reason on failure; the caller turns that into a warning.
pub(crate) fn start(sink: Arc<dyn ActiveWindowSink>) -> Result<AppDetection, String> {
    let script_path = script_path()?;
    std::fs::write(&script_path, SCRIPT_SOURCE).map_err(|e| {
        format!(
            "cannot write KWin script {}: {e}; per-app profiles are disabled",
            script_path.display()
        )
    })?;

    let connection = zbus::blocking::connection::Builder::session()
        .and_then(|b| b.serve_at(OBJECT_PATH, ActiveWindowService { sink }))
        .and_then(|b| b.name(BUS_NAME))
        .and_then(|b| b.build())
        .map_err(|e| {
            let _ = std::fs::remove_file(&script_path);
            format!(
                "cannot expose {BUS_NAME} on the session bus: {e}; per-app profiles are disabled"
            )
        })?;

    let load = (|| -> Result<(), String> {
        let path_str = script_path
            .to_str()
            .ok_or_else(|| "KWin script path is not valid UTF-8".to_string())?;
        connection
            .call_method(
                Some("org.kde.KWin"),
                "/Scripting",
                Some("org.kde.kwin.Scripting"),
                "loadScript",
                &(path_str, SCRIPT_PLUGIN_NAME),
            )
            .map_err(|e| format!("KWin rejected the script: {e}"))?;
        connection
            .call_method(
                Some("org.kde.KWin"),
                "/Scripting",
                Some("org.kde.kwin.Scripting"),
                "start",
                &(),
            )
            .map_err(|e| format!("KWin could not start the script: {e}"))?;
        Ok(())
    })();

    if let Err(message) = load {
        let _ = std::fs::remove_file(&script_path);
        return Err(format!(
            "{message}; per-app profiles are disabled (is this KDE Plasma with KWin scripting enabled?)"
        ));
    }

    Ok(AppDetection {
        connection,
        script_path,
    })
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

    #[test]
    #[ignore = "loads a script into the live KDE Plasma session and unloads it"]
    fn live_kwin_reports_active_window() {
        struct ChannelSink(std::sync::mpsc::SyncSender<RawActiveWindow>);
        impl ActiveWindowSink for ChannelSink {
            fn active_window(&self, event: RawActiveWindow) {
                let _ = self.0.try_send(event);
            }
        }

        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        let sink: Arc<dyn ActiveWindowSink> = Arc::new(ChannelSink(tx));
        let detection = start(sink).expect("KWin bridge should start on KDE Plasma");
        let event = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("KWin script should report the active window on load");
        let info = app_info_from_event(&event);
        eprintln!("KWin reported event={event:?} app={info:?}");
        detection.shutdown();
        assert!(
            !event.resource_class.is_empty() || !event.caption.is_empty(),
            "active window should carry an app id or caption"
        );
    }
}
