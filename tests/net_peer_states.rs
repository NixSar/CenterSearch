//! What a node tells of its paired machines: reached, or why not.

use std::io::{self, Read};
use std::net::{Ipv4Addr, TcpListener};

use core_protocol::message::MachineState as S;

use super::*;

/// A node that checks its paired machines at every look.
fn checking(folder: PathBuf, name: &str) -> Node {
    let mut c = config(folder, name, answers(5));
    c.check = Some(Duration::ZERO);
    Node::start(c).unwrap()
}

#[test]
fn connected_is_a_machine_that_was_reached_and_holds_this_one() {
    let a = checking(test_dir("state-reached-a"), "a");
    let b = node("state-reached", "b", answers(0));
    pair(&a, &b);
    wait_state(&a, "b", Some(S::Connected));
    // A check is neither a search nor a fault.
    let c = b.counts();
    assert_eq!((c.taken, c.refused, c.failed), (0, 0, 0));
    assert!(b.unpair("a").unwrap());
    wait_state(&a, "b", Some(S::Unpaired));
    b.add_peer("a", &a.public_key()).unwrap();
    wait_state(&a, "b", Some(S::Connected));
}

#[test]
fn a_machine_seen_and_not_reached_does_not_answer() {
    let a = checking(test_dir("state-silent-a"), "a");
    a.add_peer("b", &[9; 32]).unwrap();
    a.add_seen("b", nothing(), &[9; 32]);
    wait_state(&a, "b", Some(S::NotAnswering));
    // It announced an address this computer has in another network.
    a.add_peer("c", &[8; 32]).unwrap();
    a.add_seen("c", loopback(&a), &[8; 32]);
    wait_state(&a, "c", Some(S::NotAnswering));
}

/// Another computer at the address takes every connection and closes it: it
/// cannot say that the paired one, which is off, removed the pairing.
#[test]
fn a_false_machine_cannot_make_a_paired_one_look_unpaired() {
    let a = checking(test_dir("state-false-a"), "a");
    a.add_peer("b", &[9; 32]).unwrap();
    let false_one = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    a.add_seen("b", false_one.local_addr().unwrap(), &[9; 32]);
    for _ in 0..3 {
        drop(false_one.accept().unwrap());
        assert_ne!(state(&a, "b"), Some(S::Unpaired));
    }
    drop(false_one);
    wait_state(&a, "b", Some(S::NotAnswering));
}

#[test]
fn a_check_that_runs_ends_when_the_node_stops() {
    let a = checking(test_dir("state-stop-a"), "a");
    a.add_peer("b", &[9; 32]).unwrap();
    // It takes the connection and says nothing.
    let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    a.add_seen("b", silent.local_addr().unwrap(), &[9; 32]);
    let (mut stream, _) = silent.accept().unwrap();
    a.stop();
    stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut buf = [0; 256];
    let end = loop {
        match stream.read(&mut buf) {
            Ok(0) => break None,
            Ok(_) => {}
            Err(e) => break Some(e.kind()),
        }
    };
    let waits = [io::ErrorKind::TimedOut, io::ErrorKind::WouldBlock];
    assert!(!end.is_some_and(|e| waits.contains(&e)), "still open");
}

#[test]
fn a_renamed_machine_stays_paired_under_the_name_it_had() {
    let a = checking(test_dir("state-renamed-a"), "a");
    let folder = test_dir("state-renamed-b");
    let b = Node::start(config(folder.clone(), "b", answers(5))).unwrap();
    pair(&a, &b);
    wait_state(&a, "b", Some(S::Connected));
    b.stop();
    let b = Node::start(config(folder, "renamed", answers(5))).unwrap();
    a.add_seen("renamed", loopback(&b), &b.public_key());
    wait_state(&a, "b", Some(S::Connected));
    assert_eq!(a.machines().len(), 1);
    let got = ask(&a, LIMIT);
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].machine.as_str(), got[0].total), ("b", 5));
}

#[test]
fn a_machine_of_its_name_with_another_key_is_to_be_paired_again() {
    let a = checking(test_dir("state-again-a"), "a");
    let b = node("state-again", "b", answers(5));
    a.add_peer("b", &b.public_key()).unwrap();
    b.add_peer("a", &a.public_key()).unwrap();
    let other = node("state-again", "other", answers(9));
    a.add_seen("b", loopback(&other), &other.public_key());
    assert_eq!(state(&a, "b"), Some(S::PairAgain));
    assert_eq!(a.machines().len(), 1);
    // The real one is seen too: the other changes nothing.
    a.add_seen("b", loopback(&b), &b.public_key());
    wait_state(&a, "b", Some(S::Connected));
    assert_eq!(ask(&a, LIMIT)[0].total, 5);
}

#[test]
fn a_machine_of_another_version_is_told_and_not_paired() {
    let a = checking(test_dir("state-version-a"), "a");
    a.add_seen_of_other_version("new", nothing(), &[7; 32]);
    assert_eq!(state(&a, "new"), Some(S::OtherVersion));
    assert_eq!(
        a.pair_with("new", "12345678"),
        Err(net_peer::PairError::NotSeen)
    );
    a.add_peer("b", &[6; 32]).unwrap();
    a.add_seen_of_other_version("b", nothing(), &[6; 32]);
    assert_eq!(state(&a, "b"), Some(S::OtherVersion));
}
