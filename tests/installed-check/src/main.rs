//! Talks to the installed CenterSearch service as the search window does:
//! turns indexing of the fixed drives on until the folder of OCR test files
//! given as the argument is found, then indexes that folder on its own,
//! enables the OCR plugin, waits until every file is read and searches their
//! text, and does the same with the Documents plugin and its own folder.
//! Ends with "PASS", or with what was
//! not as it should be and exit code 101.
//!
//! With `updated` as the second argument it looks, after an update of the
//! service, that everything read before is there and found, and that a file
//! in the system's temporary folder has left the index.
//!
//! With `ask` as the first argument it asks one question: see [`ask`].
//!
//! The installed service takes connections from its own search window
//! only, so the test copies this program over `centersearch-tray` in the
//! installed folder and runs it from there.

mod ask;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use centersearch_tests::ocr_flow::{self, Client};
use core_protocol::images::WorkKind;
use core_protocol::message::TrayRequest;

const INDEXED: Duration = Duration::from_secs(900);
const CONVERTED: Duration = Duration::from_secs(120);
/// They wait a minute after they were written.
const DOCUMENTS: Duration = Duration::from_secs(300);
const READ: Duration = Duration::from_secs(3600);
/// A file the test puts among the system's temporary files before the update.
const TEMPORARY: &str = "centersearch-temporary-check.txt";

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir)
        .expect("the folder of test files")
        .flatten()
    {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found
}

/// After an update of the service: what an earlier one read is there
/// without a file being read again, and it opened by itself.
fn updated(client: &mut Client, count: u64) {
    let start = Instant::now();
    let mut said = String::new();
    loop {
        let images = client.status().images;
        let work = images.work.iter().find(|w| w.task == WorkKind::Ocr);
        let done = work.map_or(0, |w| w.done);
        let line = format!(
            "locked {}, done {done}, {:?}",
            images.locked, images.notices
        );
        if line != said {
            println!("{:>6.1} s  {line}", start.elapsed().as_secs_f32());
            said = line;
        }
        let converting = images.notices.iter().any(|n| n.contains("converted"));
        if !images.locked && !converting && done > 0 {
            let waiting = work.map_or(0, |w| w.waiting);
            assert_eq!((done, waiting), (count, 0), "files are read again");
            break;
        }
        assert!(start.elapsed() < CONVERTED, "not converted");
        std::thread::sleep(Duration::from_millis(100));
    }
    while client.search("text-0.png").0.is_empty() {
        assert!(start.elapsed() < INDEXED, "the test files are not indexed");
        std::thread::sleep(Duration::from_secs(1));
    }
    // A temporary file an earlier version indexed leaves once its drive is
    // read again.
    println!("{TEMPORARY}: {:?}", client.search(TEMPORARY).0);
    while !client.search(TEMPORARY).0.is_empty() {
        assert!(start.elapsed() < INDEXED, "{TEMPORARY} is still indexed");
        std::thread::sleep(Duration::from_secs(1));
    }
    println!(
        "{:>6.1} s  {TEMPORARY} is gone",
        start.elapsed().as_secs_f32()
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let ["ask", question @ ..] = &args[..] {
        let name = channel::default_name().expect("this account's service has a name");
        if let Err(e) = ask::ask(&mut Client::connect(&name), question) {
            println!("refused: {e}");
            std::process::exit(1);
        }
        return;
    }
    let files = PathBuf::from(
        std::env::args()
            .nth(1)
            .expect("the folder of OCR test files as the argument"),
    );
    ocr_flow::write_accents_pdf(&files);
    let folder = ocr_flow::write_documents(&files);
    let count = files_under(&files).len();
    assert!(count >= 19, "the test files are missing: {count} found");
    let mut client =
        Client::connect(&channel::default_name().expect("this account's service has a name"));
    let status = client.status();
    println!("service {}, {} test files", status.version, count);

    if std::env::args().nth(2).as_deref() == Some("updated") {
        updated(&mut client, count as u64);
        ocr_flow::searches(&mut client);
        ocr_flow::documents(&mut client, &folder, DOCUMENTS);
        println!("PASS");
        return;
    }
    let drives = |client: &mut Client, on| {
        client
            .command(|id| TrayRequest::SetIndexing {
                id,
                fixed_drives: on,
                add_new_fixed_drives: false,
            })
            .unwrap();
    };
    drives(&mut client, true);
    let start = Instant::now();
    let mut said = String::new();
    while client.search("text-0.png").0.is_empty() {
        let line: Vec<String> = client
            .status()
            .sources
            .iter()
            .map(|s| format!("{} {:?} {}", s.root, s.state, s.entries.max(s.found)))
            .collect();
        let line = line.join("; ");
        if line != said {
            println!("{:>6.1} s  indexing: {line}", start.elapsed().as_secs_f32());
            said = line;
        }
        assert!(start.elapsed() < INDEXED, "the test files are not indexed");
        std::thread::sleep(Duration::from_secs(1));
    }
    println!(
        "{:>6.1} s  the test files are indexed",
        start.elapsed().as_secs_f32()
    );

    // Each plugin has only its own folder of test files to read.
    drives(&mut client, false);
    only_for(&mut client, &files, ocr_flow::DOCUMENTS);
    only_for(&mut client, &folder, ocr_flow::PLUGIN);
    let activity = ocr_flow::read_all(&mut client, count, READ);
    println!("{activity}");
    assert!(
        activity.starts_with(&format!("Done: {count} files")),
        "{activity}"
    );
    ocr_flow::searches(&mut client);
    ocr_flow::documents(&mut client, &folder, DOCUMENTS);
    println!("PASS");
}

/// Indexes a folder on its own and excludes it from the plugin `other`.
fn only_for(client: &mut Client, folder: &Path, other: &str) {
    let path = folder.display().to_string();
    client
        .command(|id| TrayRequest::AddFolder { id, path })
        .unwrap();
    let name = folder.file_name().expect("a folder with a name");
    let sources = client.status().sources;
    let source = sources
        .iter()
        .find(|s| Path::new(&s.folders_top).file_name() == Some(name))
        .expect("the folder is a location");
    client
        .command(|id| TrayRequest::SetWithoutPlugins {
            id,
            volume: source.volume,
            plugins: vec![other.into()],
        })
        .unwrap();
}
