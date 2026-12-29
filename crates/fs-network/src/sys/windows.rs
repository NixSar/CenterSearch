use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, PoisonError};

use windows_sys::Win32::Foundation::{HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows_sys::Win32::Security::{
    GetTokenInformation, ImpersonateAnonymousToken, ImpersonateLoggedOnUser, LookupAccountSidW,
    PSID, RevertToSelf, SECURITY_IMPERSONATION_LEVEL, SID_NAME_USE, SecurityImpersonation,
    TOKEN_QUERY, TOKEN_USER, TokenImpersonationLevel, TokenUser,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// The name of the account with this security id (`S-1-5-21-...`).
pub(crate) fn account_name(sid: &str) -> Option<String> {
    let text: Vec<u16> = sid.encode_utf16().chain(Some(0)).collect();
    let mut account: PSID = null_mut();
    // SAFETY: `text` ends in a 0; `account` is a valid out pointer.
    if unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut account) } == 0 {
        return None;
    }
    let mut name = [0u16; 256];
    let mut name_len = name.len() as u32;
    let mut domain = [0u16; 256];
    let mut domain_len = domain.len() as u32;
    let mut kind: SID_NAME_USE = 0;
    // SAFETY: `account` is a valid account; both buffers are writable for
    // the lengths given, which the call updates.
    let ok = unsafe {
        LookupAccountSidW(
            null(),
            account,
            name.as_mut_ptr(),
            &mut name_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut kind,
        )
    };
    // SAFETY: allocated by the conversion, which documents LocalFree.
    unsafe { LocalFree(account) };
    if ok == 0 {
        return None;
    }
    let len = (name_len as usize).min(name.len());
    Some(String::from_utf16_lossy(&name[..len]))
}

/// The security id of the token's account.
fn token_sid(token: &OwnedHandle) -> Option<String> {
    // A TOKEN_USER and its account, aligned for the pointers in it.
    let mut buf = [0u64; 64];
    let mut len = 0u32;
    // SAFETY: `buf` is writable for the size given; `len` is a valid out
    // pointer.
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            &mut len,
        )
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: the call filled `buf` with a TOKEN_USER, whose account
    // pointer points into `buf`.
    let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut text: *mut u16 = null_mut();
    // SAFETY: `sid` is a valid account; `text` is a valid out pointer.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return None;
    }
    let mut n = 0;
    // SAFETY: the text ends in a 0.
    while unsafe { *text.add(n) } != 0 {
        n += 1;
    }
    // SAFETY: `n` characters were just read.
    let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, n) });
    // SAFETY: allocated by the call, which documents LocalFree.
    unsafe { LocalFree(text.cast()) };
    Some(s)
}

/// The sign-in of this account's window, for a service that was started
/// without one: Windows keeps the connections to shares apart by sign-in.
static SIGN_IN: Mutex<Option<Arc<OwnedHandle>>> = Mutex::new(None);

fn kept() -> std::sync::MutexGuard<'static, Option<Arc<OwnedHandle>>> {
    SIGN_IN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The account this program runs as.
fn me() -> Option<String> {
    let mut token: HANDLE = null_mut();
    // SAFETY: `token` is a valid out pointer; the handle is owned below.
    let token = unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        OwnedHandle::from_raw_handle(token)
    };
    token_sid(&token)
}

/// Whether this program belongs to a sign-in itself: what Windows starts
/// without one is in session 0.
fn has_own() -> bool {
    let mut session = 0;
    // SAFETY: `session` is a valid out pointer.
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session) != 0 && session != 0 }
}

/// Keeps a sign-in of this account, in place of the one before. One that may
/// only tell who it is, or another account's, is left; the error says so. A
/// program that belongs to a sign-in itself needs none.
pub(crate) fn use_sign_in(token: OwnedHandle) -> Result<(), &'static str> {
    if has_own() {
        return Ok(());
    }
    let mut level: SECURITY_IMPERSONATION_LEVEL = 0;
    let mut len = 0;
    // SAFETY: the token is open; `level` is writable for the size given.
    let told = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenImpersonationLevel,
            (&raw mut level).cast(),
            size_of_val(&level) as u32,
            &mut len,
        )
    };
    if told == 0 || level < SecurityImpersonation {
        return Err("it only tells who it is");
    }
    if token_sid(&token) != me() {
        return Err("it is another account's");
    }
    *kept() = Some(Arc::new(token));
    Ok(())
}

/// This account, while a sign-in of it is there to reach shares with.
pub(crate) fn signed_in() -> Option<String> {
    (has_own() || kept().is_some()).then(me).flatten()
}

/// The calling thread reaches shares with the sign-in until dropped.
pub(crate) struct Acting(#[allow(dead_code)] Option<Arc<OwnedHandle>>);

impl Drop for Acting {
    fn drop(&mut self) {
        if self.0.is_some() {
            // SAFETY: ends this thread's use of the sign-in.
            unsafe { RevertToSelf() };
        }
    }
}

/// Makes the calling thread reach shares as the account `sid`, which has to be
/// this program's.
pub(crate) fn act_as(sid: &str) -> Option<Acting> {
    signed_in().filter(|me| me.eq_ignore_ascii_case(sid))?;
    if has_own() {
        return Some(Acting(None));
    }
    let token = kept().clone()?;
    // SAFETY: `token` is a valid token of this program's own account.
    if unsafe { ImpersonateLoggedOnUser(token.as_raw_handle()) } == 0 {
        return None;
    }
    Some(Acting(Some(token)))
}

/// The calling thread acts as the anonymous account until dropped: shares
/// refuse it, and it offers no credentials of this computer to a server.
pub(crate) struct Anonymous;

impl Drop for Anonymous {
    fn drop(&mut self) {
        // SAFETY: ends this thread's acting as another account.
        unsafe { RevertToSelf() };
    }
}

/// Makes the calling thread act as the anonymous account.
pub(crate) fn act_anonymous() -> Option<Anonymous> {
    // The calling thread's own handle (GetCurrentThread's constant value,
    // documented as -2), which needs no closing.
    let this_thread = -2isize as HANDLE;
    // SAFETY: `this_thread` names the calling thread.
    (unsafe { ImpersonateAnonymousToken(this_thread) } != 0).then_some(Anonymous)
}
