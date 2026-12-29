//! A CenterSearch installed for the whole computer (Linux): whether there is
//! one, and removing it. Every account keeps its saved searches, search
//! history and commands.

use std::fs;
use std::io;
use std::path::Path;

use crate::install::{command, only_root_writes, run};

const PROGRAMS: &str = "/opt/centersearch";
const REMOVER: &str = "/opt/centersearch/uninstall.sh";
const UNIT: &str = "/etc/systemd/system/centersearch.service";
/// The index, the settings and the log.
const DATA: [&str; 3] = [
    "/var/lib/centersearch",
    "/etc/centersearch",
    "/var/log/centersearch",
];
const PLUGIN_ACCOUNT: &str = "centersearch-plugin";

fn there(path: &str) -> bool {
    Path::new(path).exists()
}

pub fn is_there() -> bool {
    there(PROGRAMS) || DATA.into_iter().any(there)
}

/// Whether `name args` ends well and says `word`.
fn says(name: &str, args: &[&str], word: &str) -> bool {
    let out = command(name, args).and_then(|mut c| c.output());
    out.is_ok_and(|out| out.status.success() && String::from_utf8_lossy(&out.stdout).contains(word))
}

/// Removes it, its index and its settings. Run by root.
pub fn remove() -> io::Result<()> {
    let status = ["-W", "-f=${db:Status-Status}", "centersearch"];
    if says("dpkg-query", &status, "installed") && !says("dpkg-query", &status, "not-installed") {
        run("dpkg", &["-r", "centersearch"])?;
    } else if says("rpm", &["-q", "centersearch"], "centersearch") {
        run("rpm", &["-e", "centersearch"])?;
    } else if there(REMOVER) {
        if !only_root_writes(Path::new(REMOVER)) {
            return Err(io::Error::other(format!(
                "{REMOVER} can be changed by others than root, so it is not run"
            )));
        }
        run("sh", &[REMOVER, "--keep"])?;
    }
    // Its files were copied there without a package or its installer.
    if there(UNIT) {
        run("systemctl", &["disable", "--now", "centersearch.service"])?;
        fs::remove_file(UNIT)?;
        run("systemctl", &["daemon-reload"])?;
    }
    for folder in DATA.into_iter().chain([PROGRAMS]) {
        match fs::remove_dir_all(folder) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                return Err(io::Error::new(e.kind(), format!("{folder}: {e}")));
            }
            _ => {}
        }
    }
    // Not there without plugins.
    let _ = run("userdel", &[PLUGIN_ACCOUNT]);
    Ok(())
}
