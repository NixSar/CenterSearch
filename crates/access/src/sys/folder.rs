//! A folder that only the system account and administrators may open.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    PSID, SECURITY_ATTRIBUTES, WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetFileInformationByHandle, OPEN_EXISTING, READ_CONTROL,
};

use super::wide;

/// A security descriptor made from SDDL text, freed when dropped.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn from_sddl(sddl: &str) -> io::Result<Self> {
        let text = wide(OsStr::new(sddl));
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `text` is zero-terminated; `sd` is a valid out pointer.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(sd))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by the conversion, which documents LocalFree.
        unsafe { LocalFree(self.0) };
    }
}

/// Owned by the administrators; full control for the system account and
/// the administrators, passed on to everything inside; nobody else.
const FOLDER_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// A file or folder handle, closed when dropped.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: opened by this module, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// Opens the file or folder itself, never what a link or junction points
/// to, with the right to read its owner.
fn open_no_follow(path: &Path) -> io::Result<Handle> {
    let p = wide(path.as_os_str());
    // SAFETY: `p` is zero-terminated; no security attributes or template.
    let h = unsafe {
        CreateFileW(
            p.as_ptr(),
            READ_CONTROL,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(Handle(h))
}

/// Whether an access list, as text, takes nothing over from the folder
/// above and lets in the system account and the administrators alone.
fn only_ours(list: &str) -> bool {
    let Some((flags, entries)) = list
        .strip_prefix("D:")
        .and_then(|rest| rest.split_once('('))
    else {
        return false;
    };
    let mut entries: Vec<_> = entries.trim_end_matches(')').split(")(").collect();
    entries.sort_unstable();
    flags.contains('P') && entries == ["A;OICI;FA;;;BA", "A;OICI;FA;;;SY"]
}

/// The access list of a security descriptor, as text.
fn access_list(sd: &Descriptor) -> io::Result<String> {
    let (mut text, mut len): (*mut u16, u32) = (null_mut(), 0);
    // SAFETY: the descriptor is a valid one; the out pointers are valid.
    super::done(unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd.0,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            &mut len,
        )
    })?;
    // SAFETY: the call gave `len` characters, the zeros at the end included.
    let list = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len as usize) });
    // SAFETY: allocated by the call, which documents LocalFree.
    unsafe { LocalFree(text.cast()) };
    Ok(list.trim_end_matches('\0').to_owned())
}

/// Whether `dir` is a folder made by [`private_folder`].
pub fn is_private(dir: &Path) -> bool {
    open_no_follow(dir).is_ok_and(|folder| trusted(&folder))
}

/// Whether the opened item is a plain file or folder (not a link or
/// junction) owned by the system account or the administrators, which alone
/// may open it. Anything that cannot be read counts as not.
fn trusted(h: &Handle) -> bool {
    // SAFETY: plain data, filled by the call.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open; `info` is a valid out pointer.
    if unsafe { GetFileInformationByHandle(h.0, &mut info) } == 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return false;
    }
    let mut owner: PSID = null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the handle is open; the out pointers are valid; the parts
    // not asked for may be null.
    let err = unsafe {
        GetSecurityInfo(
            h.0,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        )
    };
    if err != 0 {
        return false;
    }
    let sd = Descriptor(sd);
    // SAFETY: `owner` points into `sd`, alive until the end.
    let owned = unsafe {
        IsWellKnownSid(owner, WinLocalSystemSid) != 0
            || IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0
    };
    owned && access_list(&sd).is_ok_and(|list| only_ours(&list))
}

/// Makes the folder. Every account may make folders where it is, so one that
/// is there but open to others is put aside first and never used.
pub fn private_folder(dir: &Path) -> io::Result<()> {
    match open_no_follow(dir) {
        Ok(folder) if trusted(&folder) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => std::fs::rename(dir, aside_name(dir))?,
    }
    let sd = Descriptor::from_sddl(FOLDER_SDDL)?;
    let path = wide(dir.as_os_str());
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: 0,
    };
    // SAFETY: `path` is zero-terminated; `sa` and its descriptor live
    // through the call.
    if unsafe { CreateDirectoryW(path.as_ptr(), &sa) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn aside_name(path: &Path) -> PathBuf {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let mut aside = path.as_os_str().to_owned();
    aside.push(format!(".untrusted-{}", since.map_or(0, |d| d.as_nanos())));
    aside.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_folder_nobody_else_may_open_is_trusted() {
        let made = Descriptor::from_sddl(FOLDER_SDDL).unwrap();
        assert!(only_ours(&access_list(&made).unwrap()));
        for open in [
            "D:PAI(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;FA;;;S-1-5-21-1-2-3-1001)",
            "D:AI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)",
            "D:P(A;OICI;FA;;;WD)",
            "D:P",
            "",
        ] {
            assert!(!only_ours(open), "{open}");
        }
    }
}
