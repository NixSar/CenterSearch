//! The search window's connection and state against a real service, with
//! no window opened: the test program plays the window, using the same
//! [`Link`] and [`Model`] the window uses.
//!
//! Each test runs the service inside the test program, with its own data
//! folder and channel name, and a made-up drive that is a test folder.

#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use centersearch_tests::test_dir;
use core_protocol::message::SourceState;
use fs_generic::{DriveId, DriveInfo, DriveSource};
use service::{Config, Folders, Log, Service, Settings, SettingsFile, Timing};
use ui_tray::link::{Event, Link};
use ui_tray::model::{Connection, Model};

const WAIT: Duration = Duration::from_secs(20);

#[derive(Clone, Default)]
struct FakeDrives(Arc<Mutex<Vec<DriveInfo>>>);

impl DriveSource for FakeDrives {
    fn drives(&mut self) -> Vec<DriveInfo> {
        self.0.lock().unwrap().clone()
    }
}

fn pipe(name: &str) -> String {
    format!(
        r"\\.\pipe\CenterSearch-test-tray-{name}-{}",
        std::process::id()
    )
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

struct Setup {
    dir: PathBuf,
    folders: Folders,
    channel: String,
    drives: FakeDrives,
}

impl Setup {
    /// Settings that let this test program connect; nothing is a source.
    fn new(name: &str) -> Self {
        let dir = test_dir(&format!("tray-{name}"));
        let folders = Folders::under(&dir.join("data"));
        fs::create_dir_all(&folders.settings).unwrap();
        let (mut file, _) = SettingsFile::load(&folders.settings_file());
        file.settings = Settings {
            ..Settings::default()
        };
        file.save().unwrap();
        Self {
            dir,
            folders,
            channel: pipe(name),
            drives: FakeDrives::default(),
        }
    }

    /// A folder standing in for a fixed drive, with a few files, connected.
    fn drive(&self) -> PathBuf {
        let root = self.dir.join("drive");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("alpha.txt"), b"1").unwrap();
        fs::write(root.join("sub").join("gamma.txt"), vec![0u8; 5000]).unwrap();
        fs::write(root.join("sub").join("delta.jpg"), b"4444").unwrap();
        *self.drives.0.lock().unwrap() = vec![DriveInfo {
            root: root.clone(),
            id: DriveId {
                serial: 7,
                size: 1 << 30,
            },
            file_system: "NTFS".into(),
            removable: false,
        }];
        root
    }

    fn start(&self, on_stop: Option<service::StopRequest>) -> Service {
        Service::start(Config {
            folders: self.folders.clone(),
            secure_folders: false,
            channel: self.channel.clone(),
            tray_program: channel::current_program().unwrap(),
            drives: Box::new(self.drives.clone()),
            log: Log::to_folder(self.folders.logs.as_ref().unwrap()),
            timing: timing(),
            network: std::sync::Arc::new(service::SystemNetwork),
            access: None,
            on_stop_request: on_stop,
            plugins: service::PluginConfig::default(),
            peers: service::PeerConfig::default(),
        })
        .unwrap()
    }
}

/// The test program as the window: the window's link and state.
struct Window {
    link: Link,
    model: Model,
    /// Every event, for the tests that check them.
    seen: Vec<Event>,
}

impl Window {
    fn open(channel: &str) -> Self {
        Self {
            link: Link::start(channel.to_owned(), || {}),
            model: Model::new(),
            seen: Vec::new(),
        }
    }

    /// Does what one frame of the window does, until `done` holds.
    fn until(&mut self, what: &str, done: impl Fn(&Model) -> bool) {
        let start = Instant::now();
        loop {
            for e in self.link.events() {
                self.seen.push(e.clone());
                self.model.on_event(e);
            }
            self.model.tick(Instant::now());
            for r in self.model.take_outbox() {
                self.link.send(r);
            }
            if done(&self.model) {
                return;
            }
            assert!(
                start.elapsed() < WAIT,
                "{what}: still {:?}, line {:?}",
                self.model.status,
                self.model.progress_line()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}

fn path_text(p: &Path) -> String {
    p.display().to_string()
}

#[test]
fn window_waits_for_the_service_then_connects() {
    let s = Setup::new("waits");
    let mut w = Window::open(&s.channel);
    w.until(
        "told the service is not running",
        |m| matches!(&m.connection, Connection::Waiting(why) if why.contains("not running")),
    );
    assert_eq!(
        w.model.progress_line(),
        "The CenterSearch service is not running. Waiting for it to start. If it does not start, \
         restart the computer."
    );
    let _svc = s.start(None);
    w.until("connected with a status", |m| {
        m.connection == Connection::Connected && m.status.is_some()
    });
    assert_eq!(
        w.model.progress_line(),
        "Nothing is indexed yet. Add a drive or a folder in Settings > Indexing."
    );
    // The "not running" reason was told once, not on every retry.
    let told = w
        .seen
        .iter()
        .filter(|e| matches!(e, Event::NotConnected(_)))
        .count();
    assert_eq!(told, 1);
}

#[test]
fn first_start_folder_search_and_remove() {
    let s = Setup::new("folder");
    let root = s.drive();
    let _svc = s.start(None);
    let mut w = Window::open(&s.channel);
    w.until("first status", |m| m.status.is_some());

    // First start: the question is asked; No turns nothing on.
    assert!(w.model.ask_first_start());
    w.model.answer_first_start(false);
    assert!(!w.model.ask_first_start());
    w.until("answer recorded", |m| {
        m.status.as_ref().is_some_and(|s| s.first_start_answered)
    });
    let st = w.model.status.clone().unwrap();
    assert!(!st.fixed_drives);
    assert!(st.sources.is_empty(), "No indexes nothing");

    // A folder that is not a full path is refused, with the reason shown.
    w.model.add_folder("sub".into());
    w.until("refusal shown", |m| m.message.is_some());
    assert_eq!(
        w.model.message.as_deref(),
        Some("Enter the folder's full path.")
    );

    // Add folder: indexed, then searchable.
    let folder = root.join("sub");
    w.model.add_folder(path_text(&folder));
    w.until("folder indexed", |m| {
        m.status.as_ref().is_some_and(|s| {
            s.sources.len() == 1
                && s.sources[0].folder
                && s.sources[0].state == SourceState::Online
                && s.sources[0].entries > 0
        })
    });
    assert!(w.model.message.is_none());
    assert_eq!(
        w.model.status.as_ref().unwrap().sources[0].root,
        path_text(&folder)
    );
    w.model.search("gamma");
    w.until("search answered", |m| m.answered());
    assert_eq!(w.model.total, 1);
    let row = w.model.row(0).unwrap();
    assert_eq!(row.name, "gamma.txt");
    assert_eq!(row.size, 5000);
    // Files outside the folder were not indexed.
    w.model.search("alpha");
    w.until("second search answered", |m| m.answered());
    assert_eq!(w.model.total, 0);

    // Remove: the source and its entries are gone.
    let volume = w.model.status.as_ref().unwrap().sources[0].volume;
    w.model.remove(volume);
    w.until("source removed", |m| {
        m.status.as_ref().is_some_and(|s| s.sources.is_empty())
    });
    w.model.search("gamma");
    w.until("search after removal answered", |m| m.answered());
    assert_eq!(w.model.total, 0);

    // Added again: a new section number, never the removed one, so entries
    // of the removed source in an older saved index cannot pass for it.
    w.model.add_folder(path_text(&folder));
    w.until("folder added again", |m| {
        m.status.as_ref().is_some_and(|s| s.sources.len() == 1)
    });
    assert!(w.model.status.as_ref().unwrap().sources[0].volume > volume);
}

#[test]
fn fixed_drive_switch_and_indexing_line() {
    let s = Setup::new("switch");
    s.drive();
    let _svc = s.start(None);
    let mut w = Window::open(&s.channel);
    w.until("first status", |m| m.status.is_some());
    w.model.answer_first_start(true);
    w.until("fixed drive indexed", |m| {
        m.status.as_ref().is_some_and(|s| {
            s.fixed_drives
                && s.sources.len() == 1
                && s.sources[0].by_switch
                && s.sources[0].state == SourceState::Online
        })
    });
    let entries = w.model.status.as_ref().unwrap().sources[0].entries;
    assert_eq!(
        w.model.progress_line(),
        format!("{entries} files and folders indexed in 1 location.")
    );
    // Turning the switch off removes what it added.
    w.model.set_indexing(false, false);
    w.until("switch off", |m| {
        m.status
            .as_ref()
            .is_some_and(|s| !s.fixed_drives && s.sources.is_empty())
    });
}

#[test]
fn closing_the_window_stops_only_a_service_started_by_hand() {
    // The installed service (no stop request set) refuses.
    let s = Setup::new("stop-installed");
    let _svc = s.start(None);
    let mut w = Window::open(&s.channel);
    w.until("connected", |m| m.status.is_some());
    assert!(!w.link.stop_service(WAIT));

    // A service started by hand agrees, and its stop request is called.
    let s = Setup::new("stop-by-hand");
    let asked = Arc::new(AtomicBool::new(false));
    let flag = asked.clone();
    let _svc = s.start(Some(Arc::new(move || flag.store(true, Ordering::SeqCst))));
    let mut w = Window::open(&s.channel);
    w.until("connected", |m| m.status.is_some());
    assert!(w.link.stop_service(WAIT));
    assert!(asked.load(Ordering::SeqCst));

    // Not connected: nothing to stop.
    let w = Window::open(&pipe("nobody"));
    assert!(!w.link.stop_service(Duration::from_millis(200)));
}

/// `centersearch-service check`: none running,
/// then a service this account may use. Each result has its exit code.
#[test]
fn check_finds_none_then_a_usable_service() {
    use service::check::{Found, check};
    let s = Setup::new("check");
    let (found, message) = check(&s.channel);
    assert_eq!(found, Found::None, "{message}");
    let _svc = s.start(None);
    let (found, message) = check(&s.channel);
    assert_eq!(found, Found::Usable, "{message}");
    // The check said nothing and closed; the service still serves a window.
    let mut w = Window::open(&s.channel);
    w.until("connected after the check", |m| m.status.is_some());
    assert_eq!(
        [Found::None, Found::Failed, Found::Usable, Found::Refused].map(Found::exit_code),
        [0, 1, 2, 3]
    );
}

/// Stands in for the search window in `service_stops_when_the_window_ends`:
/// a process that lives until it is ended. Run only by that test.
#[test]
#[ignore = "a helper process for another test"]
fn window_stand_in() {
    thread::sleep(Duration::from_secs(60));
}

/// `run --window <process number>`: the service is told when the window's
/// process ends, and not before; a window already gone is reported.
#[test]
fn service_stops_when_the_window_ends() {
    let me = std::env::current_exe().unwrap();
    let mut window = std::process::Command::new(&me)
        .args(["--exact", "window_stand_in", "--ignored", "--quiet"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let ended = Arc::new(AtomicBool::new(false));
    let flag = ended.clone();
    let watching =
        service::when_process_ends(window.id(), move || flag.store(true, Ordering::SeqCst))
            .unwrap();
    assert!(watching);
    thread::sleep(Duration::from_millis(500));
    assert!(!ended.load(Ordering::SeqCst), "not while the window runs");
    window.kill().unwrap();
    window.wait().unwrap();
    let start = Instant::now();
    while !ended.load(Ordering::SeqCst) {
        assert!(start.elapsed() < WAIT, "told when the window ended");
        thread::sleep(Duration::from_millis(20));
    }

    // A window that ended before the service started: nothing to follow.
    // The ended window's own number cannot be used here: once its handle
    // is closed, Windows may give that number to a new process at once.
    // Process 0 (the System Idle Process) gives the same answer as an ended
    // one, ERROR_INVALID_PARAMETER, every time (OpenProcess, Microsoft
    // Learn, read 2026-12-04).
    drop(window);
    let watching = service::when_process_ends(0, || {}).unwrap();
    assert!(!watching);
}
