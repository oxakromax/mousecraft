//! mousecraft daemon: loads the config, runs the platform backend with the engine,
//! serves IPC for the settings app. See docs/ARCHITECTURE.md, "Daemon".
//!
//! Signal handling covers SIGINT/SIGTERM/SIGHUP on Unix and Ctrl+C/Ctrl+Break on
//! Windows. On Windows logoff/shutdown the OS may kill the process without running
//! the signal handler, so session-end release handling is best effort.

mod handler;
mod load;
mod state;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use anyhow::Context as _;
use mousecraft_core::Engine;
use mousecraft_ipc::serve;
use mousecraft_platform::{Control, Hooks};

use crate::handler::DaemonHandler;
use crate::state::{DaemonHooks, Shared};

const USAGE: &str = "Usage: mousecraftd [--check-config [path] | --version | --help]";

fn main() -> ExitCode {
    env_logger::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = handle_cli(&args) {
        return ExitCode::from(code);
    }
    match run_daemon() {
        Ok(()) => ExitCode::SUCCESS,
        Err(DaemonError::AlreadyRunning(message)) => {
            eprintln!("mousecraftd: {message}");
            ExitCode::from(2)
        }
        Err(DaemonError::Other(error)) => {
            eprintln!("mousecraftd: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn handle_cli(args: &[String]) -> Option<u8> {
    let first = args.first()?.as_str();
    if let Some(path) = first.strip_prefix("--check-config=") {
        if args.len() > 1 {
            eprintln!("{USAGE}");
            return Some(2);
        }
        if path.is_empty() {
            eprintln!("mousecraftd: --check-config requires a non-empty path");
            return Some(1);
        }
        return Some(run_check_config(Some(PathBuf::from(path))));
    }
    match first {
        "--version" | "-V" => {
            if args.len() > 1 {
                eprintln!("{USAGE}");
                return Some(2);
            }
            println!("mousecraftd {}", env!("CARGO_PKG_VERSION"));
            Some(0)
        }
        "--help" | "-h" => {
            println!("{USAGE}");
            Some(0)
        }
        "--check-config" => {
            if args.len() > 2 {
                eprintln!("{USAGE}");
                return Some(2);
            }
            if let Some(arg) = args.get(1)
                && arg.is_empty()
            {
                eprintln!("mousecraftd: --check-config requires a non-empty path");
                return Some(1);
            }
            Some(run_check_config(args.get(1).map(PathBuf::from)))
        }
        other => {
            eprintln!("mousecraftd: unknown argument {other:?}\n{USAGE}");
            Some(2)
        }
    }
}

fn run_check_config(path: Option<PathBuf>) -> u8 {
    let path = path.unwrap_or_else(mousecraft_core::config::default_path);
    match load::check_config(&path) {
        Ok(true) => {
            println!("{}: OK", path.display());
            0
        }
        Ok(false) => {
            println!("{}: not found (defaults will be used)", path.display());
            0
        }
        Err(error) => {
            eprintln!("{}: {error}", path.display());
            1
        }
    }
}

enum DaemonError {
    AlreadyRunning(String),
    Other(anyhow::Error),
}

impl From<anyhow::Error> for DaemonError {
    fn from(error: anyhow::Error) -> Self {
        DaemonError::Other(error)
    }
}

struct SocketCleanup {
    #[cfg(unix)]
    path: PathBuf,
}

impl SocketCleanup {
    fn new() -> Self {
        SocketCleanup {
            #[cfg(unix)]
            path: PathBuf::from(mousecraft_ipc::socket_name()),
        }
    }
}

impl Drop for SocketCleanup {
    fn drop(&mut self) {
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.path);
    }
}

fn run_daemon() -> Result<(), DaemonError> {
    let config_path = mousecraft_core::config::default_path();
    let (config, warning) = load::load_config(&config_path);
    let shared = Shared::new(Engine::new(config), config_path, warning);

    let hooks: Arc<Mutex<DaemonHooks>> = Arc::new(Mutex::new(DaemonHooks::new(shared.clone())));
    let backend_hooks: Arc<Mutex<dyn Hooks>> = hooks.clone();
    let handler = Arc::new(DaemonHandler::new(shared.clone(), hooks.clone()));
    let event_bus = match serve(handler) {
        Ok(event_bus) => event_bus,
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
            return Err(DaemonError::AlreadyRunning(format!(
                "another mousecraftd is already running (socket {})",
                mousecraft_ipc::socket_name()
            )));
        }
        Err(error) => {
            return Err(DaemonError::Other(
                anyhow::Error::new(error).context("starting the IPC server"),
            ));
        }
    };
    let _socket_cleanup = SocketCleanup::new();
    shared.set_event_bus(event_bus);

    let signal_shared = shared.clone();
    let signal_hooks = hooks.clone();
    ctrlc::set_handler(move || {
        log::info!("received termination signal; shutting down");
        state::request_shutdown(&signal_shared, &signal_hooks);
    })
    .context("installing signal handler")
    .map_err(DaemonError::Other)?;

    let ready_shared = shared.clone();
    let ready_hooks = hooks.clone();
    let backend_result = mousecraft_platform::run(
        backend_hooks,
        Box::new(move |control: Arc<dyn Control>| {
            ready_shared.set_control(control.clone());
            if ready_shared.shutdown_started.load(Ordering::SeqCst) {
                state::shutdown_with_control(&ready_shared, &ready_hooks, &control);
            }
        }),
    );
    state::request_shutdown(&shared, &hooks);

    match backend_result {
        Ok(()) => Ok(()),
        Err(error) => Err(DaemonError::Other(
            anyhow::Error::new(error).context("platform backend failed"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_version_and_unknown_argument() {
        assert_eq!(handle_cli(&["--version".to_string()]), Some(0));
        assert_eq!(handle_cli(&["--bogus".to_string()]), Some(2));
        assert_eq!(handle_cli(&[]), None);
    }

    #[test]
    fn cli_check_config_rejects_empty_path() {
        assert_eq!(handle_cli(&["--check-config=".to_string()]), Some(1));
        assert_eq!(
            handle_cli(&["--check-config".to_string(), String::new()]),
            Some(1)
        );
    }

    #[test]
    fn cli_check_config_reports_errors_and_missing_files() {
        let n = std::process::id();
        let dir = std::env::temp_dir().join(format!("mousecraftd-cli-test-{n}"));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing.toml");
        assert_eq!(
            handle_cli(&[
                "--check-config".to_string(),
                missing.to_string_lossy().into_owned()
            ]),
            Some(0)
        );
        let invalid = dir.join("invalid.toml");
        std::fs::write(&invalid, "not toml :::").unwrap();
        assert_eq!(
            handle_cli(&[
                "--check-config".to_string(),
                invalid.to_string_lossy().into_owned()
            ]),
            Some(1)
        );
        let valid = dir.join("valid.toml");
        mousecraft_core::Config::default().save(&valid).unwrap();
        assert_eq!(
            handle_cli(&[format!("--check-config={}", valid.display())]),
            Some(0)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
