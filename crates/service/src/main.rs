//! `centersearch-service`: the CenterSearch background service.
//!
//! ```text
//! centersearch-service run                 run in the foreground until Ctrl+C
//!                                          or the window asks it to stop
//!     --window <process number>            also stop when that process (the
//!                                          search window) ends; exit code 2
//!                                          when it had already ended
//! centersearch-service check               whether a service is running and
//!                                          this account may use it; exit
//!                                          code 0 none, 2 yes, 3 refused,
//!                                          1 could not check
//! centersearch-service service             the installed service
//! centersearch-service install --administrator-rights | --user-rights
//!                                          start the service, now and from
//!                                          now on, and the tray app at
//!                                          sign-in
//!     --delete-index                       needed when the choice differs
//!                                          from the one installed
//! centersearch-service start               start the installed service unless
//!                                          it runs (Windows)
//! centersearch-service choice              the one installed
//! centersearch-service own-keys            before a removal that keeps the
//!                                          index: moves its keys from the
//!                                          access service to the account's
//!                                          own key store
//! centersearch-service uninstall           stop and remove them
//!     --all                                also delete the index, the text
//!                                          and all settings
//! centersearch-service kept                what stays on this computer when
//!                                          it is removed, with sizes
//! ```
//!
//! Everything here belongs to the account that runs it; on Linux root is
//! refused.

use std::process::ExitCode;

use service::{Config, Folders, Service, install};

const USAGE: &str = "\
usage: centersearch-service run [--window <process number>] | check | service | install --administrator-rights|--user-rights [--delete-index] | start | choice | own-keys | uninstall [--all] | kept";

const AS_ROOT: &str = "CenterSearch is installed for your own account. Start this without root.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if cfg!(target_os = "linux") && service::is_admin() && !matches!(args.as_slice(), ["check"]) {
        eprintln!("{AS_ROOT}");
        return ExitCode::FAILURE;
    }
    let result = match args.as_slice() {
        ["run", options @ ..] => match RunOptions::read(options).map(|o| run_in_foreground(&o)) {
            Some(Ok(code)) => return code,
            Some(Err(e)) => Err(e),
            None => Err(USAGE.to_owned()),
        },
        ["check"] => return check(),
        ["service"] => return serve_installed(),
        ["install", options @ ..] => match InstallOptions::read(options) {
            Some(o) => install::install(o.administrator_rights, o.delete_index)
                .map(|()| println!("installed and started")),
            None => Err(USAGE.to_owned()),
        },
        #[cfg(windows)]
        ["start"] => channel::current_program()
            .and_then(|program| service::start_installed(&program))
            .map_err(|e| e.to_string()),
        ["choice"] => choice(),
        ["own-keys"] => {
            service::private_files();
            install::own_keys()
        }
        ["uninstall"] => install::uninstall(false).map(|()| println!("removed")),
        ["uninstall", "--all"] => install::uninstall(true).map(|()| println!("removed")),
        ["kept"] => Folders::release()
            .map(|folders| println!("{}", service::removal::kept(&folders)))
            .map_err(|e| e.to_string()),
        _ => Err(USAGE.to_owned()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// `by_hand`: started with `run`, which took the channel already. The
/// window's "stop the service" request is then carried out. Why it did not
/// start is told here.
fn serve_with(by_hand: Option<channel::Held>) -> ExitCode {
    service::private_files();
    let config = match Config::release() {
        Ok(mut c) => {
            if by_hand.is_some() {
                c.on_stop_request = Some(std::sync::Arc::new(service::request_stop));
            }
            c
        }
        Err(e) => {
            failed(&format!("The CenterSearch service could not start: {e}"));
            return ExitCode::FAILURE;
        }
    };
    let started = match by_hand {
        Some(held) => Service::start_holding(config, held),
        None => Service::start(config),
    };
    let svc = match started {
        Ok(s) => s,
        Err(e) => {
            failed(&format!("The CenterSearch service could not start: {e}"));
            return ExitCode::FAILURE;
        }
    };
    service::report_running();
    service::wait_for_stop();
    svc.stop();
    service::mark_stopped();
    ExitCode::SUCCESS
}

/// A start that failed before the log file could be written: to the
/// console, and to the Windows event log (a service has no console).
fn failed(message: &str) {
    eprintln!("{message}");
    service::report_failure(message);
}

/// What `run` was given.
#[derive(Debug, Default, PartialEq)]
struct RunOptions {
    /// `--window <process number>`: the search window's process; the
    /// service stops when it ends. Given by whoever opened
    /// both.
    window: Option<u32>,
}

impl RunOptions {
    /// `None` for anything else, or an option given twice.
    fn read(mut args: &[&str]) -> Option<Self> {
        let mut o = Self::default();
        while let [name, value, rest @ ..] = args {
            match *name {
                "--window" if o.window.is_none() => o.window = Some(value.parse().ok()?),
                _ => return None,
            }
            args = rest;
        }
        args.is_empty().then_some(o)
    }
}

/// Exit code of `run --window` when that process had already ended, so the
/// service did not start. Not 0, so a script can keep the console
/// open and the message can be read.
const WINDOW_ALREADY_CLOSED: u8 = 2;

fn run_in_foreground(o: &RunOptions) -> Result<ExitCode, String> {
    // First of all, so a second service changes nothing.
    let held = channel::default_name()
        .and_then(|name| channel::hold(&name))
        .map_err(|e| format!("The CenterSearch service could not start: {e}"))?;
    // Before any thread starts, so the stop signals reach this thread.
    service::watch_stop_signals();
    if let Some(pid) = o.window {
        let watching = service::when_process_ends(pid, service::request_stop).map_err(|e| {
            format!(
                "The CenterSearch service could not start: the search window was not found: {e}"
            )
        })?;
        if !watching {
            println!("The search window was already closed, so the service did not start.");
            return Ok(ExitCode::from(WINDOW_ALREADY_CLOSED));
        }
    }
    Ok(serve_with(Some(held)))
}

/// `check`: see [`service::check`]. The exit code tells a script
/// what was found.
fn check() -> ExitCode {
    let name = match channel::default_name() {
        Ok(name) => name,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let (found, message) = service::check::check(&name);
    println!("{message}");
    ExitCode::from(found.exit_code())
}

/// What `install` was given.
#[derive(Debug, PartialEq)]
struct InstallOptions {
    administrator_rights: bool,
    delete_index: bool,
}

impl InstallOptions {
    /// `None` for anything but one choice, and `--delete-index` after it.
    fn read(args: &[&str]) -> Option<Self> {
        let (choice, delete_index) = match args {
            [choice] => (choice, false),
            [choice, "--delete-index"] => (choice, true),
            _ => return None,
        };
        Some(Self {
            administrator_rights: match *choice {
                "--administrator-rights" => true,
                "--user-rights" => false,
                _ => return None,
            },
            delete_index,
        })
    }
}

/// `choice`: nothing is printed when CenterSearch is not installed.
fn choice() -> Result<(), String> {
    let folders = Folders::release().map_err(|e| e.to_string())?;
    match install::administrator_rights(&folders)? {
        Some(true) => println!("administrator-rights"),
        Some(false) => println!("user-rights"),
        None => {}
    }
    Ok(())
}

/// The installed service: runs until it is told to stop. Only `run` carries
/// out the window's "stop the service" request.
fn serve_installed() -> ExitCode {
    // Before any thread starts, so the stop signals reach this thread.
    service::watch_stop_signals();
    serve_with(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A script keeps the service's console open only when it ends with a
    /// code other than 0.
    #[test]
    fn a_window_already_closed_is_not_exit_code_0() {
        const { assert!(WINDOW_ALREADY_CLOSED != 0) };
    }

    #[test]
    fn run_options() {
        let read = |a: &[&'static str]| RunOptions::read(a);
        assert_eq!(read(&[]), Some(RunOptions::default()));
        assert_eq!(
            read(&["--window", "7"]),
            Some(RunOptions { window: Some(7) })
        );
        for bad in [
            &["--window"][..],
            &["--window", "x"],
            &["--window", "-1"],
            &["--window", "1", "--window", "2"],
            &["--other", "1"],
            &["--window", "1", "extra"],
        ] {
            assert_eq!(read(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn an_installation_names_its_choice() {
        let read = |a: &[&'static str]| InstallOptions::read(a);
        let options = |administrator_rights, delete_index| {
            Some(InstallOptions {
                administrator_rights,
                delete_index,
            })
        };
        assert_eq!(read(&["--user-rights"]), options(false, false));
        assert_eq!(
            read(&["--administrator-rights", "--delete-index"]),
            options(true, true)
        );
        for bad in [
            &[][..],
            &["--delete-index"],
            &["--user-rights", "--administrator-rights"],
        ] {
            assert_eq!(read(bad), None, "{bad:?}");
        }
    }
}
