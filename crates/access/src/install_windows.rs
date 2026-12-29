//! Installs and removes the access service on Windows. Run with administrator
//! rights, for one user at a time: the service is there as long as one user
//! needs it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use channel::{Callers, Listener};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_Windows,
};

use crate::key::OwnKey;
use crate::list::{List, is_user};
use crate::server::Server;
use crate::sys::{
    account, delete, is_private, key, known_folder, manager, patiently, private_folder, start,
    worker,
};
use crate::version::older;
use crate::{NAME, firewall};

const FOLDER: &str = "CenterSearch Access";

fn program() -> io::Result<PathBuf> {
    let folder = known_folder(&FOLDERID_ProgramFiles, None)?.join(FOLDER);
    Ok(folder.join("centersearch-access.exe"))
}

/// The service's own files, which only the system and administrators open.
struct Data(PathBuf);

impl Data {
    fn here() -> io::Result<Self> {
        Ok(Self(
            known_folder(&FOLDERID_ProgramData, None)?.join(FOLDER),
        ))
    }

    /// The users allowed.
    fn users(&self) -> List {
        List::new(self.0.join("users"))
    }

    /// Users who may be started without a sign-in only since the
    /// installation.
    fn given(&self) -> List {
        List::new(self.0.join("started"))
    }

    fn key(&self) -> PathBuf {
        self.0.join("key.sealed")
    }
}

/// An account that is there.
fn checked(user: &str) -> io::Result<()> {
    if !is_user(user) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a user"));
    }
    account::Sid::of(user)?.name().map(drop)
}

/// Puts this program in the service's folder, unless a newer one is there;
/// whether it was put there.
fn put_program(to: &Path) -> io::Result<bool> {
    let own = fs::read(std::env::current_exe()?)?;
    let there = Command::new(to).arg("version").env_clear().output();
    let there = there.map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
    let newer = there.is_ok_and(|there| older(env!("CARGO_PKG_VERSION"), &there));
    if newer || fs::read(to).ok().as_ref() == Some(&own) {
        return Ok(false);
    }
    if let Some(folder) = to.parent() {
        fs::create_dir_all(folder)?;
    }
    let new = to.with_extension("new");
    fs::write(&new, own)?;
    let put = manager::stop().and_then(|()| patiently(|| fs::rename(&new, to)));
    if let Err(e) = put {
        // The one that is there goes on for its users.
        let _ = fs::remove_file(&new);
        if to.exists() {
            let _ = manager::install(to, false);
        }
        return Err(e);
    }
    Ok(true)
}

/// Installs the service, or brings it up to date, and allows `user`, whose
/// CenterSearch is `centersearch`. With `replace_older` a CenterSearch
/// installed for the whole computer is removed first.
pub fn install(user: &str, centersearch: &Path, replace_older: bool) -> io::Result<()> {
    checked(user)?;
    if !crate::place::plain(centersearch) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "CenterSearch is not on a drive of this computer",
        ));
    }
    if replace_older {
        crate::older::remove()?;
    }
    let data = Data::here()?;
    private_folder(&data.0)?;
    let program = program()?;
    let changed = put_program(&program)?;
    data.users().add(user)?;
    manager::install(&program, changed)?;
    // Settings show it and offer it again.
    if let Err(e) = firewall::allow(user, centersearch) {
        manager::report_failure(&format!(
            "Paired computers are not let through Windows' firewall: {e}"
        ));
    }
    Ok(())
}

/// Takes `user` off the list, and the whole service away after the last.
pub fn remove(user: &str) -> io::Result<()> {
    if !is_user(user) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a user"));
    }
    firewall::forget(user);
    let data = Data::here()?;
    let program = program()?;
    // Nothing is read or written in a folder another account could have put
    // there: the service has none of its own then.
    if !is_private(&data.0) {
        manager::uninstall()?;
        return delete(program.parent().unwrap_or(&program));
    }
    let given = data.given();
    if given.allows(user) {
        // An account deleted since has nothing left to take back.
        if checked(user).is_ok() {
            account::batch_right(user, false)?;
        }
        given.remove(user)?;
    }
    if data.users().remove(user)? > 0 {
        return Ok(());
    }
    // With nobody on the list it takes its keys out of the security chip
    // when it stops: only the system account opens them.
    manager::uninstall()?;
    delete(program.parent().unwrap_or(&program))?;
    delete(&data.0)
}

/// Whether the service is installed and runs.
pub fn runs() -> bool {
    manager::runs()
}

/// What the service manager starts.
pub fn serve() -> io::Result<()> {
    manager::run_as_service(|| match answer() {
        Ok(()) => 0,
        Err(e) => {
            manager::report_failure(&format!("CenterSearch Access could not start: {e}"));
            1
        }
    })
}

fn answer() -> io::Result<()> {
    let data = Data::here()?;
    private_folder(&data.0)?;
    let listener = Listener::bind(NAME, Callers::AnyAccount)?;
    let vault = Box::new(OwnKey::new(&key::service_key(&data.key())?)?);
    let windows = known_folder(&FOLDERID_Windows, None)?;
    let system = windows.ancestors().last().unwrap_or(&windows);
    let stop = Arc::new(AtomicBool::new(false));
    let (users, given) = (data.users(), data.given());
    let server = Server {
        system: system.to_path_buf(),
        allows: Box::new({
            let users = users.clone();
            move |user| users.allows(user)
        }),
        vault,
        start: Box::new({
            let given = given.clone();
            move |user| start::start(user, &given)
        }),
        plugin: Box::new(worker::start),
        stop: stop.clone(),
    };
    manager::report_running();
    let done = thread::scope(|s| {
        s.spawn(|| start_all(&users, &given));
        s.spawn(|| {
            while !manager::is_stopping() {
                thread::sleep(Duration::from_millis(100));
            }
            stop.store(true, Ordering::SeqCst);
            Listener::wake(NAME);
        });
        server.run(&listener)
    });
    if users.users().is_ok_and(|all| all.is_empty()) {
        key::forget();
    }
    done
}

/// Starts the CenterSearch of every user allowed.
fn start_all(users: &List, given: &List) {
    for user in users.users().unwrap_or_default() {
        if manager::is_stopping() {
            return;
        }
        if let Err(e) = start::start(&user, given)
            // Allowed before its files are in place.
            && e.kind() != io::ErrorKind::NotFound
        {
            manager::report_failure(&format!("CenterSearch of {user} could not be started: {e}"));
        }
    }
}
