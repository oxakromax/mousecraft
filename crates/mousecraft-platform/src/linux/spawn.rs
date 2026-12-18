//! Detached, shell-free program spawning for `OutputEvent::Spawn`.

use std::path::PathBuf;
use std::process::{Command, Stdio};

/// `systemd-run`, when the daemon runs under systemd and programs must leave its cgroup.
struct SystemdRun {
    path: PathBuf,
    /// `--expand-environment=no` exists (systemd 254 and newer).
    can_disable_expansion: bool,
}

fn parse_systemd_version(text: &str) -> Option<u32> {
    text.split_whitespace()
        .nth(1)?
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

fn find_systemd_run() -> Option<SystemdRun> {
    std::env::var_os("INVOCATION_ID")?;
    let path = std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join("systemd-run"))
        .find(|candidate| candidate.is_file())?;
    let version = Command::new(&path)
        .arg("--version")
        .output()
        .ok()
        .and_then(|out| parse_systemd_version(&String::from_utf8_lossy(&out.stdout)));
    Some(SystemdRun {
        path,
        can_disable_expansion: version.is_some_and(|v| v >= 254),
    })
}

fn build_command(argv: &[String], systemd: Option<&SystemdRun>) -> Option<Command> {
    let (program, args) = argv.split_first()?;
    let Some(systemd) = systemd else {
        let mut command = Command::new(program);
        command.args(args);
        return Some(command);
    };
    let mut command = Command::new(&systemd.path);
    command.args(["--user", "--scope", "--collect", "--quiet"]);
    if systemd.can_disable_expansion {
        command.arg("--expand-environment=no").arg("--").args(argv);
    } else {
        // Older systemd-run expands `$VAR` in arguments; `$$` stands for a literal `$`.
        command
            .arg("--")
            .args(argv.iter().map(|arg| arg.replace('$', "$$")));
    }
    Some(command)
}

/// Run `argv` detached on a helper thread, so the input loop never waits for it.
pub(super) fn spawn_detached(argv: Vec<String>) {
    let thread = std::thread::Builder::new().name("mousecraft-spawn".into());
    let result = thread.spawn(move || {
        let Some(mut command) = build_command(&argv, find_systemd_run().as_ref()) else {
            return;
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        match command.spawn().and_then(|mut child| child.wait()) {
            Ok(status) if !status.success() => log::warn!("{argv:?} ended with {status}"),
            Ok(_) => {}
            Err(e) => log::warn!("cannot spawn {argv:?}: {e}"),
        }
    });
    if let Err(e) = result {
        log::warn!("cannot start the spawn thread: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv() -> Vec<String> {
        ["prog", "a b", "${HOME};$$"].map(String::from).to_vec()
    }

    fn line(command: &Command) -> Vec<String> {
        std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn spawns_the_program_itself_never_a_shell() {
        let command = build_command(&argv(), None).unwrap();
        assert_eq!(line(&command), argv());
    }

    #[test]
    fn systemd_run_keeps_arguments_literal() {
        let mut systemd = SystemdRun {
            path: "/usr/bin/systemd-run".into(),
            can_disable_expansion: true,
        };
        let new = line(&build_command(&argv(), Some(&systemd)).unwrap());
        assert_eq!(
            new[5..],
            ["--expand-environment=no", "--", "prog", "a b", "${HOME};$$"]
        );
        systemd.can_disable_expansion = false;
        let old = line(&build_command(&argv(), Some(&systemd)).unwrap());
        assert_eq!(old[5..], ["--", "prog", "a b", "$${HOME};$$$$"]);
    }

    #[test]
    fn parses_the_systemd_version() {
        assert_eq!(
            parse_systemd_version("systemd 262 (262-1-arch)\n+PAM"),
            Some(262)
        );
        assert_eq!(parse_systemd_version("systemd 253.4\n"), Some(253));
        assert_eq!(parse_systemd_version(""), None);
    }
}
