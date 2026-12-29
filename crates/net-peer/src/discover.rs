//! Finding machines on the local network (mDNS), and being found.
//!
//! A machine announces the service `_centersearch._tcp.local.` with its
//! listening port and three texts: `n`, its name; `v`, the peer protocol
//! version; `k`, the short form of its key. What is announced is not
//! trusted: it only says whom to ask where, and the connection proves the
//! key.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use core_protocol::message::PEER_PROTOCOL_VERSION;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};

use crate::identity::key_hint;
use crate::node::{Inner, Seen, lock};

const SERVICE: &str = "_centersearch._tcp.local.";

pub(crate) struct Discovery {
    daemon: ServiceDaemon,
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

impl Discovery {
    /// Announces this machine and starts looking for others.
    pub fn start(inner: Arc<Inner>, port: u16) -> io::Result<Self> {
        let daemon = ServiceDaemon::new().map_err(io::Error::other)?;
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
        daemon.register(info).map_err(io::Error::other)?;
        let events = daemon.browse(SERVICE).map_err(io::Error::other)?;
        let thread = thread::Builder::new()
            .name("peer-discovery".into())
            .spawn(move || {
                while !inner.stopping.load(std::sync::atomic::Ordering::SeqCst) {
                    match events.recv_timeout(Duration::from_millis(200)) {
                        Ok(e) => note(&inner, &hint, e),
                        Err(mdns_sd::RecvTimeoutError::Timeout) => {}
                        Err(_) => return,
                    }
                }
            })?;
        Ok(Self { daemon, thread })
    }

    pub fn stop(self) {
        let _ = self.daemon.shutdown();
        let _ = self.thread.join();
    }
}

/// Takes one event into the list of machines seen.
fn note(inner: &Inner, own_hint: &str, event: ServiceEvent) {
    match event {
        ServiceEvent::ServiceResolved(info) => {
            let text = |key: &str| {
                info.get_property_val_str(key)
                    .unwrap_or_default()
                    .to_owned()
            };
            let (name, hint) = (text("n"), text("k"));
            if hint == own_hint || text("v") != PEER_PROTOCOL_VERSION.to_string() {
                return;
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
            };
            // The rest of the checks, and the limits, are in `see`.
            inner.see(name, at);
        }
        ServiceEvent::ServiceRemoved(_, fullname) => {
            lock(&inner.seen).retain(|_, s| s.fullname.as_deref() != Some(fullname.as_str()));
        }
        _ => {}
    }
}
