//! Messages shared by the CenterSearch service, tray app and plugins, and the
//! rules for sending them.
//!
//! - [`message`]: every message type, with its limits.
//! - [`frame`]: how a message travels: a 4-byte length, then the message.
//! - [`handshake`]: the first message on every connection.
//! - [`peer`]: who may connect to the service.
//! - [`health`]: time limits and the slow-worker flag.
//! - [`description`]: a plugin's `plugin.toml`.

pub mod description;
pub mod documents;
pub mod error;
pub mod frame;
pub mod handshake;
pub mod health;
pub mod images;
pub mod message;
pub mod peer;
pub mod sounds;
pub mod validate;
pub mod videos;

pub use error::ProtocolError;
pub use validate::Validate;
