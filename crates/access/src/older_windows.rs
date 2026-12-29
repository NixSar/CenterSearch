//! A CenterSearch installed for the whole computer (Windows): whether there
//! is one, and removing it. Every account keeps its saved searches, search
//! history and commands.

use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_System};

use crate::sys::{delete, known_folder};

const FOLDER: &str = "CenterSearch";
/// How long its service may take to save its index and stop.
const LONGEST: Duration = Duration::from_secs(180);

fn programs() -> io::Result<PathBuf> {
    Ok(known_folder(&FOLDERID_ProgramFiles, None)?.join(FOLDER))
}

/// The index, the settings and the log.
fn data() -> io::Result<PathBuf> {
    Ok(known_folder(&FOLDERID_ProgramData, None)?.join(FOLDER))
}

/// Only an administrator can put its programs there; every account can make
/// a folder of the data's name.
pub fn is_there() -> bool {
    programs().is_ok_and(|folder| folder.exists())
}

fn run(program: &Path, args: &[&str]) -> io::Result<()> {
    let out = Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    match out.status.success() {
        true => Ok(()),
        false => Err(io::Error::other(format!(
            "{} ended with {}: {}",
            program.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ))),
    }
}

/// Removes it, its index and its settings. Needs administrator rights.
pub fn remove() -> io::Result<()> {
    let programs = programs()?;
    let remover = programs.join("unins000.exe");
    let service = programs.join("centersearch-service.exe");
    if remover.exists() {
        run(
            &remover,
            &["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"],
        )?;
        // It goes on in a copy of itself.
        let since = Instant::now();
        while service.exists() {
            if since.elapsed() > LONGEST {
                return Err(io::ErrorKind::TimedOut.into());
            }
            thread::sleep(Duration::from_millis(200));
        }
    } else if service.exists() {
        let taskkill = known_folder(&FOLDERID_System, None)?.join("taskkill.exe");
        // It refuses when no window is open.
        let _ = run(&taskkill, &["/f", "/im", "centersearch-tray.exe"]);
        run(&service, &["uninstall"])?;
    }
    for folder in [data()?, programs] {
        delete(&folder)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", folder.display())))?;
    }
    Ok(())
}
