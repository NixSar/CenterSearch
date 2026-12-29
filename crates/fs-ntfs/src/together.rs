//! One read of a drive's file table for several folders on it, each with an
//! indexer of its own.

// Folders are followed this way on Windows only.
#![cfg_attr(not(windows), allow(dead_code))]

use std::io;
use std::sync::{Mutex, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use crate::read::Table;

/// Given to the indexers of one drive that start at about the same time
/// (`Config::together`). The first that needs a full read makes it, the
/// others wait and use it; it is let go once each has had it. Any later
/// full read is the indexer's own.
pub struct Together {
    /// The read, or why it failed, and when that was done.
    read: Mutex<Option<(Instant, Result<Common, String>)>>,
    keep: Duration,
}

/// A common read older than this is made again: what changed since would be
/// out of sight until the journal is read up to now.
const KEEP: Duration = Duration::from_secs(30);

impl Default for Together {
    fn default() -> Self {
        Self {
            read: Mutex::default(),
            keep: KEEP,
        }
    }
}

/// The table, and where the change journal stood before it was read: its
/// number and the next place in it.
pub(crate) struct Common {
    pub journal: u64,
    pub next: i64,
    pub table: Table,
}

impl std::fmt::Debug for Together {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Together")
    }
}

impl Together {
    /// The common read, made with `read` when there is none yet. Given up
    /// with `ErrorKind::Interrupted` once `stopped` says so; when that was
    /// the one reading, the next reads. A read that failed failed for all.
    pub(crate) fn get(
        &self,
        stopped: &dyn Fn() -> bool,
        read: impl FnOnce() -> io::Result<Common>,
    ) -> io::Result<Common> {
        let mut common = loop {
            if stopped() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
            }
            match self.read.try_lock() {
                Ok(common) => break common,
                Err(TryLockError::Poisoned(e)) => break PoisonError::into_inner(e),
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        let there = common
            .take()
            .filter(|(done, _)| done.elapsed() <= self.keep);
        let (done, got) = match there {
            Some(there) => there,
            None => match read() {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                got => (Instant::now(), got.map_err(|e| e.to_string())),
            },
        };
        match got {
            Ok(Common {
                journal,
                next,
                table,
            }) => {
                let (mine, others) = table.share();
                let of = |table| Common {
                    journal,
                    next,
                    table,
                };
                *common = Some((done, Ok(of(others))));
                Ok(of(mine))
            }
            Err(why) => {
                *common = Some((done, Err(why.clone())));
                Err(io::Error::other(why))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read::{LeftOut, read_table};
    use crate::record::ROOT;
    use crate::testing::{Build, Drive};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn drive() -> Drive {
        let mut d = Drive::new(4096);
        d.put(20, Build::file().standard(0, 0, 0).name(ROOT, 1, "a.txt"));
        d
    }

    fn read(d: &Drive) -> io::Result<Common> {
        Ok(Common {
            journal: 7,
            next: 70,
            table: read_table(d, &|| false)?,
        })
    }

    #[test]
    fn the_table_is_read_once_for_all() {
        let (d, all, reads) = (drive(), Together::default(), AtomicUsize::new(0));
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let got = all.get(&|| false, || {
                        reads.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(50));
                        read(&d)
                    });
                    let got = got.unwrap();
                    assert_eq!((got.journal, got.next), (7, 70));
                    let all = got.table.below(ROOT, &LeftOut::default());
                    assert_eq!(all.entries.len(), 1);
                });
            }
        });
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn another_reads_when_the_one_reading_is_stopped() {
        let (d, all) = (drive(), Together::default());
        let gone = all.get(&|| false, || Err(io::ErrorKind::Interrupted.into()));
        assert!(gone.is_err());
        assert!(all.get(&|| false, || read(&d)).is_ok());
        let kind = |r: io::Result<Common>| r.err().map(|e| e.kind());
        let stopped = all.get(&|| true, || panic!("stopped"));
        assert_eq!(kind(stopped), Some(io::ErrorKind::Interrupted));
    }

    #[test]
    fn a_read_kept_too_long_is_made_again() {
        let d = drive();
        let all = Together {
            keep: Duration::ZERO,
            ..Together::default()
        };
        let mut reads = 0;
        for _ in 0..2 {
            let got = all.get(&|| false, || {
                reads += 1;
                read(&d)
            });
            assert!(got.is_ok());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(reads, 2);
    }

    #[test]
    fn a_table_that_cannot_be_read_is_not_tried_by_each() {
        let all = Together::default();
        assert!(all.get(&|| false, || Err(io::Error::other("bad"))).is_err());
        let again = all.get(&|| false, || panic!("tried again"));
        assert_eq!(again.err().unwrap().to_string(), "bad");
    }
}
