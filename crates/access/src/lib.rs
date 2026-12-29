//! The access service, and how the CenterSearch of a user asks it.
//!
//! The service may read every folder of this computer. For the users on a
//! list only an administrator can change it answers with the names, sizes,
//! times and attributes of files and with what changes, never with what is
//! in a file. It keeps no index.
//!
//! - [`proto`] is what is asked and answered.
//! - [`server`] answers.
//! - [`client`] asks, and is what the indexers use.
//! - [`list`] holds the users allowed.
//! - [`key`] seals the key of a user's stored text.
//! - [`install`] installs and removes the service.
//! - [`older`] removes a CenterSearch installed for the whole computer.

pub mod client;
#[cfg(windows)]
pub mod firewall;
#[cfg(target_os = "linux")]
pub mod install;
#[cfg(windows)]
#[path = "install_windows.rs"]
pub mod install;
pub mod key;
pub mod list;
#[cfg(target_os = "linux")]
pub mod older;
#[cfg(windows)]
#[path = "older_windows.rs"]
pub mod older;
mod place;
pub mod proto;
pub mod server;
#[cfg(windows)]
#[allow(unsafe_code)]
mod sys;
#[cfg(windows)]
pub use sys::start::without_administrator_rights;
mod version;

/// Where the access service listens.
#[cfg(windows)]
pub const NAME: &str = r"\\.\pipe\CenterSearch Access";
/// Where the access service listens.
#[cfg(not(windows))]
pub const NAME: &str = "/run/centersearch-access/access.sock";
