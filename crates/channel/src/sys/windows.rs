//! Named pipes, and who is on the other end.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, Once, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use core_protocol::peer::PeerInfo;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, ERROR_SHARING_VIOLATION, GENERIC_READ,
    GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    ConvertStringSidToSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetSecurityInfo, NO_MULTIPLE_TRUSTEE,
    SDDL_REVISION_1, SE_KERNEL_OBJECT, SetEntriesInAclW, SetSecurityInfo, TRUSTEE_IS_SID,
    TRUSTEE_IS_USER, TRUSTEE_W,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::Security::{
    ACL, CreateRestrictedToken, DACL_SECURITY_INFORMATION, GetTokenInformation,
    ImpersonateLoggedOnUser, LUA_TOKEN, NO_INHERITANCE, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, RevertToSelf, SECURITY_ATTRIBUTES, SID_AND_ATTRIBUTES,
    SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_DUPLICATE, TOKEN_IMPERSONATE,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenIntegrityLevel, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_SHARE_READ, FILE_WRITE_DATA, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, READ_CONTROL, ReadFile, SECURITY_IDENTIFICATION, SECURITY_IMPERSONATION,
    SECURITY_SQOS_PRESENT, WRITE_DAC, WriteFile,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    GetNamedPipeServerProcessId, ImpersonateNamedPipeClient, PIPE_NOWAIT, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, PeekNamedPipe,
    SetNamedPipeHandleState, WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenProcess, OpenProcessToken, OpenThreadToken,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

use crate::{Callers, Readout};

/// What the names of pipes start with. Any other name of a channel is a file
/// that holds one (see [`crate::name_in`]).
const PIPES: &str = r"\\.\pipe\";
/// What the random part of a pipe's name comes after.
const OWN: &str = "CenterSearch-";

pub(crate) fn name_in(local_data: &Path) -> String {
    let file = local_data.join("CenterSearch").join("service.pipe");
    file.display().to_string()
}

pub(crate) fn default_name() -> io::Result<String> {
    let mut path: *mut u16 = null_mut();
    // SAFETY: the folder id is a constant; `path` is a valid out pointer; no
    // token means this program's own account.
    let hr = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_LocalAppData,
            KF_FLAG_DEFAULT as u32,
            null_mut(),
            &mut path,
        )
    };
    let found = (hr >= 0 && !path.is_null()).then(|| {
        let mut len = 0;
        // SAFETY: the call gave a text that ends in a zero.
        while unsafe { *path.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `len` characters were just read.
        PathBuf::from(OsString::from_wide(unsafe {
            std::slice::from_raw_parts(path, len)
        }))
    });
    // SAFETY: to be freed also after a failure; null is fine.
    unsafe { CoTaskMemFree(path.cast()) };
    let found = found.ok_or_else(|| io::Error::from_raw_os_error(hr))?;
    Ok(name_in(&found))
}

/// A name for a pipe that nobody can know before.
fn new_pipe() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    // SAFETY: the buffer is writable for its length; no provider is named,
    // as the flag wants it.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(io::Error::other("Windows gave no random bytes"));
    }
    let random: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{PIPES}{OWN}{random}"))
}

/// The pipe of the channel `name`: the name itself, or what the file of that
/// name holds.
fn pipe_of(name: &str) -> io::Result<String> {
    if name.starts_with(PIPES) {
        return Ok(name.to_owned());
    }
    let mut pipe = String::new();
    File::open(name)?.take(200).read_to_string(&mut pipe)?;
    let random = pipe.strip_prefix(PIPES).and_then(|p| p.strip_prefix(OWN));
    match random {
        Some(r) if r.len() == 32 && r.bytes().all(|b| b.is_ascii_hexdigit()) => Ok(pipe),
        // Being written.
        _ => Err(io::ErrorKind::NotFound.into()),
    }
}

pub(crate) const SYSTEM_USER: &str = "S-1-5-18";

/// Bytes the pipe holds each way.
const PIPE_BUFFER: u32 = 64 * 1024;

/// Most bytes the service's end writes at once (see `Conn::write_all`).
const WRITE_PIECE: usize = 4 * 1024;

/// How long a client keeps trying while the service is between two pipe
/// instances or busy.
const CONNECT_WAIT: Duration = Duration::from_secs(2);

/// What other accounts may do with the pipe: read, write data, and nothing
/// else. In particular not FILE_CREATE_PIPE_INSTANCE (the same bit as
/// FILE_APPEND_DATA), so no user program can add its own instances.
/// FILE_GENERIC_READ (0x120089) | FILE_WRITE_DATA (0x2).
const USER_ACCESS: &str = "0x12008b";

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// Closes a handle when dropped.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by this module and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

fn last_error() -> u32 {
    // SAFETY: reads this thread's last error.
    unsafe { GetLastError() }
}

pub(crate) struct Conn {
    handle: Owned,
    /// The service's end (the other end is a tray app).
    server: bool,
    write_limit: Duration,
    /// When set, a write that has to wait gives up at once.
    abort: Option<Arc<AtomicBool>>,
}

// SAFETY: a pipe handle is a plain kernel handle, usable from any thread;
// a connection is used by one thread at a time.
unsafe impl Send for Conn {}

impl Conn {
    pub(crate) fn user(&self) -> io::Result<String> {
        self.peer().map(|peer| peer.user)
    }

    /// Who sent what was read last. A process number, which `peer` goes by,
    /// can be another program's by now.
    pub(crate) fn sender(&self) -> io::Result<String> {
        let token = self.sign_in()?;
        token_user(token.as_raw_handle())
    }

    pub(crate) fn sign_in(&self) -> io::Result<OwnedHandle> {
        let mut token: HANDLE = null_mut();
        // SAFETY: the handle is an open pipe end; the thread is itself again
        // before anything else runs on it.
        unsafe {
            if ImpersonateNamedPipeClient(self.handle.0) == 0 {
                return Err(io::Error::last_os_error());
            }
            let ok = OpenThreadToken(
                GetCurrentThread(),
                TOKEN_QUERY | TOKEN_IMPERSONATE,
                1,
                &mut token,
            );
            let why = io::Error::last_os_error();
            itself_again();
            if ok == 0 {
                return Err(why);
            }
            // Opened just now, owned by nobody else.
            Ok(OwnedHandle::from_raw_handle(token))
        }
    }

    pub(crate) fn process(&self) -> io::Result<u32> {
        let mut pid = 0u32;
        // SAFETY: the handle is an open pipe end; `pid` is a valid out
        // pointer.
        let ok = unsafe {
            if self.server {
                GetNamedPipeClientProcessId(self.handle.0, &mut pid)
            } else {
                GetNamedPipeServerProcessId(self.handle.0, &mut pid)
            }
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(pid)
    }

    pub(crate) fn peer(&self) -> io::Result<PeerInfo> {
        let pid = self.process()?;
        if self.server {
            let process = open_process(pid)?;
            return Ok(PeerInfo {
                user: user_of(&process)?,
                program: program_of(&process)?,
            });
        }
        // The service's account is read from the pipe's owner, which no
        // ordinary program can set to the system account; a tray app
        // cannot open the token of a service process, and may not be
        // allowed to read its program either (then the program is empty).
        let program = open_process(pid)
            .and_then(|p| program_of(&p))
            .unwrap_or_default();
        Ok(PeerInfo {
            user: pipe_owner(self.handle.0)?,
            program,
        })
    }

    pub(crate) fn read_ready(&mut self, buf: &mut [u8]) -> io::Result<Readout> {
        let mut waiting = 0u32;
        // SAFETY: the handle is an open pipe end; with no buffer, only the
        // count of waiting bytes is written, to a valid pointer.
        let ok = unsafe {
            PeekNamedPipe(
                self.handle.0,
                null_mut(),
                0,
                null_mut(),
                &mut waiting,
                null_mut(),
            )
        };
        if ok == 0 {
            return match last_error() {
                ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED => Ok(Readout::Closed),
                e => Err(io::Error::from_raw_os_error(e as i32)),
            };
        }
        if waiting == 0 || buf.is_empty() {
            return Ok(Readout::Nothing);
        }
        let want = waiting.min(buf.len().min(u32::MAX as usize) as u32);
        let mut got = 0u32;
        // SAFETY: `buf` is writable for `want` bytes; the read is
        // synchronous and `want` bytes are already waiting, so it does not
        // block.
        let ok = unsafe { ReadFile(self.handle.0, buf.as_mut_ptr(), want, &mut got, null_mut()) };
        if ok == 0 {
            return match last_error() {
                ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED => Ok(Readout::Closed),
                e => Err(io::Error::from_raw_os_error(e as i32)),
            };
        }
        Ok(Readout::Data(got as usize))
    }

    pub(crate) fn set_write_limit(&mut self, limit: Duration) {
        self.write_limit = limit;
    }

    pub(crate) fn set_abort(&mut self, flag: Arc<AtomicBool>) {
        self.abort = Some(flag);
    }

    /// The service's end does not wait in the write: it writes what fits
    /// and tries again, and gives up when the other side has taken nothing
    /// for the write limit. The tray app's end waits.
    pub(crate) fn write_all(&mut self, mut data: &[u8]) -> io::Result<()> {
        let mut progress = Instant::now();
        // A non-waiting write larger than the space free in the pipe
        // writes nothing, however long the other side reads; so the
        // service's end writes in pieces that fit.
        let most = if self.server {
            WRITE_PIECE
        } else {
            u32::MAX as usize
        };
        while !data.is_empty() {
            let chunk = data.len().min(most) as u32;
            let mut wrote = 0u32;
            // SAFETY: `data` is readable for `chunk` bytes; no overlapped
            // structure, the call returns when done (or, on the service's
            // end, at once).
            let ok =
                unsafe { WriteFile(self.handle.0, data.as_ptr(), chunk, &mut wrote, null_mut()) };
            if ok == 0 {
                return Err(match last_error() {
                    ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED => {
                        io::Error::from(io::ErrorKind::BrokenPipe)
                    }
                    e => io::Error::from_raw_os_error(e as i32),
                });
            }
            if wrote == 0 {
                if crate::aborted(self.abort.as_ref()) {
                    return Err(crate::stopping());
                }
                if progress.elapsed() >= self.write_limit {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "the other side reads nothing",
                    ));
                }
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            progress = Instant::now();
            data = &data[(wrote as usize).min(data.len())..];
        }
        Ok(())
    }
}

/// A security descriptor made from SDDL text, freed when dropped.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn from_sddl(sddl: &str) -> io::Result<Self> {
        let text = wide(OsStr::new(sddl));
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `text` is zero-terminated; `sd` is a valid out pointer;
        // the size out pointer may be null.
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
        // SAFETY: the descriptor was allocated by the conversion above,
        // which documents LocalFree for it.
        unsafe { LocalFree(self.0) };
    }
}

/// A security id in text form: `S-` then digits and dashes only, so it
/// cannot change the meaning of the SDDL it is put into.
fn plain_sid(sid: &str) -> bool {
    sid.len() > 2
        && sid.starts_with("S-")
        && sid[2..].bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

/// Owned by `me`, the account that listens (without this a pipe made with
/// administrator rights would be owned by the administrators). Full control
/// for the system account, the administrators and `me`; with
/// [`Callers::AnyAccount`] read and write for every account that signed in.
fn sddl(me: &str, callers: Callers) -> io::Result<String> {
    if !plain_sid(me) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "this account is not a security id",
        ));
    }
    let mut s = format!("O:{me}D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{me})");
    if callers == Callers::AnyAccount {
        s.push_str(&format!("(A;;{USER_ACCESS};;;AU)"));
    }
    Ok(s)
}

pub(crate) struct Listener {
    name: Vec<u16>,
    descriptor: Descriptor,
    /// This account's security id, the owner of every instance.
    me: String,
    /// The instance waiting for the next client.
    next: Mutex<Option<Owned>>,
}

// SAFETY: the descriptor is only read after creation; the waiting
// instance is behind a lock.
unsafe impl Send for Listener {}
// SAFETY: as above.
unsafe impl Sync for Listener {}

impl Listener {
    pub(crate) fn bind(name: &str, callers: Callers) -> io::Result<Self> {
        let me = current_user()?;
        let l = Self {
            name: wide(OsStr::new(&pipe_of(name)?)),
            descriptor: Descriptor::from_sddl(&sddl(&me, callers)?)?,
            next: Mutex::new(None),
            me,
        };
        // The first instance fails if another program already has a pipe
        // of this name, so none can listen in its place.
        let first = l.instance(true)?;
        *l.next.lock().unwrap_or_else(PoisonError::into_inner) = Some(first);
        Ok(l)
    }

    fn instance(&self, first: bool) -> io::Result<Owned> {
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor.0,
            bInheritHandle: 0,
        };
        let flags = PIPE_ACCESS_DUPLEX
            | if first {
                FILE_FLAG_FIRST_PIPE_INSTANCE
            } else {
                0
            };
        // SAFETY: the name is zero-terminated; `sa` and its descriptor
        // live through the call.
        let h = unsafe {
            CreateNamedPipeW(
                self.name.as_ptr(),
                flags,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                PIPE_BUFFER,
                PIPE_BUFFER,
                0,
                &sa,
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Owned(h))
    }

    pub(crate) fn accept(&self) -> io::Result<Conn> {
        let waiting = self
            .next
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let h = match waiting {
            Some(h) => h,
            None => self.checked_instance()?,
        };
        // SAFETY: `h` is a pipe instance this listener created; synchronous
        // wait for a client.
        let ok = unsafe { ConnectNamedPipe(h.0, null_mut()) };
        if ok == 0 && last_error() != ERROR_PIPE_CONNECTED {
            let e = io::Error::last_os_error();
            // The same instance waits again, so the name stays this
            // listener's.
            // SAFETY: `h` is a pipe instance this listener created.
            unsafe { DisconnectNamedPipe(h.0) };
            *self.next.lock().unwrap_or_else(PoisonError::into_inner) = Some(h);
            return Err(e);
        }
        // The next instance is there before this one is handed out, so a
        // client never finds no pipe.
        if let Ok(n) = self.instance(false) {
            *self.next.lock().unwrap_or_else(PoisonError::into_inner) = Some(n);
        }
        // Writes return at once; see `Conn::write_all`.
        let mode = PIPE_READMODE_BYTE | PIPE_NOWAIT;
        // SAFETY: `h` is a connected pipe instance; `mode` is a valid
        // pointer; the other settings are left as they are.
        if unsafe { SetNamedPipeHandleState(h.0, &mode, null(), null()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Conn {
            handle: h,
            server: true,
            write_limit: crate::WRITE_LIMIT,
            abort: None,
        })
    }

    /// A further instance, made when none was waiting. Should all of this
    /// listener's instances have been gone for a moment, another program
    /// could have taken the name: an instance then joins that program's
    /// pipe, under its rules. Refused unless the pipe is still owned by
    /// this account.
    fn checked_instance(&self) -> io::Result<Owned> {
        let h = self.instance(false)?;
        if pipe_owner(h.0)? != self.me {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "another program has taken the channel's name",
            ));
        }
        Ok(h)
    }
}

/// The file with the pipe's name, which nobody else may write to, or a pipe
/// of a name beside the channel's, which nobody is let into: the system lets
/// go of it however the program ends.
pub(crate) enum Held {
    File { _file: File },
    Pipe { _pipe: Listener },
}

fn held_name(name: &str) -> String {
    format!("{name}-held")
}

fn is_held_file(name: &str) -> io::Result<bool> {
    match OpenOptions::new().write(true).open(name) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => Ok(true),
        Err(e) => Err(e),
    }
}

/// Takes the file and writes the name of a new pipe into it.
fn hold_file(name: &str) -> io::Result<File> {
    if let Some(folder) = Path::new(name).parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    options.share_mode(FILE_SHARE_READ);
    let since = Instant::now();
    let mut file = loop {
        match options.open(name) {
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
                // One that only asks lets go of it at once.
                if since.elapsed() > Duration::from_secs(1) {
                    return Err(crate::taken());
                }
                thread::sleep(Duration::from_millis(20));
            }
            file => break file?,
        }
    };
    file.write_all(new_pipe()?.as_bytes())?;
    Ok(file)
}

pub(crate) fn is_held(name: &str) -> io::Result<bool> {
    if !name.starts_with(PIPES) {
        return is_held_file(name);
    }
    let name = wide(OsStr::new(&held_name(name)));
    // SAFETY: the name ends in a zero.
    if unsafe { WaitNamedPipeW(name.as_ptr(), 1) } != 0 {
        return Ok(true);
    }
    // Any other answer is about a pipe that is there.
    Ok(last_error() != ERROR_FILE_NOT_FOUND)
}

pub(crate) fn hold(name: &str) -> io::Result<Held> {
    if !name.starts_with(PIPES) {
        return hold_file(name).map(|_file| Held::File { _file });
    }
    // A name that is there already is refused as "access denied".
    let pipe = Listener::bind(&held_name(name), Callers::OwnAccount);
    let pipe = pipe.map_err(|e| match e.kind() {
        io::ErrorKind::PermissionDenied => crate::taken(),
        _ => e,
    });
    pipe.map(|_pipe| Held::Pipe { _pipe })
}

/// Adds to what the open object lets this account do.
fn grant(object: HANDLE, account: PSID, rights: u32) -> io::Result<()> {
    let checked = |err: u32| match err {
        0 => Ok(()),
        e => Err(io::Error::from_raw_os_error(e as i32)),
    };
    let (mut old, mut new): (*mut ACL, *mut ACL) = (null_mut(), null_mut());
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the object is open; the out pointers are valid; the parts not
    // asked for may be null.
    checked(unsafe {
        GetSecurityInfo(
            object,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut old,
            null_mut(),
            &mut sd,
        )
    })?;
    let _sd = Descriptor(sd);
    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: rights,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: NO_INHERITANCE,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_USER,
            // With this form the pointer is one to a security id.
            ptstrName: account.cast(),
        },
    };
    // SAFETY: one entry with a valid security id; `old` points into `_sd`.
    checked(unsafe { SetEntriesInAclW(1, &entry, old, &mut new) })?;
    // SAFETY: `new` is the list just made, freed once afterwards.
    let set = unsafe {
        let set = SetSecurityInfo(
            object,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            new,
            null(),
        );
        LocalFree(new.cast());
        set
    };
    checked(set)
}

/// Lets programs of the process's account see which program it is and whose.
/// Windows closes a program with all of an administrator's rights to the
/// others of that account, and the service is one with ordinary rights.
fn show_to_own_account(process: HANDLE) -> io::Result<()> {
    let mut token: HANDLE = null_mut();
    let wanted = TOKEN_QUERY | READ_CONTROL | WRITE_DAC;
    // SAFETY: the process handle is open; `token` is a valid out pointer.
    if unsafe { OpenProcessToken(process, wanted, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = Owned(token);
    show(process, token.0)
}

fn show(process: HANDLE, token: HANDLE) -> io::Result<()> {
    let text = wide(OsStr::new(&token_user(token)?));
    let mut account: PSID = null_mut();
    // SAFETY: zero-terminated text, a valid out pointer.
    if unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut account) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let done = grant(token, account, TOKEN_QUERY)
        .and_then(|()| grant(process, account, PROCESS_QUERY_LIMITED_INFORMATION));
    // SAFETY: allocated by the conversion, which documents LocalFree.
    unsafe { LocalFree(account.cast()) };
    done
}

/// This account's own service may use the sign-in (see `Conn::sign_in`); any
/// other may only learn who this is.
pub(crate) fn connect(name: &str) -> io::Result<Conn> {
    static SHOWN: Once = Once::new();
    // Where it fails, the service says that it cannot tell who this is.
    // SAFETY: the pseudo handle of this process needs no closing.
    SHOWN.call_once(|| drop(show_to_own_account(unsafe { GetCurrentProcess() })));
    let (first, pipe) = open(name, SECURITY_IDENTIFICATION)?;
    if name.starts_with(PIPES) || pipe_owner(first.handle.0)? != current_user()? {
        return Ok(first);
    }
    // While the first is open the pipe is this one, and only its owner can
    // add to it. Without ordinary rights the sign-in only tells who this is.
    let with_less = WithLess::now().ok();
    let cut = with_less.is_some();
    let mut conn = open(&pipe, SECURITY_IMPERSONATION);
    drop(with_less);
    if cut && conn.is_err() {
        conn = open(&pipe, SECURITY_IMPERSONATION);
    }
    drop(first);
    conn.map(|(conn, _)| conn)
}

/// The level of any signed-in program.
const MEDIUM: &str = "S-1-16-8192";
/// `SE_GROUP_INTEGRITY`.
const LEVEL: u32 = 0x20;

/// While this is there the thread has this program's sign-in with ordinary
/// rights: Windows lets the service, which has these, use no sign-in with
/// more.
struct WithLess;

impl WithLess {
    fn now() -> io::Result<Self> {
        let checked = |ok: i32| match ok {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        };
        let wanted = TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ADJUST_DEFAULT;
        let (mut own, mut less): (HANDLE, HANDLE) = (null_mut(), null_mut());
        // SAFETY: the pseudo handle needs no closing; `own` is a valid out
        // pointer.
        checked(unsafe { OpenProcessToken(GetCurrentProcess(), wanted, &mut own) })?;
        let own = Owned(own);
        // SAFETY: the token is open; nothing further is taken from it.
        checked(unsafe {
            CreateRestrictedToken(own.0, LUA_TOKEN, 0, null(), 0, null(), 0, null(), &mut less)
        })?;
        let less = Owned(less);
        let text = wide(OsStr::new(MEDIUM));
        let mut medium: PSID = null_mut();
        // SAFETY: zero-terminated text, a valid out pointer.
        checked(unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut medium) })?;
        let level = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: medium,
                Attributes: LEVEL,
            },
        };
        // SAFETY: `level` and the id it points to live through the call; the
        // id was allocated by the conversion, which documents LocalFree.
        let set = unsafe {
            let size = size_of_val(&level) as u32;
            let set = checked(SetTokenInformation(
                less.0,
                TokenIntegrityLevel,
                (&raw const level).cast(),
                size,
            ));
            LocalFree(medium.cast());
            set
        };
        set?;
        // SAFETY: the token is open; the thread keeps a copy of it.
        checked(unsafe { ImpersonateLoggedOnUser(less.0) })?;
        Ok(Self)
    }
}

impl Drop for WithLess {
    fn drop(&mut self) {
        itself_again();
    }
}

/// Ends the calling thread's use of another sign-in. One that kept it would do
/// this program's work with it.
fn itself_again() {
    // SAFETY: plain call.
    if unsafe { RevertToSelf() } == 0 {
        std::process::abort();
    }
}

/// Opens the channel `name`; with it goes the name of its pipe.
fn open(name: &str, level: u32) -> io::Result<(Conn, String)> {
    let start = Instant::now();
    loop {
        // Looked up each time: a service that starts writes a new one.
        let pipe = match pipe_of(name) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && start.elapsed() < CONNECT_WAIT => {
                thread::sleep(Duration::from_millis(20));
                continue;
            }
            pipe => pipe?,
        };
        let name_w = wide(OsStr::new(&pipe));
        // Read and write data only (see USER_ACCESS).
        // SAFETY: the name is zero-terminated; no security attributes or
        // template.
        let h = unsafe {
            CreateFileW(
                name_w.as_ptr(),
                GENERIC_READ | FILE_WRITE_DATA,
                0,
                null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | level,
                null_mut(),
            )
        };
        if h != INVALID_HANDLE_VALUE {
            let conn = Conn {
                handle: Owned(h),
                server: false,
                write_limit: crate::WRITE_LIMIT,
                abort: None,
            };
            return Ok((conn, pipe));
        }
        let err = last_error();
        if start.elapsed() >= CONNECT_WAIT
            || (err != ERROR_PIPE_BUSY && err != ERROR_FILE_NOT_FOUND)
        {
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        if err == ERROR_PIPE_BUSY {
            // SAFETY: the name is zero-terminated.
            unsafe { WaitNamedPipeW(name_w.as_ptr(), 200) };
        } else {
            thread::sleep(Duration::from_millis(20));
        }
    }
}

fn open_process(pid: u32) -> io::Result<Owned> {
    // SAFETY: plain call; the handle is closed by `Owned`.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(Owned(h))
}

fn program_of(process: &Owned) -> io::Result<PathBuf> {
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` is writable for `len` characters; `len` is a valid
    // in/out pointer.
    let ok = unsafe {
        QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len)
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(OsString::from_wide(&buf[..len as usize])))
}

/// A security id in text form, from a SID pointer.
///
/// # Safety
/// `sid` must point to a valid SID.
unsafe fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text: *mut u16 = null_mut();
    // SAFETY: the caller guarantees `sid`; `text` is a valid out pointer.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut len = 0;
    // SAFETY: the conversion returns a zero-terminated string.
    while unsafe { *text.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` characters were just read through.
    let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    // SAFETY: allocated by the conversion, which documents LocalFree.
    unsafe { LocalFree(text.cast()) };
    Ok(s)
}

fn user_of(process: &Owned) -> io::Result<String> {
    let mut token: HANDLE = null_mut();
    // SAFETY: the process handle is open; `token` is a valid out pointer.
    if unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = Owned(token);
    token_user(token.0)
}

/// The security id of an open token's account.
fn token_user(token: HANDLE) -> io::Result<String> {
    let mut need = 0u32;
    // SAFETY: asks only for the size needed.
    unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut need) };
    if need == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64 keeps the buffer aligned for TOKEN_USER.
    let mut buf = vec![0u64; (need as usize).div_ceil(8)];
    // SAFETY: `buf` is writable for at least `need` bytes.
    let ok =
        unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), need, &mut need) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the buffer now holds a TOKEN_USER, aligned; its SID points
    // into the same buffer, which lives until the end of this function.
    unsafe {
        let user = &*buf.as_ptr().cast::<TOKEN_USER>();
        sid_text(user.User.Sid)
    }
}

fn pipe_owner(pipe: HANDLE) -> io::Result<String> {
    let mut owner: PSID = null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the pipe handle is open; the out pointers are valid; the
    // parts not asked for may be null.
    let err = unsafe {
        GetSecurityInfo(
            pipe,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        )
    };
    if err != 0 {
        return Err(io::Error::from_raw_os_error(err as i32));
    }
    let sd = Descriptor(sd);
    // SAFETY: `owner` points into `sd`, alive until the end.
    let text = unsafe { sid_text(owner) };
    drop(sd);
    text
}

pub(crate) fn current_user() -> io::Result<String> {
    // SAFETY: the pseudo handle needs no closing; `Owned` is not used.
    let me = unsafe { GetCurrentProcess() };
    let process = std::mem::ManuallyDrop::new(Owned(me));
    user_of(&process)
}

pub(crate) fn current_program() -> io::Result<PathBuf> {
    // SAFETY: as above.
    let me = unsafe { GetCurrentProcess() };
    let process = std::mem::ManuallyDrop::new(Owned(me));
    program_of(&process)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, GetTokenInformation, PROTECTED_DACL_SECURITY_INFORMATION,
        TOKEN_ALL_ACCESS, TokenElevation, TokenStatistics,
    };
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    /// Only administrators open it, as a program with all their rights is.
    fn close_to_the_account(object: HANDLE) {
        let sddl = wide(OsStr::new("D:P(A;;GA;;;SY)(A;;GA;;;BA)"));
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: valid text and out pointers; the parts read point into
        // `sd`, which lives until the end.
        unsafe {
            let made = ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            );
            assert_ne!(made, 0);
            let sd = Descriptor(sd);
            let (mut there, mut acl, mut plain) = (0, null_mut(), 0);
            GetSecurityDescriptorDacl(sd.0, &mut there, &mut acl, &mut plain);
            let info = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
            let set = SetSecurityInfo(
                object,
                SE_KERNEL_OBJECT,
                info,
                null_mut(),
                null_mut(),
                acl,
                null(),
            );
            assert_eq!(set, 0);
        }
    }

    #[test]
    fn a_window_with_all_rights_is_known_to_its_own_account() {
        let mut child = Command::new("cmd.exe")
            .args(["/c", "pause"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let process = child.as_raw_handle();
        let mut token: HANDLE = null_mut();
        // SAFETY: the child's handle is open; the token is closed by `Owned`.
        assert_ne!(
            unsafe { OpenProcessToken(process, TOKEN_ALL_ACCESS, &mut token) },
            0
        );
        let token = Owned(token);
        close_to_the_account(token.0);
        close_to_the_account(process);
        let known = || open_process(child.id()).and_then(|p| Ok((user_of(&p)?, program_of(&p)?)));
        let before = known();
        let done = show(process, token.0);
        let after = known();
        child.kill().unwrap();
        child.wait().unwrap();
        // Run by an administrator with all rights it is open before too.
        println!("before: {before:?}");
        done.unwrap();
        let (user, program) = after.unwrap();
        assert_eq!(user, current_user().unwrap());
        assert!(program.ends_with("cmd.exe"), "{}", program.display());
    }

    /// Fills in what the system says about the token.
    fn about<T: Default>(token: HANDLE, what: i32) -> T {
        let (mut into, mut len) = (T::default(), 0);
        let size = size_of::<T>() as u32;
        // SAFETY: `into` is writable for its own size.
        let ok =
            unsafe { GetTokenInformation(token, what, (&raw mut into).cast(), size, &mut len) };
        assert_ne!(ok, 0);
        into
    }

    /// Windows lets the service, one with ordinary rights, use no sign-in
    /// that has more.
    #[test]
    fn the_sign_in_a_window_lends_has_ordinary_rights() {
        let folder = std::env::temp_dir().join(format!("cs-lends-{}", std::process::id()));
        let name = name_in(&folder);
        let held = hold(&name).unwrap();
        let listener = Listener::bind(&name, Callers::OwnAccount).unwrap();
        let there = name.clone();
        let window = thread::spawn(move || {
            let mut conn = connect(&there).unwrap();
            conn.write_all(b"x").unwrap();
            conn
        });
        // The window looks at whose pipe it is first, then connects again.
        drop(listener.accept().unwrap());
        let mut service = listener.accept().unwrap();
        let _window = window.join().unwrap();
        let mut byte = [0];
        assert_eq!(service.read_ready(&mut byte).unwrap(), Readout::Data(1));
        let lent = service.sign_in().unwrap();
        let token = lent.as_raw_handle();
        assert_eq!(token_user(token).unwrap(), current_user().unwrap());
        assert_eq!(about::<u32>(token, TokenElevation), 0, "elevated");
        // The same sign-in: the connections to shares go by it.
        let mut own: HANDLE = null_mut();
        // SAFETY: the pseudo handle needs no closing; the token is closed by
        // `Owned`.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut own) };
        let own = Owned(own);
        // TOKEN_STATISTICS: the token's own number, then the sign-in's.
        let sign_in = |t| about::<[u32; 14]>(t, TokenStatistics)[2..4].to_vec();
        assert_eq!(sign_in(token), sign_in(own.0));
        drop((service, listener, held));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn only_plain_security_ids_go_into_the_descriptor() {
        assert!(plain_sid("S-1-5-21-1-2-3-1001"));
        for bad in ["", "S-", "S-1-5)(A;;GA;;;WD", "s-1-5", "WD", "S-1 5"] {
            assert!(!plain_sid(bad), "{bad}");
        }
        assert!(sddl("", Callers::OwnAccount).is_err());
        assert!(sddl("S-1-5-18)", Callers::OwnAccount).is_err());
        assert_eq!(
            sddl("S-1-5-18", Callers::AnyAccount).unwrap(),
            "O:S-1-5-18D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;S-1-5-18)(A;;0x12008b;;;AU)"
        );
    }
}
