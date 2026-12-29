//! `centersearch-service check`: whether a CenterSearch service is running,
//! and whether this account may use it. It connects the way the search
//! window does, then closes without saying anything.
//!
//! Limits: without a hello it does not see a service of another version. The
//! service may log the connection as refused when the check closed before it
//! looked at who connected.

use std::io::ErrorKind;

/// What the check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// No service is running.
    None,
    /// This account's service is running.
    Usable,
    /// A service is running that does not let this account connect, or the
    /// program answering under the service's name runs under another
    /// account.
    Refused,
    /// The check itself failed.
    Failed,
}

impl Found {
    /// The exit code of `check`, for scripts.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Failed => 1,
            Self::Usable => 2,
            Self::Refused => 3,
        }
    }
}

/// Checks the channel `name`; the message is for the user.
pub fn check(name: &str) -> (Found, String) {
    let conn = match channel::connect(name) {
        Ok(c) => c,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            return (Found::None, "No CenterSearch service is running.".into());
        }
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            return (
                Found::Refused,
                "A CenterSearch service is running, but does not let this account connect.".into(),
            );
        }
        Err(e) => {
            return (
                Found::Failed,
                format!("Whether a CenterSearch service is running could not be checked ({e})."),
            );
        }
    };
    let owner = match conn.user() {
        Ok(user) => user,
        Err(e) => {
            return (
                Found::Failed,
                format!("Who runs the CenterSearch service could not be checked ({e})."),
            );
        }
    };
    let me = match channel::current_user() {
        Ok(u) => u,
        Err(e) => {
            return (
                Found::Failed,
                format!("Which account this is could not be checked ({e})."),
            );
        }
    };
    if owner != me {
        return (
            Found::Refused,
            "The program answering as the CenterSearch service runs under another account, \
             so the search window does not use it."
                .into(),
        );
    }
    (
        Found::Usable,
        "A CenterSearch service is running, and this account may use it.".into(),
    )
}
