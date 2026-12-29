//! Windows: what the installed window program does about the service beside
//! it. It starts the service when that does not run, and asks an
//! administrator to let paired computers through Windows' firewall.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr::null_mut;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, GetExitCodeProcess, INFINITE, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};

/// How often it looks whether the service runs.
const LOOK: Duration = Duration::from_secs(60);

fn beside(name: &str) -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(name))
}

/// Starts the installed service while this program runs, whenever it does not
/// run itself. The service program starts nothing when it is not installed.
pub fn keep_service_running() {
    let _ = thread::Builder::new()
        .name("service-start".into())
        .spawn(|| {
            loop {
                let held = channel::default_name().and_then(|name| channel::is_held(&name));
                if let (Ok(false), Ok(program)) = (held, beside("centersearch-service.exe")) {
                    let _ = Command::new(program)
                        .arg("start")
                        .creation_flags(CREATE_NO_WINDOW)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
                thread::sleep(LOOK);
            }
        });
}

/// What Settings > Network knows about the firewall.
#[derive(Default)]
pub enum Firewall {
    #[default]
    NotAsked,
    Asking(Receiver<Result<bool, String>>),
    /// Whether paired computers are let in, or why the last try failed.
    Told(Result<bool, String>),
}

impl Firewall {
    /// Asks Windows, once, and takes the answer when it is there.
    pub fn look(&mut self, wake: impl Fn() + Send + 'static) {
        match self {
            Self::NotAsked => self.ask(|| Ok(is_allowed()), wake),
            Self::Asking(answer) => {
                if let Ok(answer) = answer.try_recv() {
                    *self = Self::Told(answer);
                }
            }
            Self::Told(_) => {}
        }
    }

    /// Has an administrator let paired computers in.
    pub fn allow(&mut self, wake: impl Fn() + Send + 'static) {
        self.ask(
            || match allow() {
                Ok(()) => Ok(is_allowed()),
                Err(e) if e.raw_os_error() == Some(ERROR_CANCELLED as i32) => Ok(false),
                Err(e) => Err(format!("Windows Firewall could not be changed: {e}. You can allow centersearch-service.exe there yourself.")),
            },
            wake,
        );
    }

    fn ask(
        &mut self,
        work: impl FnOnce() -> Result<bool, String> + Send + 'static,
        wake: impl Fn() + Send + 'static,
    ) {
        let (tell, answer) = mpsc::channel();
        *self = Self::Asking(answer);
        let _ = thread::Builder::new()
            .name("firewall".into())
            .spawn(move || {
                let _ = tell.send(work());
                wake();
            });
    }
}

fn is_allowed() -> bool {
    channel::current_user().is_ok_and(|user| access::firewall::is_allowed(&user))
}

fn allow() -> io::Result<()> {
    let user = channel::current_user()?;
    let service = beside("centersearch-service.exe")?;
    let mut args = OsString::from(format!("allow-network {user} \""));
    args.push(service);
    args.push("\"");
    as_administrator(&beside("centersearch-access.exe")?, &args)
}

/// Runs `program` once an administrator agreed, and waits until it has ended.
#[allow(unsafe_code)]
fn as_administrator(program: &Path, args: &OsStr) -> io::Result<()> {
    let wide = |s: &OsStr| -> Vec<u16> { s.encode_wide().chain(Some(0)).collect() };
    let (verb, program, args) = (
        wide(OsStr::new("runas")),
        wide(program.as_os_str()),
        wide(args),
    );
    let mut how = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: verb.as_ptr(),
        lpFile: program.as_ptr(),
        lpParameters: args.as_ptr(),
        hProcess: null_mut(),
        ..Default::default()
    };
    // SAFETY: the texts end in a zero and live through the call; the process
    // handle it gives is waited for and closed once.
    let code = unsafe {
        if ShellExecuteExW(&mut how) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut code = 1;
        WaitForSingleObject(how.hProcess, INFINITE);
        GetExitCodeProcess(how.hProcess, &mut code);
        CloseHandle(how.hProcess);
        code
    };
    match code {
        0 => Ok(()),
        _ => Err(io::Error::other("it did not accept the rule")),
    }
}
