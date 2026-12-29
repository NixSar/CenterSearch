//! Accounts by their security id, their right to be started without a
//! window, and the rights of this program.

use std::ffi::OsStr;
use std::io;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LUID, LocalFree};
use windows_sys::Win32::Security::Authentication::Identity::{
    LSA_HANDLE, LSA_OBJECT_ATTRIBUTES, LSA_UNICODE_STRING, LsaAddAccountRights, LsaClose,
    LsaNtStatusToWinError, LsaOpenPolicy, LsaRemoveAccountRights, POLICY_CREATE_ACCOUNT,
    POLICY_LOOKUP_NAMES,
};
use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupAccountSidW, LookupPrivilegeValueW, PSID,
    SE_PRIVILEGE_ENABLED, SidTypeUser, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::{done, wide};

/// A security id, freed when dropped.
pub struct Sid(PSID);

impl Sid {
    pub fn of(text: &str) -> io::Result<Self> {
        let mut sid = null_mut();
        // SAFETY: the text ends in a zero; `sid` is a valid out pointer.
        done(unsafe { ConvertStringSidToSidW(wide(OsStr::new(text)).as_ptr(), &mut sid) })?;
        Ok(Self(sid))
    }

    pub(super) fn raw(&self) -> PSID {
        self.0
    }

    /// The account's name and the domain or computer it is of.
    pub fn name(&self) -> io::Result<(String, String)> {
        let (mut name, mut domain) = ([0u16; 257], [0u16; 257]);
        let (mut name_len, mut domain_len, mut kind) = (257, 257, 0);
        // SAFETY: the id is valid; the buffers have the sizes given.
        done(unsafe {
            LookupAccountSidW(
                null(),
                self.0,
                name.as_mut_ptr(),
                &mut name_len,
                domain.as_mut_ptr(),
                &mut domain_len,
                &mut kind,
            )
        })?;
        if kind != SidTypeUser {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a user"));
        }
        let text = |all: &[u16], len: u32| String::from_utf16_lossy(&all[..len as usize]);
        Ok((text(&name, name_len), text(&domain, domain_len)))
    }
}

impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: allocated by the conversion, which documents LocalFree.
        unsafe { LocalFree(self.0.cast()) };
    }
}

/// The error an answer of the security authority stands for.
pub(super) fn nt(status: i32) -> io::Result<()> {
    if status >= 0 {
        return Ok(());
    }
    // SAFETY: plain call.
    let code = unsafe { LsaNtStatusToWinError(status) };
    Err(io::Error::from_raw_os_error(code as i32))
}

/// Gives the account the right to be started without a window ("log on as a
/// batch job"), or takes it back.
pub fn batch_right(user: &str, on: bool) -> io::Result<()> {
    let sid = Sid::of(user)?;
    let mut right = wide(OsStr::new("SeBatchLogonRight"));
    let bytes = (right.len() as u16 - 1) * 2;
    let right = LSA_UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes + 2,
        Buffer: right.as_mut_ptr(),
    };
    let access = (POLICY_LOOKUP_NAMES | POLICY_CREATE_ACCOUNT) as u32;
    let mut policy: LSA_HANDLE = Default::default();
    // SAFETY: plain data, all zero as the call wants it.
    let about: LSA_OBJECT_ATTRIBUTES = unsafe { std::mem::zeroed() };
    // SAFETY: every pointer lives through the calls; the policy is closed
    // once.
    unsafe {
        nt(LsaOpenPolicy(null(), &about, access, &mut policy))?;
        let got = if on {
            LsaAddAccountRights(policy, sid.0, &right, 1)
        } else {
            LsaRemoveAccountRights(policy, sid.0, false, &right, 1)
        };
        LsaClose(policy);
        nt(got)
    }
}

/// Switches on rights this program's account holds.
pub fn enable(names: &[&str]) -> io::Result<()> {
    let mut token: HANDLE = null_mut();
    let access = TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY;
    // SAFETY: `token` receives a handle, closed below.
    done(unsafe { OpenProcessToken(GetCurrentProcess(), access, &mut token) })?;
    let all = names.iter().try_for_each(|name| {
        let mut luid = LUID::default();
        // SAFETY: the text and the structures live through the calls.
        unsafe {
            let name = wide(OsStr::new(name));
            done(LookupPrivilegeValueW(null(), name.as_ptr(), &mut luid))?;
            let on = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES {
                    Luid: luid,
                    Attributes: SE_PRIVILEGE_ENABLED,
                }],
            };
            let set = AdjustTokenPrivileges(token, 0, &on, 0, null_mut(), null_mut());
            done(set)?;
        }
        // The call succeeds, with an error code, when the right is not held.
        match io::Error::last_os_error() {
            e if e.raw_os_error() == Some(0) => Ok(()),
            e => Err(e),
        }
    });
    // SAFETY: opened above, closed once.
    unsafe { CloseHandle(token) };
    all
}
