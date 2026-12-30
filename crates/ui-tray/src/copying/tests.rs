use std::cell::RefCell;
use std::collections::VecDeque;

use core_protocol::message::Timestamp;

use super::*;

/// An empty folder of the test's own.
pub(super) fn folder(name: &str) -> PathBuf {
    let folder = test_folders::small()
        .join("unit")
        .join(format!("copying-{name}"));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

/// The other computer: gives `bytes` in pieces of three, or what `says`
/// holds for the next question. `before` is called with every question.
struct Fake<'a> {
    bytes: Vec<u8>,
    size: Option<u64>,
    says: VecDeque<Option<FileReply>>,
    before: Box<dyn FnMut(&FileAsk) + 'a>,
    asked: &'a RefCell<Vec<FileAsk>>,
}

impl Source for Fake<'_> {
    fn ask(&mut self, ask: FileAsk) -> FileReply {
        (self.before)(&ask);
        self.asked.borrow_mut().push(ask.clone());
        if let Some(Some(reply)) = self.says.pop_front() {
            return reply;
        }
        match ask {
            FileAsk::Open { .. } => FileReply::Opened {
                size: self.size.unwrap_or(self.bytes.len() as u64),
                modified: Timestamp(1_600_000_000),
            },
            FileAsk::Piece { offset } => {
                let from = offset as usize;
                let to = (from + 3).min(self.bytes.len());
                let end = to == self.bytes.len();
                FileReply::Piece {
                    bytes: self.bytes[from..to].to_vec(),
                    end: end.then(|| Sha256::digest(&self.bytes).into()),
                }
            }
            FileAsk::Close => FileReply::Closed,
        }
    }
}

fn item(name: &str) -> Item {
    Item {
        machine: "laptop".into(),
        path: format!("/data/{name}"),
        name: name.into(),
        refused: None,
    }
}

/// A copier into `to`, its list in `dir`.
struct Test {
    dir: PathBuf,
    to: PathBuf,
    cancel: AtomicBool,
    free: fn(&Path) -> io::Result<u64>,
    write: fn(&mut File, &[u8]) -> io::Result<()>,
    asked: RefCell<Vec<FileAsk>>,
}

const WHOLE: &[u8] = b"the whole text";

impl Test {
    fn new(name: &str) -> Self {
        let dir = folder(name);
        let to = dir.join("to");
        fs::create_dir(&to).unwrap();
        Self {
            dir,
            to,
            cancel: AtomicBool::new(false),
            free: |_| Ok(u64::MAX),
            write: |file, bytes| file.write_all(bytes),
            asked: RefCell::default(),
        }
    }

    fn source(&self) -> Fake<'_> {
        Fake {
            bytes: WHOLE.to_vec(),
            size: None,
            says: VecDeque::new(),
            before: Box::new(|_| {}),
            asked: &self.asked,
        }
    }

    fn copier<T>(&self, work: impl FnOnce(&Copier<'_>) -> T) -> T {
        work(&Copier {
            unfinished_files: UnfinishedFiles::at(self.dir.join("copies.toml")),
            cancel: &self.cancel,
            show: &|_| {},
            patience: Duration::from_millis(200),
            pause: Duration::from_millis(5),
            free: self.free,
            write: self.write,
        })
    }

    fn copy(&self, mut source: Fake<'_>, name: &str) -> Result<PathBuf, Failed> {
        self.copier(|c| {
            c.copy(
                &mut source,
                &item(name),
                &self.to,
                false,
                Progress::default(),
            )
        })
    }

    /// Why the file was not copied; nothing of it is left behind.
    fn refusal(&self, source: Fake<'_>) -> String {
        let copied = self.copy(source, "plan.txt");
        self.assert_nothing_left();
        match copied {
            Err(Failed::Why(text)) => text,
            other => panic!("not refused: {other:?}"),
        }
    }

    fn files(&self) -> Vec<String> {
        let mut files: Vec<String> = fs::read_dir(&self.to)
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort();
        files
    }

    fn assert_nothing_left(&self) {
        assert_eq!(self.files(), Vec::<String>::new());
        assert_eq!(self.listed(), "files = []\n");
    }

    fn listed(&self) -> String {
        fs::read_to_string(self.dir.join("copies.toml")).unwrap_or("files = []\n".into())
    }
}

fn piece(bytes: &[u8], end: Option<[u8; 32]>) -> Option<FileReply> {
    Some(FileReply::Piece {
        bytes: bytes.to_vec(),
        end,
    })
}

#[test]
fn a_file_is_copied_whole_with_its_date() {
    let t = Test::new("whole");
    let copied = t.copy(t.source(), "plan.txt").unwrap();
    assert_eq!(copied, t.to.join("plan.txt"));
    assert_eq!(fs::read(&copied).unwrap(), WHOLE);
    let modified = fs::metadata(&copied).unwrap().modified().unwrap();
    assert_eq!(modified, UNIX_EPOCH + Duration::from_secs(1_600_000_000));
    assert_eq!(t.files(), ["plan.txt"]);
    assert_eq!(t.listed(), "files = []\n");
}

#[test]
fn an_empty_file_is_copied() {
    let t = Test::new("empty");
    let mut source = t.source();
    source.bytes.clear();
    let copied = t.copy(source, "plan.txt").unwrap();
    assert_eq!(fs::read(copied).unwrap(), b"");
}

#[test]
fn the_unfinished_file_has_a_name_of_its_own_and_is_listed() {
    let t = Test::new("unfinished-name");
    let mut source = t.source();
    source.before = Box::new(|ask| {
        if !matches!(ask, FileAsk::Piece { offset: 3 }) {
            return;
        }
        let files = t.files();
        assert_eq!(files.len(), 1);
        assert!(files[0].starts_with(".centersearch-") && files[0].ends_with(".part"));
        assert!(t.listed().contains(&files[0]));
    });
    t.copy(source, "plan.txt").unwrap();
}

#[test]
fn a_file_that_is_there_is_never_replaced() {
    let t = Test::new("same-name");
    fs::write(t.to.join("plan.txt"), "mine").unwrap();
    let mut source = t.source();
    // Another one appears while the file is copied.
    source.before = Box::new(|ask| {
        if matches!(ask, FileAsk::Piece { .. }) {
            fs::write(t.to.join("plan (2).txt"), "mine too").unwrap();
        }
    });
    let copied = t.copy(source, "plan.txt").unwrap();
    assert_eq!(copied, t.to.join("plan (3).txt"));
    assert_eq!(fs::read(copied).unwrap(), WHOLE);
    assert_eq!(fs::read(t.to.join("plan.txt")).unwrap(), b"mine");
    assert_eq!(fs::read(t.to.join("plan (2).txt")).unwrap(), b"mine too");
}

#[test]
fn a_name_that_holds_a_path_stays_in_the_folder() {
    let t = Test::new("path-name");
    let copied = t.copy(t.source(), "../out.txt").unwrap();
    assert_eq!(copied.parent(), Some(t.to.as_path()));
    assert_eq!(t.files(), [".._out.txt"]);
    assert!(!t.dir.join("out.txt").exists());
}

#[test]
fn what_that_computer_refuses_is_told() {
    let t = Test::new("refused");
    let no = || Some(FileReply::Refused("The file changed.".into()));
    let mut source = t.source();
    source.says = [no()].into();
    assert_eq!(t.refusal(source), "The file changed.");
    let mut source = t.source();
    source.says = [None, None, no()].into();
    assert_eq!(t.refusal(source), "The file changed.");
}

#[test]
fn a_wrong_sum_is_refused() {
    let t = Test::new("sum");
    let mut source = t.source();
    source.size = Some(4);
    source.says = [None, piece(b"text", Some([7; 32]))].into();
    assert_eq!(t.refusal(source), DAMAGED);
}

#[test]
fn the_sum_is_of_what_the_drive_holds() {
    let mut t = Test::new("sum-of-file");
    // The drive keeps something else than it was given.
    t.write = |file, bytes| file.write_all(&vec![b'x'; bytes.len()]);
    assert_eq!(t.refusal(t.source()), DAMAGED);
}

#[test]
fn no_more_is_taken_than_was_announced_and_no_less() {
    let t = Test::new("more");
    let sum = |bytes: &[u8]| Some(Sha256::digest(bytes).into());
    for wrong in [
        // More than announced.
        piece(b"textandmore", sum(b"textandmore")),
        // Over before all of it was there.
        piece(b"te", sum(b"te")),
        // Nothing, for ever.
        piece(b"", None),
        // All of it, without its sum.
        piece(b"text", None),
        // An answer to another question.
        Some(FileReply::Closed),
    ] {
        let mut source = t.source();
        source.size = Some(4);
        source.says = [None, wrong].into();
        assert_eq!(t.refusal(source), DAMAGED);
    }
}

#[test]
fn a_drive_without_enough_room_is_told_before_anything_is_written() {
    let mut t = Test::new("room");
    t.free = |_| Ok(WHOLE.len() as u64 - 1);
    let text = t.refusal(t.source());
    assert!(text.contains("free space"), "{text}");
    assert_eq!(t.asked.borrow().len(), 1);
}

#[test]
fn a_drive_that_gets_full_on_the_way_leaves_nothing_behind() {
    let mut t = Test::new("full");
    t.write = |file, bytes| {
        if file.stream_position()? > 5 {
            return Err(io::ErrorKind::StorageFull.into());
        }
        file.write_all(bytes)
    };
    let text = t.refusal(t.source());
    assert!(text.contains("free space"), "{text}");
}

#[test]
fn a_lost_connection_goes_on_where_it_stopped() {
    let t = Test::new("lost");
    let gone = || Some(FileReply::NoAnswer("Not there.".into()));
    let mut source = t.source();
    source.says = [None, None, gone(), gone()].into();
    let copied = t.copy(source, "plan.txt").unwrap();
    assert_eq!(fs::read(copied).unwrap(), WHOLE);
    let asked: Vec<u64> = t.asked.borrow()[1..5]
        .iter()
        .map(|a| match a {
            FileAsk::Piece { offset } => *offset,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(asked, [0, 3, 3, 3]);
}

#[test]
fn a_connection_that_stays_lost_ends_the_copy() {
    let t = Test::new("stays-lost");
    let mut source = t.source();
    let gone = Some(FileReply::NoAnswer("Not there.".into()));
    source.says = std::iter::once(None)
        .chain(std::iter::repeat_n(gone, 10_000))
        .collect();
    assert_eq!(t.refusal(source), "Not there.");
}

#[test]
fn cancel_leaves_nothing_behind_and_starts_no_other_file() {
    let t = Test::new("cancel");
    let source = |_: &Item| {
        let mut source = t.source();
        source.before = Box::new(|ask| {
            if matches!(ask, FileAsk::Piece { offset: 3 }) {
                t.cancel.store(true, Ordering::SeqCst);
            }
        });
        source
    };
    let goal = Goal::Folder(t.to.clone());
    let outcome = t.copier(|c| c.run(&[item("a.txt"), item("b.txt")], &goal, source));
    assert!(outcome.failed.is_empty());
    t.assert_nothing_left();
    let opened = |a: &&FileAsk| matches!(a, FileAsk::Open { .. });
    assert_eq!(t.asked.borrow().iter().filter(opened).count(), 1);
}

#[test]
fn one_file_that_fails_does_not_stop_the_others() {
    let t = Test::new("several");
    let source = |item: &Item| {
        let mut source = t.source();
        if item.name == "b.txt" {
            source.says = [Some(FileReply::Refused("No.".into()))].into();
        }
        source
    };
    let mut folder = item("docs");
    folder.refused = Some(FOLDER);
    let items = [item("a.txt"), item("b.txt"), folder, item("c.txt")];
    let goal = Goal::Folder(t.to.clone());
    let outcome = t.copier(|c| c.run(&items, &goal, source));
    let failed = |name: &str, why: &str| (name.to_owned(), why.to_owned());
    assert_eq!(
        outcome.failed,
        [failed("b.txt", "No."), failed("docs", FOLDER)]
    );
    assert_eq!(outcome.open, None);
    assert_eq!(t.files(), ["a.txt", "c.txt"]);
}

#[test]
fn a_file_to_open_is_read_only_in_a_folder_of_its_own() {
    let t = Test::new("open");
    let goal = Goal::Open(t.to.clone());
    let outcome = t.copier(|c| c.run(&[item("plan.txt")], &goal, |_| t.source()));
    let file = outcome.open.unwrap();
    assert_eq!(file.file_name().unwrap(), "plan.txt");
    assert_eq!(
        file.ancestors().nth(2),
        Some(t.to.join(OPENED_FOLDER).as_path())
    );
    assert_eq!(fs::read(&file).unwrap(), WHOLE);
    assert!(fs::metadata(&file).unwrap().permissions().readonly());
}

#[test]
fn programs_and_scripts_are_not_opened_whatever_their_name() {
    let t = Test::new("open-program");
    let goal = Goal::Open(t.to.clone());
    let refused = |name: &str, bytes: &[u8]| {
        let source = |_: &Item| {
            let mut source = t.source();
            source.bytes = bytes.to_vec();
            source
        };
        let outcome = t.copier(|c| c.run(&[item(name)], &goal, source));
        assert_eq!(outcome.open, None, "{name}");
        assert_eq!(outcome.failed, [(name.to_owned(), PROGRAM.to_owned())]);
        let opened = t.to.join(OPENED_FOLDER);
        let left = fs::read_dir(opened).map_or(0, |files| files.count());
        assert_eq!(left, 0, "{name}");
    };
    refused("setup.exe", b"text");
    assert!(t.asked.borrow().is_empty(), "known by its name");
    refused("plan.pdf", b"MZ\x90\0\x03");
    refused("plan.txt", b"#!/bin/sh");

    // To a folder they are copied.
    let copied = t.copy(t.source(), "setup.exe").unwrap();
    assert_eq!(copied, t.to.join("setup.exe"));
}

#[test]
fn a_folder_that_is_gone_is_told() {
    let t = Test::new("folder-gone");
    fs::remove_dir(&t.to).unwrap();
    let copied = t.copy(t.source(), "plan.txt");
    assert!(
        matches!(&copied, Err(Failed::Why(w)) if w.contains("no longer there")),
        "{copied:?}"
    );
    assert_eq!(t.listed(), "files = []\n");
}

#[test]
fn a_row_says_why_its_file_is_not_copied() {
    let row = |is_dir, cut, open| ResultRow {
        name: "plan.txt".into(),
        folder: "/data".into(),
        size: 1,
        modified: Timestamp(0),
        created: Timestamp(0),
        is_dir,
        hidden: false,
        system: false,
        cut,
        offline: false,
        open,
        line: None,
    };
    assert_eq!(not_copied(&row(false, false, RowOpen::Copy)), None);
    let no = not_copied(&row(false, false, RowOpen::Nothing));
    assert_eq!(no, Some(NOT_ALLOWED));
    assert_eq!(
        not_copied(&row(true, false, RowOpen::Nothing)),
        Some(FOLDER)
    );
    let long = not_copied(&row(false, true, RowOpen::Nothing));
    assert_eq!(long, Some(TOO_LONG));
}

#[test]
fn the_line_says_how_far_it_is() {
    let mut p = Progress {
        name: "plan.pdf".into(),
        number: 1,
        of: 1,
        done: 0,
        size: 0,
    };
    assert_eq!(line(&p, false), "Copying plan.pdf");
    (p.number, p.of, p.done, p.size) = (2, 3, 1 << 20, 2 << 20);
    let (done, size) = (format::size(1 << 20), format::size(2 << 20));
    assert_eq!(
        line(&p, false),
        format!("Copying plan.pdf: {done} of {size} (file 2 of 3)")
    );
    p.of = 1;
    assert_eq!(
        line(&p, true),
        format!("Opening plan.pdf: {done} of {size}")
    );
}
