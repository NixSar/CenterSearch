//! Plugins on Windows: each runs in an AppContainer of its own, which may
//! read only its own two folders, write nowhere that lasts and reach the
//! network only as it declares. Where no AppContainer can be made, it runs
//! with a restricted token instead: every group deny-only, no privileges,
//! low integrity.

use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::path::Path;
use std::ptr::{null, null_mut};

use core_protocol::message::NetworkAccess;
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle,
    ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HANDLE_FLAG_INHERIT, LocalFree,
    SetHandleInformation,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, SE_FILE_OBJECT,
    SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{
    ACL, CreateRestrictedToken, CreateWellKnownSid, DACL_SECURITY_INFORMATION,
    DISABLE_MAX_PRIVILEGE, FreeSid, GetLengthSid, GetTokenInformation, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES,
    SUB_CONTAINERS_AND_OBJECTS_INHERIT, SetTokenInformation, TOKEN_ADJUST_DEFAULT,
    TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_GROUPS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    TokenGroups, TokenIntegrityLevel, TokenSessionId, WinCapabilityInternetClientSid,
    WinCapabilityPrivateNetworkClientServerSid, WinLowLabelSid, WinRestrictedCodeSid, WinWorldSid,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_EXECUTE, FILE_GENERIC_READ};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    CreateProcessAsUserW, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcessToken, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION, ResumeThread,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};

use windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData;

use crate::plugins::{Card, LaunchSpec, Launched, NOT_SIGNED_IN, Process, plugin_memory};

/// Group attributes (winnt.h).
const SE_GROUP_ENABLED: u32 = 0x4;
const SE_GROUP_INTEGRITY: u32 = 0x20;

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

fn last_error(what: &str) -> String {
    // SAFETY: plain call, no memory involved.
    let code = unsafe { GetLastError() };
    format!(
        "Windows could not prepare it: {what} failed ({})",
        std::io::Error::from_raw_os_error(code as i32)
    )
}

/// A handle closed when dropped.
struct Owned(HANDLE);

// SAFETY: a kernel handle may be used and closed from any thread; `Owned`
// is its only owner.
unsafe impl Send for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the handle is ours and closed once.
            unsafe { CloseHandle(self.0) };
        }
    }
}

impl Owned {
    fn take(mut self) -> HANDLE {
        std::mem::replace(&mut self.0, null_mut())
    }
}

/// A SID from the system, freed when dropped.
struct ContainerSid(PSID);

impl ContainerSid {
    fn text(&self) -> Result<String, String> {
        let mut text: *mut u16 = null_mut();
        // SAFETY: the SID is valid; `text` is a valid out pointer.
        if unsafe { ConvertSidToStringSidW(self.0, &mut text) } == 0 {
            return Err(last_error("its container's name"));
        }
        let mut len = 0;
        // SAFETY: the call returns a text that ends in a zero.
        while unsafe { *text.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `len` characters were just read.
        let out = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
        // SAFETY: allocated by the call, freed once with LocalFree.
        unsafe { LocalFree(text.cast()) };
        Ok(out)
    }
}

impl Drop for ContainerSid {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: made by the AppContainer calls, freed once with FreeSid
            // as their documentation says.
            unsafe { FreeSid(self.0) };
        }
    }
}

/// Named after the plugin; Windows keeps the profiles of each account apart,
/// and the account is in the name so that its plugins' SIDs are its own.
fn profile_name(folder: &str) -> Vec<u16> {
    let user = channel::current_user().unwrap_or_default();
    wide(OsStr::new(&profile_of(&user, folder)))
}

/// At most 64 characters, as Windows allows: the last two numbers of the
/// account's security id tell the accounts of a computer apart.
fn profile_of(user: &str, folder: &str) -> String {
    let mut numbers = user.rsplit('-');
    let (own, domain) = (numbers.next(), numbers.next());
    let account = format!("{}-{}", domain.unwrap_or_default(), own.unwrap_or_default());
    format!("{PROFILE}{account}.{folder}")
}

const PROFILE: &str = "CenterSearch.";

/// The plugin's AppContainer, made anew: a profile comes with a folder
/// and a registry part its plugin may write, so what an earlier run left
/// there goes with the old profile. The SID stays, as it is made from
/// the name.
fn container(folder: &str) -> Result<ContainerSid, String> {
    forget_plugin(folder);
    let name = profile_name(folder);
    let display = wide(OsStr::new(&format!("CenterSearch plugin {folder}")));
    let mut sid: PSID = null_mut();
    // SAFETY: the strings live through the call; no capabilities are kept
    // in the profile (they are given at each start); `sid` receives the
    // SID, which `ContainerSid` frees.
    let hr = unsafe {
        CreateAppContainerProfile(
            name.as_ptr(),
            display.as_ptr(),
            display.as_ptr(),
            null(),
            0,
            &mut sid,
        )
    };
    if hr >= 0 {
        return Ok(ContainerSid(sid));
    }
    // HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS)
    if hr as u32 == (0x8007_0000 | ERROR_ALREADY_EXISTS) {
        return container_sid(folder);
    }
    Err(format!(
        "its protected environment could not be made (error 0x{:08X})",
        hr as u32
    ))
}

/// The SID of the plugin's AppContainer, by its name.
fn container_sid(folder: &str) -> Result<ContainerSid, String> {
    let name = profile_name(folder);
    let mut sid: PSID = null_mut();
    // SAFETY: the string lives through the call; `sid` receives the SID,
    // which `ContainerSid` frees.
    let hr = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
    if hr >= 0 {
        return Ok(ContainerSid(sid));
    }
    Err(format!(
        "its protected environment could not be found (error 0x{:08X})",
        hr as u32
    ))
}

/// Removes the plugin's AppContainer profile.
pub(crate) fn forget_plugin(folder: &str) {
    let name = profile_name(folder);
    // SAFETY: the string lives through the call.
    unsafe { DeleteAppContainerProfile(name.as_ptr()) };
}

/// Removes the profiles of all plugins this account ever started: each has a
/// folder named after it.
pub(crate) fn forget_all_plugins() {
    let Ok(own) = super::known_folder(&FOLDERID_LocalAppData) else {
        return;
    };
    for folder in std::fs::read_dir(own.join("Packages"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = folder.file_name();
        if is_profile(&name.to_string_lossy()) {
            let name = wide(&name);
            // SAFETY: the string lives through the call.
            unsafe { DeleteAppContainerProfile(name.as_ptr()) };
        }
    }
}

/// Whether a folder is a plugin's profile; Windows writes it in small letters.
fn is_profile(folder: &str) -> bool {
    let start = folder.get(..PROFILE.len());
    start.is_some_and(|start| start.eq_ignore_ascii_case(PROFILE))
}

/// Adds an entry for `sid` to a folder's access list, inherited by all
/// below it.
fn grant(dir: &Path, sid: PSID, access: u32) -> Result<(), String> {
    let path = wide(dir.as_os_str());
    let mut old: *mut ACL = null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `path` lives through the call; `old` points into `sd`, which
    // is freed below with LocalFree.
    let r = unsafe {
        GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut old,
            null_mut(),
            &mut sd,
        )
    };
    if r != 0 {
        return Err(format!("its folder's rights not read ({r})"));
    }
    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: access,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: sid.cast(),
        },
    };
    let mut new: *mut ACL = null_mut();
    // SAFETY: one entry; `old` is valid while `sd` lives; `new` is freed
    // below with LocalFree.
    let r = unsafe { SetEntriesInAclW(1, &entry, old, &mut new) };
    if r != 0 {
        // SAFETY: allocated by GetNamedSecurityInfoW.
        unsafe { LocalFree(sd) };
        return Err(format!("its folder's rights not made ({r})"));
    }
    // SAFETY: `path` and `new` live through the call.
    let r = unsafe {
        SetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            new,
            null_mut(),
        )
    };
    // SAFETY: both allocated by the calls above, freed once.
    unsafe {
        LocalFree(new.cast());
        LocalFree(sd);
    }
    if r != 0 {
        return Err(format!("its folder's rights not set ({r})"));
    }
    Ok(())
}

/// A well-known SID in a buffer of its own.
fn well_known(kind: i32) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; 68];
    let mut size = buf.len() as u32;
    // SAFETY: `buf` holds `size` bytes, enough for any SID (68 bytes).
    let ok = unsafe { CreateWellKnownSid(kind, null_mut(), buf.as_mut_ptr().cast(), &mut size) };
    if ok == 0 {
        return Err(last_error("a well-known SID"));
    }
    buf.truncate(size as usize);
    Ok(buf)
}

/// The three pipes of a plugin: the child's ends (inherited) and ours.
struct Pipes {
    child_in: Owned,
    child_out: Owned,
    child_err: Owned,
    our_in: Owned,
    our_out: Owned,
    our_err: Owned,
}

fn pipe() -> Result<(Owned, Owned), String> {
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 1,
    };
    let mut read: HANDLE = null_mut();
    let mut write: HANDLE = null_mut();
    // SAFETY: the out-pointers receive two new handles, owned below.
    if unsafe { CreatePipe(&mut read, &mut write, &sa, 0) } == 0 {
        return Err(last_error("a pipe"));
    }
    Ok((Owned(read), Owned(write)))
}

fn not_inherited(h: &Owned) -> Result<(), String> {
    // SAFETY: the handle is ours.
    if unsafe { SetHandleInformation(h.0, HANDLE_FLAG_INHERIT, 0) } == 0 {
        return Err(last_error("a pipe setting"));
    }
    Ok(())
}

fn pipes() -> Result<Pipes, String> {
    let (child_in, our_in) = pipe()?;
    let (our_out, child_out) = pipe()?;
    let (our_err, child_err) = pipe()?;
    for h in [&our_in, &our_out, &our_err] {
        not_inherited(h)?;
    }
    Ok(Pipes {
        child_in,
        child_out,
        child_err,
        our_in,
        our_out,
        our_err,
    })
}

/// A plugin process and the job that holds it and every process it
/// starts: all end when the service ends it, or when the job's handle
/// closes (the service ending included).
struct Plugin {
    process: Owned,
    job: Owned,
}

impl Process for Plugin {
    fn kill(&mut self) {
        // SAFETY: the handles are ours.
        unsafe {
            TerminateJobObject(self.job.0, 1);
            WaitForSingleObject(self.process.0, 5000);
        }
    }

    fn hand(&mut self, file: &File) -> Result<u64, String> {
        copy_into(self.process.0, file)
    }

    fn take_back(&mut self, number: u64) {
        close_in(self.process.0, number);
    }
}

/// Copies an open file's handle into another process, with the access the
/// file was opened with. Gives the handle's value in that process.
fn copy_into(process: HANDLE, file: &File) -> Result<u64, String> {
    let mut theirs: HANDLE = null_mut();
    // SAFETY: both process handles and the file's handle are open; the
    // out-pointer receives a handle that belongs to the other process.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            file.as_raw_handle() as HANDLE,
            process,
            &mut theirs,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 {
        return Err(last_error("handing the image over"));
    }
    Ok(theirs as usize as u64)
}

/// Closes a handle that [`copy_into`] made in another process.
fn close_in(process: HANDLE, theirs: u64) {
    // SAFETY: the process handle is open; the handle closed is one of that
    // process, and with no target nothing is made here.
    unsafe {
        DuplicateHandle(
            process,
            theirs as usize as HANDLE,
            null_mut(),
            null_mut(),
            0,
            0,
            DUPLICATE_CLOSE_SOURCE,
        );
    }
}

/// [`close_in`] for a plugin started as the service itself.
pub(crate) fn take_back_from_child(child: &std::process::Child, number: u64) {
    close_in(child.as_raw_handle() as HANDLE, number);
}

/// [`copy_into`] for a plugin started as the service itself.
pub(crate) fn hand_to_child(child: &std::process::Child, file: &File) -> Result<u64, String> {
    copy_into(child.as_raw_handle() as HANDLE, file)
}

/// This computer's memory in bytes; `None` when it cannot be told.
fn whole_memory() -> Option<u64> {
    // SAFETY: plain data; the call reads its size and fills it in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: as above.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m.ullTotalPhys)
}

/// A job whose processes end when its last handle closes, held to the
/// memory a plugin may take.
fn kill_on_close_job() -> Result<Owned, String> {
    // SAFETY: no name, default security; the handle is owned below.
    let job = Owned(unsafe { CreateJobObjectW(null(), null()) });
    if job.0.is_null() {
        return Err(last_error("a job for it"));
    }
    // SAFETY: plain data.
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_JOB_MEMORY;
    limits.JobMemoryLimit = usize::try_from(plugin_memory(whole_memory())).unwrap_or(usize::MAX);
    // SAFETY: `limits` lives through the call and has the size given.
    if unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } == 0
    {
        return Err(last_error("its job's limits"));
    }
    Ok(job)
}

/// The attribute list for the start: the handles the child gets, and the
/// AppContainer when there is one.
struct Attributes {
    buf: Vec<u8>,
}

impl Attributes {
    fn new(count: u32) -> Result<Self, String> {
        let mut size = 0usize;
        // SAFETY: the first call only tells the size.
        unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size) };
        let mut buf = vec![0u8; size];
        // SAFETY: `buf` holds `size` bytes.
        if unsafe {
            InitializeProcThreadAttributeList(buf.as_mut_ptr().cast(), count, 0, &mut size)
        } == 0
        {
            return Err(last_error("the start attributes"));
        }
        Ok(Self { buf })
    }

    fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.buf.as_mut_ptr().cast()
    }

    /// `value` must live until the process has started.
    fn set(&mut self, attribute: u32, value: *const c_void, size: usize) -> Result<(), String> {
        let list = self.list();
        // SAFETY: the list was initialised; the caller keeps `value` alive.
        let ok = unsafe {
            UpdateProcThreadAttribute(list, 0, attribute as usize, value, size, null_mut(), null())
        };
        if ok == 0 {
            return Err(last_error("a start attribute"));
        }
        Ok(())
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        let list = self.list();
        // SAFETY: initialised in `new`, deleted once.
        unsafe { DeleteProcThreadAttributeList(list) };
    }
}

pub(crate) fn launch_plugin(spec: &LaunchSpec) -> Result<Launched, String> {
    let closed = card_closed();
    if closed && spec.card == Card::Required {
        // It runs already: its container is there, with its folders open to
        // it, and stays as it is under the one that runs.
        return start_signed_in(spec, &container_sid(spec.folder)?);
    }
    match container(spec.folder) {
        Ok(sid) => launch_in_container(spec, &sid, closed),
        Err(why) => match launch_restricted(spec) {
            Ok(launched) => Ok(Launched {
                card_closed: closed,
                ..launched
            }),
            Err(e) => Err(format!("{why}; {e}")),
        },
    }
}

fn command_line(program: &Path) -> Vec<u16> {
    wide(OsStr::new(&format!("\"{}\"", program.display())))
}

/// The variables that name the account's own folders. Windows reads
/// LOCALAPPDATA from the block when it starts a program in an AppContainer
/// and refuses the start without it (error 203); each names the plugin's
/// start folder, which is empty and which it may only read.
const OWN_FOLDERS: [&str; 5] = ["USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP"];

/// A small environment: the system's folders, and the plugin's start
/// folder as its own folders.
fn environment(data_dir: &Path) -> Vec<u16> {
    let mut env = Vec::new();
    let mut add = |key: &str, value: &OsStr| {
        env.extend(OsStr::new(key).encode_wide());
        env.push(u16::from(b'='));
        env.extend(value.encode_wide());
        env.push(0);
    };
    for key in ["SystemRoot", "windir", "SystemDrive"] {
        if let Some(v) = std::env::var_os(key) {
            add(key, &v);
        }
    }
    for key in OWN_FOLDERS {
        add(key, data_dir.as_os_str());
    }
    env.push(0);
    env
}

/// `closed`: this program's session has no GPU and no NPU. A plugin that
/// uses them is then started in the session the user is signed in to, and
/// here when that cannot be and it does without them.
fn launch_in_container(
    spec: &LaunchSpec,
    sid: &ContainerSid,
    closed: bool,
) -> Result<Launched, String> {
    grant(
        spec.plugin_dir,
        sid.0,
        FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
    )?;
    // Its start folder: read only, as its own plugin folder is.
    grant(
        spec.data_dir,
        sid.0,
        FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
    )?;
    if closed && spec.card != Card::Unused {
        let started = start_signed_in(spec, sid);
        if started.is_ok() {
            return started;
        }
    }
    let mut caps_sids = Vec::new();
    match spec.network {
        NetworkAccess::None => {}
        NetworkAccess::Local => {
            caps_sids.push(well_known(WinCapabilityPrivateNetworkClientServerSid)?)
        }
        NetworkAccess::Internet => caps_sids.push(well_known(WinCapabilityInternetClientSid)?),
    }
    let mut caps: Vec<SID_AND_ATTRIBUTES> = caps_sids
        .iter_mut()
        .map(|s| SID_AND_ATTRIBUTES {
            Sid: s.as_mut_ptr().cast(),
            Attributes: SE_GROUP_ENABLED,
        })
        .collect();
    let security = SECURITY_CAPABILITIES {
        AppContainerSid: sid.0,
        Capabilities: if caps.is_empty() {
            null_mut()
        } else {
            caps.as_mut_ptr()
        },
        CapabilityCount: caps.len() as u32,
        Reserved: 0,
    };
    Ok(Launched {
        card_closed: closed,
        ..start(spec, None, Some(&security))?
    })
}

/// Starts the program: in the AppContainer `security` names, or with
/// `token`.
fn start(
    spec: &LaunchSpec,
    token: Option<HANDLE>,
    security: Option<&SECURITY_CAPABILITIES>,
) -> Result<Launched, String> {
    let p = pipes()?;
    let inherited: [HANDLE; 3] = [p.child_in.0, p.child_out.0, p.child_err.0];
    let mut attrs = Attributes::new(if security.is_some() { 2 } else { 1 })?;
    attrs.set(
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        inherited.as_ptr().cast(),
        size_of_val(&inherited),
    )?;
    if let Some(s) = security {
        attrs.set(
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
            std::ptr::from_ref(s).cast(),
            size_of::<SECURITY_CAPABILITIES>(),
        )?;
    }
    // SAFETY: plain data; every field the start reads is set below.
    let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdInput = p.child_in.0;
    si.StartupInfo.hStdOutput = p.child_out.0;
    si.StartupInfo.hStdError = p.child_err.0;
    si.lpAttributeList = attrs.list();
    // SAFETY: plain data, filled in by the call.
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let program = wide(spec.program.as_os_str());
    let mut cmd = command_line(spec.program);
    let dir = wide(spec.data_dir.as_os_str());
    let env = environment(spec.data_dir);
    let job = kill_on_close_job()?;
    // Started suspended, so it runs only once inside its job.
    let priority = if spec.worker {
        BELOW_NORMAL_PRIORITY_CLASS
    } else {
        0
    };
    let flags = EXTENDED_STARTUPINFO_PRESENT
        | CREATE_NO_WINDOW
        | CREATE_UNICODE_ENVIRONMENT
        | CREATE_SUSPENDED
        | priority;
    // SAFETY: every pointer lives through the call; the handle list names
    // only the child's three pipe ends; `pi` receives two handles, owned
    // below.
    let ok = unsafe {
        match token {
            None => CreateProcessW(
                program.as_ptr(),
                cmd.as_mut_ptr(),
                null(),
                null(),
                1,
                flags,
                env.as_ptr().cast(),
                dir.as_ptr(),
                &si.StartupInfo,
                &mut pi,
            ),
            Some(t) => CreateProcessAsUserW(
                t,
                program.as_ptr(),
                cmd.as_mut_ptr(),
                null(),
                null(),
                1,
                flags,
                env.as_ptr().cast(),
                dir.as_ptr(),
                &si.StartupInfo,
                &mut pi,
            ),
        }
    };
    if ok == 0 {
        return Err(last_error("its start"));
    }
    let thread = Owned(pi.hThread);
    let process = Plugin {
        process: Owned(pi.hProcess),
        job,
    };
    // SAFETY: both handles are ours; the process has not run yet.
    if unsafe { AssignProcessToJobObject(process.job.0, process.process.0) } == 0 {
        let why = last_error("putting it in its job");
        // SAFETY: as above.
        unsafe { TerminateProcess(process.process.0, 1) };
        return Err(why);
    }
    // SAFETY: the thread handle is ours.
    if unsafe { ResumeThread(thread.0) } == u32::MAX {
        let why = last_error("its start");
        // SAFETY: as above.
        unsafe { TerminateJobObject(process.job.0, 1) };
        return Err(why);
    }
    drop(thread);
    drop(attrs);
    Ok(launched(p, process, security.is_some()))
}

/// A started plugin with this program's ends of its pipes.
fn launched(pipes: Pipes, process: Plugin, network_enforced: bool) -> Launched {
    let Pipes {
        our_in,
        our_out,
        our_err,
        ..
    } = pipes;
    // SAFETY: each handle is ours alone and handed to one File.
    let (input, output, errors) = unsafe {
        (
            File::from_raw_handle(our_in.take() as RawHandle),
            File::from_raw_handle(our_out.take() as RawHandle),
            File::from_raw_handle(our_err.take() as RawHandle),
        )
    };
    Launched {
        input: Box::new(input),
        output: Box::new(output),
        errors: Box::new(errors),
        process: Box::new(process),
        network_enforced,
        card_closed: false,
    }
}

/// Has the access service start the program in the AppContainer `sid` and in
/// the session the user is signed in to, where the GPU is. Only a
/// program of the system may start another one there.
fn start_signed_in(spec: &LaunchSpec, sid: &ContainerSid) -> Result<Launched, String> {
    let p = pipes()?;
    let job = kill_on_close_job()?;
    let number = |h: &Owned| h.0 as usize as u64;
    let process = access::client::Access::here()
        .plugin(access::proto::Plugin {
            program: spec.program.to_owned(),
            folder: spec.data_dir.to_owned(),
            container: sid.text()?,
            network: spec.network,
            environment: environment(spec.data_dir),
            pipes: [&p.child_in, &p.child_out, &p.child_err].map(number),
            job: number(&job),
            worker: spec.worker,
        })
        .map_err(|e| format!("The access service could not start it: {e}"))?
        .ok_or(NOT_SIGNED_IN)?;
    let process = Plugin {
        process: Owned(process as usize as HANDLE),
        job,
    };
    Ok(launched(p, process, true))
}

/// The service's token with every group deny-only, no privileges, the
/// restricted-code SIDs as the only ones allowed, at low integrity.
fn launch_restricted(spec: &LaunchSpec) -> Result<Launched, String> {
    let mut own: HANDLE = null_mut();
    // SAFETY: the out-pointer receives a token handle, owned below.
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
            &mut own,
        )
    } == 0
    {
        return Err(last_error("the service's token"));
    }
    let own = Owned(own);
    // Every group the token holds becomes deny-only.
    let mut size = 0u32;
    // SAFETY: the first call only tells the size.
    unsafe { GetTokenInformation(own.0, TokenGroups, null_mut(), 0, &mut size) };
    let mut groups = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: `groups` holds at least `size` bytes, aligned for the struct.
    if unsafe {
        GetTokenInformation(
            own.0,
            TokenGroups,
            groups.as_mut_ptr().cast(),
            size,
            &mut size,
        )
    } == 0
    {
        return Err(last_error("the service's groups"));
    }
    let tg = groups.as_ptr().cast::<TOKEN_GROUPS>();
    // SAFETY: filled in by the call above as a TOKEN_GROUPS whose array,
    // inside the same buffer, has GroupCount entries; the pointers come
    // from the buffer, not from a reference to its first entry.
    let all = unsafe {
        std::slice::from_raw_parts(
            std::ptr::addr_of!((*tg).Groups).cast::<SID_AND_ATTRIBUTES>(),
            (*tg).GroupCount as usize,
        )
    };
    let disable: Vec<SID_AND_ATTRIBUTES> = all
        .iter()
        .filter(|g| g.Attributes & SE_GROUP_INTEGRITY == 0)
        .map(|g| SID_AND_ATTRIBUTES {
            Sid: g.Sid,
            Attributes: 0,
        })
        .collect();
    let mut restricted_code = well_known(WinRestrictedCodeSid)?;
    let mut world = well_known(WinWorldSid)?;
    let restrict = [
        SID_AND_ATTRIBUTES {
            Sid: restricted_code.as_mut_ptr().cast(),
            Attributes: 0,
        },
        SID_AND_ATTRIBUTES {
            Sid: world.as_mut_ptr().cast(),
            Attributes: 0,
        },
    ];
    let mut token: HANDLE = null_mut();
    // SAFETY: the arrays live through the call; the out-pointer receives a
    // token handle, owned below.
    if unsafe {
        CreateRestrictedToken(
            own.0,
            DISABLE_MAX_PRIVILEGE,
            disable.len() as u32,
            disable.as_ptr(),
            0,
            null(),
            restrict.len() as u32,
            restrict.as_ptr(),
            &mut token,
        )
    } == 0
    {
        return Err(last_error("a restricted token"));
    }
    let token = Owned(token);
    let mut low = well_known(WinLowLabelSid)?;
    let label = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: low.as_mut_ptr().cast(),
            Attributes: SE_GROUP_INTEGRITY,
        },
    };
    // SAFETY: `label` and the SID it names live through the call.
    let size = size_of::<TOKEN_MANDATORY_LABEL>() as u32
        + unsafe { GetLengthSid(low.as_mut_ptr().cast()) };
    // SAFETY: as above.
    if unsafe {
        SetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            std::ptr::from_ref(&label).cast(),
            size,
        )
    } == 0
    {
        return Err(last_error("low integrity"));
    }
    // The token's own user passes the folders' usual check through their
    // inherited entries; the restricted check passes through an entry for
    // the restricted-code SID, which no other account holds. Low integrity
    // writes nowhere: no folder's label allows it.
    grant(
        spec.plugin_dir,
        restricted_code.as_mut_ptr().cast(),
        FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
    )?;
    grant(
        spec.data_dir,
        restricted_code.as_mut_ptr().cast(),
        FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
    )?;
    start(spec, Some(token.0), None)
}

/// Whether this program runs where Windows gives no GPU: outside
/// every signed-in session, as when it was started with the computer.
pub(crate) fn card_closed() -> bool {
    let mut token: HANDLE = null_mut();
    // SAFETY: the out-pointer receives a token handle, owned below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let token = Owned(token);
    let (mut session, mut size) = (u32::MAX, size_of::<u32>() as u32);
    let into = std::ptr::from_mut(&mut session).cast();
    // SAFETY: `session` is writable for `size` bytes.
    let told = unsafe { GetTokenInformation(token.0, TokenSessionId, into, size, &mut size) };
    told != 0 && session == 0
}

/// Whether the system holds a plugin to its declared network access.
#[allow(dead_code)]
pub(crate) fn network_enforced(_network: NetworkAccess) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_taken_back_is_open_no_longer() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = std::env::temp_dir().join(format!("cs-taken-back-{}", std::process::id()));
        std::fs::write(&path, b"x").unwrap();
        // Shared with nobody: it opens again only once it is closed.
        let alone = || File::options().read(true).share_mode(0).open(&path);
        let file = alone().unwrap();
        // SAFETY: plain call.
        let here = unsafe { GetCurrentProcess() };
        let theirs = copy_into(here, &file).unwrap();
        drop(file);
        assert!(alone().is_err(), "the copy holds it");
        close_in(here, theirs);
        drop(alone().unwrap());
        std::fs::remove_file(path).unwrap();
    }

    fn entries(block: &[u16]) -> Vec<String> {
        block
            .split(|&c| c == 0)
            .map(String::from_utf16_lossy)
            .collect()
    }

    #[test]
    fn the_environment_names_the_data_folder_as_the_plugins_own_folders() {
        let block = environment(Path::new(r"C:\data\plug"));
        assert!(block.ends_with(&[0, 0]), "a block ends with two zeros");
        let all = entries(&block);
        for key in OWN_FOLDERS {
            assert!(
                all.contains(&format!(r"{key}=C:\data\plug")),
                "{key} missing: {all:?}"
            );
        }
        assert!(all.iter().any(|e| e.starts_with("SystemRoot=")), "{all:?}");
        assert!(
            !all.iter()
                .any(|e| e.starts_with("PATH=") || e.starts_with("Path=")),
            "{all:?}"
        );
    }

    /// The service closes its folders at every start; the rights a plugin
    /// gets on its folder still reach the files in it, and only there.
    #[test]
    fn a_closed_folder_passes_a_plugins_rights_on() {
        let dir = test_folders::small().join("unit").join("service");
        let dir = dir.join("closed-folder");
        let _ = std::fs::remove_dir_all(&dir);
        let plugin = dir.join("plugin");
        std::fs::create_dir_all(plugin.join("in")).unwrap();
        crate::sys::own_folder(&dir).unwrap();
        let files = [plugin.join("program.exe"), plugin.join("in").join("a.txt")];
        for file in &files {
            std::fs::write(file, "x").unwrap();
        }
        let mut code = well_known(WinRestrictedCodeSid).unwrap();
        let read = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
        grant(&plugin, code.as_mut_ptr().cast(), read).unwrap();
        // As at the next start.
        crate::sys::own_folder(&dir).unwrap();
        let has_it = |path: &Path| {
            let icacls = crate::sys::system_folder().unwrap().join("icacls.exe");
            let out = std::process::Command::new(icacls)
                .arg(path)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).contains("RESTRICTED")
        };
        assert!(files.iter().all(|file| has_it(file)));
        assert!(!has_it(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn each_accounts_plugins_have_profiles_of_their_own() {
        let user = "S-1-5-21-4294967295-4294967295-4294967295-4294967295";
        let name = profile_of(user, "ocr");
        assert_eq!(name, "CenterSearch.4294967295-4294967295.ocr");
        assert_ne!(name, profile_of("S-1-5-21-1-2-3-1002", "ocr"));
        assert!(is_profile(&name.to_lowercase()));
        assert!(!is_profile("Center") && !is_profile("other.plugin.ocr.thing"));
    }
}
