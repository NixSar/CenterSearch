//! Running under the Windows service manager, and adding the service to it
//! or taking it out.

use std::ffi::{OsStr, c_void};
use std::io;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST,
    ERROR_SERVICE_SPECIFIC_ERROR, NO_ERROR,
};
use windows_sys::Win32::Storage::FileSystem::DELETE;
use windows_sys::Win32::System::EventLog::{
    DeregisterEventSource, EVENTLOG_ERROR_TYPE, RegisterEventSourceW, ReportEventW,
};
use windows_sys::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
    CreateServiceW, DeleteService, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
    RegisterServiceCtrlHandlerExW, SC_ACTION, SC_ACTION_RESTART, SC_HANDLE, SC_MANAGER_CONNECT,
    SC_MANAGER_CREATE_SERVICE, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS,
    SERVICE_AUTO_START, SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONFIG_FAILURE_ACTIONS_FLAG,
    SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP,
    SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONS_FLAG, SERVICE_FAILURE_ACTIONSW,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STOP,
    SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    SetServiceStatus, StartServiceCtrlDispatcherW, StartServiceW,
};

use super::wide;

/// The service's name in the service manager.
pub const SERVICE_NAME: &str = "CenterSearch Access";

static STOP: AtomicBool = AtomicBool::new(false);

/// Whether the service was asked to end.
pub fn is_stopping() -> bool {
    STOP.load(Ordering::SeqCst)
}

static STATUS: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static BODY: OnceLock<fn() -> u32> = OnceLock::new();

fn set_status(state: u32, exit_code: u32, wait_hint: u32) {
    let h = STATUS.load(Ordering::SeqCst);
    if h.is_null() {
        return;
    }
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        },
        // A code of the service's own (the reason is in the event log),
        // so Windows does not show it as a system error.
        dwWin32ExitCode: if exit_code == 0 {
            0
        } else {
            ERROR_SERVICE_SPECIFIC_ERROR
        },
        dwServiceSpecificExitCode: exit_code,
        dwCheckPoint: 0,
        dwWaitHint: wait_hint,
    };
    // SAFETY: the handle came from RegisterServiceCtrlHandlerExW.
    unsafe { SetServiceStatus(h, &status) };
}

unsafe extern "system" fn control_handler(
    control: u32,
    _event: u32,
    _data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            STOP.store(true, Ordering::SeqCst);
            set_status(SERVICE_STOP_PENDING, 0, 30_000);
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    let name = wide(OsStr::new(SERVICE_NAME));
    // SAFETY: the name is zero-terminated; the handler is a plain function
    // living for the whole run.
    let h =
        unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(control_handler), null_mut()) };
    if h.is_null() {
        return;
    }
    STATUS.store(h, Ordering::SeqCst);
    set_status(SERVICE_START_PENDING, 0, 60_000);
    let code = BODY.get().map_or(1, |body| body());
    set_status(SERVICE_STOPPED, code, 0);
}

/// Tells the service manager the service is up. Does nothing when not run
/// by the service manager.
pub fn report_running() {
    set_status(SERVICE_RUNNING, 0, 0);
}

/// Hands this program to the service manager, which calls `body`. `body`
/// starts the service, calls [`report_running`], ends once [`is_stopping`]
/// says so, and returns the exit code (0: fine).
pub fn run_as_service(body: fn() -> u32) -> io::Result<()> {
    let _ = BODY.set(body);
    let mut name = wide(OsStr::new(SERVICE_NAME));
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: null_mut(),
            lpServiceProc: None,
        },
    ];
    // SAFETY: the table ends with an empty entry; it and the name live
    // until the call returns, which is when the service has stopped.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A service manager handle, closed when dropped.
struct Sc(SC_HANDLE);

impl Sc {
    fn check(h: SC_HANDLE) -> io::Result<Self> {
        if h.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(h))
        }
    }
}

impl Drop for Sc {
    fn drop(&mut self) {
        // SAFETY: opened by this module, closed once.
        unsafe { CloseServiceHandle(self.0) };
    }
}

/// A stop or start that takes longer than this has failed.
const CHANGE_LIMIT: Duration = Duration::from_secs(120);

/// The installed service, opened with these rights; `None` when there is
/// none.
fn installed(access: u32) -> io::Result<Option<Sc>> {
    let name = wide(OsStr::new(SERVICE_NAME));
    // SAFETY: plain call; the handle is closed by `Sc`.
    let scm = Sc::check(unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) })?;
    // SAFETY: the name is zero-terminated.
    match Sc::check(unsafe { OpenServiceW(scm.0, name.as_ptr(), access) }) {
        Ok(svc) => Ok(Some(svc)),
        Err(e) if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Which of the `SERVICE_…` states the service is in.
fn state(svc: &Sc) -> io::Result<u32> {
    Ok(status(svc)?.dwCurrentState)
}

fn status(svc: &Sc) -> io::Result<SERVICE_STATUS> {
    // SAFETY: plain data, filled by the call.
    let mut status: SERVICE_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open; `status` is a valid out pointer.
    if unsafe { QueryServiceStatus(svc.0, &mut status) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(status)
}

/// Whether the service runs; any account may ask.
pub fn runs() -> bool {
    let there = installed(SERVICE_QUERY_STATUS);
    there.is_ok_and(|svc| svc.is_some_and(|svc| state(&svc).is_ok_and(|s| s == SERVICE_RUNNING)))
}

/// Stops the service and waits until it has stopped.
fn stop_and_wait(svc: &Sc) -> io::Result<()> {
    let start = Instant::now();
    loop {
        match state(svc)? {
            SERVICE_STOPPED => return Ok(()),
            SERVICE_STOP_PENDING => {}
            _ => {
                // SAFETY: plain data, filled by the call.
                let mut status: SERVICE_STATUS = unsafe { std::mem::zeroed() };
                // SAFETY: the handle is open; `status` is a valid out
                // pointer. One that is still starting refuses: it is asked
                // again.
                unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) };
            }
        }
        if start.elapsed() > CHANGE_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "it has not stopped within 2 minutes",
            ));
        }
        thread::sleep(Duration::from_millis(200));
    }
}

/// Starts the service and waits until it runs.
fn start_and_wait(svc: &Sc) -> io::Result<()> {
    // SAFETY: the handle is open; no arguments.
    if unsafe { StartServiceW(svc.0, 0, null()) } == 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(ERROR_SERVICE_ALREADY_RUNNING as i32) {
            return Err(e);
        }
    }
    let start = Instant::now();
    loop {
        match state(svc)? {
            SERVICE_RUNNING => return Ok(()),
            SERVICE_STOPPED => {
                return Err(io::Error::other(
                    "it stopped again; the reason is in the Windows event log, under Application",
                ));
            }
            _ => {}
        }
        if start.elapsed() > CHANGE_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "it does not run after 2 minutes",
            ));
        }
        thread::sleep(Duration::from_millis(200));
    }
}

/// Has Windows start the service again after it crashed or could not
/// start: after 5 seconds, then a minute, then every 5 minutes. A day
/// without a failure counts from the beginning again.
fn start_again_after_failures(svc: &Sc) -> io::Result<()> {
    let mut waits = [5_000, 60_000, 300_000].map(|wait| SC_ACTION {
        Type: SC_ACTION_RESTART,
        Delay: wait,
    });
    let actions = SERVICE_FAILURE_ACTIONSW {
        dwResetPeriod: 24 * 60 * 60,
        lpRebootMsg: null_mut(),
        lpCommand: null_mut(),
        cActions: waits.len() as u32,
        lpsaActions: waits.as_mut_ptr(),
    };
    // Also when it ended by itself with an error, as a failed start does.
    let ended = SERVICE_FAILURE_ACTIONS_FLAG {
        fFailureActionsOnNonCrashFailures: 1,
    };
    // SAFETY: the handle is open with all rights; both values are what the
    // calls take and live through them.
    let done = unsafe {
        ChangeServiceConfig2W(
            svc.0,
            SERVICE_CONFIG_FAILURE_ACTIONS,
            std::ptr::from_ref(&actions).cast(),
        ) != 0
            && ChangeServiceConfig2W(
                svc.0,
                SERVICE_CONFIG_FAILURE_ACTIONS_FLAG,
                std::ptr::from_ref(&ended).cast(),
            ) != 0
    };
    if done {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The command the service manager starts.
fn service_command(program: &Path) -> Vec<u16> {
    wide(OsStr::new(&format!("\"{}\" serve", program.display())))
}

/// Adds the service to the service manager, without starting it.
fn register(program: &Path) -> io::Result<Sc> {
    let command = service_command(program);
    let name = wide(OsStr::new(SERVICE_NAME));
    // SAFETY: plain call; the handle is closed by `Sc`.
    let scm = Sc::check(unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CREATE_SERVICE) })?;
    // SAFETY: the strings are zero-terminated; null account means the
    // system account.
    Sc::check(unsafe {
        CreateServiceW(
            scm.0,
            name.as_ptr(),
            name.as_ptr(),
            SERVICE_ALL_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            command.as_ptr(),
            null(),
            null_mut(),
            null(),
            null(),
            null(),
        )
    })
}

/// Stops the service, if it is there, and waits until it has stopped.
pub fn stop() -> io::Result<()> {
    match installed(SERVICE_STOP | SERVICE_QUERY_STATUS)? {
        Some(svc) => stop_and_wait(&svc),
        None => Ok(()),
    }
}

/// Adds the service (system account, started with Windows) running
/// `program serve`, and starts it; returns once it runs. One that is there
/// is started again when `program` has `changed`. Needs administrator
/// rights.
pub fn install(program: &Path, changed: bool) -> io::Result<()> {
    if let Some(svc) = installed(SERVICE_ALL_ACCESS)? {
        if changed {
            stop_and_wait(&svc)?;
        }
        // SAFETY: the handle is open with all rights; the command is
        // zero-terminated; null leaves a setting as it is.
        let done = unsafe {
            ChangeServiceConfigW(
                svc.0,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                service_command(program).as_ptr(),
                null(),
                null_mut(),
                null(),
                null(),
                null(),
                null(),
            )
        };
        if done == 0 {
            return Err(io::Error::last_os_error());
        }
        start_again_after_failures(&svc)?;
        return start_and_wait(&svc);
    }
    let svc = register(program)?;
    if let Err(e) = start_and_wait(&svc).and_then(|()| start_again_after_failures(&svc)) {
        // A service that cannot start is not left behind.
        let _ = stop_and_wait(&svc);
        // SAFETY: the handle is open with all rights.
        unsafe { DeleteService(svc.0) };
        return Err(e);
    }
    Ok(())
}

/// Stops the service, waits until it has stopped, and removes it. Its
/// folders stay. Needs administrator rights. Fine if it is not installed.
pub fn uninstall() -> io::Result<()> {
    let Some(svc) = installed(SERVICE_STOP | SERVICE_QUERY_STATUS | DELETE)? else {
        return Ok(());
    };
    stop_and_wait(&svc)?;
    // SAFETY: the handle is open with DELETE access.
    if unsafe { DeleteService(svc.0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Writes an error to the Windows event log (Event Viewer, Windows Logs,
/// Application, source "CenterSearch Access"): a service has no console to
/// print to.
/// Failures are ignored; there is nowhere left to report them.
pub fn report_failure(message: &str) {
    let source = wide(OsStr::new(SERVICE_NAME));
    let text = wide(OsStr::new(message));
    // SAFETY: both strings are zero-terminated and live through the
    // calls; the handle is closed once.
    unsafe {
        let h = RegisterEventSourceW(null(), source.as_ptr());
        if h.is_null() {
            return;
        }
        let strings = [text.as_ptr()];
        ReportEventW(
            h,
            EVENTLOG_ERROR_TYPE,
            0,
            0,
            null_mut(),
            1,
            0,
            strings.as_ptr(),
            null(),
        );
        DeregisterEventSource(h);
    }
}
