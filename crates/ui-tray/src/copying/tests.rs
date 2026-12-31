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
    folders: &'a [(&'static str, Vec<FileEntry>)],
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
            // Two at a time.
            FileAsk::List { path, after } => {
                let Some((_, all)) = self.folders.iter().find(|(p, _)| *p == path) else {
                    return FileReply::Refused(FileRefusal::NotAvailable);
                };
                let left = all.iter().filter(|e| e.name > after);
                FileReply::Listed {
                    more: left.clone().count() > 2,
                    entries: left.take(2).cloned().collect(),
                }
            }
        }
    }
}

fn item(name: &str) -> Item {
    Item {
        machine: "laptop".into(),
        path: format!("/data/{name}"),
        name: name.into(),
        folder: false,
        size: 0,
        modified: Timestamp(0),
        exact: false,
        refused: None,
    }
}

fn entry(name: &str, folder: bool) -> FileEntry {
    FileEntry {
        name: name.into(),
        folder,
        size: 0,
        modified: Timestamp(0),
        created: None,
    }
}

fn failed(name: &str, why: Why) -> News {
    News::Failed(name.into(), why)
}

/// A copier into `to`, its list in `dir`.
struct Test {
    dir: PathBuf,
    to: PathBuf,
    cancel: AtomicBool,
    free: fn(&Path) -> io::Result<u64>,
    write: fn(&mut File, &[u8]) -> io::Result<()>,
    asked: RefCell<Vec<FileAsk>>,
    folders: Vec<(&'static str, Vec<FileEntry>)>,
    queue: Queue,
    news: RefCell<Vec<News>>,
    shown: RefCell<Vec<Progress>>,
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
            folders: Vec::new(),
            queue: Queue::default(),
            news: RefCell::default(),
            shown: RefCell::default(),
        }
    }

    /// Copies the items; what was told until it was over.
    fn run<'a>(
        &'a self,
        items: Vec<Item>,
        goal: &Goal,
        source: impl Fn(&Item) -> Fake<'a>,
    ) -> Vec<News> {
        self.queue.add(items, goal).unwrap();
        self.copier(|c| c.run(source));
        let mut news = self.news.take();
        assert_eq!(news.pop(), Some(News::Over));
        news
    }

    fn to_folder(&self) -> Goal {
        Goal::Folder(self.to.clone())
    }

    fn source(&self) -> Fake<'_> {
        Fake {
            bytes: WHOLE.to_vec(),
            size: None,
            says: VecDeque::new(),
            before: Box::new(|_| {}),
            asked: &self.asked,
            folders: &self.folders,
        }
    }

    fn copier<T>(&self, work: impl FnOnce(&Copier<'_>) -> T) -> T {
        work(&Copier {
            queue: &self.queue,
            begun: Cell::new(0),
            unfinished_files: UnfinishedFiles::at(self.dir.join("copies.toml")),
            cancel: &self.cancel,
            show: &|p| self.shown.borrow_mut().push(p.clone()),
            tell: &|news| self.news.borrow_mut().push(news),
            patience: Duration::from_millis(200),
            pause: Duration::from_millis(5),
            free: self.free,
            write: self.write,
        })
    }

    fn copy(&self, mut source: Fake<'_>, name: &str) -> Result<PathBuf, Failed> {
        self.copier(|c| c.copy(&mut source, &item(name), &self.to, false, Duration::ZERO))
    }

    /// Why the file was not copied; nothing of it is left behind.
    fn refusal(&self, source: Fake<'_>) -> Why {
        let copied = self.copy(source, "plan.txt");
        self.assert_nothing_left();
        match copied {
            Err(Failed::Why(why) | Failed::Gone(why)) => why,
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
    for (refusal, why) in [
        (FileRefusal::NotAllowed, "Not allowed"),
        (FileRefusal::NotAvailable, "Not available"),
        (FileRefusal::OnlineOnly, "Stored only in the cloud"),
        (FileRefusal::Locked, "Locked by a program"),
        (FileRefusal::Interrupted, "Interrupted"),
    ] {
        let no = || Some(FileReply::Refused(refusal));
        let mut source = t.source();
        source.says = [no()].into();
        assert_eq!(t.refusal(source).text(), why);
        let mut source = t.source();
        source.says = [None, None, no()].into();
        assert_eq!(t.refusal(source).text(), why);
    }
}

#[test]
fn a_file_waits_for_its_turn_however_long_it_takes() {
    let t = Test::new("turn");
    let mut source = t.source();
    // Longer than a computer that does not answer is asked.
    source.says = std::iter::repeat_n(Some(FileReply::Wait), 60).collect();
    let copied = t.copy(source, "plan.txt").unwrap();
    assert_eq!(fs::read(copied).unwrap(), WHOLE);
}

#[test]
fn a_file_whose_turn_comes_survives_a_lost_answer() {
    let t = Test::new("turn-lost");
    let mut source = t.source();
    source.says = [Some(FileReply::Wait), Some(FileReply::NoAnswer)].into();
    assert!(t.copy(source, "plan.txt").is_ok());
}

#[test]
fn what_is_added_after_cancel_is_given_back() {
    let queue = Arc::new(Queue::default());
    queue
        .add(vec![item("a.txt")], &Goal::Folder("to".into()))
        .unwrap();
    let copying = Copying {
        queue,
        progress: Arc::default(),
        cancel: Arc::default(),
        news: mpsc::channel().1,
    };
    copying.cancel();
    let later = copying.add(vec![item("b.txt")], &Goal::Folder("to".into()));
    assert_eq!(later.unwrap_err()[0].name, "b.txt");
}

#[test]
fn a_wrong_sum_is_refused() {
    let t = Test::new("sum");
    let mut source = t.source();
    source.size = Some(4);
    source.says = [None, piece(b"text", Some([7; 32]))].into();
    assert_eq!(t.refusal(source), Why::Interrupted);
}

#[test]
fn the_sum_is_of_what_the_drive_holds() {
    let mut t = Test::new("sum-of-file");
    // The drive keeps something else than it was given.
    t.write = |file, bytes| file.write_all(&vec![b'x'; bytes.len()]);
    assert_eq!(t.refusal(t.source()), Why::Interrupted);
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
        assert_eq!(t.refusal(source), Why::Interrupted);
    }
}

#[test]
fn a_drive_without_enough_room_is_told_before_anything_is_written() {
    let mut t = Test::new("room");
    t.free = |_| Ok(WHOLE.len() as u64 - 1);
    assert_eq!(t.refusal(t.source()), Why::NoSpace);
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
    assert_eq!(t.refusal(t.source()), Why::NoSpace);
}

#[test]
fn a_lost_connection_goes_on_where_it_stopped() {
    let t = Test::new("lost");
    let gone = || Some(FileReply::NoAnswer);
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
    let gone = || Some(FileReply::NoAnswer);
    source.says = std::iter::once(None)
        .chain(std::iter::repeat_n(gone(), 10_000))
        .collect();
    assert_eq!(t.refusal(source), Why::Interrupted);
    // Before anything came of it.
    let mut source = t.source();
    source.says = [gone()].into();
    assert_eq!(t.refusal(source), Why::NotAvailable);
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
    let news = t.run(vec![item("a.txt"), item("b.txt")], &t.to_folder(), source);
    assert_eq!(news, []);
    t.assert_nothing_left();
    let opened = |a: &&FileAsk| matches!(a, FileAsk::Open { .. });
    assert_eq!(t.asked.borrow().iter().filter(opened).count(), 1);
    // What comes after it needs another one.
    assert!(t.queue.add(vec![item("c.txt")], &t.to_folder()).is_err());
}

#[test]
fn what_is_added_meanwhile_is_copied_after_the_others_and_counted() {
    let t = Test::new("added");
    let source = |item: &Item| {
        let mut source = t.source();
        if item.name == "a.txt" {
            source.before = Box::new(|ask| {
                if matches!(ask, FileAsk::Open { .. }) {
                    t.queue.add(vec![item_b()], &t.to_folder()).unwrap();
                }
            });
        }
        source
    };
    fn item_b() -> Item {
        item("b.txt")
    }
    assert_eq!(t.run(vec![item("a.txt")], &t.to_folder(), source), []);
    assert_eq!(t.files(), ["a.txt", "b.txt"]);
    let shown = t.shown.borrow();
    let (first, last) = (shown.first().unwrap(), shown.last().unwrap());
    assert_eq!((first.number, first.of), (1, 1));
    assert_eq!((last.number, last.of, last.done), (2, 2, last.size));
}

#[test]
fn a_folder_is_copied_with_everything_in_it() {
    let mut t = Test::new("whole-folder");
    t.folders = vec![
        (
            "/data/docs",
            vec![
                entry("a.txt", false),
                entry("b.txt", false),
                entry("empty", true),
                entry("sub", true),
                entry("z.txt", false),
            ],
        ),
        ("/data/docs/empty", vec![]),
        ("/data/docs/sub", vec![entry("deep.txt", false)]),
    ];
    let docs = Item {
        folder: true,
        ..item("docs")
    };
    let news = t.run(vec![docs.clone()], &t.to_folder(), |_| t.source());
    assert_eq!(news, []);
    let docs_here = t.to.join("docs");
    for file in ["a.txt", "b.txt", "z.txt", "sub/deep.txt"] {
        assert_eq!(fs::read(docs_here.join(file)).unwrap(), WHOLE, "{file}");
    }
    assert_eq!(fs::read_dir(docs_here.join("empty")).unwrap().count(), 0);
    let shown = t.shown.borrow().last().cloned().unwrap();
    assert_eq!((shown.number, shown.of), (4, 4), "folders are not counted");

    // One that is there is left as it is.
    let mut second = Test::new("whole-folder-2");
    second.folders = t.folders.clone();
    fs::create_dir(second.to.join("docs")).unwrap();
    second.run(vec![docs], &second.to_folder(), |_| second.source());
    assert_eq!(second.files(), ["docs", "docs (2)"]);
}

#[test]
fn what_fails_in_a_folder_is_told_and_the_rest_goes_on() {
    let mut t = Test::new("folder-fails");
    t.folders = vec![(
        "/data/docs",
        vec![
            entry("a.txt", false),
            entry("b.txt", false),
            entry("closed", true),
            entry("d.txt", false),
        ],
    )];
    let source = |item: &Item| {
        let mut source = t.source();
        if item.name == "a.txt" {
            source.says = [Some(FileReply::Refused(FileRefusal::Locked))].into();
        }
        source
    };
    let docs = Item {
        folder: true,
        ..item("docs")
    };
    let news = t.run(vec![docs], &t.to_folder(), source);
    let told = [
        failed("a.txt", Why::Locked),
        failed("closed", Why::NotAvailable),
    ];
    assert_eq!(news, told);
    assert!(t.to.join("docs/b.txt").exists() && t.to.join("docs/d.txt").exists());
}

#[test]
fn a_computer_that_is_gone_is_not_asked_for_the_rest_of_a_folder() {
    let mut t = Test::new("folder-gone-computer");
    let files = ["a", "b", "c", "d"].map(|n| entry(n, false)).to_vec();
    t.folders = vec![("/data/docs", files)];
    let source = |item: &Item| {
        let mut source = t.source();
        if !item.folder {
            source.says = std::iter::repeat_n(Some(FileReply::NoAnswer), 10_000).collect();
        }
        source
    };
    let docs = Item {
        folder: true,
        ..item("docs")
    };
    let news = t.run(vec![docs], &t.to_folder(), source);
    assert_eq!(news, [failed("docs", Why::NotAvailable)]);
    let named = |a: &&FileAsk| matches!(a, FileAsk::Open { path } if path != "/data/docs/a");
    assert_eq!(t.asked.borrow().iter().filter(named).count(), 0);
}

#[test]
fn a_folder_that_never_ends_is_refused() {
    // Without a step on, back again, and out of order.
    for (n, names) in [&[][..], &[""], &["b", "a"]].into_iter().enumerate() {
        let t = Test::new(&format!("endless-{n}"));
        let source = |_: &Item| {
            let mut source = t.source();
            let part = FileReply::Listed {
                entries: names.iter().map(|name| entry(name, false)).collect(),
                more: true,
            };
            source.says = [Some(part)].into();
            source
        };
        let docs = Item {
            folder: true,
            ..item("docs")
        };
        let news = t.run(vec![docs], &t.to_folder(), source);
        assert_eq!(news, [failed("docs", Why::Interrupted)]);
    }
}

#[test]
fn a_folder_that_is_listed_in_part_is_copied_as_far_as_it_is_known() {
    let mut t = Test::new("listed-in-part");
    let docs = ["a.txt", "sub", "z.txt"].map(|n| entry(n, n == "sub"));
    t.folders = vec![
        ("/data/docs", docs.to_vec()),
        ("/data/docs/sub", vec![entry("deep.txt", false)]),
    ];
    let parts = Cell::new(0);
    let source = |item: &Item| {
        let mut source = t.source();
        if item.name == "docs" {
            parts.set(parts.get() + 1);
            if parts.get() == 2 {
                source.says = [Some(FileReply::Refused(FileRefusal::Locked))].into();
            }
        }
        source
    };
    let docs = Item {
        folder: true,
        ..item("docs")
    };
    let news = t.run(vec![docs], &t.to_folder(), source);
    assert_eq!(news, [failed("docs", Why::Locked)]);
    assert!(t.to.join("docs/a.txt").exists());
    assert!(t.to.join("docs/sub/deep.txt").exists());
}

#[test]
fn a_child_is_named_as_its_computer_names_it() {
    let of = |path: &str| Item {
        path: path.into(),
        ..item("docs")
    };
    let child = |path: &str| of(path).child(&entry("a", false)).path;
    assert_eq!(child("/data/docs"), "/data/docs/a");
    assert_eq!(child("/"), "/a");
    assert_eq!(child(r"C:\docs"), r"C:\docs\a");
    assert_eq!(child(r"C:\"), r"C:\a");
    let long = of(&format!("/{}", "x".repeat(MAX_PATH)));
    let refused = long.child(&entry("a", false)).refused;
    assert_eq!(refused, Some(Why::NotAvailable));
}

#[cfg(windows)]
#[test]
fn a_copy_is_marked_as_a_file_of_another_computer() {
    let t = Test::new("marked");
    let copied = t.copy(t.source(), "plan.txt").unwrap();
    let mut mark = copied.clone().into_os_string();
    mark.push(":Zone.Identifier");
    assert!(fs::read_to_string(mark).unwrap().contains("ZoneId=3"));
    let modified = fs::metadata(&copied).unwrap().modified().unwrap();
    assert_eq!(modified, UNIX_EPOCH + Duration::from_secs(1_600_000_000));
}

#[test]
fn one_file_that_fails_does_not_stop_the_others() {
    let t = Test::new("several");
    let source = |item: &Item| {
        let mut source = t.source();
        if item.name == "b.txt" {
            source.says = [Some(FileReply::Refused(FileRefusal::Locked))].into();
        }
        source
    };
    let mut refused = item("no.txt");
    refused.refused = Some(Why::NotAllowed);
    let items = vec![item("a.txt"), item("b.txt"), refused, item("c.txt")];
    let news = t.run(items, &t.to_folder(), source);
    let told = [
        failed("b.txt", Why::Locked),
        failed("no.txt", Why::NotAllowed),
    ];
    assert_eq!(news, told);
    assert_eq!(t.files(), ["a.txt", "c.txt"]);
}

#[test]
fn a_file_to_open_is_read_only_in_a_folder_of_its_own() {
    let t = Test::new("open");
    let goal = Goal::Open(t.to.clone());
    let items = vec![item("plan.txt"), item("two.txt")];
    let mut news = t.run(items, &goal, |_| t.source()).into_iter();
    let Some(News::Open(file)) = news.next() else {
        panic!("not opened");
    };
    assert!(matches!(news.next(), Some(News::Open(two)) if two.ends_with("two.txt")));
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
    let mut t = Test::new("open-program");
    let goal = Goal::Open(t.to.clone());
    let mut refused = |name: &str, bytes: &[u8], asked: bool| {
        t.queue = Queue::default();
        let t = &t;
        let source = |_: &Item| {
            let mut source = t.source();
            source.bytes = bytes.to_vec();
            source
        };
        let news = t.run(vec![item(name)], &goal, source);
        assert_eq!(news, [failed(name, Why::Program)]);
        assert_eq!(!t.asked.borrow().is_empty(), asked, "{name}");
        let opened = t.to.join(OPENED_FOLDER);
        let left = fs::read_dir(opened).map_or(0, |files| files.count());
        assert_eq!(left, 0, "{name}");
    };
    // Known by its name.
    refused("setup.exe", b"text", false);
    refused("plan.pdf", b"MZ\x90\0\x03", true);
    refused("plan.txt", b"#!/bin/sh", true);

    // To a folder they are copied.
    let copied = t.copy(t.source(), "setup.exe").unwrap();
    assert_eq!(copied, t.to.join("setup.exe"));
}

#[test]
fn a_folder_that_is_gone_is_told() {
    let t = Test::new("folder-gone");
    fs::remove_dir(&t.to).unwrap();
    let copied = t.copy(t.source(), "plan.txt");
    assert_eq!(copied, Err(Failed::Why(Why::CannotSave)));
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
    for is_dir in [false, true] {
        assert_eq!(not_copied(&row(is_dir, false, RowOpen::Copy)), None);
        let no = not_copied(&row(is_dir, false, RowOpen::Nothing));
        assert_eq!(no, Some(Why::NotAllowed));
        let long = not_copied(&row(is_dir, true, RowOpen::Nothing));
        assert_eq!(long, Some(Why::NotAvailable));
    }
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
    assert_eq!(line(&p, false), "Copying 1 of 1: plan.pdf");
    assert_eq!(line(&p, true), "Opening plan.pdf");
    (p.number, p.of, p.done, p.size) = (2, 3, 223 << 20, 2150 << 20);
    let copying = "Copying 2 of 3: plan.pdf, 223 MB of 2.1 GB";
    assert_eq!(line(&p, false), copying);
    assert_eq!(line(&p, true), "Opening plan.pdf, 223 MB of 2.1 GB");
}
