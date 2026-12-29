//! What a token needs to work with ordinary rights: what its programs make
//! belongs to the account itself, not to the group of administrators, and it
//! has the medium level of any signed-in program.

use std::ffi::{OsStr, c_void};
use std::io;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetSecurityDescriptorDacl, PSECURITY_DESCRIPTOR, SID_AND_ATTRIBUTES, SetTokenInformation,
    TOKEN_DEFAULT_DACL, TOKEN_MANDATORY_LABEL, TOKEN_OWNER, TokenDefaultDacl, TokenIntegrityLevel,
    TokenOwner,
};

use super::account::Sid;
use super::start::Token;
use super::{done, wide};

/// `SE_GROUP_INTEGRITY`.
const LEVEL: u32 = 0x20;
/// The medium level's security id.
const MEDIUM: &str = "S-1-16-8192";

fn set<T>(token: &Token, what: i32, value: &T) -> io::Result<()> {
    let from: *const c_void = std::ptr::from_ref(value).cast();
    // SAFETY: `value` has the size given and lives through the call, as does
    // what it points to.
    done(unsafe { SetTokenInformation(token.raw(), what, from, size_of::<T>() as u32) })
}

/// Makes the token of the account `user` an ordinary one.
pub fn make(token: &Token, user: &str) -> io::Result<()> {
    let sid = Sid::of(user)?;
    set(token, TokenOwner, &TOKEN_OWNER { Owner: sid.raw() })?;

    let text = wide(OsStr::new(&format!("D:(A;;GA;;;SY)(A;;GA;;;{user})")));
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the text ends in a zero; the out pointer is valid.
    done(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    })?;
    let mut rights = TOKEN_DEFAULT_DACL {
        DefaultDacl: null_mut(),
    };
    let (mut there, mut default) = (0, 0);
    // SAFETY: the descriptor is valid; the list it gives points into it.
    let given = done(unsafe {
        GetSecurityDescriptorDacl(
            descriptor,
            &mut there,
            &mut rights.DefaultDacl,
            &mut default,
        )
    })
    .and_then(|()| set(token, TokenDefaultDacl, &rights));
    // SAFETY: allocated by the conversion, which documents LocalFree; the
    // token has a copy.
    unsafe { LocalFree(descriptor) };
    given?;

    let medium = Sid::of(MEDIUM)?;
    let level = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: medium.raw(),
            Attributes: LEVEL,
        },
    };
    set(token, TokenIntegrityLevel, &level)
}
