//! Plugins: the service starts the test plugin
//! (`tests/test-plugin`, built first with `cargo build -p test-plugin`),
//! sends it searches next to the name search, watches it and restarts or
//! turns it off.
//!
//! The service runs inside the test program, with its own data folder and
//! channel; the test program plays the tray app. The host tests start the
//! plugin as the test program's own account (rights left out through the
//! test configuration). The `restricted_` tests start it with the rights a
//! release gives it and run only in the test VMs: Windows as the system
//! account, Linux as root.

#![cfg(any(windows, target_os = "linux"))]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use centersearch_tests::test_dir;
use channel::Framed;
use core_protocol::handshake::{Hello, HelloReply, Role};
use core_protocol::message::{
    NetworkAccess, Notice, PluginState, PluginStatus, Query, Results, RowRange, ServiceReply,
    Setting, SettingValue, Sort, SortKey, Source, TrayRequest,
};
use fs_generic::{DriveInfo, DriveSource};
use service::settings::PluginConf;
use service::{
    Config, Folders, Log, PluginConfig, PluginTiming, Rights, Service, Settings, SettingsFile,
    Timing,
};

const WAIT: Duration = Duration::from_secs(20);
const FOLDER: &str = "test";

struct NoDrives;

impl DriveSource for NoDrives {
    fn drives(&mut self) -> Vec<DriveInfo> {
        Vec::new()
    }
}

/// The test plugin's program: beside this test program (as copied into
/// the Windows VM), or where `cargo build -p test-plugin` puts it, in one
/// of the folders above this test program (`target/debug`).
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

/// The folder of a test that starts plugins with restricted rights: in
/// the Windows VM under `C:\CenterSearch\test\plugins`, made afresh.
fn restricted_dir(name: &str) -> PathBuf {
    if cfg!(windows) {
        let dir = PathBuf::from(r"C:\CenterSearch\test\plugins").join(name);
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        fs::create_dir_all(&dir).unwrap();
        dir
    } else {
        test_dir(&format!("plugins-{name}"))
    }
}

/// A plugin file `<name>.csplugin` in the plugins folder `files`, holding
/// the test plugin and its `plugin.toml`.
fn plugin_file(files: &Path, name: &str, network: &str) -> PathBuf {
    let staged = files.with_extension(format!("staged-{name}"));
    if staged.exists() {
        fs::remove_dir_all(&staged).unwrap();
    }
    plugin_folder(&staged, network);
    fs::create_dir_all(files).unwrap();
    let file = files.join(format!("{name}.csplugin"));
    plugin_file::pack(&staged, &file).unwrap();
    file
}

/// A folder with the test plugin and its `plugin.toml`.
fn plugin_folder(dir: &Path, network: &str) {
    fs::create_dir_all(dir).unwrap();
    let program = test_plugin();
    fs::copy(&program, dir.join(program.file_name().unwrap())).unwrap();
    fs::write(
        dir.join("plugin.toml"),
        format!(
            r#"name = "Test plugin"
version = "1.0.0"
kind = "search"
program = "test-plugin"
network = "{network}"
protocol = 6
description = "Made-up titles for the tests."

[[setting]]
key = "crash_on"
label = "Crash on"
type = "text"
default = ""

[[setting]]
key = "slow_ms"
label = "Wait first (ms)"
type = "int"
default = 0
min = 0
max = 600000

[[setting]]
key = "garbage_on"
label = "Garbage on"
type = "text"
default = ""
"#
        ),
    )
    .unwrap();
}

fn timing() -> PluginTiming {
    PluginTiming {
        ping_every: Duration::from_millis(500),
        hung_minute: Duration::from_secs(2),
        first_rows: Duration::from_secs(2),
        all_rows: Duration::from_secs(10),
        restart_first: Duration::from_millis(200),
        restart_max: Duration::from_secs(1),
        crash_window: Duration::from_secs(600),
        crashes: 3,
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

struct Setup {
    dir: PathBuf,
    /// The plugins folder: where the plugin files are.
    files: PathBuf,
    folders: Folders,
    channel: String,
    timing: PluginTiming,
}

impl Setup {
    /// Settings that let this test program connect; the test plugin's file
    /// in the plugins folder, enabled when `on`.
    fn new(name: &str, network: &str, on: bool) -> Self {
        Self::in_dir(test_dir(&format!("plugins-{name}")), name, network, on)
    }

    fn in_dir(dir: PathBuf, name: &str, network: &str, on: bool) -> Self {
        let folders = Folders::under(&dir.join("data"));
        let files = dir.join("plugins");
        plugin_file(&files, FOLDER, network);
        fs::create_dir_all(&folders.settings).unwrap();
        let (mut file, _) = SettingsFile::load(&folders.settings_file());
        let mut s = Settings {
            ..Settings::default()
        };
        s.plugins.insert(
            FOLDER.into(),
            PluginConf {
                on,
                ..PluginConf::default()
            },
        );
        file.settings = s;
        file.save().unwrap();
        let channel = if cfg!(windows) {
            format!(
                r"\\.\pipe\CenterSearch-test-plugins-{name}-{}",
                std::process::id()
            )
        } else {
            dir.join("tray.sock").display().to_string()
        };
        Self {
            dir,
            files,
            folders,
            channel,
            timing: timing(),
        }
    }

    /// What the service logged so far.
    fn logged(&self) -> String {
        let logs = fs::read_dir(self.folders.logs.as_ref().unwrap()).unwrap();
        logs.flatten()
            .map(|f| fs::read_to_string(f.path()).unwrap_or_default())
            .collect()
    }

    fn wait_for_log(&self, what: &str) {
        let start = Instant::now();
        while !self.logged().contains(what) {
            assert!(start.elapsed() < WAIT, "not logged: {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn start(&self, rights: Rights) -> (Service, ShowLog) {
        let logs = self.folders.logs.clone().unwrap();
        let svc = Service::start(Config {
            folders: self.folders.clone(),
            secure_folders: false,
            channel: self.channel.clone(),
            tray_program: channel::current_program().unwrap(),
            drives: Box::new(NoDrives),
            log: Log::to_folder(&logs),
            timing: Timing::default(),
            network: std::sync::Arc::new(service::SystemNetwork),
            access: None,
            on_stop_request: None,
            plugins: PluginConfig {
                rights,
                timing: self.timing.clone(),
                files: self.files.clone(),
                ..PluginConfig::default()
            },
            peers: service::PeerConfig::default(),
        })
        .unwrap();
        (svc, ShowLog(logs))
    }
}

/// The test program as the tray app.
struct Tray {
    link: Framed<ServiceReply>,
    next_id: u64,
    notices: Vec<Notice>,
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
                notices: Vec::new(),
            },
            other => panic!("not accepted: {other:?}"),
        }
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// The next answer that is not a notice; notices are kept.
    fn answer(&mut self) -> ServiceReply {
        loop {
            match self.link.wait(WAIT).expect("an answer") {
                ServiceReply::Notice(n) => self.notices.push(n),
                r => return r,
            }
        }
    }

    /// Everything answered to one search, up to its AllDone, and how long
    /// that took.
    fn search(&mut self, text: &str) -> (Vec<ServiceReply>, Duration) {
        let id = self.id();
        let start = Instant::now();
        self.link
            .send(&TrayRequest::Query(Query {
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
        let mut out = Vec::new();
        loop {
            let r = self.answer();
            let end = matches!(r, ServiceReply::AllDone { query } if query == id);
            out.push(r);
            if end {
                return (out, start.elapsed());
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

    fn plugins(&mut self) -> Vec<PluginStatus> {
        let id = self.id();
        self.link.send(&TrayRequest::Status { id }).unwrap();
        match self.answer() {
            ServiceReply::Status(s) if s.id == id => s.plugins,
            other => panic!("not a status: {other:?}"),
        }
    }

    fn state(&mut self) -> Option<PluginState> {
        self.plugins()
            .into_iter()
            .find(|p| p.folder == FOLDER)
            .map(|p| p.state)
    }

    fn wait_for(&mut self, what: &str, test: impl Fn(&PluginState) -> bool) {
        let start = Instant::now();
        loop {
            let state = self.state();
            if state.as_ref().is_some_and(&test) {
                return;
            }
            assert!(start.elapsed() < WAIT, "{what}: still {state:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn running(&mut self) {
        self.wait_for("running", |s| *s == PluginState::Running);
    }

    fn set(&mut self, key: &str, value: SettingValue) {
        self.command(|id| TrayRequest::SetPluginSetting {
            id,
            plugin: FOLDER.into(),
            setting: Setting {
                key: key.into(),
                value,
            },
        })
        .unwrap();
    }
}

/// The plugin's rows of a search's answers, and whether its part ended.
/// Asks for the plugins until `test` holds.
fn wait_for_plugins(
    tray: &mut Tray,
    what: &str,
    test: impl Fn(&[PluginStatus]) -> bool,
) -> Vec<PluginStatus> {
    let start = Instant::now();
    loop {
        let plugins = tray.plugins();
        if test(&plugins) {
            return plugins;
        }
        assert!(start.elapsed() < WAIT, "not {what}: {plugins:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The test plugin's program in a staged plugin folder.
fn test_plugin_in(staged: &Path) -> PathBuf {
    staged.join(test_plugin().file_name().unwrap())
}

fn plugin_rows(replies: &[ServiceReply]) -> (Vec<String>, bool) {
    let mut rows = Vec::new();
    let mut done = false;
    for r in replies {
        match r {
            ServiceReply::Results(Results {
                source: Source::Plugin { name },
                rows: got,
                ..
            }) if name == "Test plugin" => rows.extend(got.iter().map(|r| r.name.clone())),
            ServiceReply::SourceDone {
                source: Source::Plugin { name },
                ..
            } if name == "Test plugin" => done = true,
            _ => {}
        }
    }
    (rows, done)
}

fn one_row(tray: &mut Tray, text: &str) -> String {
    let (replies, _) = tray.search(text);
    let (rows, done) = plugin_rows(&replies);
    assert!(done, "{text}: no SourceDone in {replies:?}");
    assert_eq!(rows.len(), 1, "{text}: {rows:?}");
    rows.into_iter().next().unwrap()
}

/// A search gets the name rows first, then the plugin's rows under its
/// name, its SourceDone and the search's AllDone.
#[test]
fn search_returns_plugin_rows_after_name_rows() {
    let setup = Setup::new("search", "none", true);
    let (_svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.running();

    let (replies, took) = tray.search("title 0001");
    let first_local = replies.iter().position(|r| {
        matches!(
            r,
            ServiceReply::Results(Results {
                source: Source::Local,
                ..
            })
        )
    });
    let first_plugin = replies.iter().position(|r| {
        matches!(
            r,
            ServiceReply::Results(Results {
                source: Source::Plugin { .. },
                ..
            })
        )
    });
    assert!(
        first_local.is_some() && first_local < first_plugin,
        "{replies:?}"
    );
    let (rows, done) = plugin_rows(&replies);
    assert!(done);
    let want: Vec<String> = (10..20).map(|i| format!("title {i:05}")).collect();
    assert_eq!(rows, want);
    println!("search answered in {:.0} ms", took.as_secs_f64() * 1000.0);

    // At most 100 rows, of the 10,000 that match.
    let (replies, _) = tray.search("title");
    assert_eq!(plugin_rows(&replies).0.len(), 100);

    // The same text again (a refresh, another order) does not ask the
    // plugins again: the window keeps their rows.
    let (replies, _) = tray.search("title");
    assert!(plugin_rows(&replies).0.is_empty(), "{replies:?}");

    // The plugin starts in its data folder.
    let here = PathBuf::from(one_row(&mut tray, "where"));
    assert_eq!(
        fs::canonicalize(here).unwrap(),
        fs::canonicalize(setup.folders.data.join("plugin-data").join(FOLDER)).unwrap()
    );
}

/// A search does not wait for a plugin that answers late: it ends at 2 s.
/// The plugin goes on running and answers the next one.
#[test]
fn a_search_ends_without_a_late_plugin_which_goes_on_running() {
    let setup = Setup::new("slow", "none", true);
    let (_svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.running();
    tray.set("slow_ms", SettingValue::Int(3000));

    let (replies, took) = tray.search("title 0001");
    let (rows, done) = plugin_rows(&replies);
    assert!(rows.is_empty() && done, "{replies:?}");
    assert!(
        took >= Duration::from_millis(1900) && took < Duration::from_secs(4),
        "took {took:?}"
    );
    // The name rows were there at once.
    assert!(matches!(
        replies.first(),
        Some(ServiceReply::Results(Results {
            source: Source::Local,
            ..
        }))
    ));
    tray.set("slow_ms", SettingValue::Int(0));
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(plugin_rows(&tray.search("title 0002").0).0.len(), 10);
    assert_eq!(tray.state(), Some(PluginState::Running));
    let logged = setup.logged();
    assert_eq!(logged.matches("plugin Test plugin started").count(), 1);
}

/// A plugin that stands still on a search is started again, as often as it
/// happens, and never disabled for it.
#[test]
fn a_plugin_that_stands_still_is_started_again_and_never_disabled() {
    let mut setup = Setup::new("hung", "none", true);
    // Ten of its minutes: two seconds.
    setup.timing.hung_minute = Duration::from_millis(200);
    let (_svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.running();
    tray.set("slow_ms", SettingValue::Int(600_000));
    for round in 1..=4 {
        tray.search(&format!("title 000{round}"));
        let start = Instant::now();
        while setup.logged().matches("stood still").count() < round {
            assert!(start.elapsed() < WAIT, "round {round}: not started again");
            std::thread::sleep(Duration::from_millis(50));
        }
        tray.running();
    }
    let p = tray.plugins().remove(0);
    assert!(p.on && p.reason.is_empty(), "{p:?}");
    // It rests: without work no time counts.
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(setup.logged().matches("stood still").count(), 4);
}

/// A plugin that takes long to start is waited for.
#[test]
fn a_slow_start_is_waited_for() {
    let setup = Setup::new("slow-start", "none", true);
    let staged = setup.dir.join("slow-start");
    plugin_folder(&staged, "none");
    fs::write(staged.join("start"), "8000").unwrap();
    plugin_file::pack(&staged, &setup.files.join("test.csplugin")).unwrap();
    let (_svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.running();
    let logged = setup.logged();
    assert!(!logged.contains("stopped"), "{logged}");
    assert_eq!(plugin_rows(&tray.search("title 0001").0).0.len(), 10);
}

/// A plugin that cannot be started now is tried again, each time after
/// twice the wait, and stays enabled.
#[test]
fn a_failed_start_is_tried_again_with_growing_waits() {
    let setup = Setup::new("no-start", "none", true);
    let staged = setup.dir.join("no-start");
    plugin_folder(&staged, "none");
    // Not a program for Windows; on Linux one for an interpreter that is not
    // there, as any other text would be run by the shell.
    fs::write(test_plugin_in(&staged), "#!/no/interpreter\n").unwrap();
    plugin_file::pack(&staged, &setup.files.join("test.csplugin")).unwrap();
    let (_svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    for wait in ["200ms", "400ms", "800ms", "1s"] {
        setup.wait_for_log(&format!("tried again in {wait}"));
    }
    let p = tray.plugins().remove(0);
    assert!(
        p.on && p.reason.is_empty() && p.activity.starts_with("Could not start, trying again: "),
        "{p:?}"
    );
    plugin_file(&setup.files, FOLDER, "none");
    tray.running();
}

/// Two plugins with the same display name are told apart by their folder:
/// each has its own rows and its own SourceDone.
#[test]
fn plugins_with_one_name_are_told_apart() {
    const TWIN: &str = "test-plugin-twin";
    let setup = Setup::new("twins", "none", true);
    plugin_file(&setup.files, TWIN, "none");
    let (mut file, _) = SettingsFile::load(&setup.folders.settings_file());
    file.settings.plugins.insert(
        TWIN.into(),
        PluginConf {
            on: true,
            ..PluginConf::default()
        },
    );
    file.save().unwrap();
    let (_svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    let start = Instant::now();
    while !tray
        .plugins()
        .iter()
        .all(|p| p.state == PluginState::Running)
    {
        assert!(start.elapsed() < WAIT, "{:?}", tray.plugins());
        std::thread::sleep(Duration::from_millis(50));
    }

    let (replies, _) = tray.search("title 0001");
    let mut rows: BTreeMap<String, usize> = BTreeMap::new();
    let mut done = Vec::new();
    for r in &replies {
        match r {
            ServiceReply::Results(Results {
                source: Source::Plugin { name },
                rows: got,
                ..
            }) => *rows.entry(name.clone()).or_default() += got.len(),
            ServiceReply::SourceDone {
                source: Source::Plugin { name },
                ..
            } => done.push(name.clone()),
            _ => {}
        }
    }
    let both = vec![
        format!("Test plugin ({FOLDER})"),
        format!("Test plugin ({TWIN})"),
    ];
    assert_eq!(
        rows.keys().cloned().collect::<Vec<_>>(),
        both,
        "{replies:?}"
    );
    assert!(rows.values().all(|n| *n == 10), "{rows:?}");
    done.sort();
    assert_eq!(done, both);
}

/// More rows asked for while the plugins answer do not end the search:
/// its one `AllDone` comes after the plugin's rows.
#[test]
fn more_rows_do_not_end_the_plugins_search() {
    let setup = Setup::new("more", "none", true);
    let (_svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.running();
    tray.set("slow_ms", SettingValue::Int(500));

    let id = tray.id();
    tray.link
        .send(&TrayRequest::Query(Query {
            id,
            text: "title".into(),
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
    tray.link
        .send(&TrayRequest::MoreRows {
            query: id,
            rows: RowRange { start: 0, end: 100 },
        })
        .unwrap();
    let mut replies = Vec::new();
    loop {
        let r = tray.answer();
        let end = matches!(r, ServiceReply::AllDone { query } if query == id);
        replies.push(r);
        if end {
            break;
        }
    }
    let (rows, done) = plugin_rows(&replies);
    assert!(!rows.is_empty() && done, "{replies:?}");
}

/// A crash is followed by a restart; the third within the window turns the
/// plugin off, with a notice; turning it on starts it afresh.
#[test]
fn crashes_restart_then_turn_off() {
    let setup = Setup::new("crash", "none", true);
    let (_svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.running();
    // Each round searches another text: plugins are asked once per text
    // on a connection.
    for round in 1..=3 {
        let text = format!("boom {round}");
        tray.set("crash_on", SettingValue::Text(text.clone()));
        let (replies, _) = tray.search(&text);
        let (rows, done) = plugin_rows(&replies);
        assert!(rows.is_empty() && done, "round {round}: {replies:?}");
        if round < 3 {
            tray.wait_for("restarting", |s| *s == PluginState::Restarting);
            tray.running();
        }
    }
    tray.wait_for("turned off", |s| matches!(s, PluginState::TurnedOff { .. }));
    // A plugin that cannot run is disabled, and its row says why; that is
    // saved.
    let start = Instant::now();
    while tray.plugins()[0].on {
        assert!(start.elapsed() < WAIT, "still enabled");
        std::thread::sleep(Duration::from_millis(50));
    }
    let p = tray.plugins().remove(0);
    assert!(p.reason.starts_with("It stopped 3 times"), "{p:?}");
    assert!(p.activity.is_empty(), "{p:?}");
    let (file, _) = SettingsFile::load(&setup.folders.settings_file());
    let saved = &file.settings.plugins[FOLDER];
    assert!(!saved.on && saved.reason == p.reason, "{saved:?}");
    // The notice arrives with the next answers.
    let start = Instant::now();
    while !tray
        .notices
        .iter()
        .any(|n| matches!(n, Notice::WorkerDisabled { worker, .. } if worker == "Test plugin"))
    {
        assert!(start.elapsed() < WAIT, "no notice: {:?}", tray.notices);
        tray.plugins();
        std::thread::sleep(Duration::from_millis(50));
    }
    // A search does not wait for a plugin that is off.
    let (replies, _) = tray.search("title 0001");
    assert_eq!(plugin_rows(&replies), (Vec::new(), false));

    tray.command(|id| TrayRequest::SetPluginOn {
        id,
        plugin: FOLDER.into(),
        on: true,
    })
    .unwrap();
    tray.running();
    assert_eq!(plugin_rows(&tray.search("title 0001").0).0.len(), 10);
}

/// Bytes that are no message stop the plugin; it is started again.
#[test]
fn bad_message_stops_the_plugin() {
    let setup = Setup::new("garbage", "none", true);
    let (_svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.running();
    tray.set("garbage_on", SettingValue::Text("junk".into()));

    let (replies, _) = tray.search("junk");
    assert!(plugin_rows(&replies).1, "{replies:?}");
    tray.wait_for("restarting", |s| *s == PluginState::Restarting);
    tray.running();
}

/// A plugin file put in the plugins folder is found, disabled; enabled
/// it answers; changed, it is read again; taken away, the plugin stops
/// and is gone. Settings are refused when they do not fit.
#[test]
fn a_plugin_file_is_found_and_a_removed_one_stops() {
    let setup = Setup::new("found", "none", false);
    fs::remove_file(setup.files.join("test.csplugin")).unwrap();
    let (_svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    assert!(tray.plugins().is_empty());

    let file = plugin_file(&setup.files, "Other-Plugin", "none");
    // A look at the folder while the file is still written sees no
    // plugin file yet; the next one reads it whole.
    let found = wait_for_plugins(&mut tray, "found", |p| {
        p.len() == 1 && p[0].reason.is_empty()
    });
    let p = &found[0];
    assert_eq!(
        (p.folder.as_str(), p.file.as_str(), p.name.as_str(), p.on),
        (
            "other-plugin",
            "Other-Plugin.csplugin",
            "Test plugin",
            false
        )
    );
    assert_eq!((&p.state, p.reason.as_str()), (&PluginState::Off, ""));
    // A setting outside its bounds, or one it does not have, is refused.
    let refused = tray.command(|id| TrayRequest::SetPluginSetting {
        id,
        plugin: "other-plugin".into(),
        setting: Setting {
            key: "slow_ms".into(),
            value: SettingValue::Int(-1),
        },
    });
    assert!(refused.is_err());
    let refused = tray.command(|id| TrayRequest::SetPluginSetting {
        id,
        plugin: "other-plugin".into(),
        setting: Setting {
            key: "nothing".into(),
            value: SettingValue::Int(1),
        },
    });
    assert!(refused.is_err());

    tray.command(|id| TrayRequest::SetPluginOn {
        id,
        plugin: "other-plugin".into(),
        on: true,
    })
    .unwrap();
    let running = wait_for_plugins(&mut tray, "running", |p| {
        p.first().is_some_and(|p| p.state == PluginState::Running)
    });
    assert_eq!(running[0].activity, "Idle");
    assert_eq!(plugin_rows(&tray.search("title 0001").0).0.len(), 10);

    // The file changed: the plugin is read again and stays enabled.
    std::thread::sleep(Duration::from_millis(50));
    plugin_file(&setup.files, "Other-Plugin", "local");
    // It is out of the list while its changed file is unpacked.
    wait_for_plugins(&mut tray, "read again", |p| {
        p.first()
            .is_some_and(|p| p.network == NetworkAccess::Local && p.state == PluginState::Running)
    });
    assert_eq!(plugin_rows(&tray.search("title 0003").0).0.len(), 10);

    fs::remove_file(&file).unwrap();
    wait_for_plugins(&mut tray, "gone", |p| p.is_empty());
    // Its settings go with it, a moment after the plugin itself.
    let start = Instant::now();
    loop {
        let (saved, _) = SettingsFile::load(&setup.folders.settings_file());
        if !saved.settings.plugins.contains_key("other-plugin") {
            break;
        }
        assert!(start.elapsed() < WAIT, "its settings are still saved");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!setup.folders.data.join("plugins/other-plugin").exists());
    assert!(!setup.folders.data.join("plugin-data/other-plugin").exists());
    assert_eq!(
        plugin_rows(&tray.search("title 0002").0),
        (Vec::new(), false)
    );
}

/// A file in the plugins folder that is no plugin is listed, disabled,
/// with the reason; it cannot be enabled. Other files are passed over.
#[test]
fn a_plugin_file_that_cannot_run_is_disabled_and_says_why() {
    let setup = Setup::new("broken", "none", false);
    fs::write(setup.files.join("notes.txt"), "not a plugin").unwrap();
    fs::write(setup.files.join("junk.csplugin"), "not a zip").unwrap();
    // A plugin made for another version of CenterSearch.
    let staged = setup.dir.join("old");
    plugin_folder(&staged, "none");
    let toml = fs::read_to_string(staged.join("plugin.toml")).unwrap();
    fs::write(
        staged.join("plugin.toml"),
        toml.replace("protocol = 6", "protocol = 5"),
    )
    .unwrap();
    plugin_file::pack(&staged, &setup.files.join("old.csplugin")).unwrap();
    // A plugin whose program is not in the file.
    let staged = setup.dir.join("empty");
    plugin_folder(&staged, "none");
    fs::remove_file(test_plugin_in(&staged)).unwrap();
    plugin_file::pack(&staged, &setup.files.join("empty.csplugin")).unwrap();

    let (_svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    let plugins = tray.plugins();
    let names: Vec<&str> = plugins.iter().map(|p| p.folder.as_str()).collect();
    assert_eq!(names, ["empty", "junk", "old", "test"]);
    for (plugin, reason) in [
        ("empty", "is missing from the plugin file"),
        ("junk", "plugin file"),
        ("old", "made for another version of CenterSearch"),
    ] {
        let p = plugins.iter().find(|p| p.folder == plugin).unwrap();
        assert!(!p.on && p.reason.contains(reason), "{p:?}");
        let refused = tray.command(|id| TrayRequest::SetPluginOn {
            id,
            plugin: plugin.into(),
            on: true,
        });
        assert!(refused.is_err_and(|e| e.contains(reason)), "{plugin}");
    }
    let good = plugins.iter().find(|p| p.folder == "test").unwrap();
    assert!(!good.on && good.reason.is_empty(), "{good:?}");
}

/// A plugin with restricted rights writes nowhere, and with
/// `network = "none"` reaches nothing.
fn restricted(network: &str) -> (Service, ShowLog, Tray, PathBuf) {
    let name = format!("restricted-{network}");
    let setup = Setup::in_dir(restricted_dir(&name), &name, network, true);
    let (svc, log) = setup.start(Rights::Restricted);
    let mut tray = Tray::connect(&setup.channel);
    tray.running();
    let p = tray.plugins().remove(0);
    println!("network {network}, enforced: {}", p.network_enforced);

    let here = PathBuf::from(one_row(&mut tray, "where"));
    assert_eq!(
        fs::canonicalize(here).unwrap(),
        fs::canonicalize(setup.folders.data.join("plugin-data").join(FOLDER)).unwrap()
    );
    for outside in [
        setup
            .folders
            .data
            .join("plugin-data")
            .join(FOLDER)
            .join("inside.txt"),
        setup.folders.data.join("outside.txt"),
        setup
            .folders
            .data
            .join("plugins")
            .join(FOLDER)
            .join("outside.txt"),
        setup.dir.join("outside.txt"),
    ] {
        let said = one_row(&mut tray, &format!("write {}", outside.display()));
        assert!(
            said.starts_with("not written"),
            "{}: {said}",
            outside.display()
        );
        assert!(!outside.exists());
    }
    (svc, log, tray, setup.files.clone())
}

/// Takes the test plugin's file away, which removes the plugin with its
/// AppContainer profile on Windows.
fn remove_test_plugin(tray: &mut Tray, files: &Path) {
    fs::remove_file(files.join(format!("{FOLDER}.csplugin"))).unwrap();
    wait_for_plugins(tray, "gone", |p| p.is_empty());
}

#[test]
#[ignore = "test VMs only: Windows as the system account, Linux as root"]
fn restricted_none_reaches_nothing() {
    let (_svc, _log, mut tray, files) = restricted("none");
    assert!(tray.plugins()[0].network_enforced);
    for target in ["192.168.77.1:445", "1.1.1.1:443"] {
        let said = one_row(&mut tray, &format!("reach {target}"));
        assert!(said.starts_with("not reached"), "{target}: {said}");
    }
    #[cfg(target_os = "linux")]
    {
        let socket = files.join("open-to-all.sock");
        let _service = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let all = std::os::unix::fs::PermissionsExt::from_mode(0o777);
        fs::set_permissions(&socket, all).unwrap();
        let said = one_row(&mut tray, &format!("service {}", socket.display()));
        assert!(said.starts_with("not reached"), "{said}");
        fs::remove_file(&socket).unwrap();
    }
    remove_test_plugin(&mut tray, &files);
}

#[cfg(windows)]
#[test]
#[ignore = "Windows test VM only, as the system account"]
fn restricted_local_reaches_the_share() {
    let (_svc, _log, mut tray, files) = restricted("local");
    assert!(tray.plugins()[0].network_enforced);
    assert_eq!(one_row(&mut tray, "reach 192.168.77.1:445"), "reached");
    remove_test_plugin(&mut tray, &files);
}
