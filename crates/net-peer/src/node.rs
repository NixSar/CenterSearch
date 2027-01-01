//! One machine's part of net-peer.

use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

use core_protocol::message::{MAX_LABEL, MachineState, PeerReply, PeerRequest};

use crate::check::{self, Checks};
use crate::identity::{Identity, Key, key_hint};
use crate::pairing::Code;
use crate::seen::{Seen, Sighting, Source};
use crate::store::{Peer, Store};
use crate::wire::{self, Session};
use crate::{
    Answer, Answered, CODE_TIME, Config, Counts, Machine, PairError, PairOutcome, Pairing, ask,
    discover, listen, pairing,
};

/// Of the locks, `store` is taken before `seen` and `seen` before `checks`.
pub(crate) struct Inner {
    pub name: String,
    pub identity: Identity,
    /// The port listened on.
    pub port: u16,
    pub store: Mutex<Store>,
    pub seen: Mutex<Seen>,
    pub checks: Mutex<Checks>,
    /// The thread that checks, to wake it.
    pub checker: OnceLock<Thread>,
    /// One kept connection per machine asked.
    pub kept: Mutex<HashMap<String, Session>>,
    /// The same for copying files.
    pub kept_for_copies: Mutex<HashMap<String, Session>>,
    pub answer: Answer,
    pub idle: Duration,
    /// Machines paired by code, at most.
    pub most: AtomicUsize,
    pub stopping: AtomicBool,
    /// Connections being served now.
    pub conns: Mutex<HashMap<u64, listen::Conn>>,
    pub taken: AtomicU64,
    pub refused: AtomicU64,
    pub failed: AtomicU64,
    pub offer: Mutex<Offer>,
}

/// The pairing code this machine shows, and how the last pairing ended.
#[derive(Default)]
pub(crate) struct Offer {
    /// The code and when it ends.
    code: Option<(Code, Instant)>,
    /// Counts the codes shown, so an attempt's end is told only for the
    /// code it was made on.
    number: u64,
    /// Attempts the code still takes.
    left: u8,
    /// A machine was paired with this code.
    paired: bool,
    last: Option<PairOutcome>,
}

/// Attempts one code takes.
const ATTEMPTS: u8 = 3;

impl Offer {
    /// Shows a new code until `until`, in place of one showing.
    fn show(&mut self, code: Code, until: Instant) {
        self.number += 1;
        self.code = Some((code, until));
        self.left = ATTEMPTS;
        self.paired = false;
        self.last = None;
    }

    /// The code showing, with its number, for one attempt of the
    /// [`ATTEMPTS`] it takes. `None` when none shows, its time is over or
    /// its attempts are used.
    fn take(&mut self, now: Instant) -> Option<(Code, u64)> {
        let (code, until) = self.code.as_ref()?;
        if now >= *until {
            self.code = None;
            return None;
        }
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        Some((code.clone(), self.number))
    }

    /// The attempt on code `number` proved the code: whether it is the one
    /// that is paired. The first one is, and the code ends with it.
    pub fn claim(&mut self, number: u64) -> bool {
        if number != self.number || self.paired {
            return false;
        }
        self.paired = true;
        self.code = None;
        true
    }

    /// How the attempt on code `number` ended; `claimed`: it is the one
    /// [`Offer::claim`] took. Not kept when another code shows by now, or
    /// when another attempt was paired meanwhile. The last attempt's end
    /// ends the code.
    pub fn end(&mut self, number: u64, outcome: PairOutcome, claimed: bool) {
        if number != self.number || (self.paired && !claimed) {
            return;
        }
        self.last = Some(outcome);
        if self.left == 0 {
            self.code = None;
        }
    }
}

/// The paired machine a request came from.
pub struct Caller<'a> {
    pub name: String,
    /// The key it proved: two machines may bear one name in turn.
    pub key: Key,
    pub(crate) store: &'a Mutex<Store>,
}

impl Caller<'_> {
    /// Whether it is still paired.
    pub fn is_paired(&self) -> bool {
        lock(self.store).by_key(&self.key).is_some()
    }

    /// Whether it is still paired and "Allow opening and copying files" is on for it.
    pub fn may_copy(&self) -> bool {
        lock(self.store).by_key(&self.key).is_some_and(|p| p.files)
    }
}

/// A name that may be shown: not empty, at most [`MAX_LABEL`] bytes, no
/// control characters.
pub(crate) fn plain_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_LABEL && !name.chars().any(char::is_control)
}

impl Inner {
    /// Takes where a machine was seen; see [`Seen::take`]. A paired one
    /// seen at a new address is checked at once.
    pub fn see(&self, sighting: Sighting, now: Instant) {
        let paired = paired_hints(&lock(&self.store));
        let hint = sighting.hint.clone();
        let is_paired = |hint: &str| paired.iter().any(|h| h == hint);
        let new = lock(&self.seen).take(sighting, is_paired, now);
        if new && is_paired(&hint) {
            lock(&self.checks).soon(&hint, now);
            self.wake_checker();
        }
    }

    fn wake_checker(&self) {
        if let Some(t) = self.checker.get() {
            t.unpark();
        }
    }

    /// Whether the paired machine with `key` answered a request. One that
    /// did not is checked at once.
    pub fn heard(&self, key: &Key, answered: bool) {
        let (hint, now) = (key_hint(key), Instant::now());
        let mut checks = lock(&self.checks);
        if answered {
            checks.answered(&hint, now);
        } else {
            checks.soon(&hint, now);
            drop(checks);
            self.wake_checker();
        }
    }

    /// The machine was just paired: a connection kept under its name may be
    /// to another key, and what was known of it no longer counts.
    pub fn paired_anew(&self, name: &str, key: &Key) {
        self.forget_kept(name);
        lock(&self.checks).forget(&key_hint(key));
        self.wake_checker();
    }

    /// Where the paired machine `p` is asked; empty when it is not seen.
    fn addrs(&self, p: &Peer) -> Vec<SocketAddr> {
        lock(&self.seen).addrs(&key_hint(&p.key))
    }

    /// The code showing, for one of the attempts it takes. `None` when
    /// none shows, its time is over or its attempts are used. With the
    /// code comes its number, for [`Offer::claim`] and [`Offer::end`].
    pub fn take_code(&self) -> Option<(Code, u64)> {
        lock(&self.offer).take(Instant::now())
    }

    /// Closes the connections kept to the machine `name`.
    pub fn forget_kept(&self, name: &str) {
        lock(&self.kept).remove(name);
        lock(&self.kept_for_copies).remove(name);
    }

    /// Whether there is no place for a machine that `same` does not find
    /// among the paired ones.
    pub fn is_full(&self, store: &Store, same: impl Fn(&Key) -> bool) -> bool {
        store.peers().len() >= self.most.load(Ordering::SeqCst)
            && !store.peers().iter().any(|p| same(&p.key))
    }
}

/// The short forms of the paired machines' keys.
fn paired_hints(store: &Store) -> Vec<String> {
    store.peers().iter().map(|p| key_hint(&p.key)).collect()
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A running node. Stopped by [`Node::stop`] or when dropped.
pub struct Node {
    inner: Arc<Inner>,
    threads: Vec<JoinHandle<()>>,
    discovery: Option<discover::Discovery>,
}

impl Node {
    /// Reads or makes the key pair, reads the paired machines and starts
    /// listening. Fails when the folder's files cannot be read as what
    /// they are, or the port is taken.
    pub fn start(config: Config) -> io::Result<Self> {
        let identity = Identity::load_or_create(&config.folder)?;
        let store = Store::load(&config.folder)?;
        let listener = TcpListener::bind((config.bind, config.port))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let inner = Arc::new(Inner {
            name: config.name,
            identity,
            port,
            store: Mutex::new(store),
            seen: Mutex::default(),
            checks: Mutex::new(Checks::new(config.check)),
            checker: OnceLock::new(),
            kept: Mutex::default(),
            kept_for_copies: Mutex::default(),
            answer: config.answer,
            idle: config.idle,
            most: AtomicUsize::new(config.most as usize),
            stopping: AtomicBool::new(false),
            conns: Mutex::default(),
            taken: AtomicU64::new(0),
            refused: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            offer: Mutex::default(),
        });
        // Announcing first: when it fails nothing runs yet, and the port
        // is free again once `listener` is dropped.
        let discovery = if config.announce {
            Some(discover::Discovery::start(inner.clone())?)
        } else {
            None
        };
        // Dropped when a thread cannot be started, which stops the rest.
        let mut node = Self {
            inner,
            threads: Vec::new(),
            discovery,
        };
        let for_thread = node.inner.clone();
        let listening = thread::Builder::new()
            .name("peer-listener".into())
            .spawn(move || listen::run(&for_thread, &listener))?;
        node.threads.push(listening);
        if config.check.is_some() {
            let for_thread = node.inner.clone();
            let checking = thread::Builder::new()
                .name("peer-checker".into())
                .spawn(move || check::run(&for_thread))?;
            let _ = node.inner.checker.set(checking.thread().clone());
            node.threads.push(checking);
        }
        Ok(node)
    }

    pub fn name(&self) -> &str {
        &self.inner.name
    }

    #[cfg(test)]
    pub(crate) fn inner(&self) -> &Inner {
        &self.inner
    }

    /// The port listened on.
    pub fn port(&self) -> u16 {
        self.inner.port
    }

    pub fn public_key(&self) -> Key {
        self.inner.identity.public
    }

    pub fn counts(&self) -> Counts {
        Counts {
            taken: self.inner.taken.load(Ordering::Relaxed),
            refused: self.inner.refused.load(Ordering::Relaxed),
            failed: self.inner.failed.load(Ordering::Relaxed),
        }
    }

    /// The key of the paired machine `name`.
    pub fn key_of(&self, name: &str) -> Option<Key> {
        lock(&self.inner.store).by_name(name).map(|p| p.key)
    }

    /// Pairs the machine `name` that holds `key`: it is asked and
    /// answered from now on.
    pub fn add_peer(&self, name: &str, key: &Key) -> io::Result<()> {
        lock(&self.inner.store).add(name, key)?;
        self.inner.paired_anew(name, key);
        Ok(())
    }

    /// How many machines may be paired by code. Those paired already stay.
    pub fn set_most(&self, most: u32) {
        self.inner.most.store(most as usize, Ordering::SeqCst);
    }

    /// Whether the most are paired.
    pub fn is_full(&self) -> bool {
        self.inner.is_full(&lock(&self.inner.store), |_| false)
    }

    /// "Show pairing code": a new code, shown for [`CODE_TIME`]. It takes
    /// the place of one showing.
    pub fn show_code(&self) -> io::Result<String> {
        let code = pairing::new_code()?;
        self.offer_code(&code, CODE_TIME);
        Ok(code.to_string())
    }

    /// Shows the code `code` for `time`; `false` when it is not 8 digits.
    /// For tests and the test node: [`Node::show_code`] makes its own.
    pub fn offer_code(&self, code: &str, time: Duration) -> bool {
        if pairing::plain_code(code).as_deref() != Some(code) {
            return false;
        }
        lock(&self.inner.offer).show(Code::new(code.to_owned()), Instant::now() + time);
        true
    }

    /// The code showing and how the last pairing ended.
    pub fn pairing(&self) -> Pairing {
        let mut offer = lock(&self.inner.offer);
        let left = offer
            .code
            .as_ref()
            .map(|(_, until)| until.saturating_duration_since(Instant::now()));
        if left.is_some_and(|l| l.is_zero()) {
            offer.code = None;
        }
        Pairing {
            code: offer.code.as_ref().map(|(code, _)| code.to_string()),
            seconds_left: left.map_or(0, |l| l.as_secs().min(u64::from(u32::MAX)) as u32),
            last: offer.last.clone(),
        }
    }

    /// "Pair…": pairs with the machine `machine`, seen on the network,
    /// that shows `code`. Both store the other when the codes are the
    /// same. Takes at most a few seconds.
    pub fn pair_with(&self, machine: &str, code: &str) -> Result<(), PairError> {
        self.pair_job(machine, code)?.run()
    }

    /// [`Node::pair_with`] in two steps: what is checked at once, and the
    /// part that takes time, which needs the node no longer.
    pub fn pair_job(&self, machine: &str, code: &str) -> Result<PairJob, PairError> {
        let code = Code::new(pairing::plain_code(code).ok_or(PairError::BadCode)?);
        let store = lock(&self.inner.store);
        if store.by_name(machine).is_some() {
            return Err(PairError::NameTaken);
        }
        let (addrs, hint) = {
            let paired = paired_hints(&store);
            let seen = lock(&self.inner.seen);
            let others = seen.others(|hint| paired.iter().any(|h| h == hint));
            let found = others
                .iter()
                .find(|(name, _, same)| *name == machine && *same);
            let (_, hint, _) = found.ok_or(PairError::NotSeen)?;
            (seen.addrs(hint), (*hint).to_owned())
        };
        if self.inner.is_full(&store, |_| false) {
            return Err(PairError::Full);
        }
        drop(store);
        Ok(PairJob {
            inner: self.inner.clone(),
            machine: machine.to_owned(),
            code,
            addrs,
            hint,
        })
    }

    /// Forgets a paired machine: it is no longer asked or answered, a
    /// connection kept to it is closed. Whether it was paired.
    pub fn unpair(&self, name: &str) -> io::Result<bool> {
        let was = lock(&self.inner.store).remove(name)?;
        self.inner.forget_kept(name);
        let mut offer = lock(&self.inner.offer);
        if matches!(&offer.last, Some(PairOutcome::Paired(n)) if n == name) {
            offer.last = None;
        }
        Ok(was)
    }

    /// "Include in search". Whether the machine is paired.
    pub fn set_on(&self, name: &str, on: bool) -> io::Result<bool> {
        lock(&self.inner.store).change(name, |p| p.on = on)
    }

    /// "Allow opening and copying files". Whether the machine is paired.
    pub fn set_files(&self, name: &str, on: bool) -> io::Result<bool> {
        lock(&self.inner.store).change(name, |p| p.files = on)
    }

    /// Says where a machine is, as finding it on the network does. An
    /// address outside the local network is not taken.
    pub fn add_seen(&self, name: &str, addr: SocketAddr, key: &Key) {
        self.add_seen_at(name, &[addr], key);
    }

    /// [`Node::add_seen`] for a machine with several addresses.
    pub fn add_seen_at(&self, name: &str, addrs: &[SocketAddr], key: &Key) {
        self.see_by_hand(name, addrs, key, true);
    }

    /// [`Node::add_seen`] for a machine with another version of the peer
    /// protocol.
    pub fn add_seen_of_other_version(&self, name: &str, addr: SocketAddr, key: &Key) {
        self.see_by_hand(name, &[addr], key, false);
    }

    fn see_by_hand(&self, name: &str, addrs: &[SocketAddr], key: &Key, same_version: bool) {
        let sighting = Sighting {
            name: name.to_owned(),
            hint: key_hint(key),
            same_version,
            addrs: addrs.to_vec(),
            source: Source::Hand,
        };
        self.inner.see(sighting, Instant::now());
    }

    /// Every machine paired or seen on the network, by name. A paired one
    /// keeps the name it was paired with. A name is given once: a machine
    /// that is not paired and has the name of a paired one is left out.
    pub fn machines(&self) -> Vec<Machine> {
        let store = lock(&self.inner.store);
        let seen = lock(&self.inner.seen);
        let checks = lock(&self.inner.checks);
        let paired = paired_hints(&store);
        let others = seen.others(|hint| paired.iter().any(|h| h == hint));
        let state = |p: &Peer| {
            let hint = key_hint(&p.key);
            let mut of_its_name = others.iter().filter(|(name, ..)| *name == p.name);
            match (seen.same_version(&hint), of_its_name.next()) {
                (Some(true), _) => checks.state(&hint),
                (Some(false), _) | (None, Some((_, _, false))) => MachineState::OtherVersion,
                (None, Some(_)) => MachineState::PairAgain,
                (None, None) => MachineState::Offline,
            }
        };
        let mut list: Vec<Machine> = store
            .peers()
            .iter()
            .map(|p| Machine {
                name: p.name.clone(),
                paired: true,
                state: state(p),
                on: p.on,
                files: p.files,
            })
            .collect();
        for (name, _, same_version) in &others {
            if store.by_name(name).is_none() {
                list.push(Machine {
                    name: (*name).to_owned(),
                    paired: false,
                    state: if *same_version {
                        MachineState::Connected
                    } else {
                        MachineState::OtherVersion
                    },
                    on: false,
                    files: false,
                });
            }
        }
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    /// Asks every paired machine that is ticked and seen on the network.
    /// Each answer that arrives within `limit` comes through the channel,
    /// which closes when every machine has answered or was given up.
    /// `None` when there is no machine to ask.
    pub fn ask(&self, req: &PeerRequest, limit: Duration) -> Option<mpsc::Receiver<Answered>> {
        let targets: Vec<(String, Key, Vec<SocketAddr>)> = lock(&self.inner.store)
            .peers()
            .iter()
            .filter(|p| p.on)
            .map(|p| (p.name.clone(), p.key, self.inner.addrs(p)))
            .filter(|(.., addrs)| !addrs.is_empty())
            .collect();
        if targets.is_empty() {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        for (name, key, addrs) in targets {
            let inner = self.inner.clone();
            let req = req.clone();
            let tx = tx.clone();
            let spawned = thread::Builder::new()
                .name("peer-ask".into())
                .spawn(move || {
                    if let Some(a) = ask::one(&inner, &name, &key, &addrs, &req, limit) {
                        let _ = tx.send(a);
                    }
                });
            if spawned.is_err() {
                self.inner.failed.fetch_add(1, Ordering::Relaxed);
            }
        }
        Some(rx)
    }

    /// What asks one paired machine seen on the network; `None` when it
    /// is not there. Run without the node held, as it waits.
    pub fn ask_job(&self, machine: &str, req: &PeerRequest) -> Option<AskJob> {
        let store = lock(&self.inner.store);
        let p = store.by_name(machine)?;
        let addrs = self.inner.addrs(p);
        (!addrs.is_empty()).then(|| AskJob {
            inner: self.inner.clone(),
            name: p.name.clone(),
            key: p.key,
            addrs,
            req: req.clone(),
        })
    }

    /// Stops listening, announcing and asking.
    pub fn stop(mut self) {
        self.halt();
    }

    fn halt(&mut self) {
        self.inner.stopping.store(true, Ordering::SeqCst);
        // A pairing that holds the store ends its write first; one that
        // comes after sees `stopping` and writes nothing.
        drop(lock(&self.inner.store));
        self.inner.wake_checker();
        if let Some(d) = self.discovery.take() {
            d.stop();
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        listen::close_all(&self.inner);
        lock(&self.inner.kept).clear();
        lock(&self.inner.kept_for_copies).clear();
    }
}
/// One request to one paired machine, ready to be sent.
pub struct AskJob {
    inner: Arc<Inner>,
    name: String,
    key: Key,
    addrs: Vec<SocketAddr>,
    req: PeerRequest,
}

impl AskJob {
    /// The machine's reply; `None` when it gives none within `limit`.
    pub fn run(self, limit: Duration) -> Option<PeerReply> {
        ask::reply(
            &self.inner,
            &self.name,
            &self.key,
            &self.addrs,
            &self.req,
            limit,
        )
    }
}

/// A pairing about to be tried; see [`Node::pair_job`].
pub struct PairJob {
    inner: Arc<Inner>,
    machine: String,
    code: Code,
    addrs: Vec<SocketAddr>,
    /// The short form of the key the machine announced.
    hint: String,
}

impl PairJob {
    /// Connects, proves the code and stores the machine. Takes at most
    /// about 10 seconds: 5 to connect and prove the code, 5 for the last
    /// message. A node stopped meanwhile pairs nothing.
    pub fn run(self) -> Result<(), PairError> {
        let inner = &self.inner;
        if inner.stopping.load(Ordering::SeqCst) {
            return Err(PairError::NoMatch);
        }
        let deadline = Instant::now() + listen::HANDSHAKE_LIMIT;
        let me = &inner.identity;
        // One after the other, as each may take one of the code's attempts;
        // on to the next when this was not the machine: another one may have
        // the address in its own network.
        let mut key = Err(PairError::Unreachable);
        for stream in wire::reach(&self.addrs, listen::HANDSHAKE_LIMIT, Ok) {
            let (name, code) = (&inner.name, &self.code);
            let asked = wire::pair_ask(stream, Some(deadline), me, name, code, &self.hint);
            let other = matches!(&asked, Err(e) if e.kind() == io::ErrorKind::NotConnected);
            key = asked.map_err(|e| match e.kind() {
                io::ErrorKind::QuotaExceeded => PairError::TheyAreFull,
                io::ErrorKind::AlreadyExists => PairError::TheyHaveOne,
                _ => PairError::NoMatch,
            });
            if !other {
                break;
            }
        }
        let key = key?;
        if key == me.public {
            return Err(PairError::NoMatch);
        }
        // Checked under the store's lock, which a stopping node takes
        // once: after it nothing is written.
        let mut store = lock(&inner.store);
        if inner.stopping.load(Ordering::SeqCst) {
            return Err(PairError::NoMatch);
        }
        // Another one was paired meanwhile.
        if inner.is_full(&store, |k| *k == key) {
            return Err(PairError::Full);
        }
        store
            .add(&self.machine, &key)
            .map_err(|e| PairError::NotSaved(e.to_string()))?;
        drop(store);
        inner.paired_anew(&self.machine, &key);
        Ok(())
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.halt();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_attempts_end_is_told_only_for_its_own_code() {
        let now = Instant::now();
        let later = now + Duration::from_secs(60);
        let mut offer = Offer::default();
        offer.show(Code::new("11111111".into()), later);
        let (code, first) = offer.take(now).unwrap();
        assert_eq!(*code, "11111111");
        // Another code shows before the attempt on the first one ends.
        offer.show(Code::new("22222222".into()), later);
        offer.end(first, PairOutcome::NoMatch, false);
        assert_eq!(offer.last, None);
        assert!(!offer.claim(first));
        let (_, second) = offer.take(now).unwrap();
        offer.end(second, PairOutcome::NoMatch, false);
        assert_eq!(offer.last, Some(PairOutcome::NoMatch));
        // A code past its time is not given.
        offer.show(Code::new("33333333".into()), now);
        assert!(offer.take(now).is_none());
    }

    #[test]
    fn a_code_takes_three_attempts() {
        let now = Instant::now();
        let later = now + Duration::from_secs(60);
        let mut offer = Offer::default();
        offer.show(Code::new("11111111".into()), later);
        for _ in 0..2 {
            let (_, n) = offer.take(now).unwrap();
            offer.end(n, PairOutcome::NoMatch, false);
            // A wrong attempt leaves the code showing.
            assert!(offer.code.is_some());
        }
        let (_, n) = offer.take(now).unwrap();
        // The third attempt is under way: no fourth.
        assert!(offer.take(now).is_none());
        offer.end(n, PairOutcome::NoMatch, false);
        assert!(offer.code.is_none());
        assert!(offer.take(now).is_none());
    }

    #[test]
    fn a_pairing_that_works_ends_the_code_at_once() {
        let now = Instant::now();
        let mut offer = Offer::default();
        offer.show(Code::new("11111111".into()), now + Duration::from_secs(60));
        let (_, one) = offer.take(now).unwrap();
        let (_, two) = offer.take(now).unwrap();
        assert!(offer.claim(one));
        offer.end(one, PairOutcome::Paired("a".into()), true);
        assert!(offer.code.is_none());
        // The other attempt, made at the same time, is not paired, and
        // its end does not take the first one's place.
        assert!(!offer.claim(two));
        offer.end(two, PairOutcome::NoMatch, false);
        assert_eq!(offer.last, Some(PairOutcome::Paired("a".into())));
        assert!(offer.take(now).is_none());

        // The attempt that was taken but could not be stored says so.
        offer.show(Code::new("22222222".into()), now + Duration::from_secs(60));
        let (_, n) = offer.take(now).unwrap();
        assert!(offer.claim(n));
        offer.end(n, PairOutcome::NoMatch, true);
        assert_eq!(offer.last, Some(PairOutcome::NoMatch));
    }
}
