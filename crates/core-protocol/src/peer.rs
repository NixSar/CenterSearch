//! Who may connect to the service's tray channel.
//!
//! The service asks the operating system who is on the other end of each
//! connection (the user account and the program file) and checks the answer
//! here. Asking the operating system is the service's job; this module only
//! decides.

use std::path::{Path, PathBuf};

/// Who is on the other end of a connection, as reported by the operating
/// system. The service passes the program path in the form the operating
/// system reports it (Windows: `QueryFullProcessImageNameW`; Linux:
/// `/proc/<pid>/exe`), and builds the policy path the same way, so both
/// sides are compared in one form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    /// Windows: the account's security id, for example `S-1-5-21-...`.
    /// Linux: the numeric user id.
    pub user: String,
    /// Full path of the connecting program's file.
    pub program: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerRefusal {
    WrongUser,
    WrongProgram,
}

/// The one user and the one program allowed to connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerPolicy {
    pub user: String,
    pub program: PathBuf,
}

impl PeerPolicy {
    pub fn new(user: impl Into<String>, program: impl Into<PathBuf>) -> Self {
        Self {
            user: user.into(),
            program: program.into(),
        }
    }

    pub fn check(&self, peer: &PeerInfo) -> Result<(), PeerRefusal> {
        if peer.user != self.user {
            return Err(PeerRefusal::WrongUser);
        }
        if !same_program(&peer.program, &self.program) {
            return Err(PeerRefusal::WrongProgram);
        }
        Ok(())
    }
}

/// Windows paths are compared without regard to letter case, as Windows
/// itself does. Linux paths must match exactly.
fn same_program(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        match (a.to_str(), b.to_str()) {
            (Some(a), Some(b)) => a.to_lowercase() == b.to_lowercase(),
            _ => a == b,
        }
    } else {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> PeerPolicy {
        PeerPolicy::new("1000", "/opt/centersearch/centersearch-tray")
    }

    #[test]
    fn allowed_peer_passes() {
        let p = PeerInfo {
            user: "1000".into(),
            program: "/opt/centersearch/centersearch-tray".into(),
        };
        assert_eq!(policy().check(&p), Ok(()));
    }

    #[test]
    fn user_checked_first() {
        let p = PeerInfo {
            user: "1001".into(),
            program: "/tmp/other".into(),
        };
        assert_eq!(policy().check(&p), Err(PeerRefusal::WrongUser));
    }

    #[cfg(windows)]
    #[test]
    fn windows_ignores_letter_case() {
        let policy = PeerPolicy::new(
            "S-1-5-21-1",
            r"C:\Program Files\CenterSearch\centersearch-tray.exe",
        );
        let p = PeerInfo {
            user: "S-1-5-21-1".into(),
            program: r"c:\program files\centersearch\CENTERSEARCH-TRAY.EXE".into(),
        };
        assert_eq!(policy.check(&p), Ok(()));
    }
}
