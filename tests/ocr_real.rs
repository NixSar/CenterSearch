//! The real service with the real OCR plugin file, started with the
//! rights a release gives a plugin, on the OCR test files (`ocr` in the
//! small test folder): every file is read, its text is stored encrypted,
//! searches find the files by their text, and a paired machine gets them
//! only after it gave the password. The same with the real Documents
//! plugin and documents the test writes.
//!
//! Needs the plugin files `ocr.csplugin` and `documents.csplugin` in
//! `target/release/plugins` and the OCR test files, which
//! `cargo test -p ai-ocr --release --lib -- --ignored` makes. Run with
//! `cargo test -p centersearch-tests --release --test ocr_real -- --ignored --nocapture`.

use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use centersearch_tests::ocr_flow::{self, Client, INVOICE, INVOICES, PASSWORD};
use centersearch_tests::{small, test_dir};
use core_protocol::images::{Password, Protection};
use core_protocol::message::TrayRequest;
use fs_generic::{DriveId, DriveInfo, DriveSource};
use media_db::{MediaDb, Secret};
use service::settings::Source;
use service::{
    Config, Folders, Log, PeerConfig, PluginConfig, PluginTiming, Rights, Service, Settings,
    SettingsFile, Timing,
};

const SERIAL: u64 = 0x0C12;
const WAIT: Duration = Duration::from_secs(1800);

struct Drives(Vec<DriveInfo>);

impl DriveSource for Drives {
    fn drives(&mut self) -> Vec<DriveInfo> {
        self.0.clone()
    }
}

/// A plugin file the pack script made, in one of the folders above this
/// test program.
fn plugin_file(name: &str) -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .map(|d| d.join("release").join("plugins").join(name))
        .find(|p| p.is_file())
        .expect("the plugin file is missing: run the pack script first")
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found
}

/// A service in its own data folder, as a machine of that name on this
/// computer only. `files`: the folder that stands in for its drive.
fn machine(
    name: &'static str,
    files: Option<&Path>,
    plugins: PathBuf,
) -> (Service, String, Folders) {
    let dir = test_dir(&format!("ocr-real-{name}"));
    let folders = Folders::under(&dir.join("data"));
    fs::create_dir_all(&folders.settings).unwrap();
    let (mut file, _) = SettingsFile::load(&folders.settings_file());
    file.settings = Settings {
        peers_on: true,
        sources: files
            .iter()
            .map(|_| Source {
                volume: 1,
                drive: format!("{SERIAL}-{}", 1u64 << 30),
                ..Source::default()
            })
            .collect(),
        ..Settings::default()
    };
    file.save().unwrap();
    let channel = if cfg!(windows) {
        format!(
            r"\\.\pipe\CenterSearch-test-ocr-real-{name}-{}",
            std::process::id()
        )
    } else {
        dir.join("tray.sock").display().to_string()
    };
    let drives = files
        .iter()
        .map(|root| DriveInfo {
            root: root.to_path_buf(),
            id: DriveId {
                serial: SERIAL,
                size: 1 << 30,
            },
            file_system: "exFAT".into(),
            removable: true,
        })
        .collect();
    let svc = Service::start(Config {
        folders: folders.clone(),
        secure_folders: false,
        channel: channel.clone(),
        tray_program: channel::current_program().unwrap(),
        drives: Box::new(Drives(drives)),
        log: Log::to_folder(folders.logs.as_ref().unwrap()),
        timing: Timing::default(),
        network: std::sync::Arc::new(service::SystemNetwork),
        access: None,
        on_stop_request: None,
        plugins: PluginConfig {
            rights: Rights::Restricted,
            timing: PluginTiming::default(),
            files: plugins,
            ..PluginConfig::default()
        },
        peers: PeerConfig {
            bind: Ipv4Addr::LOCALHOST.into(),
            port: Some(0),
            announce: false,
            name: Some(name.into()),
        },
    })
    .unwrap();
    (svc, channel, folders)
}

#[test]
#[ignore = "needs the built documents.csplugin"]
fn the_real_documents_plugin_reads_documents_and_search_finds_their_text() {
    documents_are_read("documents");
}

#[test]
#[ignore = "needs the built documents.csplugin; every core is busy for 30 s"]
fn the_documents_plugin_starts_and_works_while_every_core_is_busy() {
    let until = Instant::now() + Duration::from_secs(30);
    let cores = std::thread::available_parallelism().unwrap().get();
    let busy: Vec<_> = (0..cores)
        .map(|_| {
            std::thread::spawn(move || {
                while Instant::now() < until {
                    std::hint::spin_loop();
                }
            })
        })
        .collect();
    let folders = documents_are_read("documents-busy");
    for core in busy {
        core.join().unwrap();
    }

    let logs = files_under(folders.logs.as_ref().unwrap());
    let log: String = logs
        .iter()
        .map(|f| fs::read_to_string(f).unwrap())
        .collect();
    assert_eq!(log.matches("plugin Documents started").count(), 1, "{log}");
}

/// Has the real Documents plugin read documents on a machine of that name
/// and searches their text. The plugin stays enabled throughout.
fn documents_are_read(name: &'static str) -> Folders {
    let drive = test_dir(&format!("{name}-real"));
    let folder = ocr_flow::write_documents(&drive.join("ocr"));
    let plugins = test_dir(&format!("{name}-real-plugins"));
    let file = "documents.csplugin";
    fs::copy(plugin_file(file), plugins.join(file)).unwrap();
    let (svc, channel, folders) = machine(name, Some(&drive), plugins);
    let mut client = Client::connect(&channel);
    client
        .command(|id| TrayRequest::SetImageProtection {
            id,
            kind: Protection::Password,
            password: Password(PASSWORD.into()),
            key_file: String::new(),
            old_password: Password::default(),
        })
        .unwrap();
    ocr_flow::documents(&mut client, &folder, Duration::from_secs(180));
    drop(client);
    svc.stop();
    folders
}

#[test]
#[ignore = "needs the built ocr.csplugin and the OCR test files"]
fn the_installed_kind_of_ocr_plugin_reads_every_test_file_and_search_finds_their_text() {
    let files_dir = small().join("ocr");
    ocr_flow::write_accents_pdf(&files_dir);
    let files = files_under(&files_dir);
    assert!(files.len() >= 19, "the test files are missing: {files:?}");
    let plugins = test_dir("ocr-real-plugins");
    fs::copy(plugin_file("ocr.csplugin"), plugins.join("ocr.csplugin")).unwrap();
    let (svc, channel, folders) = machine("a", Some(&files_dir), plugins);
    let mut client = Client::connect(&channel);

    let activity = ocr_flow::read_all(&mut client, files.len(), WAIT);
    println!("{activity}");
    assert!(
        activity.starts_with(&format!("Done: {} files", files.len())),
        "{activity}"
    );
    ocr_flow::searches(&mut client);

    // Another machine, paired: by name only until it gave the password.
    let (svc_b, channel_b, _) = machine("b", None, test_dir("ocr-real-no-plugins"));
    let mut client_b = Client::connect(&channel_b);
    let (key_a, port_a) = svc.peer_node(|n| (n.public_key(), n.port())).unwrap();
    let key_b = svc_b.peer_node(|n| n.public_key()).unwrap();
    svc.peer_node(|n| n.add_peer("b", &key_b).unwrap());
    svc_b.peer_node(|n| {
        n.add_peer("a", &key_a).unwrap();
        n.add_seen("a", (Ipv4Addr::LOCALHOST, port_a).into(), &key_a);
    });
    let send = |client: &mut Client, password: &str| {
        client.command(|id| TrayRequest::SendTextKey {
            id,
            machine: "a".into(),
            password: Password(password.into()),
            key_file: String::new(),
        })
    };
    assert!(client_b.search("invoice number 2048").1.is_empty());
    assert_eq!(
        client_b.search("text-0").1,
        [("text-0.png".to_owned(), None)]
    );
    let refused = send(&mut client_b, "not the password").unwrap_err();
    println!("a wrong password: {refused}");
    assert!(client_b.search("invoice number 2048").1.is_empty());
    std::thread::sleep(Duration::from_millis(1100));
    send(&mut client_b, PASSWORD).unwrap();
    let theirs = client_b.search("invoice number 2048").1;
    println!("the paired machine gets: {theirs:?}");
    for name in INVOICES {
        let row = theirs.iter().find(|r| r.0 == name);
        let line = row.and_then(|r| r.1.as_deref()).unwrap_or_default();
        assert!(
            line.contains("[Invoice] [number] [2048]"),
            "{name}: {theirs:?}"
        );
    }
    drop((client, client_b));
    svc_b.stop();
    svc.stop();

    // What was read is in the store: opened by the password together with
    // the key store's key, and by neither alone.
    let (db, _) = MediaDb::open(&folders.data).unwrap();
    assert!(!db.unlock(&Secret::password(PASSWORD)).unwrap());
    let key = service::store_key_in(&folders.data).unwrap();
    assert!(
        db.unlock(&Secret::password(PASSWORD).with_store(key))
            .unwrap()
    );
    let text = |file: &Path| {
        let path = file.display().to_string();
        let id = db.id_of(&path).unwrap().expect("the file is known");
        db.text(id).unwrap().expect("its text is stored").text
    };
    for file in &files {
        let read = text(file);
        let name = file.file_name().unwrap().to_string_lossy();
        if INVOICES.contains(&name.as_ref()) {
            assert!(read.contains(INVOICE), "{name}: {read}");
        }
    }
    drop(db);
    let stored = fs::read(folders.data.join(media_db::FILE)).unwrap();
    assert!(!stored.windows(14).any(|w| w == b"Invoice number"));
}
