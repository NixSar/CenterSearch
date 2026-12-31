//! Files copied between paired machines, the service's side: the service
//! gives its files to a plain node, and asks one for the window.

use std::io::Write;
use std::sync::Arc;

use core_protocol::message::{
    FileAsk, FileRefusal, FileReply, MAX_FILE_PIECE, PeerReply, PeerRequest, Timestamp,
};
use net_peer::{Answer, Node};
use sha2::{Digest, Sha256};

use super::super::{config, rows};
use super::*;

const COPY: u64 = 5;

/// A service with a drive that holds `big.bin`, more than two pieces long,
/// and the folder `trip`, and the node `a` paired with it.
struct Giver {
    s: Setup,
    svc: Service,
    a: Node,
    a_folder: PathBuf,
    big: PathBuf,
    bytes: Vec<u8>,
    _tray: Tray,
}

fn giver(name: &str) -> Giver {
    let s = Setup::new(name, true, true);
    let drive = s.drive();
    let big = drive.root.join("big.bin");
    let bytes: Vec<u8> = (0..MAX_FILE_PIECE * 2 + 7)
        .map(|i| (i % 251) as u8)
        .collect();
    fs::write(&big, &bytes).unwrap();
    let trip = drive.root.join("trip");
    fs::create_dir_all(trip.join("node_modules")).unwrap();
    fs::write(trip.join("a.txt"), "text").unwrap();
    // On Windows the ignore list keeps it out of the index.
    fs::write(trip.join("node_modules").join("b.js"), "code").unwrap();
    let svc = s.start(vec![drive]);
    let mut tray = Tray::connect(&s);
    let start = Instant::now();
    while !tray
        .status()
        .sources
        .iter()
        .any(|d| d.state == SourceState::Online && d.entries >= 6)
    {
        assert!(start.elapsed() < WAIT, "the drive was not scanned");
        thread::sleep(Duration::from_millis(50));
    }
    let a_folder = test_dir(&format!("peer-{name}-a"));
    let a = Node::start(config(a_folder.clone(), "a", answers(0))).unwrap();
    knows(&a, &svc);
    svc.peer_node(|n| n.add_peer("a", &a.public_key()).unwrap());
    Giver {
        s,
        svc,
        a,
        a_folder,
        big,
        bytes,
        _tray: tray,
    }
}

/// `a` holds the service's key and knows where it is.
fn knows(a: &Node, svc: &Service) {
    let (key, at) = svc.peer_node(|n| (n.public_key(), loopback(n))).unwrap();
    a.add_peer("svc", &key).unwrap();
    a.add_seen("svc", at, &key);
}

fn asks(a: &Node, ask: FileAsk) -> Option<FileReply> {
    asks_for(a, COPY, ask)
}

fn asks_for(a: &Node, copy: u64, ask: FileAsk) -> Option<FileReply> {
    let req = PeerRequest::File { id: 3, copy, ask };
    match a.ask_job("svc", &req)?.run(LIMIT)? {
        PeerReply::File { reply, .. } => Some(reply),
        other => panic!("not about a file: {other:?}"),
    }
}

fn opens(a: &Node, path: &std::path::Path) -> Option<FileReply> {
    let path = path.display().to_string();
    asks(a, FileAsk::Open { path })
}

fn piece(a: &Node, offset: usize) -> (Vec<u8>, Option<[u8; 32]>) {
    let offset = offset as u64;
    match asks(a, FileAsk::Piece { offset }) {
        Some(FileReply::Piece { bytes, end }) => (bytes, end),
        other => panic!("no piece: {other:?}"),
    }
}

/// The names in the folder at `path` after `after`, and whether each is a
/// folder.
fn lists(a: &Node, path: &std::path::Path, after: &str) -> Vec<(String, bool)> {
    let path = path.display().to_string();
    let after = after.to_owned();
    match asks(a, FileAsk::List { path, after }) {
        Some(FileReply::Listed { entries, more }) => {
            assert!(!more);
            entries.into_iter().map(|e| (e.name, e.folder)).collect()
        }
        other => panic!("not listed: {other:?}"),
    }
}

fn refusal(reply: Option<FileReply>) -> FileRefusal {
    match reply {
        Some(FileReply::Refused(why)) => why,
        other => panic!("not refused: {other:?}"),
    }
}

impl Giver {
    fn allow(&self, on: bool) {
        let done = self.svc.peer_node(|n| n.set_files("a", on).unwrap());
        assert_eq!(done, Some(true));
    }

    fn open_big(&self) {
        let opened = opens(&self.a, &self.big);
        let size = self.bytes.len() as u64;
        assert!(
            matches!(opened, Some(FileReply::Opened { size: s, .. }) if s == size),
            "{opened:?}"
        );
    }
}

#[test]
fn a_file_is_given_whole_with_its_sum() {
    let g = giver("copy-whole");
    g.allow(true);
    g.open_big();
    let mut got = Vec::new();
    let end = loop {
        let (bytes, end) = piece(&g.a, got.len());
        got.extend(bytes);
        if let Some(end) = end {
            break end;
        }
    };
    assert!(got == g.bytes);
    assert_eq!(end, <[u8; 32]>::from(Sha256::digest(&g.bytes)));
    assert_eq!(asks(&g.a, FileAsk::Close), Some(FileReply::Closed));
    // Closed: nothing more of it is given.
    let after = refusal(asks(&g.a, FileAsk::Piece { offset: 0 }));
    assert_eq!(after, FileRefusal::Interrupted);
}

#[test]
fn a_file_is_given_only_with_permission_which_ends_a_copy_when_taken_away() {
    let g = giver("copy-permission");
    assert_eq!(refusal(opens(&g.a, &g.big)), FileRefusal::NotAllowed);
    let list = FileAsk::List {
        path: g.big.with_file_name("trip").display().to_string(),
        after: String::new(),
    };
    assert_eq!(refusal(asks(&g.a, list)), FileRefusal::NotAllowed);

    g.allow(true);
    g.open_big();
    piece(&g.a, 0);
    g.allow(false);
    let next = FileAsk::Piece {
        offset: MAX_FILE_PIECE as u64,
    };
    let why = refusal(asks(&g.a, next.clone()));
    assert_eq!(why, FileRefusal::NotAllowed);

    // Allowed again, the copy that was ended does not go on.
    g.allow(true);
    let why = refusal(asks(&g.a, next));
    assert_eq!(why, FileRefusal::Interrupted);

    // An unpaired machine gets no answer at all.
    g.open_big();
    assert_eq!(g.svc.peer_node(|n| n.unpair("a").unwrap()), Some(true));
    assert_eq!(asks(&g.a, FileAsk::Piece { offset: 0 }), None);
}

#[test]
fn only_files_of_the_index_are_given() {
    let g = giver("copy-outside");
    g.allow(true);
    let outside = g.s.dir.join("outside.txt");
    fs::write(&outside, "private").unwrap();
    let around = g.big.with_file_name("..").join("outside.txt");
    let settings = g.s.folders.settings_file();
    for path in [&outside, &around, &settings] {
        let why = refusal(opens(&g.a, path));
        assert_eq!(why, FileRefusal::NotAvailable, "{path:?}");
        let list = FileAsk::List {
            path: path.parent().unwrap().display().to_string(),
            after: String::new(),
        };
        let why = refusal(asks(&g.a, list));
        assert_eq!(why, FileRefusal::NotAvailable, "{path:?}");
    }
}

#[test]
fn a_folder_of_the_index_is_given_with_everything_in_it() {
    let g = giver("copy-folder");
    g.allow(true);
    let trip = g.big.with_file_name("trip");
    let inner = trip.join("node_modules");
    let entry = |name: &str, folder| (name.to_owned(), folder);
    let all = [entry("a.txt", false), entry("node_modules", true)];
    assert_eq!(lists(&g.a, &trip, ""), all);
    assert_eq!(lists(&g.a, &trip, "a.txt"), all[1..]);
    assert_eq!(lists(&g.a, &inner, ""), [entry("b.js", false)]);
    let opened = opens(&g.a, &inner.join("b.js"));
    assert!(
        matches!(opened, Some(FileReply::Opened { size: 4, .. })),
        "{opened:?}"
    );
}

#[test]
fn a_machine_waits_for_its_turn_after_a_few_files() {
    let g = giver("copy-turns");
    g.allow(true);
    let open = |copy| {
        let path = g.big.display().to_string();
        asks_for(&g.a, copy, FileAsk::Open { path }).unwrap()
    };
    for copy in 0..4 {
        assert!(matches!(open(copy), FileReply::Opened { .. }));
    }
    assert_eq!(open(4), FileReply::Wait);
    let closed = asks_for(&g.a, 2, FileAsk::Close);
    assert_eq!(closed, Some(FileReply::Closed));
    assert!(matches!(open(4), FileReply::Opened { .. }));
}

#[test]
fn a_file_that_changes_on_the_way_is_not_given_further() {
    let g = giver("copy-changed");
    g.allow(true);
    g.open_big();
    piece(&g.a, 0);
    let mut file = fs::OpenOptions::new().append(true).open(&g.big).unwrap();
    file.write_all(b"more").unwrap();
    drop(file);
    let next = FileAsk::Piece {
        offset: MAX_FILE_PIECE as u64,
    };
    let why = refusal(asks(&g.a, next));
    assert_eq!(why, FileRefusal::Interrupted);
}

#[test]
fn a_copy_goes_on_after_the_connection_was_lost() {
    let g = giver("copy-lost");
    g.allow(true);
    g.open_big();
    let mut got = piece(&g.a, 0).0;
    // The node starts anew with its key: every connection is a new one.
    g.a.stop();
    let a = Node::start(config(g.a_folder, "a", answers(0))).unwrap();
    knows(&a, &g.svc);
    // The last piece once more, as when its answer got lost, then the rest.
    assert!(piece(&a, 0).0 == got);
    loop {
        let (bytes, end) = piece(&a, got.len());
        got.extend(bytes);
        if end.is_some() {
            break;
        }
    }
    assert!(got == g.bytes);
}

/// The node `b` that lets the service copy, and answers about a file.
fn lends(files: bool) -> Answer {
    Arc::new(move |_, req| match req {
        PeerRequest::Search { id, .. } => Some(PeerReply::Rows {
            id: *id,
            total: 2,
            rows: rows(2),
            text: false,
            files,
        }),
        PeerRequest::File { id, ask, .. } => Some(PeerReply::File {
            id: *id,
            reply: match ask {
                FileAsk::Open { .. } => FileReply::Opened {
                    size: 4,
                    modified: Timestamp(9),
                },
                FileAsk::Piece { .. } => FileReply::Piece {
                    bytes: b"text".to_vec(),
                    end: Some([1; 32]),
                },
                FileAsk::Close => FileReply::Closed,
                FileAsk::List { .. } => FileReply::Listed {
                    entries: Vec::new(),
                    more: false,
                },
            },
        }),
        _ => None,
    })
}

#[test]
fn the_window_copies_through_the_service() {
    let s = Setup::new("copy-window", true, false);
    let svc = s.start(Vec::new());
    let mut tray = Tray::connect(&s);
    let b = node("peer-copy-window", "b", lends(true));
    b.add_peer("svc", &svc.peer_node(|n| n.public_key()).unwrap())
        .unwrap();
    svc.peer_node(|n| {
        n.add_peer("b", &b.public_key()).unwrap();
        n.add_seen("b", loopback(&b), &b.public_key());
    });
    let found = tray.search("file");
    let open = found.iter().find_map(|r| match r {
        ServiceReply::Results(r) => Some(r.rows[0].open.clone()),
        _ => None,
    });
    assert_eq!(open, Some(RowOpen::Copy));

    let mut about = |machine: &str, ask| {
        let id = tray.id();
        let machine = machine.into();
        let ask = TrayRequest::File {
            id,
            machine,
            copy: COPY,
            ask,
        };
        tray.link.send(&ask).unwrap();
        match tray.answer() {
            ServiceReply::File { id: got, reply } if got == id => reply,
            other => panic!("not about a file: {other:?}"),
        }
    };
    let path = "/data/file-0.txt".to_owned();
    let opened = about("b", FileAsk::Open { path: path.clone() });
    let modified = Timestamp(9);
    assert_eq!(opened, FileReply::Opened { size: 4, modified });
    let text = FileReply::Piece {
        bytes: b"text".to_vec(),
        end: Some([1; 32]),
    };
    assert_eq!(about("b", FileAsk::Piece { offset: 0 }), text);
    assert_eq!(about("b", FileAsk::Close), FileReply::Closed);
    let nobody = about("nobody", FileAsk::Open { path: path.clone() });
    assert_eq!(nobody, FileReply::Refused(FileRefusal::NotAvailable));

    // Gone from the network, the machine may be asked again.
    b.stop();
    let gone = about("b", FileAsk::Open { path });
    assert_eq!(gone, FileReply::NoAnswer);
}

#[test]
fn copying_is_allowed_for_each_machine_and_off_at_first() {
    let s = Setup::new("copy-allow", true, false);
    let svc = s.start(Vec::new());
    let mut tray = Tray::connect(&s);
    let b = node("peer-copy-allow", "b", answers(0));
    svc.peer_node(|n| n.add_peer("b", &b.public_key()).unwrap());
    assert!(!tray.peers().machines[0].files);
    let allow = |machine: &str| {
        let machine = machine.to_owned();
        move |id| TrayRequest::SetMachineFiles {
            id,
            machine,
            on: true,
        }
    };
    assert_eq!(tray.command(allow("b")), Ok(()));
    assert!(tray.peers().machines[0].files);
    assert!(tray.command(allow("c")).is_err());

    drop(tray);
    svc.stop();
    let _svc = s.start(Vec::new());
    assert!(Tray::connect(&s).peers().machines[0].files);
}
