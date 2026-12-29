//! Running CenterSearch's programs, as root where an administrator confirms,
//! and ending its window.

use std::fs;
use std::io::{self, IsTerminal};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use super::{ACCESS, SETUP, TRAY};

const REFUSED: &str = "No administrator confirmed the change, so it was not made. Start the installer again and confirm it.";

/// Runs a program of CenterSearch; what it says, or why it failed.
pub(super) fn output(program: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    match out.status.success() {
        true => Ok(text(&out.stdout)),
        false => Err(text(&out.stderr)),
    }
}

/// The ways to have an administrator confirm, in this order. `sudo` asks in
/// a terminal only.
const CONFIRM: [&str; 3] = ["/usr/bin/pkexec", "/usr/bin/run0", "/usr/bin/sudo"];

/// Whether an administrator was asked and did not confirm: nobody asks the
/// same again in another way. `pkexec` ends with 126 when its question is
/// closed; the texts are those of `pkexec` and `run0` after a wrong password.
fn refused(code: Option<i32>, said: &str) -> bool {
    code == Some(126) || said.contains("Not authorized") || said.contains("Access denied")
}

/// Runs `program` as root once an administrator has confirmed.
pub(super) fn as_administrator(program: &Path, args: &[String]) -> Result<(), String> {
    let mut why = format!(
        "This desktop has no way to ask for an administrator. Open a terminal in the \
         installer's folder and run ./{SETUP} there."
    );
    for confirm in CONFIRM.map(Path::new) {
        let sudo = confirm.ends_with("sudo");
        if !confirm.exists() || (sudo && !io::stdin().is_terminal()) {
            continue;
        }
        let mut command = Command::new(confirm);
        command.arg(program).args(args);
        if !sudo {
            command.stdin(Stdio::null());
        }
        let out = command.output().map_err(|e| e.to_string())?;
        if out.status.success() {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        // The program ran and failed: asking once more would not help.
        if let Some((_, reason)) = said.split_once(&format!("{ACCESS}: ")) {
            return Err(reason.trim().to_owned());
        }
        if sudo || refused(out.status.code(), &said) {
            why = REFUSED.into();
            break;
        }
    }
    Err(why)
}

/// Gives a program a name of its own among those that run.
pub(super) const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";

/// The command that starts the window `tray` as the applications menu does,
/// under the name of `centersearch.desktop`. KDE files Ctrl+Alt+S under the
/// name a program was started with: without one of its own the window has
/// the installer's, and the key is not there at the next start.
pub(super) fn window(tray: &Path, systemd_run: &Path) -> Command {
    if !systemd_run.exists() {
        return Command::new(tray);
    }
    let mut command = Command::new(systemd_run);
    command
        .args(["--user", "--scope", "--quiet", "--collect"])
        .arg(format!("--unit=app-centersearch-{}", std::process::id()))
        .arg("--")
        .arg(tray);
    command
}

/// The processes of this computer that run the window program in `app`.
fn windows(app: &Path) -> Vec<i32> {
    let tray = app.join(TRAY).display().to_string();
    let runs = |pid: &i32| {
        let program = fs::read_link(format!("/proc/{pid}/exe"));
        // One whose file was replaced ends in " (deleted)".
        program.is_ok_and(|p| {
            let p = p.to_string_lossy();
            p.strip_suffix(" (deleted)").unwrap_or(&p) == tray
        })
    };
    let all = fs::read_dir("/proc").into_iter().flatten().flatten();
    all.filter_map(|e| e.file_name().to_str()?.parse().ok())
        .filter(runs)
        .collect()
}

/// Ends the window and the tray icon.
#[allow(unsafe_code)]
pub(super) fn end_windows(app: &Path) {
    let since = Instant::now();
    loop {
        let left = windows(app);
        if left.is_empty() || since.elapsed() > Duration::from_secs(10) {
            return;
        }
        let how = match since.elapsed() < Duration::from_secs(5) {
            true => libc::SIGTERM,
            false => libc::SIGKILL,
        };
        for pid in left {
            // SAFETY: a signal to a process found just now by its program.
            unsafe { libc::kill(pid, how) };
        }
        thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_says_what_it_found_or_why_it_failed() {
        let sh = Path::new("/bin/sh");
        assert_eq!(output(sh, &["-c", "echo here"]), Ok("here".into()));
        let failed = output(sh, &["-c", "echo why >&2; exit 1"]);
        assert_eq!(failed, Err("why".into()));
        assert!(output(Path::new("/nowhere/x"), &[]).is_err());
    }

    #[test]
    fn an_administrator_who_did_not_confirm_is_not_asked_in_another_way() {
        let pkexec = "Error executing command as another user: ";
        assert!(refused(Some(126), ""));
        assert!(refused(Some(127), &format!("{pkexec}Not authorized")));
        assert!(refused(
            Some(1),
            "Failed to start transient service unit: Access denied"
        ));
        // This one could not ask: the next one does.
        assert!(!refused(
            Some(127),
            &format!("{pkexec}No authentication agent found.")
        ));
        assert!(!refused(
            Some(1),
            "Failed to start transient service unit: Interactive authentication required."
        ));
    }

    #[test]
    fn the_window_starts_under_the_name_of_the_menu_entry() {
        let tray = Path::new("/home/a b/.local/opt/centersearch/centersearch-tray");
        // Any program that is there stands for systemd-run.
        let sh = Path::new("/bin/sh");
        let command = window(tray, sh);
        assert_eq!(command.get_program(), sh);
        let args: Vec<_> = command
            .get_args()
            .map(|a| a.to_str().unwrap().to_owned())
            .collect();
        let unit = format!("--unit=app-centersearch-{}", std::process::id());
        let tray_text = tray.to_str().unwrap();
        assert_eq!(
            args,
            [
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                unit.as_str(),
                "--",
                tray_text
            ]
        );

        // Without systemd-run it starts all the same.
        let command = window(tray, Path::new("/nowhere/systemd-run"));
        assert_eq!(command.get_program(), tray);
        assert_eq!(command.get_args().count(), 0);
    }

    #[test]
    fn no_window_runs_from_a_folder_without_one() {
        assert_eq!(windows(Path::new("/nowhere")), [0; 0]);
    }
}
