//! Installs and removes the access service on Linux. Run by root, for one
//! user at a time: the service is there as long as one user needs it.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};

use zeroize::Zeroizing;

use crate::key;
use crate::list::{List, is_user};
use crate::version::older;

pub const ACCOUNT: &str = "centersearch-access";
const UNIT: &str = "centersearch-access.service";
const UNIT_FILE: &str = "/etc/systemd/system/centersearch-access.service";
const PROGRAM_DIR: &str = "/opt/centersearch-access";
const PROGRAM: &str = "/opt/centersearch-access/centersearch-access";
const DATA_DIR: &str = "/var/lib/centersearch-access";
/// The users allowed.
pub const USERS: &str = "/var/lib/centersearch-access/users";
/// The service's key, sealed to this computer by systemd.
const SEALED_KEY: &str = "/var/lib/centersearch-access/key.sealed";
/// The same as it is, where systemd cannot seal it. Only root reads it.
const PLAIN_KEY: &str = "/var/lib/centersearch-access/key.plain";
/// Users whose programs run without a sign-in only since the installation.
const LINGERS: &str = "/var/lib/centersearch-access/lingers";
/// The key as systemd hands it to the service.
pub const KEY: &str = "/run/credentials/centersearch-access.service/key";

fn unit(key: &str) -> String {
    format!(
        "[Unit]\n\
         Description=CenterSearch Access\n\
         After=local-fs.target\n\
         \n\
         [Service]\n\
         ExecStart={PROGRAM} serve\n\
         User={ACCOUNT}\n\
         AmbientCapabilities=CAP_DAC_READ_SEARCH CAP_SYS_ADMIN\n\
         CapabilityBoundingSet=CAP_DAC_READ_SEARCH CAP_SYS_ADMIN\n\
         NoNewPrivileges=yes\n\
         RestrictAddressFamilies=AF_UNIX\n\
         RestrictNamespaces=yes\n\
         LockPersonality=yes\n\
         MemoryDenyWriteExecute=yes\n\
         LimitCORE=0\n\
         LimitNOFILE=524288\n\
         RuntimeDirectory=centersearch-access\n\
         RuntimeDirectoryMode=0755\n\
         {key}\n\
         Restart=on-failure\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n"
    )
}

/// Whether only root may change `program` or a folder above it.
pub(crate) fn only_root_writes(program: &Path) -> bool {
    let roots = |p: &Path| fs::metadata(p).is_ok_and(|m| m.uid() == 0 && m.mode() & 0o022 == 0);
    fs::canonicalize(program).is_ok_and(|real| real.ancestors().all(roots))
}

/// The system's own copy of a program, which only root may change.
fn system_program(name: &str) -> io::Result<String> {
    let places = ["/usr/bin", "/usr/sbin", "/bin", "/sbin"];
    for place in places.map(|p| format!("{p}/{name}")) {
        if only_root_writes(Path::new(&place)) {
            return Ok(place);
        }
    }
    Err(io::Error::other(format!("{name} is not there")))
}

pub(crate) fn command(name: &str, args: &[&str]) -> io::Result<Command> {
    let mut command = Command::new(system_program(name)?);
    command.args(args).env_clear().stdin(Stdio::null());
    // `dpkg` and `rpm` start further programs of the system.
    command.env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin");
    Ok(command)
}

pub(crate) fn run(name: &str, args: &[&str]) -> io::Result<()> {
    let out = command(name, args)?.output()?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    Err(io::Error::other(format!(
        "{name} {}: {}",
        args.join(" "),
        why.trim()
    )))
}

/// The name of the account with the number `user`; an error when there is
/// none.
fn account_name(user: &str) -> io::Result<String> {
    if !is_user(user) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a user"));
    }
    let out = command("id", &["-nu", user])?.output()?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    match out.status.success() && !name.is_empty() {
        true => Ok(name),
        false => Err(io::Error::new(io::ErrorKind::NotFound, "no such user")),
    }
}

/// A new file put in place at once, with the access rights `mode`.
fn put(path: &str, bytes: &[u8], mode: u32) -> io::Result<()> {
    let new = format!("{path}.new");
    let _ = fs::remove_file(&new);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&new)?;
    file.write_all(bytes)?;
    file.set_permissions(fs::Permissions::from_mode(mode))?;
    file.sync_all()?;
    drop(file);
    fs::rename(&new, path)
}

fn folder(path: &str) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

/// Makes the service's key unless there is one; the line of the unit that
/// hands it over.
fn key_line() -> io::Result<String> {
    let there = |path: &str| Path::new(path).exists();
    if !there(SEALED_KEY) && !there(PLAIN_KEY) {
        let key = key::new_key()?;
        if seal_key(&*key).is_err() {
            let _ = fs::remove_file(SEALED_KEY);
            put(PLAIN_KEY, &*key, 0o400)?;
        }
    }
    Ok(match there(SEALED_KEY) {
        true => format!("LoadCredentialEncrypted=key:{SEALED_KEY}"),
        false => format!("LoadCredential=key:{PLAIN_KEY}"),
    })
}

/// Has systemd seal the key to this computer, with its security chip when
/// there is one.
fn seal_key(key: &[u8]) -> io::Result<()> {
    let mut sealing = command("systemd-creds", &["encrypt", "--name=key", "-", "-"])?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = sealing.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let sent = input.write_all(key);
    drop(input);
    let out = sealing.wait_with_output()?;
    sent?;
    if !out.status.success() || out.stdout.is_empty() {
        return Err(io::Error::other("systemd cannot seal a key"));
    }
    put(SEALED_KEY, &out.stdout, 0o400)
}

/// Installs the service, or brings it up to date, and allows `user`. With
/// `replace_older` a CenterSearch installed for the whole computer is
/// removed first.
pub fn install(user: &str, replace_older: bool) -> io::Result<()> {
    let name = account_name(user)?;
    if replace_older {
        crate::older::remove()?;
    }
    if !command("id", &["-u", ACCOUNT])?.output()?.status.success() {
        run(
            "useradd",
            &[
                "--system",
                "--no-create-home",
                "--user-group",
                "--shell",
                "/usr/sbin/nologin",
                ACCOUNT,
            ],
        )?;
    }
    folder(PROGRAM_DIR)?;
    folder(DATA_DIR)?;
    let mut changed = false;
    let there = Command::new(PROGRAM).arg("version").env_clear().output();
    let there = there.map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
    let own = fs::read("/proc/self/exe")?;
    let newer = there.is_ok_and(|there| older(env!("CARGO_PKG_VERSION"), &there));
    if !newer && fs::read(PROGRAM).ok().as_ref() != Some(&own) {
        put(PROGRAM, &own, 0o755)?;
        changed = true;
    }
    let unit = unit(&key_line()?);
    if !newer && fs::read_to_string(UNIT_FILE).ok().as_ref() != Some(&unit) {
        put(UNIT_FILE, unit.as_bytes(), 0o644)?;
        changed = true;
    }
    if changed {
        run("systemctl", &["daemon-reload"])?;
        run("systemctl", &["enable", UNIT])?;
        run("systemctl", &["restart", UNIT])?;
    } else {
        run("systemctl", &["start", UNIT])?;
    }
    // The user's programs start with the computer.
    if !Path::new("/var/lib/systemd/linger").join(&name).exists() {
        run("loginctl", &["enable-linger", &name])?;
        List::new(LINGERS).add(user)?;
    }
    // Last: whoever is on the list has all of the above.
    List::new(USERS).add(user)?;
    fs::set_permissions(USERS, fs::Permissions::from_mode(0o644))
}

/// Takes `user` off the list, and the whole service away after the last.
pub fn remove(user: &str) -> io::Result<()> {
    if !is_user(user) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a user"));
    }
    if !Path::new(DATA_DIR).is_dir() {
        return Ok(());
    }
    let lingers = List::new(LINGERS);
    if lingers.allows(user) {
        // An account deleted since has nothing left to switch off.
        if let Ok(name) = account_name(user) {
            run("loginctl", &["disable-linger", &name])?;
        }
        lingers.remove(user)?;
    }
    if List::new(USERS).remove(user)? > 0 {
        return Ok(());
    }
    if Path::new(UNIT_FILE).exists() {
        run("systemctl", &["disable", "--now", UNIT])?;
        fs::remove_file(UNIT_FILE)?;
        run("systemctl", &["daemon-reload"])?;
    }
    for path in [PROGRAM_DIR, DATA_DIR] {
        match fs::remove_dir_all(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    run("userdel", &[ACCOUNT])
}

/// The service's key, as systemd handed it over.
pub fn handed_key() -> io::Result<Zeroizing<Vec<u8>>> {
    fs::read(KEY).map(Zeroizing::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_gives_the_service_two_rights_and_no_more() {
        let unit = unit("LoadCredential=key:/k");
        let caps = "CAP_DAC_READ_SEARCH CAP_SYS_ADMIN\n";
        assert!(unit.contains(&format!("\nAmbientCapabilities={caps}")));
        assert!(unit.contains(&format!("\nCapabilityBoundingSet={caps}")));
        assert!(unit.contains("\nUser=centersearch-access\n"));
        assert!(!unit.contains("\nPrivate") && !unit.contains("\nProtect"));
    }

    #[test]
    fn root_and_accounts_that_are_not_there_are_refused() {
        for user in ["0", "root", "", "4242424242"] {
            assert!(account_name(user).is_err(), "{user:?}");
        }
    }
}
