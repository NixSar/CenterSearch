//! Opening a network folder: whether it can be listed now, and if not, why.
//! On Linux a folder given as `\\server\share\folder` is connected here
//! first (`sys/linux.rs`); every other one is reached as the system has it.

use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use zeroize::Zeroizing;

#[cfg(target_os = "linux")]
use crate::unc;
use crate::{Mount, act_as, check, on_network_mount};

/// Where the shares CenterSearch connects itself are shown (Linux).
#[cfg(target_os = "linux")]
pub fn net_dir() -> String {
    let (user, _) = crate::sys::this_user();
    format!("/run/user/{user}/centersearch/net")
}

/// A network folder that was asked for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Folder {
    /// Where it is read.
    pub path: String,
    /// `\\server\share\folder` when this service connects it itself (Linux);
    /// empty otherwise.
    pub share: String,
}

/// The account a share is opened with (Linux).
#[derive(Clone, PartialEq, Eq)]
pub struct SignIn {
    /// `name`, `DOMAIN\name` or `name@domain`.
    pub user: String,
    pub password: Zeroizing<String>,
}

/// Why a network folder cannot be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    NoServer,
    NoFolder,
    Denied,
    /// The share wants a username and password, or others than it got.
    SignIn,
    NoAnswer,
    /// Its owner is not signed in to this computer (Windows).
    OwnerAway,
    /// This Linux has nothing to show a share with.
    NoSupport,
    /// The server speaks only older versions of SMB.
    TooOld,
    Other(i32),
}

impl Problem {
    /// The message for the user.
    pub fn text(self) -> String {
        match self {
            Self::NoServer => "That server was not found, or it shares no files. Check its name and that it is on.".into(),
            Self::NoFolder => "That folder does not exist on the server. Check the path.".into(),
            Self::Denied => "The server denied this account access to that folder. Sign in with another account, or allow this one there.".into(),
            Self::SignIn => "The username or password is wrong.".into(),
            Self::NoAnswer => {
                "The server did not answer. Check that it is on and connected to the network."
                    .into()
            }
            Self::OwnerAway => {
                "Your Windows account's session was not found. Sign in to Windows and try again."
                    .into()
            }
            Self::NoSupport => {
                "Network folders need the package fuse3, which is not installed. Install it, \
                 then try again."
                    .into()
            }
            Self::TooOld => {
                "That server does not offer SMB 3, which CenterSearch needs. Turn SMB 3 on there."
                    .into()
            }
            Self::Other(code) => format!(
                "That folder could not be opened: {}. Check the path, then try again.",
                io::Error::from_raw_os_error(code)
            ),
        }
    }

    /// Another username or password may help.
    pub fn sign_in_may_help(self) -> bool {
        matches!(self, Self::SignIn | Self::Denied)
    }

    /// What a failed listing means.
    #[cfg(windows)]
    pub(crate) fn of(e: &io::Error) -> Self {
        match e.raw_os_error() {
            Some(5 | 65) => Self::Denied,
            // Wrong or missing sign-in, its limits, an expired or disabled
            // account, a guest refused by this computer's own policy.
            Some(86 | 1244 | 1272 | 1312 | 1326..=1331 | 1907 | 1909 | 2202) => Self::SignIn,
            Some(51 | 53 | 1203 | 1214) => Self::NoServer,
            Some(2 | 3 | 67) => Self::NoFolder,
            Some(54 | 59 | 64 | 121 | 1231 | 1232 | 1460) => Self::NoAnswer,
            Some(code) => Self::Other(code),
            None => Self::NoAnswer,
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn of(e: &io::Error) -> Self {
        match e.raw_os_error() {
            Some(libc::EACCES | libc::EPERM) => Self::Denied,
            Some(libc::EKEYREJECTED) => Self::SignIn,
            Some(libc::ENOENT | libc::ENOTDIR) => Self::NoFolder,
            Some(libc::ECONNREFUSED) => Self::NoServer,
            Some(libc::ENOPKG) => Self::NoSupport,
            Some(libc::EOPNOTSUPP) => Self::TooOld,
            Some(
                libc::ETIMEDOUT
                | libc::ECONNRESET
                | libc::EPIPE
                | libc::EHOSTDOWN
                | libc::EHOSTUNREACH
                | libc::ENETUNREACH
                | libc::EAGAIN
                | libc::ENOTCONN,
            ) => Self::NoAnswer,
            Some(code) => Self::Other(code),
            None => Self::NoAnswer,
        }
    }

    /// The error another program gets for it.
    #[cfg(target_os = "linux")]
    pub(crate) fn errno(self) -> i32 {
        match self {
            Self::SignIn | Self::Denied => libc::EACCES,
            Self::NoFolder => libc::ENOENT,
            Self::Other(code) => code,
            _ => libc::ENOTCONN,
        }
    }
}

/// The network folder at the path given: a share path, or on Linux also an
/// absolute path at or below one of `mounts`. The error is the message for
/// the user.
pub fn folder_at(path: &str, mounts: &[Mount]) -> Result<Folder, String> {
    #[cfg(target_os = "linux")]
    if path.starts_with(r"\\") || path.starts_with("//") {
        let share =
            unc(path).ok_or("Enter the folder as \\\\server\\share or a folder inside it.")?;
        return Ok(Folder {
            path: place_of(&share),
            share,
        });
    }
    Ok(Folder {
        path: check(path, mounts)?,
        share: String::new(),
    })
}

/// Where a share path is connected: the server and the share in lower case,
/// as shares ignore case.
#[cfg(target_os = "linux")]
fn place_of(share: &str) -> String {
    let mut place = net_dir();
    for (i, part) in share.trim_start_matches('\\').split('\\').enumerate() {
        place.push('/');
        if i < 2 {
            place.push_str(&part.to_lowercase());
        } else {
            place.push_str(part);
        }
    }
    place
}

/// Opens the folder as `owner`, with `sign_in` where this service connects
/// it itself. `again`: a connection it already has is replaced.
/// `given_up`: set once nobody waits any more; nothing is connected then.
/// Gives whether it was connected anew. Can wait long for a server that does
/// not answer.
pub fn open(
    folder: &Folder,
    owner: &str,
    sign_in: Option<&SignIn>,
    again: bool,
    given_up: &AtomicBool,
) -> Result<bool, Problem> {
    #[cfg(target_os = "linux")]
    if !folder.share.is_empty() {
        return crate::smb::connect::open_share(folder, sign_in, again, given_up);
    }
    let _ = (sign_in, again, given_up);
    if !on_network_mount(Path::new(&folder.path)) {
        return Err(Problem::NoFolder);
    }
    let _acting = act_as(owner).ok_or(Problem::OwnerAway)?;
    list(&folder.path).map(|()| false)
}

/// Whether the folder can be listed: its first entry is read too, as some
/// servers refuse only then.
pub(crate) fn list(path: &str) -> Result<(), Problem> {
    match std::fs::read_dir(path).map(|mut entries| entries.next()) {
        Ok(None | Some(Ok(_))) => Ok(()),
        Ok(Some(Err(e))) | Err(e) => Err(Problem::of(&e)),
    }
}

/// Ends the connections this service made (Linux), except those of the
/// folders at `keep`.
pub fn close_others(keep: &[String]) {
    #[cfg(target_os = "linux")]
    crate::smb::connect::close_others(keep);
    #[cfg(not(target_os = "linux"))]
    let _ = keep;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_path_is_taken_on_both_systems() {
        let f = folder_at(r"\\NAS\Photos\Summer 2026\", &[]).unwrap();
        if cfg!(windows) {
            assert_eq!(f.path, r"\\NAS\Photos\Summer 2026");
            assert_eq!(f.share, "");
        } else {
            assert!(f.path.starts_with("/run/user/"), "{}", f.path);
            assert!(f.path.ends_with("/centersearch/net/nas/photos/Summer 2026"));
            assert_eq!(f.share, r"\\NAS\Photos\Summer 2026");
            assert_eq!(
                folder_at("//nas/photos", &[]).unwrap().share,
                r"\\nas\photos"
            );
        }
        assert!(folder_at(r"\\nas", &[]).is_err());
        assert!(folder_at(r"\\nas\photos\..\..\etc", &[]).is_err());
        assert!(folder_at("photos", &[]).is_err());
    }

    #[test]
    fn why_a_folder_does_not_open_is_told() {
        let of = |code| Problem::of(&io::Error::from_raw_os_error(code));
        #[cfg(windows)]
        {
            assert_eq!(of(1326), Problem::SignIn);
            assert_eq!(of(5), Problem::Denied);
            assert_eq!(of(53), Problem::NoServer);
            assert_eq!(of(67), Problem::NoFolder);
            assert_eq!(of(121), Problem::NoAnswer);
        }
        #[cfg(target_os = "linux")]
        {
            assert_eq!(of(libc::EACCES), Problem::Denied);
            assert_eq!(of(libc::ENOENT), Problem::NoFolder);
            assert_eq!(of(libc::EHOSTDOWN), Problem::NoAnswer);
        }
        assert!(Problem::SignIn.sign_in_may_help() && Problem::Denied.sign_in_may_help());
        assert!(!Problem::NoServer.sign_in_may_help());
    }

    #[test]
    fn a_folder_without_its_owner_or_its_mount_does_not_open() {
        let f = Folder {
            path: r"\\cs-nowhere.invalid\x".into(),
            share: String::new(),
        };
        let why = open(&f, "S-1-5-21-1-2-3-4", None, false, &AtomicBool::new(false)).unwrap_err();
        let expected = if cfg!(windows) {
            Problem::OwnerAway
        } else {
            Problem::NoFolder
        };
        assert_eq!(why, expected);
    }
}
