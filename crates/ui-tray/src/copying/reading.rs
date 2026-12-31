//! Reads files and folders of paired computers when another program asks for
//! them: after a paste or a drop. Nothing is kept here.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use core_protocol::message::{FileEntry, Timestamp};
use sha2::{Digest, Sha256};

use super::{Asker, Failed, Item, PATIENCE, PAUSE, Service, Source, Why};

/// Files and folders of one paste at most: a computer that tells of folders
/// without an end would fill the memory.
pub const MOST: usize = if cfg!(test) { 50 } else { 1_000_000 };

type Sources = Arc<dyn Fn(&Item) -> Box<dyn Source + Send> + Send + Sync>;

/// The paired computers, for one paste or drop after another.
#[derive(Clone)]
pub struct Remote {
    sources: Sources,
    /// It answered the last time: worth waiting for.
    there: Arc<AtomicBool>,
    never: Arc<AtomicBool>,
    patience: Duration,
    pause: Duration,
}

impl Default for Remote {
    fn default() -> Self {
        let never = Arc::new(AtomicBool::new(false));
        let cancel = never.clone();
        Self {
            sources: Arc::new(move |item| Box::new(Service::new(&item.machine, cancel.clone()))),
            there: Arc::default(),
            never,
            patience: PATIENCE,
            pause: PAUSE,
        }
    }
}

impl Remote {
    fn asked<T>(&self, ask: impl FnOnce(&Asker<'_>) -> Result<T, Failed>) -> Result<T, Why> {
        let there = self.there.load(Ordering::SeqCst);
        let asked = ask(&Asker {
            cancel: &self.never,
            patience: if there { self.patience } else { Duration::ZERO },
            pause: self.pause,
        });
        let gone = matches!(asked, Err(Failed::Gone(_)));
        self.there.store(!gone, Ordering::SeqCst);
        asked.map_err(|failed| match failed {
            Failed::Why(why) | Failed::Gone(why) => why,
            Failed::Cancelled => Why::Interrupted,
        })
    }

    /// Everything in the folder, not what is in its folders.
    pub fn list(&self, folder: &Item) -> Result<Vec<FileEntry>, Why> {
        let mut source = (self.sources)(folder);
        let mut all: Vec<FileEntry> = Vec::new();
        loop {
            let after = all.last().map(|e| e.name.clone()).unwrap_or_default();
            let (entries, more) = self.asked(|a| a.list(source.as_mut(), folder, after))?;
            all.extend(entries);
            if all.len() > MOST {
                return Err(Why::NotAvailable);
            }
            if !more {
                return Ok(all);
            }
        }
    }

    /// The file with the size and the date it has now.
    pub fn sized(&self, mut file: Item) -> Result<Item, Why> {
        if !(file.folder || file.exact || file.refused.is_some()) {
            let now = self.open(&file)?;
            (file.size, file.modified, file.exact) = (now.size, now.modified, true);
        }
        Ok(file)
    }

    pub fn open(&self, file: &Item) -> Result<Reader, Why> {
        if let Some(why) = file.refused {
            return Err(why);
        }
        let mut source = (self.sources)(file);
        let (size, modified) = self.asked(|a| a.open(source.as_mut(), file))?;
        Ok(Reader {
            remote: self.clone(),
            file: file.clone(),
            source,
            size,
            modified,
            piece: Vec::new(),
            start: 0,
            sum: Sha256::new(),
        })
    }
}

/// A file of a paired computer that is being read.
pub struct Reader {
    remote: Remote,
    file: Item,
    source: Box<dyn Source + Send>,
    pub size: u64,
    pub modified: Timestamp,
    /// The bytes that came last, and where in the file they are.
    piece: Vec<u8>,
    start: u64,
    /// Of all that came.
    sum: Sha256,
}

impl Reader {
    /// The bytes from `at` on, at most `most`; none at the end of the file.
    /// The file comes in order: going back starts it anew. Its last bytes
    /// are given once the sum of all is the one the other computer has.
    pub fn read(&mut self, at: u64, most: usize) -> Result<&[u8], Why> {
        if at >= self.size || most == 0 {
            return Ok(&[]);
        }
        if at < self.start {
            let anew = self.remote.open(&self.file)?;
            if (anew.size, anew.modified) != (self.size, self.modified) {
                return Err(Why::Interrupted);
            }
            *self = anew;
        }
        while at >= self.start + self.piece.len() as u64 {
            self.next()?;
        }
        let from = (at - self.start) as usize;
        let to = self.piece.len().min(from.saturating_add(most));
        Ok(&self.piece[from..to])
    }

    fn next(&mut self) -> Result<(), Why> {
        let offset = self.start + self.piece.len() as u64;
        let (source, size) = (self.source.as_mut(), self.size);
        let (bytes, end) = self.remote.asked(|a| a.piece(source, offset, size))?;
        self.sum.update(&bytes);
        if end.is_some_and(|end| end != <[u8; 32]>::from(self.sum.clone().finalize())) {
            return Err(Why::Interrupted);
        }
        (self.start, self.piece) = (offset, bytes);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use core_protocol::message::{FileAsk, FileReply};

    use super::*;

    pub(crate) const TEXT: &[u8] = b"the whole text";

    /// A computer whose files all hold [`TEXT`], given in pieces of three.
    /// `/data/docs` holds a file and a folder with a file.
    struct Fake {
        asked: Arc<Mutex<Vec<FileAsk>>>,
        sum: [u8; 32],
        answers: Arc<AtomicBool>,
    }

    pub(crate) fn entry(name: &str, folder: bool) -> FileEntry {
        FileEntry {
            name: name.into(),
            folder,
            size: if folder { 0 } else { TEXT.len() as u64 },
            modified: Timestamp(1_600_000_000),
            created: None,
        }
    }

    impl Source for Fake {
        fn ask(&mut self, ask: FileAsk) -> FileReply {
            self.asked.lock().unwrap().push(ask.clone());
            if !self.answers.load(Ordering::SeqCst) {
                return FileReply::NoAnswer;
            }
            match ask {
                FileAsk::Open { .. } => FileReply::Opened {
                    size: TEXT.len() as u64,
                    modified: Timestamp(1_600_000_000),
                },
                FileAsk::Piece { offset } => {
                    let from = offset as usize;
                    let to = (from + 3).min(TEXT.len());
                    FileReply::Piece {
                        bytes: TEXT[from..to].to_vec(),
                        end: (to == TEXT.len()).then_some(self.sum),
                    }
                }
                FileAsk::Close => FileReply::Closed,
                FileAsk::List { path, after } => {
                    let all = match path.as_str() {
                        "/data/docs" => vec![entry("a.txt", false), entry("sub", true)],
                        "/data/docs/sub" => vec![entry("b.txt", false)],
                        // Two folders in every folder.
                        p if p.starts_with("/data/endless") => {
                            vec![entry("x", true), entry("y", true)]
                        }
                        _ => {
                            let gone = core_protocol::message::FileRefusal::NotAvailable;
                            return FileReply::Refused(gone);
                        }
                    };
                    let left: Vec<_> = all.into_iter().filter(|e| e.name > after).collect();
                    FileReply::Listed {
                        more: left.len() > 1,
                        entries: left.into_iter().take(1).collect(),
                    }
                }
            }
        }
    }

    pub(crate) struct Computer {
        pub remote: Remote,
        pub asked: Arc<Mutex<Vec<FileAsk>>>,
        pub answers: Arc<AtomicBool>,
    }

    pub(crate) fn computer(sum: [u8; 32]) -> Computer {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let answers = Arc::new(AtomicBool::new(true));
        let (to_ask, to_answer) = (asked.clone(), answers.clone());
        let remote = Remote {
            sources: Arc::new(move |_| {
                Box::new(Fake {
                    asked: to_ask.clone(),
                    sum,
                    answers: to_answer.clone(),
                })
            }),
            there: Arc::default(),
            never: Arc::default(),
            patience: Duration::from_millis(100),
            pause: Duration::from_millis(5),
        };
        Computer {
            remote,
            asked,
            answers,
        }
    }

    pub(crate) fn right() -> [u8; 32] {
        Sha256::digest(TEXT).into()
    }

    pub(crate) fn item(name: &str, folder: bool) -> Item {
        Item {
            machine: "laptop".into(),
            path: format!("/data/{name}"),
            name: name.into(),
            folder,
            size: TEXT.len() as u64,
            modified: Timestamp(1_600_000_000),
            exact: false,
            refused: None,
        }
    }

    #[test]
    fn a_file_is_read_in_any_steps_and_from_any_place() {
        let c = computer(right());
        let mut file = c.remote.open(&item("plan.txt", false)).unwrap();
        assert_eq!(file.size, TEXT.len() as u64);
        let mut got = Vec::new();
        loop {
            let bytes = file.read(got.len() as u64, 2).unwrap().to_vec();
            if bytes.is_empty() {
                break;
            }
            got.extend(bytes);
        }
        assert_eq!(got, TEXT);
        assert_eq!(file.read(10, 100).unwrap(), b"te", "what came last");
        assert_eq!(file.read(1, 100).unwrap(), b"he", "back to the start");
        assert_eq!(file.read(99, 100).unwrap(), b"");
    }

    #[test]
    fn a_damaged_file_never_reads_as_whole() {
        let c = computer([7; 32]);
        let mut file = c.remote.open(&item("plan.txt", false)).unwrap();
        assert!(file.read(0, 100).is_ok());
        let last = TEXT.len() as u64 - 1;
        assert_eq!(file.read(last, 100), Err(Why::Interrupted));
    }

    #[test]
    fn a_folder_is_listed_whole() {
        let c = computer(right());
        let names = |path: &str| -> Vec<String> {
            let all = c.remote.list(&item(path, true)).unwrap();
            all.into_iter().map(|e| e.name).collect()
        };
        assert_eq!(names("docs"), ["a.txt", "sub"]);
        assert_eq!(names("docs/sub"), ["b.txt"]);
        let gone = c.remote.list(&item("gone", true));
        assert_eq!(gone, Err(Why::NotAvailable));
    }

    #[test]
    fn a_computer_that_is_off_is_waited_for_once() {
        let c = computer(right());
        let plan = item("plan.txt", false);
        c.remote.open(&plan).unwrap();
        c.answers.store(false, Ordering::SeqCst);
        c.asked.lock().unwrap().clear();
        assert!(c.remote.open(&plan).is_err());
        assert!(c.asked.lock().unwrap().len() > 1);
        c.asked.lock().unwrap().clear();
        assert!(c.remote.open(&plan).is_err());
        assert_eq!(c.asked.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_file_whose_size_is_the_index_s_is_asked_for_it() {
        let c = computer(right());
        let old = Item {
            size: 3,
            ..item("plan.txt", false)
        };
        let now = c.remote.sized(old).unwrap();
        assert_eq!((now.size, now.exact), (TEXT.len() as u64, true));
        c.asked.lock().unwrap().clear();
        c.remote.sized(now).unwrap();
        c.remote.sized(item("docs", true)).unwrap();
        assert!(c.asked.lock().unwrap().is_empty());
    }
}
