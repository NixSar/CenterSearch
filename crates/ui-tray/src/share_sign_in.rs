//! Windows: the system's own dialog for a share's username and password.
//! The system signs in with them and keeps them if asked to; this program
//! never sees them.

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use std::io;
    use std::ptr::null;

    use windows_sys::Win32::Foundation::{
        ERROR_CANCELLED, ERROR_LOGON_FAILURE, ERROR_SESSION_CREDENTIAL_CONFLICT, NO_ERROR,
    };
    use windows_sys::Win32::NetworkManagement::WNet::{
        CONNECT_INTERACTIVE, CONNECT_PROMPT, NETRESOURCEW, RESOURCETYPE_DISK, WNetAddConnection3W,
    };

    pub fn ask(share: &str, window: isize) -> Result<bool, String> {
        let mut name: Vec<u16> = share.encode_utf16().chain(Some(0)).collect();
        // SAFETY: a record of plain fields and pointers; all zero is valid.
        let mut resource: NETRESOURCEW = unsafe { std::mem::zeroed() };
        resource.dwType = RESOURCETYPE_DISK;
        resource.lpRemoteName = name.as_mut_ptr();
        // SAFETY: `resource` and the name it points to, which ends in a 0,
        // live through the call; no password or username is given.
        let done = unsafe {
            WNetAddConnection3W(
                window as _,
                &resource,
                null(),
                null(),
                CONNECT_INTERACTIVE | CONNECT_PROMPT,
            )
        };
        match done {
            NO_ERROR => Ok(true),
            ERROR_CANCELLED => Ok(false),
            ERROR_LOGON_FAILURE => Err("The username or password is wrong.".into()),
            ERROR_SESSION_CREDENTIAL_CONFLICT => Err(
                "This computer is already connected to that server with another username. Disconnect that connection in File Explorer first."
                    .into(),
            ),
            code => Err(format!(
                "Signing in failed: {}. Check that the server is on, then try again.",
                io::Error::from_raw_os_error(code as i32)
            )),
        }
    }
}

/// Asks for the username and password of `\\server\share` over the window,
/// and waits for them. `false`: cancelled.
pub fn ask(share: &str, window: isize) -> Result<bool, String> {
    #[cfg(windows)]
    return imp::ask(share, window);
    #[cfg(not(windows))]
    {
        let _ = (share, window);
        Ok(false)
    }
}
