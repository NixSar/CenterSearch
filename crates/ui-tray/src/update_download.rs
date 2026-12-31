//! Downloading the installer of a newer version, on a click in Settings >
//! About, and opening it. The system's own `curl` gets it from the release
//! on GitHub. It is opened only when its checksum is the one the release
//! names, and as by hand: the user decides in it what is installed.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::{open, unfinished, updates};

const SUMS: &str = "SHA256SUMS.txt";
/// The list of checksums has one short line for each file of a release.
const MAX_SUMS: usize = 64 * 1024;

/// Where the files of the releases are, each below its tag, and what `curl`
/// may use to get them.
struct Releases<'a> {
    address: &'a str,
    protocols: &'a str,
}

const GITHUB: Releases<'static> = Releases {
    address: "https://github.com/NixSar/CenterSearch/releases/download",
    protocols: "=https",
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failed {
    Download,
    Damaged,
    Save,
    Open,
}

impl Failed {
    pub fn text(self) -> &'static str {
        match self {
            Self::Download => "The download failed. Check the internet connection, then try again.",
            Self::Damaged => "The downloaded file is damaged. Try again.",
            Self::Save => {
                "The installer could not be saved. Check the free space on the drive, then try again."
            }
            Self::Open => "The installer could not be opened. Try again.",
        }
    }
}

/// How a download ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// The installer is open.
    Opened,
    Cancelled,
    Failed(Failed),
}

/// The file of a release that installs `version` here; `None` where a
/// release has none for the system.
pub fn installer(version: &str) -> Option<String> {
    if cfg!(all(windows, target_arch = "x86_64")) {
        Some(format!("CenterSearch-{version}-windows-x64.exe"))
    } else if cfg!(all(windows, target_arch = "aarch64")) {
        Some(format!("CenterSearch-{version}-windows-arm64.exe"))
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some(format!("centersearch-{version}-linux-x64.tar.gz"))
    } else {
        None
    }
}

/// What the window and the thread that downloads both know.
#[derive(Default)]
struct Shared {
    percent: AtomicU8,
    cancelled: AtomicBool,
    curl: Mutex<Option<Child>>,
}

impl Shared {
    fn curl(&self) -> MutexGuard<'_, Option<Child>> {
        self.curl.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(curl) = self.curl().as_mut() {
            let _ = curl.kill();
        }
    }
}

/// A download that runs.
pub struct Download {
    pub version: String,
    shared: Arc<Shared>,
    ended: Receiver<Ended>,
}

impl Download {
    /// Begins on a thread of its own. `wake` is called when there is
    /// something new to show.
    pub fn start(version: &str, wake: impl Fn() + Send + 'static) -> io::Result<Self> {
        Self::with(version, wake, run)
    }

    fn with(
        version: &str,
        wake: impl Fn() + Send + 'static,
        run: impl FnOnce(&str, &Shared, &dyn Fn()) -> Ended + Send + 'static,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let (tell, ended) = mpsc::channel();
        let (own, wanted) = (shared.clone(), version.to_owned());
        let work = unfinished::begin();
        std::thread::Builder::new()
            .name("update-download".into())
            .spawn(move || {
                let _work = work;
                let _ = tell.send(run(&wanted, &own, &wake));
                wake();
            })?;
        Ok(Self {
            version: version.to_owned(),
            shared,
            ended,
        })
    }

    pub fn percent(&self) -> u8 {
        self.shared.percent.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.shared.cancel();
    }

    /// How it ended; `None` while it runs.
    pub fn ended(&self) -> Option<Ended> {
        match self.ended.try_recv() {
            Ok(ended) => Some(ended),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Ended::Failed(Failed::Download)),
        }
    }
}

impl Drop for Download {
    /// On Windows the window goes only when CenterSearch is quit. On Linux it
    /// also goes when it is hidden: there the download runs to its end.
    fn drop(&mut self) {
        if cfg!(windows) {
            self.cancel();
        }
    }
}

fn run(version: &str, shared: &Shared, wake: &dyn Fn()) -> Ended {
    let Some(name) = installer(version) else {
        return Ended::Failed(Failed::Download);
    };
    let Some(curl) = updates::curl() else {
        return Ended::Failed(Failed::Download);
    };
    let Ok(folder) = kept_in().and_then(|all| {
        clear(&all, |_| true);
        new_folder(&all, version)
    }) else {
        return Ended::Failed(Failed::Save);
    };
    let get = Get {
        curl: &curl,
        releases: &GITHUB,
        shared,
        wake,
    };
    let done = get
        .installer(version, &name, &folder)
        .and_then(|file| open_installer(&file, shared));
    ended(done, shared, &folder)
}

/// What was downloaded stays only for an installer that is open.
fn ended(done: Result<(), Failed>, shared: &Shared, folder: &Path) -> Ended {
    let Err(why) = done else {
        return Ended::Opened;
    };
    let _ = fs::remove_dir_all(folder);
    match shared.is_cancelled() {
        true => Ended::Cancelled,
        false => Ended::Failed(why),
    }
}

/// The folder of all downloads. Not in the data folder: the installer
/// deletes that one when the choice is changed.
fn kept_in() -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        Ok(crate::folders::user_temp()?.join("CenterSearch update"))
    }
    #[cfg(not(windows))]
    {
        Ok(crate::folders::home()?.join(".cache/centersearch/update"))
    }
}

/// Each download has a folder of its own, as an installer may still be open
/// in an earlier one.
fn new_folder(all: &Path, version: &str) -> io::Result<PathBuf> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let folder = all.join(format!("{version}-{}", now.map_or(0, |d| d.as_nanos())));
    fs::create_dir_all(all)?;
    fs::create_dir(&folder)?;
    Ok(folder)
}

/// The version in the name of a folder that [`new_folder`] made.
fn version_of(folder: &str) -> Option<&str> {
    let (version, number) = folder.split_once('-')?;
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    (digits(number) && version.split('.').all(digits)).then_some(version)
}

/// Deletes the downloads of the versions that `goes` names. One whose
/// installer is open stays, and so does all that is no download.
fn clear(all: &Path, goes: impl Fn(&str) -> bool) {
    for item in fs::read_dir(all).into_iter().flatten().flatten() {
        let name = item.file_name();
        let version = name.to_str().and_then(version_of);
        if version.is_some_and(&goes) && !is_open(&item.path()) {
            let _ = fs::remove_dir_all(item.path());
        }
    }
    // Only once it is empty.
    let _ = fs::remove_dir(all);
}

/// Windows itself does not delete a program that runs.
#[cfg(windows)]
fn is_open(_folder: &Path) -> bool {
    false
}

/// Whether a program in the folder runs.
#[cfg(not(windows))]
fn is_open(folder: &Path) -> bool {
    let all = fs::read_dir("/proc").into_iter().flatten().flatten();
    all.filter_map(|process| fs::read_link(process.path().join("exe")).ok())
        .any(|program| program.starts_with(folder))
}

/// Deletes what an update left: downloads no newer than this program. Called
/// when CenterSearch starts.
pub fn clear_installed() {
    let _ = std::thread::Builder::new()
        .name("update-clear".into())
        .spawn(|| {
            if let Ok(all) = kept_in() {
                clear(&all, |version| !updates::is_newer(version));
            }
        });
}

/// Gets files of a release.
struct Get<'a> {
    curl: &'a Path,
    releases: &'a Releases<'a>,
    shared: &'a Shared,
    wake: &'a dyn Fn(),
}

impl Get<'_> {
    /// Downloads the installer `name` into `folder` and checks it.
    fn installer(&self, version: &str, name: &str, folder: &Path) -> Result<PathBuf, Failed> {
        let address = |file: &str| format!("{}/v{version}/{file}", self.releases.address);
        let mut sums = Vec::new();
        self.run(&[&address(SUMS)], |bytes| {
            if sums.len() + bytes.len() > MAX_SUMS {
                return Err(Failed::Damaged);
            }
            sums.extend_from_slice(bytes);
            Ok(())
        })?;
        let wanted = sum_of(&String::from_utf8_lossy(&sums), name).ok_or(Failed::Damaged)?;

        let from = address(name);
        let mut headers = Vec::new();
        let asked = self.run(&["--head", &from], |bytes| {
            headers.extend_from_slice(bytes);
            Ok(())
        });
        // Only the percentage needs the size: without it the download goes on.
        let size = match asked {
            Ok(()) => size_in(&String::from_utf8_lossy(&headers)),
            Err(why) if self.shared.is_cancelled() => return Err(why),
            Err(_) => None,
        };

        let to = folder.join(name);
        let mut file = File::create_new(&to).map_err(|_| Failed::Save)?;
        let (mut got, mut sum) = (0u64, Sha256::new());
        self.run(&[&from], |bytes| {
            file.write_all(bytes).map_err(|_| Failed::Save)?;
            sum.update(bytes);
            got += bytes.len() as u64;
            self.show(got, size);
            Ok(())
        })?;
        match sum.finalize()[..] == wanted {
            true => Ok(to),
            false => Err(Failed::Damaged),
        }
    }

    fn show(&self, got: u64, size: Option<u64>) {
        let Some(size) = size.filter(|size| *size > 0) else {
            return;
        };
        let percent = (got.saturating_mul(100) / size).min(100) as u8;
        if self.shared.percent.swap(percent, Ordering::Relaxed) != percent {
            (self.wake)();
        }
    }

    /// Runs `curl` and gives what it writes to `take`, piece by piece.
    fn run(
        &self,
        args: &[&str],
        mut take: impl FnMut(&[u8]) -> Result<(), Failed>,
    ) -> Result<(), Failed> {
        let mut curl = Command::new(self.curl);
        // `-q` first: no settings file of the user's is read.
        curl.args(["-q", "--silent", "--fail", "--location"])
            .args(["--proto", self.releases.protocols])
            .args(["--proto-redir", self.releases.protocols])
            // One that stands still ends; a slow one goes on.
            .args(["--connect-timeout", "20"])
            .args(["--speed-limit", "1", "--speed-time", "30"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        updates::without_console(&mut curl);
        let mut curl = curl.spawn().map_err(|_| Failed::Download)?;
        let out = curl.stdout.take();
        *self.shared.curl() = Some(curl);
        // Cancelled right before: there was no curl to end.
        if self.shared.is_cancelled() {
            self.shared.cancel();
        }
        let read = out.map_or(Err(Failed::Download), |out| pieces(out, &mut take));
        let Some(mut curl) = self.shared.curl().take() else {
            return Err(Failed::Download);
        };
        if read.is_err() {
            let _ = curl.kill();
        }
        let ended = curl.wait();
        read?;
        match ended {
            Ok(status) if status.success() && !self.shared.is_cancelled() => Ok(()),
            _ => Err(Failed::Download),
        }
    }
}

fn pieces(
    mut from: impl Read,
    take: &mut impl FnMut(&[u8]) -> Result<(), Failed>,
) -> Result<(), Failed> {
    let mut piece = vec![0; 64 * 1024];
    loop {
        match from.read(&mut piece) {
            Ok(0) => return Ok(()),
            Ok(n) => take(&piece[..n])?,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err(Failed::Download),
        }
    }
}

/// The checksum of the file `name` in a list as `sha256sum` writes it.
fn sum_of(list: &str, name: &str) -> Option<[u8; 32]> {
    let digits = list.lines().find_map(|line| {
        let (sum, file) = line.split_once(' ')?;
        // A space or, for a file read as it is, a star comes before the name.
        (file.strip_prefix([' ', '*'])?.trim_end() == name).then_some(sum)
    })?;
    if digits.len() != 64 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut sum = [0; 32];
    for (at, byte) in sum.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digits[at * 2..at * 2 + 2], 16).ok()?;
    }
    Some(sum)
}

/// The size in the headers of the last answer; the ones before it only lead
/// there.
fn size_in(headers: &str) -> Option<u64> {
    let mut size = None;
    for line in headers.lines() {
        if line.starts_with("HTTP/") {
            size = None;
        } else if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            size = value.trim().parse().ok();
        }
    }
    size
}

/// Opens what was downloaded, as a double click does.
#[cfg(windows)]
fn open_installer(file: &Path, shared: &Shared) -> Result<(), Failed> {
    if shared.is_cancelled() {
        return Err(Failed::Open);
    }
    let (tell, told) = mpsc::channel();
    open::start(file.to_path_buf(), move |outcome| {
        let _ = tell.send(outcome);
    });
    opened(&told)
}

/// Unpacks the package and opens the installer in it.
#[cfg(not(windows))]
fn open_installer(package: &Path, shared: &Shared) -> Result<(), Failed> {
    let setup = unpack(package)?;
    // Unpacking takes a moment, in which "Cancel" is still there.
    if shared.is_cancelled() {
        return Err(Failed::Open);
    }
    let (tell, told) = mpsc::channel();
    let mut command = in_own_scope(&setup, Path::new("/usr/bin/systemd-run"));
    open::run(&mut command, move |outcome| {
        let _ = tell.send(outcome);
    });
    opened(&told)
}

fn opened(told: &Receiver<io::Result<()>>) -> Result<(), Failed> {
    match told.recv() {
        Ok(Ok(())) => Ok(()),
        _ => Err(Failed::Open),
    }
}

/// Unpacks `centersearch-1.2.3-linux-x64.tar.gz` beside it and gives the
/// installer in it.
#[cfg(not(windows))]
fn unpack(package: &Path) -> Result<PathBuf, Failed> {
    let folder = package.parent().ok_or(Failed::Open)?;
    let name = package.file_name().and_then(|n| n.to_str());
    let name = name.and_then(|n| n.strip_suffix(".tar.gz"));
    let setup = folder
        .join(name.ok_or(Failed::Open)?)
        .join("centersearch-setup");
    let tar = Command::new("/usr/bin/tar")
        .arg("-xzf")
        .arg(package)
        .arg("-C")
        .arg(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| Failed::Open)?;
    // It ends before its end when the drive is full.
    match tar.success() {
        true if setup.is_file() => Ok(setup),
        true => Err(Failed::Open),
        false => Err(Failed::Save),
    }
}

/// The installer closes CenterSearch: in a scope of its own it does not end
/// with it.
#[cfg(not(windows))]
fn in_own_scope(setup: &Path, systemd_run: &Path) -> Command {
    let mut command = match systemd_run.exists() {
        true => {
            let mut command = Command::new(systemd_run);
            command
                .args(["--user", "--scope", "--quiet", "--collect", "--"])
                .arg(setup);
            command
        }
        false => Command::new(setup),
    };
    command.arg("--window").stdin(Stdio::null());
    command
}

#[cfg(test)]
mod tests;
