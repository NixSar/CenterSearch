//! The service: drives, searches over the tray channel, the peer check,
//! settings, and the index kept across restarts.
//!
//! Each test runs the service inside the test program, with its own data
//! folder and channel name, and made-up drives that are test folders.
//! The test program plays the tray app. Nothing is installed.

#![cfg(any(windows, target_os = "linux"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use centersearch_tests::test_dir;
use channel::Framed;
use core_protocol::handshake::{Hello, HelloReply, PROTOCOL_VERSION, Refusal, Role};
use core_protocol::message::{
    Filter, Notice, Query, Results, RowRange, ServiceReply, Sort, SortKey, SourceKind,
    SourceState as DriveState, SourceStatus as DriveStatus, Status, Timestamp, TrayRequest,
};
use fs_generic::{DriveId, DriveInfo, DriveSource};
use fs_network::Problem;
use index_store::{VolumeId, VolumeState};
use service::settings::Source;
use service::{Config, Folders, Log, Service, Settings, SettingsFile, Timing};

const WAIT: Duration = Duration::from_secs(20);

/// Drives the test adds and takes away while the service runs.
#[derive(Clone, Default)]
struct FakeDrives(Arc<Mutex<Vec<DriveInfo>>>);

impl FakeDrives {
    fn set(&self, list: Vec<DriveInfo>) {
        *self.0.lock().unwrap() = list;
    }
}

impl DriveSource for FakeDrives {
    fn drives(&mut self) -> Vec<DriveInfo> {
        self.0.lock().unwrap().clone()
    }
}

fn drive(root: &Path, serial: u64) -> DriveInfo {
    DriveInfo {
        root: root.to_path_buf(),
        id: DriveId {
            serial,
            size: 1 << 30,
        },
        file_system: "exFAT".into(),
        removable: true,
    }
}

type Answer = Box<dyn Fn(&str) -> Result<(), Problem> + Send>;

/// The network as the test says: whether the folder at a path opens. Every
/// folder does until told otherwise.
#[derive(Default)]
struct FakeNetwork(Mutex<Option<Answer>>);

impl FakeNetwork {
    fn answers(&self, answer: impl Fn(&str) -> Result<(), Problem> + Send + 'static) {
        *self.0.lock().unwrap() = Some(Box::new(answer));
    }
}

impl service::Network for FakeNetwork {
    fn open(
        &self,
        folder: &fs_network::Folder,
        _owner: &str,
        _sign_in: Option<&fs_network::SignIn>,
        _again: bool,
        _given_up: &AtomicBool,
    ) -> Result<bool, Problem> {
        let answer = self.0.lock().unwrap();
        let done = answer.as_ref().map_or(Ok(()), |a| a(&folder.path));
        done.map(|()| false)
    }

    fn close_others(&self, _keep: &[String]) {}
}

/// A made-up fixed drive (an internal disk).
fn fixed(root: &Path, serial: u64) -> DriveInfo {
    DriveInfo {
        removable: false,
        file_system: "NTFS".into(),
        ..drive(root, serial)
    }
}

/// The settings key of a made-up drive.
fn key(serial: u64) -> String {
    format!("{serial}-{}", 1u64 << 30)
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

fn me() -> String {
    channel::current_user().unwrap()
}

fn pipe(name: &str) -> String {
    if cfg!(windows) {
        return format!(r"\\.\pipe\CenterSearch-test-{name}-{}", std::process::id());
    }
    // Short: a socket's path has little room.
    let socket = format!("cs-{name}-{}.sock", std::process::id());
    std::env::temp_dir().join(socket).display().to_string()
}

fn write_settings(folders: &Folders, s: &Settings) {
    fs::create_dir_all(&folders.settings).unwrap();
    // A file the service reads like its own.
    let (mut file, _) = SettingsFile::load(&folders.settings_file());
    file.settings = s.clone();
    file.save().unwrap();
}

struct Setup {
    dir: PathBuf,
    folders: Folders,
    channel: String,
    drives: FakeDrives,
    network: Arc<FakeNetwork>,
}

impl Setup {
    /// A data folder. Nothing is a source.
    fn new(name: &str) -> Self {
        Self::with_drives(name, &[])
    }

    /// As [`Setup::new`], with the made-up drives of these serial numbers
    /// already chosen as whole-drive sources (volumes 1, 2, ...).
    fn with_drives(name: &str, serials: &[u64]) -> Self {
        let dir = test_dir(&format!("service-{name}"));
        let folders = Folders::under(&dir.join("data"));
        write_settings(
            &folders,
            &Settings {
                sources: serials
                    .iter()
                    .zip(1..)
                    .map(|(s, v)| Source {
                        volume: v,
                        drive: key(*s),
                        ..Source::default()
                    })
                    .collect(),
                ..Settings::default()
            },
        );
        Self {
            dir,
            folders,
            channel: pipe(name),
            drives: FakeDrives::default(),
            network: Arc::default(),
        }
    }

    fn config(&self, tray_program: PathBuf) -> Config {
        Config {
            folders: self.folders.clone(),
            secure_folders: false,
            channel: self.channel.clone(),
            tray_program,
            drives: Box::new(self.drives.clone()),
            network: self.network.clone(),
            access: None,
            log: Log::to_folder(self.folders.logs.as_ref().unwrap()),
            timing: timing(),
            on_stop_request: None,
            plugins: service::PluginConfig::default(),
            peers: service::PeerConfig::default(),
        }
    }

    fn start(&self) -> Service {
        Service::start(self.config(channel::current_program().unwrap())).unwrap()
    }

    /// A folder standing in for a drive, with a few files.
    fn drive_folder(&self, name: &str) -> PathBuf {
        let root = self.dir.join(name);
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("alpha.txt"), b"1").unwrap();
        fs::write(root.join("beta.pdf"), b"22").unwrap();
        fs::write(root.join("sub").join("gamma.txt"), vec![0u8; 5000]).unwrap();
        fs::write(root.join("sub").join("delta.jpg"), b"4444").unwrap();
        root
    }
}

/// The test program as the tray app.
struct Tray {
    link: Framed<ServiceReply>,
    next_id: u64,
}

fn connect_as(name: &str, hello: &Hello) -> Result<Tray, Option<Refusal>> {
    let conn = channel::connect(name).map_err(|_| None)?;
    let mut link: Framed<HelloReply> = Framed::new(conn);
    link.send(hello).map_err(|_| None)?;
    match link.wait(WAIT) {
        Ok(HelloReply::Accepted) => Ok(Tray {
            link: link.switch().unwrap(),
            next_id: 1,
        }),
        Ok(HelloReply::Refused(r)) => Err(Some(r)),
        Err(_) => Err(None),
    }
}

impl Tray {
    fn connect(name: &str) -> Self {
        connect_as(name, &Hello::new(Role::Tray, "tray app"))
            .unwrap_or_else(|e| panic!("refused: {e:?}"))
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn next(&mut self) -> ServiceReply {
        self.link.wait(WAIT).expect("an answer")
    }

    /// The next answer that is not a notice.
    fn answer(&mut self) -> ServiceReply {
        loop {
            match self.next() {
                ServiceReply::Notice(_) => {}
                r => return r,
            }
        }
    }

    fn query(&mut self, text: &str, filters: Vec<Filter>) -> Query {
        Query {
            id: self.id(),
            text: text.into(),
            filters,
            shortcuts: Vec::new(),
            sort: Sort {
                key: SortKey::Name,
                descending: false,
            },
            rows: RowRange { start: 0, end: 100 },
            include_offline: false,
        }
    }

    /// The names found with "Show files on disconnected drives" ticked.
    fn names_offline(&mut self, text: &str) -> Vec<String> {
        let q = Query {
            include_offline: true,
            ..self.query(text, vec![])
        };
        results_of(self.run(q))
            .rows
            .into_iter()
            .map(|r| r.name)
            .collect()
    }

    /// Everything answered to one search, up to its AllDone.
    fn run(&mut self, q: Query) -> Vec<ServiceReply> {
        let id = q.id;
        self.link.send(&TrayRequest::Query(q)).unwrap();
        self.collect(id)
    }

    fn collect(&mut self, id: u64) -> Vec<ServiceReply> {
        let mut out = Vec::new();
        loop {
            let r = self.answer();
            let end = matches!(r, ServiceReply::AllDone { query } if query == id)
                || matches!(&r, ServiceReply::QueryError { query, .. } if *query == id);
            out.push(r);
            if end {
                return out;
            }
        }
    }

    fn search(&mut self, text: &str, filters: Vec<Filter>) -> Results {
        let q = self.query(text, filters);
        results_of(self.run(q))
    }

    fn names(&mut self, text: &str, filters: Vec<Filter>) -> Vec<String> {
        self.search(text, filters)
            .rows
            .into_iter()
            .map(|r| r.name)
            .collect()
    }

    fn status(&mut self) -> Status {
        let id = self.id();
        self.link.send(&TrayRequest::Status { id }).unwrap();
        match self.answer() {
            ServiceReply::Status(s) if s.id == id => s,
            other => panic!("not a status: {other:?}"),
        }
    }

    /// Sends a request and returns `Ok` for Done, the message for Refused.
    fn command(&mut self, make: impl FnOnce(u64) -> TrayRequest) -> Result<(), String> {
        let id = self.id();
        self.link.send(&make(id)).unwrap();
        match self.answer() {
            ServiceReply::Done { id: d } if d == id => Ok(()),
            ServiceReply::Refused { id: d, message } if d == id => Err(message),
            other => panic!("unexpected answer: {other:?}"),
        }
    }

    fn drive(&mut self, volume: u32) -> Option<DriveStatus> {
        self.status()
            .sources
            .into_iter()
            .find(|d| d.volume == volume)
    }

    /// Waits until the drive's status passes `test`.
    fn wait_drive(
        &mut self,
        what: &str,
        test: impl Fn(Option<&DriveStatus>) -> bool,
    ) -> Option<DriveStatus> {
        self.wait_drive_within(WAIT, what, test)
    }

    fn wait_drive_within(
        &mut self,
        limit: Duration,
        what: &str,
        test: impl Fn(Option<&DriveStatus>) -> bool,
    ) -> Option<DriveStatus> {
        let start = Instant::now();
        loop {
            let s = self.status();
            let d = s.sources.into_iter().next();
            if test(d.as_ref()) {
                return d;
            }
            assert!(start.elapsed() < limit, "{what}: still {d:?}");
            thread::sleep(Duration::from_millis(50));
        }
    }
}

fn results_of(replies: Vec<ServiceReply>) -> Results {
    replies
        .into_iter()
        .find_map(|r| match r {
            ServiceReply::Results(r) => Some(r),
            _ => None,
        })
        .expect("results")
}

fn online_with(d: Option<&DriveStatus>, entries: u64) -> bool {
    d.is_some_and(|d| d.state == DriveState::Online && d.entries == entries)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// The drive folder holds 5 entries: alpha.txt, beta.pdf, sub, and in sub
/// gamma.txt and delta.jpg.
const ENTRIES: u64 = 5;

#[test]
fn searches_over_the_channel() {
    let s = Setup::with_drives("search", &[11]);
    let root = s.drive_folder("drive");
    s.drives.set(vec![drive(&root, 11)]);
    let _svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    // The tray checks the service too: here it runs as this user.
    assert_eq!(tray.link.connection().peer().unwrap().user, me());
    tray.wait_drive("first scan", |d| online_with(d, ENTRIES));

    assert_eq!(tray.names("txt", vec![]), ["alpha.txt", "gamma.txt"]);
    let r = tray.search("", vec![]);
    assert_eq!(r.total, ENTRIES);
    let gamma = tray.search("gamma", vec![]).rows.remove(0);
    assert_eq!(gamma.folder, root.join("sub").display().to_string());
    assert_eq!(gamma.size, 5000);
    assert!(!gamma.is_dir);

    // Filters from the tray.
    assert_eq!(
        tray.names("", vec![Filter::Extension("pdf".into())]),
        ["beta.pdf"]
    );
    assert_eq!(
        tray.names(
            "",
            vec![
                Filter::SizeAtLeast(3),
                Filter::SizeAtMost(4999),
                Filter::Extension("jpg".into())
            ]
        ),
        ["delta.jpg"]
    );
    assert_eq!(
        tray.search("", vec![Filter::Source(SourceKind::Network)])
            .total,
        0
    );
    assert_eq!(
        tray.search("", vec![Filter::Source(SourceKind::Local)])
            .total,
        ENTRIES
    );
    assert_eq!(
        tray.search("", vec![Filter::Category("cat".into())]).total,
        0
    );
    assert_eq!(tray.search("", vec![Filter::NoHidden]).total, ENTRIES);
    assert_eq!(
        tray.search("", vec![Filter::ModifiedUntil(Timestamp(now() - 86_400))])
            .total,
        0
    );
    assert_eq!(
        tray.search("", vec![Filter::ModifiedFrom(Timestamp(now() - 86_400))])
            .total,
        ENTRIES
    );

    // More rows of the last search.
    let mut q = tray.query("", vec![]);
    q.rows = RowRange { start: 0, end: 2 };
    let first = results_of(tray.run(q.clone()));
    assert_eq!((first.total, first.rows.len()), (ENTRIES, 2));
    tray.link
        .send(&TrayRequest::MoreRows {
            query: q.id,
            rows: RowRange { start: 2, end: 10 },
        })
        .unwrap();
    let more = results_of(tray.collect(q.id));
    assert_eq!((more.first_row, more.rows.len()), (2, 3));

    // A search term that cannot be read: the word, and why.
    let q = tray.query("size:lots", vec![]);
    match tray.run(q).pop().unwrap() {
        ServiceReply::QueryError { word, message, .. } => {
            assert!(word.contains("lots"), "{word}");
            assert!(!message.is_empty());
        }
        other => panic!("not a query error: {other:?}"),
    }

    // A newer search replaces an older one still waiting: the older is
    // closed without rows.
    let old = tray.query("alpha", vec![]);
    let new = tray.query("beta", vec![]);
    tray.link
        .send_many(&[
            TrayRequest::Query(old.clone()),
            TrayRequest::Query(new.clone()),
        ])
        .unwrap();
    let replies = tray.collect(old.id);
    assert_eq!(replies, [ServiceReply::AllDone { query: old.id }]);
    let r = results_of(tray.collect(new.id));
    assert_eq!(r.rows[0].name, "beta.pdf");

    // A cancelled search gets no answer at all.
    let gone = tray.query("alpha", vec![]);
    let next = tray.query("delta", vec![]);
    tray.link
        .send_many(&[
            TrayRequest::Query(gone.clone()),
            TrayRequest::Cancel { query: gone.id },
            TrayRequest::Query(next.clone()),
        ])
        .unwrap();
    let replies = tray.collect(next.id);
    assert!(
        replies
            .iter()
            .all(|r| !matches!(r, ServiceReply::AllDone { query } if *query == gone.id))
    );
    assert_eq!(results_of(replies).rows[0].name, "delta.jpg");

    // Changes on the drive show up.
    fs::write(root.join("epsilon.txt"), b"5").unwrap();
    let start = Instant::now();
    while tray.names("epsilon", vec![]).is_empty() {
        assert!(start.elapsed() < WAIT, "new file never showed");
        thread::sleep(Duration::from_millis(50));
    }

    // Several tray apps at once.
    let mut other = Tray::connect(&s.channel);
    assert_eq!(other.names("beta", vec![]), ["beta.pdf"]);
}

#[test]
fn the_log_names_drives_by_path_and_no_search_words() {
    let s = Setup::with_drives("log", &[12]);
    let root = s.drive_folder("drive");
    s.drives.set(vec![drive(&root, 12)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    tray.wait_drive("first scan", |d| online_with(d, ENTRIES));
    assert_eq!(tray.names("alpha", vec![]), ["alpha.txt"]);
    let q = tray.query("size:lots", vec![]);
    tray.run(q);
    let (volume, sub) = (1, root.join("sub"));
    tray.command(|id| TrayRequest::Rescan { id, volume })
        .unwrap();
    s.drives.set(vec![]);
    tray.wait_drive("offline", |d| {
        d.is_some_and(|d| matches!(d.state, DriveState::Offline { .. }))
    });
    tray.command(|id| TrayRequest::RemoveSource { id, volume })
        .unwrap();
    drop(tray);
    svc.stop();
    let log = read_log(&s);
    let root = root.display();
    for line in [
        format!("{root}: source there ("),
        format!("{root}: scanning again\n"),
        format!("{root}: not there any more\n"),
        format!("{root}: removed on request\n"),
    ] {
        assert!(log.contains(&line), "no {line:?} in:\n{log}");
    }
    assert!(!log.contains("volume 1"), "{log}");
    for word in ["alpha", "lots", &sub.display().to_string()] {
        assert!(!log.contains(word), "{word} in:\n{log}");
    }
}

fn read_log(s: &Setup) -> String {
    fs::read_to_string(s.folders.logs.as_ref().unwrap().join("service.log")).unwrap()
}

/// Every entry of the index, as rows sorted by path.
fn listing(index: &index_store::Index) -> Vec<index_store::Row> {
    let mut req = index_store::SearchRequest::text("");
    req.sort = index_store::SortKey::Path;
    req.end = 100_000;
    index.search(&req).rows
}

#[test]
fn wrong_program_or_version_refused() {
    let s = Setup::new("peer");
    let me_too = || Hello::new(Role::Tray, "tray app");

    // Another program than the tray app.
    let svc = Service::start(s.config(PathBuf::from(
        r"C:\Program Files\CenterSearch\centersearch-tray.exe",
    )))
    .unwrap();
    assert_eq!(
        connect_as(&s.channel, &me_too()).err(),
        Some(Some(Refusal::PeerNotAllowed))
    );
    // Another version.
    let mut h = me_too();
    h.protocol = PROTOCOL_VERSION + 1;
    assert!(matches!(
        connect_as(&s.channel, &h).err(),
        Some(Some(Refusal::ProtocolMismatch { .. }))
    ));
    // Another role.
    assert!(matches!(
        connect_as(&s.channel, &Hello::new(Role::Worker, "worker")).err(),
        Some(Some(Refusal::WrongRole { .. }))
    ));
    svc.stop();
}

/// With one drive offline and one online: a search finds the online one's
/// entries only, its total counting them alone; with the offline tick it
/// finds both, and its "more rows" keep the tick.
#[test]
fn offline_paths_are_left_out_unless_asked_for() {
    let s = Setup::new("offline-paths");
    let here = s.drive_folder("here");
    let gone = s.drive_folder("gone");
    let _svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    s.drives.set(vec![drive(&here, 41), drive(&gone, 42)]);
    thread::sleep(Duration::from_millis(400));
    for root in [&here, &gone] {
        let root = root.display().to_string();
        assert_eq!(
            tray.command(|id| TrayRequest::AddDrive {
                id,
                root: root.clone()
            }),
            Ok(())
        );
    }
    let wait = |tray: &mut Tray, what: &str, test: &dyn Fn(&[DriveStatus]) -> bool| {
        let start = Instant::now();
        loop {
            let sources = tray.status().sources;
            if test(&sources) {
                return;
            }
            assert!(start.elapsed() < WAIT, "{what}: still {sources:?}");
            thread::sleep(Duration::from_millis(50));
        }
    };
    wait(&mut tray, "both indexed", &|d| {
        d.len() == 2 && d.iter().all(|d| online_with(Some(d), ENTRIES))
    });
    let gone_text = gone.display().to_string();
    s.drives.set(vec![drive(&here, 41)]);
    wait(&mut tray, "one offline", &|d| {
        d.iter()
            .any(|d| d.root == gone_text && matches!(d.state, DriveState::Offline { .. }))
    });

    // Tick off: the online drive alone, in the rows and in the total.
    let r = tray.search("txt", vec![]);
    assert_eq!(r.total, 2);
    assert_eq!(r.rows.len(), 2);
    assert!(
        r.rows
            .iter()
            .all(|row| row.folder.starts_with(&here.display().to_string())),
        "{:?}",
        r.rows
    );

    // Tick on: both; "more rows" keep it.
    let mut q = tray.query("txt", vec![]);
    q.include_offline = true;
    q.rows = RowRange { start: 0, end: 1 };
    let first = results_of(tray.run(q.clone()));
    assert_eq!((first.total, first.rows.len()), (4, 1));
    tray.link
        .send(&TrayRequest::MoreRows {
            query: q.id,
            rows: RowRange { start: 1, end: 4 },
        })
        .unwrap();
    let more = results_of(tray.collect(q.id));
    assert_eq!((more.total, more.rows.len()), (4, 3));
    let mut all = first.rows;
    all.extend(more.rows);
    assert_eq!(
        all.iter()
            .filter(|row| row.folder.starts_with(&gone_text))
            .count(),
        2,
        "{all:?}"
    );
    // Each row says whether its drive is offline.
    assert!(
        all.iter()
            .all(|row| row.offline == row.folder.starts_with(&gone_text)),
        "{all:?}"
    );
}

#[test]
fn drives_leave_come_back_and_are_forgotten() {
    let s = Setup::new("drives");
    let root = s.drive_folder("drive");
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    assert!(tray.status().sources.is_empty());

    // A drive that arrives is not indexed until it is chosen.
    s.drives.set(vec![drive(&root, 21)]);
    thread::sleep(Duration::from_millis(400));
    assert!(tray.status().sources.is_empty());
    assert!(svc.index().volumes().is_empty());
    let root_text = root.display().to_string();
    assert_eq!(
        tray.command(|id| TrayRequest::AddDrive {
            id,
            root: root_text.clone()
        }),
        Ok(())
    );
    let d = tray
        .wait_drive("arrived", |d| online_with(d, ENTRIES))
        .unwrap();
    assert!(!d.folder && !d.by_switch);
    let v = d.volume;
    assert_eq!((d.kind.as_str(), d.forget_after_days), ("exFAT", Some(90)));
    assert_eq!((d.skipped, d.unwatched), (0, 0));
    assert_eq!(
        tray.command(|id| TrayRequest::Forget { id, volume: v })
            .map_err(|_| ()),
        Err(())
    );

    // Unplugged: offline, entries kept, found only with the offline tick.
    s.drives.set(vec![]);
    let d = tray
        .wait_drive("left", |d| {
            matches!(d.map(|d| d.state), Some(DriveState::Offline { .. }))
        })
        .unwrap();
    assert_eq!(d.entries, ENTRIES);
    let none = tray.search("gamma", vec![]);
    assert_eq!((none.total, none.rows.len()), (0, 0));
    assert_eq!(tray.names_offline("gamma"), ["gamma.txt"]);
    assert!(
        tray.command(|id| TrayRequest::Rescan { id, volume: v })
            .is_err()
    );

    // Back under another place: the same volume, the new place.
    let moved = s.dir.join("moved");
    // The stopped indexer may still hold the folder for a moment.
    let start = Instant::now();
    while let Err(e) = fs::rename(&root, &moved) {
        assert!(start.elapsed() < WAIT, "folder not moved: {e}");
        thread::sleep(Duration::from_millis(50));
    }
    s.drives.set(vec![drive(&moved, 21)]);
    let d = tray
        .wait_drive("back", |d| {
            online_with(d, ENTRIES) && d.is_some_and(|d| d.root == moved.display().to_string())
        })
        .unwrap();
    assert_eq!(d.volume, v);
    let gamma = tray.search("gamma", vec![]).rows.remove(0);
    assert_eq!(gamma.folder, moved.join("sub").display().to_string());

    // Scanned again on request.
    assert_eq!(
        tray.command(|id| TrayRequest::Rescan { id, volume: v }),
        Ok(())
    );
    tray.wait_drive("rescanned", |d| online_with(d, ENTRIES));
    assert!(
        tray.command(|id| TrayRequest::Rescan { id, volume: 999 })
            .is_err()
    );

    // Forget-after per drive, saved in the settings.
    assert!(
        tray.command(|id| TrayRequest::SetForgetAfter {
            id,
            volume: v,
            days: Some(0)
        })
        .is_err()
    );
    assert_eq!(
        tray.command(|id| TrayRequest::SetForgetAfter {
            id,
            volume: v,
            days: None
        }),
        Ok(())
    );
    assert_eq!(tray.drive(v).unwrap().forget_after_days, None);
    assert_eq!(
        tray.command(|id| TrayRequest::SetForgetAfter {
            id,
            volume: v,
            days: Some(10)
        }),
        Ok(())
    );
    assert_eq!(tray.drive(v).unwrap().forget_after_days, Some(10));
    let (file, _) = SettingsFile::load(&s.folders.settings_file());
    assert_eq!(
        file.settings
            .forget_after(Some(&format!("21-{}", 1u64 << 30))),
        Some(10)
    );

    // Unplugged and nearly due: a notice; kept: the time starts again.
    s.drives.set(vec![]);
    tray.wait_drive("left again", |d| {
        matches!(d.map(|d| d.state), Some(DriveState::Offline { .. }))
    });
    let vid = VolumeId(v);
    svc.index().set_state(
        vid,
        VolumeState::Offline {
            last_seen: now() - 9 * 86_400 - 3600,
        },
    );
    let start = Instant::now();
    loop {
        if let ServiceReply::Notice(Notice::DriveForgetSoon { volume, days, .. }) = tray.next() {
            assert_eq!((volume, days), (v, 1));
            break;
        }
        assert!(start.elapsed() < WAIT, "no notice");
    }
    // A tray app connecting later is told too.
    let mut later = Tray::connect(&s.channel);
    assert!(
        matches!(later.next(), ServiceReply::Notice(Notice::DriveForgetSoon { volume, .. }) if volume == v)
    );
    assert_eq!(
        tray.command(|id| TrayRequest::KeepDrive { id, volume: v }),
        Ok(())
    );
    match tray.drive(v).unwrap().state {
        DriveState::Offline { last_seen } => assert!(last_seen.0 >= now() - 60),
        other => panic!("{other:?}"),
    }

    // Past its time: forgotten, with its settings. It is no longer a
    // source.
    svc.index().set_state(
        vid,
        VolumeState::Offline {
            last_seen: now() - 11 * 86_400,
        },
    );
    tray.wait_drive("forgotten", |d| d.is_none());
    assert_eq!(tray.search("", vec![]).total, 0);
    let (file, _) = SettingsFile::load(&s.folders.settings_file());
    assert!(file.settings.drives.is_empty());
    assert!(file.settings.sources.is_empty());
    assert!(
        tray.command(|id| TrayRequest::Forget { id, volume: v })
            .is_err()
    );

    // Plugged in again: not indexed, until it is chosen again.
    s.drives.set(vec![drive(&moved, 21)]);
    thread::sleep(Duration::from_millis(400));
    assert!(tray.status().sources.is_empty());
    let moved_text = moved.display().to_string();
    assert_eq!(
        tray.command(|id| TrayRequest::AddDrive {
            id,
            root: moved_text.clone()
        }),
        Ok(())
    );
    let d = tray
        .wait_drive("new again", |d| online_with(d, ENTRIES))
        .unwrap();
    assert_eq!(d.forget_after_days, Some(90));

    // Forgotten on request once unplugged.
    s.drives.set(vec![]);
    tray.wait_drive("left a third time", |d| {
        matches!(d.map(|d| d.state), Some(DriveState::Offline { .. }))
    });
    assert_eq!(
        tray.command(|id| TrayRequest::Forget {
            id,
            volume: d.volume
        }),
        Ok(())
    );
    assert!(tray.status().sources.is_empty());
}

#[test]
fn index_and_settings_kept_across_restarts() {
    let s = Setup::with_drives("restart", &[31]);
    let root = s.drive_folder("drive");
    s.drives.set(vec![drive(&root, 31)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    tray.wait_drive("first scan", |d| online_with(d, ENTRIES));
    let status = tray.status();
    assert_eq!(status.index_folder, s.folders.data.display().to_string());
    assert!(!status.administrator_rights);
    assert_eq!(
        status.logs_folder,
        s.folders.logs.as_ref().unwrap().display().to_string()
    );
    // Saved while running, once something changed.
    let start = Instant::now();
    while !s.folders.index_file().exists() {
        assert!(start.elapsed() < WAIT, "never saved while running");
        thread::sleep(Duration::from_millis(50));
    }
    let saved = fs::metadata(s.folders.index_file()).unwrap().len();
    assert!(saved > 0 && tray.status().index_bytes > 0);
    drop(tray);
    let before = listing(svc.index());
    svc.stop();

    // Saved at stop; loads back equal, entry by entry.
    let saved = index_store::Index::load(&s.folders.index_file()).unwrap();
    assert_eq!(before.len() as u64, ENTRIES);
    assert_eq!(listing(&saved), before);

    // Started again without the drive: offline, kept, found only with the
    // offline tick.
    s.drives.set(vec![]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    let d = tray.status().sources.remove(0);
    assert!(matches!(d.state, DriveState::Offline { .. }));
    assert_eq!(d.entries, ENTRIES);
    assert!(tray.names("gamma", vec![]).is_empty());
    assert_eq!(tray.names_offline("gamma"), ["gamma.txt"]);

    // Excluded while the drive is away: the folder and what it holds (sub,
    // gamma.txt, delta.jpg) are gone at once.
    let sub = root.join("sub").display().to_string();
    assert_eq!(exclude(&mut tray, d.volume, &[&sub]), Ok(()));
    let d = tray.drive(d.volume).unwrap();
    assert_eq!((d.entries, d.excluded), (ENTRIES - 3, vec!["sub".into()]));
    assert!(tray.names_offline("gamma").is_empty());

    // The drive back: they stay left out.
    s.drives.set(vec![drive(&root, 31)]);
    tray.wait_drive("excluded", |d| online_with(d, ENTRIES - 3));
    assert!(tray.names("gamma", vec![]).is_empty());
    drop(tray);
    svc.stop();

    // A damaged index is set aside; the service starts empty. The source
    // stays a source, with nothing indexed until its drive is back.
    fs::write(s.folders.index_file(), b"not an index").unwrap();
    s.drives.set(vec![]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    let sources = tray.status().sources;
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].entries, 0);
    assert_eq!(tray.search("", vec![]).total, 0);
    assert!(s.folders.data.join("index.csx.bad").exists());
    drop(tray);
    svc.stop();

    // A damaged settings file is left as it is.
    let text = "users = 5\n";
    fs::write(s.folders.settings_file(), text).unwrap();
    let svc = s.start();
    thread::sleep(Duration::from_millis(400));
    svc.stop();
    assert_eq!(fs::read_to_string(s.folders.settings_file()).unwrap(), text);
    let log = read_log(&s);
    assert!(
        log.contains("settings file not read (not valid at line 1)"),
        "{log}"
    );
    // Values from the settings never reach the log.
    let secret = "users = ['Not-A-Sid-Holiday-Photos']\nexcluded = 'C:\\Private\\Holiday'\n";
    fs::write(s.folders.settings_file(), secret).unwrap();
    s.start().stop();
    let log = read_log(&s);
    assert!(log.contains("not valid at line 2"), "{log}");
    assert!(!log.contains("Holiday"), "{log}");
}

/// "Excluded folders" of a location.
fn exclude(tray: &mut Tray, volume: u32, folders: &[&str]) -> Result<(), String> {
    let folders = folders.iter().map(|f| (*f).to_owned()).collect();
    tray.command(|id| TrayRequest::SetExcluded {
        id,
        volume,
        folders,
    })
}

/// An excluded folder leaves the index at once and is read again when it is
/// not excluded any more; the other locations are not read for it.
#[test]
fn excluded_folders_leave_the_index_and_come_back() {
    let s = Setup::with_drives("excluded", &[211, 212]);
    let (a, b) = (s.drive_folder("a"), s.drive_folder("b"));
    s.drives.set(vec![drive(&a, 211), drive(&b, 212)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    let list = wait_all_online(&mut tray, &[ENTRIES, ENTRIES]);
    let (one, two) = (list[0].volume, list[1].volume);
    let other = svc.scan_counts()[&two];

    assert_eq!(exclude(&mut tray, one, &["sub"]), Ok(()));
    assert_eq!(tray.names("gamma", vec![]), ["gamma.txt"], "the other's");
    let status = tray.status();
    assert_eq!(status.sources[0].excluded, ["sub"]);
    assert!(status.sources[1].excluded.is_empty());
    wait_all_online(&mut tray, &[ENTRIES - 3, ENTRIES]);
    // A file made in it later stays out too.
    fs::write(a.join("sub").join("later.txt"), b"1").unwrap();
    fs::write(a.join("seen.txt"), b"1").unwrap();
    wait_all_online(&mut tray, &[ENTRIES - 2, ENTRIES]);
    assert!(tray.names("later", vec![]).is_empty());

    // Outside the location: refused, and all stays as it was.
    let outside = b.join("sub").display().to_string();
    let refused = exclude(&mut tray, one, &["sub", &outside]).unwrap_err();
    assert_eq!(
        refused,
        format!(
            "These folders are not inside {}: {outside}. Choose folders inside it.",
            a.display()
        )
    );
    assert_eq!(tray.status().sources[0].excluded, ["sub"]);

    assert_eq!(exclude(&mut tray, one, &[]), Ok(()));
    wait_all_online(&mut tray, &[ENTRIES + 2, ENTRIES]);
    assert_eq!(tray.names("later", vec![]), ["later.txt"]);
    assert_eq!(
        svc.scan_counts()[&two],
        other,
        "the other location is not read"
    );
    drop(tray);
    svc.stop();
}

/// The index on the disk loses an excluded folder right away, not with the
/// next regular saving: a drive that is away is not read again after a power
/// cut.
#[test]
fn excluded_folders_leave_the_saved_index_at_once() {
    let s = Setup::with_drives("excluded-saved", &[213]);
    let root = s.drive_folder("drive");
    s.drives.set(vec![drive(&root, 213)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    tray.wait_drive("first scan", |d| online_with(d, ENTRIES));
    drop(tray);
    svc.stop();

    s.drives.set(vec![]);
    let mut config = s.config(channel::current_program().unwrap());
    config.timing.save_every = Duration::from_secs(3600);
    let svc = Service::start(config).unwrap();
    let mut tray = Tray::connect(&s.channel);
    let saved = || {
        let index = index_store::Index::load(&s.folders.index_file()).ok()?;
        Some(index.len() as u64)
    };
    assert_eq!(saved(), Some(ENTRIES));
    assert_eq!(exclude(&mut tray, 1, &["sub"]), Ok(()));
    let start = Instant::now();
    while saved() != Some(ENTRIES - 3) {
        assert!(start.elapsed() < Duration::from_secs(5), "not saved");
        thread::sleep(Duration::from_millis(50));
    }
    drop(tray);
    svc.stop();
}

/// A location of its own inside a drive keeps what the drive excluded in it
/// when the drive is removed.
#[test]
fn excluded_folders_of_a_removed_drive_stay_excluded() {
    let s = Setup::with_drives("excluded-removed", &[214]);
    let root = s.drive_folder("drive");
    // On the ignore list, so it can be a location beside its drive. Linux
    // has no such folder on a made-up drive: there it is one from the start.
    let own = root.join("node_modules");
    if cfg!(not(windows)) {
        let (mut file, _) = SettingsFile::load(&s.folders.settings_file());
        file.settings.sources.push(Source {
            volume: 2,
            drive: key(214),
            below: "node_modules".into(),
            place: own.display().to_string(),
            ..Source::default()
        });
        file.save().unwrap();
    }
    fs::create_dir_all(own.join("x")).unwrap();
    fs::write(own.join("x").join("hidden.txt"), b"1").unwrap();
    fs::write(own.join("shown.txt"), b"1").unwrap();
    s.drives.set(vec![drive(&root, 214)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    tray.wait_drive("first scan", |d| {
        d.is_some_and(|d| d.state == DriveState::Online && d.entries >= ENTRIES)
    });
    let path = own.display().to_string();
    if cfg!(windows) {
        tray.command(|id| TrayRequest::AddFolder { id, path })
            .unwrap();
    }
    let start = Instant::now();
    while tray.names("hidden", vec![]).is_empty() {
        assert!(start.elapsed() < WAIT, "the folder is not read");
        thread::sleep(Duration::from_millis(50));
    }
    let x = Path::new("node_modules").join("x").display().to_string();
    assert_eq!(exclude(&mut tray, 1, &[&x]), Ok(()));
    assert!(tray.names("hidden", vec![]).is_empty());

    tray.command(|id| TrayRequest::RemoveSource { id, volume: 1 })
        .unwrap();
    let left = tray.status().sources;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].excluded, ["x"]);
    drop(tray);
    svc.stop();
}

/// The window is sent as many excluded folders as a location can have. The
/// others, taken over from other locations, stay when the list is changed.
#[test]
fn excluded_folders_over_the_limit_are_kept() {
    let s = Setup::with_drives("excluded-many", &[215]);
    let many: Vec<String> = (0..300).map(|n| format!("old{n}")).collect();
    let (mut file, _) = SettingsFile::load(&s.folders.settings_file());
    file.settings.sources[0].excluded = many.clone();
    file.save().unwrap();
    let root = s.drive_folder("drive");
    s.drives.set(vec![drive(&root, 215)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    let list = tray
        .wait_drive("first scan", |d| online_with(d, ENTRIES))
        .unwrap()
        .excluded;
    assert_eq!(list.len(), 256);
    let less: Vec<&str> = list.iter().skip(1).map(String::as_str).collect();
    assert_eq!(exclude(&mut tray, 1, &less), Ok(()));
    drop(tray);
    svc.stop();
    let (file, _) = SettingsFile::load(&s.folders.settings_file());
    let mut left = file.settings.sources[0].excluded.clone();
    let mut expected = many;
    expected.retain(|f| *f != list[0]);
    left.sort_unstable();
    expected.sort_unstable();
    assert_eq!(left, expected);
}

/// A tray app that sends but never reads cannot hold the service: its
/// connection is dropped after the write limit, and stopping does not
/// hang.
#[test]
fn a_tray_app_that_never_reads_is_dropped() {
    let s = Setup::with_drives("noread", &[51]);
    let root = s.drive_folder("drive");
    s.drives.set(vec![drive(&root, 51)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    tray.wait_drive("first scan", |d| online_with(d, ENTRIES));
    let flood = thread::spawn(move || {
        let q = tray.query("", vec![]);
        // Answers pile up unread until the pipe is full; then the service
        // stops reading and these writes stop too, until it drops us.
        for i in 0..1_000_000u64 {
            let mut q = q.clone();
            q.id = i;
            if tray.link.send(&TrayRequest::Query(q)).is_err() {
                return i;
            }
        }
        u64::MAX
    });
    thread::sleep(Duration::from_millis(500));
    // Others are still served meanwhile.
    let mut other = Tray::connect(&s.channel);
    assert_eq!(other.names("beta", vec![]), ["beta.pdf"]);
    drop(other);
    let start = Instant::now();
    svc.stop();
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "stop took {:?}",
        start.elapsed()
    );
    assert_ne!(
        flood.join().unwrap(),
        u64::MAX,
        "the flood was never cut off"
    );
}

/// One answer much larger than a pipe's buffer arrives whole and in order.
#[test]
fn a_large_answer_arrives_whole() {
    // The protocol's most rows in one answer (MAX_ROWS).
    const FILES: usize = 1000;
    let s = Setup::with_drives("large", &[53]);
    let root = s.dir.join("drive");
    let folder = root.join("f".repeat(90));
    fs::create_dir_all(&folder).unwrap();
    for i in 0..FILES {
        fs::write(folder.join(format!("{i:05}-{}.txt", "n".repeat(100))), b"").unwrap();
    }
    s.drives.set(vec![drive(&root, 53)]);
    let _svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    tray.wait_drive("first scan", |d| online_with(d, FILES as u64 + 1));
    let mut q = tray.query(".txt", vec![]);
    q.rows = RowRange {
        start: 0,
        end: FILES as u32,
    };
    let r = results_of(tray.run(q));
    assert_eq!(r.total, FILES as u64);
    assert_eq!(r.rows.len(), FILES);
    let bytes: usize = r
        .rows
        .iter()
        .map(|row| row.name.len() + row.folder.len())
        .sum();
    assert!(bytes > 150_000, "only {bytes} bytes");
    for (i, row) in r.rows.iter().enumerate() {
        assert!(
            row.name.starts_with(&format!("{i:05}-")),
            "row {i}: {}",
            row.name
        );
    }
    // The connection is still in step afterwards.
    assert_eq!(tray.names("00007-", vec![]).len(), 1);
}

/// Stopping does not wait for the write limit: a write stuck on a tray app
/// that never reads gives up as soon as the service stops.
#[test]
fn a_stuck_write_does_not_hold_stop() {
    let s = Setup::with_drives("stuckstop", &[52]);
    let root = s.drive_folder("drive");
    s.drives.set(vec![drive(&root, 52)]);
    let mut config = s.config(channel::current_program().unwrap());
    config.timing.write_limit = Duration::from_secs(300);
    let svc = Service::start(config).unwrap();
    let mut tray = Tray::connect(&s.channel);
    tray.wait_drive("first scan", |d| online_with(d, ENTRIES));
    let flood = thread::spawn(move || {
        let q = tray.query("", vec![]);
        for i in 0..1_000_000u64 {
            let mut q = q.clone();
            q.id = i;
            if tray.link.send(&TrayRequest::Query(q)).is_err() {
                return i;
            }
        }
        u64::MAX
    });
    // Long enough for the pipe to fill and the service's write to wait.
    thread::sleep(Duration::from_secs(2));
    let start = Instant::now();
    svc.stop();
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "stop took {:?}",
        start.elapsed()
    );
    assert_ne!(
        flood.join().unwrap(),
        u64::MAX,
        "the flood was never cut off"
    );
}

/// Stopping right after the start, while the first scan runs (as at a
/// restart soon after install or start-up), is as quick as any other stop.
#[test]
fn a_stop_during_the_first_scan_is_quick() {
    let s = Setup::with_drives("scanstop", &[53]);
    let root = s.drive_folder("drive");
    s.drives.set(vec![drive(&root, 53)]);
    let svc = Service::start(s.config(channel::current_program().unwrap())).unwrap();
    let start = Instant::now();
    svc.stop();
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "stop took {:?}",
        start.elapsed()
    );
}

/// Connections that never say hello, or send what is not a message, are
/// closed; the service goes on serving.
#[test]
fn silent_and_garbled_connections_are_closed() {
    let s = Setup::new("garbled");
    let _svc = s.start();

    let closed_within = |mut conn: channel::Connection, limit: Duration| {
        let start = Instant::now();
        let mut buf = [0u8; 256];
        loop {
            match conn.read_ready(&mut buf) {
                Ok(channel::Readout::Closed) | Err(_) => return true,
                _ if start.elapsed() > limit => return false,
                _ => thread::sleep(Duration::from_millis(20)),
            }
        }
    };

    // Says nothing: closed after the hello wait (5 s).
    let silent = channel::connect(&s.channel).unwrap();
    // A frame claiming 4 GB.
    let mut garbled = channel::connect(&s.channel).unwrap();
    garbled
        .write_all(&[0xff, 0xff, 0xff, 0xff, 1, 2, 3])
        .unwrap();
    // A good hello, then a frame that does not decode.
    let mut late = channel::connect(&s.channel).unwrap();
    let hello = core_protocol::frame::encode(&Hello::new(Role::Tray, "tray app")).unwrap();
    late.write_all(&hello).unwrap();
    late.write_all(&[3, 0, 0, 0, 0xee, 0xee, 0xee]).unwrap();

    assert!(closed_within(garbled, Duration::from_secs(5)));
    assert!(closed_within(late, Duration::from_secs(5)));
    assert!(closed_within(silent, Duration::from_secs(10)));
    assert!(Tray::connect(&s.channel).status().sources.is_empty());
}

/// An indexer that stops because its drive's folder went away is started
/// again once the folder is back.
#[test]
fn indexer_restarts_when_the_folder_returns() {
    let s = Setup::with_drives("restart-indexer", &[61]);
    let root = s.drive_folder("drive");
    s.drives.set(vec![drive(&root, 61)]);
    let _svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    tray.wait_drive("first scan", |d| online_with(d, ENTRIES));
    let start = Instant::now();
    while let Err(e) = fs::remove_dir_all(&root) {
        assert!(start.elapsed() < WAIT, "folder not removed: {e}");
        thread::sleep(Duration::from_millis(50));
    }
    thread::sleep(Duration::from_millis(500));
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("zeta.txt"), b"z").unwrap();
    tray.wait_drive("back", |d| online_with(d, 1));
    assert_eq!(tray.names("", vec![]), ["zeta.txt"]);
}

/// The scan counts tests read: a new file is listed without a scan, and a
/// rescan asked for shows as a second indexer.
/// The access service in this program, until it is dropped.
#[cfg(target_os = "linux")]
struct AccessService {
    name: String,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<std::io::Result<()>>>,
}

#[cfg(target_os = "linux")]
impl AccessService {
    fn start(name: &str) -> Self {
        let listener = channel::Listener::bind(name, channel::Callers::OwnAccount).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let key = access::key::new_key().unwrap();
        let server = access::server::Server {
            system: PathBuf::from("/"),
            allows: Box::new(|user| user == me()),
            vault: Box::new(access::key::OwnKey::new(&*key).unwrap()),
            start: Box::new(|_| Err(std::io::ErrorKind::Unsupported.into())),
            plugin: Box::new(|_, _, _| Ok(None)),
            stop: stop.clone(),
        };
        Self {
            name: name.to_owned(),
            stop,
            thread: Some(thread::spawn(move || server.run(&listener))),
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for AccessService {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        channel::Listener::wake(&self.name);
        self.thread.take().unwrap().join().unwrap().unwrap();
    }
}

/// With administrator rights the names come from the access service, also
/// after it was away.
#[cfg(target_os = "linux")]
#[test]
fn names_come_from_the_access_service() {
    let s = Setup::with_drives("through-access", &[1]);
    let root = s.drive_folder("drive");
    s.drives.set(vec![drive(&root, 1)]);
    let name = pipe("access-service");
    let start = || {
        let mut config = s.config(channel::current_program().unwrap());
        config.access = Some(Arc::new(service::Access::new(&name, me())));
        Service::start(config).unwrap()
    };
    // Without the access service nothing is read some other way.
    let svc = start();
    thread::sleep(Duration::from_millis(500));
    assert_eq!(svc.index().len(), 0);
    let access = AccessService::start(&name);
    let mut tray = Tray::connect(&s.channel);
    tray.wait_drive("first scan", |d| online_with(d, ENTRIES));
    fs::write(root.join("sub").join("epsilon.txt"), b"1").unwrap();
    tray.wait_drive("a new file", |d| online_with(d, ENTRIES + 1));
    drop(access);
    fs::write(root.join("zeta.txt"), b"1").unwrap();
    let _access = AccessService::start(&name);
    tray.wait_drive("back", |d| online_with(d, ENTRIES + 2));
    svc.stop();
}

#[test]
fn scan_counts_tell_a_followed_change_from_a_scan() {
    let s = Setup::with_drives("scan-counts", &[62]);
    let root = s.drive_folder("drive");
    s.drives.set(vec![drive(&root, 62)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    tray.wait_drive("first scan", |d| online_with(d, ENTRIES));
    assert_eq!(svc.scan_counts().get(&1), Some(&(1, 1)));

    fs::write(root.join("new.txt"), b"n").unwrap();
    tray.wait_drive("the new file", |d| online_with(d, ENTRIES + 1));
    assert_eq!(svc.scan_counts().get(&1), Some(&(1, 1)));

    assert_eq!(
        tray.command(|id| TrayRequest::Rescan { id, volume: 1 }),
        Ok(())
    );
    let start = Instant::now();
    while svc.scan_counts().get(&1) != Some(&(1, 2)) {
        assert!(start.elapsed() < WAIT, "{:?}", svc.scan_counts());
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_second_service_on_the_same_channel_is_refused() {
    let s = Setup::new("twice");
    let _first = s.start();
    let other = Setup::new("twice-b");
    let mut config = other.config(channel::current_program().unwrap());
    config.channel = s.channel.clone();
    let there = |dir: &Path| {
        let mut files: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        files.sort();
        files
    };
    let before = there(&other.folders.data);
    assert!(Service::start(config).is_err());
    assert_eq!(
        there(&other.folders.data),
        before,
        "it changes nothing before"
    );
}

/// A search answered over the channel within 50 ms
/// at 1 million entries. Uses the 1-million-entry tree the fs-generic
/// measurement made on the HDD test folder.
#[test]
#[ignore = "measurement; needs the fs-generic 1M tree"]
fn measure_search_over_channel_1m() {
    let tree = centersearch_tests::large().join("fsg-1m");
    assert!(
        tree.join("complete").exists(),
        "run the fs-generic 1M measurement first"
    );
    let s = Setup::with_drives("measure", &[41]);
    s.drives.set(vec![drive(&tree.join("drive"), 41)]);
    let _svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    let start = Instant::now();
    let d = tray.wait_drive_within(Duration::from_secs(1200), "1M scan", |d| {
        d.is_some_and(|d| d.state == DriveState::Online && d.entries > 0)
    });
    println!(
        "scan: {:?}, {} entries",
        start.elapsed(),
        d.unwrap().entries
    );
    for text in [
        "file",
        "file_00042",
        "zzz",
        "fi le",
        "ext:txt",
        "",
        "folder_0999",
    ] {
        let mut times = Vec::new();
        for _ in 0..5 {
            let t = Instant::now();
            let r = tray.search(text, vec![]);
            times.push(t.elapsed());
            assert!(r.rows.len() <= 100);
        }
        times.sort();
        println!("{text:>14}: median {:?}, worst {:?}", times[2], times[4]);
    }
}

/// The sources' volumes, in the order the status lists them.
fn volumes(tray: &mut Tray) -> Vec<u32> {
    tray.status().sources.iter().map(|d| d.volume).collect()
}

/// Waits until every source is online with the given entries each.
fn wait_all_online(tray: &mut Tray, entries: &[u64]) -> Vec<DriveStatus> {
    let start = Instant::now();
    loop {
        let list = tray.status().sources;
        let got: Vec<u64> = list
            .iter()
            .map(|d| {
                if d.state == DriveState::Online {
                    d.entries
                } else {
                    u64::MAX
                }
            })
            .collect();
        if got == entries {
            return list;
        }
        assert!(start.elapsed() < WAIT, "still {list:?}");
        thread::sleep(Duration::from_millis(50));
    }
}

/// Nothing is read or indexed until the user chooses it: drives that are
/// there, fixed or removable, stay out of the index.
#[test]
fn nothing_is_indexed_until_chosen() {
    let s = Setup::new("nothing");
    let a = s.drive_folder("fixed");
    let b = s.drive_folder("usb");
    s.drives.set(vec![fixed(&a, 81), drive(&b, 82)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    thread::sleep(Duration::from_millis(500));
    let status = tray.status();
    assert!(status.sources.is_empty());
    assert!(!status.first_start_answered);
    assert!(!status.fixed_drives && !status.add_new_fixed_drives);
    assert!(svc.index().volumes().is_empty());
    assert_eq!(tray.search("", vec![]).total, 0);
    // The fixed drive is remembered as seen, so it never counts as new.
    drop(tray);
    svc.stop();
    let (file, _) = SettingsFile::load(&s.folders.settings_file());
    assert_eq!(file.settings.known_fixed, [key(81)]);
}

/// "Index all hard drives and SSDs" and "Also index hard drives and SSDs I connect later", and the
/// first-start answer kept across a restart.
#[test]
fn fixed_drive_switches() {
    let s = Setup::new("switches");
    let a = s.drive_folder("a");
    let b = s.drive_folder("b");
    let usb = s.drive_folder("usb");
    s.drives
        .set(vec![fixed(&a, 91), fixed(&b, 92), drive(&usb, 93)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);

    // The first-start question answered "No": nothing indexed, answered.
    assert_eq!(
        tray.command(|id| TrayRequest::SetIndexing {
            id,
            fixed_drives: false,
            add_new_fixed_drives: false
        }),
        Ok(())
    );
    let status = tray.status();
    assert!(status.first_start_answered);
    assert!(status.sources.is_empty());

    // Turned on: both fixed drives, not the removable one.
    assert_eq!(
        tray.command(|id| TrayRequest::SetIndexing {
            id,
            fixed_drives: true,
            add_new_fixed_drives: false
        }),
        Ok(())
    );
    let list = wait_all_online(&mut tray, &[ENTRIES, ENTRIES]);
    assert!(list.iter().all(|d| d.by_switch && !d.folder));
    let roots: Vec<String> = list.iter().map(|d| d.root.clone()).collect();
    assert_eq!(roots, [a.display().to_string(), b.display().to_string()]);
    assert!(tray.status().fixed_drives);

    // A folder on the removable drive, by hand.
    let sub = usb.join("sub").display().to_string();
    assert_eq!(
        tray.command(|id| TrayRequest::AddFolder {
            id,
            path: sub.clone()
        }),
        Ok(())
    );
    wait_all_online(&mut tray, &[ENTRIES, ENTRIES, 2]);

    // Kept across a restart.
    drop(tray);
    svc.stop();
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    let status = tray.status();
    assert!(status.first_start_answered && status.fixed_drives);
    assert_eq!(status.sources.len(), 3);
    wait_all_online(&mut tray, &[ENTRIES, ENTRIES, 2]);

    // Turned off: the switch's drives go, the folder added by hand stays.
    assert_eq!(
        tray.command(|id| TrayRequest::SetIndexing {
            id,
            fixed_drives: false,
            add_new_fixed_drives: false
        }),
        Ok(())
    );
    let list = tray.status().sources;
    assert_eq!(list.len(), 1);
    assert!(list[0].folder && !list[0].by_switch);
    assert_eq!(
        tray.names("", vec![]),
        ["delta.jpg", "gamma.txt"],
        "only the folder's entries are left"
    );

    // A new fixed drive while "add new" is off: not indexed.
    let c = s.drive_folder("c");
    s.drives.set(vec![
        fixed(&a, 91),
        fixed(&b, 92),
        drive(&usb, 93),
        fixed(&c, 94),
    ]);
    thread::sleep(Duration::from_millis(400));
    assert_eq!(tray.status().sources.len(), 1);

    // "Add new" on: a fixed drive never seen before is added when it
    // appears; drives seen before are not.
    assert_eq!(
        tray.command(|id| TrayRequest::SetIndexing {
            id,
            fixed_drives: false,
            add_new_fixed_drives: true
        }),
        Ok(())
    );
    thread::sleep(Duration::from_millis(400));
    assert_eq!(tray.status().sources.len(), 1);
    let d = s.drive_folder("d");
    s.drives.set(vec![
        fixed(&a, 91),
        fixed(&b, 92),
        drive(&usb, 93),
        fixed(&c, 94),
        fixed(&d, 95),
    ]);
    let list = wait_all_online(&mut tray, &[2, ENTRIES]);
    assert!(list[1].by_switch);
    assert_eq!(list[1].root, d.display().to_string());
    // A removable drive never seen before is not added.
    let e = s.drive_folder("e");
    s.drives.set(vec![
        fixed(&a, 91),
        fixed(&b, 92),
        drive(&usb, 93),
        fixed(&c, 94),
        fixed(&d, 95),
        drive(&e, 96),
    ]);
    thread::sleep(Duration::from_millis(400));
    assert_eq!(tray.status().sources.len(), 2);
    drop(tray);
    svc.stop();
}

/// A folder chosen by hand: indexed, searched, removed; overlapping and
/// wrong choices refused.
#[test]
fn add_search_and_remove_a_folder() {
    let s = Setup::new("folder");
    let root = s.drive_folder("usb");
    // Enough files that the scan takes a moment.
    let many = root.join("many");
    fs::create_dir_all(&many).unwrap();
    for i in 0..3000 {
        fs::write(many.join(format!("file{i:05}.dat")), b"").unwrap();
    }
    s.drives.set(vec![drive(&root, 101)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    // Wait until the service has seen the drive.
    let start = Instant::now();
    let sub = root.join("sub").display().to_string();
    loop {
        match tray.command(|id| TrayRequest::AddFolder {
            id,
            path: sub.clone(),
        }) {
            Ok(()) => break,
            Err(m) => {
                assert!(m.contains("not on a connected drive"), "{m}");
                assert!(start.elapsed() < WAIT, "drive never seen");
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
    // Searches answer at once, whatever the scan is doing.
    let t = Instant::now();
    tray.search("gamma", vec![]);
    assert!(t.elapsed() < Duration::from_secs(2));
    let list = wait_all_online(&mut tray, &[2]);
    assert!(list[0].folder && !list[0].by_switch);
    assert_eq!(list[0].found, 0, "no scan runs once it is online");
    assert_eq!(list[0].root, sub);
    assert_eq!(tray.names("", vec![]), ["delta.jpg", "gamma.txt"]);
    assert!(tray.names("alpha", vec![]).is_empty(), "outside the folder");

    // Refused: the same folder, a folder inside it, one not on a drive, a
    // relative path, one that does not exist.
    let refused = |tray: &mut Tray, r: TrayRequest| -> String {
        tray.command(|id| match r {
            TrayRequest::AddDrive { root, .. } => TrayRequest::AddDrive { id, root },
            TrayRequest::AddFolder { path, .. } => TrayRequest::AddFolder { id, path },
            _ => unreachable!(),
        })
        .unwrap_err()
    };
    let m = refused(
        &mut tray,
        TrayRequest::AddFolder {
            id: 0,
            path: sub.clone(),
        },
    );
    assert_eq!(m, "That folder is already indexed.");
    fs::create_dir_all(root.join("sub").join("inner")).unwrap();
    let m = refused(
        &mut tray,
        TrayRequest::AddFolder {
            id: 0,
            path: root.join("sub").join("inner").display().to_string(),
        },
    );
    assert!(m.contains("already indexed as part of"), "{m}");
    let m = refused(
        &mut tray,
        TrayRequest::AddFolder {
            id: 0,
            path: s.dir.join("data").display().to_string(),
        },
    );
    assert!(
        m.starts_with("That folder is not on a connected drive"),
        "{m}"
    );
    let m = refused(
        &mut tray,
        TrayRequest::AddFolder {
            id: 0,
            path: "sub".into(),
        },
    );
    assert_eq!(m, "Enter the folder's full path.");
    let m = refused(
        &mut tray,
        TrayRequest::AddFolder {
            id: 0,
            path: root.join("nowhere").display().to_string(),
        },
    );
    assert_eq!(
        m,
        "That folder does not exist or cannot be opened. Choose another folder."
    );
    let m = refused(
        &mut tray,
        TrayRequest::AddDrive {
            id: 0,
            root: s.dir.join("elsewhere").display().to_string(),
        },
    );
    assert!(m.starts_with("That drive is not connected."), "{m}");

    // A second folder beside it is fine.
    let many_text = many.display().to_string();
    assert_eq!(
        tray.command(|id| TrayRequest::AddFolder {
            id,
            path: many_text.clone()
        }),
        Ok(())
    );
    // The first folder now also holds `inner`.
    wait_all_online(&mut tray, &[3, 3000]);

    // Removed: its entries go at once, and it is no longer a source.
    let v = volumes(&mut tray)[0];
    assert_eq!(
        tray.command(|id| TrayRequest::RemoveSource { id, volume: v }),
        Ok(())
    );
    assert!(tray.names("gamma", vec![]).is_empty());
    assert_eq!(tray.search("", vec![]).total, 3000);
    assert!(
        tray.command(|id| TrayRequest::RemoveSource { id, volume: v })
            .is_err()
    );
    drop(tray);
    svc.stop();
    let (file, _) = SettingsFile::load(&s.folders.settings_file());
    assert_eq!(file.settings.sources.len(), 1);
    assert_eq!(file.settings.sources[0].place, many_text);
}

/// The sources in the settings file.
fn saved_sources(s: &Setup) -> Vec<Source> {
    let (file, _) = SettingsFile::load(&s.folders.settings_file());
    file.settings.sources
}

/// A drive takes the place of the folders on it, and a folder that of the
/// folders inside it: they are found until it is read, and every file is
/// found once at any time.
#[test]
fn a_bigger_source_takes_the_place_of_those_inside_it() {
    let s = Setup::new("replace");
    let root = s.drive_folder("usb");
    fs::create_dir_all(root.join("sub").join("inner")).unwrap();
    fs::write(root.join("sub").join("inner").join("deep.txt"), b"1").unwrap();
    let many = root.join("many");
    fs::create_dir_all(&many).unwrap();
    for i in 0..3000 {
        fs::write(many.join(format!("file{i:05}.dat")), b"").unwrap();
    }
    s.drives.set(vec![drive(&root, 201)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    let start = Instant::now();
    while svc.index().volumes().is_empty() {
        let path = root.join("sub").join("inner").display().to_string();
        let _ = tray.command(|id| TrayRequest::AddFolder { id, path });
        assert!(start.elapsed() < WAIT, "drive never seen");
        thread::sleep(Duration::from_millis(50));
    }
    wait_all_online(&mut tray, &[1]);

    let sub = root.join("sub").display().to_string();
    let whole = root.display().to_string();
    let steps = [
        (TrayRequest::AddFolder { id: 0, path: sub }, 4),
        (TrayRequest::AddDrive { id: 0, root: whole }, 3008),
    ];
    for (request, entries) in steps {
        let first = volumes(&mut tray);
        let done = tray.command(|id| match request {
            TrayRequest::AddFolder { path, .. } => TrayRequest::AddFolder { id, path },
            TrayRequest::AddDrive { root, .. } => TrayRequest::AddDrive { id, root },
            _ => unreachable!(),
        });
        assert_eq!(done, Ok(()));
        let start = Instant::now();
        loop {
            assert_eq!(tray.names("deep", vec![]), ["deep.txt"]);
            let now = tray.status().sources;
            if now.len() == 1 && !first.contains(&now[0].volume) {
                assert_eq!(
                    (now[0].entries, now[0].state),
                    (entries, DriveState::Online)
                );
                break;
            }
            assert!(start.elapsed() < WAIT, "still {now:?}");
        }
        assert_eq!(tray.search("", vec![]).total, entries);
        assert_eq!(svc.index().volumes().len(), 1);
    }
    let left = saved_sources(&s);
    assert_eq!(left.len(), 1);
    assert!(left[0].replaces.is_empty() && left[0].restore.is_empty());

    // Followed, and kept across a restart.
    fs::write(root.join("later.txt"), b"1").unwrap();
    wait_all_online(&mut tray, &[3009]);
    drop(tray);
    svc.stop();
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    wait_all_online(&mut tray, &[3009]);
    drop(tray);
    svc.stop();
}

/// Listed files are left out until the drive's list is turned off, which
/// reads the drive again; a folder on the list can be added beside its
/// drive, and each file is there once.
#[cfg(windows)]
#[test]
fn temporary_and_system_files_are_indexed_only_when_asked_for() {
    let s = Setup::new("index-all");
    let root = s.drive_folder("usb");
    for folder in [".git", "node_modules"] {
        fs::create_dir_all(root.join(folder)).unwrap();
        fs::write(root.join(folder).join("listed.js"), b"1").unwrap();
    }
    s.drives.set(vec![drive(&root, 203)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    let start = Instant::now();
    let whole = root.display().to_string();
    while svc.index().volumes().is_empty() {
        let root = whole.clone();
        let _ = tray.command(|id| TrayRequest::AddDrive { id, root });
        assert!(start.elapsed() < WAIT, "drive never seen");
        thread::sleep(Duration::from_millis(50));
    }
    let volume = wait_all_online(&mut tray, &[6])[0].volume;
    assert_eq!(tray.status().sources[0].ignore_list, Some(true));
    let set = |tray: &mut Tray, on| {
        assert_eq!(
            tray.command(|id| TrayRequest::SetIgnoreList { id, volume, on }),
            Ok(())
        );
        assert_eq!(tray.status().sources[0].ignore_list, Some(on));
    };
    set(&mut tray, false);
    wait_all_online(&mut tray, &[9]);
    set(&mut tray, true);
    wait_all_online(&mut tray, &[6]);
    assert!(tray.names("listed", vec![]).is_empty());

    let path = root.join("node_modules").display().to_string();
    assert_eq!(
        tray.command(|id| TrayRequest::AddFolder { id, path }),
        Ok(())
    );
    wait_all_online(&mut tray, &[6, 1]);
    assert_eq!(tray.names("listed", vec![]), ["listed.js"]);
    set(&mut tray, false);
    let list = wait_all_online(&mut tray, &[7, 1]);
    assert_eq!(tray.names("listed", vec![]), ["listed.js", "listed.js"]);
    // Not a source of its own any more, the drive has it.
    let volume = list[1].volume;
    assert_eq!(
        tray.command(|id| TrayRequest::RemoveSource { id, volume }),
        Ok(())
    );
    wait_all_online(&mut tray, &[9]);
    // Kept across a restart.
    drop(tray);
    svc.stop();
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    wait_all_online(&mut tray, &[9]);
    assert_eq!(tray.status().sources[0].ignore_list, Some(false));
    // Turned on while the drive is away: it holds once the drive is back.
    s.drives.set(vec![]);
    let start = Instant::now();
    while !matches!(tray.status().sources[0].state, DriveState::Offline { .. }) {
        assert!(start.elapsed() < WAIT, "drive still there");
        thread::sleep(Duration::from_millis(50));
    }
    set(&mut tray, true);
    s.drives.set(vec![drive(&root, 203)]);
    wait_all_online(&mut tray, &[6]);
    drop(tray);
    svc.stop();
}

/// The list of one drive is turned off for that drive alone. A folder has
/// none: what is listed in it is indexed.
#[cfg(windows)]
#[test]
fn each_drive_has_its_own_ignore_list_and_folders_have_none() {
    let s = Setup::new("ignore-lists");
    let roots = ["one", "two", "three"].map(|name| s.drive_folder(name));
    for root in &roots {
        fs::create_dir_all(root.join(r"web\node_modules")).unwrap();
        fs::write(root.join(r"web\node_modules\listed.js"), b"1").unwrap();
    }
    let drives = roots.iter().zip(301..);
    s.drives
        .set(drives.map(|(root, serial)| drive(root, serial)).collect());
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    let start = Instant::now();
    for (n, root) in roots[..2].iter().enumerate() {
        while svc.index().volumes().len() == n {
            let root = root.display().to_string();
            let _ = tray.command(|id| TrayRequest::AddDrive { id, root });
            assert!(start.elapsed() < WAIT, "drive never seen");
            thread::sleep(Duration::from_millis(50));
        }
    }
    let path = roots[2].join("web").display().to_string();
    assert_eq!(
        tray.command(|id| TrayRequest::AddFolder { id, path }),
        Ok(())
    );
    let list = wait_all_online(&mut tray, &[6, 6, 2]);
    let lists: Vec<_> = list.iter().map(|x| x.ignore_list).collect();
    assert_eq!(lists, [Some(true), Some(true), None]);
    let (two, folder) = (list[1].volume, list[2].volume);
    let set = |tray: &mut Tray, volume, on| {
        tray.command(|id| TrayRequest::SetIgnoreList { id, volume, on })
    };
    assert_eq!(set(&mut tray, two, false), Ok(()));
    let list = wait_all_online(&mut tray, &[6, 8, 2]);
    let lists: Vec<_> = list.iter().map(|x| x.ignore_list).collect();
    assert_eq!(lists, [Some(true), Some(false), None]);
    // For a folder it changes nothing, on or off.
    for on in [true, false] {
        assert_eq!(set(&mut tray, folder, on), Ok(()));
        let list = wait_all_online(&mut tray, &[6, 8, 2]);
        assert_eq!(list[2].ignore_list, None);
    }
    drop(tray);
    svc.stop();
    let (file, _) = SettingsFile::load(&s.folders.settings_file());
    assert!(!file.settings.sources[2].index_all);
}

/// A drive's reader does not go through links: a folder followed through
/// one stays a source of its own beside the drive.
#[test]
fn a_folder_behind_a_link_is_not_replaced() {
    let s = Setup::new("replace-link");
    let root = s.drive_folder("usb");
    let far = s.drive_folder("far");
    fs::create_dir_all(root.join("near")).unwrap();
    fs::create_dir_all(far.join("album")).unwrap();
    fs::write(root.join("near").join("kept one.jpg"), b"1").unwrap();
    fs::write(far.join("album").join("kept two.jpg"), b"1").unwrap();
    let link = root.join("link");
    #[cfg(windows)]
    {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &far])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(&far, &link).unwrap();
    s.drives.set(vec![drive(&root, 203)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    for (path, sources) in [(root.join("near"), 1), (link.join("album"), 2)] {
        let start = Instant::now();
        while svc.index().volumes().len() < sources {
            let path = path.display().to_string();
            let _ = tray.command(|id| TrayRequest::AddFolder { id, path });
            assert!(start.elapsed() < WAIT, "drive never seen");
            thread::sleep(Duration::from_millis(50));
        }
    }
    let start = Instant::now();
    while tray.names("kept", vec![]).len() < 2 {
        assert!(start.elapsed() < WAIT, "never read");
    }
    let whole = root.display().to_string();
    assert_eq!(
        tray.command(|id| TrayRequest::AddDrive { id, root: whole }),
        Ok(())
    );
    let start = Instant::now();
    loop {
        assert_eq!(tray.names("kept", vec![]), ["kept one.jpg", "kept two.jpg"]);
        let left = saved_sources(&s);
        if left.iter().all(|x| x.replaces.is_empty()) {
            assert_eq!(left.len(), 2, "{left:?}");
            assert!(left.iter().any(|x| x.below.ends_with("album")));
            break;
        }
        assert!(start.elapsed() < WAIT, "never read");
    }
    assert_eq!(tray.names("kept", vec![]), ["kept one.jpg", "kept two.jpg"]);
    fs::write(far.join("album").join("kept three.jpg"), b"1").unwrap();
    let start = Instant::now();
    while tray.names("kept", vec![]).len() < 3 {
        assert!(start.elapsed() < WAIT, "not followed any more");
    }
    drop(tray);
    svc.stop();
}

/// Until the bigger source can be read the folder stays as it is, over a
/// restart too; then it takes its place.
#[test]
fn a_source_not_read_yet_replaces_nothing() {
    let s = Setup::new("replace-later");
    let root = s.drive_folder("usb");
    let source = |volume, below: &str, replaces| Source {
        volume,
        drive: key(202),
        below: below.into(),
        replaces,
        ..Source::default()
    };
    write_settings(
        &s.folders,
        &Settings {
            sources: vec![source(1, "sub", vec![]), source(2, "later", vec![1])],
            ..Settings::default()
        },
    );
    s.drives.set(vec![drive(&root, 202)]);
    for _ in 0..2 {
        let svc = s.start();
        let mut tray = Tray::connect(&s.channel);
        tray.wait_drive("the folder", |d| online_with(d, 2));
        thread::sleep(Duration::from_millis(300));
        assert_eq!(tray.names("", vec![]), ["delta.jpg", "gamma.txt"]);
        assert_eq!(volumes(&mut tray), [1, 2]);
        drop(tray);
        svc.stop();
    }
    fs::create_dir_all(root.join("later")).unwrap();
    fs::write(root.join("later").join("new.txt"), b"1").unwrap();
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    let list = wait_all_online(&mut tray, &[1]);
    assert_eq!(list[0].volume, 2);
    assert_eq!(tray.names("", vec![]), ["new.txt"]);
    drop(tray);
    svc.stop();
}

/// "Index all hard drives and SSDs" takes in drives with followed folders;
/// turned off, the folders chosen by hand are back.
#[test]
fn the_switch_takes_in_folders_and_gives_them_back() {
    let s = Setup::new("replace-switch");
    let root = s.drive_folder("disk");
    fs::create_dir_all(root.join("other")).unwrap();
    fs::write(root.join("other").join("one.txt"), b"1").unwrap();
    let source = |volume, below: &str| Source {
        volume,
        drive: key(203),
        below: below.into(),
        ..Source::default()
    };
    write_settings(
        &s.folders,
        &Settings {
            sources: vec![source(1, "sub"), source(2, "other")],
            ..Settings::default()
        },
    );
    s.drives.set(vec![fixed(&root, 203)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    wait_all_online(&mut tray, &[2, 1]);
    let switch = |tray: &mut Tray, on| {
        tray.command(|id| TrayRequest::SetIndexing {
            id,
            fixed_drives: on,
            add_new_fixed_drives: false,
        })
    };
    assert_eq!(switch(&mut tray, true), Ok(()));
    let list = wait_all_online(&mut tray, &[ENTRIES + 2]);
    assert!(list[0].by_switch && !list[0].folder);
    assert_eq!(saved_sources(&s)[0].restore, ["sub", "other"]);
    fs::create_dir_all(root.join("sub").join("old")).unwrap();
    wait_all_online(&mut tray, &[ENTRIES + 3]);
    let old = root.join("sub").join("old").display().to_string();
    assert_eq!(exclude(&mut tray, list[0].volume, &[&old]), Ok(()));

    // What was excluded from the drive stays so.
    assert_eq!(switch(&mut tray, false), Ok(()));
    let list = wait_all_online(&mut tray, &[2, 1]);
    assert!(list.iter().all(|d| d.folder && !d.by_switch));
    assert_eq!(list[0].root, root.join("sub").display().to_string());
    assert_eq!(list[0].excluded, ["old"]);
    assert!(tray.names("alpha", vec![]).is_empty());
    drop(tray);
    svc.stop();
}

/// A network folder chosen by hand: kept with the account that chose it;
/// overlapping and wrong choices refused; removed like any source.
#[test]
fn add_and_remove_a_network_folder() {
    let s = Setup::new("network");
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    let add = |tray: &mut Tray, path: &str| {
        tray.command(|id| TrayRequest::AddNetworkFolder {
            id,
            path: path.into(),
            sign_in: None,
        })
    };
    assert_eq!(add(&mut tray, r"\\cs-test-nas\share\photos\"), Ok(()));
    let list = tray.status().sources;
    assert_eq!(list.len(), 1);
    let src = &list[0];
    assert!(src.network && src.folder && !src.by_switch);
    assert_eq!(src.root, r"\\cs-test-nas\share\photos");
    assert_eq!(src.owner, fs_network::account_name(&me()).unwrap());
    // Windows follows it by change reports, Linux reads it on a schedule.
    assert_eq!(src.rescan_minutes, if cfg!(windows) { 0 } else { 15 });
    let (file, _) = SettingsFile::load(&s.folders.settings_file());
    assert_eq!(file.settings.sources[0].owner, me());
    // On Linux the folder the share is shown in.
    let key = &file.settings.sources[0].drive;
    if cfg!(windows) {
        assert_eq!(key, r"net:\\cs-test-nas\share\photos");
    } else {
        assert!(key.starts_with("net:/") && key.ends_with("/cs-test-nas/share/photos"));
    }

    assert_eq!(
        // Upper and lower case are the same on Windows only.
        add(
            &mut tray,
            if cfg!(windows) {
                r"\\CS-TEST-NAS\Share\Photos"
            } else {
                r"\\cs-test-nas\share\photos"
            }
        )
        .unwrap_err(),
        "That folder is already indexed."
    );
    assert!(
        add(&mut tray, r"\\cs-test-nas\share\photos\2026")
            .unwrap_err()
            .contains("already indexed as part of")
    );
    // One that holds it is added to take its place. This one is never read,
    // so both stay, and removing it leaves the first as it was.
    assert_eq!(add(&mut tray, r"\\cs-test-nas\share"), Ok(()));
    let list = tray.status().sources;
    assert_eq!(list.len(), 2);
    let outer = list[1].volume;
    assert_eq!(
        tray.command(|id| TrayRequest::RemoveSource { id, volume: outer }),
        Ok(())
    );
    let own = if cfg!(windows) {
        r"C:\photos"
    } else {
        "/photos"
    };
    assert!(
        add(&mut tray, own)
            .unwrap_err()
            .contains("not a network folder")
    );
    let v = src.volume;
    let set = tray.command(|id| TrayRequest::SetRescanMinutes {
        id,
        volume: v,
        minutes: 30,
    });
    if cfg!(windows) {
        assert!(set.unwrap_err().contains("on a schedule"));
    } else {
        assert_eq!(set, Ok(()));
    }
    // Beside it is fine.
    assert_eq!(add(&mut tray, r"\\cs-test-nas\share\music"), Ok(()));

    // How long it is kept while unreachable: under its own key, so the
    // status shows it and removing the source removes it.
    assert_eq!(
        tray.command(|id| TrayRequest::SetForgetAfter {
            id,
            volume: v,
            days: Some(30)
        }),
        Ok(())
    );
    let kept = tray.status().sources.into_iter().find(|d| d.volume == v);
    assert_eq!(kept.unwrap().forget_after_days, Some(30));

    assert_eq!(
        tray.command(|id| TrayRequest::RemoveSource { id, volume: v }),
        Ok(())
    );
    let left: Vec<String> = tray.status().sources.into_iter().map(|d| d.root).collect();
    assert_eq!(left, [r"\\cs-test-nas\share\music"]);
    let (file, _) = SettingsFile::load(&s.folders.settings_file());
    assert!(
        file.settings.drives.is_empty(),
        "its keep time is removed with it"
    );
    drop(tray);
    svc.stop();
}

/// A network folder that does not open is not added, and why is told; one
/// that wants a sign-in asks for it. Searches are answered meanwhile.
#[test]
fn a_network_folder_is_opened_before_it_is_added() {
    let s = Setup::new("network-check");
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    let ask = |id| TrayRequest::AddNetworkFolder {
        id,
        path: r"\\cs-test-nas\share".into(),
        sign_in: None,
    };
    for problem in [Problem::NoServer, Problem::NoFolder, Problem::NoAnswer] {
        s.network.answers(move |_| Err(problem));
        assert_eq!(tray.command(ask), Err(problem.text()));
    }
    for (problem, message) in [
        (Problem::SignIn, String::new()),
        (Problem::Denied, Problem::Denied.text()),
    ] {
        s.network.answers(move |_| Err(problem));
        let id = tray.id();
        tray.link.send(&ask(id)).unwrap();
        assert_eq!(tray.answer(), ServiceReply::SignInNeeded { id, message });
    }
    assert!(tray.status().sources.is_empty(), "nothing was added");

    // A server that takes its time holds up nothing else on the connection.
    s.network.answers(|_| {
        thread::sleep(Duration::from_millis(1500));
        Ok(())
    });
    let id = tray.id();
    tray.link.send(&ask(id)).unwrap();
    let start = Instant::now();
    assert!(tray.search("alpha", Vec::new()).rows.is_empty());
    assert!(tray.status().sources.is_empty());
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(tray.answer(), ServiceReply::Done { id });
    assert_eq!(tray.status().sources.len(), 1);
    drop(tray);

    // A window that is gone gets nothing added.
    let mut tray = Tray::connect(&s.channel);
    s.network.answers(|_| {
        thread::sleep(Duration::from_millis(600));
        Ok(())
    });
    let id = tray.id();
    let other = TrayRequest::AddNetworkFolder {
        id,
        path: r"\\cs-test-nas\other".into(),
        sign_in: None,
    };
    tray.link.send(&other).unwrap();
    thread::sleep(Duration::from_millis(100));
    drop(tray);
    thread::sleep(Duration::from_millis(1000));
    let mut tray = Tray::connect(&s.channel);
    assert_eq!(tray.status().sources.len(), 1);
    drop(tray);
    svc.stop();
}

/// A source whose share wants a password again says so and keeps its place;
/// after signing in it is checked at once.
#[test]
fn a_network_source_says_when_a_sign_in_is_needed() {
    let s = Setup::new("network-sign-in");
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    let add = |id| TrayRequest::AddNetworkFolder {
        id,
        path: r"\\cs-test-nas\share".into(),
        sign_in: None,
    };
    assert_eq!(tray.command(add), Ok(()));
    let volume = tray.status().sources[0].volume;
    assert!(!tray.status().sources[0].sign_in_needed);
    s.network.answers(|_| Err(Problem::SignIn));
    tray.wait_drive("sign-in needed", |d| d.is_some_and(|d| d.sign_in_needed));

    let again = |id| TrayRequest::SignInToNetworkFolder {
        id,
        volume,
        sign_in: None,
    };
    let id = tray.id();
    tray.link.send(&again(id)).unwrap();
    assert!(matches!(tray.answer(), ServiceReply::SignInNeeded { .. }));
    s.network.answers(|_| Ok(()));
    assert_eq!(tray.command(again), Ok(()));
    tray.wait_drive("signed in", |d| d.is_some_and(|d| !d.sign_in_needed));
    let gone = |id| TrayRequest::SignInToNetworkFolder {
        id,
        volume: volume + 1,
        sign_in: None,
    };
    let gone = tray.command(gone).unwrap_err();
    assert!(gone.contains("no longer indexed"), "{gone}");
    drop(tray);
    svc.stop();
}

/// Sections of a saved index that belong to no source are dropped at
/// start.
#[test]
fn index_sections_without_a_source_are_dropped_at_start() {
    let s = Setup::with_drives("cleanup", &[111]);
    let root = s.drive_folder("drive");
    s.drives.set(vec![drive(&root, 111)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    tray.wait_drive("first scan", |d| online_with(d, ENTRIES));
    drop(tray);
    svc.stop();
    assert_eq!(
        index_store::Index::load(&s.folders.index_file())
            .unwrap()
            .volumes()
            .len(),
        1
    );

    // The source is no longer in the settings (as run-service.cmd's run
    // left an index of every drive): its section is dropped.
    write_settings(
        &s.folders,
        &Settings {
            ..Settings::default()
        },
    );
    s.drives.set(vec![]);
    let svc = s.start();
    assert!(svc.index().volumes().is_empty());
    let mut tray = Tray::connect(&s.channel);
    assert_eq!(tray.search("", vec![]).total, 0);
    drop(tray);
    svc.stop();
    assert!(
        index_store::Index::load(&s.folders.index_file())
            .unwrap()
            .volumes()
            .is_empty()
    );
}

/// With settings that cannot be read, no drive is forgotten: the days the
/// user chose are not known then.
#[test]
fn nothing_is_forgotten_while_the_settings_are_unreadable() {
    let s = Setup::with_drives("no-forget", &[121]);
    let root = s.drive_folder("drive");
    s.drives.set(vec![drive(&root, 121)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    tray.wait_drive("first scan", |d| online_with(d, ENTRIES));
    drop(tray);
    svc.stop();
    let index = index_store::Index::load(&s.folders.index_file()).unwrap();
    let v = index.volumes()[0].id;
    index.set_state(v, VolumeState::Offline { last_seen: 0 });
    index.save(&s.folders.index_file()).unwrap();
    fs::write(s.folders.settings_file(), "").unwrap();
    s.drives.set(vec![]);
    let svc = s.start();
    thread::sleep(timing().housekeeping * 5);
    assert_eq!(svc.index().volumes().len(), 1);
    svc.stop();
}

/// "Stop the service": carried out only when the service was started by
/// hand.
#[test]
fn stop_request_only_by_hand() {
    let s = Setup::new("stop");
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    let m = tray
        .command(|id| TrayRequest::StopService { id })
        .unwrap_err();
    assert!(m.contains("run by the system"), "{m}");
    drop(tray);
    svc.stop();

    let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut config = s.config(channel::current_program().unwrap());
    let flag = asked.clone();
    config.on_stop_request = Some(Arc::new(move || {
        flag.store(true, std::sync::atomic::Ordering::SeqCst)
    }));
    let svc = Service::start(config).unwrap();
    let mut tray = Tray::connect(&s.channel);
    assert_eq!(tray.command(|id| TrayRequest::StopService { id }), Ok(()));
    assert!(asked.load(std::sync::atomic::Ordering::SeqCst));
    drop(tray);
    svc.stop();
}

/// A whole NTFS drive is tried with the NTFS reader; one it cannot read
/// (here a test folder) falls back to the folder scan, with a log line. A
/// folder source on an NTFS drive gets the folder scan without that line.
#[test]
fn an_ntfs_drive_the_ntfs_reader_cannot_read_is_scanned() {
    let s = Setup::with_drives("ntfs-fallback", &[121]);
    let root = s.drive_folder("drive");
    s.drives.set(vec![fixed(&root, 121)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    tray.wait_drive("scan after the fallback", |d| online_with(d, ENTRIES));
    assert_eq!(tray.names("gamma", vec![]), ["gamma.txt"]);
    drop(tray);
    svc.stop();
    let log = read_log(&s);
    let line = format!("{}: NTFS reader not used (", root.display());
    assert!(log.contains(&line), "{log}");
    assert!(log.contains("; folders are scanned instead"), "{log}");

    let s = Setup::new("ntfs-folder");
    let root = s.drive_folder("drive");
    write_settings(
        &s.folders,
        &Settings {
            sources: vec![Source {
                volume: 1,
                drive: key(122),
                below: "sub".into(),
                ..Source::default()
            }],
            ..Settings::default()
        },
    );
    s.drives.set(vec![fixed(&root, 122)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    tray.wait_drive("folder scan", |d| online_with(d, 2));
    drop(tray);
    svc.stop();
    let log = read_log(&s);
    assert!(!log.contains("NTFS reader"), "{log}");
}

/// A drive saved by the NTFS reader (top folder key 5) that now gets the
/// folder scan is made again under the folder scan's keys.
#[test]
fn a_saved_drive_whose_reader_changes_is_read_again() {
    let s = Setup::with_drives("ntfs-saved", &[123]);
    let root = s.drive_folder("drive");
    let id = DriveId {
        serial: 123,
        size: 1 << 30,
    };
    let index = index_store::Index::new();
    index
        .add_volume(index_store::VolumeInfo {
            id: VolumeId(1),
            root: root.display().to_string(),
            separator: std::path::MAIN_SEPARATOR,
            label: root.display().to_string(),
            root_key: fs_ntfs::record::ROOT,
        })
        .unwrap();
    let cursor = fs_ntfs::Cursor {
        drive: id,
        journal: 7,
        next: 100,
    };
    index.set_cursor(VolumeId(1), cursor.to_bytes());
    index.set_state(VolumeId(1), VolumeState::Online);
    fs::create_dir_all(&s.folders.data).unwrap();
    index.save(&s.folders.index_file()).unwrap();

    // Without the drive the source is matched through the NTFS cursor.
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    let d = tray.drive(1).expect("the saved source");
    assert!(matches!(d.state, DriveState::Offline { .. }), "{d:?}");
    drop(tray);
    svc.stop();

    s.drives.set(vec![fixed(&root, 123)]);
    let svc = s.start();
    let mut tray = Tray::connect(&s.channel);
    tray.wait_drive("read again", |d| online_with(d, ENTRIES));
    assert_eq!(tray.names("gamma", vec![]), ["gamma.txt"]);
    let v = svc.index().volumes().into_iter().next().unwrap();
    assert_eq!(v.root_key, fs_generic::ROOT_KEY);
    drop(tray);
    svc.stop();
}
