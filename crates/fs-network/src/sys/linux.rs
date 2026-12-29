use std::ffi::CStr;
use std::ptr::null_mut;

/// The service reads network mounts as itself.
pub(crate) struct Acting;

pub(crate) fn act_as(_uid: &str) -> Option<Acting> {
    Some(Acting)
}

/// The name of the account with this user id.
pub(crate) fn account_name(uid: &str) -> Option<String> {
    account(uid.parse().ok()?, |record| {
        // SAFETY: set by the system to a string ending in 0 that lives
        // through this call.
        (!record.pw_name.is_null())
            .then(|| unsafe { CStr::from_ptr(record.pw_name) })
            .map(|name| name.to_string_lossy().into_owned())
    })
}

/// The user id and the group id this program runs under.
pub(crate) fn this_user() -> (u32, u32) {
    // SAFETY: these take nothing and cannot fail.
    unsafe { (libc::geteuid(), libc::getegid()) }
}

/// The home folder of the account with this user id.
pub(crate) fn home_of(uid: u32) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    account(uid, |record| {
        // SAFETY: not null, so it points to a C string in the buffer that
        // lives through this call.
        let home = (!record.pw_dir.is_null()).then(|| unsafe { CStr::from_ptr(record.pw_dir) })?;
        Some(std::ffi::OsStr::from_bytes(home.to_bytes()).into())
    })
}

/// What `read` takes from the account's record.
fn account<T>(uid: u32, read: impl FnOnce(&libc::passwd) -> Option<T>) -> Option<T> {
    // SAFETY: a record of plain fields and pointers; all zero is valid.
    let mut record: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let mut found: *mut libc::passwd = null_mut();
    // SAFETY: `record`, `buf` (for its length) and `found` are writable.
    let rc = unsafe { libc::getpwuid_r(uid, &mut record, buf.as_mut_ptr(), buf.len(), &mut found) };
    if rc != 0 || found.is_null() {
        return None;
    }
    read(&record)
}
