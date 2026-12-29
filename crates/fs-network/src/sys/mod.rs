//! Calls into the operating system.

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::*;

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::*;

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod linux_fuse;
#[cfg(target_os = "linux")]
pub(crate) use linux_fuse::*;
