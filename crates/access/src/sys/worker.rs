//! Starts a plugin of a user's CenterSearch in the session the user is signed
//! in to: only there does Windows give a program the graphics card. The
//! plugin gets no more than the user's ordinary rights and is shut in its
//! AppContainer.

use std::ffi::{OsStr, c_void};
use std::io;
use std::ptr::{null, null_mut};

use channel::Connection;
use core_protocol::message::NetworkAccess;
use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows_sys::Win32::Security::{SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES, TOKEN_QUERY};
use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
use windows_sys::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW, WTSActive, WTSEnumerateSessionsW, WTSFreeMemory,
    WTSQueryUserToken,
};
use windows_sys::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    CreateProcessAsUserW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetCurrentProcess, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    OpenProcess, OpenProcessToken, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_DUP_HANDLE, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    TerminateProcess, UpdateProcThreadAttribute,
};

use super::account::{Sid, enable};
use super::start::{Acting, START, Token, elevated, ordinary_one};
use super::{done, wide};
use crate::place::plain;
use crate::proto::Plugin;

/// The rights the starting needs; the system account holds them.
const RIGHTS: [&str; 3] = [
    "SeTcbPrivilege",
    "SeAssignPrimaryTokenPrivilege",
    "SeIncreaseQuotaPrivilege",
];

/// `SE_GROUP_ENABLED`.
const ENABLED: u32 = 0x4;

fn refused(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

/// Starts `plugin` for `user`, who asks over `link`, and gives the number the
/// process has in the asking program. `None`: the user is not signed in.
pub fn start(user: &str, link: &Connection, plugin: &Plugin) -> io::Result<Option<u64>> {
    enable(&RIGHTS)?;
    let Some(token) = signed_in(user)? else {
        return Ok(None);
    };
    let token = ordinary_one(token, user)?;
    let asking = asking(link, user)?;
    let plugin = plugin.clone();
    let (told, started) = std::sync::mpsc::channel();
    // The user's own files can keep the thread waiting, but not the service.
    std::thread::Builder::new()
        .name("a user's plugin".into())
        .spawn(move || {
            let _ = told.send(launch(&token, asking.raw(), &plugin));
        })?;
    let gone = |_| io::Error::other("it could not be started");
    started.recv_timeout(START).map_err(gone)?.map(Some)
}

/// The token of the session `user` is signed in to, the one in use first.
fn signed_in(user: &str) -> io::Result<Option<Token>> {
    let mut list: *mut WTS_SESSION_INFOW = null_mut();
    let mut count = 0;
    // SAFETY: both out pointers are valid.
    done(unsafe { WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut list, &mut count) })?;
    // SAFETY: the call gave `count` records at `list`.
    let mut sessions: Vec<(bool, u32)> =
        unsafe { std::slice::from_raw_parts(list, count as usize) }
            .iter()
            .map(|s| (s.State != WTSActive, s.SessionId))
            .collect();
    // SAFETY: allocated by the call, which documents WTSFreeMemory.
    unsafe { WTSFreeMemory(list.cast()) };
    sessions.sort_unstable();
    for (_, session) in sessions {
        let mut token = null_mut();
        // SAFETY: `token` is a valid out pointer. It fails for a session
        // nobody is signed in to.
        if unsafe { WTSQueryUserToken(session, &mut token) } == 0 {
            continue;
        }
        let token = Token::owned(token);
        if token.user()?.eq_ignore_ascii_case(user) {
            return Ok(Some(token));
        }
    }
    Ok(None)
}

/// The program at the other end of `link`, which has to be one of `user`: its
/// number can be another program's by now.
fn asking(link: &Connection, user: &str) -> io::Result<Token> {
    let access = PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION;
    // SAFETY: plain call.
    let process = unsafe { OpenProcess(access, 0, link.process()?) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    let process = Token::owned(process);
    let mut token = null_mut();
    // SAFETY: the process is open; `token` is a valid out pointer.
    done(unsafe { OpenProcessToken(process.raw(), TOKEN_QUERY, &mut token) })?;
    match may_ask(&Token::owned(token), user)? {
        true => Ok(process),
        false => Err(io::ErrorKind::PermissionDenied.into()),
    }
}

/// Whether a program with this token may be the asking one: a CenterSearch of
/// `user` never has an administrator's rights.
fn may_ask(token: &Token, user: &str) -> io::Result<bool> {
    Ok(token.user()?.eq_ignore_ascii_case(user) && !elevated(token)?)
}

/// Whether `text` is the security id of one AppContainer, not of all.
fn is_container(text: &str) -> bool {
    let mut numbers = 0;
    let all_numbers = text.strip_prefix("S-1-15-2-").is_some_and(|rest| {
        rest.split('-').all(|part| {
            numbers += 1;
            part.bytes().all(|c| c.is_ascii_digit()) && part.parse::<u32>().is_ok()
        })
    });
    all_numbers && numbers == 7
}

/// A copy of the handle `theirs` of the process `asking`, which a program
/// started here may be given.
fn taken(asking: HANDLE, theirs: u64) -> io::Result<Token> {
    // Numbers below zero stand for the program or the thread that uses them:
    // that would be this service's own thread.
    let theirs = i32::try_from(theirs).map_err(|_| refused("not a handle"))?;
    if theirs == 0 {
        return Err(refused("not a handle"));
    }
    let mut ours = null_mut();
    // SAFETY: both processes are open; `ours` is a valid out pointer. A
    // number that is no handle there is refused.
    done(unsafe {
        DuplicateHandle(
            asking,
            theirs as usize as HANDLE,
            GetCurrentProcess(),
            &mut ours,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    })?;
    Ok(Token::owned(ours))
}

/// What a start is given beside the usual, for two things at most.
struct Attributes(Vec<usize>);

impl Attributes {
    fn new() -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: the first call only tells the size.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size) };
        let mut room = vec![0usize; size.div_ceil(size_of::<usize>())];
        // SAFETY: `room` holds `size` bytes.
        done(unsafe {
            InitializeProcThreadAttributeList(room.as_mut_ptr().cast(), 2, 0, &mut size)
        })?;
        Ok(Self(room))
    }

    fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }

    /// `value` has to be there until the program has started.
    fn set<T>(&mut self, attribute: u32, value: &T) -> io::Result<()> {
        let at: *const c_void = std::ptr::from_ref(value).cast();
        let (list, size) = (self.list(), size_of::<T>());
        // SAFETY: the list is initialised; the caller keeps `value`.
        done(unsafe {
            UpdateProcThreadAttribute(list, 0, attribute as usize, at, size, null_mut(), null())
        })
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: initialised in `new`, deleted once.
        unsafe { DeleteProcThreadAttributeList(self.list()) };
    }
}

/// A program that has not run yet, ended unless it is let go.
struct Held(Token);

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: the process is open.
        unsafe { TerminateProcess(self.0.raw(), 1) };
    }
}

/// Starts `plugin` with `token`; its handles are those of the process
/// `asking`, as is the number given back.
fn launch(token: &Token, asking: HANDLE, plugin: &Plugin) -> io::Result<u64> {
    if !is_container(&plugin.container) {
        return Err(refused("a plugin runs only in its own container"));
    }
    if !plain(&plugin.program) || !plain(&plugin.folder) {
        return Err(refused("the plugin is not on a drive of this computer"));
    }
    let [input, output, errors] = plugin.pipes;
    let pipes = [
        taken(asking, input)?,
        taken(asking, output)?,
        taken(asking, errors)?,
    ];
    let job = taken(asking, plugin.job)?;

    let container = Sid::of(&plugin.container)?;
    let network = match plugin.network {
        NetworkAccess::None => None,
        // internetClient and privateNetworkClientServer.
        NetworkAccess::Internet => Some(Sid::of("S-1-15-3-1")?),
        NetworkAccess::Local => Some(Sid::of("S-1-15-3-3")?),
    };
    let mut rights = network.as_ref().map(|sid| SID_AND_ATTRIBUTES {
        Sid: sid.raw(),
        Attributes: ENABLED,
    });
    let security = SECURITY_CAPABILITIES {
        AppContainerSid: container.raw(),
        CapabilityCount: rights.iter().len() as u32,
        Capabilities: rights.as_mut().map_or(null_mut(), std::ptr::from_mut),
        Reserved: 0,
    };
    let handles: [HANDLE; 3] = pipes.each_ref().map(Token::raw);
    let mut attributes = Attributes::new()?;
    attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &handles)?;
    attributes.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &security)?;

    let mut desktop = wide(OsStr::new(r"winsta0\default"));
    // SAFETY: plain data; the fields the call reads are set below.
    let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.lpDesktop = desktop.as_mut_ptr();
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    [
        si.StartupInfo.hStdInput,
        si.StartupInfo.hStdOutput,
        si.StartupInfo.hStdError,
    ] = handles;
    si.lpAttributeList = attributes.list();
    // SAFETY: plain data the call fills in.
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let mut line = wide(OsStr::new(&format!("\"{}\"", plugin.program.display())));
    let program = wide(plugin.program.as_os_str());
    let folder = wide(plugin.folder.as_os_str());
    let priority = match plugin.worker {
        true => BELOW_NORMAL_PRIORITY_CLASS,
        false => 0,
    };
    let flags = EXTENDED_STARTUPINFO_PRESENT
        | CREATE_NO_WINDOW
        | CREATE_UNICODE_ENVIRONMENT
        | CREATE_SUSPENDED
        | priority;
    // The files are opened with the user's rights, not with the service's.
    let acting = Acting::with(token)?;
    // SAFETY: every pointer lives through the call; the variables end in two
    // zeros; only the three pipes are passed on.
    done(unsafe {
        CreateProcessAsUserW(
            token.raw(),
            program.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            flags,
            plugin.environment.as_ptr().cast(),
            folder.as_ptr(),
            &si.StartupInfo,
            &mut pi,
        )
    })?;
    drop(acting);
    let thread = Token::owned(pi.hThread);
    let process = Held(Token::owned(pi.hProcess));

    // SAFETY: both handles are open; the program has not run yet.
    done(unsafe { AssignProcessToJobObject(job.raw(), process.0.raw()) })?;
    let mut theirs = null_mut();
    // SAFETY: both processes are open; the handle made belongs to `asking`.
    done(unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            process.0.raw(),
            asking,
            &mut theirs,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    })?;
    // SAFETY: the thread is open.
    if unsafe { ResumeThread(thread.raw()) } == u32::MAX {
        return Err(io::Error::last_os_error());
    }
    let_go(process);
    Ok(theirs as usize as u64)
}

/// The program runs from here on without being held.
fn let_go(held: Held) {
    let held = std::mem::ManuallyDrop::new(held);
    // SAFETY: `held` is not dropped, so the handle is taken out and closed
    // once.
    drop(unsafe { std::ptr::read(&held.0) });
}

#[cfg(test)]
mod tests {
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Security::Isolation::{
        CreateAppContainerProfile, DeleteAppContainerProfile,
    };
    use windows_sys::Win32::Security::{FreeSid, TokenIsAppContainer};
    use windows_sys::Win32::System::JobObjects::{CreateJobObjectW, IsProcessInJob};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    use windows_sys::Win32::UI::Shell::FOLDERID_System;

    use super::super::known_folder;
    use super::super::start::{own_token, sid_text};
    use super::*;

    const CONTAINER: &str = "S-1-15-2-1-2-3-4-5-6-7";

    #[test]
    fn only_the_id_of_one_container_is_taken() {
        assert!(is_container(CONTAINER));
        for other in [
            "",
            "S-1-15-2-1",
            "S-1-15-2-2",
            "S-1-15-3-1",
            "S-1-5-18",
            "S-1-5-21-1-2-3-4-5-6-7",
            "S-1-15-2-1-2-3-4-5-6-x",
            "S-1-15-2-1-2-3-4-5-6-",
        ] {
            assert!(!is_container(other), "{other}");
        }
    }

    /// An AppContainer of this account, deleted when dropped.
    struct Container(Vec<u16>, String);

    impl Container {
        fn new(name: &str) -> Self {
            let name = wide(OsStr::new(name));
            let at = name.as_ptr();
            let mut sid = null_mut();
            // SAFETY: the name lives through the calls; `sid` is a valid out
            // pointer, freed once as documented.
            unsafe {
                DeleteAppContainerProfile(at);
                assert_eq!(
                    CreateAppContainerProfile(at, at, at, null(), 0, &mut sid),
                    0
                );
                let id = sid_text(sid).unwrap();
                FreeSid(sid);
                Self(name, id)
            }
        }
    }

    impl Drop for Container {
        fn drop(&mut self) {
            // SAFETY: the name lives through the call.
            unsafe { DeleteAppContainerProfile(self.0.as_ptr()) };
        }
    }

    #[test]
    fn a_plugin_runs_shut_in_with_ordinary_rights_and_in_the_job_given() {
        let container = Container::new("CenterSearch.test.session");
        assert!(is_container(&container.1), "{}", container.1);
        let own = own_token().unwrap();
        let user = own.user().unwrap();
        let token = ordinary_one(own, &user).unwrap();
        let system = known_folder(&FOLDERID_System, None).unwrap();
        let (input, keeps_it_running) = io::pipe().unwrap();
        let (_said, output) = io::pipe().unwrap();
        // SAFETY: no name, default rights.
        let job = Token::owned(unsafe { CreateJobObjectW(null(), null()) });
        let number = |h: HANDLE| h as usize as u64;
        let root = std::env::var("SystemRoot").unwrap();
        let environment = format!("LOCALAPPDATA={root}\0SystemRoot={root}\0\0");
        let plugin = Plugin {
            program: system.join("cmd.exe"),
            folder: system,
            container: container.1.clone(),
            network: NetworkAccess::None,
            environment: environment.encode_utf16().collect(),
            pipes: [
                number(input.as_raw_handle()),
                number(output.as_raw_handle()),
                number(output.as_raw_handle()),
            ],
            job: number(job.raw()),
            worker: true,
        };
        // SAFETY: the pseudo handle of this process.
        let here = unsafe { GetCurrentProcess() };
        let process = launch(&token, here, &plugin).unwrap();
        let process = Token::owned(process as usize as HANDLE);

        let mut its = null_mut();
        // SAFETY: the process is open; the out pointers are valid.
        done(unsafe { OpenProcessToken(process.raw(), TOKEN_QUERY, &mut its) }).unwrap();
        let its = Token::owned(its);
        let mut shut_in = 0u32;
        its.about(TokenIsAppContainer, &mut shut_in).unwrap();
        assert_eq!(shut_in, 1);
        assert!(!elevated(&its).unwrap());
        assert_eq!(its.user().unwrap(), user);
        let mut in_job = 0;
        // SAFETY: as above.
        done(unsafe { IsProcessInJob(process.raw(), job.raw(), &mut in_job) }).unwrap();
        assert_ne!(in_job, 0);

        // It has the input it was given: closed, the program ends.
        drop((input, keeps_it_running));
        // SAFETY: the process is open.
        assert_eq!(unsafe { WaitForSingleObject(process.raw(), 20_000) }, 0);

        let open = Plugin {
            container: "S-1-15-2-1".into(),
            ..plugin
        };
        assert!(launch(&token, here, &open).is_err());
    }

    #[test]
    fn numbers_that_stand_for_a_program_or_thread_itself_are_no_handles() {
        // SAFETY: the pseudo handle of this process.
        let here = unsafe { GetCurrentProcess() };
        for number in (0..=6).map(|n: i64| -n).chain([1 << 32]) {
            assert!(taken(here, number as u64).is_err(), "{number}");
            assert!(taken(here, u64::from(number as u32)).is_err(), "{number}");
        }
    }

    #[test]
    fn only_a_program_of_the_user_with_ordinary_rights_may_ask() {
        let own = own_token().unwrap();
        let user = own.user().unwrap();
        assert_eq!(may_ask(&own, &user).unwrap(), !elevated(&own).unwrap());
        let less = ordinary_one(own, &user).unwrap();
        assert!(may_ask(&less, &user).unwrap());
        assert!(!may_ask(&less, "S-1-5-18").unwrap());
    }
}
