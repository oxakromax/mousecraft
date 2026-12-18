//! Starting the daemon and starting it at login. Every function runs programs,
//! so the UI calls them from background tasks.
//!
//! Linux uses the systemd user unit when there is one. Windows uses the `Run`
//! registry key, through `reg.exe`.

use std::path::PathBuf;
use std::process::{Command, Stdio};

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

/// Run the daemon next to this program, so that it outlives it.
fn spawn_detached() -> Result<(), String> {
    let path = sibling_daemon()?;
    let mut command = Command::new(&path);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    // Reap it if it exits while this window is open.
    std::thread::spawn(move || child.wait());
    Ok(())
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

    pub fn start() -> Result<(), String> {
        if has_unit() {
            systemctl("start")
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

    pub fn start() -> Result<(), String> {
        spawn_detached()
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
    #[test]
    fn login_command_quotes_the_path() {
        let exe = std::path::Path::new("C:/Program Files/mousecraft/mousecraft.exe");
        assert_eq!(
            super::run_value(exe),
            "\"C:/Program Files/mousecraft/mousecraft.exe\" --start-daemon"
        );
    }
}
