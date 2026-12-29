//! Linux: the tray process. It holds the tray icon, the hotkey and the
//! single copy and has no window. Showing the window starts
//! `centersearch-tray --window`, or tells the running window through
//! [`ui_tray::window_link`]; the window process ends to hide.

use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use ui_tray::link::{Event, Link, service_name};
use ui_tray::window_link::{self, Command as WindowCommand};

use crate::shell::{self, Action};

/// What the window process is started with.
struct Setup {
    program: PathBuf,
    socket: PathBuf,
    leave_running: bool,
    /// What could not be set up here: the tray icon.
    notes: Vec<String>,
}

static SETUP: OnceLock<Setup> = OnceLock::new();
/// The window process last started.
static WINDOW: Mutex<Option<Child>> = Mutex::new(None);
/// No window was started yet.
static FIRST: AtomicBool = AtomicBool::new(true);
/// Set by Quit: every later action is ignored.
static QUITTING: AtomicBool = AtomicBool::new(false);

/// Runs the tray process until Quit. `wake` of the single copy calls
/// [`act`] with [`Action::Search`]. `in_tray`: at sign-in, with "Start in
/// the tray".
pub fn run(leave_running: bool, in_tray: bool) -> ! {
    let mut notes = Vec::new();
    let socket = match window_link::socket_path() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("centersearch-tray: no place for the window's socket: {e}");
            std::process::exit(1);
        }
    };
    let program = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("centersearch-tray"));
    // Kept for as long as the process runs.
    let tray = shell::tray(act)
        .map_err(|e| {
            notes.push(format!(
                "The tray icon could not be shown: {e}. Start CenterSearch again."
            ))
        })
        .ok();
    let hotkey = shell::hotkey(act).ok();
    let _ = SETUP.set(Setup {
        program,
        socket,
        leave_running,
        notes,
    });
    if !shell::stays_hidden(in_tray, tray.is_some()) {
        act(Action::Search);
    }
    let _keep = (tray, hotkey);
    loop {
        std::thread::park();
    }
}

/// Does `action`, from any thread.
pub fn act(action: Action) {
    let Some(setup) = SETUP.get() else {
        return;
    };
    let command = match action {
        Action::Toggle => WindowCommand::Toggle,
        Action::Search => WindowCommand::Search,
        Action::Settings => WindowCommand::Settings,
        Action::Quit => WindowCommand::Quit,
    };
    let Ok(mut window) = WINDOW.lock() else {
        return;
    };
    if QUITTING.load(Ordering::SeqCst) {
        return;
    }
    // One that has no window any more and only finishes its work is left
    // to it.
    if window
        .as_ref()
        .is_some_and(|c| window_link::finishing(c.id()))
        && let Some(mut child) = window.take()
    {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
    // A window that ended is collected here.
    let running = window
        .as_mut()
        .is_some_and(|c| matches!(c.try_wait(), Ok(None)));
    if !running {
        *window = None;
    }
    if window_link::send(&setup.socket, command).unwrap_or(false) {
        if action == Action::Quit {
            QUITTING.store(true, Ordering::SeqCst);
            let child = window.take();
            drop(window);
            // The window asks the service to stop as it ends.
            if let Some(mut c) = child {
                end_within(&mut c, crate::STOP_WAIT + Duration::from_secs(2));
            }
            std::process::exit(0);
        }
        return;
    }
    match action {
        Action::Quit => {
            QUITTING.store(true, Ordering::SeqCst);
            // Started but not listening yet: it ends before the service is
            // asked to stop, so no window is left without a tray.
            if let Some(mut c) = window.take() {
                end_within(&mut c, Duration::ZERO);
            }
            drop(window);
            if !setup.leave_running {
                stop_service();
            }
            std::process::exit(0);
        }
        // Started but not listening yet: it opens with the search box.
        _ if running => {}
        _ => {
            let mut c = Command::new(&setup.program);
            c.arg(crate::WINDOW_ARG);
            if FIRST.swap(false, Ordering::SeqCst) {
                c.arg(crate::FIRST_ARG);
            }
            if setup.leave_running {
                c.arg(crate::LEAVE_SERVICE_RUNNING);
            }
            if action == Action::Settings {
                c.arg(crate::SETTINGS_ARG);
            }
            let mut notes = setup.notes.clone();
            notes.extend(shell::hotkey_note());
            for n in notes {
                c.arg(crate::NOTE_ARG).arg(n);
            }
            match c.spawn() {
                Ok(child) => *window = Some(child),
                Err(e) => eprintln!("centersearch-tray: the window could not be started: {e}"),
            }
        }
    }
}

/// Waits up to `limit` for `child` to end, then ends it with `kill`, except
/// one that finishes its work. `true` when it was not killed.
fn end_within(child: &mut Child, limit: Duration) -> bool {
    let until = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if window_link::finishing(child.id()) => return true,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            _ => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

/// Quit with no window open: asks the service to stop, as the window
/// would.
fn stop_service() {
    let link = Link::start(service_name(), || {});
    let until = Instant::now() + crate::STOP_WAIT;
    while Instant::now() < until {
        if link.events().iter().any(|e| matches!(e, Event::Connected)) {
            link.stop_service(crate::STOP_WAIT);
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_that_ends_is_collected() {
        let mut child = Command::new("true").spawn().unwrap();
        assert!(end_within(&mut child, Duration::from_secs(5)));
        assert!(child.try_wait().unwrap().is_some());
    }

    #[test]
    fn a_child_that_does_not_end_is_killed_after_the_limit() {
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let start = Instant::now();
        assert!(!end_within(&mut child, Duration::from_millis(300)));
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(child.try_wait().unwrap().is_some(), "killed and collected");
    }
}
