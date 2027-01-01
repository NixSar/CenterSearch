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
use crate::node::{Inner, Seen, lock};

const SERVICE: &str = "_centersearch._tcp.local.";

/// How often the network cards are looked at.
const LOOK: Duration = Duration::from_secs(5);

/// A machine not heard of again for this long is taken out, unless mDNS
/// says when.
const KEPT: Duration = Duration::from_secs(180);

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

    /// Signs off and waits until it has ended, so that one started next
    /// does not find the name taken.
    fn end(self) {
        if let Ok(ended) = self.daemon.shutdown() {
            let _ = ended.recv_timeout(Duration::from_secs(2));
        }
    }

    /// The network cards on which the calls of others are not heard, as the
    /// system refused to sign up to them; `None` when it does not tell.
    fn refused(&self) -> Option<BTreeSet<u32>> {
        let status = self.daemon.status().ok()?;
        let DaemonStatus::Running(state) = status.recv_timeout(Duration::from_secs(1)).ok()? else {
            return None;
        };
        let deaf = |m: &&mdns_sd::EnabledIntf| m.ipv4().is_some_and(|v4| !v4.is_joined());
        let cards = state.enabled_intfs().iter().filter(deaf);
        Some(cards.map(mdns_sd::EnabledIntf::index).collect())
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
    pub fn start(inner: Arc<Inner>, port: u16) -> io::Result<Self> {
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
        let info = ServiceInfo::new(SERVICE, &instance, &host, "", port, &texts[..])
            .map_err(io::Error::other)?
            .enable_addr_auto();
        let mdns = Mdns::start(&info).map_err(io::Error::other)?;
        let thread = thread::Builder::new()
            .name("peer-discovery".into())
            .spawn(move || run(&inner, &hint, &info, mdns))?;
        Ok(Self { thread })
    }

    /// Waits for the end; `inner.stopping` is set before.
    pub fn stop(self) {
        let _ = self.thread.join();
    }
}

fn run(inner: &Inner, own_hint: &str, info: &ServiceInfo, mdns: Mdns) {
    let mut mdns = Some(mdns);
    let mut renewed = Renewed::default();
    let mut calls = Calls::new(Instant::now());
    let mut look = Instant::now() + LOOK;
    while !inner.stopping.load(Ordering::SeqCst) {
        let wait = Duration::from_millis(200);
        let event = mdns.as_ref().map(|m| m.events.recv_timeout(wait));
        match event {
            Some(Ok(e)) => {
                if note(inner, own_hint, e) {
                    calls.soon(Instant::now());
                }
            }
            Some(Err(mdns_sd::RecvTimeoutError::Timeout)) => {}
            // It ended by itself, or could not be started.
            Some(Err(_)) => mdns = None,
            None => thread::sleep(wait),
        }

        let now = Instant::now();
        calls.run(now);
        for (from, found) in calls.answers() {
            if found.hint != own_hint {
                let at = Seen {
                    addrs: vec![SocketAddr::new(from, found.port)],
                    hint: found.hint,
                    fullname: None,
                    until: Some(now + KEPT),
                };
                inner.see(found.name, at);
            }
        }
        let mut seen = lock(&inner.seen);
        seen.retain(|_, s| !s.is_over(now));
        drop(seen);

        if now < look {
            continue;
        }
        look = now + LOOK;
        let refused = mdns.as_ref().map(Mdns::refused);
        let anew = match refused {
            Some(Some(cards)) => renewed.needed(&cards),
            Some(None) => false,
            None => true,
        };
        if anew {
            if let Some(old) = mdns.take() {
                old.end();
            }
            // The new one does not know whom the old one found.
            for s in lock(&inner.seen).values_mut() {
                s.limit(now + KEPT);
            }
            mdns = Mdns::start(info).ok();
            calls.soon(now);
        }
    }
    if let Some(m) = mdns {
        let _ = m.daemon.shutdown();
    }
}

/// Takes one event into the list of machines seen. Whether a machine was
/// taken out.
fn note(inner: &Inner, own_hint: &str, event: ServiceEvent) -> bool {
    match event {
        ServiceEvent::ServiceResolved(info) => {
            let text = |key: &str| {
                info.get_property_val_str(key)
                    .unwrap_or_default()
                    .to_owned()
            };
            let (name, hint) = (text("n"), text("k"));
            if hint == own_hint || text("v") != PEER_PROTOCOL_VERSION.to_string() {
                return false;
            }
            // The listener takes IPv4 connections.
            let addrs = info
                .get_addresses()
                .iter()
                .map(|a| a.to_ip_addr())
                .filter(|ip| matches!(ip, IpAddr::V4(_)))
                .map(|ip| SocketAddr::new(ip, info.get_port()))
                .collect();
            let at = Seen {
                addrs,
                hint,
                fullname: Some(info.get_fullname().to_owned()),
                until: None,
            };
            // The rest of the checks, and the limits, are in `see`.
            inner.see(name, at);
            false
        }
        ServiceEvent::ServiceRemoved(_, fullname) => {
            let mut seen = lock(&inner.seen);
            let before = seen.len();
            seen.retain(|_, s| s.fullname.as_deref() != Some(fullname.as_str()));
            seen.len() < before
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
