//! Files that are elsewhere, shown as files of this computer (Linux).

#![cfg(target_os = "linux")]

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use fs_network::shown::{Content, Entry, Files, Shown};

const BIG: u64 = 100 * 1024 * 1024;

/// A made-up file of 100 MB and a folder with folders in it.
#[derive(Default)]
struct MadeUp {
    /// Bytes read so far.
    read: Arc<AtomicU64>,
}

fn byte(at: u64) -> u8 {
    (at ^ (at >> 8) ^ (at >> 16)) as u8
}

struct Bytes(u64, Arc<AtomicU64>);

impl Content for Bytes {
    fn read(&mut self, at: u64, len: u32) -> io::Result<Vec<u8>> {
        let end = (at + u64::from(len)).min(self.0);
        self.1.fetch_add(end.saturating_sub(at), Ordering::SeqCst);
        Ok((at..end).map(byte).collect())
    }
}

fn entry(name: &str, folder: bool, size: u64) -> Entry {
    Entry {
        name: name.into(),
        folder,
        size,
        modified: 1_580_702_706,
    }
}

impl Files for MadeUp {
    fn look(&self, path: &str) -> io::Result<Entry> {
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        let mut there = self.list(folder)?.into_iter();
        there
            .find(|e| e.name == name)
            .ok_or_else(|| io::Error::from_raw_os_error(2))
    }

    fn list(&self, path: &str) -> io::Result<Vec<Entry>> {
        Ok(match path {
            "" => vec![entry("big.bin", false, BIG), entry("folder", true, 0)],
            "folder" => vec![
                entry("a:b?.txt", false, 5000),
                entry("empty.txt", false, 0),
                entry("inner", true, 0),
                entry("nothing", true, 0),
            ],
            "folder/inner" => (0..3000)
                .map(|n| entry(&format!("č file {n}.txt"), false, n))
                .collect(),
            "folder/nothing" => Vec::new(),
            _ => return Err(io::Error::from_raw_os_error(2)),
        })
    }

    fn open(&self, path: &str) -> io::Result<Box<dyn Content>> {
        let size = self.look(path)?.size;
        Ok(Box::new(Bytes(size, self.read.clone())))
    }
}

fn point(name: &str) -> PathBuf {
    let user = fs::metadata("/proc/self").unwrap();
    let user = std::os::unix::fs::MetadataExt::uid(&user);
    PathBuf::from(format!("/run/user/{user}/cs-shown-{name}"))
}

#[test]
fn shown_files_are_read_like_any_others() {
    let made_up = MadeUp::default();
    let read = made_up.read.clone();
    let point = point("read");
    let shown = Shown::start(&point, Arc::new(made_up)).unwrap();

    let big = fs::metadata(point.join("big.bin")).unwrap();
    assert_eq!(big.len(), BIG);
    let modified = UNIX_EPOCH + Duration::from_secs(1_580_702_706);
    assert_eq!(big.modified().unwrap(), modified);
    let names = |path: &str| {
        let mut names: Vec<String> = fs::read_dir(point.join(path))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(""), ["big.bin", "folder"]);
    assert_eq!(names("folder/inner").len(), 3000);
    assert!(names("folder/nothing").is_empty());
    assert_eq!(read.load(Ordering::SeqCst), 0, "nothing is fetched yet");

    let bytes = fs::read(point.join("folder/a:b?.txt")).unwrap();
    assert!(bytes == (0..5000).map(byte).collect::<Vec<u8>>());
    assert!(fs::read(point.join("folder/empty.txt")).unwrap().is_empty());
    let bytes = fs::read(point.join("big.bin")).unwrap();
    assert!(bytes.len() as u64 == BIG && bytes.iter().zip(0..).all(|(b, at)| *b == byte(at)));

    let refused = |e: io::Error| assert_eq!(e.raw_os_error(), Some(30), "read only");
    refused(fs::write(point.join("big.bin"), "x").unwrap_err());
    refused(fs::write(point.join("new"), "x").unwrap_err());
    refused(fs::remove_file(point.join("big.bin")).unwrap_err());
    refused(fs::rename(point.join("big.bin"), point.join("b")).unwrap_err());
    assert!(fs::metadata(point.join("gone")).is_err());

    drop(shown);
    assert!(!point.exists());
}
