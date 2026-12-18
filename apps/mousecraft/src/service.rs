//! Starting the daemon and starting it at login. Every function runs programs
//! or waits for them, so the UI calls them from background tasks.
//!
//! Linux uses the systemd user unit when there is one. Windows uses the `Run`
//! registry key, through `reg.exe`.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use mousecraft_core::config::default_path;
use mousecraft_ipc::Client;

/// How long a started daemon gets to answer.
const START_WAIT: Duration = Duration::from_secs(3);

/// Why the daemon is not up after starting it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    /// It exited: its status and the last thing it printed.
    Exited { status: String, line: String },
    /// It runs but nothing answered in time.
    NotAnswering,
    /// What systemd says about the unit.
    #[cfg_attr(windows, allow(dead_code))]
    Unit(String),
    /// It could not be run at all.
    Other(String),
}

fn daemon_answers() -> bool {
    Client::connect().is_ok()
}

fn sibling_daemon() -> Result<PathBuf, String> {
    let name = format!("mousecraftd{}", std::env::consts::EXE_SUFFIX);
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let path = exe.with_file_name(name);
    if path.is_file() {
        Ok(path)
    } else {
        Err(format!("{} does not exist", path.display()))
    }
}

/// Run the daemon next to this program, so that it outlives it. Its errors go to
/// `mousecraftd.log` next to the config file: a pipe would break when this
/// program exits.
fn spawn_detached() -> Result<(), StartError> {
    let path = sibling_daemon().map_err(StartError::Other)?;
    let mut command = Command::new(&path);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    let log = default_path().with_file_name("mousecraftd.log");
    watch(command, &log, daemon_answers, START_WAIT)
}

/// Spawn `command` and wait until the daemon answers, the child exits or `wait`
/// is over.
fn watch(
    mut command: Command,
    log: &Path,
    answers: impl Fn() -> bool,
    wait: Duration,
) -> Result<(), StartError> {
    let stderr = log
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| File::create(log));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr.map_or_else(|_| Stdio::null(), Stdio::from));
    let mut child = command.spawn().map_err(|e| {
        StartError::Other(format!("{}: {e}", command.get_program().to_string_lossy()))
    })?;
    let started = Instant::now();
    let result = loop {
        if answers() {
            break Ok(());
        }
        match child.try_wait() {
            // 2: another daemon is already running.
            Ok(Some(status)) if status.code() == Some(2) => return Ok(()),
            Ok(Some(status)) => {
                let text = std::fs::read(log).unwrap_or_default();
                let line = String::from_utf8_lossy(&text)
                    .lines()
                    .rfind(|line| !line.trim().is_empty())
                    .unwrap_or_default()
                    .to_string();
                return Err(StartError::Exited {
                    status: status.to_string(),
                    line,
                });
            }
            Ok(None) => {}
            Err(e) => break Err(StartError::Other(e.to_string())),
        }
        if started.elapsed() >= wait {
            break Err(StartError::NotAnswering);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    // Reap it if it exits while this window is open.
    std::thread::spawn(move || child.wait());
    result
}

/// The lines of `systemctl status` that say what happened.
#[cfg(any(not(windows), test))]
fn status_lines(output: &str) -> String {
    output
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("Active:") || line.contains("status="))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Run a command, returning its error output if it fails.
fn run(mut command: Command) -> Result<(), String> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        return Ok(());
    }
    let error = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(if error.is_empty() {
        output.status.to_string()
    } else {
        error
    })
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    const UNIT: &str = "mousecraftd.service";

    fn systemctl(verb: &str) -> Result<(), String> {
        let mut command = Command::new("systemctl");
        command.args(["--user", verb, UNIT]);
        run(command)
    }

    fn has_unit() -> bool {
        systemctl("cat").is_ok()
    }

    fn output(args: &[&str]) -> String {
        Command::new("systemctl")
            .arg("--user")
            .args(args)
            .arg(UNIT)
            .stdin(Stdio::null())
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    }

    fn unit_status() -> String {
        status_lines(&output(&["status", "--no-pager"]))
    }

    /// `systemctl start` and then wait for the daemon to answer.
    fn start_unit() -> Result<(), StartError> {
        if daemon_answers() {
            return Ok(());
        }
        systemctl("start").map_err(|e| StartError::Unit(format!("{e} {}", unit_status())))?;
        let started = Instant::now();
        loop {
            if daemon_answers() {
                return Ok(());
            }
            let state = output(&["is-active"]);
            let state = state.trim();
            let gave_up = matches!(state, "failed" | "inactive");
            if gave_up || started.elapsed() >= START_WAIT {
                return Err(if state == "active" {
                    StartError::NotAnswering
                } else {
                    StartError::Unit(unit_status())
                });
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn start() -> Result<(), StartError> {
        if has_unit() {
            start_unit()
        } else if daemon_answers() {
            Ok(())
        } else {
            spawn_detached()
        }
    }

    pub fn autostart() -> Option<bool> {
        has_unit().then(|| systemctl("is-enabled").is_ok())
    }

    pub fn set_autostart(on: bool) -> Result<(), String> {
        systemctl(if on { "enable" } else { "disable" })
    }
}

#[cfg(windows)]
mod platform {
    use super::*;

    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE: &str = "mousecraft";

    fn reg(args: &[&str]) -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = Command::new("reg.exe");
        command.args(args).creation_flags(CREATE_NO_WINDOW);
        run(command)
    }

    pub fn start() -> Result<(), StartError> {
        if daemon_answers() {
            Ok(())
        } else {
            spawn_detached()
        }
    }

    pub fn autostart() -> Option<bool> {
        Some(reg(&["query", KEY, "/v", VALUE]).is_ok())
    }

    pub fn set_autostart(on: bool) -> Result<(), String> {
        if !on {
            return reg(&["delete", KEY, "/v", VALUE, "/f"]);
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let data = super::run_value(&exe);
        reg(&["add", KEY, "/v", VALUE, "/t", "REG_SZ", "/d", &data, "/f"])
    }
}

/// What Windows runs at login: this program, which starts the daemon and exits.
/// Running the daemon itself would open a console window.
#[cfg(any(windows, test))]
fn run_value(exe: &std::path::Path) -> String {
    format!("\"{}\" --start-daemon", exe.display())
}

pub use platform::{autostart, set_autostart, start};

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn a_daemon_that_dies_on_start_is_reported() {
        use super::*;
        let log = std::env::temp_dir().join(format!("mousecraft-start-{}", std::process::id()));
        let run = |script: &str, answers: bool| {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            watch(command, &log, move || answers, Duration::from_secs(2))
        };
        let error = run("echo first >&2; echo boom >&2; exit 1", false);
        assert_eq!(
            error,
            Err(StartError::Exited {
                status: "exit status: 1".into(),
                line: "boom".into()
            })
        );
        // Already running.
        assert_eq!(run("exit 2", false), Ok(()));
        assert_eq!(run("sleep 1", true), Ok(()));
        assert_eq!(run("sleep 3", false), Err(StartError::NotAnswering));
        std::fs::remove_file(log).unwrap();
    }

    #[test]
    fn unit_status_keeps_what_happened() {
        let output = "x mousecraftd.service\n     Loaded: loaded\n     Active: failed (Result: exit-code)\n    Process: 7 ExecStart=/x (code=exited, status=203/EXEC)\n";
        assert_eq!(
            super::status_lines(output),
            "Active: failed (Result: exit-code) · Process: 7 ExecStart=/x (code=exited, status=203/EXEC)"
        );
    }

    #[test]
    fn login_command_quotes_the_path() {
        let exe = std::path::Path::new("C:/Program Files/mousecraft/mousecraft.exe");
        assert_eq!(
            super::run_value(exe),
            "\"C:/Program Files/mousecraft/mousecraft.exe\" --start-daemon"
        );
    }
}
