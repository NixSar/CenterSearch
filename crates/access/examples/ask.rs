//! Asks the installed access service about a folder, for the tests:
//! `ask <folder> <name that must be there>`. Lists it, looks at one file,
//! seals and opens a key, then waits for one change.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use access::client::Access;
use fs_generic::{Names, Place, Report, Watching};

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (root, wanted) = (PathBuf::from(&args[0]), &args[1]);
    let access = Access::here();
    access.check()?;
    let place = |root: &Path| Place {
        root: root.to_path_buf(),
        excluded: Vec::new(),
        ignored: false,
    };
    let start = Instant::now();
    let scan = access.list(&place(&root), &root, &|_| (), &|| false)?;
    let there = scan.entries.iter().any(|e| e.name == *wanted);
    println!("listed {}, {wanted} there: {there}", scan.entries.len());
    let all = access.list(&place(Path::new("/")), Path::new("/"), &|_| (), &|| false)?;
    println!(
        "whole system: {} names, {} folders not read, {} ms",
        all.entries.len(),
        all.skipped,
        start.elapsed().as_millis()
    );
    let sealed = access.seal(b"key")?;
    println!("key opens: {}", access.unseal(&sealed)?.0 == b"key");
    let how = Watching {
        buffer_bytes: 1 << 16,
        relist_every: Duration::from_secs(300),
    };
    let done = AtomicBool::new(false);
    let mut tell = |report| {
        println!("{report:?}");
        done.fetch_or(matches!(report, Report::Event(_)), Ordering::Relaxed);
    };
    let stopped = || done.load(Ordering::Relaxed) || start.elapsed() > Duration::from_secs(20);
    access.watch(&place(&root), &how, &mut tell, &stopped)?;
    println!("change seen: {}", done.load(Ordering::Relaxed));
    Ok(())
}
