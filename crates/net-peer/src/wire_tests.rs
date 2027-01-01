use std::net::{Ipv4Addr, TcpListener};
use std::thread;

use core_protocol::message::{
    MAX_PEER_REQUEST_FRAME, PeerReply, PeerRequest, ResultRow, RowOpen, Sort, SortKey, Timestamp,
};

use super::*;

const LIMIT: Duration = Duration::from_secs(5);

/// Both ends of a connection over loopback. The connecting end expects the
/// key `expected` (the answering end's own when `None`); the answering end
/// knows the connecting key or not.
fn linked(expected: Option<Key>, known: bool) -> (io::Result<Session>, io::Result<(Session, Key)>) {
    let asks = Identity::generate().unwrap();
    let answers = Identity::generate().unwrap();
    let their = expected.unwrap_or(answers.public);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let t = thread::spawn(move || connect(&[addr], LIMIT, &asks, &their));
    let (stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(LIMIT)).unwrap();
    let taken = accept(stream, LIMIT, &answers, |_| known);
    (t.join().unwrap(), taken)
}

fn request() -> PeerRequest {
    PeerRequest::Search {
        id: 3,
        rows: 50,
        text: "plan".into(),
        filters: Vec::new(),
        shortcuts: Vec::new(),
        sort: Sort {
            key: SortKey::Name,
            descending: false,
        },
    }
}

/// 200 rows with long folders: far more than one piece.
fn large_reply() -> PeerReply {
    let row = ResultRow {
        name: "plan.txt".into(),
        folder: "f".repeat(2000),
        size: 1,
        modified: Timestamp(1),
        created: Timestamp(1),
        is_dir: false,
        hidden: false,
        system: false,
        cut: false,
        offline: false,
        open: RowOpen::Nothing,
        line: None,
    };
    PeerReply::Rows {
        id: 3,
        total: 200,
        rows: vec![row; 200],
        text: false,
        files: false,
    }
}

#[test]
fn messages_small_and_large_arrive_as_sent() {
    let (a, b) = linked(None, true);
    let (mut a, (mut b, _)) = (a.unwrap(), b.unwrap());
    a.send(&request()).unwrap();
    assert_eq!(b.recv::<PeerRequest>().unwrap(), request());
    // Sent from a thread of its own: it is more than the system holds for
    // a connection nobody reads.
    let t = thread::spawn(move || {
        b.send(&large_reply()).unwrap();
        b
    });
    assert_eq!(a.recv::<PeerReply>().unwrap(), large_reply());
    let mut b = t.join().unwrap();
    // And once more over the same connection.
    a.send(&request()).unwrap();
    assert_eq!(b.recv::<PeerRequest>().unwrap(), request());
}

#[test]
fn a_frame_larger_than_its_type_allows_is_refused() {
    let (a, b) = linked(None, true);
    let (mut a, (mut b, _)) = (a.unwrap(), b.unwrap());
    // A reply's size where a request is expected.
    let bytes = frame::encode(&large_reply()).unwrap();
    assert!(bytes.len() > MAX_PEER_REQUEST_FRAME);
    let t = thread::spawn(move || {
        let _ = a.send_bytes(&bytes);
    });
    assert!(b.recv::<PeerRequest>().is_err());
    drop(b);
    t.join().unwrap();
}

#[test]
fn an_unknown_key_gets_no_session() {
    let (a, b) = linked(None, false);
    assert!(a.is_err());
    assert!(matches!(b, Err(e) if e.kind() == io::ErrorKind::PermissionDenied));
}

#[test]
fn only_the_holder_of_the_key_says_whether_it_is_paired() {
    let answers = Identity::generate().unwrap();
    let another = Identity::generate().unwrap().public;
    for (their, known, wanted) in [
        (answers.public, true, Reached::Yes),
        (answers.public, false, Reached::Unpaired),
        (another, true, Reached::No),
        (another, false, Reached::No),
    ] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let t = thread::spawn(move || {
            let asks = Identity::generate().unwrap();
            probe(&[addr], LIMIT, &asks, &their, 0, &AtomicBool::new(false))
        });
        let (stream, _) = listener.accept().unwrap();
        let _ = accept(stream, LIMIT, &answers, |_| known);
        assert_eq!(t.join().unwrap(), wanted);
    }
}

#[test]
fn another_key_than_expected_at_the_address_fails() {
    let expected = Identity::generate().unwrap().public;
    let (a, b) = linked(Some(expected), true);
    assert!(a.is_err());
    assert!(b.is_err());
}

#[test]
fn other_first_bytes_are_refused() {
    let answers = Identity::generate().unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let t = thread::spawn(move || {
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        s
    });
    let (stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(LIMIT)).unwrap();
    assert!(accept(stream, LIMIT, &answers, |_| true).is_err());
    drop(t.join().unwrap());
}

/// The "paired" message has a time limit of its own: it is read although
/// it comes after the asking side's handshake limit has run out.
#[test]
fn the_paired_message_is_waited_for_past_the_handshake_limit() {
    let asks = Identity::generate().unwrap();
    let answers = Identity::generate().unwrap();
    let key = answers.public;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let short = Duration::from_millis(400);
    let t = thread::spawn(move || {
        let stream = TcpStream::connect(addr).unwrap();
        let deadline = Some(Instant::now() + short);
        pair_ask(stream, deadline, &asks, "b", "12345678", &key_hint(&key))
    });
    let (mut stream, _) = listener.accept().unwrap();
    // The answering side's handshake limit runs out as well before it
    // sends the message.
    let deadline = Some(Instant::now() + short);
    assert!(matches!(hello(&mut stream, deadline), Ok(Kind::Pair)));
    let answered = pair_answer(stream, deadline, &answers, || {
        Some(Code::new("12345678".into()))
    })
    .unwrap();
    assert_eq!(answered.name, "b");
    thread::sleep(short * 2);
    answered.confirm().unwrap();
    assert_eq!(t.join().unwrap().unwrap(), key);
}
