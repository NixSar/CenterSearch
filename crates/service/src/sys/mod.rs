//! The only place in this crate that calls the operating system directly.

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(windows)]
#[allow(unsafe_code)]
mod plugin_windows;
#[cfg(windows)]
pub(crate) use plugin_windows::*;

#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) mod start_windows;

#[cfg(windows)]
#[allow(unsafe_code)]
mod keystore_windows;
#[cfg(windows)]
pub(crate) use keystore_windows::*;

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod plugin_linux;
#[cfg(target_os = "linux")]
pub(crate) use plugin_linux::*;

#[cfg(target_os = "linux")]
mod keystore_linux;
#[cfg(target_os = "linux")]
pub(crate) use keystore_linux::*;
