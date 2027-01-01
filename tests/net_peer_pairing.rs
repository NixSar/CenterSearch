//! Pairing two nodes by code, over loopback.

use net_peer::{PairError, PairOutcome};

use super::*;

/// `b` shows a code; `a` knows where `b` is.
fn showing(dir: &str) -> (Node, Node, String) {
    let a = node(dir, "a", answers(0));
    let b = node(dir, "b", answers(5));
    a.add_seen(b.name(), loopback(&b), &b.public_key());
    let code = b.show_code().unwrap();
    (a, b, code)
}

fn paired(n: &Node, name: &str) -> bool {
    n.machines().iter().any(|m| m.name == name && m.paired)
}

/// A code that is not `code`.
fn other(code: &str) -> String {
    if code == "00000000" {
        "00000001".into()
    } else {
        "00000000".into()
    }
}

#[test]
fn the_right_code_pairs_both_sides() {
    let (a, b, code) = showing("pair-right");
    assert_eq!(b.pairing().code.as_deref(), Some(code.as_str()));
    assert!(b.pairing().seconds_left > 100);
    assert_eq!(a.pair_with("b", &code), Ok(()));
    assert!(paired(&a, "b"));
    assert!(paired(&b, "a"));
    let state = b.pairing();
    assert_eq!(state.code, None);
    assert_eq!(state.last, Some(PairOutcome::Paired("a".into())));
    // Each holds the other's real key: a search is answered.
    let got = ask(&a, LIMIT);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].total, 5);
}

#[test]
fn a_machine_with_several_addresses_is_paired_and_a_wrong_code_counts_once() {
    let (a, b, code) = showing("pair-addresses");
    // Other machines have some of the addresses in their own networks: one
    // that says nothing and one that shows a code too.
    let mute = silent();
    let c = node("pair-addresses", "c", answers(0));
    assert!(c.offer_code(&other(&code), Duration::from_secs(60)));
    let mute_at = mute.local_addr().unwrap();
    let all = [nothing(), mute_at, loopback(&c), loopback(&b), loopback(&b)];
    a.add_seen_at("b", &all, &b.public_key());
    // Two of the code's three attempts.
    for _ in 0..2 {
        assert_eq!(a.pair_with("b", &other(&code)), Err(PairError::NoMatch));
    }
    assert_eq!(a.pair_with("b", &code), Ok(()));
    assert!(paired(&a, "b") && paired(&b, "a") && !paired(&c, "a"));
}

#[test]
fn another_program_at_one_of_the_addresses_does_not_stop_a_pairing() {
    use std::io::Write;
    let (a, b, code) = showing("pair-babble");
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = other.local_addr().unwrap();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for mut stream in other.incoming().flatten() {
            let _ = stream.write_all(&[b'a'; 200]);
            held.push(stream);
        }
    });
    // Of the loopback connections the first one made is the first one tried;
    // several make it likely that the other program is among them.
    a.add_seen_at("b", &[at, at, loopback(&b)], &b.public_key());
    assert_eq!(a.pair_with("b", &code), Ok(()));
    assert!(paired(&a, "b") && paired(&b, "a"));
}

#[test]
fn the_code_is_taken_as_typed_with_its_dash() {
    let (a, b, code) = showing("pair-dash");
    let typed = format!("{}-{}", &code[..4], &code[4..]);
    assert_eq!(a.pair_with("b", &typed), Ok(()));
    assert!(paired(&b, "a"));
}

#[test]
fn pairing_is_kept_in_the_folder() {
    let dir_a = test_dir("pair-kept-a");
    let dir_b = test_dir("pair-kept-b");
    let a = Node::start(config(dir_a.clone(), "a", answers(0))).unwrap();
    let b = Node::start(config(dir_b.clone(), "b", answers(0))).unwrap();
    a.add_seen("b", loopback(&b), &b.public_key());
    let code = b.show_code().unwrap();
    assert_eq!(a.pair_with("b", &code), Ok(()));
    a.stop();
    b.stop();
    let a = Node::start(config(dir_a, "a", answers(0))).unwrap();
    let b = Node::start(config(dir_b, "b", answers(0))).unwrap();
    assert!(paired(&a, "b"));
    assert!(paired(&b, "a"));
}

#[test]
fn a_wrong_code_fails_on_both_sides_and_leaves_the_code() {
    let (a, b, code) = showing("pair-wrong");
    assert_eq!(a.pair_with("b", &other(&code)), Err(PairError::NoMatch));
    assert!(!paired(&a, "b"));
    assert!(!paired(&b, "a"));
    let state = b.pairing();
    assert_eq!(state.code.as_deref(), Some(code.as_str()));
    assert_eq!(state.last, Some(PairOutcome::NoMatch));
    // The code takes three attempts: the right one pairs now.
    assert_eq!(a.pair_with("b", &code), Ok(()));
    assert!(paired(&b, "a"));
    assert_eq!(b.pairing().last, Some(PairOutcome::Paired("a".into())));
}

#[test]
fn three_wrong_codes_end_the_code() {
    let (a, b, code) = showing("pair-three");
    for _ in 0..3 {
        assert_eq!(b.pairing().code.as_deref(), Some(code.as_str()));
        assert_eq!(a.pair_with("b", &other(&code)), Err(PairError::NoMatch));
    }
    let state = b.pairing();
    assert_eq!(state.code, None);
    assert_eq!(state.last, Some(PairOutcome::NoMatch));
    // The right one is refused now.
    assert_eq!(a.pair_with("b", &code), Err(PairError::NoMatch));
    assert!(!paired(&b, "a"));
}

#[test]
fn a_pairing_begun_before_its_node_stopped_stores_nothing() {
    let dir = test_dir("pair-stopped-a");
    let a = Node::start(config(dir.clone(), "a", answers(0))).unwrap();
    let b = node("pair-stopped", "b", answers(0));
    a.add_seen("b", loopback(&b), &b.public_key());
    let code = b.show_code().unwrap();
    let job = a.pair_job("b", &code).unwrap();
    a.stop();
    assert!(job.run().is_err());
    // Nothing reached `b`: its code stands and no one is paired.
    assert_eq!(b.pairing().code.as_deref(), Some(code.as_str()));
    assert_eq!(b.pairing().last, None);
    let a = Node::start(config(dir, "a", answers(0))).unwrap();
    assert!(!paired(&a, "b"));
}

#[test]
fn a_used_code_is_refused() {
    let (a, b, code) = showing("pair-used");
    assert_eq!(a.pair_with("b", &code), Ok(()));
    let c = node("pair-used", "c", answers(0));
    c.add_seen("b", loopback(&b), &b.public_key());
    assert_eq!(c.pair_with("b", &code), Err(PairError::NoMatch));
    assert!(!paired(&b, "c"));
    assert!(!paired(&c, "b"));
}

#[test]
fn a_code_past_its_time_is_refused() {
    let a = node("pair-late", "a", answers(0));
    let b = node("pair-late", "b", answers(0));
    a.add_seen("b", loopback(&b), &b.public_key());
    assert!(b.offer_code("12345678", Duration::from_millis(50)));
    thread::sleep(Duration::from_millis(150));
    assert_eq!(b.pairing().code, None);
    assert_eq!(a.pair_with("b", "12345678"), Err(PairError::NoMatch));
    assert!(!paired(&b, "a"));
}

#[test]
fn without_a_code_showing_there_is_no_answer() {
    let a = node("pair-none", "a", answers(0));
    let b = node("pair-none", "b", answers(0));
    a.add_seen("b", loopback(&b), &b.public_key());
    assert_eq!(a.pair_with("b", "12345678"), Err(PairError::NoMatch));
    assert_eq!(b.counts().refused, 1);
    assert_eq!(b.pairing().last, None);
    assert!(!paired(&b, "a"));
}

#[test]
fn a_new_code_takes_the_place_of_the_one_before() {
    let (a, b, first) = showing("pair-new");
    let second = b.show_code().unwrap();
    if first != second {
        assert_eq!(a.pair_with("b", &first), Err(PairError::NoMatch));
    }
}

#[test]
fn what_is_no_code_and_a_machine_not_seen_are_refused_at_once() {
    let (a, b, code) = showing("pair-bad");
    assert_eq!(a.pair_with("b", "1234"), Err(PairError::BadCode));
    assert_eq!(a.pair_with("nobody", &code), Err(PairError::NotSeen));
    assert!(!b.offer_code("12-34", Duration::from_secs(1)));
    // Neither reached `b`: its code still stands.
    assert_eq!(b.pairing().code.as_deref(), Some(code.as_str()));
}

#[test]
fn a_paired_machines_name_is_not_given_to_another_key() {
    let (a, b, code) = showing("pair-name");
    // `b` holds a machine named "a" already, under another key.
    let first = node("pair-name", "first", answers(0));
    b.add_peer("a", &first.public_key()).unwrap();
    // A wrong code is not told so.
    assert_eq!(a.pair_with("b", &other(&code)), Err(PairError::NoMatch));
    let code = b.show_code().unwrap();
    assert_eq!(a.pair_with("b", &code), Err(PairError::TheyHaveOne));
    assert_eq!(b.pairing().last, Some(PairOutcome::NameTaken("a".into())));
    // It took one attempt; the code stays for the other two.
    assert_eq!(b.pairing().code.as_deref(), Some(code.as_str()));
    assert!(!paired(&a, "b"));
    // The first one is still the one answered.
    first.add_peer("b", &b.public_key()).unwrap();
    first.add_seen("b", loopback(&b), &b.public_key());
    assert_eq!(ask(&first, LIMIT).len(), 1);

    // The asking side refuses at once, before it connects.
    let code = b.show_code().unwrap();
    first.unpair("b").unwrap();
    let other = node("pair-name", "other", answers(0));
    first.add_peer("b", &other.public_key()).unwrap();
    assert_eq!(first.pair_with("b", &code), Err(PairError::NameTaken));
    assert_eq!(b.pairing().code.as_deref(), Some(code.as_str()));
}

#[test]
fn with_the_most_paired_the_machine_that_shows_the_code_says_so_on_both() {
    let (a, b, code) = showing("pair-full-there");
    let first = node("pair-full-there", "first", answers(0));
    pair(&first, &b);
    b.set_most(1);
    assert_eq!(a.pair_with("b", &code), Err(PairError::TheyAreFull));
    assert_eq!(b.pairing().last, Some(PairOutcome::Full("a".into())));
    assert!(!paired(&a, "b") && !paired(&b, "a"));
    // A wrong code is not told that there is no room.
    assert_eq!(a.pair_with("b", &other(&code)), Err(PairError::NoMatch));
    // The one paired already stays, and a higher number makes room.
    assert_eq!(ask(&first, LIMIT).len(), 1);
    b.set_most(2);
    assert_eq!(a.pair_with("b", &code), Ok(()));
    b.set_most(1);
    assert!(paired(&b, "a") && paired(&b, "first"));
}

#[test]
fn with_the_most_paired_the_machine_that_types_the_code_asks_nothing() {
    let (a, b, code) = showing("pair-full-here");
    a.add_peer("first", &[7; 32]).unwrap();
    a.set_most(1);
    assert_eq!(a.pair_with("b", &code), Err(PairError::Full));
    assert_eq!(b.pairing().last, None);
    a.unpair("first").unwrap();
    assert_eq!(a.pair_with("b", &code), Ok(()));
    // Paired again under the same key, as after an unpairing on one side
    // only, it takes no place of its own.
    a.unpair("b").unwrap();
    b.set_most(1);
    let code = b.show_code().unwrap();
    assert_eq!(a.pair_with("b", &code), Ok(()));
}

#[test]
fn unpairing_the_machine_just_paired_takes_its_notice_away() {
    let (a, b, code) = showing("pair-unpair");
    assert_eq!(a.pair_with("b", &code), Ok(()));
    assert_eq!(b.pairing().last, Some(PairOutcome::Paired("a".into())));
    assert!(b.unpair("a").unwrap());
    assert_eq!(b.pairing().last, None);
}

#[test]
fn a_machine_that_is_not_there_cannot_be_reached() {
    let a = node("pair-gone", "a", answers(0));
    let b = node("pair-gone", "b", answers(0));
    let at = loopback(&b);
    let key = b.public_key();
    b.stop();
    a.add_seen("b", at, &key);
    assert_eq!(a.pair_with("b", "12345678"), Err(PairError::Unreachable));
}

#[test]
fn a_pairing_connection_that_says_nothing_leaves_the_code() {
    let (a, b, code) = showing("pair-silent");
    // The hello of a pairing connection and nothing after it.
    let mut silent = TcpStream::connect(loopback(&b)).unwrap();
    std::io::Write::write_all(&mut silent, &[b'C', b'S', b'P', PEER_PROTOCOL_VERSION, 2]).unwrap();
    thread::sleep(Duration::from_millis(100));
    assert_eq!(b.pairing().code.as_deref(), Some(code.as_str()));
    assert_eq!(a.pair_with("b", &code), Ok(()));
}
