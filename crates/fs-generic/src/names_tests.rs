use std::time::Instant;

use index_store::{Index, VolumeId, VolumeInfo};

use super::*;
use crate::Indexer;

/// Answers as the other program does, from the file system.
#[derive(Debug, Default)]
struct Other {
    /// How many folders were listed for the indexer.
    lists: AtomicU64,
    gone: AtomicBool,
}

impl Other {
    fn there(&self) -> io::Result<()> {
        match self.gone.load(Ordering::Relaxed) {
            true => Err(io::ErrorKind::BrokenPipe.into()),
            false => Ok(()),
        }
    }
}

impl Names for Other {
    fn list(
        &self,
        place: &Place,
        dir: &Path,
        found: &dyn Fn(u64),
        _stopped: &dyn Fn() -> bool,
    ) -> io::Result<Scan> {
        self.there()?;
        self.lists.fetch_add(1, Ordering::Relaxed);
        let keys = AtomicU64::new(1);
        let scan = place.list(Path::new("/"), dir, &keys, Arc::default());
        found(keys.into_inner() - 1);
        Ok(scan)
    }

    fn look(&self, place: &Place, path: &Path) -> io::Result<Seen> {
        self.there()?;
        place.look(path)
    }

    fn readable(&self, dir: &Path) -> bool {
        self.there().is_ok() && fs::read_dir(dir).is_ok()
    }

    fn watch(
        &self,
        place: &Place,
        how: &Watching,
        tell: &mut dyn FnMut(Report),
        stopped: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        self.there()?;
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let (tx, rx) = mpsc::channel();
            let stop = &stop;
            let watch = s.spawn(move || {
                let mut tell = |report| drop(tx.send(report));
                place.watch(Path::new("/"), how, &mut tell, stop)
            });
            while !stopped() && !watch.is_finished() {
                if let Ok(report) = rx.recv_timeout(Duration::from_millis(20)) {
                    tell(report);
                }
            }
            stop.store(true, Ordering::Relaxed);
            watch.join().unwrap()
        })
    }
}

const V: VolumeId = VolumeId(1);

fn wait_for(what: &str, there: impl Fn() -> bool) {
    let start = Instant::now();
    while !there() {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn started(dir: &Path, other: Arc<Other>) -> (Arc<Index>, Indexer) {
    let index = Arc::new(Index::new());
    let info = VolumeInfo {
        id: V,
        root: dir.to_string_lossy().into_owned(),
        separator: std::path::MAIN_SEPARATOR,
        label: String::new(),
        root_key: crate::ROOT_KEY,
    };
    index.add_volume(info).unwrap();
    assert!(index.set_lookup(V, true));
    let config = Config {
        names: Some(other),
        ..Config::default()
    };
    let indexer = Indexer::start(index.clone(), V, dir.to_path_buf(), config).unwrap();
    (index, indexer)
}

/// A folder beside the test program: the system's own temporary folder may
/// be in memory, with no drive behind it.
fn test_dir(name: &str) -> PathBuf {
    let program = std::env::current_exe().unwrap();
    let dir = program.with_file_name(format!("centersearch-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("a").join("b")).unwrap();
    fs::write(dir.join("a").join("b").join("old.txt"), "12345").unwrap();
    dir
}

#[test]
fn a_folder_is_listed_and_followed_through_another_program() {
    let dir = test_dir("names");
    let other = Arc::new(Other::default());
    let (index, indexer) = started(&dir, other.clone());
    assert!(indexer.wait_ready(Duration::from_secs(20)));
    assert_eq!(indexer.stats().failure(), None);
    assert!(index.find_path(V, &["a", "b", "old.txt"]).is_some());
    assert_eq!(index.len(), 3);

    // A folder new to the index comes with what it holds.
    let new = dir.join("a").join("new");
    fs::create_dir(&new).unwrap();
    fs::write(new.join("inside.txt"), "x").unwrap();
    wait_for("the new file", || {
        index.find_path(V, &["a", "new", "inside.txt"]).is_some()
    });
    assert!(other.lists.load(Ordering::Relaxed) > 1);
    fs::remove_dir_all(dir.join("a").join("b")).unwrap();
    wait_for("the removal", || index.find_path(V, &["a", "b"]).is_none());
    assert!(index.find_path(V, &["a", "new", "inside.txt"]).is_some());
    drop(indexer);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn without_the_other_program_the_indexer_stops_and_says_so() {
    let dir = test_dir("names-gone");
    let other = Arc::new(Other::default());
    other.gone.store(true, Ordering::Relaxed);
    let (index, indexer) = started(&dir, other);
    wait_for("the end", || indexer.stats().failure().is_some());
    assert!(index.is_empty());
    drop(indexer);
    fs::remove_dir_all(&dir).unwrap();
}
