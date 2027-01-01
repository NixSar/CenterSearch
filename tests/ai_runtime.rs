//! Work on images: the service takes the images of the
//! added folders from its index, hands each to the test plugin running as
//! a worker (`tests/test-plugin`, built first with
//! `cargo build -p test-plugin`), and stores the text that comes back.
//!
//! The service runs inside the test program, with its own data folder and
//! channel; the test program plays the tray app. A folder of the test
//! stands in for a drive. The host tests start the worker as the test
//! program's own account and protect what is read with a key file or a
//! password. The `restricted_` tests start it with the rights a release
//! gives it and use the computer's key store; they run only in the test
//! VMs: Windows as the system account, Linux as root.

#![cfg(any(windows, target_os = "linux"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ai_runtime::hand::{self, Refused, Stage};
use centersearch_tests::test_dir;
use channel::Framed;
use core_protocol::handshake::{Hello, HelloReply, Role};
use core_protocol::images::{ImagesStatus, MAX_IMAGE_BYTES, Password, Protection, WorkKind};
use core_protocol::message::{
    FileText, PluginStatus, RequestId, ServiceReply, Setting, SettingValue, SourceStatus,
    TrayRequest,
};
use fs_generic::{DriveId, DriveInfo, DriveSource};
use media_db::{MediaDb, Secret};
use service::settings::{PluginConf, Source};
use service::{
    Config, Folders, Log, PluginConfig, PluginTiming, Rights, Service, Settings, SettingsFile,
    Timing,
};

#[path = "ai_runtime_previews.rs"]
mod previews;

const WAIT: Duration = Duration::from_secs(30);
/// The worker plugin's folder in the plugins folder.
const WORKER: &str = "worker";
const MODEL: &str = "m.gguf";
const SERIAL: u64 = 500;
const PASSWORD: &str = "correct horse";

/// The made-up drive the images are on, and a second one once it is
/// connected.
struct Drives {
    first: DriveInfo,
    /// Where the first one is.
    place: Arc<Mutex<PathBuf>>,
    second: DriveInfo,
    connected: Arc<AtomicBool>,
}

impl DriveSource for Drives {
    fn drives(&mut self) -> Vec<DriveInfo> {
        let mut drives = vec![DriveInfo {
            root: self.place.lock().unwrap().clone(),
            ..self.first.clone()
        }];
        if self.connected.load(Ordering::Relaxed) {
            drives.push(self.second.clone());
        }
        drives
    }
}

/// The test plugin's program: beside this test program (as copied into
/// the Windows VM), or where `cargo build -p test-plugin` puts it.
fn test_plugin() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let name = if cfg!(windows) {
        "test-plugin.exe"
    } else {
        "test-plugin"
    };
    let path = exe
        .ancestors()
        .skip(1)
        .map(|d| d.join(name))
        .find(|p| p.is_file());
    path.unwrap_or_else(|| {
        panic!("{name} is missing: build it first with `cargo build -p test-plugin`")
    })
}

/// A folder made afresh that the system account's or root's tests use: in
/// the Windows VM under `C:\CenterSearch\test\ai-runtime`.
fn vm_dir(name: &str) -> PathBuf {
    if cfg!(windows) {
        let dir = PathBuf::from(r"C:\CenterSearch\test\ai-runtime").join(name);
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        fs::create_dir_all(&dir).unwrap();
        dir
    } else {
        test_dir(&format!("ai-runtime-{name}"))
    }
}

/// A worker plugin's file `<name>.csplugin` in the plugins folder `files`:
/// the test plugin, its `plugin.toml` and the model it brings.
fn worker_file(files: &Path, name: &str, network: &str, model: &[u8]) -> PathBuf {
    worker_file_with(files, name, network, model, "")
}

/// [`worker_file`] with these settings in its `plugin.toml`.
fn worker_file_with(
    files: &Path,
    name: &str,
    network: &str,
    model: &[u8],
    settings: &str,
) -> PathBuf {
    let ocr = format!(
        r#"network = "{network}"
description = "Gives back the bytes of each image as its text."
tasks = ["ocr"]
models = ["{MODEL}"]
{settings}"#
    );
    packed(files, name, &ocr, Some(model))
}

/// A plugin file `<name>.csplugin` of the test plugin with this in its
/// `plugin.toml`, and its model.
fn packed(files: &Path, name: &str, about: &str, model: Option<&[u8]>) -> PathBuf {
    let staged = files.with_extension(format!("staged-{name}"));
    if staged.exists() {
        fs::remove_dir_all(&staged).unwrap();
    }
    fs::create_dir_all(&staged).unwrap();
    let program = test_plugin();
    fs::copy(&program, staged.join(program.file_name().unwrap())).unwrap();
    if let Some(model) = model {
        fs::write(staged.join(MODEL), model).unwrap();
    }
    fs::write(
        staged.join("plugin.toml"),
        format!(
            r#"name = "Test worker"
version = "1.0.0"
kind = "worker"
program = "test-plugin"
protocol = 6
{about}"#
        ),
    )
    .unwrap();
    fs::create_dir_all(files).unwrap();
    let file = files.join(format!("{name}.csplugin"));
    plugin_file::pack(&staged, &file).unwrap();
    file
}

fn timing() -> Timing {
    Timing {
        poll: Duration::from_millis(50),
        housekeeping: Duration::from_millis(100),
        save_every: Duration::from_millis(300),
        notice_days: 7,
        restart_first: Duration::from_millis(100),
        restart_max: Duration::from_secs(1),
        write_limit: Duration::from_secs(2),
        network_retry: Duration::from_millis(200),
        peers_retry: Duration::from_secs(30),
        rescan_minute: Duration::from_millis(100),
    }
}

fn plugin_timing() -> PluginTiming {
    PluginTiming {
        restart_first: Duration::from_millis(200),
        restart_max: Duration::from_secs(1),
        hung_minute: Duration::from_secs(2),
        pass_every: Duration::from_millis(300),
        settled_after: Duration::ZERO,
        ..PluginTiming::default()
    }
}

/// Prints the service's log when the test fails.
struct ShowLog(PathBuf);

impl Drop for ShowLog {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        for f in fs::read_dir(&self.0).into_iter().flatten().flatten() {
            println!("--- {}", f.path().display());
            println!("{}", fs::read_to_string(f.path()).unwrap_or_default());
        }
    }
}

/// Rows of a search: each one's name and its matching line.
type Rows = Vec<(String, Option<String>)>;

struct Setup {
    dir: PathBuf,
    folders: Folders,
    channel: String,
    /// Stands in for the drive.
    drive: PathBuf,
    /// The folder of images that gets added.
    photos: PathBuf,
    /// The plugins folder, with the worker plugin's file.
    files: PathBuf,
    key_file: PathBuf,
    /// This machine's name among paired machines; none: they are off.
    machine: Option<&'static str>,
    /// The second drive is connected.
    second: Arc<AtomicBool>,
    /// Where the first drive is.
    place: Arc<Mutex<PathBuf>>,
    timing: PluginTiming,
}

impl Setup {
    /// The same with searching paired machines turned on, under this
    /// name, on this computer only.
    fn named(mut self, name: &'static str) -> Self {
        let (mut file, _) = SettingsFile::load(&self.folders.settings_file());
        file.settings.peers_on = true;
        file.save().unwrap();
        self.machine = Some(name);
        self
    }

    fn new(name: &str) -> Self {
        Self::in_dir(test_dir(&format!("ai-runtime-{name}")), name)
    }

    /// Settings that let this test program connect, the drive chosen as a
    /// source, and the worker plugin's file in the plugins folder.
    fn in_dir(dir: PathBuf, name: &str) -> Self {
        let folders = Folders::under(&dir.join("data"));
        let files = dir.join("plugins");
        worker_file(&files, WORKER, "none", b"a made-up model");
        fs::create_dir_all(&folders.settings).unwrap();
        let (mut file, _) = SettingsFile::load(&folders.settings_file());
        file.settings = Settings {
            sources: [(1, SERIAL), (2, SERIAL + 1)]
                .map(|(volume, serial)| Source {
                    volume,
                    drive: format!("{serial}-{}", 1u64 << 30),
                    ..Source::default()
                })
                .into(),
            ..Settings::default()
        };
        file.save().unwrap();
        let channel = if cfg!(windows) {
            format!(
                r"\\.\pipe\CenterSearch-test-ai-runtime-{name}-{}",
                std::process::id()
            )
        } else {
            dir.join("tray.sock").display().to_string()
        };
        let drive = dir.join("drive");
        let photos = drive.join("photos");
        fs::create_dir_all(&photos).unwrap();
        let key_file = dir.join("keys").join("images.key");
        fs::create_dir_all(key_file.parent().unwrap()).unwrap();
        fs::write(&key_file, [7u8; 32]).unwrap();
        Self {
            dir,
            folders,
            channel,
            place: Arc::new(Mutex::new(drive.clone())),
            drive,
            photos,
            files,
            key_file,
            machine: None,
            second: Arc::default(),
            timing: plugin_timing(),
        }
    }

    /// The folder that stands in for the second drive.
    fn second_drive(&self) -> PathBuf {
        self.dir.join("second")
    }

    fn start(&self, rights: Rights) -> (Service, ShowLog) {
        let info = |root: PathBuf, serial| DriveInfo {
            root,
            id: DriveId {
                serial,
                size: 1 << 30,
            },
            file_system: "exFAT".into(),
            removable: true,
        };
        let logs = self.folders.logs.clone().unwrap();
        let svc = Service::start(Config {
            folders: self.folders.clone(),
            secure_folders: false,
            channel: self.channel.clone(),
            tray_program: channel::current_program().unwrap(),
            drives: Box::new(Drives {
                first: info(self.drive.clone(), SERIAL),
                place: Arc::clone(&self.place),
                second: info(self.second_drive(), SERIAL + 1),
                connected: Arc::clone(&self.second),
            }),
            log: Log::to_folder(&logs),
            timing: timing(),
            network: std::sync::Arc::new(service::SystemNetwork),
            access: None,
            on_stop_request: None,
            plugins: PluginConfig {
                rights,
                timing: self.timing.clone(),
                files: self.files.clone(),
                preview: previews::program(&self.dir),
            },
            peers: match self.machine {
                None => service::PeerConfig::default(),
                Some(name) => service::PeerConfig {
                    bind: std::net::Ipv4Addr::LOCALHOST.into(),
                    port: Some(0),
                    announce: false,
                    name: Some(name.into()),
                },
            },
        })
        .unwrap();
        (svc, ShowLog(logs))
    }

    /// An image in the added folder with this text as its bytes.
    fn image(&self, name: &str, text: &str) -> String {
        let path = self.photos.join(name);
        fs::write(&path, text).unwrap();
        path.display().to_string()
    }

    fn path(&self, name: &str) -> String {
        self.photos.join(name).display().to_string()
    }

    /// The password kept by the computer's key store.
    fn kept(&self) -> PathBuf {
        self.folders.data.join("images.pass")
    }

    /// One image read under this protection.
    fn read_one(&self, kind: Protection) {
        self.image("a.png", "alpha");
        let (svc, _log) = self.start(Rights::AsService);
        let mut tray = Tray::connect(&self.channel);
        let key_file = if kind.has_key_file() {
            self.key_file()
        } else {
            String::new()
        };
        let password = if kind.has_password() { PASSWORD } else { "" };
        tray.protect(kind, password, &key_file).unwrap();
        tray.on();
        tray.done(1);
        let keeps = kind.has_password() && tray.images().can_keep_password;
        assert_eq!(self.kept().is_file(), keeps, "kept where it can be sealed");
        if keeps {
            let sealed = fs::read(self.kept()).unwrap();
            let plain = PASSWORD.as_bytes();
            assert!(!sealed.windows(plain.len()).any(|w| w == plain));
        }
        drop(tray);
        svc.stop();
    }

    fn key_file(&self) -> String {
        self.key_file.display().to_string()
    }

    /// The text stored for an image, read from the store itself. The
    /// service is stopped.
    fn stored(&self, secret: Secret, path: &str) -> Option<String> {
        let (db, _) = MediaDb::open(&self.folders.data).unwrap();
        // The secret alone opens nothing: the key store's key joins it.
        assert!(!db.unlock(&secret).unwrap(), "the secret alone opens it");
        let secret = secret.with_store(service::store_key_in(&self.folders.data).unwrap());
        assert!(db.unlock(&secret).unwrap(), "the secret opens the store");
        let id = db.id_of(path).unwrap()?;
        db.text(id).unwrap().map(|record| {
            assert_eq!(record.model, MODEL);
            record.text
        })
    }

    fn key_secret(&self) -> Secret {
        Secret::key_file(&fs::read(&self.key_file).unwrap()).unwrap()
    }
}

/// The test program as the tray app.
struct Tray {
    link: Framed<ServiceReply>,
    next_id: u64,
    /// The password in use, given with every change.
    current: String,
}

/// What Settings > Plugins shows of the work on text: waiting, done, failed
/// and skipped images.
fn ocr(images: &ImagesStatus) -> (u64, u64, u64, u64) {
    let work = images.work.iter().find(|w| w.task == WorkKind::Ocr);
    work.map_or((0, 0, 0, 0), |w| (w.waiting, w.done, w.failed, w.skipped))
}

impl Tray {
    fn connect(name: &str) -> Self {
        let conn = channel::connect(name).unwrap();
        let mut link: Framed<HelloReply> = Framed::new(conn);
        link.send(&Hello::new(Role::Tray, "tray app")).unwrap();
        match link.wait(WAIT) {
            Ok(HelloReply::Accepted) => Self {
                link: link.switch().unwrap(),
                next_id: 1,
                current: PASSWORD.into(),
            },
            other => panic!("not accepted: {other:?}"),
        }
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// The next answer that is not a notice.
    fn answer(&mut self) -> ServiceReply {
        loop {
            match self.link.wait(WAIT).expect("an answer") {
                ServiceReply::Notice(_) => {}
                r => return r,
            }
        }
    }

    fn command(&mut self, make: impl FnOnce(u64) -> TrayRequest) -> Result<(), String> {
        let id = self.id();
        self.link.send(&make(id)).unwrap();
        match self.answer() {
            ServiceReply::Done { id: d } if d == id => Ok(()),
            ServiceReply::Refused { id: d, message } if d == id => Err(message),
            other => panic!("unexpected answer: {other:?}"),
        }
    }

    fn images(&mut self) -> ImagesStatus {
        let id = self.id();
        self.link.send(&TrayRequest::Status { id }).unwrap();
        match self.answer() {
            ServiceReply::Status(s) if s.id == id => s.images,
            other => panic!("not a status: {other:?}"),
        }
    }

    fn wait(&mut self, what: &str, test: impl Fn(&ImagesStatus) -> bool) -> ImagesStatus {
        let start = Instant::now();
        loop {
            let images = self.images();
            if test(&images) {
                return images;
            }
            assert!(start.elapsed() < WAIT, "{what}: still {images:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Waits until this many images are read and none waits.
    fn done(&mut self, count: u64) -> ImagesStatus {
        self.wait(&format!("{count} images read"), |i| {
            let (waiting, done, ..) = ocr(i);
            waiting == 0 && done == count
        })
    }

    /// Sets or changes the encryption, giving the password in use.
    fn protect(&mut self, kind: Protection, password: &str, key_file: &str) -> Result<(), String> {
        let old = self.current.clone();
        self.change(kind, password, key_file, &old)?;
        if kind.has_password() {
            self.current = password.to_owned();
        }
        Ok(())
    }

    fn change(
        &mut self,
        kind: Protection,
        password: &str,
        key_file: &str,
        old: &str,
    ) -> Result<(), String> {
        self.patiently(|id| TrayRequest::SetImageProtection {
            id,
            kind,
            password: Password(password.into()),
            key_file: key_file.into(),
            old_password: Password(old.into()),
        })
    }

    /// Sends it again after the wait that a wrong password before it made.
    fn patiently(&mut self, make: impl Fn(u64) -> TrayRequest) -> Result<(), String> {
        loop {
            match self.command(&make) {
                Err(e) if e.contains("Try again in ") => {
                    std::thread::sleep(Duration::from_millis(300))
                }
                other => return other,
            }
        }
    }

    /// The worker plugin's row.
    fn plugin(&mut self) -> PluginStatus {
        let id = self.id();
        self.link.send(&TrayRequest::Status { id }).unwrap();
        match self.answer() {
            ServiceReply::Status(s) if s.id == id => s
                .plugins
                .into_iter()
                .find(|p| p.folder == WORKER)
                .expect("the worker plugin"),
            other => panic!("not a status: {other:?}"),
        }
    }

    /// The worker plugin's row once CenterSearch has disabled it.
    fn disabled(&mut self) -> PluginStatus {
        let start = Instant::now();
        loop {
            let plugin = self.plugin();
            if !plugin.on {
                return plugin;
            }
            assert!(start.elapsed() < WAIT, "still on: {plugin:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn unlock(&mut self, password: &str) -> Result<(), String> {
        self.patiently(|id| TrayRequest::UnlockImages {
            id,
            password: Password(password.into()),
        })
    }

    fn ask_password(&mut self, ask: bool, password: &str) -> Result<(), String> {
        self.patiently(|id| TrayRequest::SetAskPassword {
            id,
            ask,
            password: Password(password.into()),
        })
    }

    /// The status once the service has opened the store: unlocked where
    /// this computer keeps the password, else locked, and then opened by
    /// typing it.
    fn opened(&mut self) -> ImagesStatus {
        let images = self.wait("the store open", |i| i.locked || i.images > 0);
        assert_eq!(images.locked, !images.can_keep_password, "{images:?}");
        if images.locked {
            self.unlock(PASSWORD).unwrap();
        }
        self.images()
    }

    fn source(&mut self, volume: u32) -> SourceStatus {
        let id = self.id();
        self.link.send(&TrayRequest::Status { id }).unwrap();
        match self.answer() {
            ServiceReply::Status(s) if s.id == id => s
                .sources
                .into_iter()
                .find(|s| s.volume == volume)
                .expect("the location"),
            other => panic!("not a status: {other:?}"),
        }
    }

    /// "Excluded folders" of a location.
    fn exclude(&mut self, volume: u32, folders: &[&str]) {
        let folders = folders.iter().map(|f| (*f).to_owned()).collect();
        self.command(|id| TrayRequest::SetExcluded {
            id,
            volume,
            folders,
        })
        .unwrap();
    }

    /// "Exclude from plugins" of a location.
    fn without(&mut self, volume: u32, plugins: &[&str]) -> Result<(), String> {
        let plugins = plugins.iter().map(|p| (*p).to_owned()).collect();
        self.command(|id| TrayRequest::SetWithoutPlugins {
            id,
            volume,
            plugins,
        })
    }

    /// Enables or disables the worker plugin.
    /// A search by name order: each row's name and, for a file found by
    /// its text, the matching line with the matched parts in [ ].
    fn search(&mut self, text: &str) -> Vec<(String, Option<String>)> {
        self.ask(TrayRequest::Query, text).0
    }

    /// The same, with the rows the paired machines give when they are asked.
    fn search_all(&mut self, text: &str) -> (Rows, Rows) {
        (self.search(text), self.ask(TrayRequest::AskPeers, text).1)
    }

    /// The rows of this computer and of the paired machines in the answers.
    fn ask(
        &mut self,
        request: fn(core_protocol::message::Query) -> TrayRequest,
        text: &str,
    ) -> (Rows, Rows) {
        use core_protocol::message::{Query, RowRange, Sort, SortKey, Source};
        let id = self.id();
        self.link
            .send(&request(Query {
                id,
                text: text.into(),
                filters: Vec::new(),
                shortcuts: Vec::new(),
                sort: Sort {
                    key: SortKey::Name,
                    descending: false,
                },
                rows: RowRange { start: 0, end: 100 },
                include_offline: false,
            }))
            .unwrap();
        let mut rows = Vec::new();
        let mut theirs = Vec::new();
        let mut text_comes = false;
        loop {
            match self.answer() {
                ServiceReply::SourceDone { .. } => {}
                ServiceReply::Results(r) if r.query == id => {
                    assert_eq!(r.total as usize, r.rows.len(), "{text}");
                    let rows = match r.source {
                        Source::Local => {
                            // Names come first; the answer with the files
                            // found by their text takes their place.
                            assert!(!r.text_comes || !r.lines, "{text}");
                            text_comes = r.text_comes;
                            rows.clear();
                            &mut rows
                        }
                        _ => &mut theirs,
                    };
                    for row in r.rows {
                        let line = row.line.map(|line| {
                            let mut shown = String::new();
                            let mut at = 0;
                            for (start, end) in line.bold {
                                let (start, end) = (start as usize, end as usize);
                                shown.push_str(&line.text[at..start]);
                                shown.push('[');
                                shown.push_str(&line.text[start..end]);
                                shown.push(']');
                                at = end;
                            }
                            shown.push_str(&line.text[at..]);
                            shown
                        });
                        rows.push((row.name, line));
                    }
                }
                ServiceReply::AllDone { query } if query == id => {
                    assert!(!text_comes, "{text}: ended before the text was searched");
                    return (rows, theirs);
                }
                other => panic!("unexpected answer to {text}: {other:?}"),
            }
        }
    }

    fn try_switch(&mut self, on: bool) -> Result<(), String> {
        self.command(|id| TrayRequest::SetPluginOn {
            id,
            plugin: WORKER.into(),
            on,
        })
    }

    fn switch(&mut self, on: bool) {
        self.try_switch(on).unwrap();
    }

    fn on(&mut self) {
        self.switch(true);
    }

    /// Everything from a first start to work that runs, with a key file.
    fn begin(&mut self, setup: &Setup) {
        self.protect(Protection::KeyFile, "", &setup.key_file())
            .unwrap();
        self.on();
    }

    /// Has the drive read again, for a change made to its files.
    fn rescan(&mut self) {
        let _ = self.command(|id| TrayRequest::Rescan { id, volume: 1 });
    }
}

#[test]
fn twenty_images_are_read_and_their_text_stored() {
    let setup = Setup::new("twenty");
    let paths: Vec<String> = (0..20)
        .map(|n| setup.image(&format!("image {n:02}.png"), &format!("text of image {n}")))
        .collect();
    setup.image("notes.txt", "no image");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    let images = tray.done(20);
    assert_eq!(images.images, 20);
    assert!(images.on && !images.locked);
    let plugin = tray.plugin();
    assert!(plugin.on && plugin.reason.is_empty(), "{plugin:?}");
    assert_eq!(plugin.activity, "Done: 20 files, on Test card (GPU), 4 GB");
    drop(tray);
    svc.stop();
    for n in [0, 7, 19] {
        assert_eq!(
            setup.stored(setup.key_secret(), &paths[n]).as_deref(),
            Some(format!("text of image {n}").as_str())
        );
    }
    assert_eq!(
        setup.stored(setup.key_secret(), &setup.path("notes.txt")),
        None
    );
}

/// The plugin that reads documents, under this name.
const DOCUMENTS: &str = "documents";

fn documents_file(setup: &Setup) {
    let about = r#"network = "none"
description = "Gives back the bytes of each document as its text."
tasks = ["text"]
endings = ["pdf", "docx", "txt"]

[[setting]]
key = "endings"
label = "Also read"
type = "text""#;
    packed(&setup.files, DOCUMENTS, about, None);
}

impl Tray {
    fn documents(&mut self, on: bool) {
        self.command(|id| TrayRequest::SetPluginOn {
            id,
            plugin: DOCUMENTS.into(),
            on,
        })
        .unwrap();
    }

    /// Waits until this many files are read as documents and none waits.
    fn read(&mut self, count: u64) -> ImagesStatus {
        self.wait(&format!("{count} documents read"), |i| {
            let work = i.work.iter().find(|w| w.task == WorkKind::Text);
            work.map_or(count == 0, |w| w.waiting == 0 && w.done == count)
        })
    }

    fn text_of(&mut self, ask: impl FnOnce(RequestId) -> TrayRequest) -> FileText {
        let id = self.id();
        self.link.send(&ask(id)).unwrap();
        match self.answer() {
            ServiceReply::Text { id: got, text } if got == id => text,
            other => panic!("unexpected answer: {other:?}"),
        }
    }

    fn names(&mut self, text: &str) -> Vec<String> {
        self.search(text)
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    }
}

#[test]
fn documents_are_read_beside_images_and_found_by_their_text() {
    let setup = Setup::new("documents");
    documents_file(&setup);
    setup.image("scan.png", "annual report, scanned");
    setup.image("report.docx", "annual figures");
    setup.image("paper.pdf", "annual report on paper");
    setup.image("notes.txt", "a report that was cut");
    setup.image("machine.log", "report of a machine");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.protect(Protection::KeyFile, "", &setup.key_file())
        .unwrap();
    tray.documents(true);
    let images = tray.read(3);
    assert_eq!(images.images, 3);
    // Names first, then those with the word inside only.
    assert_eq!(
        tray.search("report"),
        [
            ("report.docx".into(), None),
            ("notes.txt".into(), Some("a [report] that was cut".into())),
            ("paper.pdf".into(), Some("annual [report] on paper".into())),
        ]
    );
    assert_eq!(tray.names("content:annual"), ["paper.pdf", "report.docx"]);
    assert!(tray.names("ocrtext:annual").is_empty());
    // A document's stored text is given for its preview, any other file's
    // is not.
    let mut stored = |name: &str| {
        let ask = |id| TrayRequest::ReadText {
            id,
            machine: String::new(),
            path: setup.path(name),
            part: None,
            search: None,
        };
        tray.text_of(ask)
    };
    let whole = FileText::Whole("annual figures".into());
    assert_eq!(stored("report.docx"), whole);
    assert_eq!(stored("notes.txt"), FileText::NotText);
    assert_eq!(stored("none.docx"), FileText::NotText);
    // An ending the user adds.
    tray.command(|id| TrayRequest::SetPluginSetting {
        id,
        plugin: DOCUMENTS.into(),
        setting: core_protocol::message::Setting {
            key: "endings".into(),
            value: core_protocol::message::SettingValue::Text(".LOG, png".into()),
        },
    })
    .unwrap();
    tray.read(4);
    assert_eq!(tray.names("content:machine"), ["machine.log"]);

    // With OCR on, the image and the PDF are its work.
    tray.on();
    tray.done(2);
    tray.read(3);
    assert_eq!(tray.names("ocrtext:annual"), ["paper.pdf", "scan.png"]);
    assert_eq!(tray.names("doctext:annual"), ["paper.pdf", "report.docx"]);
    assert_eq!(
        tray.names("content:annual"),
        ["paper.pdf", "report.docx", "scan.png"]
    );
    assert_eq!(
        tray.names("report !ocrtext:"),
        ["report.docx", "machine.log", "notes.txt"]
    );

    // Off: what was read stays, and what is new waits for nobody.
    tray.documents(false);
    setup.image("new.txt", "annual");
    tray.rescan();
    setup.image("new.png", "annual");
    tray.rescan();
    tray.done(3);
    assert_eq!(tray.names("content:figures"), ["report.docx"]);
    assert_eq!(
        tray.names("content:annual !ext:png"),
        ["paper.pdf", "report.docx"]
    );
    drop(tray);
    svc.stop();
}

/// Run with `--release -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn speed_of_reading_documents() {
    const FILES: u64 = 2000;
    let mut setup = Setup::new("documents-speed");
    setup.timing.pass_every = Duration::from_secs(3600);
    documents_file(&setup);
    for n in 0..FILES {
        setup.image(
            &format!("{n}.txt"),
            &format!("annual report {n} ").repeat(200),
        );
    }
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.protect(Protection::KeyFile, "", &setup.key_file())
        .unwrap();
    let begun = Instant::now();
    tray.documents(true);
    tray.wait("all read", |i| i.work.iter().any(|w| w.done == FILES));
    println!("{FILES} files read in {:.1?}", begun.elapsed());
    let begun = Instant::now();
    let found = tray.names("content:\"report 1999\"");
    println!("found in {:.1?}", begun.elapsed());
    assert_eq!(found, ["1999.txt"]);
    drop(tray);
    svc.stop();
}

#[test]
fn a_document_being_changed_is_read_once_it_rests() {
    let mut setup = Setup::new("documents-rest");
    setup.timing.settled_after = Duration::from_secs(4);
    setup.timing.pass_every = Duration::from_secs(1);
    documents_file(&setup);
    setup.image("a.txt", "first draft");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.protect(Protection::KeyFile, "", &setup.key_file())
        .unwrap();
    tray.documents(true);
    let begun = Instant::now();
    std::thread::sleep(Duration::from_secs(1));
    assert!(tray.names("content:draft").is_empty());
    tray.read(1);
    assert_eq!(tray.names("content:draft"), ["a.txt"]);
    // While it changes, what is known of it stays.
    setup.image("a.txt", "second version");
    tray.rescan();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(tray.names("content:draft"), ["a.txt"]);
    while tray.names("content:version").is_empty() {
        assert!(begun.elapsed() < WAIT, "not read again");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(tray.names("content:draft").is_empty());
    drop(tray);
    svc.stop();
}

/// The files are otherwise looked for once an hour here.
#[test]
fn a_new_drive_is_read_as_soon_as_it_is_indexed() {
    let mut setup = Setup::new("new-drive");
    setup.timing.pass_every = Duration::from_secs(3600);
    setup.image("a.png", "first");
    fs::create_dir_all(setup.second_drive()).unwrap();
    fs::write(setup.second_drive().join("b.png"), "second").unwrap();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.protect(Protection::KeyFile, "", &setup.key_file())
        .unwrap();
    tray.on();
    tray.done(1);
    setup.second.store(true, Ordering::Relaxed);
    tray.done(2);
    // Excluded from the plugin, the drive keeps its files and loses the text
    // at once; what was read from the other stays.
    tray.without(2, &[WORKER]).unwrap();
    assert_eq!(tray.done(1).images, 1);
    assert_eq!(tray.names("b.png"), ["b.png"]);
    assert!(tray.names("content:second").is_empty());
    assert_eq!(tray.names("content:first"), ["a.png"]);
    // Not excluded any more: read again.
    tray.without(2, &[]).unwrap();
    tray.done(2);
    // Its text goes with the plugin disabled too.
    tray.switch(false);
    tray.without(2, &[WORKER]).unwrap();
    tray.wait("one left", |i| i.images == 1);
    drop(tray);
    svc.stop();
}

/// Added over the folder, the drive takes its place; what was read from the
/// folder's images is found at any time.
#[test]
fn a_drive_that_replaces_a_folder_keeps_what_was_read() {
    let setup = Setup::new("replaced");
    setup.image("a.png", "alpha text");
    let (mut file, _) = SettingsFile::load(&setup.folders.settings_file());
    file.settings.sources[0].below = "photos".into();
    file.save().unwrap();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.protect(Protection::KeyFile, "", &setup.key_file())
        .unwrap();
    tray.on();
    tray.done(1);
    fs::write(setup.drive.join("b.png"), "beta text").unwrap();
    let found = [("a.png".to_owned(), Some("[alpha] text".to_owned()))];
    assert_eq!(tray.search("alpha"), found);
    let root = setup.drive.display().to_string();
    tray.command(|id| TrayRequest::AddDrive { id, root })
        .unwrap();
    let start = Instant::now();
    while tray.search("b.png").is_empty() {
        assert_eq!(tray.search("alpha"), found);
        assert!(start.elapsed() < WAIT, "never replaced");
    }
    tray.done(2);
    assert_eq!(tray.search("alpha"), found);
    drop(tray);
    svc.stop();
    let (file, _) = SettingsFile::load(&setup.folders.settings_file());
    assert!(file.settings.sources.iter().all(|s| s.volume != 1));
}

/// Read once; the second time the worker would fail on it.
#[test]
fn a_drive_back_at_another_place_keeps_what_was_read() {
    let mut setup = Setup::new("other-letter");
    setup.timing.pass_every = Duration::from_secs(3600);
    setup.image("a.png", "alpha text");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    tray.done(1);
    tray.exclude(1, &["private"]);
    let place = setup.dir.join("elsewhere");
    copy_with_times(&setup.photos, &place.join("photos"));
    // What says whether it was read again.
    let bytes = place.join("photos").join("a.png");
    let time = fs::metadata(&bytes).unwrap().modified().unwrap();
    fs::write(&bytes, "other text").unwrap();
    fs::File::options()
        .write(true)
        .open(&bytes)
        .unwrap()
        .set_modified(time)
        .unwrap();
    *setup.place.lock().unwrap() = place.clone();
    // The excluded folder goes with the drive.
    let top = place.display().to_string();
    let start = Instant::now();
    loop {
        let source = tray.source(1);
        assert_eq!(source.excluded, ["private"]);
        if source.folders_top == top
            && !tray.search("a.png").is_empty()
            && tray.images().images == 1
        {
            break;
        }
        assert!(start.elapsed() < WAIT, "{source:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(500));
    tray.done(1);
    let found = [("a.png".to_owned(), Some("[alpha] text".to_owned()))];
    assert_eq!(tray.search("alpha"), found);

    // "Remove" takes what was read along, also with the plugin disabled.
    tray.switch(false);
    tray.command(|id| TrayRequest::RemoveSource { id, volume: 1 })
        .unwrap();
    tray.wait("the text gone", |i| i.images == 0);
    drop(tray);
    svc.stop();
}

fn copy_with_times(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for file in fs::read_dir(from).unwrap().flatten() {
        let new = to.join(file.file_name());
        fs::copy(file.path(), &new).unwrap();
        let time = file.metadata().unwrap().modified().unwrap();
        fs::File::options()
            .write(true)
            .open(&new)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }
}

#[test]
fn a_changed_image_is_read_again_and_a_removed_one_goes() {
    let setup = Setup::new("changed");
    let a = setup.image("a.png", "first");
    setup.image("b.png", "second");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    tray.done(2);

    // Changed into one the worker fails on: it is worked on again.
    setup.image("a.png", "fail this time");
    tray.rescan();
    tray.wait("the changed image failed", |i| ocr(i) == (0, 1, 1, 0));

    fs::remove_file(setup.photos.join("b.png")).unwrap();
    tray.rescan();
    tray.wait("the removed image gone", |i| i.images == 1);

    setup.image("a.png", "the newest text of all");
    tray.rescan();
    tray.wait("the changed image read", |i| ocr(i) == (0, 1, 0, 0));
    drop(tray);
    svc.stop();
    assert_eq!(
        setup.stored(setup.key_secret(), &a).as_deref(),
        Some("the newest text of all")
    );
}

#[test]
fn nothing_is_read_while_the_plugin_is_disabled() {
    let setup = Setup::new("disabled");
    for n in 0..3 {
        setup.image(&format!("{n}.jpg"), "text");
    }
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    std::thread::sleep(Duration::from_secs(1));
    let images = tray.images();
    assert!(!images.on);
    assert_eq!((images.images, ocr(&images)), (0, (0, 0, 0, 0)));
    let plugin = tray.plugin();
    assert!(!plugin.on && plugin.activity.is_empty(), "{plugin:?}");
    tray.protect(Protection::KeyFile, "", &setup.key_file())
        .unwrap();
    tray.on();
    tray.done(3);
    drop(tray);
    svc.stop();
}

/// A plugin that reads files is not enabled before a password or a key
/// file protects what it keeps; the key store alone never does.
#[test]
fn a_worker_is_not_enabled_before_a_password_or_a_key_file_is_set() {
    let setup = Setup::new("store");
    setup.image("a.png", "first");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    assert_eq!(tray.images().protection, Protection::None);
    let refused = tray.try_switch(true).unwrap_err();
    assert!(refused.contains("encryption"), "{refused}");
    std::thread::sleep(Duration::from_millis(500));
    let images = tray.images();
    assert!(!images.on && !tray.plugin().on);
    assert_eq!((images.images, ocr(&images)), (0, (0, 0, 0, 0)));
    assert!(!setup.folders.data.join("images.key").exists());
    tray.protect(Protection::Password, PASSWORD, "").unwrap();
    tray.on();
    let images = tray.done(1);
    assert_eq!(images.protection, Protection::Password);
    assert!(!images.locked);
    drop(tray);
    svc.stop();
    // Nothing of the text lies in the store unencrypted, and the password
    // opens it only together with the key store's key.
    let stored = fs::read(setup.folders.data.join(media_db::FILE)).unwrap();
    assert!(!stored.windows(5).any(|w| w == b"first"));
    let a = setup.path("a.png");
    assert_eq!(
        setup.stored(Secret::password(PASSWORD), &a).as_deref(),
        Some("first")
    );
}

/// What is left when the computer goes off before the store has its key:
/// the settings and the key file say that one was set.
fn leave_a_half_finished_setup(setup: &Setup, kind: &str, on: bool) {
    let (mut file, _) = SettingsFile::load(&setup.folders.settings_file());
    file.settings.images.protection = kind.into();
    if kind != "password" {
        file.settings.images.key_file = setup.key_file();
    }
    if on {
        file.settings.plugins.entry(WORKER.into()).or_default().on = true;
    }
    file.save().unwrap();
    fs::create_dir_all(&setup.folders.data).unwrap();
    fs::write(setup.folders.data.join("images.key"), b"of no use").unwrap();
}

#[test]
fn a_setup_that_was_interrupted_is_done_again_as_if_new() {
    for kind in ["password", "key-file", "both"] {
        let setup = Setup::new(&format!("interrupted-{kind}"));
        setup.image("a.png", "alpha");
        leave_a_half_finished_setup(&setup, kind, false);
        let (svc, _log) = setup.start(Rights::AsService);
        let mut tray = Tray::connect(&setup.channel);
        let images = tray.wait("cleared", |i| i.protection == Protection::None);
        assert!(images.key_file.is_empty(), "{images:?}");
        assert!(!setup.folders.data.join("images.key").exists());
        tray.protect(Protection::Password, PASSWORD, "").unwrap();
        tray.switch(true);
        tray.done(1);
        drop(tray);
        svc.stop();
        assert_eq!(
            setup.stored(Secret::password(PASSWORD), &setup.path("a.png")),
            Some("alpha".into())
        );
    }
}

#[test]
fn a_setup_whose_key_or_settings_cannot_be_saved_leaves_nothing_behind() {
    let setup = Setup::new("setup-not-saved");
    setup.image("a.png", "alpha");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    let key = setup.folders.data.join("images.key");
    let settings_new = setup.folders.settings_file().with_extension("toml.new");
    // A folder with a file in it stands where the file has to go.
    for (blocked, says) in [
        (&key, "key could not"),
        (&settings_new, "setting could not"),
    ] {
        fs::create_dir_all(blocked).unwrap();
        fs::write(blocked.join("in the way"), b"x").unwrap();
        let refused = tray
            .protect(Protection::Password, PASSWORD, "")
            .expect_err("set though it could not be saved");
        assert!(refused.contains(says), "{refused}");
        assert_eq!(tray.images().protection, Protection::None);
        fs::remove_dir_all(blocked).unwrap();
        assert!(!key.exists(), "the key stayed after: {refused}");
    }
    tray.protect(Protection::Password, PASSWORD, "").unwrap();
    // A change that cannot be saved leaves the password as it was.
    fs::create_dir_all(settings_new.join("in the way")).unwrap();
    tray.protect(Protection::KeyFile, "", &setup.key_file())
        .expect_err("changed though it could not be saved");
    fs::remove_dir_all(&settings_new).unwrap();
    assert_eq!(tray.images().protection, Protection::Password);
    tray.switch(true);
    tray.done(1);
    drop(tray);
    svc.stop();
    assert_eq!(
        setup.stored(Secret::password(PASSWORD), &setup.path("a.png")),
        Some("alpha".into())
    );
}

#[test]
fn an_older_store_is_replaced_and_the_plugin_says_why_it_is_disabled() {
    for kind in ["password", "key-file"] {
        let setup = Setup::new(&format!("older-{kind}"));
        setup.image("a.png", "alpha");
        leave_a_half_finished_setup(&setup, kind, true);
        {
            const META: redb::TableDefinition<&[u8], &[u8]> = redb::TableDefinition::new("meta");
            let db = redb::Database::create(setup.folders.data.join(media_db::FILE)).unwrap();
            let tx = db.begin_write().unwrap();
            let older = 1u32.to_be_bytes();
            tx.open_table(META)
                .unwrap()
                .insert(b"format".as_slice(), older.as_slice())
                .unwrap();
            tx.commit().unwrap();
        }
        let (svc, _log) = setup.start(Rights::AsService);
        let mut tray = Tray::connect(&setup.channel);
        tray.wait("cleared", |i| i.protection == Protection::None);
        let plugin = tray.disabled();
        assert!(plugin.reason.contains("does not read"), "{plugin:?}");
        tray.protect(Protection::Password, PASSWORD, "").unwrap();
        assert_eq!(tray.plugin().reason, "", "the reason holds no longer");
        tray.switch(true);
        tray.done(1);
        // Deleted while locked, the text is gone for another reason.
        tray.command(|id| TrayRequest::LockImages { id }).unwrap();
        tray.command(|id| TrayRequest::DeleteImageData { id })
            .unwrap();
        assert_eq!(tray.disabled().reason, "Set up encryption first.");
        drop(tray);
        svc.stop();
    }
}

#[test]
fn a_store_of_format_2_is_converted_by_itself_after_the_start() {
    const META: redb::TableDefinition<&[u8], &[u8]> = redb::TableDefinition::new("meta");
    const IMAGES: redb::TableDefinition<&[u8], &[u8]> = redb::TableDefinition::new("images");
    let setup = Setup::new("format-2");
    setup.image("a.png", "alpha");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.protect(Protection::Password, PASSWORD, "").unwrap();
    drop(tray);
    svc.stop();
    let file = setup.folders.data.join(media_db::FILE);
    let format = || {
        let db = redb::Database::open(&file).unwrap();
        let table = db.begin_read().unwrap().open_table(META).unwrap();
        let bytes = table.get(b"format".as_slice()).unwrap().unwrap();
        u32::from_be_bytes(bytes.value().try_into().unwrap())
    };
    {
        let db = redb::Database::open(&file).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(META)
            .unwrap()
            .insert(b"format".as_slice(), 2u32.to_be_bytes().as_slice())
            .unwrap();
        tx.open_table(IMAGES).unwrap();
        tx.commit().unwrap();
    }
    assert_eq!(format(), 2);
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    // The kept password opens it, and the same password goes on. A computer
    // that keeps none gets it typed.
    if !tray.images().can_keep_password {
        tray.wait("locked", |i| i.locked && i.locked_at > 0);
        tray.unlock(PASSWORD).unwrap();
    }
    tray.wait("unlocked", |i| {
        i.protection == Protection::Password && !i.locked
    });
    tray.switch(true);
    tray.done(1);
    drop(tray);
    svc.stop();
    assert_eq!(format(), media_db::FORMAT);
    assert_eq!(
        setup.stored(Secret::password(PASSWORD), &setup.path("a.png")),
        Some("alpha".into())
    );
}

#[test]
fn the_key_of_a_store_that_is_set_aside_or_missing_is_kept() {
    for (name, says) in [("aside", "set aside"), ("missing", "is missing")] {
        let setup = Setup::new(&format!("store-{name}"));
        setup.image("a.png", "alpha");
        let (svc, _log) = setup.start(Rights::AsService);
        let mut tray = Tray::connect(&setup.channel);
        tray.begin(&setup);
        tray.done(1);
        drop(tray);
        svc.stop();
        let data = &setup.folders.data;
        let key = fs::read(data.join("images.key")).unwrap();
        let store = data.join(media_db::FILE);
        if name == "aside" {
            fs::write(&store, b"no store at all").unwrap();
        } else {
            fs::remove_file(&store).unwrap();
        }
        let (svc, _log) = setup.start(Rights::AsService);
        let mut tray = Tray::connect(&setup.channel);
        tray.wait("cleared", |i| i.protection == Protection::None);
        assert!(!data.join("images.key").exists());
        assert_eq!(fs::read(data.join("images.key.bad")).unwrap(), key);
        let plugin = tray.disabled();
        assert!(plugin.reason.contains(says), "{plugin:?}");
        tray.begin(&setup);
        tray.done(1);
        // "Delete stored text…" takes it along.
        assert!(data.join("media.redb.bad").exists() || name == "missing");
        tray.command(|id| TrayRequest::DeleteImageData { id })
            .unwrap();
        assert!(!data.join("images.key.bad").exists());
        assert!(!data.join("media.redb.bad").exists());
        drop(tray);
        svc.stop();
    }
}

#[test]
fn two_first_setups_at_once_leave_a_store_that_opens() {
    let setup = Setup::new("two-setups");
    setup.image("a.png", "alpha");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut trays: Vec<Tray> = (0..2).map(|_| Tray::connect(&setup.channel)).collect();
    let results: Vec<_> = std::thread::scope(|s| {
        let running: Vec<_> = trays
            .iter_mut()
            .map(|t| s.spawn(|| t.protect(Protection::Password, PASSWORD, "")))
            .collect();
        running.into_iter().map(|r| r.join().unwrap()).collect()
    });
    assert!(results.iter().any(Result::is_ok), "{results:?}");
    let tray = &mut trays[0];
    assert_eq!(tray.images().protection, Protection::Password);
    tray.on();
    tray.done(1);
    drop(trays);
    svc.stop();
    assert_eq!(
        setup.stored(Secret::password(PASSWORD), &setup.path("a.png")),
        Some("alpha".into())
    );
}

/// The settings are saved before the store's key is wrapped anew: a stop
/// in between leaves them naming what does not open the store yet.
#[test]
fn a_change_of_protection_that_was_interrupted_locks_nobody_out() {
    let setup = Setup::new("change-interrupted");
    setup.image("a.png", "alpha");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.protect(Protection::Password, PASSWORD, "").unwrap();
    tray.on();
    tray.done(1);
    drop(tray);
    svc.stop();
    let name = |kind: &str, key_file: String| {
        let (mut file, _) = SettingsFile::load(&setup.folders.settings_file());
        file.settings.images.protection = kind.into();
        file.settings.images.key_file = key_file;
        file.save().unwrap();
    };

    // From the password to a key file: the password still opens it.
    name("key-file", setup.key_file());
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.wait("a password", |i| i.protection == Protection::Password);
    tray.unlock(PASSWORD).unwrap();
    tray.done(1);
    tray.protect(Protection::KeyFile, "", &setup.key_file())
        .unwrap();
    drop(tray);
    svc.stop();

    // From the key file to a password: choosing the file again opens it.
    name("password", String::new());
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.wait("a key file", |i| i.protection == Protection::KeyFile);
    tray.protect(Protection::KeyFile, "", &setup.key_file())
        .unwrap();
    assert!(!tray.done(1).locked);
    drop(tray);
    svc.stop();
    assert_eq!(
        setup.stored(setup.key_secret(), &setup.path("a.png")),
        Some("alpha".into())
    );
}

#[test]
fn a_worker_works_on_the_whole_index_unless_told_otherwise() {
    let setup = Setup::new("whole");
    setup.image("a.png", "first");
    fs::write(setup.drive.join("outside.png"), "outside").unwrap();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.protect(Protection::KeyFile, "", &setup.key_file())
        .unwrap();
    tray.on();
    tray.done(2);
    drop(tray);
    svc.stop();
}

#[test]
fn a_worker_that_ends_on_one_image_leaves_the_others_read() {
    let setup = Setup::new("crash");
    for n in 0..4 {
        setup.image(&format!("good {n}.png"), "text");
    }
    setup.image("bad.png", "crash");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    tray.wait("four read, one failed", |i| ocr(i) == (0, 4, 1, 0));
    drop(tray);
    svc.stop();
}

#[test]
fn the_log_names_the_files_that_fail_and_no_text_from_them() {
    let setup = Setup::new("log");
    let good = setup.image("good.png", "wellread secret");
    let failing = setup.image("failing.png", "fail secret");
    let crashing = setup.image("crashing.png", "crash secret");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    tray.wait("one read, two failed", |i| ocr(i) == (0, 1, 2, 0));
    drop(tray);
    svc.stop();
    let logs = setup.folders.logs.clone().unwrap();
    let log = fs::read_to_string(logs.join("service.log")).unwrap();
    for (path, reason) in [
        (&failing, "The test worker was told to fail."),
        (
            &crashing,
            "The worker stopped while it worked on the image.",
        ),
    ] {
        let line = format!("WARN plugin Test worker: {path}: not read: {reason}\n");
        assert!(log.contains(&line), "no {line}in:\n{log}");
    }
    assert!(!log.contains(&good), "{log}");
    for text in ["secret", "wellread", PASSWORD] {
        assert!(!log.contains(text), "{text} in:\n{log}");
    }
}

/// Files that crash the worker do not disable it while it reads others in
/// between.
#[test]
fn files_that_crash_the_worker_do_not_disable_it_while_others_are_read() {
    let setup = Setup::new("crashes");
    for n in 0..4 {
        setup.image(&format!("{n} a good.png"), "text");
        setup.image(&format!("{n} b bad.png"), "crash");
    }
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    tray.wait("four read, four failed", |i| ocr(i) == (0, 4, 4, 0));
    assert!(tray.plugin().on);
    drop(tray);
    svc.stop();
}

/// A worker that gives its files back is started again; when it reads
/// nothing in between it is disabled, and no file counts as failed.
#[test]
fn a_worker_that_can_go_no_further_is_disabled_and_its_files_wait() {
    let setup = Setup::new("back");
    for n in 0..5 {
        setup.image(&format!("{n}.png"), "back");
    }
    let mut setup = setup;
    setup.timing.pass_every = Duration::from_secs(3600);
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    let plugin = tray.disabled();
    assert!(
        plugin.reason.starts_with("It stopped 3 times")
            && plugin.reason.contains("because the test card failed."),
        "{}",
        plugin.reason
    );
    assert_eq!(ocr(&tray.images()), (5, 0, 0, 0));
    drop(tray);
    svc.stop();
}

/// A worker that does not take its settings is disabled with what it said,
/// and no file is tried.
#[test]
fn a_worker_that_refuses_its_settings_is_disabled_and_says_why() {
    let setup = Setup::new("bad-settings");
    setup.image("a.png", "first");
    let odd = "[[setting]]\nkey = \"odd\"\nlabel = \"Odd\"\ntype = \"text\"\ndefault = \"\"\n";
    worker_file_with(&setup.files, WORKER, "none", b"a model", odd);
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    assert_eq!(tray.disabled().reason, "no setting odd");
    let (_, done, failed, skipped) = ocr(&tray.images());
    assert_eq!((done, failed, skipped), (0, 0, 0));
    drop(tray);
    svc.stop();
}

/// A worker that goes forward is left alone, however long a file takes;
/// settings changed meanwhile are taken after it.
#[test]
fn a_file_with_steps_and_settings_changed_meanwhile_do_not_end_the_worker() {
    let mut setup = Setup::new("settings-meanwhile");
    // Hung after two seconds without a step.
    setup.timing.hung_minute = Duration::from_millis(200);
    setup.image("long.png", "steps:5000");
    let slow = "[[setting]]\nkey = \"slow_ms\"\nlabel = \"Wait\"\ntype = \"int\"\ndefault = 0\nmin = 0\nmax = 600000\n";
    worker_file_with(&setup.files, WORKER, "none", b"a model", slow);
    let (svc, log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    tray.wait("the file waits", |i| ocr(i).0 == 1);
    std::thread::sleep(Duration::from_secs(1));
    tray.command(|id| TrayRequest::SetPluginSetting {
        id,
        plugin: WORKER.into(),
        setting: Setting {
            key: "slow_ms".into(),
            value: SettingValue::Int(1),
        },
    })
    .unwrap();
    tray.done(1);
    let logged: String = fs::read_dir(&log.0)
        .unwrap()
        .flatten()
        .map(|f| fs::read_to_string(f.path()).unwrap())
        .collect();
    assert!(!logged.contains("Test worker stopped"), "{logged}");
    drop(tray);
    svc.stop();
}

#[test]
fn an_image_the_worker_stands_still_on_fails_after_the_others_are_read() {
    let mut setup = Setup::new("hung");
    setup.timing.hung_minute = Duration::from_millis(200);
    setup.image("a hangs.png", "slow:600000");
    setup.image("b fast.png", "text");
    setup.image("c fast.png", "text");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    tray.wait("the others are read first", |i| ocr(i) == (1, 2, 0, 0));
    tray.wait("one failed", |i| ocr(i) == (0, 2, 1, 0));
    assert!(tray.plugin().on, "never disabled for it");

    tray.command(|id| TrayRequest::RetryWork { id }).unwrap();
    tray.wait("tried again", |i| ocr(i) == (1, 2, 0, 0));
    drop(tray);
    svc.stop();
}

/// A plugin that says so itself may stand still for longer.
#[test]
fn a_plugin_sets_its_own_time_to_count_as_hung() {
    let mut setup = Setup::new("own-limit");
    setup.timing.hung_minute = Duration::from_millis(200);
    let longer = "hung_after_minutes = 100\n";
    worker_file_with(&setup.files, WORKER, "none", b"a model", longer);
    setup.image("a.png", "slow:4000");
    let (svc, log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    tray.done(1);
    let logged: String = fs::read_dir(&log.0)
        .unwrap()
        .flatten()
        .map(|f| fs::read_to_string(f.path()).unwrap())
        .collect();
    assert!(!logged.contains("stood still"), "{logged}");
    drop(tray);
    svc.stop();
}

#[test]
fn excluded_folders_are_not_read_and_lose_what_was_read() {
    let setup = Setup::new("left-out");
    let a = setup.image("a.png", "first");
    let private = setup.photos.join("private");
    fs::create_dir_all(&private).unwrap();
    let secret = private.join("secret.png");
    fs::write(&secret, "second").unwrap();
    let secret = secret.display().to_string();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.protect(Protection::KeyFile, "", &setup.key_file())
        .unwrap();
    let private = private.display().to_string();
    tray.exclude(1, &[&private]);
    tray.on();
    let images = tray.done(1);
    assert_eq!(images.images, 1);
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(tray.images().images, 1, "the folder left out stays unread");

    // Indexed again: its file is read.
    tray.exclude(1, &[]);
    tray.done(2);
    assert_eq!(tray.names("content:second"), ["secret.png"]);
    // Left out again: what was read from it goes, and its name with it.
    tray.exclude(1, &[&private]);
    assert!(tray.names("content:second").is_empty());
    assert!(tray.names("secret.png").is_empty());
    tray.wait("one left", |i| i.images == 1);
    // Excluded from the plugin: everything read goes.
    tray.without(1, &[WORKER]).unwrap();
    tray.wait("nothing left", |i| i.images == 0);
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(tray.images().images, 0, "nothing is read again");
    drop(tray);
    svc.stop();
    assert_eq!(setup.stored(setup.key_secret(), &a), None);
    assert_eq!(setup.stored(setup.key_secret(), &secret), None);
}

/// A folder or a plugin excluded while the store was locked, and CenterSearch
/// started again before it was unlocked: the text goes then, with no plugin
/// on.
#[test]
fn excluded_folders_lose_their_text_after_a_restart_too() {
    text_goes_after_a_restart("left-out-restart", 1, |source| {
        let private = Path::new("photos").join("private");
        source.excluded = vec![private.display().to_string()];
    });
}

#[test]
fn excluded_plugins_lose_their_text_after_a_restart_too() {
    text_goes_after_a_restart("without-restart", 0, |source| {
        source.without_plugins = vec![WORKER.into()];
    });
}

fn text_goes_after_a_restart(name: &str, left: u64, change: impl FnOnce(&mut Source)) {
    let setup = Setup::new(name);
    setup.image("a.png", "first");
    fs::create_dir_all(setup.photos.join("private")).unwrap();
    let secret = Path::new("private").join("secret.png");
    setup.image(&secret.display().to_string(), "second");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    tray.done(2);
    tray.switch(false);
    drop(tray);
    svc.stop();

    let (mut file, _) = SettingsFile::load(&setup.folders.settings_file());
    change(&mut file.settings.sources[0]);
    file.save().unwrap();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    // Before the store is open something counts as stored.
    tray.wait("the text gone", |i| {
        i.images == left && i.stored_any == (left > 0)
    });
    drop(tray);
    svc.stop();
}

/// A location inside the one a plugin is excluded from keeps its text; the
/// text around it goes, with the plugin disabled too.
#[test]
fn excluded_plugins_lose_the_text_around_a_location_inside() {
    let setup = Setup::new("without-around");
    setup.image("a.png", "first");
    // On the ignore list, so it can be a location beside its drive.
    let own = setup.photos.join("node_modules");
    fs::create_dir_all(&own).unwrap();
    fs::write(own.join("b.png"), "second").unwrap();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    tray.done(1);
    let path = own.display().to_string();
    tray.command(|id| TrayRequest::AddFolder { id, path })
        .unwrap();
    tray.done(2);
    tray.switch(false);
    tray.without(1, &[WORKER]).unwrap();
    tray.wait("one left", |i| i.images == 1);
    assert_eq!(tray.names("content:second"), ["b.png"]);
    drop(tray);
    svc.stop();
}

#[cfg(windows)]
#[test]
fn what_was_read_from_listed_files_is_deleted_when_they_leave_the_index() {
    let setup = Setup::new("listed");
    let a = setup.image("a.png", "first");
    fs::create_dir_all(setup.photos.join("node_modules")).unwrap();
    let listed = setup.image(r"node_modules\icon.png", "second");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    let list = |tray: &mut Tray, on| {
        tray.command(|id| TrayRequest::SetIgnoreList { id, volume: 1, on })
            .unwrap();
    };
    list(&mut tray, false);
    tray.begin(&setup);
    tray.done(2);
    list(&mut tray, true);
    tray.wait("the listed file gone", |i| i.images == 1);
    drop(tray);
    svc.stop();
    let stored = |path: &str| setup.stored(setup.key_secret(), path);
    assert_eq!(stored(&a).as_deref(), Some("first"));
    assert_eq!(stored(&listed), None);
}

#[test]
fn everything_read_is_deleted_on_request_and_read_again() {
    let setup = Setup::new("delete-all");
    setup.image("a.png", "first");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    let images = tray.done(1);
    assert!(images.stored_any && images.stored_bytes > 0);
    tray.switch(false);
    tray.command(|id| TrayRequest::DeleteImageData { id })
        .unwrap();
    tray.wait("nothing kept", |i| i.images == 0 && !i.stored_any);
    tray.on();
    tray.done(1);
    drop(tray);
    svc.stop();
}

#[test]
fn with_a_key_file_work_goes_on_after_a_restart_and_waits_without_the_file() {
    let setup = Setup::new("restart");
    for n in 0..6 {
        setup.image(&format!("{n}.png"), "slow:300");
    }
    let (svc, log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    tray.wait("the first image read", |i| ocr(i).1 >= 1);
    drop(tray);
    svc.stop();
    drop(log);

    let (svc, log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    let images = tray.done(6);
    assert!(images.on && !images.locked);
    assert_eq!(images.protection, Protection::KeyFile);
    drop(tray);
    svc.stop();
    drop(log);

    // Without the key file nothing is read or shown.
    fs::remove_file(&setup.key_file).unwrap();
    setup.image("new.png", "text");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.wait("locked for want of the key file", |i| {
        i.locked && i.notices.iter().any(|n| n.contains("key file"))
    });
    std::thread::sleep(Duration::from_secs(1));
    assert!(tray.images().locked);
    // The file back: it goes on by itself.
    fs::write(&setup.key_file, [7u8; 32]).unwrap();
    tray.done(7);
    drop(tray);
    svc.stop();

    // A link in the key file's place is not followed.
    #[cfg(unix)]
    {
        let real = setup.dir.join("the real key");
        fs::rename(&setup.key_file, &real).unwrap();
        std::os::unix::fs::symlink(&real, &setup.key_file).unwrap();
        let (svc, _log) = setup.start(Rights::AsService);
        let mut tray = Tray::connect(&setup.channel);
        tray.wait("locked for want of the key file", |i| {
            i.locked && i.notices.iter().any(|n| n.contains("key file"))
        });
        std::thread::sleep(Duration::from_secs(1));
        assert!(tray.images().locked);
        drop(tray);
        svc.stop();
    }
}

/// One result list: files found by their name, by the text read from
/// them, or both; the matching line under a file found by its text.
#[test]
fn a_search_finds_files_by_their_text_as_by_their_name() {
    let setup = Setup::new("text-search");
    setup.image("scan.png", "Lyon\n  Reçu no. 2048\nde février");
    setup.image("photo.jpg", "REÇU\n2048 payé");
    setup.image("recu 7.png", "Invoice number\n2048");
    setup.image("empty.png", "nothing here");
    fs::write(setup.photos.join("recu notes.txt"), "recu").unwrap();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.protect(Protection::Password, PASSWORD, "").unwrap();
    tray.on();
    tray.done(4);
    let row = |name: &str, line: Option<&str>| (name.to_owned(), line.map(str::to_owned));

    // Plain words: apart, whatever the case and the accents, in the name
    // or in the text.
    assert_eq!(
        tray.search("recu"),
        [
            row("recu 7.png", None),
            row("recu notes.txt", None),
            row("photo.jpg", Some("[REÇU]")),
            row("scan.png", Some("[Reçu] no. 2048")),
        ]
    );
    assert_eq!(
        tray.search("2048 recu"),
        [
            row("photo.jpg", Some("[REÇU]")),
            row("scan.png", Some("[Reçu] no. [2048]")),
        ]
    );
    // Filters limit files found by their text as those found by name.
    assert_eq!(
        tray.search("recu ext:png"),
        [
            row("recu 7.png", None),
            row("scan.png", Some("[Reçu] no. 2048")),
        ]
    );
    assert_eq!(
        tray.search("recu *.jpg"),
        [row("photo.jpg", Some("[REÇU]"))]
    );
    assert_eq!(
        tray.search("2048 !recu"),
        [row("recu 7.png", Some("[2048]"))],
        "by its text; the name is not asked"
    );
    // Quotes: the phrase with its accents, across a line break.
    assert_eq!(
        tray.search("\"invoice number 2048\""),
        [row("recu 7.png", Some("[Invoice] [number]"))]
    );
    assert_eq!(
        tray.search("\"reçu\""),
        [
            row("photo.jpg", Some("[REÇU]")),
            row("scan.png", Some("[Reçu] no. 2048")),
        ]
    );
    // case: upper and lower case count.
    assert_eq!(
        tray.search("case:\"Reçu\""),
        [row("scan.png", Some("[Reçu] no. 2048"))]
    );
    assert!(tray.search("case:\"reçu\"").is_empty());
    assert!(tray.search("fevrier 7").is_empty());

    // ocrtext: the text only.
    let photo = || row("photo.jpg", Some("[REÇU]"));
    let scan = || row("scan.png", Some("[Reçu] no. 2048"));
    assert_eq!(tray.search("ocrtext:recu"), [photo(), scan()]);
    assert_eq!(tray.search("ocrtext:recu ext:png"), [scan()]);
    assert_eq!(
        tray.search("ocrtext:2048 recu"),
        [
            row("photo.jpg", Some("[REÇU]")),
            row("scan.png", Some("[Reçu] no. [2048]")),
        ]
    );
    assert_eq!(tray.search("ocrtext: case:\"Reçu\""), [scan()]);
    assert_eq!(
        tray.search("ocrtext:fevrier|invoice"),
        [
            row("recu 7.png", Some("[Invoice] number")),
            row("scan.png", Some("de [février]")),
        ]
    );
    assert_eq!(tray.search("ocrtext:").len(), 4);
    assert_eq!(
        tray.search("recu !ocrtext:invoice"),
        [row("recu notes.txt", None), photo(), scan()]
    );

    // Locked: names only.
    tray.command(|id| TrayRequest::LockImages { id }).unwrap();
    assert!(tray.search("ocrtext:recu").is_empty());
    assert!(tray.search("recu !ocrtext:invoice").is_empty());
    assert_eq!(
        tray.search("recu"),
        [row("recu 7.png", None), row("recu notes.txt", None)]
    );
    drop(tray);
    svc.stop();
}

/// A paired machine gets files found by their text only after it gave
/// this computer's password; before that, and after the protection
/// changed, it gets what matches by name and nothing of the text.
#[test]
fn a_paired_machine_gets_text_only_after_it_gave_the_password() {
    let a = Setup::new("peer-text-a").named("a");
    a.image("scan.png", "Reçu no. 2048");
    a.image("recu.png", "other");
    let (svc_a, _log_a) = a.start(Rights::AsService);
    let mut tray_a = Tray::connect(&a.channel);
    tray_a.protect(Protection::Password, PASSWORD, "").unwrap();
    tray_a.on();
    tray_a.done(2);

    let b = Setup::new("peer-text-b").named("b");
    let (svc_b, _log_b) = b.start(Rights::AsService);
    let mut tray_b = Tray::connect(&b.channel);
    let (key_a, port_a) = svc_a.peer_node(|n| (n.public_key(), n.port())).unwrap();
    let key_b = svc_b.peer_node(|n| n.public_key()).unwrap();
    svc_a.peer_node(|n| n.add_peer("b", &key_b).unwrap());
    svc_b.peer_node(|n| {
        n.add_peer("a", &key_a).unwrap();
        n.add_seen("a", (std::net::Ipv4Addr::LOCALHOST, port_a).into(), &key_a);
    });
    let row = |name: &str, line: Option<&str>| (name.to_owned(), line.map(str::to_owned));
    let finds_text = |tray: &mut Tray| {
        let id = tray.id();
        tray.link.send(&TrayRequest::Status { id }).unwrap();
        match tray.answer() {
            ServiceReply::Status(s) => s.peers.machines.iter().any(|m| m.name == "a" && m.text),
            other => panic!("not a status: {other:?}"),
        }
    };
    let send = |tray: &mut Tray, password: &str| {
        tray.command(|id| TrayRequest::SendTextKey {
            id,
            machine: "a".into(),
            password: Password(password.into()),
            key_file: String::new(),
        })
    };

    // Not given yet: by name only, and nothing of a file found by text.
    assert_eq!(tray_b.search_all("recu").1, [row("recu.png", None)]);
    assert!(tray_b.search_all("2048").1.is_empty());
    assert!(!finds_text(&mut tray_b));
    assert!(tray_b.search_all("ocrtext:recu").1.is_empty());
    assert!(tray_b.search_all("recu !ocrtext:2048").1.is_empty());

    // A wrong password opens nothing.
    let refused = send(&mut tray_b, "not the password").unwrap_err();
    assert!(
        refused.contains("did not accept this password"),
        "{refused}"
    );
    assert_eq!(tray_b.search_all("recu").1, [row("recu.png", None)]);
    assert!(!finds_text(&mut tray_b));

    // The password: files found by their text come too, with their line.
    std::thread::sleep(Duration::from_millis(1100));
    send(&mut tray_b, PASSWORD).unwrap();
    assert!(finds_text(&mut tray_b));
    assert_eq!(
        tray_b.search_all("recu").1,
        [
            row("recu.png", None),
            row("scan.png", Some("[Reçu] no. 2048")),
        ]
    );
    assert_eq!(
        tray_b.search_all("2048").1,
        [row("scan.png", Some("Reçu no. [2048]"))]
    );
    assert_eq!(
        tray_b.search_all("ocrtext:recu").1,
        [row("scan.png", Some("[Reçu] no. 2048"))]
    );
    assert_eq!(
        tray_b.search_all("recu !ocrtext:2048").1,
        [row("recu.png", None)]
    );

    // Unpaired, and paired again: b gives it again.
    tray_a
        .command(|id| TrayRequest::Unpair {
            id,
            machine: "b".into(),
        })
        .unwrap();
    assert!(tray_b.search_all("recu").1.is_empty());
    svc_a.peer_node(|n| n.add_peer("b", &key_b).unwrap());
    assert_eq!(tray_b.search_all("recu").1, [row("recu.png", None)]);
    send(&mut tray_b, PASSWORD).unwrap();
    assert_eq!(tray_b.search_all("recu").1.len(), 2);

    // Another password on a: b gives it again.
    tray_a
        .protect(Protection::Password, "another password", "")
        .unwrap();
    assert_eq!(tray_b.search_all("recu").1, [row("recu.png", None)]);
    assert!(!finds_text(&mut tray_b));
    drop((tray_a, tray_b));
    svc_b.stop();
    svc_a.stop();
}

#[test]
fn asked_for_at_every_start_the_password_is_waited_for() {
    let setup = Setup::new("password");
    let a = setup.image("a.png", "first");
    let (svc, log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.protect(Protection::Password, PASSWORD, "").unwrap();
    tray.ask_password(true, "").unwrap();
    assert!(tray.images().ask_password);
    assert!(!setup.kept().exists(), "deleted at once");
    tray.on();
    tray.done(1);
    drop(tray);
    svc.stop();
    drop(log);

    setup.image("b.png", "second");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    let images = tray.wait("locked", |i| i.locked);
    assert!(images.notices.iter().any(|n| n == "Stored text is locked"));
    std::thread::sleep(Duration::from_secs(1));
    assert!(tray.images().locked, "it waits for the password");
    assert_eq!(tray.unlock("correct hors").unwrap_err(), "Wrong password.");
    assert!(tray.images().locked);
    let early = tray.command(|id| TrayRequest::UnlockImages {
        id,
        password: Password(PASSWORD.into()),
    });
    assert!(early.unwrap_err().contains("Try again in 1 second"));
    tray.unlock(PASSWORD).unwrap();
    let images = tray.done(2);
    assert!(!images.locked);

    // "Lock now".
    tray.command(|id| TrayRequest::LockImages { id }).unwrap();
    assert!(tray.images().locked);
    drop(tray);
    svc.stop();
    assert_eq!(
        setup.stored(Secret::password(PASSWORD), &a).as_deref(),
        Some("first")
    );
}

/// The password is kept by the key store: nothing is typed after a start,
/// also with no plugin enabled.
#[test]
fn with_a_kept_password_the_text_opens_by_itself() {
    let setup = Setup::new("kept");
    setup.read_one(Protection::Password);
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    assert!(!tray.opened().locked);
    assert_eq!(tray.search("alpha").len(), 1);
    tray.switch(false);
    drop(tray);
    svc.stop();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    let images = tray.opened();
    assert!(!images.on && !images.locked && images.locked_at == 0);
    assert_eq!(tray.search("alpha").len(), 1);

    // "Lock now" holds longer than the time between two tries.
    tray.command(|id| TrayRequest::LockImages { id }).unwrap();
    std::thread::sleep(Duration::from_millis(5500));
    let images = tray.images();
    assert!(images.locked && images.locked_at > 0);
    assert_eq!(images.problem, "");
    assert!(tray.search("alpha").is_empty());
    drop(tray);
    svc.stop();
    // Until the service starts again.
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    assert!(!tray.opened().locked);
    drop(tray);
    svc.stop();
}

/// Text protected before passwords were kept, and a kept password that is
/// damaged: it is typed once.
#[test]
fn a_password_that_is_not_kept_is_typed_once() {
    let setup = Setup::new("typed-once");
    setup.read_one(Protection::Password);
    for damaged in [false, true] {
        if damaged {
            fs::write(setup.kept(), b"no password").unwrap();
        } else {
            let _ = fs::remove_file(setup.kept());
        }
        let (svc, _log) = setup.start(Rights::AsService);
        let mut tray = Tray::connect(&setup.channel);
        let images = tray.wait("locked", |i| i.locked);
        assert_eq!(images.problem, "", "the password is what is missing");
        assert!(tray.unlock("wrong").is_err());
        tray.unlock(PASSWORD).unwrap();
        drop(tray);
        svc.stop();
        let (svc, _log) = setup.start(Rights::AsService);
        let mut tray = Tray::connect(&setup.channel);
        assert!(!tray.opened().locked);
        drop(tray);
        svc.stop();
    }
}

#[test]
fn the_password_is_kept_again_only_when_it_is_the_right_one() {
    let setup = Setup::new("ask-off");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    assert!(tray.ask_password(true, "").is_err(), "there is no password");
    drop(tray);
    svc.stop();
    setup.read_one(Protection::Password);
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    let keeps = !tray.wait("open", |i| i.locked || i.images > 0).locked;
    tray.ask_password(true, "").unwrap();
    for locked in [false, true] {
        if locked {
            tray.command(|id| TrayRequest::LockImages { id }).unwrap();
        }
        let wrong = tray.ask_password(false, "wrong").unwrap_err();
        if keeps {
            assert_eq!(wrong, "Wrong password.");
        }
        assert!(tray.images().ask_password && !setup.kept().exists());
    }
    let right = tray.ask_password(false, PASSWORD);
    assert_eq!(right.is_ok(), keeps, "{right:?}");
    assert_eq!(setup.kept().is_file(), keeps);
    let images = tray.images();
    assert_eq!(images.ask_password, !keeps);
    assert_eq!(images.locked, !keeps, "the right password opens it too");
    drop(tray);
    svc.stop();
}

#[test]
fn a_changed_password_replaces_the_kept_one_and_a_removed_one_deletes_it() {
    let setup = Setup::new("kept-changes");
    setup.read_one(Protection::Password);
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.opened();
    tray.protect(Protection::Password, "another one", "")
        .unwrap();
    drop(tray);
    svc.stop();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.current = "another one".into();
    let images = tray.wait("open", |i| i.locked || i.images > 0);
    assert_eq!(images.locked, !images.can_keep_password);
    if images.locked {
        tray.unlock("another one").unwrap();
    }
    tray.protect(Protection::KeyFile, "", &setup.key_file())
        .unwrap();
    assert!(!setup.kept().exists());
    tray.protect(Protection::Password, PASSWORD, "").unwrap();
    tray.command(|id| TrayRequest::LockImages { id }).unwrap();
    tray.command(|id| TrayRequest::DeleteImageData { id })
        .unwrap();
    assert!(!setup.kept().exists());
    drop(tray);
    svc.stop();
}

/// Also while the text is open, as it is all day.
#[test]
fn a_change_needs_what_is_in_use_now() {
    let setup = Setup::new("change-current");
    setup.read_one(Protection::Password);
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.opened();
    for old in ["", "wrong"] {
        for (kind, password, file) in [
            (Protection::Password, "a new password", String::new()),
            (Protection::KeyFile, "", setup.key_file()),
        ] {
            let refused = tray.change(kind, password, &file, old).unwrap_err();
            assert_eq!(refused, "Wrong password.");
        }
    }
    let images = tray.images();
    assert!(images.protection == Protection::Password && !images.locked);
    let short = tray.change(Protection::Password, "1234567", "", PASSWORD);
    assert_eq!(
        short.unwrap_err(),
        "A password needs at least 8 characters."
    );
    tray.change(Protection::KeyFile, "", &setup.key_file(), PASSWORD)
        .unwrap();
    // The key file in use has to be there.
    fs::rename(&setup.key_file, setup.dir.join("elsewhere")).unwrap();
    let refused = tray.change(Protection::Password, PASSWORD, "", "");
    assert!(refused.unwrap_err().contains("not there"));
    drop(tray);
    svc.stop();
}

/// The key file missing is not a wrong password, and makes nobody wait.
#[test]
fn a_change_without_the_key_file_there_says_so() {
    let setup = Setup::new("change-no-file");
    setup.read_one(Protection::Both);
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.wait("open", |i| i.locked || i.images > 0);
    let away = setup.dir.join("away");
    fs::rename(&setup.key_file, &away).unwrap();
    for _ in 0..2 {
        let refused = tray.command(|id| TrayRequest::SetImageProtection {
            id,
            kind: Protection::Password,
            password: Password("a new password".into()),
            key_file: String::new(),
            old_password: Password(PASSWORD.into()),
        });
        let refused = refused.unwrap_err();
        assert!(refused.contains(&setup.key_file()), "{refused}");
    }
    fs::rename(&away, &setup.key_file).unwrap();
    tray.protect(Protection::Password, "a new password", "")
        .unwrap();
    drop(tray);
    svc.stop();
}

/// A stop after the store was wrapped with this computer's new key and
/// before that key took its place, and one before the store was wrapped.
#[test]
fn a_change_makes_a_new_key_and_a_stop_in_between_locks_nobody_out() {
    let setup = Setup::new("new-key");
    let data = setup.folders.data.clone();
    let (key, next) = (data.join("images.key"), data.join("images.key.next"));
    setup.read_one(Protection::KeyFile);
    let old = fs::read(&key).unwrap();
    let old_store = fs::read(data.join(media_db::FILE)).unwrap();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.wait("open", |i| !i.locked && i.images > 0);
    tray.protect(Protection::KeyFile, "", &setup.key_file())
        .unwrap();
    drop(tray);
    svc.stop();
    let new = fs::read(&key).unwrap();
    assert!(new != old && !next.exists());
    for (at_key, at_next) in [(&old, &new), (&new, &old)] {
        fs::write(&key, at_key).unwrap();
        fs::write(&next, at_next).unwrap();
        let (svc, _log) = setup.start(Rights::AsService);
        let mut tray = Tray::connect(&setup.channel);
        tray.wait("open", |i| !i.locked && i.images > 0);
        drop(tray);
        svc.stop();
        assert!(fs::read(&key).unwrap() == new && !next.exists());
    }
    // A new key that cannot be read right now is not thrown away: it may be
    // the one the store has.
    fs::write(&key, &old).unwrap();
    fs::write(&next, b"unreadable").unwrap();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.wait("locked", |i| i.locked && !i.problem.is_empty());
    drop(tray);
    svc.stop();
    assert!(next.exists() && fs::read(&key).unwrap() == old);
    // Both are kept for a store that is missing and may come back.
    let store = data.join(media_db::FILE);
    let away = data.join("away");
    fs::rename(&store, &away).unwrap();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.wait("cleared", |i| i.protection == Protection::None);
    drop(tray);
    svc.stop();
    assert!(data.join("images.key.bad").exists() && data.join("images.key.next.bad").exists());
    fs::write(&key, &new).unwrap();
    // A copy of the store from before does not open with what is here now.
    fs::write(data.join(media_db::FILE), old_store).unwrap();
    let (db, _) = MediaDb::open(&data).unwrap();
    let secret = setup.key_secret();
    let secret = secret.with_store(service::store_key_in(&data).unwrap());
    assert!(!db.unlock(&secret).unwrap());
}

/// A stop between two steps of a change leaves the kept password behind:
/// the next start deletes it.
#[test]
fn a_password_left_behind_is_deleted_at_the_next_start() {
    let setup = Setup::new("left-behind");
    setup.read_one(Protection::Password);
    for key_file_only in [false, true] {
        let (svc, _log) = setup.start(Rights::AsService);
        let mut tray = Tray::connect(&setup.channel);
        tray.wait("open", |i| i.locked || i.images > 0);
        if key_file_only {
            tray.unlock(PASSWORD).unwrap();
            tray.protect(Protection::KeyFile, "", &setup.key_file())
                .unwrap();
        } else {
            tray.ask_password(true, "").unwrap();
        }
        drop(tray);
        svc.stop();
        fs::write(setup.kept(), b"left behind").unwrap();
        fs::write(setup.folders.data.join("images.pass.new"), b"half").unwrap();
        let (svc, _log) = setup.start(Rights::AsService);
        let mut tray = Tray::connect(&setup.channel);
        tray.wait("open", |i| i.locked || i.images > 0);
        assert!(!setup.kept().exists());
        assert!(!setup.folders.data.join("images.pass.new").exists());
        drop(tray);
        svc.stop();
    }
}

#[test]
fn with_both_the_key_file_is_needed_beside_the_kept_password() {
    let setup = Setup::new("kept-both");
    setup.read_one(Protection::Both);
    fs::remove_file(&setup.key_file).unwrap();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    let images = tray.wait("locked", |i| i.locked && !i.problem.is_empty());
    assert!(images.problem.contains(&setup.key_file()), "{images:?}");
    // The file back: it goes on by itself.
    fs::write(&setup.key_file, [7u8; 32]).unwrap();
    let images = tray.wait("open or only the password missing", |i| {
        i.problem.is_empty()
    });
    assert_eq!(images.locked, !images.can_keep_password);
    drop(tray);
    svc.stop();
    // Another file in its place opens nothing; the right one does.
    fs::write(&setup.key_file, [8u8; 32]).unwrap();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.wait("locked", |i| i.locked);
    assert!(tray.unlock(PASSWORD).is_err());
    fs::write(&setup.key_file, [7u8; 32]).unwrap();
    tray.unlock(PASSWORD).unwrap();
    assert!(!tray.images().locked);
    drop(tray);
    svc.stop();
}

#[test]
fn changing_from_a_password_to_a_key_file_keeps_what_was_read() {
    let setup = Setup::new("rewrap");
    let a = setup.image("a.png", "first");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.protect(Protection::Password, PASSWORD, "").unwrap();
    tray.on();
    tray.done(1);
    tray.protect(Protection::KeyFile, "", &setup.key_file())
        .unwrap();
    let images = tray.done(1);
    assert_eq!(images.protection, Protection::KeyFile);
    assert_eq!(images.key_file, setup.key_file());
    // A password and a key file together.
    tray.protect(Protection::Both, PASSWORD, &setup.key_file())
        .unwrap();
    assert_eq!(tray.done(1).protection, Protection::Both);
    drop(tray);
    svc.stop();
    let both = Secret::both(PASSWORD, &fs::read(&setup.key_file).unwrap()).unwrap();
    assert_eq!(setup.stored(both, &a).as_deref(), Some("first"));
}

#[test]
fn requests_that_do_not_fit_are_refused() {
    let setup = Setup::new("refused");
    worker_file(&setup.files, "online", "internet", b"a made-up model");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);

    let missing = setup.dir.join("no such key").display().to_string();
    assert!(tray.protect(Protection::KeyFile, "", &missing).is_err());
    assert_eq!(tray.images().protection, Protection::None);
    #[cfg(windows)]
    assert_eq!(
        tray.protect(Protection::KeyFile, "", r"\\127.0.0.1\nothing\key")
            .unwrap_err(),
        "A key file on another computer cannot be used. Copy it to this computer or to a \
         removable drive."
    );
    tray.protect(Protection::KeyFile, "", &setup.key_file())
        .unwrap();

    // A plugin that works on files and asks for network access is
    // disabled, says why and cannot be enabled.
    let online = |tray: &mut Tray, make: fn(u64) -> TrayRequest| tray.command(make);
    let refused = online(&mut tray, |id| TrayRequest::SetPluginOn {
        id,
        plugin: "online".into(),
        on: true,
    });
    assert!(refused.unwrap_err().contains("network access"));
    // A location is excluded only from a plugin that is there.
    let refused = tray.without(1, &["nobody"]);
    assert_eq!(refused.unwrap_err(), "This plugin works on no files.");
    drop(tray);
    svc.stop();
}

/// A worker that cannot load the model it brings is disabled, and its
/// row says why.
#[test]
fn a_worker_whose_model_does_not_load_is_disabled_and_says_why() {
    let setup = Setup::new("bad-model");
    setup.image("a.png", "first");
    worker_file(&setup.files, WORKER, "none", b"bad model");
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    let start = Instant::now();
    while tray.plugin().on {
        assert!(start.elapsed() < WAIT, "still enabled: {:?}", tray.plugin());
        std::thread::sleep(Duration::from_millis(50));
    }
    let plugin = tray.plugin();
    println!("{}", plugin.reason);
    assert!(!plugin.reason.is_empty() && plugin.activity.is_empty());
    assert_eq!(ocr(&tray.images()).1, 0);
    drop(tray);
    svc.stop();
}

fn is_picture(ending: &str) -> bool {
    ending == "png" || ending == "jpg"
}

#[test]
fn only_plain_images_inside_an_added_folder_are_opened() {
    let dir = test_dir("ai-runtime-hand");
    let photos = dir.join("photos");
    fs::create_dir_all(photos.join("sub")).unwrap();
    fs::write(photos.join("sub").join("a.PNG"), b"image").unwrap();
    fs::write(photos.join("notes.txt"), b"text").unwrap();
    fs::create_dir_all(photos.join("folder.jpg")).unwrap();
    fs::write(dir.join("outside.png"), b"outside").unwrap();
    let folders = vec![photos.display().to_string()];
    let open = |path: &Path| hand::open(&path.display().to_string(), &folders, &is_picture);

    let handed = open(&photos.join("sub").join("a.PNG")).unwrap();
    assert_eq!((handed.extension.as_str(), handed.size), ("png", 5));
    assert_eq!(
        open(&photos.join("notes.txt")).unwrap_err(),
        Refused::NotRead
    );
    assert_eq!(
        open(&dir.join("outside.png")).unwrap_err(),
        Refused::Outside
    );
    assert_eq!(
        open(&photos.join("sub").join("..").join("..").join("outside.png")).unwrap_err(),
        Refused::Outside
    );
    assert_eq!(
        open(&photos.join("folder.jpg")).unwrap_err(),
        Refused::NotAFile
    );
    assert_eq!(open(&photos.join("gone.png")).unwrap_err(), Refused::Gone);

    // The size limit, on a file that takes no room on the disk.
    let large = photos.join("large.png");
    let file = fs::File::create(&large).unwrap();
    file.set_len(MAX_IMAGE_BYTES).unwrap();
    assert_eq!(open(&large).unwrap().size, MAX_IMAGE_BYTES);
    file.set_len(MAX_IMAGE_BYTES + 1).unwrap();
    assert_eq!(open(&large).unwrap_err(), Refused::TooLarge);
    drop(file);
    fs::remove_file(&large).unwrap();
}

/// Takes from every account the right to read a file or folder, or gives
/// it back.
fn close(path: &Path, closed: bool) {
    #[cfg(windows)]
    {
        let (what, whom) = match closed {
            true => ("/deny", "*S-1-1-0:(RD)"),
            false => ("/remove:d", "*S-1-1-0"),
        };
        let mut icacls = std::process::Command::new(r"C:\Windows\System32\icacls.exe");
        assert!(
            icacls
                .arg(path)
                .args([what, whom])
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if closed { 0o000 } else { 0o755 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
}

/// Marks a file as one that is only online, or as on the disk again.
#[cfg(windows)]
fn only_online(path: &Path, online: bool) {
    let mut attrib = std::process::Command::new(r"C:\Windows\System32\attrib.exe");
    let mark = if online { "+O" } else { "-O" };
    assert!(attrib.arg(mark).arg(path).status().unwrap().success());
}

#[test]
fn a_file_that_may_not_be_opened_says_so_whether_it_or_its_folder_is_closed() {
    let dir = test_dir("ai-runtime-closed");
    let sub = dir.join("photos").join("sub");
    fs::create_dir_all(&sub).unwrap();
    let file = sub.join("a.png");
    fs::write(&file, b"image").unwrap();
    let folders = vec![dir.join("photos").display().to_string()];
    let open = || hand::open(&file.display().to_string(), &folders, &is_picture);
    for closed in [&file, &sub] {
        close(closed, true);
        let got = open();
        close(closed, false);
        assert_eq!(got.unwrap_err(), Refused::NoAccess, "{}", closed.display());
        assert_eq!(open().unwrap().size, 5);
    }
}

#[cfg(windows)]
#[test]
fn a_file_that_is_only_online_is_not_opened() {
    let dir = test_dir("ai-runtime-online");
    let file = dir.join("a.png");
    fs::write(&file, b"image").unwrap();
    let path = file.display().to_string();
    let folders = vec![dir.display().to_string()];
    only_online(&file, true);
    let mut stages = 0;
    let got = hand::open_with(&path, &folders, &is_picture, &mut |_| stages += 1);
    assert_eq!((got.unwrap_err(), stages), (Refused::OnlineOnly, 0));
    let shown = hand::open_any_size(&path, &folders);
    assert_eq!(shown.unwrap_err(), Refused::OnlineOnly);
    assert!(!hand::on_disk(&path));
    only_online(&file, false);
    assert!(hand::on_disk(&path));
    assert_eq!(hand::open(&path, &folders, &is_picture).unwrap().size, 5);
}

/// A file no account may read has no access until "Retry"; one that is
/// only online is read by itself once it is on the disk. Neither failed.
#[test]
fn files_that_are_not_opened_are_counted_by_their_reason() {
    let setup = Setup::new("not-opened");
    setup.image("a.png", "text");
    let closed = PathBuf::from(setup.image("b.png", "text"));
    close(&closed, true);
    #[cfg(windows)]
    let online = PathBuf::from(setup.image("c.png", "text"));
    #[cfg(windows)]
    only_online(&online, true);
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    let apart = |images: &ImagesStatus| {
        let work = images.work.iter().find(|w| w.task == WorkKind::Ocr);
        work.map_or((0, 0), |w| (w.no_access, w.online_only))
    };
    #[cfg(windows)]
    {
        tray.wait("one online only", |i| {
            ocr(i) == (0, 1, 0, 0) && apart(i) == (1, 1)
        });
        let row = tray.plugin().activity;
        assert!(
            row.starts_with("Done: 1 files, 1 no access, 1 online only"),
            "{row}"
        );
        only_online(&online, false);
    }
    let read = 1 + u64::from(cfg!(windows));
    tray.wait("no access", |i| {
        ocr(i) == (0, read, 0, 0) && apart(i) == (1, 0)
    });
    close(&closed, false);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(apart(&tray.images()), (1, 0), "it waits for the user");
    tray.command(|id| TrayRequest::RetryWork { id }).unwrap();
    tray.done(read + 1);
    drop(tray);
    svc.stop();
}

/// While an image is opened, a folder on the way to it cannot be moved
/// away, so no link can take its place.
#[cfg(windows)]
#[test]
fn a_folder_on_the_way_cannot_be_moved_while_its_image_is_opened() {
    let dir = test_dir("ai-runtime-held");
    let photos = dir.join("photos");
    let sub = photos.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("a.png"), b"image").unwrap();
    let folders = vec![photos.display().to_string()];
    let path = sub.join("a.png").display().to_string();
    let mut moved = Vec::new();
    let handed = hand::open_with(&path, &folders, &is_picture, &mut |stage| {
        if stage == Stage::Checked {
            moved.push(fs::rename(&sub, photos.join("moved")).is_ok());
            moved.push(fs::rename(&photos, dir.join("moved")).is_ok());
        }
    });
    assert_eq!(moved, [false, false]);
    assert_eq!(handed.unwrap().size, 5);
    // Nothing stays held afterwards.
    fs::rename(&sub, photos.join("moved")).unwrap();
}

/// A folder swapped for a link while the image is opened, and swapped
/// back afterwards, gets nothing from outside handed over.
#[cfg(unix)]
#[test]
fn a_link_swapped_in_while_the_image_is_opened_is_refused() {
    use std::os::unix::fs::symlink;
    let dir = test_dir("ai-runtime-swap");
    let photos = dir.join("photos");
    let sub = photos.join("sub");
    let outside = dir.join("outside");
    let aside = dir.join("aside");
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(sub.join("a.png"), b"image").unwrap();
    fs::write(outside.join("a.png"), b"secret").unwrap();
    let folders = vec![photos.display().to_string()];
    let path = sub.join("a.png").display().to_string();
    let handed = hand::open_with(&path, &folders, &is_picture, &mut |stage| match stage {
        Stage::Checked => {
            fs::rename(&sub, &aside).unwrap();
            symlink(&outside, &sub).unwrap();
        }
        Stage::Opened => {
            fs::remove_file(&sub).unwrap();
            fs::rename(&aside, &sub).unwrap();
        }
    });
    assert_eq!(handed.unwrap_err(), Refused::Link);
    assert_eq!(hand::open(&path, &folders, &is_picture).unwrap().size, 5);
}

/// A link is not followed out of the folder, whether it is the image or a
/// folder on the way to it.
#[cfg(unix)]
#[test]
fn links_are_not_handed_over() {
    use std::os::unix::fs::symlink;
    let dir = test_dir("ai-runtime-links");
    let photos = dir.join("photos");
    let outside = dir.join("outside");
    fs::create_dir_all(&photos).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.png"), b"secret").unwrap();
    symlink(outside.join("secret.png"), photos.join("link.png")).unwrap();
    symlink(&outside, photos.join("away")).unwrap();
    let folders = vec![photos.display().to_string()];
    let open = |path: &Path| hand::open(&path.display().to_string(), &folders, &is_picture);
    assert_eq!(open(&photos.join("link.png")).unwrap_err(), Refused::Link);
    assert_eq!(
        open(&photos.join("away").join("secret.png")).unwrap_err(),
        Refused::Link
    );

    // The added folder itself, replaced by a link.
    let added = dir.join("added");
    symlink(&outside, &added).unwrap();
    let folders = vec![added.display().to_string()];
    assert_eq!(
        hand::open(
            &added.join("secret.png").display().to_string(),
            &folders,
            &is_picture
        )
        .unwrap_err(),
        Refused::Link
    );
}

/// Where the system account's run leaves its data folder for
/// [`a_key_sealed_by_the_system_does_not_open_for_another_account`].
fn sealed_leftover() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\CenterSearch\test\ai-runtime\restricted")
    } else {
        centersearch_tests::small().join("ai-runtime-restricted")
    }
}

/// With the rights a release gives a worker, and the computer's key
/// store: the worker reads the image it is handed and cannot open it by
/// its path; a link out of the folder is not handed over; after a restart
/// the sealed key is unsealed and work goes on.
#[test]
#[ignore = "test VMs only: Windows as the system account, Linux as root"]
fn restricted_worker_reads_only_what_it_is_handed() {
    let setup = Setup::in_dir(vm_dir("restricted"), "restricted");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&setup.photos, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let a = setup.image("a.png", "first");
    setup.image("b.png", &format!("closed:{a}"));
    let outside = setup.dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.png"), b"secret").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.join("secret.png"), setup.photos.join("link.png")).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(outside.join("secret.png"), setup.photos.join("link.png"))
        .unwrap();

    let (svc, log) = setup.start(Rights::Restricted);
    let mut tray = Tray::connect(&setup.channel);
    tray.begin(&setup);
    let images = tray.wait("both read", |i| ocr(i).0 == 0 && ocr(i).1 == 2);
    println!("after the first start: {images:?}");
    assert_eq!(ocr(&images).1, 2, "the link is not read");
    assert_eq!(images.protection, Protection::KeyFile);
    drop(tray);
    svc.stop();
    drop(log);

    setup.image("c.png", "third");
    let (svc, _log) = setup.start(Rights::Restricted);
    let mut tray = Tray::connect(&setup.channel);
    let images = tray.wait("the third read", |i| ocr(i).0 == 0 && ocr(i).1 == 3);
    assert!(!images.locked);
    // The plugin's file taken away: it goes, with its AppContainer
    // profile on Windows.
    fs::remove_file(setup.files.join(format!("{WORKER}.csplugin"))).unwrap();
    let start = Instant::now();
    while tray.images().on {
        assert!(start.elapsed() < WAIT, "the plugin is still there");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(tray);
    svc.stop();
}

/// The data folder the system account's run left, started by another
/// account: the sealed key does not open what was read. Passes at once
/// where no such folder is left (everywhere but in the test VMs).
#[test]
fn a_key_sealed_by_the_system_does_not_open_for_another_account() {
    let left = sealed_leftover().join("data");
    if !left.join("images.key").is_file() {
        return;
    }
    let setup = Setup::new("other-account");
    let copied = ["images.key", media_db::FILE]
        .iter()
        .all(|name| fs::copy(left.join(name), setup.folders.data.join(name)).is_ok());
    if !copied {
        // Not even readable by this account.
        return;
    }
    let (mut file, _) = SettingsFile::load(&setup.folders.settings_file());
    file.settings.plugins.insert(
        WORKER.into(),
        PluginConf {
            on: true,
            ..PluginConf::default()
        },
    );
    // The key file is there; the key store's half is another account's.
    if fs::copy(left.join("keys").join("images.key"), &setup.key_file).is_err() {
        return;
    }
    file.settings.images.protection = "key-file".into();
    file.settings.images.key_file = setup.key_file();
    file.save().unwrap();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    let images = tray.wait("locked", |i| i.locked && !i.notices.is_empty());
    println!("{:?}", images.notices);
    std::thread::sleep(Duration::from_secs(1));
    assert!(tray.images().locked);
    drop(tray);
    svc.stop();
}

/// Makes what the on-screen checks in the Windows VM use, and prints
/// where: a folder of 20 images.
#[test]
#[ignore = "makes the files of the on-screen checks"]
fn screen_files() {
    let dir = vm_dir("screen");
    let photos = dir.join("photos");
    fs::create_dir_all(&photos).unwrap();
    for n in 0..20 {
        fs::write(
            photos.join(format!("image {n:02}.png")),
            format!("text of image {n}"),
        )
        .unwrap();
    }
    println!("images: {}", photos.display());
}

/// One more image in the folder of the on-screen checks in the Windows VM.
#[cfg(windows)]
#[test]
#[ignore = "adds an image to the files of the on-screen checks"]
fn screen_one_more() {
    let photos = Path::new(r"C:\CenterSearch\test\ai-runtime\screen\photos");
    assert!(photos.is_dir(), "run screen_files first");
    fs::write(photos.join("image 20.png"), "text of image 20").unwrap();
}
