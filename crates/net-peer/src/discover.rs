//! Finding machines on the local network, and being found.
//!
//! A machine announces the service `_centersearch._tcp.local.` (mDNS) with
//! its listening port and three texts: `n`, its name; `v`, the peer protocol
//! version; `k`, the short form of its key. It also asks the whole network
//! now and then; see [`crate::call`]. What is announced or answered is not
//! trusted: it only says whom to ask where, and the connection proves the
//! key.

use std::collections::BTreeSet;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use core_protocol::message::PEER_PROTOCOL_VERSION;
use mdns_sd::{DaemonStatus, Receiver, ServiceDaemon, ServiceEvent, ServiceInfo};

use crate::call::Calls;
use crate::identity::key_hint;
use crate::node::{Inner, lock};
use crate::seen::{Sighting, Source};

const SERVICE: &str = "_centersearch._tcp.local.";

/// How often the network cards are looked at.
const LOOK: Duration = Duration::from_secs(5);

/// How long one look for something heard takes.
const WAIT: Duration = Duration::from_millis(200);

pub(crate) struct Discovery {
    thread: JoinHandle<()>,
}

/// A name as the beginning of a DNS label: letters, digits and `-`. A label
/// has at most 63, nine of which tell machines of one name apart.
fn label(name: &str) -> String {
    let l: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .take(54)
        .collect();
    if l.is_empty() {
        "centersearch".into()
    } else {
        l
    }
}

/// What the announcing part heard.
enum Heard {
    Found(Sighting),
    /// The machine of this mDNS name signed off or was not heard of again.
    Gone(String),
    Nothing,
    /// The part itself has ended.
    Ended,
}

/// The part that announces this machine and hears of others: [`Mdns`], or a
/// stand-in in tests.
trait Announcing {
    /// What is heard next, within [`WAIT`].
    fn hear(&self) -> Heard;
    /// The network cards on which the calls of others are not heard; `None`
    /// when that is not known.
    fn refused(&self) -> Option<BTreeSet<u32>>;
    /// Signs off and waits until it has ended.
    fn end(self);
}

/// The mDNS part while it runs.
struct Mdns {
    daemon: ServiceDaemon,
    events: Receiver<ServiceEvent>,
}

impl Mdns {
    /// Announces `info` and starts looking for others.
    fn start(info: &ServiceInfo) -> Result<Self, mdns_sd::Error> {
        let daemon = ServiceDaemon::new()?;
        let begun = daemon
            .register(info.clone())
            .and_then(|()| daemon.browse(SERVICE));
        match begun {
            Ok(events) => Ok(Self { daemon, events }),
            Err(e) => {
                let _ = daemon.shutdown();
                Err(e)
            }
        }
    }
}

impl Announcing for Mdns {
    fn hear(&self) -> Heard {
        match self.events.recv_timeout(WAIT) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                let text = |key: &str| info.get_property_val_str(key).unwrap_or_default();
                // The listener takes IPv4 connections.
                let addrs = info
                    .get_addresses()
                    .iter()
                    .map(|a| a.to_ip_addr())
                    .filter(|ip| matches!(ip, IpAddr::V4(_)))
                    .map(|ip| SocketAddr::new(ip, info.get_port()))
                    .collect();
                Heard::Found(Sighting {
                    name: text("n").to_owned(),
                    hint: text("k").to_owned(),
                    same_version: text("v") == PEER_PROTOCOL_VERSION.to_string(),
                    addrs,
                    source: Source::Mdns(info.get_fullname().to_owned()),
                })
            }
            Ok(ServiceEvent::ServiceRemoved(_, fullname)) => Heard::Gone(fullname),
            Ok(_) | Err(mdns_sd::RecvTimeoutError::Timeout) => Heard::Nothing,
            Err(_) => Heard::Ended,
        }
    }

    /// The system refused to sign up to the calls on these.
    fn refused(&self) -> Option<BTreeSet<u32>> {
        let status = self.daemon.status().ok()?;
        let DaemonStatus::Running(state) = status.recv_timeout(Duration::from_secs(1)).ok()? else {
            return None;
        };
        let deaf = |m: &&mdns_sd::EnabledIntf| m.ipv4().is_some_and(|v4| !v4.is_joined());
        let cards = state.enabled_intfs().iter().filter(deaf);
        Some(cards.map(mdns_sd::EnabledIntf::index).collect())
    }

    /// Waited for, so that the others hear it and one started next does not
    /// find the name taken.
    fn end(self) {
        if let Ok(ended) = self.daemon.shutdown() {
            let _ = ended.recv_timeout(Duration::from_secs(2));
        }
    }
}

/// The cards mDNS was started anew for.
#[derive(Default)]
struct Renewed(BTreeSet<u32>);

impl Renewed {
    /// Whether to start anew, which is the only way to sign a card up again
    /// that lost its address. Once for a card: one still refused after that
    /// counts again only when it was fine or gone meanwhile.
    fn needed(&mut self, refused: &BTreeSet<u32>) -> bool {
        let needed = !refused.is_subset(&self.0);
        self.0.clone_from(refused);
        needed
    }
}

impl Discovery {
    /// Announces this machine and starts looking for others, until
    /// `inner.stopping`.
    pub fn start(inner: Arc<Inner>) -> io::Result<Self> {
        let hint = key_hint(&inner.identity.public);
        let version = PEER_PROTOCOL_VERSION.to_string();
        let texts = [
            ("n", inner.name.as_str()),
            ("v", version.as_str()),
            ("k", hint.as_str()),
        ];
        // The key's short form keeps two machines of one name apart.
        let instance = format!("{}-{}", label(&inner.name), &hint[..8]);
        let host = format!("{instance}.local.");
        let info = ServiceInfo::new(SERVICE, &instance, &host, "", inner.port, &texts[..])
            .map_err(io::Error::other)?
            .enable_addr_auto();
        let mdns = Mdns::start(&info).map_err(io::Error::other)?;
        let thread = thread::Builder::new()
            .name("peer-discovery".into())
            .spawn(move || {
                let now = Instant::now();
                let calls = Calls::to_networks(inner.port, now);
                let start = || Mdns::start(&info).ok();
                let mut finder = Finder::new(&inner, start, mdns, calls, now);
                while !inner.stopping.load(Ordering::SeqCst) {
                    let heard = finder.hear();
                    finder.step(heard, Instant::now());
                }
                finder.end();
            })?;
        Ok(Self { thread })
    }

    /// Waits for the end; `inner.stopping` is set before.
    pub fn stop(self) {
        let _ = self.thread.join();
    }
}

/// Takes what both ways of finding machines bring into the list of machines
/// seen, and starts the announcing part anew when it has to.
struct Finder<'a, A, S> {
    inner: &'a Inner,
    own_hint: String,
    /// Starts the announcing part; `None` when it cannot be started now.
    start: S,
    announcing: Option<A>,
    renewed: Renewed,
    calls: Calls,
    look: Instant,
}

impl<'a, A: Announcing, S: Fn() -> Option<A>> Finder<'a, A, S> {
    fn new(inner: &'a Inner, start: S, announcing: A, calls: Calls, now: Instant) -> Self {
        Self {
            inner,
            own_hint: key_hint(&inner.identity.public),
            start,
            announcing: Some(announcing),
            renewed: Renewed::default(),
            calls,
            look: now + LOOK,
        }
    }

    /// What the announcing part hears next; takes at most [`WAIT`].
    fn hear(&self) -> Heard {
        match &self.announcing {
            Some(a) => a.hear(),
            None => {
                thread::sleep(WAIT);
                Heard::Nothing
            }
        }
    }

    fn step(&mut self, heard: Heard, now: Instant) {
        match heard {
            Heard::Found(sighting) => self.see(sighting, now),
            Heard::Gone(fullname) => {
                if lock(&self.inner.seen).gone(&fullname) {
                    // One that is still there answers.
                    self.calls.soon(now);
                }
            }
            Heard::Nothing => {}
            Heard::Ended => self.announcing = None,
        }
        self.calls.run(now);
        for (from, found) in self.calls.answers() {
            let sighting = Sighting {
                name: found.name,
                hint: found.hint,
                same_version: found.same_version,
                addrs: vec![SocketAddr::new(from, found.port)],
                source: Source::Answer,
            };
            self.see(sighting, now);
        }
        lock(&self.inner.seen).end(now);

        if now < self.look {
            return;
        }
        self.look = now + LOOK;
        let anew = match self.announcing.as_ref().map(Announcing::refused) {
            Some(Some(cards)) => self.renewed.needed(&cards),
            Some(None) => false,
            None => true,
        };
        if anew {
            if let Some(old) = self.announcing.take() {
                old.end();
            }
            // The new one does not know whom the old one found.
            lock(&self.inner.seen).limit_mdns(now);
            self.announcing = (self.start)();
            self.calls.soon(now);
        }
    }

    /// Takes a machine seen, unless it is this one.
    fn see(&self, sighting: Sighting, now: Instant) {
        if sighting.hint != self.own_hint {
            self.inner.see(sighting, now);
        }
    }

    fn end(self) {
        if let Some(a) = self.announcing {
            a.end();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::net::{Ipv4Addr, UdpSocket};

    use core_protocol::message::MachineState;

    use super::*;
    use crate::call::tests::{answer_of, now_version};
    use crate::seen::KEPT;
    use crate::{Config, Node};

    #[test]
    fn a_refused_card_is_signed_up_anew_once() {
        let mut renewed = Renewed::default();
        let (none, one) = (BTreeSet::new(), BTreeSet::from([21]));
        assert!(!renewed.needed(&none));
        assert!(renewed.needed(&one));
        // Still refused after that: not again and again.
        assert!(!renewed.needed(&one));
        assert!(!renewed.needed(&one));
        // Another card is refused too.
        assert!(renewed.needed(&BTreeSet::from([21, 30])));
        // The first was fine or gone, and is refused once more.
        assert!(!renewed.needed(&BTreeSet::from([30])));
        assert!(renewed.needed(&BTreeSet::from([21, 30])));
    }

    const LAPTOP: &str = "fedcba9876543210";

    /// Stands in for mDNS: nothing is announced.
    struct Quiet<'a> {
        refused: &'a RefCell<BTreeSet<u32>>,
        ended: &'a Cell<u32>,
    }

    impl Announcing for Quiet<'_> {
        fn hear(&self) -> Heard {
            Heard::Nothing
        }

        fn refused(&self) -> Option<BTreeSet<u32>> {
            Some(self.refused.borrow().clone())
        }

        fn end(self) {
            self.ended.set(self.ended.get() + 1);
        }
    }

    /// A node that neither announces nor checks, on this computer only.
    fn node(dir: &std::path::Path) -> Node {
        Node::start(Config {
            name: "here".into(),
            folder: dir.into(),
            bind: Ipv4Addr::LOCALHOST.into(),
            port: 0,
            announce: false,
            idle: crate::IDLE,
            check: None,
            most: 4,
            answer: Arc::new(|_, _| None),
        })
        .unwrap()
    }

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/net-peer-tests")
            .join(format!("{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(node: &Node) -> Vec<(String, MachineState)> {
        let all = node.machines();
        all.into_iter().map(|m| (m.name, m.state)).collect()
    }

    thread_local! {
        /// Where the calls of this test go.
        static CALLED: Cell<Option<SocketAddr>> = const { Cell::new(None) };
    }

    fn called() -> Vec<SocketAddr> {
        CALLED.get().into_iter().collect()
    }

    #[test]
    fn a_machine_that_answers_a_call_is_listed_until_it_answers_no_more() {
        let dir = folder("answers");
        let node = node(&dir);
        let (refused, ended) = (RefCell::default(), Cell::new(0));
        let quiet = || Quiet {
            refused: &refused,
            ended: &ended,
        };
        let other = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        other
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        CALLED.set(Some(other.local_addr().unwrap()));

        let start = Instant::now();
        let calls = Calls::new((Ipv4Addr::LOCALHOST, 0).into(), called, start);
        let inner = node.inner();
        let mut finder = Finder::new(inner, || Some(quiet()), quiet(), calls, start);
        finder.step(Heard::Nothing, start);
        let (_, from) = other.recv_from(&mut [0; 512]).unwrap();
        // Its own answer comes first and is left out.
        let own = key_hint(&node.public_key());
        for hint in [own.as_str(), LAPTOP] {
            let answer = answer_of(hint, &now_version(), 120);
            other.send_to(&answer, from).unwrap();
        }
        let limit = Instant::now() + Duration::from_secs(5);
        while names(&node).is_empty() && Instant::now() < limit {
            thread::sleep(Duration::from_millis(10));
            finder.step(Heard::Nothing, start);
        }
        let desk = ("desk".to_owned(), MachineState::Connected);
        assert_eq!(names(&node), std::slice::from_ref(&desk));

        // Nobody answers any more.
        CALLED.set(None);
        finder.step(Heard::Nothing, start + KEPT - Duration::from_secs(1));
        assert_eq!(names(&node), [desk]);
        finder.step(Heard::Nothing, start + KEPT);
        assert!(names(&node).is_empty());
        finder.end();
        drop(node);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_card_refused_or_a_part_that_ended_starts_the_announcing_anew() {
        let dir = folder("anew");
        let node = node(&dir);
        CALLED.set(None);
        let (refused, ended) = (RefCell::default(), Cell::new(0));
        let started = Cell::new(0);
        let quiet = || Quiet {
            refused: &refused,
            ended: &ended,
        };
        let begin = || {
            started.set(started.get() + 1);
            Some(quiet())
        };
        let start = Instant::now();
        let at = |n: u32| start + LOOK * n;
        let calls = Calls::new((Ipv4Addr::LOCALHOST, 0).into(), called, start);
        let mut finder = Finder::new(node.inner(), begin, quiet(), calls, start);
        let found = |hint: &str, fullname: &str| {
            Heard::Found(Sighting {
                name: fullname.into(),
                hint: hint.into(),
                same_version: true,
                addrs: vec![(Ipv4Addr::LOCALHOST, 47470).into()],
                source: Source::Mdns(fullname.into()),
            })
        };
        finder.step(found(LAPTOP, "laptop"), start);
        finder.step(found(&key_hint(&node.public_key()), "here"), start);
        finder.step(Heard::Nothing, at(1));
        assert_eq!((started.get(), ended.get()), (0, 0));
        assert_eq!(names(&node).len(), 1);

        refused.borrow_mut().insert(21);
        finder.step(Heard::Nothing, at(2));
        finder.step(Heard::Nothing, at(3));
        assert_eq!((started.get(), ended.get()), (1, 1));
        // What the old one found stays for a while.
        finder.step(Heard::Nothing, at(2) + KEPT - Duration::from_secs(1));
        assert_eq!(names(&node).len(), 1);
        finder.step(Heard::Nothing, at(2) + KEPT);
        assert!(names(&node).is_empty());

        // It ended by itself: started again at the next look.
        finder.step(Heard::Ended, at(60));
        assert_eq!((started.get(), ended.get()), (2, 1));
        finder.step(found(LAPTOP, "laptop"), at(60));
        finder.step(Heard::Gone("laptop".into()), at(60));
        assert!(names(&node).is_empty());
        finder.end();
        assert_eq!(ended.get(), 2);
        drop(node);
        let _ = std::fs::remove_dir_all(dir);
    }
}
