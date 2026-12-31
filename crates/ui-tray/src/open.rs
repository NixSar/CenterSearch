//! Opening a file or folder with the program the system has for it, as a
//! double-click in the file manager would. The window never waits for it.

use std::io;
use std::path::PathBuf;

/// Opens `path` without holding up the caller, then calls `done` with the
/// outcome, from another thread.
pub fn start(path: PathBuf, done: impl FnOnce(io::Result<()>) + Send + 'static) {
    imp::start(path, Box::new(done));
}

/// Shows the folder that holds `path`: on Windows in Explorer with `path`
/// selected, on Linux by opening the folder. Calls `done` like [`start`].
pub fn show_in_folder(path: PathBuf, done: impl FnOnce(io::Result<()>) + Send + 'static) {
    imp::show_in_folder(path, Box::new(done));
}

/// Runs a program that opens a window and calls `done` like [`start`].
#[cfg(not(windows))]
pub(crate) fn run(
    command: &mut std::process::Command,
    done: impl FnOnce(io::Result<()>) + Send + 'static,
) {
    imp::run(command, Box::new(done));
}

type Done = Box<dyn FnOnce(io::Result<()>) + Send>;

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use super::*;

    /// On a short-lived thread of its own: the program that opens the file
    /// can take a while to answer, and the window keeps drawing meanwhile.
    pub(super) fn start(path: PathBuf, done: Done) {
        use std::sync::{Arc, Mutex};
        // Shared, so the outcome is still told when no thread can be made.
        let done = Arc::new(Mutex::new(Some(done)));
        let on_thread = done.clone();
        let spawned = std::thread::Builder::new()
            .name("open-file".into())
            .spawn(move || {
                let outcome = open(&path);
                if let Some(d) = on_thread.lock().ok().and_then(|mut d| d.take()) {
                    d(outcome);
                }
            });
        if let Err(e) = spawned
            && let Some(d) = done.lock().ok().and_then(|mut d| d.take())
        {
            d(Err(e));
        }
    }

    /// The item itself is handed over, not its name: by its name Windows
    /// would start "thing.cmd" for a folder or file "thing" beside it.
    fn open(path: &std::path::Path) -> io::Result<()> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::ERROR_CANCELLED;
        use windows_sys::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
        };
        use windows_sys::Win32::UI::Shell::{
            ILFree, SEE_MASK_IDLIST, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SHParseDisplayName,
            ShellExecuteExW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let verb: Vec<u16> = "open".encode_utf16().chain([0]).collect();
        // Microsoft's documentation for ShellExecute asks for COM to be set
        // up on the calling thread this way first.
        // SAFETY: called once on this thread, with no reserved pointer.
        let com = unsafe {
            CoInitializeEx(
                std::ptr::null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            )
        };
        let mut item = std::ptr::null_mut();
        // SAFETY: the name ends in a zero; `item` receives a list that is
        // freed below.
        let found = unsafe {
            SHParseDisplayName(
                wide.as_ptr(),
                std::ptr::null_mut(),
                &mut item,
                0,
                std::ptr::null_mut(),
            )
        };
        let mut opened = Err(io::Error::from_raw_os_error(found));
        if found >= 0 && !item.is_null() {
            let mut info = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_IDLIST | SEE_MASK_NOASYNC,
                lpVerb: verb.as_ptr(),
                lpIDList: item.cast(),
                nShow: SW_SHOWNORMAL,
                ..Default::default()
            };
            // SAFETY: the verb ends in a zero; it and the item live through
            // the call, and the item is freed once.
            unsafe {
                opened = match ShellExecuteExW(&mut info) {
                    0 => match io::Error::last_os_error() {
                        // Not opening it was the user's choice.
                        e if e.raw_os_error() == Some(ERROR_CANCELLED as i32) => Ok(()),
                        e => Err(e),
                    },
                    _ => Ok(()),
                };
                ILFree(item);
            }
        }
        if com >= 0 {
            // SAFETY: pairs the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        opened
    }

    /// Explorer from the Windows folder, never one found elsewhere, told to
    /// show the folder with the entry selected. A Windows path holds no
    /// quote, so the quoted path cannot end early.
    pub(super) fn show_in_folder(path: PathBuf, done: Done) {
        use std::os::windows::process::CommandExt;
        let outcome = explorer_argument(&path).and_then(|arg| {
            let explorer = crate::folders::windows_folder()?.join("explorer.exe");
            std::process::Command::new(explorer).raw_arg(arg).spawn()
        });
        match outcome {
            // Explorer hands the work to the running Explorer and ends; a
            // thread waits for it, so no finished process is left behind.
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                done(Ok(()));
            }
            Err(e) => done(Err(e)),
        }
    }

    pub(super) fn explorer_argument(path: &std::path::Path) -> io::Result<String> {
        let text = path
            .to_str()
            .ok_or_else(|| io::Error::other("the path is not valid text"))?;
        if text.contains('"') {
            return Err(io::Error::other("the path holds a quote"));
        }
        Ok(format!("/select,\"{text}\""))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn explorer_gets_the_path_quoted() {
            assert_eq!(
                explorer_argument(std::path::Path::new(r"C:\a b\c.txt")).unwrap(),
                r#"/select,"C:\a b\c.txt""#
            );
            assert!(explorer_argument(std::path::Path::new("C:\\a\"b")).is_err());
        }

        #[test]
        #[ignore = "opens windows: for the test VM"]
        fn an_item_opens_and_not_the_program_of_its_name() {
            let dir = test_folders::small()
                .join("unit")
                .join("ui-tray")
                .join("same-name");
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("thing")).unwrap();
            let ran = dir.join("ran.txt");
            let script = format!("@echo x> \"{}\"\r\n", ran.display());
            std::fs::write(dir.join("plain"), "text").unwrap();
            for name in ["thing.cmd", "thing.bat", "plain.cmd", "plain.bat"] {
                std::fs::write(dir.join(name), &script).unwrap();
            }
            open(&dir.join("thing")).unwrap();
            // Windows may ask what to open this one with, and wait.
            start(dir.join("plain"), Box::new(|_| ()));
            std::thread::sleep(std::time::Duration::from_secs(5));
            assert!(!ran.exists(), "the program ran");
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    /// `xdg-open` ends once the file is open, or with an error. On some
    /// desktops it stays as long as the program that opened it: after this
    /// long the file counts as open.
    const OPEN_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

    /// The file name goes in as one argument: no shell reads it.
    pub(super) fn start(path: PathBuf, done: Done) {
        run(std::process::Command::new("xdg-open").arg(&path), done);
    }

    /// Does not wait for the program: a thread does, which tells the
    /// outcome and leaves no finished process behind.
    pub(super) fn run(command: &mut std::process::Command, done: Done) {
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => return done(Err(e)),
        };
        std::thread::spawn(move || {
            let since = std::time::Instant::now();
            let ended = loop {
                match child.try_wait() {
                    Ok(None) if since.elapsed() < OPEN_AFTER => {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                    ended => break ended,
                }
            };
            done(match ended {
                Ok(Some(status)) if !status.success() => {
                    Err(io::Error::other("no program could open it"))
                }
                Ok(_) => Ok(()),
                Err(e) => Err(e),
            });
            let _ = child.wait();
        });
    }

    /// Linux file managers have no common way to select an entry, so the
    /// folder that holds it is opened.
    pub(super) fn show_in_folder(path: PathBuf, done: Done) {
        match path.parent() {
            Some(folder) => start(folder.to_path_buf(), done),
            None => done(Err(io::Error::other("the entry has no folder"))),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_failed_open_is_told() {
            for (program, opened) in [("true", true), ("false", false), ("cs-none", false)] {
                let (tell, told) = std::sync::mpsc::channel();
                let mut command = std::process::Command::new(program);
                run(&mut command, Box::new(move |o| tell.send(o).unwrap()));
                assert_eq!(told.recv().unwrap().is_ok(), opened, "{program}");
            }
        }
    }
}
