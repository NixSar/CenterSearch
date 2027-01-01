//! The first message on every connection.
//!
//! The connecting part sends [`Hello`]; the service answers [`HelloReply`].
//! The tray app ships in the same release as the service, so its protocol
//! version and build id must both match exactly. A plugin is built apart
//! from CenterSearch: it matches on [`PLUGIN_PROTOCOL_VERSION`] alone.

use serde::{Deserialize, Serialize};

use crate::ProtocolError;
use crate::message::{MAX_LABEL, MAX_MESSAGE};
use crate::validate::{self, Validate};

/// Raised whenever any message type changes.
pub const PROTOCOL_VERSION: u32 = 37;

/// Raised whenever a message between the service and a plugin changes
/// ([`crate::message::ServiceToWorker`], [`crate::message::WorkerToService`],
/// this hello). A plugin keeps working with later releases until it does.
pub const PLUGIN_PROTOCOL_VERSION: u32 = 6;

/// The release this copy of the protocol was built for.
pub const BUILD_ID: &str = env!("CARGO_PKG_VERSION");

/// Size cap for handshake messages, in packed bytes.
pub const MAX_HANDSHAKE_FRAME: usize = 16 * 1024;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Tray,
    Worker,
    Plugin,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::Tray => "tray app",
            Self::Worker => "worker",
            Self::Plugin => "plugin",
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub protocol: u32,
    pub role: Role,
    /// Name shown to the user, for example "OCR worker".
    pub part: String,
    pub build: String,
}

impl Hello {
    /// The hello this build sends.
    pub fn new(role: Role, part: impl Into<String>) -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            role,
            part: part.into(),
            build: BUILD_ID.to_owned(),
        }
    }

    /// The hello a plugin sends: the plugin protocol version, and the
    /// release of CenterSearch it was built with (shown, not compared).
    pub fn plugin(part: impl Into<String>) -> Self {
        Self {
            protocol: PLUGIN_PROTOCOL_VERSION,
            role: Role::Plugin,
            part: part.into(),
            build: BUILD_ID.to_owned(),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum HelloReply {
    Accepted,
    Refused(Refusal),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    ProtocolMismatch {
        expected: u32,
        got: u32,
    },
    BuildMismatch {
        expected: String,
        got: String,
    },
    WrongRole {
        expected: Role,
        got: Role,
    },
    /// The connecting program or user is not allowed. See [`crate::peer`].
    PeerNotAllowed,
    /// A plugin built for another plugin protocol version.
    PluginProtocolMismatch {
        expected: u32,
        got: u32,
    },
}

impl Refusal {
    /// The plain message the tray app shows for this refusal.
    pub fn user_message(&self, part: &str) -> String {
        match self {
            Self::ProtocolMismatch { .. } | Self::BuildMismatch { .. } => {
                format!(
                    "{part} is from a different version of CenterSearch. Install CenterSearch again."
                )
            }
            Self::WrongRole { expected, got } => format!(
                "{part} connected as a {} where a {} was expected, and was refused.",
                got.name(),
                expected.name()
            ),
            Self::PeerNotAllowed => {
                format!(
                    "{part} is not a CenterSearch program allowed to connect for this user, and was refused."
                )
            }
            Self::PluginProtocolMismatch { .. } => {
                format!(
                    "{part} is made for a different version of CenterSearch. Install the version made for this one."
                )
            }
        }
    }
}

/// Checks a plugin's hello: role first, then the plugin protocol version.
/// The build id is not compared.
pub fn check_plugin_hello(hello: &Hello) -> Result<(), Refusal> {
    if hello.role != Role::Plugin {
        return Err(Refusal::WrongRole {
            expected: Role::Plugin,
            got: hello.role,
        });
    }
    if hello.protocol != PLUGIN_PROTOCOL_VERSION {
        return Err(Refusal::PluginProtocolMismatch {
            expected: PLUGIN_PROTOCOL_VERSION,
            got: hello.protocol,
        });
    }
    Ok(())
}

/// Checks a hello against this build. Protocol first, then build, then role.
pub fn check_hello(hello: &Hello, expected_role: Role) -> Result<(), Refusal> {
    check_hello_against(hello, expected_role, BUILD_ID)
}

/// [`check_hello`] against a given build id.
pub fn check_hello_against(hello: &Hello, expected_role: Role, build: &str) -> Result<(), Refusal> {
    if hello.protocol != PROTOCOL_VERSION {
        return Err(Refusal::ProtocolMismatch {
            expected: PROTOCOL_VERSION,
            got: hello.protocol,
        });
    }
    if hello.build != build {
        return Err(Refusal::BuildMismatch {
            expected: build.to_owned(),
            got: hello.build.clone(),
        });
    }
    if hello.role != expected_role {
        return Err(Refusal::WrongRole {
            expected: expected_role,
            got: hello.role,
        });
    }
    Ok(())
}

impl Validate for Hello {
    const MAX_FRAME: usize = MAX_HANDSHAKE_FRAME;

    fn validate(&self) -> Result<(), ProtocolError> {
        validate::non_empty_text(&self.part, MAX_LABEL, "part name")?;
        validate::non_empty_text(&self.build, MAX_LABEL, "build id")
    }
}

impl Validate for HelloReply {
    const MAX_FRAME: usize = MAX_HANDSHAKE_FRAME;

    fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::Accepted | Self::Refused(Refusal::ProtocolMismatch { .. }) => Ok(()),
            Self::Refused(
                Refusal::WrongRole { .. }
                | Refusal::PeerNotAllowed
                | Refusal::PluginProtocolMismatch { .. },
            ) => Ok(()),
            Self::Refused(Refusal::BuildMismatch { expected, got }) => {
                validate::text(expected, MAX_MESSAGE, "build id")?;
                validate::text(got, MAX_MESSAGE, "build id")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_hello_accepted() {
        assert_eq!(
            check_hello(&Hello::new(Role::Worker, "OCR worker"), Role::Worker),
            Ok(())
        );
    }

    #[test]
    fn version_checked_before_build() {
        let mut h = Hello::new(Role::Worker, "OCR worker");
        h.protocol += 1;
        h.build = "other".into();
        assert!(matches!(
            check_hello(&h, Role::Worker),
            Err(Refusal::ProtocolMismatch { .. })
        ));
    }

    #[test]
    fn mismatch_message_names_the_part() {
        let msg = Refusal::BuildMismatch {
            expected: "1".into(),
            got: "2".into(),
        }
        .user_message("OCR worker");
        assert_eq!(
            msg,
            "OCR worker is from a different version of CenterSearch. Install CenterSearch again."
        );
    }

    #[test]
    fn plugin_hello_matches_on_plugin_version_only() {
        let mut h = Hello::plugin("Bookmarks");
        h.build = "0.0.1-other".into();
        assert_eq!(check_plugin_hello(&h), Ok(()));
        h.protocol += 1;
        assert_eq!(
            check_plugin_hello(&h),
            Err(Refusal::PluginProtocolMismatch {
                expected: PLUGIN_PROTOCOL_VERSION,
                got: PLUGIN_PROTOCOL_VERSION + 1
            })
        );
        assert_eq!(
            Refusal::PluginProtocolMismatch {
                expected: 1,
                got: 2
            }
            .user_message("Bookmarks"),
            "Bookmarks is made for a different version of CenterSearch. Install the version made for this one."
        );
    }

    #[test]
    fn plugin_hello_needs_plugin_role() {
        let h = Hello::new(Role::Worker, "OCR worker");
        assert!(matches!(
            check_plugin_hello(&h),
            Err(Refusal::WrongRole { .. })
        ));
        // A plugin cannot pass as the tray app.
        assert!(check_hello(&Hello::plugin("Bookmarks"), Role::Tray).is_err());
    }
}
