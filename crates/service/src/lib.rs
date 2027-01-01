//! The always-on background program: holds the index, keeps it matching
//! the drives, answers the tray app, and keeps the index on disk across
//! restarts.
//!
//! [`Service::start`] runs it inside any program: the `centersearch-service`
//! program in a release, the tests directly.

pub mod check;
mod copies;
mod drives;
pub mod folders;
mod images;
mod images_requests;
pub mod install;
mod keystore;
pub mod log;
mod network;
mod own_files;
mod peers;
mod plugins;
mod previews;
mod refusals;
pub mod removal;
mod requests;
mod server;
pub mod settings;
mod space;
mod sys;
#[cfg(not(windows))]
pub mod systemd;
mod text_search;

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use access::client::Access;
use channel::{Callers, Listener};
use core_protocol::message::Notice;
use fs_generic::{DriveMonitor, DriveSource};
use index_store::{Index, LoadError, VolumeId, VolumeState};

pub use folders::Folders;
pub use images::store_key_in;
pub use log::Log;
pub use net_peer::DEFAULT_PORT as DEFAULT_PEER_PORT;
pub use network::{Network, SystemNetwork};
pub use peers::PeerConfig;
pub use plugins::{PluginTiming, Rights};
pub use settings::{Settings, SettingsFile};

#[cfg(windows)]
pub use sys::start_windows::start_installed;
pub use sys::{
    is_admin, mark_stopped, private_files, report_failure, report_running, request_stop,
    secure_file, wait_for_stop, watch_stop_signals, when_process_ends,
};

/// What the sign-in entry starts the window program with: that ends at once
/// when the account does not want it.
pub(crate) const AT_SIGN_IN: &str = "--at-sign-in";

/// How often things happen. [`Timing::default`] is a release's; tests use
/// shorter times.
#[derive(Debug, Clone)]
pub struct Timing {
    /// Drives are looked for this often.
    pub poll: Duration,
    /// Unplugged drives past their time are forgotten this often.
    pub housekeeping: Duration,
    /// The index is saved this often, if anything changed.
    pub save_every: Duration,
    /// Tray apps are told this many days before a drive is forgotten.
    pub notice_days: u32,
    /// Wait before an indexer that stopped by itself is started again; it
    /// doubles with each further stop, up to `restart_max`.
    pub restart_first: Duration,
    pub restart_max: Duration,
    /// A tray app that takes nothing of an answer for this long is
    /// dropped.
    pub write_limit: Duration,
    /// Network sources are looked at this often: one not reached is tried
    /// again, one reached is checked to be still there.
    pub network_retry: Duration,
    /// Sharing with paired computers that could not be started is tried
    /// again this often.
    pub peers_retry: Duration,
    /// The length of one minute of a network source's rescan interval
    /// (Linux): a minute in a release, shorter in tests.
    pub rescan_minute: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            poll: fs_generic::POLL_EVERY,
            housekeeping: Duration::from_secs(3600),
            save_every: Duration::from_secs(600),
            notice_days: 7,
            restart_first: Duration::from_secs(5),
            restart_max: Duration::from_secs(300),
            write_limit: channel::WRITE_LIMIT,
            network_retry: Duration::from_secs(60),
            peers_retry: Duration::from_secs(30),
            rescan_minute: Duration::from_secs(60),
        }
    }
}

pub struct Config {
    pub folders: Folders,
    /// Close the folders to other accounts (a release).
    pub secure_folders: bool,
    /// Where the tray app connects: [`channel::default_name`] in a release.
    pub channel: String,
    /// The one program allowed to connect.
    pub tray_program: PathBuf,
    pub drives: Box<dyn DriveSource>,
    /// Opens network folders: [`SystemNetwork`] in a release.
    pub network: Arc<dyn Network>,
    /// The access service, when CenterSearch is installed with administrator
    /// rights: names and changes on this computer's own drives come from it.
    /// `None`: they are read with the rights of the account.
    pub access: Option<Arc<Access>>,
    pub log: Log,
    pub timing: Timing,
    /// What the window's "stop the service" request calls. `None`: the
    /// request is refused (the installed service, stopped by the system).
    pub on_stop_request: Option<StopRequest>,
    pub plugins: PluginConfig,
    pub peers: PeerConfig,
}

/// How plugins are started and watched.
#[derive(Debug, Clone)]
pub struct PluginConfig {
    /// [`Rights::Restricted`] in a release; tests on the host start
    /// plugins as themselves.
    pub rights: Rights,
    pub timing: PluginTiming,
    /// The folder of plugin files: `plugins` beside the program.
    pub files: PathBuf,
    /// The program that draws files for the preview pane, in a folder of its
    /// own beside the program.
    pub preview: PathBuf,
}

impl Default for PluginConfig {
    /// A release's.
    fn default() -> Self {
        Self {
            rights: Rights::Restricted,
            timing: PluginTiming::default(),
            files: beside_the_program("plugins"),
            preview: previews::beside_the_program(),
        }
    }
}

/// A folder beside the service's program.
fn beside_the_program(name: &str) -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|program| Some(program.parent()?.join(name)))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Called when the window asks the service to stop.
pub type StopRequest = Arc<dyn Fn() + Send + Sync>;

impl Config {
    /// A release's: fixed folders, the system's drives, the tray app next
    /// to this program.
    pub fn release() -> io::Result<Self> {
        let folders = Folders::release()?;
        let log = match &folders.logs {
            Some(dir) => Log::to_folder(dir),
            None => Log::to_stderr(),
        };
        let (file, _) = SettingsFile::load(&folders.settings_file());
        let administrator_rights = file.settings.administrator_rights;
        let me = channel::current_program()?;
        let tray = if cfg!(windows) {
            "centersearch-tray.exe"
        } else {
            "centersearch-tray"
        };
        Ok(Self {
            tray_program: me.with_file_name(tray),
            folders,
            secure_folders: true,
            channel: channel::default_name()?,
            drives: Box::new(fs_generic::SystemDrives),
            network: Arc::new(SystemNetwork),
            access: administrator_rights.then(|| Arc::new(Access::here())),
            log,
            timing: Timing::default(),
            on_stop_request: None,
            plugins: PluginConfig::default(),
            peers: PeerConfig::default(),
        })
    }
}

/// What the parts of the service share. Locks are taken in this order
/// only: drives, then settings.
pub(crate) struct Shared {
    pub index: Arc<Index>,
    pub settings: Mutex<SettingsFile>,
    pub drives: Mutex<drives::Drives>,
    pub log: Log,
    pub folders: Folders,
    pub channel: String,
    /// The account this service belongs to and runs as: only it may connect.
    pub user: String,
    pub tray_program: PathBuf,
    pub timing: Timing,
    pub on_stop_request: Option<StopRequest>,
    /// One per connected tray app.
    pub notices: Mutex<Vec<Sender<Notice>>>,
    /// Also given to every connection, so writes stop waiting at once.
    pub stopping: Arc<AtomicBool>,
    /// Raised by every change the service itself makes to the index
    /// (volumes added, removed, marked offline), so the index is saved.
    pub changes: AtomicU64,
    /// The names of network sources' owners, by account id, looked up once
    /// each (a lookup can wait long for a domain controller).
    pub owner_names: Mutex<HashMap<String, String>>,
    pub net: network::Net,
    /// See [`Config::access`].
    pub access: Option<Arc<Access>>,
    pub plugins: plugins::Plugins,
    pub peers: peers::Peers,
    /// Work on images. Its state is locked before the plugins' and before
    /// the settings, never after them.
    pub images: images::Images,
    pub previews: previews::Previews,
    pub copies: copies::Copies,
    /// `index.csx` could be neither read nor set aside: it is not written
    /// over.
    pub index_unread: AtomicBool,
    /// See [`PluginConfig::preview`].
    pub preview_program: PathBuf,
}

impl Shared {
    /// The name of a network source's owner, looked up once; the account
    /// id when the system does not know it. Called without other locks.
    pub fn owner_name(&self, owner: &str) -> String {
        let known = self
            .owner_names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(owner)
            .cloned();
        known.unwrap_or_else(|| {
            let name = fs_network::account_name(owner).unwrap_or_else(|| owner.to_owned());
            self.owner_names
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(owner.to_owned(), name.clone());
            name
        })
    }

    /// Lists and watches the folders of this computer's own drives.
    pub fn names(&self) -> Option<Arc<dyn fs_generic::Names>> {
        self.access.clone().map(|a| a as Arc<dyn fs_generic::Names>)
    }

    /// Whether the folder is there, also where only the access service may
    /// look.
    pub fn is_folder(&self, folder: &std::path::Path) -> bool {
        folder.is_dir() || self.names().is_some_and(|names| names.readable(folder))
    }

    /// Opens this computer's own NTFS drives.
    pub fn opener(&self) -> Option<Arc<dyn fs_ntfs::Opener>> {
        self.access.clone().map(|a| a as Arc<dyn fs_ntfs::Opener>)
    }

    pub fn settings(&self) -> MutexGuard<'_, SettingsFile> {
        self.settings.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn drives(&self) -> MutexGuard<'_, drives::Drives> {
        self.drives.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn changed(&self) {
        self.changes.fetch_add(1, Ordering::Relaxed);
    }

    /// Sends a notice to every connected tray app.
    pub fn broadcast(&self, n: &Notice) {
        self.notices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|tx| tx.send(n.clone()).is_ok());
    }

    pub fn save_index(&self) {
        if self.index_unread.load(Ordering::SeqCst) {
            if let Err(e) = set_index_aside(&self.folders.index_file()) {
                self.log.error(format!(
                    "index not saved: the earlier one is in the way: {e}"
                ));
                return;
            }
            self.index_unread.store(false, Ordering::SeqCst);
        }
        match self.index.save(&self.folders.index_file()) {
            Ok(()) => self.log.info("index saved"),
            Err(e) => self.log.error(format!("index not saved: {e}")),
        }
    }
}

/// Seconds since 1970-01-01 00:00 UTC.
pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// A running service. Stopped by [`Service::stop`] or when dropped.
pub struct Service {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    images: Option<JoinHandle<()>>,
    /// No other service starts on this channel meanwhile.
    _held: channel::Held,
}

impl Service {
    /// Loads the index and settings, starts listening for tray apps and
    /// starts watching the drives. Fails only if the folders cannot be
    /// made or another program already listens on the channel: nothing is
    /// changed then.
    pub fn start(config: Config) -> io::Result<Self> {
        let held = channel::hold(&config.channel)?;
        Self::start_holding(config, held)
    }

    /// [`Service::start`] for a caller that took the channel already.
    pub fn start_holding(config: Config, held: channel::Held) -> io::Result<Self> {
        let Config {
            folders,
            secure_folders,
            channel: channel_name,
            tray_program,
            drives: source,
            network,
            access,
            log,
            timing,
            on_stop_request,
            plugins: plugin_config,
            peers: peer_config,
        } = config;
        folders.create(secure_folders)?;
        log.info(format!(
            "CenterSearch service {} starting",
            env!("CARGO_PKG_VERSION")
        ));

        if let Err(e) = copies::empty_opened(&folders.data) {
            log.warn(format!(
                "files opened from paired machines were not all deleted: {}",
                e.kind()
            ));
        }

        let (mut settings, how) = SettingsFile::load(&folders.settings_file());
        let sources_known = !matches!(how, settings::Loaded::Damaged(_));
        match how {
            settings::Loaded::Read => {}
            settings::Loaded::Missing => log.info("no settings file yet, defaults used"),
            settings::Loaded::Damaged(why) => log.error(format!(
                "settings file not read ({why}); defaults used and the file left as it is"
            )),
        }

        let (index, index_unread) = load_index(&folders.index_file(), INDEX_WAIT, &log);
        let index = Arc::new(index);
        // Only sources are indexed: sections of the index that belong to
        // none are dropped. Not when the settings could not be read, as the
        // sources are then unknown.
        if sources_known {
            let mut dropped = 0;
            for v in index.volumes() {
                // A section counts as the source's only when it is from the
                // source's drive too.
                let owned = settings.settings.sources.iter().any(|s| {
                    s.volume == v.id.0
                        && (s.is_network() || drive_key(&index, v.id).is_none_or(|k| k == s.drive))
                });
                if !owned {
                    index.remove_volume(v.id);
                    dropped += 1;
                }
            }
            if dropped > 0 {
                log.info(format!(
                    "{dropped} index sections that belong to no source dropped"
                ));
            }
        }
        // A clock that is behind at start would make the drives look long
        // gone once it is put right: the index file's time counts too.
        let at_start = now().max(file_time(&folders.index_file()));
        for v in index.volumes() {
            if !matches!(index.state(v.id), Some(VolumeState::Offline { .. })) {
                index.set_state(
                    v.id,
                    VolumeState::Offline {
                        last_seen: at_start,
                    },
                );
            }
        }
        {
            let index = index.clone();
            thread::Builder::new()
                .name("check-orders".into())
                .spawn(move || {
                    index.check_orders();
                })?;
        }

        let plugins = plugins::Plugins::new(
            &folders.data,
            &plugin_config.files,
            plugin_config.rights,
            plugin_config.timing,
        );
        plugins.sync(&settings.settings.plugins, &log);

        let keys = keystore::KeyStore::new(access.clone());
        if access.is_some() {
            // Kept by a removal, they are in the account's own key store,
            // which opens only after a sign-in.
            let moved =
                keystore::move_keys(&keys, &keys, &folders.data, secure_folders, &mut settings);
            if let Err(e) = moved {
                log.warn(e);
            }
        }
        let images = images::Images::new(&folders.data, secure_folders, keys.clone());
        let listener = Listener::bind(&channel_name, Callers::OwnAccount)?;
        let shared = Arc::new(Shared {
            images,
            previews: previews::Previews::default(),
            copies: copies::Copies::default(),
            index_unread: AtomicBool::new(index_unread),
            preview_program: plugin_config.preview,
            index,
            settings: Mutex::new(settings),
            drives: Mutex::new(drives::Drives::default()),
            log,
            folders,
            channel: channel_name,
            user: channel::current_user()?,
            tray_program,
            timing,
            on_stop_request,
            notices: Mutex::new(Vec::new()),
            stopping: Arc::new(AtomicBool::new(false)),
            changes: AtomicU64::new(0),
            owner_names: Mutex::default(),
            net: network::Net::new(network, keys),
            access,
            plugins,
            peers: peers::Peers::new(peer_config),
        });
        shared.peers.attach(&shared);

        let mut threads = Vec::new();
        {
            let shared = shared.clone();
            threads.push(
                thread::Builder::new()
                    .name("tray-listener".into())
                    .spawn(move || server::listen(shared, listener))?,
            );
        }
        {
            let shared = shared.clone();
            let monitor = DriveMonitor::new(source);
            threads.push(
                thread::Builder::new()
                    .name("drives".into())
                    .spawn(move || drives::run(shared, monitor))?,
            );
        }
        {
            let shared = shared.clone();
            threads.push(
                thread::Builder::new()
                    .name("network".into())
                    .spawn(move || network::run(shared))?,
            );
        }
        {
            let shared = shared.clone();
            threads.push(
                thread::Builder::new()
                    .name("plugins".into())
                    .spawn(move || plugins::run(&shared))?,
            );
        }
        let images = {
            let shared = shared.clone();
            thread::Builder::new()
                .name("images".into())
                .spawn(move || images::run(&shared))?
        };
        shared.log.info("service started");
        Ok(Self {
            shared,
            threads,
            images: Some(images),
            _held: held,
        })
    }

    /// The index, for tests.
    pub fn index(&self) -> &Arc<Index> {
        &self.shared.index
    }

    /// For tests: per source there now (by its section of the index), the
    /// full scans or full reads its running indexer has done, and the
    /// indexers started for it since the service started.
    pub fn scan_counts(&self) -> std::collections::BTreeMap<u32, (u64, u64)> {
        self.shared.drives().scan_counts()
    }

    /// The node that talks to paired machines, for tests; `None` while
    /// searching paired machines is off.
    pub fn peer_node<T>(&self, f: impl FnOnce(&net_peer::Node) -> T) -> Option<T> {
        self.shared.peers.with_node(f)
    }

    /// Stops listening and watching, saves the index. Indexers busy with a
    /// scan finish on their own threads; nothing waits for them.
    pub fn stop(mut self) {
        self.halt();
    }

    fn halt(&mut self) {
        if self.shared.stopping.swap(true, Ordering::SeqCst) {
            return;
        }
        Listener::wake(&self.shared.channel);
        self.shared.peers.stop(&self.shared);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        self.shared.drives().stop_all();
        self.shared.net.close_all();
        self.shared.save_index();
        // It may be in the middle of long work: the index is safe by then.
        if let Some(t) = self.images.take() {
            let _ = t.join();
        }
        self.shared.log.info("service stopped");
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.halt();
    }
}

/// How often and with what waits an index file that cannot be opened (a
/// virus scanner or a backup has it) is tried again.
const INDEX_WAIT: [Duration; 4] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

/// The saved index, or an empty one; and whether the file is still there
/// unread, as it could not be set aside.
fn load_index(path: &std::path::Path, waits: [Duration; 4], log: &Log) -> (Index, bool) {
    let mut loaded = Index::load(path);
    for wait in waits {
        if !matches!(&loaded, Err(LoadError::Io(e)) if e.kind() != io::ErrorKind::NotFound) {
            break;
        }
        thread::sleep(wait);
        loaded = Index::load(path);
    }
    let error = match loaded {
        Ok(i) => {
            log.info(format!("index loaded: {} entries", i.len()));
            return (i, false);
        }
        Err(LoadError::Missing) => {
            log.info("no saved index yet");
            return (Index::new(), false);
        }
        Err(LoadError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            log.info("no saved index yet");
            return (Index::new(), false);
        }
        Err(e) => e,
    };
    let moved = set_index_aside(path);
    log.error(format!(
        "saved index not read ({error}); {}; starting empty",
        if moved.is_ok() {
            "set aside as index.csx.bad"
        } else {
            "could not be set aside"
        }
    ));
    (Index::new(), moved.is_err())
}

fn set_index_aside(path: &std::path::Path) -> io::Result<()> {
    match std::fs::rename(path, path.with_extension("csx.bad")) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// When the file was last written, in seconds since 1970; 0 when that is
/// not known.
fn file_time(path: &std::path::Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn an_index_in_use_is_tried_again_and_never_written_over() {
        let dir = test_folders::small()
            .join("unit")
            .join("service")
            .join("index-in-use");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.csx");
        Index::new().save(&path).unwrap();
        let log = Log::to_folder(&dir);
        let hold = || {
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&path)
                .unwrap()
        };
        let waits = [Duration::from_millis(100); 4];
        // Let go after a moment: read.
        let held = hold();
        let letting_go = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            drop(held);
        });
        let (_, unread) = load_index(&path, waits, &log);
        letting_go.join().unwrap();
        assert!(!unread && path.exists());
        assert!(!dir.join("index.csx.bad").exists());
        // Held all the time: it stays, and is known to be in the way.
        let held = hold();
        let (_, unread) = load_index(&path, waits, &log);
        assert!(unread);
        drop(held);
        assert!(path.exists());
        assert!(file_time(&path) > 1_700_000_000);
    }
}

/// A drive's key in the settings, `<serial>-<size>`, from its volume.
/// The key a source's per-drive settings are kept under: a network
/// source's own key (`net:...`), else [`drive_key`].
pub(crate) fn source_key(settings: &Settings, index: &Index, volume: VolumeId) -> Option<String> {
    match settings
        .sources
        .iter()
        .find(|s| s.volume == volume.0 && s.is_network())
    {
        Some(s) => Some(s.drive.clone()),
        None => drive_key(index, volume),
    }
}

pub(crate) fn drive_key(index: &Index, volume: VolumeId) -> Option<String> {
    // Saved by fs-generic, or by fs-ntfs with its journal place.
    let cursor = index.cursor(volume)?;
    let id = fs_generic::DriveId::from_cursor(&cursor)
        .or_else(|| fs_ntfs::Cursor::from_bytes(&cursor).map(|c| c.drive))?;
    Some(drives::key_of(id))
}

/// Last known file system and skipped-folder count per volume, for drives
/// no longer present.
pub(crate) type Known = HashMap<VolumeId, (String, u64)>;
