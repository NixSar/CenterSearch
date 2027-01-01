//! Whether the paired machines seen on the network can be reached and hold
//! this one paired. A check connects and ends after the handshake, in which
//! the other side proves its key and says whether it holds this one paired.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use core_protocol::message::MachineState;

use crate::identity::key_hint;
use crate::listen::HANDSHAKE_LIMIT;
use crate::node::{Inner, lock};
use crate::seen::KEPT;
use crate::wire::{self, Reached};

/// Between two checks of a machine, at least. One that is not reached any
/// more is checked once more after this long: it may be starting again.
const AGAIN: Duration = Duration::from_secs(5);

/// The same when it says at its first check that this one is not paired: the
/// other side of a pairing just made may not have stored it yet.
const AGAIN_FIRST: Duration = Duration::from_secs(1);

/// What is known of one machine.
struct Check {
    /// `None` until the first check has ended.
    state: Option<MachineState>,
    next: Instant,
    /// No check before this, whatever asks for one.
    not_before: Instant,
    /// The number of the check that runs now.
    running: Option<u64>,
    /// Another one is to follow as soon as it may: what made it necessary
    /// came while this one ran.
    soon: bool,
    /// It said at its first check that this one is not paired.
    denied: bool,
    /// It was reached since it was seen.
    reached: bool,
    /// Not reached since then.
    silent: Option<Instant>,
}

impl Check {
    fn new(now: Instant) -> Self {
        Self {
            state: None,
            next: now,
            not_before: now,
            running: None,
            soon: false,
            denied: false,
            reached: false,
            silent: None,
        }
    }

    fn connected(&mut self, next: Instant) {
        self.state = Some(MachineState::Connected);
        // A check that still runs knows less.
        self.running = None;
        self.soon = false;
        self.reached = true;
        self.silent = None;
        self.next = next;
    }
}

/// The checks of the paired machines, by the short form of their keys.
pub(crate) struct Checks {
    /// Between two checks of a machine; `None`: none is made.
    every: Option<Duration>,
    of: HashMap<String, Check>,
    number: u64,
}

impl Checks {
    pub fn new(every: Option<Duration>) -> Self {
        Self {
            every,
            of: HashMap::new(),
            number: 0,
        }
    }

    fn next(&self, now: Instant) -> Instant {
        now + self.every.unwrap_or_default()
    }

    /// The machines of `seen` to check now, each with the number of its
    /// check. What is known of any other is forgotten, so one that comes
    /// back is checked at once.
    fn due(&mut self, seen: &[String], now: Instant) -> Vec<(String, u64)> {
        if self.every.is_none() {
            return Vec::new();
        }
        self.of.retain(|hint, _| seen.contains(hint));
        let mut due = Vec::new();
        for hint in seen {
            let c = self
                .of
                .entry(hint.clone())
                .or_insert_with(|| Check::new(now));
            if c.running.is_none() && now >= c.next {
                self.number += 1;
                c.running = Some(self.number);
                due.push((hint.clone(), self.number));
            }
        }
        due
    }

    /// Check `number` ended. Nothing when the machine was forgotten since.
    fn done(&mut self, hint: &str, number: u64, reached: Reached, now: Instant) {
        let next = self.next(now);
        let Some(c) = self.of.get_mut(hint) else {
            return;
        };
        if c.running != Some(number) {
            return;
        }
        c.running = None;
        c.not_before = now + AGAIN;
        let soon = std::mem::take(&mut c.soon);
        match reached {
            Reached::Yes => c.connected(next),
            Reached::Unpaired => {
                c.silent = None;
                if c.state.is_none() && !std::mem::replace(&mut c.denied, true) {
                    c.not_before = now + AGAIN_FIRST;
                    c.next = c.not_before;
                } else {
                    c.state = Some(MachineState::Unpaired);
                    c.next = next;
                }
            }
            Reached::No => {
                let lost = c.state == Some(MachineState::Connected);
                c.next = if soon || lost { c.not_before } else { next };
                let silent = *c.silent.get_or_insert(now);
                // One that was reached was most likely turned off, and the
                // network tells so within KEPT.
                let gone = c.reached && now.duration_since(silent) < KEPT;
                c.state = Some(if gone {
                    MachineState::Offline
                } else {
                    MachineState::NotAnswering
                });
            }
        }
    }

    /// It answered a request.
    pub fn answered(&mut self, hint: &str, now: Instant) {
        let next = self.next(now);
        let c = self.of.entry(hint.to_owned());
        c.or_insert_with(|| Check::new(now)).connected(next);
    }

    /// It is checked as soon as it may: it did not answer a request, or is
    /// seen at another address.
    pub fn soon(&mut self, hint: &str, now: Instant) {
        if let Some(c) = self.of.get_mut(hint) {
            c.next = c.next.min(c.not_before.max(now));
            c.soon = c.running.is_some();
        }
    }

    /// It was paired anew: what was known of it no longer counts.
    pub fn forget(&mut self, hint: &str) {
        self.of.remove(hint);
    }

    /// Offline until the first check has ended.
    pub fn state(&self, hint: &str) -> MachineState {
        let state = self.of.get(hint).and_then(|c| c.state);
        state.unwrap_or(MachineState::Offline)
    }
}

/// Checks the machines until the node stops. Returns when the checks that
/// run have ended too.
pub(crate) fn run(inner: &Arc<Inner>) {
    let mut running: Vec<JoinHandle<()>> = Vec::new();
    while !inner.stopping.load(Ordering::SeqCst) {
        let now = Instant::now();
        let due: Vec<_> = {
            let store = lock(&inner.store);
            let seen = lock(&inner.seen);
            let paired: Vec<_> = store
                .peers()
                .iter()
                .map(|p| (key_hint(&p.key), p.key))
                .map(|(hint, key)| (seen.addrs(&hint), hint, key))
                .filter(|(addrs, ..)| !addrs.is_empty())
                .collect();
            let hints: Vec<String> = paired.iter().map(|(_, hint, _)| hint.clone()).collect();
            let due = lock(&inner.checks).due(&hints, now);
            due.into_iter()
                .filter_map(|(hint, number)| {
                    let (addrs, _, key) = paired.iter().find(|(_, h, _)| *h == hint)?;
                    Some((hint, number, addrs.clone(), *key))
                })
                .collect()
        };
        for (hint, number, addrs, key) in due {
            let for_thread = inner.clone();
            let of = hint.clone();
            let spawned = thread::Builder::new()
                .name("peer-check".into())
                .spawn(move || {
                    let (me, port) = (&for_thread.identity, for_thread.port);
                    let stopping = &for_thread.stopping;
                    let reached = wire::probe(&addrs, HANDSHAKE_LIMIT, me, &key, port, stopping);
                    lock(&for_thread.checks).done(&of, number, reached, Instant::now());
                });
            match spawned {
                Ok(t) => running.push(t),
                Err(_) => lock(&inner.checks).forget(&hint),
            }
        }
        running.retain(|t| !t.is_finished());
        thread::park_timeout(Duration::from_secs(1));
    }
    for t in running {
        let _ = t.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY: Duration = Duration::from_secs(60);

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    /// One machine, checked at `now` with this end.
    fn check(checks: &mut Checks, reached: Reached, now: Instant) -> MachineState {
        let due = checks.due(&["a".into()], now);
        assert_eq!(due.len(), 1, "a check is due");
        checks.done("a", due[0].1, reached, now);
        checks.state("a")
    }

    #[test]
    fn a_machine_is_checked_when_it_appears_and_once_a_minute() {
        let now = Instant::now();
        let mut checks = Checks::new(Some(EVERY));
        let a = ["a".to_owned()];
        assert_eq!(checks.state("a"), MachineState::Offline);
        assert_eq!(
            check(&mut checks, Reached::Yes, now),
            MachineState::Connected
        );
        assert!(checks.due(&a, now + secs(59)).is_empty());
        let second = checks.due(&a, now + secs(60));
        assert_eq!(second.len(), 1);
        // Not twice at a time.
        assert!(checks.due(&a, now + secs(200)).is_empty());
        // Gone and back: at once.
        assert!(checks.due(&[], now + secs(201)).is_empty());
        assert_eq!(checks.state("a"), MachineState::Offline);
        assert_eq!(checks.due(&a, now + secs(202)).len(), 1);
        // The end of the check before it went does not count.
        checks.done("a", second[0].1, Reached::Yes, now + secs(203));
        assert_eq!(checks.state("a"), MachineState::Offline);
    }

    #[test]
    fn a_machine_that_says_so_has_unpaired_this_one() {
        let now = Instant::now();
        let mut checks = Checks::new(Some(EVERY));
        check(&mut checks, Reached::Yes, now);
        let then = now + EVERY;
        assert_eq!(
            check(&mut checks, Reached::Unpaired, then),
            MachineState::Unpaired
        );
        // Paired again: the other side may not have stored it yet.
        checks.forget("a");
        assert_eq!(
            check(&mut checks, Reached::Unpaired, then),
            MachineState::Offline
        );
        assert_eq!(
            check(&mut checks, Reached::Unpaired, then + AGAIN_FIRST),
            MachineState::Unpaired
        );
        assert_eq!(
            check(&mut checks, Reached::Yes, then + AGAIN_FIRST + EVERY),
            MachineState::Connected
        );
    }

    #[test]
    fn a_machine_never_reached_does_not_answer_and_one_lost_is_offline_first() {
        let now = Instant::now();
        let mut checks = Checks::new(Some(EVERY));
        assert_eq!(
            check(&mut checks, Reached::No, now),
            MachineState::NotAnswering
        );
        check(&mut checks, Reached::Yes, now + secs(60));
        for n in [120, 180, 240] {
            let state = check(&mut checks, Reached::No, now + secs(n));
            assert_eq!(state, MachineState::Offline, "{n}");
        }
        // Still announced: it is there.
        assert_eq!(
            check(&mut checks, Reached::No, now + secs(300)),
            MachineState::NotAnswering
        );
    }

    #[test]
    fn an_answer_counts_as_a_check_and_none_asks_for_one() {
        let now = Instant::now();
        let mut checks = Checks::new(Some(EVERY));
        let a = ["a".to_owned()];
        check(&mut checks, Reached::No, now);
        checks.answered("a", now + secs(50));
        assert_eq!(checks.state("a"), MachineState::Connected);
        assert!(checks.due(&a, now + secs(100)).is_empty());
        checks.soon("a", now + secs(100));
        assert_eq!(checks.due(&a, now + secs(100)).len(), 1);
    }

    #[test]
    fn what_comes_while_a_check_runs_counts_more_than_its_end() {
        let now = Instant::now();
        let mut checks = Checks::new(Some(EVERY));
        let a = ["a".to_owned()];
        // Seen at another address: the running check asks at the old one.
        let first = checks.due(&a, now);
        checks.soon("a", now);
        checks.done("a", first[0].1, Reached::No, now + secs(1));
        let second = checks.due(&a, now + secs(1) + AGAIN);
        assert_eq!(second.len(), 1);
        // It answers a request meanwhile.
        checks.answered("a", now + secs(7));
        checks.done("a", second[0].1, Reached::No, now + secs(8));
        assert_eq!(checks.state("a"), MachineState::Connected);
    }

    #[test]
    fn two_checks_are_never_close_together() {
        let now = Instant::now();
        let mut checks = Checks::new(Some(EVERY));
        let a = ["a".to_owned()];
        check(&mut checks, Reached::Yes, now);
        // It starts again, and a request gets no answer either.
        let then = now + EVERY;
        assert_eq!(check(&mut checks, Reached::No, then), MachineState::Offline);
        checks.soon("a", then + secs(1));
        assert!(checks.due(&a, then + secs(1)).is_empty());
        assert_eq!(
            check(&mut checks, Reached::Yes, then + AGAIN),
            MachineState::Connected
        );
        // Lost without a request: once more after as long, then each minute.
        let then = then + AGAIN + EVERY;
        check(&mut checks, Reached::No, then);
        check(&mut checks, Reached::No, then + AGAIN);
        assert!(checks.due(&a, then + AGAIN * 2).is_empty());
    }

    #[test]
    fn without_checks_only_an_answer_tells() {
        let now = Instant::now();
        let mut checks = Checks::new(None);
        assert!(checks.due(&["a".into()], now).is_empty());
        checks.answered("a", now);
        assert!(checks.due(&["a".into()], now + secs(600)).is_empty());
        assert_eq!(checks.state("a"), MachineState::Connected);
    }
}
