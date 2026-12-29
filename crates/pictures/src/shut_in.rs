//! What the program gives up once the file is open, before it reads a byte
//! that the file's maker chose. Started by the service, it is shut in from
//! outside, as plugins are.

#![allow(unsafe_code)]

use std::io;

/// Memory the program may take: half of the computer's, 2 GB at least.
fn memory(whole: Option<u64>) -> u64 {
    const LEAST: u64 = 2 << 30;
    whole.map_or(LEAST, |whole| (whole / 2).max(LEAST))
}

/// From here on: a limit on memory, no further programs, and no writing to
/// the account's files and programs.
#[cfg(windows)]
pub fn shut_in() -> io::Result<()> {
    use std::ptr::null;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        CreateWellKnownSid, GetLengthSid, PSID, SID_AND_ATTRIBUTES, SetTokenInformation,
        TOKEN_ADJUST_DEFAULT, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel,
        WinLowLabelSid,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
        JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    const SE_GROUP_INTEGRITY: u32 = 0x20;
    // SAFETY: plain data with its size set, as the calls ask; every pointer
    // is to a value that lives through its call. The job's handle stays open
    // for the life of the process.
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        let whole = (GlobalMemoryStatusEx(&mut m) != 0).then_some(m.ullTotalPhys);
        let done = |result: i32| match result {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        };
        let job = CreateJobObjectW(null(), null());
        done(i32::from(!job.is_null()))?;
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.ProcessMemoryLimit = usize::try_from(memory(whole)).unwrap_or(usize::MAX);
        done(SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ))?;
        done(AssignProcessToJobObject(job, GetCurrentProcess()))?;
        let mut token: HANDLE = std::ptr::null_mut();
        done(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_DEFAULT | TOKEN_QUERY,
            &mut token,
        ))?;
        // Room for any security id, kept aligned.
        let mut sid = [0u32; 17];
        let mut size = size_of_val(&sid) as u32;
        let low: PSID = sid.as_mut_ptr().cast();
        let lowered = done(CreateWellKnownSid(
            WinLowLabelSid,
            std::ptr::null_mut(),
            low,
            &mut size,
        ))
        .and_then(|()| {
            let label = TOKEN_MANDATORY_LABEL {
                Label: SID_AND_ATTRIBUTES {
                    Sid: low,
                    Attributes: SE_GROUP_INTEGRITY,
                },
            };
            done(SetTokenInformation(
                token,
                TokenIntegrityLevel,
                std::ptr::from_ref(&label).cast(),
                size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(low),
            ))
        });
        CloseHandle(token);
        lowered
    }
}

/// From here on: a limit on memory, no writing of files, no traces after a
/// crash, and the fence plugins have: no file but the system's libraries and
/// this program's own, and no socket. For a program with one thread.
#[cfg(target_os = "linux")]
pub fn shut_in() -> io::Result<()> {
    let program = std::env::current_exe()?;
    let own = program.parent().unwrap_or(&program);
    let fence = fence::Fence::new(&[own], false)?;
    // SAFETY: plain calls on this process; the limits live through them.
    unsafe {
        let pages = libc::sysconf(libc::_SC_PHYS_PAGES);
        let size = libc::sysconf(libc::_SC_PAGE_SIZE);
        let whole = (pages > 0 && size > 0).then(|| pages as u64 * size as u64);
        let to = |most: u64| libc::rlimit {
            rlim_cur: most,
            rlim_max: most,
        };
        if libc::setrlimit(libc::RLIMIT_DATA, &to(memory(whole))) != 0
            || libc::setrlimit(libc::RLIMIT_FSIZE, &to(0)) != 0
            || libc::setrlimit(libc::RLIMIT_CORE, &to(0)) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    fence.put_on()
}
