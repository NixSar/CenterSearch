//! Work on files by plugins: the `images` thread takes the files an
//! enabled worker plugin works on from the index, hands them to it one by
//! one and stores what comes back, encrypted, in media-db. While no worker
//! plugin is enabled it only unlocks what is stored, for the searches.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ai_runtime::folders::{folder_of, is_separator};
use ai_runtime::hand::{self, Refused};
use ai_runtime::queue::{
    self, Answer, End, Event, Found, KINDS, Online, Pick, Queue, Sent, Workers, task_of,
};
use core_protocol::images::{
    IMAGE_EXTENSIONS, ImagesStatus, MAX_IMAGE_NOTICES, Protection, WorkKind, WorkStatus, endings_of,
};
use core_protocol::message::{
    ImageId, MAX_MESSAGE, Notice, PluginKind, PluginState, PluginStatus, RequestId, WorkerTask,
    WorkerToService,
};
use index_store::{EntryFilter, EntryView, PathFilter, SearchRequest, SortKey};
use media_db::crypt::{Key, PasswordKey};
use media_db::{Image, Kind, MediaDb, Secret, Started, Task};

use zeroize::{Zeroize, Zeroizing};

use crate::Shared;
use crate::keystore::{self, KeyStore};
use crate::plugins::WorkerInfo;
use crate::settings::{ImagesConf, Source};

/// How often the images thread looks around.
const TICK: Duration = Duration::from_millis(50);
/// A locked store is tried again this often with the key store or key file.
const UNLOCK_EVERY: Duration = Duration::from_secs(5);
/// The images are taken from the index again this soon while the index
/// does not know the files of a folder worked on yet.
const PASS_AGAIN: Duration = Duration::from_secs(30);
/// A store that failed or could not be opened is opened again after this.
const REOPEN: Duration = Duration::from_secs(30);
/// A conversion of the store that failed is tried again after this, and
/// twice as long each time unless the drive was full.
const CONVERT_AGAIN: Duration = Duration::from_secs(600);
const CONVERT_AT_MOST: Duration = Duration::from_secs(24 * 3600);
/// How often it is looked whether the store's file has grown, and how long
/// it is left alone after it was cleaned up.
const TIDY_LOOK: Duration = Duration::from_secs(60);
const TIDY_AGAIN: Duration = Duration::from_secs(3600);
/// How often it is looked whether texts wait to be indexed, and how long
/// they are gathered unless there are many.
const INDEX_LOOK: Duration = Duration::from_secs(1);
const INDEX_GATHER: Duration = Duration::from_secs(20);
const INDEX_MANY: u64 = 2000;
/// The setting of a plugin that reads documents with the endings the user
/// adds to its own.
const ENDINGS: &str = "endings";
/// A file that takes longer to open waits for the next look at the index,
/// and so do the others of its drive or folder.
const OPEN_LIMIT: Duration = Duration::from_secs(10);
/// Such a file is tried again after this, and twice as long each time.
const SLOW_AGAIN: Duration = Duration::from_secs(3600);
/// Files opened one after the other in one look around, at most.
const OPENS_PER_TICK: usize = 64;
/// The file the key sealed by the computer's key store is kept in.
pub(crate) const KEY_FILE: &str = "images.key";
/// The computer's key a change of the encryption brings, until the store
/// is wrapped with it.
const KEY_NEXT: &str = "images.key.next";
/// What stands for the password ([`media_db::crypt::PasswordKey`]), sealed
/// by the computer's key store.
const PASS_FILE: &str = "images.pass";
/// The ending such a file is written under before it takes its name.
const NEW: &str = "new";
/// The ending of the key of a store that was set aside or is missing: with
/// it that store opens again.
const KEY_BAD: &str = "key.bad";
/// The same for the key of a change that did not finish.
const NEXT_BAD: &str = "next.bad";
/// In front of a password's key in that file. A file without it holds
/// the password itself.
const KEPT_KEY: &[u8] = b"\0cs-key1";
pub(crate) const NO_KEY_STORE: &str = "This computer has no key store to keep the password in.";
pub(crate) const LOCKED: &str = "Stored text is locked";
pub(crate) const NO_NETWORK: &str =
    "It asks for network access, which a plugin that reads your files is not given.";

pub(crate) const NOT_PROTECTED: &str = "Set up encryption first.";
const ASIDE: &str = "The file with the stored text is damaged and was set aside. Set up \
     encryption, then enable the plugin again. Your files are read again.";
const MISSING: &str = "The file with the stored text is missing. Set up encryption, then enable \
     the plugin again. Your files are read again.";
const OLDER: &str = "The stored text was in a format this version does not read and was removed. \
     Set up encryption, then enable the plugin again. Your files are read again.";

const NO_ROOM: &str = "The stored text must be converted to a new format, and its drive does not \
     have enough free space. Free up space on it. Until then only file names are searched.";

const NETWORK_OPEN: &str = "Its access to the network could not be blocked, and a plugin that \
     reads your files is not given any.";

pub(crate) struct Images {
    changing: Mutex<()>,
    state: Mutex<State>,
    /// When a password last was wrong here, and how many in a row were.
    wrong: Mutex<Option<(Instant, u32)>>,
    /// How far the conversion of the store is, in percent.
    converted: AtomicU8,
    /// The images are taken from the index at the next look.
    pass_wanted: AtomicBool,
    /// Drives and folders that moved or were removed, for the store.
    places: Mutex<Vec<Place>>,
    /// The drives and folders where a file is being opened.
    opening: Opening,
    pub data: PathBuf,
    /// Files made here are closed to other accounts (a release).
    pub secure: bool,
    pub keys: KeyStore,
}

/// What happened to a drive or folder of the index.
pub(crate) enum Place {
    /// At another place now, as a drive back under another letter: each
    /// with its old and its new one.
    Moved(Vec<(String, String)>),
    Removed(String),
    /// Folders were excluded: which ones, the settings say.
    Excluded,
    /// A drive or folder that these plugins do not index any more.
    NotRead(String, Vec<String>),
}

#[derive(Default)]
pub(crate) struct State {
    pub db: Option<Arc<MediaDb>>,
    pub queue: Option<Queue>,
    /// When the store failed or could not be opened.
    failed_at: Option<Instant>,
    /// When a conversion that failed is tried again, and how long it waited.
    convert_at: Option<(Instant, Duration)>,
    /// When it is looked next whether the store's file has grown.
    tidy_at: Option<Instant>,
    /// Why nothing can be stored or read.
    pub store_problem: Option<String>,
    /// The drives and folders where a file took too long to open.
    late: Vec<String>,
    slow: Slow,
    last_pass: Option<Instant>,
    unlock_tried: Option<Instant>,
    /// Why the key store or key file did not unlock.
    pub key_problem: Option<String>,
    /// The key is kept in a file only: this computer has no key store.
    pub plain_key: bool,
    /// "Lock now", or a kept password that does not open the store: it is
    /// not tried again before one is typed.
    password_wanted: bool,
    /// When the store was locked, in milliseconds since 1970.
    locked_at: u64,
    /// Why the store that encryption was set up for is no longer there.
    gone: Option<&'static str>,
    /// The index does not know the files of a folder worked on yet.
    unsettled: bool,
    /// Files were left for a later pass, as they were changed just now:
    /// that pass comes after this.
    again: Option<Duration>,
    /// The kinds of work with their workers and files at the last pass.
    read: Vec<Picked>,
    /// The folders whose files the last pass took from the index, without
    /// those the index has stopped knowing the files of since.
    taken: Vec<String>,
    /// The settings each worker's usual time was measured with, and what it
    /// ran on.
    measured_with: std::collections::BTreeMap<
        String,
        (
            std::collections::BTreeMap<String, toml::Value>,
            Option<core_protocol::images::Hardware>,
        ),
    >,
}

impl Images {
    pub fn new(data: &Path, secure: bool, keys: KeyStore) -> Self {
        media_db::crypt::keep_keys_with(crate::sys::keep_in);
        Self {
            changing: Mutex::new(()),
            state: Mutex::new(State::default()),
            wrong: Mutex::default(),
            converted: AtomicU8::new(0),
            pass_wanted: AtomicBool::new(true),
            places: Mutex::default(),
            opening: Arc::default(),
            data: data.to_owned(),
            secure,
            keys,
        }
    }

    /// Held while encryption is set up or changed, or the text deleted: one
    /// at a time. Taken before every other lock.
    pub fn changing(&self) -> MutexGuard<'_, ()> {
        self.changing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Does `look` while nothing waits for the state. `None` when the store
    /// was locked, closed or emptied meanwhile: what was found is dropped,
    /// and looked for again later.
    fn unheld<'a, T>(
        &'a self,
        held: MutexGuard<'a, State>,
        look: impl FnOnce() -> T,
    ) -> Option<(MutexGuard<'a, State>, T)> {
        drop(held);
        let found = look();
        let held = self.state();
        // Only the thread that looks makes a queue: one that is there is the
        // same.
        if held.queue.is_none() {
            self.want_pass();
            return None;
        }
        Some((held, found))
    }

    pub fn want_pass(&self) {
        self.pass_wanted.store(true, Ordering::Relaxed);
    }

    fn places(&self) -> MutexGuard<'_, Vec<Place>> {
        self.places.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Told to the store once it is unlocked.
    pub fn place_changed(&self, place: Place) {
        self.places().push(place);
        self.want_pass();
    }

    /// The files a store that was set aside left, and its keys.
    fn set_aside(&self) -> [PathBuf; 3] {
        [
            self.data.join(media_db::BAD),
            self.key_path().with_extension(KEY_BAD),
            self.next_path().with_extension(NEXT_BAD),
        ]
    }

    pub fn delete_set_aside(&self) -> Result<(), String> {
        for file in self.set_aside() {
            match fs::remove_file(&file) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    return Err(format!(
                        "{} could not be deleted: {e}. Try again.",
                        file.display()
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn key_path(&self) -> PathBuf {
        self.data.join(KEY_FILE)
    }

    pub fn next_path(&self) -> PathBuf {
        self.data.join(KEY_NEXT)
    }

    /// Runs `check` of a typed password. After a wrong one the next is
    /// looked at only after a wait, twice as long after each further one.
    pub fn guarded(&self, check: impl FnOnce() -> Result<bool, String>) -> Result<bool, String> {
        let wrong = || self.wrong.lock().unwrap_or_else(PoisonError::into_inner);
        let before = *wrong();
        if let Some((at, count)) = before {
            let left = crate::peers::wrong_wait(count).saturating_sub(at.elapsed());
            if !left.is_zero() {
                let seconds = left.as_secs() + 1;
                let s = if seconds == 1 { "" } else { "s" };
                return Err(format!(
                    "Too many wrong passwords. Try again in {seconds} second{s}."
                ));
            }
        }
        let right = check()?;
        *wrong() = if right {
            None
        } else {
            Some((Instant::now(), before.map_or(0, |w| w.1) + 1))
        };
        Ok(right)
    }

    /// The keys this computer's key store keeps for the store: more than
    /// one after a change that did not finish.
    /// With them, why one of them could not be read.
    pub fn store_keys(&self) -> (Vec<(PathBuf, Key)>, Option<String>) {
        let mut keys = Vec::new();
        let mut problem = None;
        for path in self.key_files() {
            match key_at(&self.keys, &path) {
                Ok(key) => keys.push((path, key)),
                Err(e) => problem = Some(e),
            }
        }
        (keys, problem)
    }

    /// The files that may hold the key.
    fn key_files(&self) -> Vec<PathBuf> {
        let next = self.next_path();
        let mut files = vec![self.key_path()];
        if next.exists() {
            files.push(next);
        }
        files
    }

    /// The file with the one of this computer's keys `opens` takes the
    /// secret with. When none does and one could not be read, that is what
    /// is wrong, not the secret.
    pub fn opening_key(
        &self,
        secret: impl Fn() -> Result<Secret, String>,
        opens: impl Fn(&Secret) -> media_db::Result<bool>,
    ) -> Result<Option<PathBuf>, String> {
        let (keys, problem) = self.store_keys();
        for (path, key) in keys {
            let with = secret()?.with_store(key);
            if opens(&with).map_err(|e| e.to_string())? {
                return Ok(Some(path));
            }
        }
        problem.map_or(Ok(None), Err)
    }

    /// As [`Images::opening_key`]; of two keys, the one that opens is the
    /// one kept. Only while [`Images::changing`] is held: a change under
    /// way needs both.
    pub fn with_store_keys(
        &self,
        secret: impl Fn() -> Result<Secret, String>,
        opens: impl Fn(&Secret) -> media_db::Result<bool>,
    ) -> Result<bool, String> {
        let file = self.opening_key(secret, opens)?;
        if let Some(file) = &file {
            self.settle_keys(file);
        }
        Ok(file.is_some())
    }

    /// Ends a change of the computer's key that did not finish: `opens` is
    /// the file with the one that opens the store.
    fn settle_keys(&self, opens: &Path) {
        let next = self.next_path();
        if opens == next {
            let _ = fs::rename(&next, self.key_path());
        } else if next.exists() {
            let _ = fs::remove_file(&next);
        }
    }

    fn pass_path(&self) -> PathBuf {
        self.data.join(PASS_FILE)
    }

    /// The files with what only this computer unseals.
    pub fn sealed_files(&self) -> [PathBuf; 3] {
        [self.key_path(), self.next_path(), self.pass_path()]
    }

    /// Saves what only this computer unseals: whole under its name, or not
    /// at all.
    pub fn save_sealed(&self, path: &Path, sealed: &[u8]) -> io::Result<()> {
        let new = new_name(path);
        let _ = fs::remove_file(&new);
        fs::File::create(&new)
            .and_then(|mut f| {
                if self.secure {
                    crate::sys::secure_file(&new)?;
                }
                f.write_all(sealed)?;
                f.sync_all()
            })
            .and_then(|()| fs::rename(&new, path))
            .inspect_err(|_| {
                let _ = fs::remove_file(&new);
            })?;
        // The name is on the disk too before anything relies on it.
        #[cfg(unix)]
        fs::File::open(&self.data)?.sync_all()?;
        Ok(())
    }

    /// Keeps what stands for the password at the store as it is wrapped
    /// now, sealed. Where there is no key store nothing is kept.
    pub fn keep_password(&self, db: &MediaDb, password: &str) -> Result<(), String> {
        if self.state().plain_key {
            return Err(NO_KEY_STORE.into());
        }
        let key = db.password_key(password).map_err(|e| e.to_string())?;
        self.keep_key(&key)
    }

    fn keep_key(&self, key: &PasswordKey) -> Result<(), String> {
        let plain = Zeroizing::new([KEPT_KEY, &key[..]].concat());
        let mut sealed = self.keys.seal(&plain)?;
        if !keystore::is_sealed(&sealed) {
            sealed.zeroize();
            return Err(NO_KEY_STORE.into());
        }
        self.save_sealed(&self.pass_path(), &sealed)
            .map_err(|e| format!("The password could not be saved: {e}. Try again."))
    }

    /// Deletes the kept password.
    pub fn forget_password(&self) -> Result<(), String> {
        let path = self.pass_path();
        let _ = fs::remove_file(new_name(&path));
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(format!(
                "The saved password could not be deleted: {e}. Try again."
            )),
            _ => Ok(()),
        }
    }

    /// What was kept for the password; `None` when there is nothing, or
    /// nothing that can be read. Where the password itself is
    /// kept, its key replaces it.
    fn kept_password(&self, db: &MediaDb) -> Option<PasswordKey> {
        let sealed = fs::read(self.pass_path()).ok()?;
        let plain = self.keys.unseal(&sealed).ok()?;
        if let Some(key) = plain.strip_prefix(KEPT_KEY) {
            let key: PasswordKey = Zeroizing::new(key.try_into().ok()?);
            return Some(key);
        }
        let typed = std::str::from_utf8(&plain).ok().filter(|p| !p.is_empty())?;
        let key = db.password_key(typed).ok()?;
        let _ = self.keep_key(&key);
        Some(key)
    }

    /// The store's file is for the system account only.
    pub(crate) fn secure_store(&self, shared: &Shared) {
        if self.secure
            && let Err(e) = crate::sys::secure_file(&self.data.join(media_db::FILE))
        {
            shared
                .log
                .error(format!("the image store's rights not set: {e}"));
        }
    }

    /// The store, opened at first use.
    pub fn db(&self, st: &mut State, shared: &Shared) -> Option<Arc<MediaDb>> {
        if st.db.is_none() && st.failed_at.is_none_or(|at| at.elapsed() >= REOPEN) {
            match MediaDb::open(&self.data) {
                Ok((db, started)) => {
                    if started == Started::SetAside {
                        shared
                            .log
                            .warn("what was read from images could not be read and was set aside");
                    }
                    self.secure_store(shared);
                    st.plain_key =
                        fs::read(self.key_path()).is_ok_and(|sealed| !keystore::is_sealed(&sealed));
                    if db.locked() {
                        st.locked_at = now_ms();
                    }
                    match db.protection() {
                        Ok(None) => {
                            if self.clear_unfinished(shared, started) {
                                st.gone = match started {
                                    Started::Older => Some(OLDER),
                                    Started::SetAside => Some(ASIDE),
                                    Started::New => Some(MISSING),
                                    Started::Existing => None,
                                };
                            }
                        }
                        Ok(Some(kind)) => {
                            self.name_protection(shared, kind);
                            self.forget_leftover(shared);
                        }
                        Err(_) => {}
                    }
                    st.db = Some(Arc::new(db));
                    st.failed_at = None;
                    st.unlock_tried = None;
                    st.store_problem = None;
                }
                Err(e) => {
                    if st.store_problem.is_none() {
                        shared.log.error(format!("the image store not opened: {e}"));
                    }
                    st.failed_at = Some(Instant::now());
                    st.store_problem = Some(format!(
                        "The stored text cannot be opened: {e}. It is tried again by itself."
                    ));
                }
            }
        }
        st.db.clone()
    }

    /// A store without a key has nothing in it. What the settings and the
    /// key file still say of one is cleared, so encryption is set up as if
    /// for the first time: a setup that did not finish, or a store that
    /// was replaced. The key of a store that may come back is kept under
    /// another name. False when the settings named no protection.
    fn clear_unfinished(&self, shared: &Shared, started: Started) -> bool {
        let key = self.key_path();
        let _ = fs::remove_file(new_name(&key));
        let next = self.next_path();
        if let Err(e) = self.forget_password() {
            shared.log.error(e);
        }
        if matches!(started, Started::SetAside | Started::New) {
            if key.is_file() {
                let _ = fs::rename(&key, key.with_extension(KEY_BAD));
            }
            if next.is_file() {
                let _ = fs::rename(&next, next.with_extension(NEXT_BAD));
            }
        } else {
            let _ = fs::remove_file(key);
            let _ = fs::remove_file(next);
        }
        let mut s = shared.settings();
        if s.settings.images.protection.is_empty() {
            return false;
        }
        s.settings.images.clear_protection();
        shared
            .log
            .warn("the store of what plugins read has no key: encryption is set up again");
        if let Err(e) = s.save() {
            shared.log.error(format!("settings not saved: {e}"));
        }
        true
    }

    /// A password that is not to be kept is deleted: what a change that did
    /// not finish left.
    fn forget_leftover(&self, shared: &Shared) {
        let conf = shared.settings().settings.images.clone();
        if (conf.ask_password || !protection_of(&conf.protection).has_password())
            && let Err(e) = self.forget_password()
        {
            shared.log.error(e);
        }
    }

    /// The store knows what wraps its key. Settings that name something
    /// else are from a change that did not finish.
    fn name_protection(&self, shared: &Shared, kind: Kind) {
        let name = protection_name(match kind {
            Kind::Store => return,
            Kind::Password => Protection::Password,
            Kind::KeyFile => Protection::KeyFile,
            Kind::Both => Protection::Both,
        });
        let mut s = shared.settings();
        if s.settings.images.protection == name {
            return;
        }
        s.settings.images.protection = name.to_owned();
        if let Err(e) = s.save() {
            shared.log.error(format!("settings not saved: {e}"));
        }
    }

    /// Encryption was set up or changed.
    pub fn protected(&self, shared: &Shared) {
        let mut st = self.state();
        st.unlocked();
        st.gone = None;
        // The earlier wrapped key leaves the file now.
        st.tidy_at = None;
        drop(st);
        shared
            .plugins
            .forget_reasons(shared, &[NOT_PROTECTED, OLDER, ASIDE, MISSING]);
    }

    /// Disables these plugins: nothing is read before encryption is set
    /// up.
    fn not_protected(&self, shared: &Shared, st: &State, picked: &[Picked]) {
        let why = st.gone.unwrap_or(NOT_PROTECTED);
        for p in picked {
            shared.plugins.turn_off(&p.pick.worker, why);
        }
    }
}

impl State {
    /// "Lock now".
    pub fn lock(&mut self) {
        self.queue = None;
        self.password_wanted = true;
        // One that is being converted says it is locked, but has its key.
        if let Some(db) = self.db.clone().filter(|db| !db.locked() || db.to_convert()) {
            db.lock();
            self.locked_at = now_ms();
            self.convert_anew();
        }
    }

    /// The store takes nothing, as on a full disk: it is closed, and opened
    /// again after a wait.
    pub fn store_failed(&mut self, shared: &Shared, why: &str) {
        shared
            .log
            .error(format!("the store of what plugins read failed: {why}"));
        self.queue = None;
        self.db = None;
        self.failed_at = Some(Instant::now());
        self.store_problem = Some(format!(
            "The text read cannot be stored: {why}. It is tried again by itself."
        ));
    }

    /// The store could not be converted: its file is as it was, and it is
    /// tried again later.
    fn not_converted(&mut self, shared: &Shared, e: &media_db::Error) {
        shared
            .log
            .error(format!("the stored text not converted: {e}"));
        // The new file could not take its place: it is opened again.
        if self.db.as_ref().is_none_or(|db| db.protection().is_err()) {
            return self.store_failed(shared, &e.to_string());
        }
        let wait = match self.convert_at {
            Some((_, last)) if !e.is_full() => (last * 2).min(CONVERT_AT_MOST),
            _ => CONVERT_AGAIN,
        };
        self.convert_at = Some((Instant::now() + wait, wait));
        self.store_problem = Some(if e.is_full() {
            NO_ROOM.to_owned()
        } else {
            format!("The stored text cannot be converted: {e}. It is tried again by itself.")
        });
    }

    /// A conversion that failed is over: converted, locked or deleted.
    pub fn convert_anew(&mut self) {
        if self.convert_at.take().is_some() {
            self.store_problem = None;
        }
        self.tidy_at = None;
    }

    /// The store was unlocked.
    pub fn unlocked(&mut self) {
        self.password_wanted = false;
        self.key_problem = None;
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The name a file is written under before it takes its own.
fn new_name(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(NEW);
    name.into()
}

pub(crate) fn protection_of(name: &str) -> Protection {
    match name {
        "password" => Protection::Password,
        "key-file" => Protection::KeyFile,
        "both" => Protection::Both,
        _ => Protection::None,
    }
}

pub(crate) fn protection_name(kind: Protection) -> &'static str {
    match kind {
        Protection::None => "",
        Protection::Password => "password",
        Protection::KeyFile => "key-file",
        Protection::Both => "both",
    }
}

/// The key file's bytes. A link in its place is not followed, and a file on
/// another computer is not asked for.
pub(crate) fn read_key_file(path: &str) -> Result<zeroize::Zeroizing<Vec<u8>>, String> {
    use std::io::Read;
    let missing = || {
        format!(
            "The key file is not there or cannot be opened: {path}. Put the key file back there, then try again."
        )
    };
    let not_plain = || {
        format!(
            "The key file must be a file of at most 1 MB, not a link: {path}. Choose another file."
        )
    };
    if cfg!(windows) && (path.starts_with(r"\\") || path.starts_with("//")) {
        return Err(
            "A key file on another computer cannot be used. Copy it to this computer or to a \
             removable drive."
                .into(),
        );
    }
    let max = media_db::crypt::MAX_KEY_FILE as u64;
    let file = hand::open_no_link(path).map_err(|refused| match refused {
        Refused::Link => not_plain(),
        _ => missing(),
    })?;
    let meta = file.metadata().map_err(|_| missing())?;
    if !meta.is_file() || meta.len() > max {
        return Err(not_plain());
    }
    let mut bytes = zeroize::Zeroizing::new(Vec::with_capacity(max as usize + 1));
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| missing())?;
    if bytes.len() as u64 > max {
        return Err(not_plain());
    }
    Ok(bytes)
}

/// The key this computer's key store keeps for the store in that data
/// folder, unsealed as the account that asks: one half of what opens what
/// plugins keep.
pub fn store_key_in(data: &Path) -> Result<Key, String> {
    key_at(&KeyStore::default(), &data.join(KEY_FILE))
}

fn key_at(keys: &KeyStore, path: &Path) -> Result<Key, String> {
    let sealed =
        fs::read(path).map_err(|e| format!("This computer's encryption key is missing: {e}. Delete the stored text in Settings > Plugins and set up encryption again. Your files are then read again."))?;
    let key = keys.unseal(&sealed)?;
    let key: [u8; 32] = key
        .as_slice()
        .try_into()
        .map_err(|_| "This computer's encryption key is damaged. Delete the stored text in Settings > Plugins and set up encryption again. Your files are then read again.".to_owned())?;
    Ok(zeroize::Zeroizing::new(key))
}

/// Unlocks the store with what this computer has: the key store, the key
/// file and the kept password. Without the password it waits for one to be
/// typed. The error is what no password would help with.
fn unlock(shared: &Shared, conf: &ImagesConf, st: &mut State, db: &MediaDb) -> Result<(), String> {
    let first = st.unlock_tried.replace(Instant::now()).is_none();
    let kind = protection_of(&conf.protection);
    if kind == Protection::None {
        return Ok(());
    }
    let awaited = kind.has_password() && (conf.ask_password || st.password_wanted);
    // The key store is not asked again and again while a password is
    // waited for.
    if !awaited || first || st.key_problem.is_some() {
        let (keys, problem) = shared.images.store_keys();
        if let (true, Some(problem)) = (keys.is_empty(), problem) {
            return Err(problem);
        }
    }
    let key_file = if kind.has_key_file() {
        Some(read_key_file(&conf.key_file)?)
    } else {
        None
    };
    if awaited {
        return Ok(());
    }
    let password = if kind.has_password() {
        let Some(password) = shared.images.kept_password(db) else {
            st.password_wanted = true;
            return Ok(());
        };
        Some(password)
    } else {
        None
    };
    let key_file = key_file.as_ref().map(|f| f.as_slice());
    let secret = || {
        match (&password, key_file) {
            (Some(p), f) => Secret::kept(p.clone(), f),
            (None, f) => Secret::key_file(f.unwrap_or_default()),
        }
        .map_err(|e| e.to_string())
    };
    match shared.images.with_store_keys(secret, |s| db.unlock(s)) {
        Ok(true) => {
            st.unlocked();
            Ok(())
        }
        Ok(false) if kind.has_password() => {
            st.password_wanted = true;
            Ok(())
        }
        Ok(false) => Err(format!(
            "The key file is not the one that opens the stored text: {}. Put the original key file back there.",
            conf.key_file
        )),
        Err(e) => Err(e),
    }
}

/// Opens the store and unlocks it when that is due.
fn open_up(shared: &Shared, conf: &ImagesConf, st: &mut State) {
    let Some(db) = shared.images.db(st, shared) else {
        return;
    };
    if !db.locked() {
        return;
    }
    st.queue = None;
    if st
        .unlock_tried
        .is_some_and(|at| at.elapsed() < UNLOCK_EVERY)
    {
        return;
    }
    // Its conversion comes next.
    if db.to_convert() {
        return;
    }
    // Not in the middle of a change: it is tried again.
    let _one = match shared.images.changing.try_lock() {
        Ok(one) => one,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    st.key_problem = unlock(shared, conf, st, &db).err();
    if !db.locked() {
        shared.images.want_pass();
    }
}

/// Converts a store of an earlier version. Others go on meanwhile; for them
/// it is locked.
fn convert(shared: &Shared, db: &MediaDb) {
    let images = &shared.images;
    let file = images.data.join(media_db::FILE);
    let before = file_size(&file);
    images.converted.store(0, Ordering::Relaxed);
    // The new file is well under half as large.
    if crate::sys::free_bytes(&images.data).is_ok_and(|free| free < before / 2) {
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        return images.state().not_converted(shared, &full.into());
    }
    shared.log.info("the stored text is being converted");
    let done = db.convert(&|done, total| {
        let percent = (done * 100).checked_div(total).unwrap_or(0).min(99);
        images.converted.store(percent as u8, Ordering::Relaxed);
        !shared.stopping.load(Ordering::SeqCst)
    });
    match done {
        Ok(()) => {
            shared.log.info(format!(
                "the stored text was converted: {before} bytes before, {} now",
                file_size(&file)
            ));
            images.secure_store(shared);
            images.state().convert_anew();
            images.want_pass();
        }
        // "Lock now", or the service stops.
        Err(media_db::Error::Stopped | media_db::Error::Locked) => {}
        Err(e) => images.state().not_converted(shared, &e),
    }
}

/// Cleans up the store's file: at once when something is to leave it, and
/// otherwise when that is due, once everything is read.
fn tidy(shared: &Shared, picked: &[Picked]) {
    let images = &shared.images;
    let (db, at, unread) = {
        let st = shared.images.state();
        // Files that cannot be opened for now are none to wait for.
        let at_rest = |kind| st.queue.as_ref().is_some_and(|q| q.at_rest(kind));
        let kinds = picked.iter().map(|p| p.kind);
        let unread: Vec<WorkKind> = kinds.filter(|kind| !at_rest(*kind)).collect();
        (st.db.clone(), st.tidy_at, unread)
    };
    let Some(db) = db else {
        return;
    };
    if at.is_some_and(|at| Instant::now() < at) {
        return;
    }
    let waits = |task| !matches!(db.next(task, None), Ok(None));
    let busy = || {
        db.locked()
            || db.index_due()
            || unread.iter().any(|kind| match kind {
                WorkKind::Ocr => waits(Task::Ocr),
                WorkKind::Text => waits(Task::Text),
                WorkKind::Tag | WorkKind::Faces => false,
            })
    };
    if !db.clean_now() && busy() {
        return;
    }
    // Asked once, when a copy begins: it is no larger than the file.
    let room = std::cell::OnceCell::new();
    let enough = || {
        let size = file_size(&images.data.join(media_db::FILE));
        !crate::sys::free_bytes(&images.data).is_ok_and(|free| free < size)
    };
    let mut done =
        db.tidy(&|| !shared.stopping.load(Ordering::SeqCst) && *room.get_or_init(enough));
    if room.get() == Some(&false) {
        done = Err(io::Error::from(io::ErrorKind::StorageFull).into());
    }
    if !matches!(done, Ok(false)) {
        images.secure_store(shared);
    }
    let mut st = images.state();
    if let Err(e) = &done
        && !matches!(e, media_db::Error::Stopped)
    {
        shared
            .log
            .warn(format!("the stored text's file not cleaned up: {e}"));
        // Not even the present file could be opened again.
        if db.protection().is_err() {
            return st.store_failed(shared, &e.to_string());
        }
    }
    st.tidy_at = Some(Instant::now() + tidy_wait(&done, db.clean_now()));
}

/// How long until the next look at the store's file. `again`: something is
/// to leave it at once, since the password was changed meanwhile or it was
/// being read.
fn tidy_wait(done: &media_db::Result<bool>, again: bool) -> Duration {
    match done {
        Ok(true) if again => Duration::ZERO,
        Err(media_db::Error::Stopped) => Duration::ZERO,
        Ok(false) => TIDY_LOOK,
        Ok(true) | Err(_) => TIDY_AGAIN,
    }
}

/// The images thread.
pub(crate) fn run(shared: &Shared) {
    tell_excluded(shared);
    thread::scope(|scope| {
        let begun = thread::Builder::new()
            .name("word-index".into())
            .spawn_scoped(scope, || index_words(shared));
        if let Err(e) = begun {
            shared.log.error(format!("the word index is not kept: {e}"));
        }
        look_around(shared);
    });
    if let Some(db) = &shared.images.state().db {
        let _ = db.flush();
    }
}

/// Keeps the index of the words in the stored texts, in the background.
fn index_words(shared: &Shared) {
    crate::sys::work_in_background();
    let stopping = || shared.stopping.load(Ordering::SeqCst);
    let mut waits_since: Option<Instant> = None;
    let mut not_before = Instant::now();
    while !stopping() {
        thread::sleep(INDEX_LOOK.min(shared.plugins.timing.pass_every));
        let db = shared.images.state().db.clone();
        let Some(db) = db.filter(|db| !db.locked() && db.index_due()) else {
            waits_since = None;
            continue;
        };
        let since = *waits_since.get_or_insert_with(Instant::now);
        let gathered = since.elapsed() >= INDEX_GATHER || db.texts_waiting() >= INDEX_MANY;
        if !gathered || Instant::now() < not_before {
            continue;
        }
        match db.index_words(&|| !stopping() && !db.locked()) {
            Ok(_) => waits_since = (db.texts_waiting() == 0).then_some(since),
            // "Lock now", or the service stops.
            Err(media_db::Error::Stopped | media_db::Error::Locked) => {}
            Err(e) => {
                shared
                    .log
                    .error(format!("the words of the stored text not indexed: {e}"));
                not_before = Instant::now() + REOPEN;
                if e.is_store() {
                    shared.images.state().store_failed(shared, &e.to_string());
                }
            }
        }
    }
}

fn look_around(shared: &Shared) {
    while !shared.stopping.load(Ordering::SeqCst) {
        tick(shared);
        shared.plugins.await_result(TICK);
    }
}

/// A kind of work, the worker that does it, and the endings of its files.
#[derive(Clone, PartialEq, Eq)]
struct Picked {
    kind: WorkKind,
    pick: Pick,
    endings: Vec<String>,
}

/// The worker that does each kind of work: the enabled worker plugin that
/// lists it, and brings a model unless it reads documents.
fn picks(shared: &Shared) -> Vec<Picked> {
    let workers = shared.plugins.workers();
    let picked = KINDS.into_iter().filter_map(|kind| {
        let documents = kind == WorkKind::Text;
        let worker = workers.iter().find(|w| {
            w.on && !w.network_open && w.tasks.contains(&kind) && (documents || w.model.is_some())
        })?;
        let endings = if documents {
            let s = shared.settings();
            let conf = s.settings.plugins.get(&worker.folder);
            let typed = conf.and_then(|c| c.values.get(ENDINGS)?.as_str());
            document_endings(&worker.endings, typed.unwrap_or_default())
        } else {
            IMAGE_EXTENSIONS.map(str::to_owned).to_vec()
        };
        Some(Picked {
            kind,
            pick: Pick {
                model: worker.model.clone().unwrap_or(worker.folder.clone()),
                loads: worker.model.is_some(),
                worker: worker.folder.clone(),
            },
            endings,
        })
    });
    picked.collect()
}

/// The endings of a plugin's documents, with those the user typed. Pictures
/// are no documents.
fn document_endings(own: &[String], typed: &str) -> Vec<String> {
    let mut endings = own.to_vec();
    for ending in endings_of(typed) {
        if !endings.contains(&ending) && !IMAGE_EXTENSIONS.contains(&ending.as_str()) {
            endings.push(ending);
        }
    }
    endings
}

/// The worker that reads text by OCR, by its folder.
pub(crate) fn reader(shared: &Shared) -> Option<String> {
    picks(shared)
        .into_iter()
        .find(|p| p.kind == WorkKind::Ocr)
        .map(|p| p.pick.worker)
}

/// What a kind of work is done on: files with these endings in this scope.
struct Reading {
    kind: WorkKind,
    endings: Vec<String>,
    scope: Scope,
    /// The folders of the scope that the index knows the files of.
    known: Vec<String>,
}

impl Reading {
    /// Asked of every file of the index: most are told without a copy.
    fn reads(&self, name: &str) -> bool {
        let Some((stem, ending)) = name.rsplit_once('.') else {
            return false;
        };
        let same = |known: &String| {
            known.eq_ignore_ascii_case(ending)
                || (!ending.is_ascii() && *known == ending.to_lowercase())
        };
        !stem.is_empty() && self.endings.iter().any(same)
    }
}

/// What a worker works on: the folders, and the folders left out.
pub(crate) struct Scope {
    pub folders: Vec<String>,
    pub exclude: Vec<String>,
}

/// The scope of a worker: the drives and folders of the index it is not
/// excluded from, without the excluded folders.
fn scope_of(worker: &str, sources: &[Source], indexed: &[Indexed]) -> Scope {
    let (mut folders, mut exclude) = (Vec::new(), Vec::new());
    for i in indexed {
        let source = sources.iter().find(|s| s.volume == i.volume);
        if source.is_some_and(|s| s.without_plugins.iter().any(|p| p == worker)) {
            exclude.push(i.root.clone());
        } else {
            folders.push(i.root.clone());
        }
        let excluded = source.iter().flat_map(|s| &s.excluded);
        exclude.extend(excluded.map(|e| Path::new(&i.root).join(e).display().to_string()));
    }
    Scope { folders, exclude }
}

fn tick(shared: &Shared) {
    let images = &shared.images;
    for worker in shared.plugins.workers() {
        if worker.on && worker.network_open {
            shared.plugins.turn_off(&worker.folder, NETWORK_OPEN);
        }
    }
    let picked = picks(shared);
    let (conf, confs, sources) = {
        let s = &shared.settings().settings;
        (s.images.clone(), s.plugins.clone(), s.sources.clone())
    };
    // Nothing is read before a password or a key file protects what is
    // kept.
    if !picked.is_empty() && protection_of(&conf.protection) == Protection::None {
        images.not_protected(shared, &images.state(), &picked);
        return;
    }
    let mut st = images.state();
    // Also with no plugin enabled: what is stored is searched.
    if protection_of(&conf.protection) != Protection::None {
        open_up(shared, &conf, &mut st);
    }
    if let Some(db) = st.db.clone().filter(|db| db.to_convert()) {
        st.queue = None;
        let now = st.convert_at.is_none_or(|(at, _)| Instant::now() >= at);
        drop(st);
        if now {
            convert(shared, &db);
        }
        return;
    }
    drop(st);
    tidy(shared, &picked);
    st = images.state();
    places_changed(shared, &conf, &mut st);
    if picked.is_empty() {
        if let Some(queue) = &mut st.queue {
            let events = queue.halt(|worker, run| shared.plugins.worker_end(worker, run));
            drop(st);
            tell(shared, events);
        }
        return;
    }
    let Some(db) = images.db(&mut st, shared) else {
        return;
    };
    // The settings said more than the store holds, and were cleared.
    if matches!(db.protection(), Ok(None)) {
        if shared.settings().settings.images.protection.is_empty() {
            images.not_protected(shared, &st, &picked);
        }
        return;
    }
    if db.locked() {
        return;
    }
    st.key_problem = None;
    let mut guard = st;
    let st = &mut *guard;
    let queue = st
        .queue
        .get_or_insert_with(|| Queue::new(Arc::clone(&db), shared.plugins.timing.work.clone()));
    // Held here, it would keep the store from being opened again.
    drop(db);
    for kind in KINDS {
        let pick = picked
            .iter()
            .find(|p| p.kind == kind)
            .map(|p| p.pick.clone());
        queue.set_pick(kind, pick);
    }
    let before = indexed(shared);
    let roots: Vec<String> = before.iter().map(|i| i.root.clone()).collect();
    let workers: Vec<String> = picked.iter().map(|p| p.pick.worker.clone()).collect();
    let running = shared.plugins.workers();
    for worker in &workers {
        let values = confs.get(worker).map(|c| c.values.clone());
        let values = values.unwrap_or_default();
        let on = running.iter().find(|w| w.folder == *worker);
        let with = (values, on.and_then(|w| w.hardware.clone()));
        if st
            .measured_with
            .insert(worker.clone(), with.clone())
            .is_some_and(|before| before != with)
        {
            queue.forget_speed(worker);
        }
    }
    let readings: Vec<Reading> = picked
        .iter()
        .map(|p| {
            let scope = scope_of(&p.pick.worker, &sources, &before);
            Reading {
                kind: p.kind,
                endings: p.endings.clone(),
                known: settled(&scope.folders, &before),
                scope,
            }
        })
        .collect();
    // The index has come to know a drive or folder: its files are taken now.
    let mut known: Vec<String> = readings.iter().flat_map(|r| r.known.clone()).collect();
    known.sort_unstable();
    known.dedup();
    st.unsettled = readings
        .iter()
        .any(|r| r.known.len() < r.scope.folders.len());
    st.taken.retain(|folder| known.contains(folder));
    let new = known.iter().any(|folder| !st.taken.contains(folder)) || st.read != picked;
    let timing = &shared.plugins.timing;
    let mut every = timing.pass_every.min(st.again.unwrap_or(Duration::MAX));
    if st.unsettled {
        every = every.min(PASS_AGAIN);
    }
    let due = st.last_pass.is_none_or(|at| at.elapsed() >= every);
    let mut compared = None;
    if images.pass_wanted.swap(false, Ordering::Relaxed) || due || new {
        st.last_pass = Some(Instant::now());
        // Where one still has not come back, no other is opened.
        st.late = opening_on(&shared.images.opening).clone();
        let left = queue.left_out();
        let Some(db) = st.db.clone() else {
            return;
        };
        // What the index knew the files of before and after they were taken
        // from it. A file there that is not in the scope (any more) loses
        // what was read from it.
        let look = || {
            let found = index_files(shared, &readings);
            let after = indexed(shared);
            let settled_roots = settled(&settled(&roots, &before), &after);
            let places = all_places(shared, &before, &after);
            let pass = queue::compare(&db, &found, places, left);
            (pass, found.changing.is_empty(), settled_roots)
        };
        let Some((held, (pass, at_rest, settled_roots))) = images.unheld(guard, look) else {
            return;
        };
        guard = held;
        let st = &mut *guard;
        let Some(queue) = &mut st.queue else {
            return;
        };
        st.again = match (at_rest, st.again) {
            (true, _) => None,
            // A file that never comes to rest is not looked at all the time.
            (false, Some(waited)) => Some((waited * 2).min(timing.pass_every)),
            (false, None) => Some(timing.settled_after),
        };
        let end = pass.and_then(|pass| queue.store(pass, &settled_roots));
        if let Err(e) = &end
            && e.is_store()
        {
            let why = e.to_string();
            st.store_failed(shared, &why);
            return;
        }
        match end {
            Ok(end) if end.added + end.changed + end.moved + end.removed > 0 => {
                shared.log.info(format!(
                    "files to work on: {} new, {} changed, {} moved, {} gone",
                    end.added, end.changed, end.moved, end.removed
                ));
            }
            Ok(_) => {}
            Err(e) => shared
                .log
                .error(format!("files not taken from the index: {e}")),
        }
        st.taken = known;
        st.read.clone_from(&picked);
        compared = Some(db);
    }
    let Some(queue) = &mut guard.queue else {
        return;
    };
    let offline: Vec<String> = before
        .iter()
        .filter(|i| i.offline)
        .map(|i| i.root.clone())
        .collect();
    let now = Instant::now();
    let mut events = Vec::new();
    for (from, msg) in shared.plugins.take_results() {
        let (id, answer) = match msg {
            WorkerToService::TextRead(done) => (
                done.task,
                Answer::Text {
                    cut: done.cut,
                    text: done.text,
                    boxes: done.boxes,
                },
            ),
            WorkerToService::Tagged(tagged) => (
                tagged.task,
                Answer::Tags {
                    categories: tagged.categories,
                    description: tagged.description.unwrap_or_default(),
                },
            ),
            WorkerToService::TaskFailed { id, reason } => (id, Answer::Failed(reason)),
            WorkerToService::GivenBack { id, .. } => (id, Answer::GivenBack),
            WorkerToService::ModelLoaded { id } => (id, Answer::ModelLoaded),
            WorkerToService::ModelRefused { id, reason } => (id, Answer::ModelRefused(reason)),
            _ => continue,
        };
        events.extend(queue.answer(&from, id, answer, now));
    }
    if let Some(db) = compared {
        // Nothing waits for it, as for the opening of a file below.
        drop(guard);
        let online = queue::online_only(&db);
        drop(db);
        let back = back_on_disk(shared, online, &readings, &before);
        guard = images.state();
        if let Some(queue) = &mut guard.queue {
            queue.on_disk(&back);
        }
    }
    let mut opened = None;
    for _ in 0..OPENS_PER_TICK {
        let st = &mut *guard;
        // Locked while a file was being opened.
        let Some(queue) = &mut st.queue else {
            break;
        };
        let mut port = Port {
            shared,
            readings: &readings,
            opened: opened.take(),
            wanted: None,
            late: &st.late,
            slow: &st.slow,
            offline: &offline,
        };
        events.extend(queue.step(Instant::now(), &mut port));
        let wanted = port.wanted;
        if let Some(why) = queue.problem().map(str::to_owned) {
            st.store_failed(shared, &why);
            break;
        }
        let Some((path, kind)) = wanted else {
            break;
        };
        let Some(reading) = readings.iter().find(|r| r.kind == kind) else {
            break;
        };
        // Opened while nothing waits for it: a drive or a network folder
        // may take long.
        drop(guard);
        let root = on(&path, &before).map(|i| i.root.clone());
        let got = open_in_time(shared, &path, root.as_deref().unwrap_or(&path), reading);
        guard = images.state();
        if matches!(got, Opened::Late) {
            guard.late.extend(root);
            guard.slow.note(&path, Instant::now());
        } else {
            guard.slow.0.remove(&path);
        }
        opened = Some((path, got));
    }
    // A worker that cannot load its model cannot work: it is disabled
    // with what it said.
    if let Some(queue) = &guard.queue {
        for p in &picked {
            if let Some(reason) = queue.model_refused(p.kind) {
                shared.plugins.turn_off(&p.pick.worker, reason);
            }
        }
    }
    tell(shared, events);
}

/// Tells the log of the files that were not read, and the window of
/// plugins that became slow or are no longer.
fn tell(shared: &Shared, events: Vec<Event>) {
    for event in events {
        let name = |folder: &str| {
            let workers = shared.plugins.workers();
            let found = workers.iter().find(|w| w.folder == folder);
            found.map_or_else(|| folder.to_owned(), |w| w.name.clone())
        };
        shared.broadcast(&match event {
            Event::NotRead {
                worker,
                path,
                reason,
            } => {
                let name = name(&worker);
                shared
                    .log
                    .warn(format!("plugin {name}: {path}: not read: {reason}"));
                continue;
            }
            Event::Slow {
                worker,
                now_per_min,
                normal_per_min,
            } => Notice::WorkerSlow {
                worker: name(&worker),
                now_per_min,
                normal_per_min,
            },
            Event::Recovered { worker } => Notice::WorkerRecovered {
                worker: name(&worker),
            },
        });
    }
}

/// Tells the store of the drives and folders that moved or were removed.
fn places_changed(shared: &Shared, conf: &ImagesConf, st: &mut State) {
    if protection_of(&conf.protection) == Protection::None {
        shared.images.places().clear();
        return;
    }
    if shared.images.places().is_empty() {
        return;
    }
    let Some(db) = st.db.clone().filter(|db| !db.locked()) else {
        return;
    };
    // The list is not held while the settings are asked: who adds to it may
    // hold those.
    let mut places = std::mem::take(&mut *shared.images.places());
    while let Some(place) = places.first() {
        let done = match place {
            Place::Moved(moves) => db.move_folders(moves),
            // What another source has too stays.
            Place::Removed(folder) => {
                let mut kept: Vec<String> = indexed(shared).into_iter().map(|i| i.root).collect();
                let s = shared.settings();
                kept.extend(s.settings.sources.iter().map(|x| x.place.clone()));
                drop(s);
                kept.retain(|k| !k.is_empty());
                db.delete_under(folder, &kept)
            }
            Place::Excluded => delete_excluded(shared, &db),
            Place::NotRead(folder, plugins) => delete_text_of(shared, &db, folder, plugins),
        };
        match done {
            Ok(_) => {
                places.remove(0);
            }
            Err(e) => {
                if e.is_store() {
                    st.store_failed(shared, &e.to_string());
                }
                break;
            }
        }
    }
    // What is left is told again later.
    shared.images.places().splice(0..0, places);
}

/// What was excluded while the store was locked is told to it after a restart
/// too: every excluded folder and plugin of the settings.
fn tell_excluded(shared: &Shared) {
    let sources = shared.settings().settings.sources.clone();
    for s in sources {
        if !s.without_plugins.is_empty() {
            let gone = Place::NotRead(s.place, s.without_plugins);
            shared.images.place_changed(gone);
        }
    }
    shared.images.place_changed(Place::Excluded);
}

/// The full paths of the excluded folders of all sources. One of a drive
/// that is away is not among them when another drive is in its place.
fn excluded_folders(sources: &[Source]) -> Vec<String> {
    let mut folders = Vec::new();
    for s in sources.iter().filter(|s| !s.place.is_empty()) {
        // Each network folder has a key of its own, and its place is its
        // own.
        let other = |o: &&Source| o.drive != s.drive && !(o.is_network() && s.is_network());
        let others = sources.iter().filter(other);
        let others: Vec<&Source> = others
            .filter(|o| !o.place.is_empty() && same_or_under(&o.place, &s.place))
            .collect();
        for folder in &s.excluded {
            let full = Path::new(&s.place).join(folder).display().to_string();
            if !others.iter().any(|o| same_or_under(&full, &o.place)) {
                folders.push(full);
            }
        }
    }
    folders
}

/// Deletes what plugins read in the excluded folders. A source inside one, on
/// another drive, keeps its text.
fn delete_excluded(shared: &Shared, db: &MediaDb) -> media_db::Result<u64> {
    let sources = shared.settings().settings.sources.clone();
    let folders = excluded_folders(&sources);
    if folders.is_empty() {
        return Ok(0);
    }
    let mut pass = db.pass();
    let places = sources.into_iter().map(|s| s.place);
    pass.keep(
        places
            .filter(|p| folders.iter().any(|f| same_or_under(p, f)))
            .collect(),
    );
    pass.finish(Some(&folders)).map(|end| end.removed)
}

/// Deletes what the `plugins` read in a drive or folder they are excluded
/// from, disabled ones too. What another plugin may have read stays, and so
/// does the text of a folder inside that is indexed on its own.
fn delete_text_of(
    shared: &Shared,
    db: &MediaDb,
    folder: &str,
    plugins: &[String],
) -> media_db::Result<u64> {
    let sources = shared.settings().settings.sources.clone();
    let Some(source) = sources.iter().find(|s| s.place == folder) else {
        return Ok(0);
    };
    let others = sources.iter().filter(|s| s.volume != source.volume);
    let inside = others.filter(|s| same_or_under(&s.place, folder));
    let workers = shared.plugins.workers();
    let mut pass = db.pass();
    pass.keep(inside.map(|s| s.place.clone()).collect());
    let mut deletes = false;
    for (task, kinds) in [
        (Task::Ocr, [WorkKind::Ocr, WorkKind::Tag].as_slice()),
        (Task::Text, &[WorkKind::Text]),
    ] {
        let does = |w: &&WorkerInfo| kinds.iter().any(|kind| w.tasks.contains(kind));
        let doing: Vec<_> = workers.iter().filter(does).collect();
        if doing.iter().any(|w| plugins.contains(&w.folder))
            && doing
                .iter()
                .all(|w| source.without_plugins.contains(&w.folder))
        {
            deletes = true;
        } else {
            pass.leave(task);
        }
    }
    if !deletes {
        return Ok(0);
    }
    pass.finish(Some(&[folder.to_owned()]))
        .map(|end| end.removed)
}

/// Every drive and folder of the index and the settings, when the index
/// knows the files of all of them: what the store has of any other place is
/// left from one that is gone. `None` while that cannot be told.
fn all_places(shared: &Shared, before: &[Indexed], after: &[Indexed]) -> Option<Vec<String>> {
    if before
        .iter()
        .chain(after)
        .any(|i| i.scanning || i.entries == 0)
    {
        return None;
    }
    let s = shared.settings();
    if !s.is_writable() {
        return None;
    }
    let mut places: Vec<String> = s.settings.sources.iter().map(|x| x.place.clone()).collect();
    drop(s);
    if places.iter().any(String::is_empty) {
        return None;
    }
    places.extend(shared.index.volumes().into_iter().map(|v| v.root));
    Some(places)
}

type Opening = Arc<Mutex<Vec<String>>>;

fn opening_on(opening: &Opening) -> std::sync::MutexGuard<'_, Vec<String>> {
    opening.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The files that took too long to open: since when, and how long each is
/// left alone, so that the others of its drive or folder have their turn.
#[derive(Default)]
struct Slow(HashMap<String, (Instant, Duration)>);

impl Slow {
    fn note(&mut self, path: &str, now: Instant) {
        let wait = self.0.get(path).map_or(SLOW_AGAIN, |(_, w)| *w * 2);
        self.0.insert(path.to_owned(), (now, wait));
    }

    fn waits(&self, path: &str, now: Instant) -> bool {
        let noted = self.0.get(path);
        noted.is_some_and(|(since, wait)| now.duration_since(*since) < *wait)
    }
}

/// What came of opening a file for a worker.
enum Opened {
    File(hand::Handed),
    Refused(Refused),
    /// Its whole folder is away, as on an unplugged drive.
    Away,
    /// It took too long.
    Late,
}

/// Opens a file for a worker.
fn open(path: &str, folders: &[String], reads: hand::Reads) -> Opened {
    match hand::open(path, folders, reads) {
        Ok(handed) => Opened::File(handed),
        Err(Refused::Gone | Refused::Fault)
            if folder_of(path, folders).is_some_and(|folder| !Path::new(folder).is_dir()) =>
        {
            Opened::Away
        }
        Err(refused) => Opened::Refused(refused),
    }
}

/// [`open`] on a thread of its own, waited for up to [`OPEN_LIMIT`].
/// `root`: the drive or folder it is on.
fn open_in_time(shared: &Shared, path: &str, root: &str, reading: &Reading) -> Opened {
    let (path, folders) = (path.to_owned(), reading.scope.folders.clone());
    let endings = reading.endings.clone();
    let reads = move |ending: &str| endings.iter().any(|e| e == ending);
    in_time(
        OPEN_LIMIT,
        &shared.stopping,
        &shared.images.opening,
        root,
        move || open(&path, &folders, &reads),
    )
    .unwrap_or(Opened::Late)
}

/// Those of the files counted as only online that are on the disk now. None
/// is opened.
fn back_on_disk(
    shared: &Shared,
    online: Vec<Online>,
    readings: &[Reading],
    indexed: &[Indexed],
) -> Vec<Online> {
    /// Files looked at in one go.
    const PART: usize = 1000;
    let mut places: HashMap<String, Vec<Online>> = HashMap::new();
    for file in online {
        let reading = readings.iter().find(|r| r.kind == file.kind);
        let place = on(&file.path, indexed).filter(|i| !i.offline);
        if let (Some(_), Some(place)) = (reading, place) {
            places.entry(place.root.clone()).or_default().push(file);
        }
    }
    let mut back = Vec::new();
    for (root, files) in places {
        for part in files.chunks(PART) {
            let part = part.to_vec();
            let look = move || {
                let there = part.into_iter().filter(|file| hand::on_disk(&file.path));
                there.collect::<Vec<_>>()
            };
            let opening = &shared.images.opening;
            match in_time(OPEN_LIMIT, &shared.stopping, opening, &root, look) {
                Some(there) => back.extend(there),
                None => break,
            }
        }
    }
    back
}

/// What `work` gives, unless it takes longer than `limit` or the service
/// stops. It is left behind then; until it comes back, no other is begun on
/// that `root`.
fn in_time<T: Send + 'static>(
    limit: Duration,
    stopping: &AtomicBool,
    running: &Opening,
    root: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    const LOOK: Duration = Duration::from_millis(50);
    {
        let mut on = opening_on(running);
        if on.iter().any(|r| r == root) {
            return None;
        }
        on.push(root.to_owned());
    }
    let (ends, root) = (Arc::clone(running), root.to_owned());
    let over = move || opening_on(&ends).retain(|r| *r != root);
    let not_begun = over.clone();
    let (tell, told) = mpsc::channel();
    let begun = thread::Builder::new()
        .name("image-open".into())
        .spawn(move || {
            let got = work();
            // Before the answer: the next file is on the same root.
            over();
            let _ = tell.send(got);
        });
    if begun.is_err() {
        not_begun();
        return None;
    }
    let start = Instant::now();
    loop {
        match told.recv_timeout(LOOK) {
            Ok(got) => return Some(got),
            Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => {
                if start.elapsed() >= limit || stopping.load(Ordering::SeqCst) {
                    return None;
                }
            }
        }
    }
}

/// A drive or folder of the index: its root, whether it is there, whether a
/// scan of it is under way, and how many entries the index has of it.
pub(crate) struct Indexed {
    pub volume: u32,
    pub root: String,
    pub offline: bool,
    pub scanning: bool,
    pub entries: usize,
}

/// The drives and folders of the index.
fn indexed(shared: &Shared) -> Vec<Indexed> {
    let volumes = shared.index.volumes().into_iter();
    volumes
        .filter(|v| !shared.index.is_hidden(v.id))
        .map(|v| Indexed {
            volume: v.id.0,
            offline: matches!(
                shared.index.state(v.id),
                Some(index_store::VolumeState::Offline { .. })
            ),
            scanning: shared.index.state(v.id) == Some(index_store::VolumeState::Updating),
            entries: shared.index.volume_stats(v.id).map_or(0, |s| s.0),
            root: v.root,
        })
        .collect()
}

/// The drive or folder of the index that `folder` is on: of two, one
/// inside the other, the inner one.
fn on<'a>(folder: &str, indexed: &'a [Indexed]) -> Option<&'a Indexed> {
    indexed
        .iter()
        .filter(|i| same_or_under(folder, &i.root))
        .max_by_key(|i| i.root.len())
}

/// Whether `folder` is `root` or lies below it.
pub(crate) fn same_or_under(folder: &str, root: &str) -> bool {
    let root = root.trim_end_matches(is_separator);
    let same = |a: &str, b: &str| {
        if cfg!(windows) {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    folder
        .get(..root.len())
        .is_some_and(|head| same(head, root))
        && folder[root.len()..].chars().next().is_none_or(is_separator)
}

/// The folders worked on that the index knows the files of. For the others no
/// image is taken as gone: their drive is not in the index, is being
/// scanned, or has nothing in it yet.
pub(crate) fn settled(folders: &[String], indexed: &[Indexed]) -> Vec<String> {
    folders
        .iter()
        .filter(|folder| on(folder, indexed).is_some_and(|i| !i.scanning && i.entries > 0))
        .cloned()
        .collect()
}

/// The files the readings are done on, as the index has them. A file that
/// OCR reads is not read as a document too.
fn index_files(shared: &Shared, readings: &[Reading]) -> Found {
    let sep = std::path::MAIN_SEPARATOR;
    let folders = readings.iter().flat_map(|r| &r.known);
    let prefixes: Vec<Vec<u8>> = folders
        .map(|folder| {
            let mut prefix = index_store::fold::fold(folder.trim_end_matches(is_separator));
            prefix.push(sep as u8);
            prefix
        })
        .collect();
    let count = prefixes.len();
    if count == 0 {
        return Found::default();
    }
    let filter = |e: &EntryView| {
        !e.is_dir && readings.iter().any(|r| r.reads(e.name)) && (0..count).any(|i| e.below(i))
    };
    let now = i64::try_from(now_ms() / 1000).unwrap_or(i64::MAX);
    let rest = i64::try_from(shared.plugins.timing.settled_after.as_secs()).unwrap_or(0);
    // All in one look: between two the index may change, and a file missed
    // by that would lose what was read from it.
    let found = Mutex::new(Found::default());
    let take = |e: &EntryView, path: &str| {
        let read = |r: &&Reading| r.reads(e.name) && in_scope(path, &r.known, &r.scope.exclude);
        // OCR and tags are first in the list.
        let Some(reading) = readings.iter().find(read) else {
            return false;
        };
        let image = Image {
            path: path.to_owned(),
            size: e.size,
            modified: e.modified,
        };
        let mut found = found.lock().unwrap_or_else(PoisonError::into_inner);
        if (now - rest + 1..=now).contains(&e.modified) {
            found.changing.push(image.path);
        } else if reading.kind == WorkKind::Text {
            found.documents.push(image);
        } else {
            found.images.push(image);
        }
        true
    };
    shared.index.search(&SearchRequest {
        terms: Vec::new(),
        match_case: false,
        sort: SortKey::Name,
        descending: false,
        start: 0,
        end: 0,
        volumes: None,
        filter: Some(&filter as &EntryFilter),
        path_filter: Some(&take as &PathFilter),
        also: None,
        stop: None,
        folders: prefixes,
    });
    let mut found = found.into_inner().unwrap_or_else(PoisonError::into_inner);
    for list in [&mut found.images, &mut found.documents] {
        list.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    }
    found
}

/// Whether a file is worked on: of the `folders` and those left out that it
/// is under, the innermost decides.
fn in_scope(path: &str, folders: &[String], exclude: &[String]) -> bool {
    // Compared as the handing over and the store compare paths.
    let inner = |list: &[String]| folder_of(path, list).map(str::len);
    inner(folders) > inner(exclude)
}

/// The worker plugins, as the queue reaches them.
struct Port<'a> {
    shared: &'a Shared,
    readings: &'a [Reading],
    /// The file that was asked for last, and what came of opening it.
    opened: Option<(String, Opened)>,
    /// The file to open next.
    wanted: Option<(String, WorkKind)>,
    late: &'a [String],
    slow: &'a Slow,
    offline: &'a [String],
}

impl Workers for Port<'_> {
    fn run(&self, worker: &str) -> Option<u64> {
        self.shared.plugins.worker_run(worker)
    }

    fn end(&self, worker: &str, run: u64) -> End {
        self.shared.plugins.worker_end(worker, run)
    }

    fn load(&mut self, worker: &str, run: u64, kind: WorkKind, model: &str) -> Option<RequestId> {
        let plugins = &self.shared.plugins;
        let does = plugins
            .workers()
            .iter()
            .any(|w| w.folder == worker && w.tasks.contains(&kind));
        // The model lies in the worker's own unpacked plugin.
        let path = plugins.dir.join(worker).join(model);
        if !does || !core_protocol::images::model_file_ok(model) || !path.is_file() {
            return None;
        }
        plugins.load_model(worker, run, kind, path.display().to_string())
    }

    fn work(&mut self, worker: &str, run: u64, kind: WorkKind, image: ImageId, path: &str) -> Sent {
        let Some(reading) = self.readings.iter().find(|r| r.kind == kind) else {
            return Sent::NotNow;
        };
        if !in_scope(path, &reading.scope.folders, &reading.scope.exclude) {
            return Sent::Refused(Refused::Outside.to_string());
        }
        // Not asked for: that alone may take long.
        if folder_of(path, self.offline).is_some()
            || folder_of(path, self.late).is_some()
            || self.slow.waits(path, Instant::now())
        {
            return Sent::Wait;
        }
        // A page of a preview goes first, and its time must not count as
        // this image's.
        if self.shared.plugins.answer_awaited() {
            return Sent::NotNow;
        }
        let handed = match self.opened.take_if(|(opened, _)| opened == path) {
            None => {
                // One at a time: the other kind of work asks again.
                self.wanted.get_or_insert_with(|| (path.to_owned(), kind));
                return Sent::NotNow;
            }
            Some((_, Opened::File(handed))) => handed,
            Some((_, Opened::Away | Opened::Late)) => return Sent::Wait,
            Some((_, Opened::Refused(refused))) => {
                return match refused {
                    Refused::Gone => Sent::Gone,
                    Refused::NoAccess => Sent::NoAccess,
                    Refused::OnlineOnly => Sent::OnlineOnly,
                    Refused::InUse => Sent::Wait,
                    other => Sent::Refused(other.to_string()),
                };
            }
        };
        let extension = handed.extension;
        let task = |id, file| match kind {
            WorkKind::Ocr => WorkerTask::Ocr {
                id,
                image,
                file,
                extension,
            },
            WorkKind::Text => WorkerTask::Text {
                id,
                image,
                file,
                extension,
            },
            _ => WorkerTask::Tag {
                id,
                image,
                file,
                extension,
                categories: Vec::new(),
            },
        };
        let plugins = &self.shared.plugins;
        match plugins.hand_work(worker, run, &handed.file, task) {
            Ok(id) => Sent::Id(id),
            Err(_) => Sent::NotNow,
        }
    }
}

fn clip(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s
}

/// The size of a file on disk; 0 when it is not there.
pub(crate) fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

/// What plugins keep and the work on files, for the status answer.
/// Called without other locks.
pub(crate) fn status(shared: &Shared) -> ImagesStatus {
    let conf = shared.settings().settings.images.clone();
    let picked = picks(shared);
    let protection = protection_of(&conf.protection);
    let mut st = shared.images.state();
    let now = Instant::now();
    let converting = st.db.as_ref().is_some_and(|db| db.to_convert());
    let locked = !converting && st.db.as_ref().is_some_and(|db| db.locked());
    let counts = st.db.as_ref().and_then(|db| db.counts().ok());
    let stored_now = file_size(&shared.images.data.join(media_db::FILE));
    let aside = file_size(&shared.images.data.join(media_db::BAD));
    let stored_bytes = stored_now + aside;
    let holds = |db: &media_db::MediaDb| db.holds_records().unwrap_or(true);
    let stored_any = aside > 0 || stored_now > 0 && st.db.as_deref().is_none_or(holds);
    let mut notices = Vec::new();
    notices.extend(st.store_problem.clone());
    if converting && st.store_problem.is_none() {
        notices.push(format!(
            "Stored text is being converted to a new format: {}%",
            shared.images.converted.load(Ordering::Relaxed)
        ));
    }
    if !picked.is_empty() && locked {
        notices.push(LOCKED.to_owned());
    }
    if let Some(problem) = &st.key_problem {
        notices.push(problem.clone());
    }
    if st.unsettled {
        notices
            .push("Some drives are still being indexed. Their files are read after that.".into());
    }
    let work = KINDS
        .into_iter()
        .map(|kind| {
            let row = counts
                .as_ref()
                .map(|c| c.work[task_of(kind) as usize])
                .unwrap_or_default();
            let pick = picked.iter().find(|p| p.kind == kind).map(|p| &p.pick);
            WorkStatus {
                task: kind,
                waiting: row[0],
                done: row[1],
                failed: row[2],
                skipped: row[3],
                no_access: row[4],
                online_only: row[5],
                cut: counts.as_ref().map_or(0, |c| c.cut[task_of(kind) as usize]),
                per_minute: st.queue.as_mut().map_or(0.0, |q| q.per_minute(kind, now)),
                worker: pick.map(|p| p.worker.clone()).unwrap_or_default(),
            }
        })
        .collect();
    notices.truncate(MAX_IMAGE_NOTICES);
    ImagesStatus {
        on: !picked.is_empty(),
        protection,
        locked,
        locked_at: if locked { st.locked_at } else { 0 },
        problem: clip(
            st.key_problem
                .clone()
                .filter(|_| locked)
                .unwrap_or_default(),
            MAX_MESSAGE,
        ),
        ask_password: conf.ask_password,
        can_keep_password: !st.plain_key,
        key_file: conf.key_file.clone(),
        images: counts.as_ref().map_or(0, |c| c.images),
        stored_bytes,
        stored_any,
        work,
        notices: notices.into_iter().map(|n| clip(n, MAX_MESSAGE)).collect(),
    }
}

/// A count with a comma between the thousands.
fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// About how long `waiting` files take at `per_minute`.
fn time_left(waiting: u64, per_minute: f32) -> String {
    let minutes = (waiting as f32 / per_minute).round().max(1.0) as u64;
    let plural = |n: u64, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
    match minutes {
        0..=89 => plural(minutes, "minute"),
        90..=2879 => plural((minutes + 30) / 60, "hour"),
        _ => plural((minutes + 720) / 1440, "day"),
    }
}

/// What a worker is doing, for its row: `work` are the kinds of work it
/// does, `hardware` what it runs on, `waits` why nothing is read now,
/// `indexing` whether a drive it works on is being indexed.
pub(crate) fn worker_activity(
    work: &[&WorkStatus],
    hardware: &str,
    waits: Option<&str>,
    indexing: bool,
) -> String {
    let sum = |of: fn(&WorkStatus) -> u64| work.iter().map(|w| of(w)).sum::<u64>();
    let waiting = sum(|w| w.waiting);
    let failed = sum(|w| w.failed);
    let skipped = sum(|w| w.skipped);
    let cut = sum(|w| w.cut);
    // Not opened, so not among the finished ones.
    let no_access = sum(|w| w.no_access);
    let online_only = sum(|w| w.online_only);
    let finished = sum(|w| w.done) + failed + skipped;
    let total = waiting + finished;
    let on = if hardware.is_empty() {
        String::new()
    } else {
        format!(", on {hardware}")
    };
    if let Some(why) = waits {
        return format!("Waiting: {why}");
    }
    if waiting == 0 && indexing {
        let mut line = "Waiting: drives are still being indexed".to_owned();
        if finished > 0 {
            line.push_str(&format!(". Done so far: {} files", count(finished)));
        }
        return line;
    }
    if total + no_access + online_only == 0 {
        return format!("Idle: no files to index{on}");
    }
    let mut apart = String::new();
    for (n, what) in [
        (failed, "failed"),
        (skipped, "skipped as too slow"),
        (no_access, "no access"),
        (online_only, "online only"),
        (cut, "indexed only in part"),
    ] {
        if n > 0 {
            apart.push_str(&format!(", {} {what}", count(n)));
        }
    }
    if waiting == 0 {
        return format!("Done: {} files{apart}{on}", count(finished));
    }
    let per_minute: f32 = work.iter().map(|w| w.per_minute).sum();
    let mut line = format!("Indexing: {} of {} files", count(finished), count(total));
    if per_minute > 0.0 {
        let speed = if per_minute >= 90.0 {
            format!("{:.0} a second", per_minute / 60.0)
        } else {
            format!("{per_minute:.0} a minute")
        };
        line.push_str(&format!(
            ", {speed}, about {} left",
            time_left(waiting, per_minute)
        ));
    }
    line + &apart + &on
}

/// Fills in what each enabled plugin is doing.
pub(crate) fn activities(shared: &Shared, plugins: &mut [PluginStatus], images: &ImagesStatus) {
    let workers = shared.plugins.workers();
    let sources = shared.settings().settings.sources.clone();
    let indexed = indexed(shared);
    let failed = {
        let st = shared.images.state();
        st.store_problem.is_some() || st.db.as_ref().is_some_and(|db| db.to_convert())
    };
    let waits = images.notices.first().map(String::as_str).filter(|_| {
        failed
            || images.locked
            || images.work.iter().all(|w| {
                w.waiting + w.done + w.failed + w.skipped + w.no_access + w.online_only == 0
            })
    });
    for plugin in plugins.iter_mut().filter(|p| p.on) {
        plugin.activity = match plugin.state {
            PluginState::Starting => "Starting".to_owned(),
            PluginState::Restarting if !plugin.reason.is_empty() => {
                let why = std::mem::take(&mut plugin.reason);
                clip(format!("Could not start, trying again: {why}"), MAX_MESSAGE)
            }
            PluginState::Restarting => "Starting again after it stopped".to_owned(),
            PluginState::Running if plugin.kind == PluginKind::Search => "Idle".to_owned(),
            PluginState::Running => {
                let worker = workers.iter().find(|w| w.folder == plugin.folder);
                let hardware = worker
                    .and_then(|w| w.hardware.as_ref())
                    .map(|h| h.line())
                    .unwrap_or_default();
                let work: Vec<&WorkStatus> = images
                    .work
                    .iter()
                    .filter(|w| w.worker == plugin.folder)
                    .collect();
                let scope = scope_of(&plugin.folder, &sources, &indexed);
                let indexing = scope
                    .folders
                    .iter()
                    .any(|folder| on(folder, &indexed).is_some_and(|i| i.scanning));
                clip(
                    worker_activity(&work, &hardware, waits, indexing),
                    MAX_MESSAGE,
                )
            }
            _ => String::new(),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work(waiting: u64, done: u64, failed: u64, skipped: u64, per_minute: f32) -> WorkStatus {
        WorkStatus {
            task: WorkKind::Ocr,
            waiting,
            done,
            failed,
            skipped,
            no_access: 0,
            online_only: 0,
            cut: 0,
            per_minute,
            worker: "ocr".into(),
        }
    }

    #[test]
    fn a_worker_says_what_it_is_doing() {
        let card = "AMD Radeon RX 9070 XT (GPU), 16 GB";
        let reading = work(50_760, 1_228, 12, 0, 900.0);
        assert_eq!(
            worker_activity(&[&reading], card, None, false),
            "Indexing: 1,240 of 52,000 files, 15 a second, about 56 minutes left, \
             12 failed, on AMD Radeon RX 9070 XT (GPU), 16 GB"
        );
        // Slower than three in two seconds reads by the minute.
        let slow = work(600, 0, 0, 0, 20.0);
        assert_eq!(
            worker_activity(&[&slow], "", None, false),
            "Indexing: 0 of 600 files, 20 a minute, about 30 minutes left"
        );
        // No speed is known before the first file is done.
        let first = work(19, 0, 0, 0, 0.0);
        assert_eq!(
            worker_activity(&[&first], "", None, false),
            "Indexing: 0 of 19 files"
        );
        let done = work(0, 51_988, 12, 0, 0.0);
        assert_eq!(
            worker_activity(&[&done], card, None, false),
            "Done: 52,000 files, 12 failed, on AMD Radeon RX 9070 XT (GPU), 16 GB"
        );
        let skipped = work(0, 7, 0, 2, 0.0);
        assert_eq!(
            worker_activity(&[&skipped], "", None, false),
            "Done: 9 files, 2 skipped as too slow"
        );
        let cut = WorkStatus {
            cut: 3,
            ..work(0, 52_000, 0, 0, 0.0)
        };
        assert_eq!(
            worker_activity(&[&cut], "", None, false),
            "Done: 52,000 files, 3 indexed only in part"
        );
        let apart = WorkStatus {
            no_access: 284,
            online_only: 1_228,
            ..work(0, 1_201, 3, 0, 0.0)
        };
        assert_eq!(
            worker_activity(&[&apart], "", None, false),
            "Done: 1,204 files, 3 failed, 284 no access, 1,228 online only"
        );
        let none_opened = WorkStatus {
            no_access: 1,
            ..work(0, 0, 0, 0, 0.0)
        };
        assert_eq!(
            worker_activity(&[&none_opened], "", None, false),
            "Done: 0 files, 1 no access"
        );
        assert_eq!(
            worker_activity(&[&work(0, 0, 0, 0, 0.0)], "", None, false),
            "Idle: no files to index"
        );
        assert_eq!(
            worker_activity(&[], "", None, false),
            "Idle: no files to index"
        );
        assert_eq!(
            worker_activity(&[&reading], card, Some("Stored text is locked"), false),
            "Waiting: Stored text is locked"
        );
    }

    #[test]
    fn a_worker_with_nothing_left_says_that_drives_are_being_indexed() {
        assert_eq!(
            worker_activity(&[&work(0, 20, 0, 0, 0.0)], "", None, true),
            "Waiting: drives are still being indexed. Done so far: 20 files"
        );
        assert_eq!(
            worker_activity(&[], "", None, true),
            "Waiting: drives are still being indexed"
        );
        assert_eq!(
            worker_activity(&[&work(19, 0, 0, 0, 0.0)], "", None, true),
            "Indexing: 0 of 19 files"
        );
    }

    /// A store as format 2 left it, unlocked and waiting for its conversion.
    fn old_store(name: &str) -> (PathBuf, State) {
        const META: redb::TableDefinition<&[u8], &[u8]> = redb::TableDefinition::new("meta");
        let dir = std::env::temp_dir().join(format!("cs-old-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let secret = Secret::password("correct horse");
        let (db, _) = MediaDb::open(&dir).unwrap();
        db.init(&secret, media_db::Cost::STANDARD).unwrap();
        drop(db);
        let file = redb::Database::open(dir.join(media_db::FILE)).unwrap();
        let tx = file.begin_write().unwrap();
        tx.open_table(META)
            .unwrap()
            .insert(b"format".as_slice(), 2u32.to_be_bytes().as_slice())
            .unwrap();
        tx.commit().unwrap();
        drop(file);
        let (db, _) = MediaDb::open(&dir).unwrap();
        assert!(db.unlock(&secret).unwrap());
        assert!(db.to_convert());
        let st = State {
            db: Some(Arc::new(db)),
            ..State::default()
        };
        (dir, st)
    }

    #[test]
    fn lock_now_takes_the_key_of_a_store_that_is_being_converted() {
        let (dir, mut st) = old_store("lock");
        st.convert_at = Some((Instant::now(), CONVERT_AGAIN));
        st.store_problem = Some(NO_ROOM.into());
        st.lock();
        let db = st.db.take().unwrap();
        assert!(!db.to_convert() && db.locked());
        assert!(st.locked_at > 0 && st.password_wanted);
        assert!(st.convert_at.is_none() && st.store_problem.is_none());
        drop(db);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_password_changed_during_a_clean_up_brings_the_next_one_forward() {
        let stopped = Err(media_db::Error::Stopped);
        assert_eq!(tidy_wait(&stopped, true), Duration::ZERO);
        assert_eq!(tidy_wait(&Ok(true), true), Duration::ZERO);
        assert_eq!(tidy_wait(&Ok(true), false), TIDY_AGAIN);
        // Something reads it, or the drive is full.
        assert_eq!(tidy_wait(&Ok(false), true), TIDY_LOOK);
        let full = io::Error::from(io::ErrorKind::StorageFull);
        assert_eq!(tidy_wait(&Err(full.into()), true), TIDY_AGAIN);
    }

    #[test]
    fn a_password_kept_as_typed_is_replaced_by_its_key() {
        let dir = std::env::temp_dir().join(format!("cs-kept-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let images = Images::new(&dir, false, KeyStore::default());
        let (db, _) = MediaDb::open(&dir).unwrap();
        db.init(&Secret::password("correct horse"), media_db::Cost::STANDARD)
            .unwrap();
        let sealed = images.keys.seal(b"correct horse").unwrap();
        if keystore::is_sealed(&sealed) {
            images.save_sealed(&images.pass_path(), &sealed).unwrap();
            for _ in 0..2 {
                let key = images.kept_password(&db).unwrap();
                assert!(db.check(&Secret::kept(key, None).unwrap()).unwrap());
                let now = images
                    .keys
                    .unseal(&fs::read(images.pass_path()).unwrap())
                    .unwrap();
                assert!(now.starts_with(KEPT_KEY));
                assert!(!now.windows(7).any(|w| w == b"correct"));
            }
        }
        drop(db);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nothing_waits_while_files_are_compared_with_the_store() {
        let images = Images::new(Path::new("nowhere"), false, KeyStore::default());
        let db = Arc::new(MediaDb::in_memory().unwrap());
        let queue = || Some(Queue::new(Arc::clone(&db), Default::default()));
        images.pass_wanted.store(false, Ordering::Relaxed);
        images.state().queue = queue();
        let free = || images.state.try_lock().is_ok();
        let (held, was_free) = images.unheld(images.state(), free).unwrap();
        assert!(was_free, "searches and Settings go on");
        assert!(!free(), "held again to store what was found");
        drop(held);
        assert!(!images.pass_wanted.load(Ordering::Relaxed));

        // Locked meanwhile: nothing is stored, and it is done again.
        let lock = || images.state().lock();
        assert!(images.unheld(images.state(), lock).is_none());
        assert!(images.pass_wanted.load(Ordering::Relaxed));
        assert!(free());
    }

    #[test]
    fn after_a_wrong_password_the_next_one_waits() {
        let images = Images::new(Path::new("nowhere"), false, KeyStore::default());
        assert_eq!(images.guarded(|| Ok(false)), Ok(false));
        let refused = images.guarded(|| panic!("looked at")).unwrap_err();
        assert_eq!(refused, "Too many wrong passwords. Try again in 1 second.");
        thread::sleep(Duration::from_millis(1100));
        assert_eq!(images.guarded(|| Ok(false)), Ok(false));
        thread::sleep(Duration::from_millis(1100));
        assert!(images.guarded(|| Ok(true)).is_err(), "two seconds now");
        thread::sleep(Duration::from_millis(1000));
        assert_eq!(images.guarded(|| Ok(true)), Ok(true));
        assert_eq!(images.guarded(|| Ok(true)), Ok(true));
    }

    #[test]
    fn counts_and_times_read_plainly() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1_000), "1,000");
        assert_eq!(count(1_234_567), "1,234,567");
        assert_eq!(time_left(1, 60.0), "1 minute");
        assert_eq!(time_left(100, 60.0), "2 minutes");
        assert_eq!(time_left(60 * 89, 60.0), "89 minutes");
        assert_eq!(time_left(60 * 90, 60.0), "2 hours");
        assert_eq!(time_left(60 * 60, 1.0), "3 days");
    }

    #[test]
    fn a_plugin_reads_the_locations_it_is_not_excluded_from() {
        let sep = std::path::MAIN_SEPARATOR;
        let at = |parts: &[&str]| format!("{sep}{}", parts.join(&sep.to_string()));
        let of = |volume, root: String| Indexed {
            volume,
            ..indexed(&root, false, 10)
        };
        let index = [
            of(1, at(&["data"])),
            of(2, at(&["data", "photos"])),
            of(3, at(&["music"])),
        ];
        let source = |volume, excluded: &[&str], without: &[&str]| Source {
            volume,
            excluded: excluded.iter().map(|e| (*e).to_owned()).collect(),
            without_plugins: without.iter().map(|p| (*p).to_owned()).collect(),
            ..Source::default()
        };
        let sources = [
            source(1, &["old"], &["ocr"]),
            source(2, &[], &["documents"]),
            source(3, &[], &["ocr"]),
        ];
        let reads = |worker: &str, path: &[&str]| {
            let scope = scope_of(worker, &sources, &index);
            in_scope(&at(path), &scope.folders, &scope.exclude)
        };
        // Of two, one inside the other, the inner one decides.
        assert!(reads("ocr", &["data", "photos", "a.png"]));
        assert!(!reads("ocr", &["data", "a.png"]));
        assert!(!reads("ocr", &["music", "a.png"]));
        assert!(!reads("documents", &["data", "photos", "a.pdf"]));
        assert!(reads("documents", &["data", "a.pdf"]));
        // In an excluded folder no plugin reads.
        assert!(!reads("documents", &["data", "old", "a.pdf"]));
        // A location without settings is read by all.
        let scope = scope_of("ocr", &[], &index);
        assert_eq!((scope.folders.len(), scope.exclude.len()), (3, 0));
    }

    #[test]
    fn text_of_another_drive_in_the_same_place_stays() {
        let place = |parts: &[&str]| {
            let sep = std::path::MAIN_SEPARATOR;
            format!("{sep}{}", parts.join(&sep.to_string()))
        };
        let source = |drive: &str, place: String, excluded: &str| Source {
            drive: drive.into(),
            place,
            excluded: vec![excluded.into()],
            ..Source::default()
        };
        let away = source("1-1", place(&["data"]), "old");
        let mut now = source("2-2", place(&["data"]), "new");
        let both = [away.clone(), now.clone()];
        assert!(excluded_folders(&both).is_empty());
        now.place = place(&["other"]);
        let folders = excluded_folders(&[away, now, Source::default()]);
        assert_eq!(folders, [place(&["data", "old"]), place(&["other", "new"])]);
    }

    #[test]
    fn a_file_is_worked_on_inside_the_scope_and_outside_what_is_left_out() {
        let sep = std::path::MAIN_SEPARATOR;
        let at = |parts: &[&str]| parts.join(&sep.to_string());
        let folders = [at(&["", "photos"])];
        let exclude = [at(&["", "photos", "private"])];
        assert!(in_scope(&at(&["", "photos", "a.png"]), &folders, &exclude));
        assert!(in_scope(
            &at(&["", "photos", "privateer.png"]),
            &folders,
            &exclude
        ));
        assert!(!in_scope(
            &at(&["", "photos", "private", "a.png"]),
            &folders,
            &exclude
        ));
        assert!(!in_scope(
            &at(&["", "photos", "private", "deep", "a.png"]),
            &folders,
            &exclude
        ));
        assert!(!in_scope(&at(&["", "other", "a.png"]), &folders, &exclude));
        assert!(!in_scope(&at(&["", "photos", "a.png"]), &[], &exclude));
        // Windows names differ in case only.
        let upper = at(&["", "PHOTOS", "Private", "a.png"]);
        assert_eq!(in_scope(&upper, &folders, &[]), cfg!(windows));
        assert!(!in_scope(&upper, &folders, &exclude));
    }

    #[test]
    fn a_file_that_takes_too_long_is_left_behind() {
        let (stopping, running) = (AtomicBool::new(false), Opening::default());
        let short = Duration::from_millis(100);
        assert_eq!(in_time(short, &stopping, &running, "a", || 5), Some(5));
        assert_eq!(in_time(short, &stopping, &running, "a", || 6), Some(6));
        let (hold, held) = mpsc::channel::<()>();
        let stuck = move || {
            let _ = held.recv();
        };
        assert_eq!(in_time(short, &stopping, &running, "a", stuck), None);
        assert_eq!(
            in_time(short, &stopping, &running, "a", || panic!("not begun")),
            None::<()>
        );
        // Files elsewhere go on.
        assert_eq!(in_time(short, &stopping, &running, "b", || 7), Some(7));
        drop(hold);
        let start = Instant::now();
        while !opening_on(&running).is_empty() {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(10));
        }
        // At a stop nothing is waited for.
        stopping.store(true, Ordering::SeqCst);
        let slow = || thread::sleep(Duration::from_millis(500));
        let start = Instant::now();
        assert_eq!(
            in_time(Duration::from_secs(60), &stopping, &running, "a", slow),
            None
        );
        assert!(start.elapsed() < Duration::from_millis(400));
    }

    #[test]
    fn a_slow_file_is_left_alone_for_longer_each_time() {
        let (mut slow, start) = (Slow::default(), Instant::now());
        assert!(!slow.waits("a", start));
        slow.note("a", start);
        assert!(slow.waits("a", start + SLOW_AGAIN / 2) && !slow.waits("b", start));
        let again = start + SLOW_AGAIN;
        assert!(!slow.waits("a", again));
        slow.note("a", again);
        assert!(slow.waits("a", again + SLOW_AGAIN));
        assert!(!slow.waits("a", again + SLOW_AGAIN * 2));
    }

    fn indexed(root: &str, scanning: bool, entries: usize) -> Indexed {
        Indexed {
            volume: 0,
            root: root.into(),
            offline: false,
            scanning,
            entries,
        }
    }

    #[test]
    fn only_folders_the_index_knows_the_files_of_are_settled() {
        let sep = std::path::MAIN_SEPARATOR;
        let path = |parts: &[&str]| format!("{sep}{}", parts.join(&sep.to_string()));
        let folders = vec![
            path(&["a", "photos"]),
            path(&["b", "photos"]),
            path(&["c", "photos"]),
            path(&["d", "photos"]),
            path(&["a"]),
        ];
        let index = [
            indexed(&path(&["a"]), false, 10),
            indexed(&path(&["b"]), true, 10),
            indexed(&path(&["c"]), false, 0),
            indexed(&path(&["a", "photos2"]), true, 10),
        ];
        assert_eq!(
            settled(&folders, &index),
            [path(&["a", "photos"]), path(&["a"])],
            "b is being scanned, c has nothing yet, d is not in the index"
        );
        assert!(settled(&folders, &[]).is_empty());
    }
}
