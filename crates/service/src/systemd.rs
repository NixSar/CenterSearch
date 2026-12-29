//! Linux `install` and `uninstall`, for the account that runs them: the
//! systemd unit that runs the account's service, and the desktop autostart
//! entry that starts the tray app at sign-in. The file work takes the home
//! folder, so tests hand it a test folder and install nothing.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

/// The systemd unit, below the home folder.
pub const UNIT_FILE: &str = ".config/systemd/user/centersearch.service";
/// The tray app's autostart entry. It has the name of the entry in the
/// applications menu, `centersearch.desktop`: KDE files Ctrl+Alt+S under it.
pub const AUTOSTART_FILE: &str = ".config/autostart/centersearch.desktop";
/// The link `systemctl enable` makes so the service starts.
const WANTS_LINK: &str = ".config/systemd/user/default.target.wants/centersearch.service";
const UNIT: &str = "centersearch.service";
/// Where systemctl may be: only a root-owned one is run.
const SYSTEMCTL: [&str; 2] = ["/usr/bin/systemctl", "/bin/systemctl"];

/// Whether `path` can go into the unit and the autostart entry between
/// quotation marks: a full path without `..` and without a character that
/// those files read as something else.
pub fn plain_path(path: &Path) -> bool {
    let Some(s) = path.to_str() else {
        return false;
    };
    path.is_absolute()
        && !path.components().any(|c| c == Component::ParentDir)
        && !s.contains(|c: char| c.is_control() || matches!(c, '"' | '\\' | '%' | '$' | '`'))
}

/// Whether only root may change `program`: root owns it and every folder
/// above it, and none of them lets the group or others write.
fn only_root_writes(program: &Path) -> io::Result<bool> {
    let program = fs::canonicalize(program)?;
    for p in program.ancestors() {
        let m = fs::metadata(p)?;
        if m.uid() != 0 || m.mode() & 0o022 != 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

fn home() -> io::Result<PathBuf> {
    let user = channel::current_user()?;
    let home = user.parse().ok().and_then(fs_network::home_of);
    home.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "this account has no home folder"))
}

/// Starts the service now and whenever the account's programs start: at
/// sign-in, or with the computer for an account the access service was
/// installed for. The tray app starts at sign-in.
pub fn add(program: &Path, tray: &Path) -> io::Result<()> {
    write_files(&home()?, program, tray)?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", UNIT])?;
    systemctl(&["restart", UNIT])
}

/// Stops the service, if it is installed.
pub fn stop() -> io::Result<()> {
    if home()?.join(UNIT_FILE).exists() {
        systemctl(&["stop", UNIT])?;
    }
    Ok(())
}

/// Neither starts any more.
pub fn remove() -> io::Result<()> {
    remove_files(&home()?)?;
    systemctl(&["daemon-reload"])
}

/// Writes the unit, which runs `program service`, and the autostart entry,
/// which starts `tray` at sign-in, below `home`.
fn write_files(home: &Path, program: &Path, tray: &Path) -> io::Result<()> {
    let unit = format!(
        "[Unit]\n\
         Description=CenterSearch\n\
         \n\
         [Service]\n\
         ExecStart=\"{}\" service\n\
         Restart=on-failure\n\
         LimitCORE=0\n\
         Delegate=yes\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        program.display()
    );
    let entry = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=CenterSearch\n\
         Exec=\"{}\" {}\n",
        tray.display(),
        crate::AT_SIGN_IN
    );
    write(&home.join(UNIT_FILE), &unit)?;
    write(&home.join(AUTOSTART_FILE), &entry)
}

/// Removes the unit, systemd's link to it and the autostart entry below
/// `home`. Files that are not there are fine.
fn remove_files(home: &Path) -> io::Result<()> {
    for f in [WANTS_LINK, UNIT_FILE, AUTOSTART_FILE] {
        match fs::remove_file(home.join(f)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// Runs the system's own systemctl for this account's services, never one
/// found through the caller's search path. It finds them through the
/// account's folder in `/run`, the one setting it is given.
fn systemctl(args: &[&str]) -> io::Result<()> {
    let program = SYSTEMCTL
        .into_iter()
        .find(|p| only_root_writes(Path::new(p)).unwrap_or(false))
        .ok_or_else(|| io::Error::other("systemctl is not there"))?;
    let run = format!("/run/user/{}", channel::current_user()?);
    let out = Command::new(program)
        .arg("--user")
        .args(args)
        .env_clear()
        .env("XDG_RUNTIME_DIR", run)
        .stdin(Stdio::null())
        .output()?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    Err(io::Error::other(format!(
        "systemctl --user {}: {}",
        args.join(" "),
        why.trim()
    )))
}

/// Written to a new file first and then put in place.
fn write(path: &Path, text: &str) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let new: PathBuf = path.with_extension("new");
    let mut f = fs::File::create(&new)?;
    f.write_all(text.as_bytes())?;
    f.set_permissions(fs::Permissions::from_mode(0o644))?;
    f.sync_all()?;
    drop(f);
    fs::rename(&new, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let base = test_folders::small();
        let p = base.join("unit").join("service").join(name);
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn install_writes_the_unit_and_the_autostart_entry_and_uninstall_removes_them() {
        let home = folder("systemd-files");
        let program = Path::new("/home/a b/.local/opt/centersearch/centersearch-service");
        let tray = Path::new("/home/a b/.local/opt/centersearch/centersearch-tray");
        write_files(&home, program, tray).unwrap();

        let unit = home.join(UNIT_FILE);
        assert_eq!(
            fs::read_to_string(&unit).unwrap(),
            "[Unit]\n\
             Description=CenterSearch\n\
             \n\
             [Service]\n\
             ExecStart=\"/home/a b/.local/opt/centersearch/centersearch-service\" service\n\
             Restart=on-failure\n\
             LimitCORE=0\n\
             Delegate=yes\n\
             \n\
             [Install]\n\
             WantedBy=default.target\n"
        );
        // Named as the menu entry: the desktop takes both for one program,
        // and Ctrl+Alt+S stays with it.
        let entry = home.join(".config/autostart/centersearch.desktop");
        assert_eq!(
            fs::read_to_string(&entry).unwrap(),
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=CenterSearch\n\
             Exec=\"/home/a b/.local/opt/centersearch/centersearch-tray\" --at-sign-in\n"
        );
        // Written over the old files, as a second install does.
        write_files(&home, program, tray).unwrap();

        // systemd's start-up link, left behind when the unit was deleted by
        // hand, goes too.
        let wants = home.join(WANTS_LINK);
        fs::create_dir_all(wants.parent().unwrap()).unwrap();
        fs::write(&wants, b"").unwrap();
        remove_files(&home).unwrap();
        assert!(!unit.exists() && !entry.exists() && !wants.exists());
        // Nothing there to remove is fine.
        remove_files(&home).unwrap();
    }

    #[test]
    fn a_path_that_would_be_read_as_something_else_is_refused() {
        assert!(plain_path(Path::new("/home/é b/.local/opt/centersearch/x")));
        for p in [
            "opt/centersearch-service",
            "/opt/a\"b/centersearch-service",
            "/opt/a%b/centersearch-service",
            "/opt/a$b/centersearch-service",
            "/opt/a\\b/centersearch-service",
            "/opt/a\nb/centersearch-service",
            "/opt/../tmp/centersearch-service",
        ] {
            assert!(!plain_path(Path::new(p)), "{p:?}");
        }
    }

    #[test]
    fn a_program_others_may_replace_is_not_the_systems() {
        // Root owns /usr/bin and everything above it, and only root writes there.
        assert!(only_root_writes(Path::new("/usr/bin/env")).unwrap());
        let dir = folder("systemd-place");
        let program = dir.join("systemctl");
        fs::write(&program, b"").unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(!only_root_writes(&program).unwrap());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    }
}
