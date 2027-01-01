//! net-peer: two machines' parts on one machine, over loopback. Machines
//! are paired by handing each the other's key, or by code in
//! `net_peer_pairing.rs`, and found at a fixed address; the tests that
//! announce on the network are ignored and run in the test VMs only.

use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use centersearch_tests::test_dir;
use core_protocol::message::*;
use net_peer::{Answer, Answered, Config, Node};

fn rows(n: usize) -> Vec<ResultRow> {
    (0..n)
        .map(|i| ResultRow {
            name: format!("file-{i}.txt"),
            folder: "/data".into(),
            size: i as u64,
            modified: Timestamp(0),
            created: Timestamp(0),
            is_dir: false,
            hidden: false,
            system: false,
            cut: false,
            offline: false,
            open: RowOpen::Nothing,
            line: None,
        })
        .collect()
}

/// Answers every search with `n` rows.
fn answers(n: usize) -> Answer {
    Arc::new(move |_, req| {
        let PeerRequest::Search { id, .. } = req else {
            return None;
        };
        Some(PeerReply::Rows {
            id: *id,
            total: n as u64,
            rows: rows(n),
            text: false,
            files: false,
        })
    })
}

fn config(folder: PathBuf, name: &str, answer: Answer) -> Config {
    Config {
        name: name.into(),
        folder,
        bind: Ipv4Addr::LOCALHOST.into(),
        port: 0,
        announce: false,
        idle: Duration::from_secs(60),
        check: None,
        most: 10,
        answer,
    }
}

/// A node with a fresh folder of its own.
fn node(dir: &str, name: &str, answer: Answer) -> Node {
    Node::start(config(test_dir(&format!("{dir}-{name}")), name, answer)).unwrap()
}

fn loopback(n: &Node) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, n.port()))
}

/// Pairs the two and tells `a` where `b` is.
fn pair(a: &Node, b: &Node) {
    a.add_peer(b.name(), &b.public_key()).unwrap();
    b.add_peer(a.name(), &a.public_key()).unwrap();
    a.add_seen(b.name(), loopback(b), &b.public_key());
}

fn search() -> PeerRequest {
    search_for(50)
}

fn search_for(rows: u32) -> PeerRequest {
    PeerRequest::Search {
        id: 7,
        rows,
        text: "file".into(),
        filters: Vec::new(),
        shortcuts: Vec::new(),
        sort: Sort {
            key: SortKey::Name,
            descending: false,
        },
    }
}

fn ask(a: &Node, limit: Duration) -> Vec<Answered> {
    match a.ask(&search(), limit) {
        Some(rx) => rx.iter().collect(),
        None => Vec::new(),
    }
}

const LIMIT: Duration = Duration::from_secs(3);

#[cfg(any(windows, target_os = "linux"))]
#[path = "net_peer_service.rs"]
mod service_side;

#[path = "net_peer_hardening.rs"]
mod hardening;

#[path = "net_peer_pairing.rs"]
mod pairing;

#[path = "net_peer_states.rs"]
mod states;

/// The state of the machine `name` as `n` tells it; `None` when it is not
/// listed.
fn state(n: &Node, name: &str) -> Option<MachineState> {
    let all = n.machines();
    all.iter().find(|m| m.name == name).map(|m| m.state)
}

/// Waits until the machine is in this state, or not listed.
fn wait_state(n: &Node, name: &str, wanted: Option<MachineState>) {
    let start = Instant::now();
    while state(n, name) != wanted {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "{name} is {:?}, not {wanted:?}",
            state(n, name)
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_paired_machine_answers_with_its_rows_and_the_count() {
    let a = node("peer-rows", "a", answers(0));
    let b = node("peer-rows", "b", answers(5));
    pair(&a, &b);
    let got = ask(&a, LIMIT);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].machine, "b");
    assert_eq!(got[0].total, 5);
    assert_eq!(got[0].rows, rows(5));
}

#[test]
fn the_kept_connection_is_used_again() {
    let a = node("peer-kept", "a", answers(0));
    let b = node("peer-kept", "b", answers(2));
    pair(&a, &b);
    assert_eq!(ask(&a, LIMIT).len(), 1);
    assert_eq!(ask(&a, LIMIT).len(), 1);
    assert_eq!(b.counts().taken, 1);
}

/// An address nothing listens on. Windows takes about two seconds to say so.
fn nothing() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 1))
}

/// Takes connections and never says a word.
fn silent() -> std::net::TcpListener {
    std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()
}

#[test]
fn a_machine_is_reached_at_whichever_of_its_addresses_works() {
    let a = node("peer-addresses", "a", answers(0));
    let b = node("peer-addresses", "b", answers(4));
    // Another machine has one of the addresses in its own network.
    let c = node("peer-addresses", "c", answers(9));
    a.add_peer(b.name(), &b.public_key()).unwrap();
    b.add_peer(a.name(), &a.public_key()).unwrap();
    let mute = silent();
    let mute = mute.local_addr().unwrap();
    let all = [nothing(), mute, mute, mute, loopback(&c), loopback(&b)];
    a.add_seen_at(b.name(), &all, &b.public_key());
    let start = Instant::now();
    let got = ask(&a, LIMIT);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].total, 4);
    assert!(start.elapsed() < Duration::from_millis(1900));
}

#[test]
fn an_unknown_key_gets_no_results() {
    let a = node("peer-unknown", "a", answers(0));
    let b = node("peer-unknown", "b", answers(5));
    // `a` holds `b`'s key; `b` has never heard of `a`.
    a.add_peer(b.name(), &b.public_key()).unwrap();
    a.add_seen(b.name(), loopback(&b), &b.public_key());
    assert!(ask(&a, LIMIT).is_empty());
    assert_eq!(b.counts().refused, 1);
}

#[test]
fn an_unpaired_key_gets_no_results() {
    let a = node("peer-unpaired", "a", answers(0));
    let b = node("peer-unpaired", "b", answers(5));
    pair(&a, &b);
    assert_eq!(ask(&a, LIMIT).len(), 1);
    assert!(b.unpair("a").unwrap());
    // Neither over the kept connection nor over a new one.
    assert!(ask(&a, LIMIT).is_empty());
    assert!(ask(&a, LIMIT).is_empty());
}

#[test]
fn a_wrong_key_at_the_address_is_not_asked() {
    let a = node("peer-wrong", "a", answers(0));
    let b = node("peer-wrong", "b", answers(5));
    let c = node("peer-wrong", "c", answers(9));
    pair(&a, &b);
    c.add_peer(a.name(), &a.public_key()).unwrap();
    // `c` sits where `b` is said to be.
    a.add_seen(b.name(), loopback(&c), &b.public_key());
    assert!(ask(&a, LIMIT).is_empty());
}

#[test]
fn the_answer_stops_at_the_rows_asked_for() {
    let a = node("peer-asked", "a", answers(0));
    let b = node("peer-asked", "b", answers(1200));
    pair(&a, &b);
    for (asked, given) in [(10, 10), (50, 50), (MAX_PEER_ROWS, 1000)] {
        let rx = a.ask(&search_for(asked), LIMIT).unwrap();
        let got: Vec<Answered> = rx.iter().collect();
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].rows.len(), got[0].total), (given, 1200));
    }
}

#[test]
fn an_answer_with_very_long_paths_is_cut_to_what_one_answer_may_hold() {
    let long: Answer = Arc::new(|_, req| {
        let PeerRequest::Search { id, .. } = req else {
            return None;
        };
        let mut rows = rows(1000);
        for r in &mut rows {
            r.folder = format!("/{}", "x".repeat(MAX_PATH - 1));
        }
        Some(PeerReply::Rows {
            id: *id,
            total: 1000,
            rows,
            text: false,
            files: false,
        })
    });
    let a = node("peer-long", "a", answers(0));
    let b = node("peer-long", "b", long);
    pair(&a, &b);
    let rx = a.ask(&search_for(1000), LIMIT).unwrap();
    let got: Vec<Answered> = rx.iter().collect();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].total, 1000);
    assert!((200..1000).contains(&got[0].rows.len()));
}

#[test]
fn a_silent_machine_is_given_up_after_the_time_limit() {
    let slow: Answer = Arc::new(|_, req| {
        thread::sleep(Duration::from_secs(2));
        let PeerRequest::Search { id, .. } = req else {
            return None;
        };
        Some(PeerReply::Rows {
            id: *id,
            total: 0,
            rows: Vec::new(),
            text: false,
            files: false,
        })
    });
    let a = node("peer-silent", "a", answers(0));
    let b = node("peer-silent", "b", slow);
    pair(&a, &b);
    let start = Instant::now();
    assert!(ask(&a, Duration::from_millis(300)).is_empty());
    assert!(start.elapsed() < Duration::from_millis(1900));
}

#[test]
fn a_machine_not_ticked_or_not_seen_is_not_asked() {
    let a = node("peer-ticked", "a", answers(0));
    let b = node("peer-ticked", "b", answers(5));
    a.add_peer(b.name(), &b.public_key()).unwrap();
    b.add_peer(a.name(), &a.public_key()).unwrap();
    // Paired, not seen on the network.
    assert!(a.ask(&search(), LIMIT).is_none());
    a.add_seen(b.name(), loopback(&b), &b.public_key());
    assert!(a.set_on("b", false).unwrap());
    assert!(a.ask(&search(), LIMIT).is_none());
    assert!(a.set_on("b", true).unwrap());
    assert_eq!(ask(&a, LIMIT).len(), 1);
}

#[test]
fn machines_are_listed_with_their_state() {
    let a = node("peer-list", "a", answers(0));
    let b = node("peer-list", "b", answers(0));
    let c = node("peer-list", "c", answers(0));
    a.add_peer(b.name(), &b.public_key()).unwrap();
    a.add_seen(c.name(), loopback(&c), &c.public_key());
    let list = a.machines();
    let of = |name: &str| list.iter().find(|m| m.name == name).unwrap();
    assert_eq!(list.len(), 2);
    assert!(of("b").paired && of("b").on);
    assert_eq!(of("b").state, MachineState::Offline);
    assert!(!of("c").paired && !of("c").on);
    assert_eq!(of("c").state, MachineState::Connected);
    // Seen is not yet reached; an answer tells that it is.
    b.add_peer(a.name(), &a.public_key()).unwrap();
    a.add_seen(b.name(), loopback(&b), &b.public_key());
    assert_eq!(state(&a, "b"), Some(MachineState::Offline));
    assert_eq!(ask(&a, LIMIT).len(), 1);
    assert_eq!(state(&a, "b"), Some(MachineState::Connected));
}

#[test]
fn the_key_and_the_paired_machines_are_kept_and_unpair_removes() {
    let folder = test_dir("peer-kept-files-a");
    let again = || Node::start(config(folder.clone(), "a", answers(0))).unwrap();
    let a = again();
    let b = node("peer-kept-files", "b", answers(0));
    a.add_peer(b.name(), &b.public_key()).unwrap();
    assert!(a.set_on("b", false).unwrap());
    let key = a.public_key();
    a.stop();

    let a = again();
    assert_eq!(a.public_key(), key);
    let list = a.machines();
    assert_eq!(list.len(), 1);
    assert!(list[0].name == "b" && list[0].paired && !list[0].on);
    assert!(a.unpair("b").unwrap());
    assert!(!a.unpair("b").unwrap());
    a.stop();

    let a = again();
    assert!(a.machines().is_empty());
}

/// Whether the other end closed the connection within two seconds.
fn closed(mut s: TcpStream) -> bool {
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut byte = [0u8; 1];
    match s.read(&mut byte) {
        Ok(n) => n == 0,
        Err(e) => !matches!(
            e.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ),
    }
}

#[test]
fn at_most_64_connections_are_taken_and_4_unproven_from_one_address() {
    let b = node("peer-64", "b", answers(1));
    // Sixty machines that proved their keys, each with its kept connection.
    let proven: Vec<Node> = (0..60)
        .map(|i| {
            let a = node("peer-64", &format!("a{i}"), answers(0));
            pair(&a, &b);
            assert_eq!(ask(&a, LIMIT).len(), 1);
            a
        })
        .collect();
    // Four connections that have proven nothing; a fifth is not taken.
    let held: Vec<TcpStream> = (0..4)
        .map(|_| TcpStream::connect(loopback(&b)).unwrap())
        .collect();
    assert!(closed(TcpStream::connect(loopback(&b)).unwrap()));
    assert_eq!(b.counts().refused, 1);
    // Sixty-four are served now: one more, paired or not, is not taken.
    let late = node("peer-64", "late", answers(0));
    pair(&late, &b);
    assert!(ask(&late, LIMIT).is_empty());
    assert_eq!(b.counts().refused, 2);
    drop((held, proven));
}

#[test]
fn thirty_two_machines_all_ask_one_at_the_same_time() {
    let b = node("peer-32", "b", answers(300));
    let all: Vec<Node> = (0..32)
        .map(|i| {
            let a = node("peer-32", &format!("a{i}"), answers(0));
            pair(&a, &b);
            // Each has proven its key: all share one address here.
            assert_eq!(ask(&a, LIMIT).len(), 1);
            a
        })
        .collect();
    for _ in 0..5 {
        thread::scope(|s| {
            let asked: Vec<_> = all.iter().map(|a| s.spawn(|| ask(a, LIMIT))).collect();
            for one in asked {
                let got = one.join().unwrap();
                assert_eq!(got.len(), 1);
                assert_eq!((got[0].rows.len(), got[0].total), (50, 300));
            }
        });
    }
    assert_eq!((b.counts().taken, b.counts().refused), (32, 0));
    // One asks all the others too.
    for a in &all {
        pair(&b, a);
    }
    assert_eq!(ask(&b, LIMIT).len(), 32);
}

#[test]
fn a_silent_connection_is_closed() {
    let mut c = config(test_dir("peer-idle-b"), "b", answers(0));
    c.idle = Duration::from_millis(200);
    let b = Node::start(c).unwrap();
    assert!(closed(TcpStream::connect(loopback(&b)).unwrap()));
}

#[test]
fn a_stopped_node_listens_no_more() {
    let b = node("peer-stop", "b", answers(0));
    let at = loopback(&b);
    b.stop();
    assert!(TcpStream::connect_timeout(&at, Duration::from_millis(500)).is_err());
}

/// Announces on the network: run in the test VMs only.
#[test]
#[ignore]
fn two_nodes_find_each_other_search_and_unpair() {
    let announced = |name: &str, n: usize| {
        let mut c = config(test_dir(&format!("peer-mdns-{name}")), name, answers(n));
        c.announce = true;
        c.bind = Ipv4Addr::UNSPECIFIED.into();
        c.check = Some(net_peer::CHECK);
        Node::start(c).unwrap()
    };
    let a = announced("cs-test-a", 0);
    let b = announced("cs-test-b", 5);
    let seen = |n: &Node, other: &str| state(n, other) == Some(MachineState::Connected);
    let start = Instant::now();
    while !(seen(&a, "cs-test-b") && seen(&b, "cs-test-a")) {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "the nodes did not find each other"
        );
        thread::sleep(Duration::from_millis(200));
    }
    assert!(a.machines().iter().all(|m| !m.paired));

    // A wrong code pairs nothing; the right one, typed after it, does.
    let code = b.show_code().unwrap();
    let wrong = if code == "00000000" {
        "00000001"
    } else {
        "00000000"
    };
    assert_eq!(
        a.pair_with("cs-test-b", wrong),
        Err(net_peer::PairError::NoMatch)
    );
    assert!(a.machines().iter().all(|m| !m.paired));
    assert_eq!(a.pair_with("cs-test-b", &code), Ok(()));
    assert!(
        b.machines()
            .iter()
            .any(|m| m.name == "cs-test-a" && m.paired)
    );
    wait_state(&a, "cs-test-b", Some(MachineState::Connected));
    wait_state(&b, "cs-test-a", Some(MachineState::Connected));
    let got = ask(&a, LIMIT);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].machine, "cs-test-b");
    assert_eq!(got[0].rows, rows(5));

    assert!(b.unpair("cs-test-a").unwrap());
    assert!(ask(&a, LIMIT).is_empty());
    wait_state(&a, "cs-test-b", Some(MachineState::Unpaired));

    // It signs off: gone at once, not when its time has run out.
    b.stop();
    wait_state(&a, "cs-test-b", Some(MachineState::Offline));
}
