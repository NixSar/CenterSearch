//! Network folders as sources.
//!
//! A network folder is kept in the settings by its path, not by a drive:
//! `net:` and the path, in lower case on Windows, where paths ignore case.
//! Scanning and following changes are fs-generic's; this crate says which
//! paths are network folders, how a source is keyed, and how often one is
//! scanned again.

use std::path::{Component, Path};

mod open;
#[cfg(target_os = "linux")]
pub mod shown;
#[cfg(target_os = "linux")]
mod smb;
mod sys;

#[cfg(target_os = "linux")]
pub use open::net_dir;
pub use open::{Folder, Problem, SignIn, close_others, folder_at, open};

/// Starts the settings key of a network source.
pub const PREFIX: &str = "net:";

/// Network sources are scanned again on a schedule: Linux reports no
/// changes made by other computers on network mounts. On Windows the share
/// reports them.
pub const SCHEDULED: bool = cfg!(not(windows));

/// How often a network source on Linux is scanned again, unless set.
pub const DEFAULT_RESCAN_MINUTES: u32 = 15;

/// Room for change reports on a share: the most SMB passes.
pub const SHARE_BUFFER_BYTES: usize = 64 * 1024;

/// Linux file systems of network mounts: those the system makes, and the
/// one this program shows its shares in.
pub const NETWORK_FILE_SYSTEMS: [&str; 5] = ["cifs", "smb3", "nfs", "nfs4", "fuse.centersearch"];

/// Whether a settings key names a network source.
pub fn is_network_key(key: &str) -> bool {
    key.starts_with(PREFIX)
}

/// The settings key of the network folder at `path`, which [`check`] has
/// accepted.
pub fn key_of(path: &str) -> String {
    let path = trimmed(path);
    if cfg!(windows) {
        format!("{PREFIX}{}", path.to_lowercase())
    } else {
        format!("{PREFIX}{path}")
    }
}

fn trimmed(path: &str) -> &str {
    let t = path.trim_end_matches(['\\', '/']);
    if t.is_empty() { path } else { t }
}

/// The Windows form of a share path: `\\server\share\folder`, with `\` as
/// separator and none at the end. `None` when `path` is not one.
pub fn unc(path: &str) -> Option<String> {
    let p = path.replace('/', "\\");
    let rest = p.strip_prefix(r"\\")?;
    let parts: Vec<&str> = rest.split('\\').filter(|s| !s.is_empty()).collect();
    // A server and a share at least.
    let server = parts.first().filter(|_| parts.len() >= 2)?;
    // Device paths (`\\?\`, `\\.\`) are not shares.
    if matches!(*server, "?" | ".") || parts.iter().any(|s| matches!(*s, "." | "..")) {
        return None;
    }
    Some(format!(r"\\{}", parts.join("\\")))
}

/// The share itself, `\\server\share\`, of a path [`unc`] accepts.
pub fn share_root(unc_path: &str) -> Option<String> {
    let rest = unc_path.strip_prefix(r"\\")?;
    let mut parts = rest.split('\\');
    let (server, share) = (parts.next()?, parts.next()?);
    Some(format!(r"\\{server}\{share}\"))
}

/// One network mount from `/proc/self/mountinfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub point: String,
    pub file_system: String,
    /// What is mounted: `//server/share` or `server:/path`.
    pub source: String,
}

/// The network mounts in the text of `/proc/self/mountinfo`. Mount points
/// have the escapes the system writes (`\040` and the like) undone.
pub fn network_mounts(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let point = unescape(left.split(' ').nth(4)?);
            let mut r = right.split(' ');
            let file_system = r.next()?.to_owned();
            let source = unescape(r.next()?);
            NETWORK_FILE_SYSTEMS
                .contains(&file_system.as_str())
                .then_some(Mount {
                    point,
                    file_system,
                    source,
                })
        })
        .collect()
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            out.push((b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The network mount holding `path` (an absolute path without `.` or
/// `..`): the one with the longest mount point at or above it.
pub fn mount_of<'a>(mounts: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    mounts
        .iter()
        .filter(|m| path.starts_with(&m.point))
        .max_by_key(|m| m.point.len())
}

/// Checks a path given for a network folder and returns it in the form
/// kept: on Windows a share path ([`unc`]); on Linux an absolute path at
/// or below one of `mounts`. The error is the message for the user.
pub fn check(path: &str, mounts: &[Mount]) -> Result<String, String> {
    if cfg!(windows) {
        return unc(path).ok_or_else(|| {
            "That is not a network folder. Enter it as \\\\server\\share or a folder \
             inside it, or pick a folder on a mapped network drive."
                .to_owned()
        });
    }
    let p = Path::new(trimmed(path));
    if !p.is_absolute()
        || p.components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
    {
        return Err("Enter the network folder's full path.".to_owned());
    }
    if mount_of(mounts, p).is_none() {
        return Err(
            "That is not a network folder. Enter it as \\\\server\\share\\folder, or the path of a \
             folder on a network drive the system mounted."
                .to_owned(),
        );
    }
    Ok(p.display().to_string())
}

/// The rescan interval in use for a source set to `minutes`.
pub fn rescan_minutes(minutes: Option<u32>) -> u32 {
    minutes.unwrap_or(DEFAULT_RESCAN_MINUTES)
}

/// How a network source's folder lies to another's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overlap {
    Same,
    /// Inside the other.
    Inside,
    /// Holds the other.
    Holds,
}

/// How the network folder keyed `key` lies to the one keyed `other`;
/// `None` when neither holds the other.
pub fn overlap(key: &str, other: &str) -> Option<Overlap> {
    let parts = |k: &str| -> Vec<String> {
        k.strip_prefix(PREFIX)
            .unwrap_or(k)
            .split(['\\', '/'])
            .filter(|s| !s.is_empty())
            .map(|s| {
                if cfg!(windows) {
                    s.to_lowercase()
                } else {
                    s.to_owned()
                }
            })
            .collect()
    };
    let (a, b) = (parts(key), parts(other));
    let n = a.len().min(b.len());
    if a[..n] != b[..n] {
        return None;
    }
    Some(match a.len().cmp(&b.len()) {
        std::cmp::Ordering::Equal => Overlap::Same,
        std::cmp::Ordering::Greater => Overlap::Inside,
        std::cmp::Ordering::Less => Overlap::Holds,
    })
}

/// The network mounts the system has now; none on Windows.
pub fn system_mounts() -> Vec<Mount> {
    if cfg!(target_os = "linux") {
        // One name that is not valid Unicode spoils that name alone.
        std::fs::read("/proc/self/mountinfo")
            .map(|t| network_mounts(&String::from_utf8_lossy(&t)))
            .unwrap_or_default()
    } else {
        Vec::new()
    }
}

/// The name of the account a source belongs to (a Windows security id, a
/// Linux user id); `None` when the system does not know it.
pub fn account_name(owner: &str) -> Option<String> {
    sys::account_name(owner).filter(|n| !n.is_empty())
}

/// The home folder of the account with this user id (Linux).
#[cfg(target_os = "linux")]
pub fn home_of(uid: u32) -> Option<std::path::PathBuf> {
    sys::home_of(uid).filter(|home| home.is_absolute())
}

/// While held, the calling thread reaches shares as a source's owner
/// (see [`act_as`]).
pub struct Acting(#[allow(dead_code)] sys::Acting);

/// Makes the calling thread reach shares as the account `owner` until the
/// value returned is dropped. Windows: with this program's own sign-in or the
/// window's ([`use_sign_in`]), so its own share connections are used; `None`
/// while there is none, and for another account.
/// Linux: the service reads network mounts as itself; always `Some`.
pub fn act_as(owner: &str) -> Option<Acting> {
    sys::act_as(owner).map(Acting)
}

/// Gives this program a sign-in of its account, from the window: a program
/// started before anybody signed in has none to reach shares with. The error
/// says why it cannot be used.
#[cfg(windows)]
pub fn use_sign_in(token: std::os::windows::io::OwnedHandle) -> Result<(), &'static str> {
    sys::use_sign_in(token)
}

/// This program's account (Windows security id) while [`act_as`] has a sign-in
/// of it. Empty on Linux.
pub fn signed_in() -> Vec<String> {
    #[cfg(windows)]
    {
        sys::signed_in().into_iter().collect()
    }
    #[cfg(not(windows))]
    Vec::new()
}

/// Whether `owner` is among the accounts `signed_in` gave (security ids,
/// compared as [`act_as`] does, ignoring case).
pub fn is_signed_in(owner: &str, signed_in: &[String]) -> bool {
    signed_in.iter().any(|s| s.eq_ignore_ascii_case(owner))
}

/// The hook that makes an indexer's threads reach the share as `owner`
/// (Windows); `None` on Linux. A thread that cannot (the owner signed out)
/// acts as the anonymous account, never as the service: the share refuses
/// it, the scan is cut short and the entries stay, and no credentials of
/// this computer are offered to the server.
pub fn thread_hook(owner: &str) -> Option<fs_generic::ThreadHook> {
    #[cfg(windows)]
    {
        let owner = owner.to_owned();
        Some(fs_generic::ThreadHook(std::sync::Arc::new(
            move || match act_as(&owner) {
                Some(acting) => Box::new(acting) as Box<dyn std::any::Any>,
                None => Box::new(sys::act_anonymous()),
            },
        )))
    }
    #[cfg(not(windows))]
    {
        let _ = owner;
        None
    }
}

/// Whether `path` lies on a network mount the system has now (Linux; on
/// Windows always `true`). A network source's scan counts as whole only
/// then: with the mount gone, its mount point is an empty local folder.
pub fn on_network_mount(path: &Path) -> bool {
    !cfg!(target_os = "linux") || mount_of(&system_mounts(), path).is_some()
}

/// What a network source shows as its file system: on Linux the mount's
/// (`cifs`, `nfs4`, ...), on Windows `network`.
pub fn file_system(path: &str) -> String {
    mount_of(&system_mounts(), Path::new(path))
        .map_or_else(|| "network".to_owned(), |m| m.file_system.clone())
}

/// A number for a network source in place of a drive's serial number,
/// the same for the same key every time (FNV-1a).
pub fn serial_of(key: &str) -> u64 {
    key.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_paths_are_read_and_kept_in_one_form() {
        assert_eq!(unc(r"\\nas\photos").as_deref(), Some(r"\\nas\photos"));
        assert_eq!(
            unc(r"\\NAS\Photos\2026\").as_deref(),
            Some(r"\\NAS\Photos\2026")
        );
        assert_eq!(unc("//nas/photos/a").as_deref(), Some(r"\\nas\photos\a"));
        assert_eq!(unc(r"\\nas"), None);
        assert_eq!(unc(r"\\nas\"), None);
        assert_eq!(unc(r"\\?\C:\x"), None);
        assert_eq!(unc(r"\\.\pipe\x"), None);
        assert_eq!(unc(r"\\nas\photos\..\other"), None);
        assert_eq!(unc(r"C:\photos"), None);
        assert_eq!(
            share_root(r"\\nas\photos\2026").as_deref(),
            Some(r"\\nas\photos\")
        );
    }

    #[test]
    fn keys_mark_network_sources() {
        let k = key_of(r"\\NAS\Photos\");
        assert!(is_network_key(&k));
        assert!(!is_network_key("1234-5678"));
        if cfg!(windows) {
            assert_eq!(k, r"net:\\nas\photos");
        }
        assert_eq!(key_of("/mnt/nas/"), "net:/mnt/nas");
    }

    const MOUNTINFO: &str = "22 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n\
        40 22 0:50 / /mnt/nas rw,relatime shared:30 - cifs //192.168.77.1/cs-share rw,vers=3.1.1\n\
        41 22 0:51 / /mnt/my\\040nfs rw - nfs4 server:/export rw\n\
        42 40 0:52 / /mnt/nas/inner rw - smb3 //other/x rw\n\
        43 22 0:53 / /run/user/1000/gvfs rw - fuse.gvfsd-fuse gvfsd-fuse rw\n";

    #[test]
    fn network_mounts_are_found_in_the_mount_list() {
        let m = network_mounts(MOUNTINFO);
        let points: Vec<&str> = m.iter().map(|m| m.point.as_str()).collect();
        assert_eq!(points, ["/mnt/nas", "/mnt/my nfs", "/mnt/nas/inner"]);
        assert_eq!(m[0].source, "//192.168.77.1/cs-share");
        assert_eq!(m[1].file_system, "nfs4");
        assert_eq!(
            mount_of(&m, Path::new("/mnt/nas/inner/a")).map(|m| m.source.as_str()),
            Some("//other/x")
        );
        assert_eq!(
            mount_of(&m, Path::new("/mnt/nas/a")).map(|m| m.point.as_str()),
            Some("/mnt/nas")
        );
        assert!(mount_of(&m, Path::new("/mnt/nasty")).is_none());
        assert!(mount_of(&m, Path::new("/home/a")).is_none());
    }

    #[test]
    fn paths_given_are_checked() {
        let m = network_mounts(MOUNTINFO);
        if cfg!(windows) {
            assert_eq!(check(r"\\nas\photos\", &m).unwrap(), r"\\nas\photos");
            assert!(check(r"C:\photos", &m).is_err());
        } else {
            assert_eq!(check("/mnt/nas/photos/", &m).unwrap(), "/mnt/nas/photos");
            assert!(check("/home/a", &m).is_err());
            assert!(check("mnt/nas", &m).is_err());
            assert!(check("/mnt/nas/../etc", &m).is_err());
        }
    }

    #[test]
    fn overlapping_folders_are_told_apart() {
        let k = |p: &str| key_of(p);
        if cfg!(windows) {
            assert_eq!(
                overlap(&k(r"\\NAS\Photos"), &k(r"\\nas\photos\")),
                Some(Overlap::Same)
            );
            assert_eq!(
                overlap(&k(r"\\nas\photos\2026"), &k(r"\\nas\photos")),
                Some(Overlap::Inside)
            );
            assert_eq!(
                overlap(&k(r"\\nas\photos"), &k(r"\\nas\photos\2026")),
                Some(Overlap::Holds)
            );
            assert_eq!(overlap(&k(r"\\nas\photos"), &k(r"\\nas\photos2")), None);
            assert_eq!(overlap(&k(r"\\nas\a"), &k(r"\\other\a")), None);
        } else {
            assert_eq!(
                overlap(&k("/mnt/nas/"), &k("/mnt/nas")),
                Some(Overlap::Same)
            );
            assert_eq!(
                overlap(&k("/mnt/nas/a"), &k("/mnt/nas")),
                Some(Overlap::Inside)
            );
            assert_eq!(
                overlap(&k("/mnt/nas"), &k("/mnt/nas/a")),
                Some(Overlap::Holds)
            );
            assert_eq!(overlap(&k("/mnt/nas"), &k("/mnt/nasty")), None);
            assert_eq!(overlap(&k("/mnt/Nas"), &k("/mnt/nas")), None);
        }
    }

    #[test]
    fn this_account_has_a_name() {
        #[cfg(windows)]
        let me = {
            // The local system account always exists.
            "S-1-5-18"
        };
        #[cfg(not(windows))]
        let me = "0";
        assert!(account_name(me).is_some_and(|n| !n.is_empty()));
        assert_eq!(account_name("not an account"), None);
    }

    #[test]
    fn only_signed_in_accounts_are_acted_as() {
        if cfg!(windows) {
            assert!(act_as("S-1-5-21-1-2-3-4").is_none());
            assert!(thread_hook("S-1-5-21-1-2-3-4").is_some());
        } else {
            assert!(act_as("1000").is_some());
            assert!(thread_hook("1000").is_none());
        }
    }

    #[test]
    fn serials_stay_the_same_for_a_key() {
        assert_eq!(serial_of("net:/mnt/a"), serial_of("net:/mnt/a"));
        assert_ne!(serial_of("net:/mnt/a"), serial_of("net:/mnt/b"));
    }

    #[test]
    fn the_rescan_interval_has_a_default() {
        assert_eq!(rescan_minutes(None), 15);
        assert_eq!(rescan_minutes(Some(60)), 60);
    }
}
