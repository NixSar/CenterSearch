//! The only place in this crate that calls the operating system directly.

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;
#[cfg(windows)]
pub use windows::RemovalNotices;
#[cfg(windows)]
pub(crate) use windows::*;

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::*;
