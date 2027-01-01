//! Pairing through the service: the test program plays the tray app, a
//! plain node is the other machine.

use core_protocol::message::{LastPairing, MachineState, TrayRequest};
use net_peer::PairOutcome;

use super::super::{answers, loopback, node};
use super::{Setup, Tray};

fn show(id: u64) -> TrayRequest {
    TrayRequest::ShowPairingCode { id }
}

fn pair_with(machine: &str, code: &str) -> impl FnOnce(u64) -> TrayRequest {
    let (machine, code) = (machine.to_owned(), code.to_owned());
    move |id| TrayRequest::PairWith { id, machine, code }
}

#[test]
fn the_service_shows_a_code_and_pairs_the_machine_that_types_it() {
    let s = Setup::new("pair-show", true, false);
    let svc = s.start(Vec::new());
    let mut tray = Tray::connect(&s);
    assert_eq!(tray.peers().code, "");
    assert_eq!(tray.command(show), Ok(()));
    let p = tray.peers();
    assert_eq!(p.code.len(), 8);
    assert!(p.code.bytes().all(|b| b.is_ascii_digit()));
    assert!(p.code_seconds > 100 && p.code_seconds <= 120);
    assert_eq!(p.last_pairing, LastPairing::None);

    let b = node("peer-service-pair-show", "b", answers(0));
    let (key, at) = svc.peer_node(|n| (n.public_key(), loopback(n))).unwrap();
    b.add_seen("svc", at, &key);
    assert_eq!(b.pair_with("svc", &p.code), Ok(()));

    let p = tray.peers();
    assert_eq!(p.code, "");
    assert_eq!(p.code_seconds, 0);
    let paired = LastPairing::Paired {
        machine: "b".into(),
    };
    assert_eq!(p.last_pairing, paired);
    assert!(p.machines.iter().any(|m| m.name == "b" && m.paired));
}

#[test]
fn a_wrong_code_typed_elsewhere_shows_as_no_match() {
    let s = Setup::new("pair-nomatch", true, false);
    let svc = s.start(Vec::new());
    let mut tray = Tray::connect(&s);
    assert_eq!(tray.command(show), Ok(()));
    let code = tray.peers().code;
    let wrong = if code == "00000000" {
        "00000001"
    } else {
        "00000000"
    };
    let b = node("peer-service-pair-nomatch", "b", answers(0));
    let (key, at) = svc.peer_node(|n| (n.public_key(), loopback(n))).unwrap();
    b.add_seen("svc", at, &key);
    assert!(b.pair_with("svc", wrong).is_err());
    let p = tray.peers();
    // A wrong attempt leaves the code showing.
    assert_eq!(p.code, code);
    assert_eq!(p.last_pairing, LastPairing::NoMatch);
    assert!(p.machines.iter().all(|m| !m.paired));
    // The third wrong one ends it.
    assert!(b.pair_with("svc", wrong).is_err());
    assert!(b.pair_with("svc", wrong).is_err());
    assert_eq!(tray.peers().code, "");
}

#[test]
fn the_service_pairs_with_a_machine_that_shows_a_code() {
    let s = Setup::new("pair-with", true, false);
    let svc = s.start(Vec::new());
    let mut tray = Tray::connect(&s);
    let b = node("peer-service-pair-with", "b", answers(0));
    svc.peer_node(|n| n.add_seen("b", loopback(&b), &b.public_key()));

    let code = b.show_code().unwrap();
    let wrong = if code == "00000000" {
        "00000001"
    } else {
        "00000000"
    };
    let m = tray.command(pair_with("b", wrong)).unwrap_err();
    assert!(m.starts_with("The code did not match. "), "{m}");
    assert_eq!(b.pairing().last, Some(PairOutcome::NoMatch));
    assert!(tray.peers().machines.iter().all(|m| !m.paired));

    let code = b.show_code().unwrap();
    let typed = format!("{}-{}", &code[..4], &code[4..]);
    assert_eq!(tray.command(pair_with("b", &typed)), Ok(()));
    assert!(tray.peers().machines.iter().all(|m| m.paired));
    tray.wait_state("b", MachineState::Connected);
    assert_eq!(b.pairing().last, Some(PairOutcome::Paired("svc".into())));

    let m = tray.command(pair_with("b", "1234")).unwrap_err();
    assert!(m.contains("8 digits"), "{m}");
    let m = tray.command(pair_with("nobody", &code)).unwrap_err();
    assert!(m.contains("not on the network"), "{m}");
}

#[test]
fn an_old_pairing_on_the_other_computer_is_told_where_the_code_is_typed() {
    let s = Setup::new("pair-held", true, false);
    let svc = s.start(Vec::new());
    let mut tray = Tray::connect(&s);
    let b = node("peer-service-pair-held", "b", answers(0));
    b.add_peer("svc", &[5; 32]).unwrap();
    svc.peer_node(|n| n.add_seen("b", loopback(&b), &b.public_key()));
    let code = b.show_code().unwrap();
    assert_eq!(
        tray.command(pair_with("b", &code)),
        Err(
            "The other computer still has this one paired. Unpair it there, then pair again."
                .into()
        )
    );
    assert!(tray.peers().machines.iter().all(|m| !m.paired));
}

#[test]
fn turned_off_the_pairing_requests_are_refused() {
    let s = Setup::new("pair-off", false, false);
    let _svc = s.start(Vec::new());
    let mut tray = Tray::connect(&s);
    let m = tray.command(show).unwrap_err();
    assert!(m.contains("turned off"), "{m}");
    let m = tray.command(pair_with("b", "12345678")).unwrap_err();
    assert!(m.contains("turned off"), "{m}");
}
