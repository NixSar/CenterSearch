//! net-peer against machines that misbehave: slow senders, false
//! announcements, and a node that was stopped.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use core_protocol::message::MachineState;

use super::{LIMIT, answers, ask, closed, loopback, node, pair, state};

#[test]
fn a_stopped_node_answers_no_more_over_a_kept_connection() {
    let a = node("peer-hard-stop", "a", answers(0));
    let b = node("peer-hard-stop", "b", answers(5));
    pair(&a, &b);
    assert_eq!(ask(&a, LIMIT).len(), 1);
    b.stop();
    assert!(ask(&a, LIMIT).is_empty());
}

#[test]
fn an_announcement_under_a_paired_name_with_another_key_is_not_taken() {
    let a = node("peer-hard-name", "a", answers(0));
    let b = node("peer-hard-name", "b", answers(5));
    let c = node("peer-hard-name", "c", answers(9));
    pair(&a, &b);
    // Another machine says it is `b`.
    a.add_seen("b", loopback(&c), &c.public_key());
    let got = ask(&a, LIMIT);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].total, 5);
    assert_eq!(state(&a, "b"), Some(MachineState::Connected));
    assert_eq!(a.machines().len(), 1);
}

#[test]
fn the_machines_kept_from_the_network_are_limited_and_have_plain_names() {
    let a = node("peer-hard-many", "a", answers(0));
    let b = node("peer-hard-many", "b", answers(0));
    let at = loopback(&b);
    a.add_seen("bad\u{7}name", at, &[1; 32]);
    a.add_seen(&"x".repeat(300), at, &[1; 32]);
    a.add_seen("", at, &[1; 32]);
    assert!(a.machines().is_empty());
    for i in 0..300u16 {
        let mut key = [1; 32];
        key[..2].copy_from_slice(&i.to_be_bytes());
        a.add_seen(&format!("machine-{i:03}"), at, &key);
    }
    assert_eq!(a.machines().len(), 256);
    // A paired machine is still taken.
    a.add_peer("b", &b.public_key()).unwrap();
    b.add_peer("a", &a.public_key()).unwrap();
    a.add_seen("b", at, &b.public_key());
    assert_eq!(a.machines().len(), 256);
    assert_eq!(ask(&a, LIMIT).len(), 1);
}

#[test]
fn an_answer_sent_a_byte_at_a_time_is_given_up_at_the_time_limit() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let at = listener.local_addr().unwrap();
    // Says a long piece follows, then sends it a byte at a time.
    let trickle = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(4) {
            if s.write_all(&[0xFF]).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    });
    let a = node("peer-hard-trickle", "a", answers(0));
    a.add_peer("b", &[9; 32]).unwrap();
    a.add_seen("b", at, &[9; 32]);
    let start = Instant::now();
    assert!(ask(&a, Duration::from_millis(500)).is_empty());
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
    trickle.join().unwrap();
}

#[test]
fn a_hello_sent_a_byte_at_a_time_does_not_hold_a_connection() {
    let mut c = super::config(
        centersearch_tests::test_dir("peer-hard-hello-b"),
        "b",
        answers(0),
    );
    c.idle = Duration::from_millis(300);
    let b = net_peer::Node::start(c).unwrap();
    let at: SocketAddr = loopback(&b);
    let mut s = TcpStream::connect(at).unwrap();
    // The hello, the length of a long piece, then the piece byte by byte.
    let mut bytes = vec![b'C', b'S', b'P', 1, 1, 0xFF, 0xFF];
    bytes.resize(20, 0);
    let start = Instant::now();
    for byte in bytes {
        if start.elapsed() > Duration::from_millis(1200) {
            break;
        }
        let _ = s.write_all(&[byte]);
        thread::sleep(Duration::from_millis(100));
    }
    // Given up long before the last byte arrived.
    assert_eq!(b.counts().failed, 1);
}

#[test]
fn a_handshake_sent_again_does_not_count_as_a_paired_machine() {
    let b = node("peer-hard-replay", "b", answers(5));
    let a = node("peer-hard-replay", "a", answers(0));
    pair(&a, &b);
    // Someone in the way keeps what `a` sends first.
    let between = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    a.add_seen("b", between.local_addr().unwrap(), &b.public_key());
    let seen = thread::spawn(move || {
        let (mut s, _) = between.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let (mut all, mut part) = (Vec::new(), [0; 1024]);
        while let Ok(n @ 1..) = s.read(&mut part) {
            all.extend_from_slice(&part[..n]);
        }
        all
    });
    assert!(ask(&a, Duration::from_secs(1)).is_empty());
    let first = seen.join().unwrap();

    let held: Vec<TcpStream> = (0..4)
        .map(|_| {
            let mut s = TcpStream::connect(loopback(&b)).unwrap();
            s.write_all(&first).unwrap();
            s.set_read_timeout(Some(LIMIT)).unwrap();
            // Its handshake is answered, and nothing more is known of it.
            s.read_exact(&mut [0; 2]).unwrap();
            s
        })
        .collect();
    assert_eq!(b.counts().taken, 0);
    assert!(closed(TcpStream::connect(loopback(&b)).unwrap()));
    drop(held);
}
