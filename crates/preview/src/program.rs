//! Starting `centersearch-preview` as this account, and ending it.

use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use crate::{Ask, Told, read, write};

/// Told when the program ends before it has told a reason.
pub const STOPPED: &str =
    "This file cannot be shown: it is damaged or needs more memory than there is.";

/// The program's place in the folder `preview` beside the program at `me`.
pub fn place(me: &Path) -> PathBuf {
    let name = if cfg!(windows) {
        "centersearch-preview.exe"
    } else {
        "centersearch-preview"
    };
    let folder = me.parent().unwrap_or(Path::new("."));
    folder.join("preview").join(name)
}

/// The started process, shared with the threads that serve it.
#[derive(Default)]
struct Running {
    child: Option<Child>,
    /// No longer wanted: a start under way is taken back.
    over: bool,
}

/// One file's program. Dropped, the program ends.
pub struct Program {
    asks: Sender<(Ask, Vec<u8>)>,
    told: Receiver<(Told, Vec<u8>)>,
    running: Arc<Mutex<Running>>,
}

fn lock(running: &Mutex<Running>) -> MutexGuard<'_, Running> {
    running.lock().unwrap_or_else(PoisonError::into_inner)
}

fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

impl Program {
    /// Starts the program at `path` without waiting for it. `wake` is
    /// called whenever something was told.
    pub fn start(path: PathBuf, wake: impl Fn() + Send + 'static) -> Self {
        let (asks, asked) = mpsc::channel::<(Ask, Vec<u8>)>();
        let (tell, told) = mpsc::channel();
        let running = Arc::new(Mutex::new(Running::default()));
        let shared = Arc::clone(&running);
        let run = move || {
            let say = |told: Told, bytes: Vec<u8>| {
                let heard = tell.send((told, bytes)).is_ok();
                if heard {
                    wake();
                }
                heard
            };
            if lock(&shared).over {
                return;
            }
            // Not under the lock, which the window takes to end it: making
            // a process can take long.
            let mut child = match command(&path).spawn() {
                Ok(child) => child,
                Err(e) => {
                    let why = format!(
                        "The preview program could not be started: {e}. Install CenterSearch again."
                    );
                    say(Told::Failed(why), Vec::new());
                    return;
                }
            };
            let (input, output) = (child.stdin.take(), child.stdout.take());
            let over = {
                let mut running = lock(&shared);
                running.child = Some(child);
                running.over
            };
            if over {
                end(&shared);
                return;
            }
            if let (Some(mut input), Some(output)) = (input, output) {
                let writer = thread::Builder::new()
                    .name("preview-asks".into())
                    .spawn(move || {
                        while let Ok((ask, bytes)) = asked.recv() {
                            if write(&mut input, &ask, &bytes).is_err() {
                                return;
                            }
                        }
                    });
                let mut output = BufReader::new(output);
                let mut over = writer.is_err();
                while !over && let Ok((told, bytes)) = read::<Told>(&mut output) {
                    // After either the program has nothing left to do.
                    over = matches!(told, Told::Failed(_) | Told::NotText);
                    if !say(told, bytes) {
                        break;
                    }
                }
                if !over {
                    say(Told::Failed(STOPPED.into()), Vec::new());
                }
            }
            end(&shared);
        };
        let started = thread::Builder::new().name("preview".into()).spawn(run);
        drop(started);
        Self {
            asks,
            told,
            running,
        }
    }

    pub fn ask(&self, ask: Ask) {
        self.ask_with(ask, Vec::new());
    }

    /// [`Program::ask`] with the bytes that come with the message.
    pub fn ask_with(&self, ask: Ask, bytes: Vec<u8>) {
        let _ = self.asks.send((ask, bytes));
    }

    /// What was told since the last call, one at a time.
    pub fn told(&self) -> Option<(Told, Vec<u8>)> {
        self.told.try_recv().ok()
    }
}

/// Ends the process and lets the system forget it.
fn end(running: &Mutex<Running>) {
    let child = {
        let mut running = lock(running);
        running.over = true;
        running.child.take()
    };
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for Program {
    /// Ends the program without waiting for it: its thread does.
    fn drop(&mut self) {
        let mut running = lock(&self.running);
        running.over = true;
        if let Some(child) = &mut running.child {
            let _ = child.kill();
        }
    }
}
