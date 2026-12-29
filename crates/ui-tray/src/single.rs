//! One tray app per user: a second start wakes the running one, which
//! brings its window to the front, and ends.
//!
//! Windows: a named event in the user's own session. Linux: a socket file
//! and a lock file in the user's runtime folder, which only the user can
//! reach.

use std::io;

/// The name both copies use.
pub const NAME: &str = "CenterSearch.Tray";

pub enum Claim {
    /// This is the only copy. `wake` runs, on a thread of its own, each
    /// time another copy starts. Kept for as long as the program runs.
    First(Guard),
    /// Another copy runs; it has been woken.
    Running,
}

/// Holds the claim; the program keeps it until it ends.
pub struct Guard {
    _inner: imp::Guard,
}

/// Claims `name` for this program, or wakes the copy that holds it.
pub fn claim(name: &str, wake: impl Fn() + Send + 'static) -> io::Result<Claim> {
    Ok(match imp::claim(name, Box::new(wake))? {
        Some(inner) => Claim::First(Guard { _inner: inner }),
        None => Claim::Running,
    })
}

type Wake = Box<dyn Fn() + Send>;

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, INFINITE, SetEvent, WaitForSingleObject,
    };

    use super::Wake;

    /// The event's handle, kept open by the thread waiting on it until the
    /// guard goes: another copy can then be the only one, also while this
    /// program still finishes its work.
    pub struct Guard {
        event: isize,
        given_up: Arc<AtomicBool>,
        waiting: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            self.given_up.store(true, Ordering::SeqCst);
            // SAFETY: the thread closes the handle only after this.
            unsafe { SetEvent(self.event as _) };
            if let Some(t) = self.waiting.take() {
                let _ = t.join();
            }
        }
    }

    pub fn claim(name: &str, wake: Wake) -> io::Result<Option<Guard>> {
        // "Local\": only programs in this user's session see the name.
        let wide: Vec<u16> = format!("Local\\{name}").encode_utf16().chain([0]).collect();
        // SAFETY: no security attributes; the name ends in a zero and lives
        // through the call. Auto-reset, not signalled.
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, wide.as_ptr()) };
        if handle.is_null() {
            let e = io::Error::last_os_error();
            // The name is there and may not be opened: a copy with more
            // rights (started as administrator) runs. It cannot be woken.
            if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
                return Ok(None);
            }
            return Err(e);
        }
        // SAFETY: reads the error of the call just made, on this thread.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // This copy was just started by the user, so it may hand the
            // right to come to the front on to the running copy.
            // SAFETY: `handle` is the event just opened; closed once.
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
                    windows_sys::Win32::UI::WindowsAndMessaging::ASFW_ANY,
                );
                SetEvent(handle);
                CloseHandle(handle);
            }
            return Ok(None);
        }
        let raw = handle as isize;
        let given_up = Arc::new(AtomicBool::new(false));
        let ends = given_up.clone();
        let waiting = std::thread::Builder::new()
            .name("single-copy".into())
            .spawn(move || {
                loop {
                    // SAFETY: only this thread closes the handle, below.
                    unsafe { WaitForSingleObject(raw as _, INFINITE) };
                    if ends.load(Ordering::SeqCst) {
                        break;
                    }
                    wake();
                }
                // SAFETY: closed once, and not used after.
                unsafe { CloseHandle(raw as _) };
            })?;
        Ok(Some(Guard {
            event: raw,
            given_up,
            waiting: Some(waiting),
        }))
    }
}

#[cfg(not(windows))]
mod imp {
    use std::fs::{File, TryLockError};
    use std::io;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::{Duration, Instant};

    use super::Wake;

    /// The lock on `<name>.lock`, held until the program ends.
    pub struct Guard(#[allow(dead_code)] File);

    /// How long a later copy waits for the lock holder to listen.
    const LISTEN_WAIT: Duration = Duration::from_secs(2);

    /// The copy holding the lock on `<name>.lock` owns the socket file
    /// `<name>`; the system frees the lock when that copy ends. Only the
    /// holder removes a socket file left by a copy that ended.
    pub fn claim(name: &str, wake: Wake) -> io::Result<Option<Guard>> {
        let path = crate::window_link::runtime_file(name)?;
        let lock = File::create(crate::window_link::runtime_file(&format!("{name}.lock"))?)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                // Another copy runs: wake it once it listens.
                let until = Instant::now() + LISTEN_WAIT;
                loop {
                    match UnixStream::connect(&path) {
                        Ok(_) => return Ok(None),
                        // It holds the lock, so it runs, but cannot be woken.
                        Err(_) if Instant::now() >= until => return Ok(None),
                        Err(_) => std::thread::sleep(Duration::from_millis(50)),
                    }
                }
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let listener = UnixListener::bind(&path)?;
        std::thread::Builder::new()
            .name("single-copy".into())
            .spawn(move || {
                // A wake only brings the window to the front, so any
                // connection may give it.
                for stream in listener.incoming() {
                    if stream.is_ok() {
                        wake();
                    }
                }
            })?;
        Ok(Some(Guard(lock)))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn second_claim_wakes_the_first() {
        let name = format!("CenterSearch.Test.{}", std::process::id());
        let (tx, rx) = mpsc::channel();
        let first = claim(&name, move || {
            let _ = tx.send(());
        })
        .unwrap();
        assert!(matches!(first, Claim::First(_)));
        let second = claim(&name, || panic!("the second copy is never woken")).unwrap();
        assert!(matches!(second, Claim::Running));
        rx.recv_timeout(Duration::from_secs(5))
            .expect("the first copy was woken");
        #[cfg(not(windows))]
        for file in [name.clone(), format!("{name}.lock")] {
            let _ = std::fs::remove_file(crate::window_link::runtime_file(&file).unwrap());
        }
    }

    /// Once the claim is given up, the next copy is the only one.
    #[test]
    fn a_claim_given_up_is_free() {
        let name = format!("CenterSearch.Test.Free.{}", std::process::id());
        let first = claim(&name, || panic!("not woken")).unwrap();
        assert!(matches!(first, Claim::First(_)));
        drop(first);
        let next = claim(&name, || {}).unwrap();
        assert!(matches!(next, Claim::First(_)));
        #[cfg(not(windows))]
        for file in [name.clone(), format!("{name}.lock")] {
            let _ = std::fs::remove_file(crate::window_link::runtime_file(&file).unwrap());
        }
    }

    /// An event nobody may open, as a normal copy sees the one of a copy
    /// started as administrator.
    #[cfg(windows)]
    #[test]
    #[allow(unsafe_code)]
    fn a_copy_that_cannot_be_reached_counts_as_running() {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::Security::{
            ACL, ACL_REVISION, InitializeAcl, InitializeSecurityDescriptor, SECURITY_ATTRIBUTES,
            SECURITY_DESCRIPTOR, SetSecurityDescriptorDacl,
        };
        use windows_sys::Win32::System::Threading::CreateEventW;

        let name = format!("CenterSearch.Test.Closed.{}", std::process::id());
        let wide: Vec<u16> = format!("Local\\{name}").encode_utf16().chain([0]).collect();
        // SAFETY: the structures live through the calls that use them; an
        // access list without entries lets nobody in.
        let event = unsafe {
            let mut acl: ACL = std::mem::zeroed();
            let mut rights: SECURITY_DESCRIPTOR = std::mem::zeroed();
            let to = (&raw mut rights).cast();
            assert_ne!(
                InitializeAcl(&mut acl, size_of::<ACL>() as u32, ACL_REVISION),
                0
            );
            assert_ne!(InitializeSecurityDescriptor(to, 1), 0);
            assert_ne!(SetSecurityDescriptorDacl(to, 1, &acl, 0), 0);
            let how = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: to,
                bInheritHandle: 0,
            };
            CreateEventW(&how, 0, 0, wide.as_ptr())
        };
        assert!(!event.is_null());
        let second = claim(&name, || {}).unwrap();
        assert!(matches!(second, Claim::Running));
        // SAFETY: made above, closed once.
        unsafe { CloseHandle(event) };
    }

    #[cfg(not(windows))]
    #[test]
    fn claim_is_a_socket_file_in_the_runtime_folder() {
        use std::os::unix::fs::FileTypeExt;

        let name = format!("centersearch-test-claim-{}", std::process::id());
        let path = crate::window_link::runtime_file(&name).unwrap();
        let _ = std::fs::remove_file(&path);
        let first = claim(&name, || {}).unwrap();
        assert!(matches!(first, Claim::First(_)));
        let kind = std::fs::metadata(&path).unwrap().file_type();
        assert!(kind.is_socket(), "the claim is a socket file");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(
            crate::window_link::runtime_file(&format!("{name}.lock")).unwrap(),
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn only_the_lock_holder_takes_the_socket_file() {
        let name = format!("centersearch-test-lock-{}", std::process::id());
        let path = crate::window_link::runtime_file(&name).unwrap();
        let lock_path = crate::window_link::runtime_file(&format!("{name}.lock")).unwrap();
        let _ = std::fs::remove_file(&path);
        // Another copy holds the lock and has not listened yet.
        let held = std::fs::File::create(&lock_path).unwrap();
        held.try_lock().unwrap();
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        let second = claim(&name, || {}).unwrap();
        assert!(
            matches!(second, Claim::Running),
            "the holder never listened"
        );
        assert!(path.exists(), "the socket file is left to the holder");
        drop(held);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&lock_path);
    }

    #[cfg(not(windows))]
    #[test]
    fn stale_socket_file_is_replaced() {
        let name = format!("centersearch-test-stale-{}", std::process::id());
        let path = crate::window_link::runtime_file(&name).unwrap();
        let _ = std::fs::remove_file(&path);
        // A copy that ended without removing its socket file.
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        let (tx, rx) = mpsc::channel();
        let first = claim(&name, move || {
            let _ = tx.send(());
        })
        .unwrap();
        assert!(
            matches!(first, Claim::First(_)),
            "the stale file is taken over"
        );
        let second = claim(&name, || panic!("the second copy is never woken")).unwrap();
        assert!(matches!(second, Claim::Running));
        rx.recv_timeout(Duration::from_secs(5))
            .expect("the first copy was woken");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(
            crate::window_link::runtime_file(&format!("{name}.lock")).unwrap(),
        );
    }
}
