//! Starts a user's CenterSearch under the user's account, with ordinary
//! rights and without the password. It does not belong to a sign-in, so it
//! runs before the first and goes on after the last.

use std::ffi::{OsStr, c_void};
use std::io;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_LOGON_TYPE_NOT_GRANTED, HANDLE, LUID, LocalFree, UNICODE_STRING,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authentication::Identity::{
    LSA_STRING, LsaConnectUntrusted, LsaDeregisterLogonProcess, LsaFreeReturnBuffer, LsaLogonUser,
    LsaLookupAuthenticationPackage, SECURITY_LOGON_TYPE,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{
    CreateRestrictedToken, GetTokenInformation, ImpersonateLoggedOnUser, LUA_TOKEN, PSID,
    QUOTA_LIMITS, RevertToSelf, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
    TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE, TOKEN_LINKED_TOKEN, TOKEN_QUERY, TOKEN_SOURCE,
    TOKEN_USER, TokenElevation, TokenElevationType, TokenElevationTypeFull,
    TokenElevationTypeLimited, TokenLinkedToken, TokenUser,
};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, DETACHED_PROCESS,
    GetCurrentProcess, INFINITE, OpenProcessToken, PROCESS_INFORMATION, STARTUPINFOW,
    WaitForSingleObject,
};
#[cfg(test)]
use windows_sys::Win32::UI::Shell::FOLDERID_System;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_LocalAppData, LoadUserProfileW, PROFILEINFOW, UnloadUserProfile,
};

use super::account::{Sid, batch_right, enable, nt};
use super::{done, known_folder, ordinary, wide};
use crate::list::List;

/// The rights the starting needs; the system account holds them.
const RIGHTS: [&str; 5] = [
    "SeTcbPrivilege",
    "SeAssignPrimaryTokenPrivilege",
    "SeIncreaseQuotaPrivilege",
    "SeBackupPrivilege",
    "SeRestorePrivilege",
];

/// An account's token, closed when dropped.
pub struct Token(HANDLE);

// SAFETY: a kernel handle may be used and closed from any thread; `Token` is
// its only owner.
unsafe impl Send for Token {}

impl Token {
    /// Takes over an open handle, which nobody else closes.
    pub(super) fn owned(handle: HANDLE) -> Self {
        Self(handle)
    }

    pub fn raw(&self) -> HANDLE {
        self.0
    }

    /// The security id of the token's account.
    pub(super) fn user(&self) -> io::Result<String> {
        // A TOKEN_USER and the id it points to, aligned for its pointer.
        let mut room = [0u64; 32];
        self.about(TokenUser, &mut room)?;
        // SAFETY: the call filled `room` with a TOKEN_USER whose id is in
        // `room` too.
        unsafe { sid_text((*room.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
    }

    /// Fills `into` with what the system says about the token.
    pub(super) fn about<T>(&self, what: i32, into: &mut T) -> io::Result<()> {
        let mut size = size_of::<T>() as u32;
        let to = std::ptr::from_mut(into).cast();
        // SAFETY: `into` is writable for its own size.
        done(unsafe { GetTokenInformation(self.0, what, to, size, &mut size) })
    }
}

impl Drop for Token {
    fn drop(&mut self) {
        // SAFETY: made by this module, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// A security id as text.
///
/// # Safety
/// `sid` must point to a valid SID.
pub(super) unsafe fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text: *mut u16 = null_mut();
    // SAFETY: the caller guarantees `sid`; `text` is a valid out pointer.
    done(unsafe { ConvertSidToStringSidW(sid, &mut text) })?;
    let mut len = 0;
    // SAFETY: the call returns a text that ends in a zero.
    while unsafe { *text.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` characters were just read.
    let out = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    // SAFETY: allocated by the call, which documents LocalFree.
    unsafe { LocalFree(text.cast()) };
    Ok(out)
}

/// MSV1_0_S4U_LOGON with its texts behind it, as LsaLogonUser wants it.
#[repr(C)]
struct Request {
    kind: u32,
    flags: u32,
    user: UNICODE_STRING,
    domain: UNICODE_STRING,
    text: [u16; 600],
}

/// The connection to the security authority, closed when dropped.
struct Authority(HANDLE);

impl Drop for Authority {
    fn drop(&mut self) {
        // SAFETY: opened by `without_password`, closed once.
        unsafe { LsaDeregisterLogonProcess(self.0) };
    }
}

fn text(at: *mut u16, len: usize) -> UNICODE_STRING {
    let bytes = len as u16 * 2;
    UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: at,
    }
}

/// The token of the account `name` of `domain`, without its password.
fn without_password(name: &str, domain: &str) -> io::Result<Token> {
    let name: Vec<u16> = name.encode_utf16().take(256).collect();
    let domain: Vec<u16> = domain.encode_utf16().take(256).collect();
    let mut ask = Request {
        kind: 12, // MsV1_0S4ULogon
        flags: 0,
        user: text(null_mut(), 0),
        domain: text(null_mut(), 0),
        text: [0; 600],
    };
    ask.text[..name.len()].copy_from_slice(&name);
    ask.text[name.len()..name.len() + domain.len()].copy_from_slice(&domain);
    let at = ask.text.as_mut_ptr();
    ask.user = text(at, name.len());
    // SAFETY: inside `ask.text`.
    ask.domain = text(unsafe { at.add(name.len()) }, domain.len());

    let mut origin = *b"CenterSearch";
    let mut package = *b"MICROSOFT_AUTHENTICATION_PACKAGE_V1_0";
    let named = |bytes: &mut [u8]| LSA_STRING {
        Length: bytes.len() as u16,
        MaximumLength: bytes.len() as u16,
        Buffer: bytes.as_mut_ptr().cast(),
    };
    let (origin, package) = (named(&mut origin), named(&mut package));
    let source = TOKEN_SOURCE {
        SourceName: b"CntrSrch".map(|c| c as _),
        SourceIdentifier: LUID::default(),
    };
    let (mut lsa, mut number, mut token) = (null_mut(), 0, null_mut());
    let (mut profile, mut size): (*mut c_void, u32) = (null_mut(), 0);
    let (mut id, mut sub) = (LUID::default(), 0);
    // SAFETY: plain data the call fills in.
    let mut quotas: QUOTA_LIMITS = unsafe { std::mem::zeroed() };
    // SAFETY: every pointer is to data that lives through the calls; the
    // buffer the logon gives is freed once.
    unsafe {
        nt(LsaConnectUntrusted(&mut lsa))?;
        let lsa = Authority(lsa);
        nt(LsaLookupAuthenticationPackage(lsa.0, &package, &mut number))?;
        let status = LsaLogonUser(
            lsa.0,
            &origin,
            SECURITY_LOGON_TYPE::Batch,
            number,
            (&raw const ask).cast(),
            size_of::<Request>() as u32,
            null(),
            &source,
            &mut profile,
            &mut size,
            &mut id,
            &mut token,
            &mut quotas,
            &mut sub,
        );
        if !profile.is_null() {
            LsaFreeReturnBuffer(profile);
        }
        nt(status)?;
    }
    Ok(Token(token))
}

/// A copy of the token without an administrator's rights.
fn less(token: &Token) -> io::Result<Token> {
    let mut less = null_mut();
    // SAFETY: the token is open; nothing further is taken from it.
    done(unsafe {
        CreateRestrictedToken(
            token.0,
            LUA_TOKEN,
            0,
            null(),
            0,
            null(),
            0,
            null(),
            &mut less,
        )
    })?;
    Ok(Token(less))
}

/// The token of the account `user`, which has to be the one it is for: a
/// name can be in the computer and in a domain. `given` keeps the accounts
/// that got the right to be started this way here.
fn token_of(user: &str, given: &List) -> io::Result<Token> {
    let (name, domain) = Sid::of(user)?.name()?;
    let ask = || {
        let mut why = io::Error::from(io::ErrorKind::NotFound);
        for domain in [".", &domain] {
            match without_password(&name, domain) {
                Ok(token) if token.user()?.eq_ignore_ascii_case(user) => return Ok(token),
                Ok(_) => {}
                Err(e) => why = e,
            }
        }
        Err(why)
    };
    let token = match ask() {
        Err(e) if e.raw_os_error() == Some(ERROR_LOGON_TYPE_NOT_GRANTED as i32) => {
            given.add(user)?;
            batch_right(user, true)?;
            ask()?
        }
        token => token?,
    };
    ordinary_one(token, user)
}

/// A token of the account `user` without an administrator's rights.
pub(super) fn ordinary_one(token: Token, user: &str) -> io::Result<Token> {
    let mut kind: TOKEN_ELEVATION_TYPE = 0;
    token.about(TokenElevationType, &mut kind)?;
    let token = if kind == TokenElevationTypeLimited {
        // Without administrator rights already.
        token
    } else if kind == TokenElevationTypeFull {
        let mut linked = TOKEN_LINKED_TOKEN {
            LinkedToken: null_mut(),
        };
        token.about(TokenLinkedToken, &mut linked)?;
        Token(linked.LinkedToken)
    } else {
        less(&token)?
    };
    ordinary::make(&token, user)?;
    Ok(token)
}

/// The account's own part of the registry and its settings, there until
/// this is dropped.
struct Profile<'a>(&'a Token, HANDLE);

impl<'a> Profile<'a> {
    fn load(token: &'a Token, name: &str) -> io::Result<Self> {
        let mut name = wide(OsStr::new(name));
        // SAFETY: plain data; the fields the call reads are set.
        let mut profile: PROFILEINFOW = unsafe { std::mem::zeroed() };
        profile.dwSize = size_of::<PROFILEINFOW>() as u32;
        profile.dwFlags = 1; // PI_NOUI: no window with errors
        profile.lpUserName = name.as_mut_ptr();
        // SAFETY: the token is open; the structure and the name live through
        // the call.
        done(unsafe { LoadUserProfileW(token.0, &mut profile) })?;
        Ok(Self(token, profile.hProfile))
    }
}

impl Drop for Profile<'_> {
    fn drop(&mut self) {
        // SAFETY: loaded with this token, unloaded once.
        unsafe { UnloadUserProfile(self.0.0, self.1) };
    }
}

/// The account's environment, freed when dropped.
struct Environment(*mut c_void);

impl Drop for Environment {
    fn drop(&mut self) {
        // SAFETY: made by CreateEnvironmentBlock, freed once.
        unsafe { DestroyEnvironmentBlock(self.0) };
    }
}

/// Where a user's CenterSearch is installed, below the account's own folder
/// for programs' data.
const PROGRAM: &str = r"Programs\CenterSearch\centersearch-service.exe";

/// How long the start of one user's CenterSearch, or of its plugin, may hold
/// up the service.
pub(super) const START: std::time::Duration = std::time::Duration::from_secs(30);

/// While this is there the thread has the rights of the token's account.
pub(super) struct Acting;

impl Acting {
    pub(super) fn with(token: &Token) -> io::Result<Self> {
        // SAFETY: the token is open.
        done(unsafe { ImpersonateLoggedOnUser(token.0) }).map(|()| Self)
    }
}

impl Drop for Acting {
    fn drop(&mut self) {
        // A thread that kept the account's rights would do the service's
        // work with them.
        // SAFETY: plain call.
        if unsafe { RevertToSelf() } == 0 {
            std::process::abort();
        }
    }
}

/// Starts the CenterSearch of the token's account, and gives its process;
/// `None`: it runs already.
fn launch(token: &Token) -> io::Result<Option<Token>> {
    let local_data = known_folder(&FOLDERID_LocalAppData, Some(token))?;
    let program = local_data.join(PROGRAM);
    // The account says where the folder is: only on a drive, and looked at
    // with the account's own rights.
    if !crate::place::plain(&program) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "CenterSearch is not on a drive of this computer",
        ));
    }
    let acting = Acting::with(token)?;
    if channel::is_held(&channel::name_in(&local_data))? {
        return Ok(None);
    }
    if !program.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "CenterSearch is not in its folder",
        ));
    }
    let mut env = null_mut();
    // SAFETY: the token is open; `env` is a valid out pointer.
    done(unsafe { CreateEnvironmentBlock(&mut env, token.0, 0) })?;
    let env = Environment(env);
    let mut line = wide(OsStr::new(&format!("\"{}\" service", program.display())));
    let folder = wide(program.parent().unwrap_or(&program).as_os_str());
    let program = wide(program.as_os_str());
    // SAFETY: plain data; the size is set below.
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = size_of::<STARTUPINFOW>() as u32;
    // SAFETY: plain data the call fills in.
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: every pointer lives through the call; no handle is passed on.
    done(unsafe {
        CreateProcessAsUserW(
            token.0,
            program.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            0,
            DETACHED_PROCESS | CREATE_UNICODE_ENVIRONMENT,
            env.0,
            folder.as_ptr(),
            &si,
            &mut pi,
        )
    })?;
    drop(acting);
    drop(Token(pi.hThread));
    Ok(Some(Token(pi.hProcess)))
}

/// A program started by [`without_administrator_rights`].
pub struct Started(Token);

impl Started {
    pub fn ended(&self) -> bool {
        // SAFETY: the process handle is open.
        unsafe { WaitForSingleObject(self.0.0, 0) == WAIT_OBJECT_0 }
    }
}

/// This program's token.
pub(super) fn own_token() -> io::Result<Token> {
    let wanted = TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT;
    let mut token = null_mut();
    // SAFETY: the pseudo handle needs no closing; `token` is a valid out
    // pointer.
    done(unsafe { OpenProcessToken(GetCurrentProcess(), wanted, &mut token) })?;
    Ok(Token(token))
}

/// Whether an administrator's rights are in force with the token.
pub(super) fn elevated(token: &Token) -> io::Result<bool> {
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    token.about(TokenElevation, &mut elevation)?;
    Ok(elevation.TokenIsElevated != 0)
}

/// Starts `program` with the word `argument` for this account, without the
/// administrator's rights this program has.
fn start_with_less(program: &Path, argument: &str) -> io::Result<Started> {
    let own = own_token()?;
    let token = less(&own)?;
    ordinary::make(&token, &own.user()?)?;
    let mut line = wide(OsStr::new(&format!("\"{}\" {argument}", program.display())));
    let program = wide(program.as_os_str());
    // SAFETY: plain data; the size is set below.
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = size_of::<STARTUPINFOW>() as u32;
    // SAFETY: plain data the call fills in.
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: every pointer lives through the call; no handle is passed on,
    // and the program gets this one's environment and folder.
    done(unsafe {
        CreateProcessAsUserW(
            token.0,
            program.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NO_WINDOW,
            null(),
            null(),
            &si,
            &mut pi,
        )
    })?;
    drop(Token(pi.hThread));
    Ok(Started(Token(pi.hProcess)))
}

/// Starts `program` as [`start_with_less`] does if this program has an
/// administrator's rights; `None`: it has ordinary ones, as what it starts.
pub fn without_administrator_rights(program: &Path, argument: &str) -> io::Result<Option<Started>> {
    if !elevated(&own_token()?)? {
        return Ok(None);
    }
    start_with_less(program, argument).map(Some)
}

/// Starts the CenterSearch of `user` unless it runs. `given`: see
/// [`token_of`].
pub fn start(user: &str, given: &List) -> io::Result<()> {
    enable(&RIGHTS)?;
    let token = token_of(user, given)?;
    let (name, _) = Sid::of(user)?.name()?;
    let (told, started) = std::sync::mpsc::channel();
    // The account's profile is held by a thread until the program ends.
    std::thread::Builder::new()
        .name("a user's CenterSearch".into())
        .spawn(move || {
            let begun = Profile::load(&token, &name).and_then(|p| Ok((p, launch(&token)?)));
            let (result, held) = match begun {
                Ok(held) => (Ok(()), Some(held)),
                Err(e) => (Err(e), None),
            };
            let _ = told.send(result);
            if let Some((_profile, Some(process))) = held {
                // SAFETY: the process handle is open.
                unsafe { WaitForSingleObject(process.0, INFINITE) };
            }
        })?;
    let gone = |_| io::Error::other("it could not be started");
    // The account's own files can keep the thread waiting, but not the service.
    started.recv_timeout(START).map_err(gone)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_started_without_administrator_rights() {
        let own = own_token().unwrap();
        let token = less(&own).unwrap();
        ordinary::make(&token, &own.user().unwrap()).unwrap();
        assert_eq!(token.user().unwrap(), own.user().unwrap());
        assert!(!elevated(&token).unwrap());

        let cmd = known_folder(&FOLDERID_System, None)
            .unwrap()
            .join("cmd.exe");
        let started = start_with_less(&cmd, "/c exit").unwrap();
        let since = std::time::Instant::now();
        while !started.ended() {
            assert!(since.elapsed() < START);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
