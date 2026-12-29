//! The access service and its client over a real channel, in one program.
#![cfg(target_os = "linux")]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use access::client::Access;
use access::key::{OwnKey, new_key};
use access::server::Server;
use channel::Listener;
use fs_generic::{Config, Event, Indexer, Names, Place, Report, Watching};
use index_store::{Index, VolumeId, VolumeInfo};

/// A folder on a disk; a temporary one of the system may be in memory.
fn folder(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("access-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("a").join("b")).unwrap();
    fs::write(dir.join("a").join("b").join("old.txt"), "12345").unwrap();
    dir
}

struct Running {
    name: String,
    allowed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<io::Result<()>>>,
}

impl Running {
    fn start(what: &str) -> Self {
        let file = format!("cs-access-{what}-{}", std::process::id());
        let name = std::env::temp_dir().join(file).display().to_string();
        let listener = Listener::bind(&name, channel::Callers::OwnAccount).unwrap();
        let (allowed, stop) = (Arc::new(AtomicBool::new(true)), Arc::default());
        let server = Server {
            system: PathBuf::from("/"),
            allows: Box::new({
                let allowed = allowed.clone();
                move |_| allowed.load(Ordering::Relaxed)
            }),
            vault: Box::new(OwnKey::new(&*new_key().unwrap()).unwrap()),
            start: Box::new(|_| Err(io::ErrorKind::Unsupported.into())),
            plugin: Box::new(|_, _, plugin| Ok(plugin.worker.then_some(plugin.job))),
            stop: Arc::clone(&stop),
        };
        let thread = Some(thread::spawn(move || server.run(&listener)));
        Self {
            name,
            allowed,
            stop,
            thread,
        }
    }

    fn client(&self) -> Access {
        Access::new(&self.name, channel::current_user().unwrap())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        Listener::wake(&self.name);
        self.thread.take().unwrap().join().unwrap().unwrap();
    }
}

fn place(root: &Path) -> Place {
    Place {
        root: root.to_path_buf(),
        excluded: Vec::new(),
        ignored: false,
    }
}

fn wait_for(what: &str, there: impl Fn() -> bool) {
    let start = Instant::now();
    while !there() {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_folder_is_listed_and_its_files_looked_at() {
    let (dir, service) = (folder("list"), Running::start("list"));
    let access = service.client();
    let place = place(&dir);
    let found = AtomicU64::new(0);
    let tell = |n| found.store(n, Ordering::Relaxed);
    let scan = access.list(&place, &dir, &tell, &|| false).unwrap();
    let mut names: Vec<_> = scan.entries.iter().map(|e| (&*e.name, e.size)).collect();
    names.sort_unstable();
    assert_eq!(names, [("a", 0), ("b", 0), ("old.txt", 5)]);
    assert!(!scan.lost);

    let old = dir.join("a").join("b").join("old.txt");
    let seen = access.look(&place, &old).unwrap();
    assert_eq!((&*seen.entry.name, seen.entry.size), ("old.txt", 5));
    assert!(!seen.entered);
    let gone = access.look(&place, &dir.join("none")).unwrap_err();
    assert_eq!(gone.kind(), io::ErrorKind::NotFound);
    assert!(access.look(&place, Path::new("/etc/passwd")).is_err());
    assert!(access.readable(&dir) && !access.readable(&old));

    let stopped = access.list(&place, &dir, &tell, &|| true).unwrap_err();
    assert_eq!(stopped.kind(), io::ErrorKind::Interrupted);
}

#[test]
fn a_plugin_is_started_or_its_user_is_not_signed_in() {
    let service = Running::start("plugin");
    let ask = |worker| {
        let plugin = access::proto::Plugin {
            program: PathBuf::new(),
            folder: PathBuf::new(),
            container: String::new(),
            network: core_protocol::message::NetworkAccess::None,
            environment: vec![0, 0],
            pipes: [0; 3],
            job: 7,
            worker,
        };
        service.client().plugin(plugin).unwrap()
    };
    assert_eq!((ask(true), ask(false)), (Some(7), None));
}

#[test]
fn an_indexer_follows_a_folder_through_the_service() {
    let (dir, service) = (folder("follow"), Running::start("follow"));
    let v = VolumeId(1);
    let index = Arc::new(Index::new());
    let info = VolumeInfo {
        id: v,
        root: dir.display().to_string(),
        separator: '/',
        label: String::new(),
        root_key: fs_generic::ROOT_KEY,
    };
    index.add_volume(info).unwrap();
    assert!(index.set_lookup(v, true));
    let config = Config {
        names: Some(Arc::new(service.client())),
        ..Config::default()
    };
    let indexer = Indexer::start(index.clone(), v, dir.clone(), config).unwrap();
    assert!(indexer.wait_ready(Duration::from_secs(20)));
    assert_eq!(indexer.stats().failure(), None);
    assert_eq!(index.len(), 3);
    fs::write(dir.join("a").join("new.txt"), "x").unwrap();
    wait_for("the new file", || {
        index.find_path(v, &["a", "new.txt"]).is_some()
    });
    fs::rename(dir.join("a"), dir.join("c")).unwrap();
    wait_for("the new name", || {
        index.find_path(v, &["c", "b", "old.txt"]).is_some() && index.find_path(v, &["a"]).is_none()
    });
    // Without the service the indexer stops, and its entries stay.
    drop(service);
    wait_for("the end", || indexer.stats().failure().is_some());
    assert_eq!(index.len(), 4);
}

#[test]
fn a_watch_ends_when_it_is_stopped() {
    let (dir, service) = (folder("watch"), Running::start("watch"));
    let access = service.client();
    let how = Watching {
        buffer_bytes: 1 << 16,
        relist_every: Duration::from_secs(300),
    };
    let stop = AtomicBool::new(false);
    let mut seen = Vec::new();
    let file = dir.join("a").join("new.txt");
    let mut tell = |report| match report {
        Report::Placed(placed) => {
            placed.unwrap();
            fs::write(&file, "x").unwrap();
        }
        Report::Event(event) => {
            stop.store(true, Ordering::Relaxed);
            seen.push(event);
        }
        _ => {}
    };
    let stopped = || stop.load(Ordering::Relaxed);
    access
        .watch(&place(&dir), &how, &mut tell, &stopped)
        .unwrap();
    assert!(seen.contains(&Event::Added("a/new.txt".into())), "{seen:?}");
}

#[test]
fn one_user_cannot_take_every_connection() {
    let service = Running::start("many");
    let silent: Vec<_> = (0..64)
        .map(|_| channel::connect(&service.name).unwrap())
        .collect();
    assert!(service.client().check().is_err());
    drop(silent);
    wait_for("a free place", || service.client().check().is_ok());
}

#[test]
fn a_user_not_on_the_list_and_another_program_get_nothing() {
    let (dir, service) = (folder("refused"), Running::start("refused"));
    let access = service.client();
    assert!(access.check().is_ok());
    let sealed = access.seal(b"key").unwrap();
    assert_eq!(access.unseal(&sealed).unwrap().0, b"key");

    let other = Access::new(&service.name, "4242");
    let refused = other.check().unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);

    service.allowed.store(false, Ordering::Relaxed);
    let refused = service.client().check().unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
    let listed = access.list(&place(&dir), &dir, &|_| (), &|| false);
    assert_eq!(listed.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
}
