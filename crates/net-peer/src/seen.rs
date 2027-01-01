//! Where machines were seen on the network, by the short form of the key
//! they announce. What the network says is not trusted: it may hide no
//! machine, so what is heard of one key is added up.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use core_protocol::message::MAX_MACHINES;

use crate::local;
use crate::node::plain_name;

/// A machine not heard of again for this long is taken out, unless mDNS
/// says when.
pub(crate) const KEPT: Duration = Duration::from_secs(180);

/// Machines kept from the network, at most.
const MAX_SEEN: usize = MAX_MACHINES;

/// Addresses kept of one machine, at most, for each way it is found: false
/// announcements take no place from its own answers.
const MAX_ADDRESSES: usize = 16;

/// How a machine was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Source {
    /// Its address was given: it stays until another one is given.
    Hand,
    /// By mDNS under this name, which also tells its end.
    Mdns(String),
    /// By its answer to a call: it ends after [`KEPT`].
    Answer,
}

/// What was heard of one machine at a time.
#[derive(Debug, Clone)]
pub(crate) struct Sighting {
    pub name: String,
    /// The short form of the key it announced.
    pub hint: String,
    /// It speaks this version of the peer protocol.
    pub same_version: bool,
    pub addrs: Vec<SocketAddr>,
    pub source: Source,
}

/// One address a machine was seen at.
struct Place {
    addr: SocketAddr,
    name: String,
    same_version: bool,
    source: Source,
    /// When it was heard of last.
    heard: Instant,
    /// When it ends unless heard of again.
    until: Option<Instant>,
}

impl Place {
    /// Found by mDNS, by an answer or by hand as the other, whatever the
    /// name.
    fn is_found_as(&self, other: &Source) -> bool {
        std::mem::discriminant(&self.source) == std::mem::discriminant(other)
    }
}

/// Every machine seen, by the short form of its key. None is kept without
/// a place.
#[derive(Default)]
pub(crate) struct Seen {
    all: HashMap<String, Vec<Place>>,
}

impl Seen {
    /// Takes what was heard; whether the machine was not known at one of
    /// the addresses. A name that may not be shown, an address outside the
    /// local network and a short key form that is not one are not taken. At
    /// most [`MAX_SEEN`] machines are kept; a `paired` one takes the place of
    /// one that is not. Past [`MAX_ADDRESSES`] a new address takes the place
    /// of the one not heard of for the longest time.
    pub fn take(&mut self, s: Sighting, paired: impl Fn(&str) -> bool, now: Instant) -> bool {
        let hint_ok = s.hint.len() == 16 && s.hint.bytes().all(|b| b.is_ascii_hexdigit());
        let mut addrs = s.addrs;
        addrs.retain(|a| local::is_local(a.ip()));
        addrs.truncate(MAX_ADDRESSES);
        if !plain_name(&s.name) || !hint_ok || addrs.is_empty() {
            return false;
        }
        if !self.all.contains_key(&s.hint) && self.all.len() >= MAX_SEEN {
            let other = self.all.keys().find(|h| !paired(h)).cloned();
            match other.filter(|_| paired(&s.hint)) {
                Some(other) => self.all.remove(&other),
                None => return false,
            };
        }
        let places = self.all.entry(s.hint).or_default();
        // Hand and mDNS give all of a machine's addresses at once.
        match &s.source {
            Source::Hand => places.retain(|p| p.source != Source::Hand),
            Source::Mdns(_) => {
                for p in places.iter_mut().filter(|p| p.source == s.source) {
                    if !addrs.contains(&p.addr) {
                        p.until.get_or_insert(now + KEPT);
                    }
                }
            }
            Source::Answer => {}
        }
        let until = (s.source == Source::Answer).then(|| now + KEPT);
        let mut new = false;
        for addr in addrs {
            new |= places.iter().all(|p| p.addr != addr);
            let place = Place {
                addr,
                name: s.name.clone(),
                same_version: s.same_version,
                source: s.source.clone(),
                heard: now,
                until,
            };
            // The port in an answer is as its sender says, the address is
            // where it came from: one place for each.
            let same = |p: &&mut Place| match s.source {
                Source::Answer => p.source == s.source && p.addr.ip() == addr.ip(),
                _ => p.source == s.source && p.addr == addr,
            };
            if let Some(old) = places.iter_mut().find(same) {
                *old = place;
                continue;
            }
            let alike = || {
                let all = places.iter().enumerate();
                all.filter(|(_, p)| p.is_found_as(&s.source))
            };
            if alike().count() >= MAX_ADDRESSES
                && let Some((oldest, _)) = alike().min_by_key(|(_, p)| p.heard)
            {
                places.remove(oldest);
            }
            places.push(place);
        }
        new
    }

    /// The machine mDNS knows as `fullname` is gone, and with it what it
    /// answered from the same addresses. Whether anything was taken out.
    pub fn gone(&mut self, fullname: &str) -> bool {
        let mut any = false;
        self.all.retain(|_, places| {
            let of = |p: &Place| matches!(&p.source, Source::Mdns(f) if f == fullname);
            let addrs: Vec<SocketAddr> = places.iter().filter(|p| of(p)).map(|p| p.addr).collect();
            any |= !addrs.is_empty();
            places.retain(|p| !(of(p) || p.source == Source::Answer && addrs.contains(&p.addr)));
            !places.is_empty()
        });
        any
    }

    /// Takes out what has ended.
    pub fn end(&mut self, now: Instant) {
        self.all.retain(|_, places| {
            places.retain(|p| p.until.is_none_or(|until| now < until));
            !places.is_empty()
        });
    }

    /// Lets everything mDNS found end, unless it is found again.
    pub fn limit_mdns(&mut self, now: Instant) {
        for p in self.all.values_mut().flatten() {
            if matches!(p.source, Source::Mdns(_)) {
                p.until.get_or_insert(now + KEPT);
            }
        }
    }

    /// Where the machine with the key `hint` is asked; empty when it is not
    /// seen, or only under another version of the peer protocol.
    pub fn addrs(&self, hint: &str) -> Vec<SocketAddr> {
        let mut addrs = Vec::new();
        for p in self.all.get(hint).into_iter().flatten() {
            if p.same_version && !addrs.contains(&p.addr) {
                addrs.push(p.addr);
            }
        }
        addrs
    }

    /// Whether the machine with the key `hint` speaks this version; `None`
    /// when it is not seen.
    pub fn same_version(&self, hint: &str) -> Option<bool> {
        let places = self.all.get(hint)?;
        Some(places.iter().any(|p| p.same_version))
    }

    /// The machines `paired` does not know, each with its name, the short
    /// form of its key and whether it speaks this version. Of several with
    /// one name only one is given, always the same.
    pub fn others(&self, paired: impl Fn(&str) -> bool) -> Vec<(&str, &str, bool)> {
        let mut all: Vec<(&str, &str, bool)> = self
            .all
            .iter()
            .filter(|(hint, _)| !paired(hint))
            .filter_map(|(hint, places)| {
                let same = places.iter().any(|p| p.same_version);
                let p = places.iter().rfind(|p| p.same_version == same)?;
                Some((p.name.as_str(), hint.as_str(), same))
            })
            .collect();
        all.sort_by_key(|(name, hint, same)| (*name, !same, *hint));
        all.dedup_by_key(|(name, ..)| *name);
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESK: &str = "0123456789abcdef";
    const LAPTOP: &str = "fedcba9876543210";

    fn at(n: u8) -> SocketAddr {
        SocketAddr::from(([192, 168, 0, n], 47470))
    }

    fn heard(name: &str, hint: &str, addrs: &[SocketAddr], source: Source) -> Sighting {
        Sighting {
            name: name.into(),
            hint: hint.into(),
            same_version: true,
            addrs: addrs.to_vec(),
            source,
        }
    }

    fn mdns(name: &str) -> Source {
        Source::Mdns(format!("{name}._centersearch._tcp.local."))
    }

    fn nobody(_: &str) -> bool {
        false
    }

    #[test]
    fn a_false_address_does_not_take_the_real_one_away() {
        let now = Instant::now();
        let mut seen = Seen::default();
        assert!(seen.take(heard("desk", DESK, &[at(2)], mdns("desk")), nobody, now));
        // Someone else announces the same name and key, both ways.
        seen.take(heard("desk", DESK, &[at(66)], mdns("false")), nobody, now);
        seen.take(heard("desk", DESK, &[at(67)], Source::Answer), nobody, now);
        assert_eq!(seen.addrs(DESK), [at(2), at(66), at(67)]);
        // Or under the same mDNS name: the real one stays for a while.
        seen.take(heard("desk", DESK, &[at(68)], mdns("desk")), nobody, now);
        assert!(seen.addrs(DESK).contains(&at(2)));
        // Known at this address already.
        assert!(!seen.take(heard("desk", DESK, &[at(2)], Source::Answer), nobody, now));
    }

    #[test]
    fn each_place_has_its_own_end() {
        let now = Instant::now();
        let mut seen = Seen::default();
        seen.take(heard("desk", DESK, &[at(2)], mdns("desk")), nobody, now);
        seen.take(heard("desk", DESK, &[at(3)], Source::Answer), nobody, now);
        seen.take(heard("laptop", LAPTOP, &[at(4)], Source::Hand), nobody, now);
        seen.end(now + KEPT - Duration::from_secs(1));
        assert_eq!(seen.addrs(DESK), [at(2), at(3)]);
        seen.end(now + KEPT);
        assert_eq!(seen.addrs(DESK), [at(2)]);
        // mDNS is started anew and does not find it again.
        seen.limit_mdns(now);
        seen.end(now + KEPT);
        assert_eq!(seen.same_version(DESK), None);
        assert_eq!(seen.addrs(LAPTOP), [at(4)]);
    }

    #[test]
    fn found_again_it_ends_no_more() {
        let now = Instant::now();
        let mut seen = Seen::default();
        seen.take(heard("desk", DESK, &[at(2)], mdns("desk")), nobody, now);
        seen.limit_mdns(now);
        seen.take(heard("desk", DESK, &[at(2)], mdns("desk")), nobody, now);
        seen.end(now + KEPT);
        assert_eq!(seen.addrs(DESK), [at(2)]);
    }

    #[test]
    fn a_machine_that_signs_off_is_gone_however_it_was_found() {
        let now = Instant::now();
        let mut seen = Seen::default();
        seen.take(heard("desk", DESK, &[at(2)], mdns("desk")), nobody, now);
        seen.take(heard("desk", DESK, &[at(2)], Source::Answer), nobody, now);
        seen.take(
            heard("laptop", LAPTOP, &[at(4)], Source::Answer),
            nobody,
            now,
        );
        assert!(!seen.gone("other._centersearch._tcp.local."));
        assert!(seen.gone("desk._centersearch._tcp.local."));
        assert_eq!(seen.same_version(DESK), None);
        assert_eq!(seen.addrs(LAPTOP), [at(4)]);
    }

    #[test]
    fn another_version_is_told_and_not_asked() {
        let now = Instant::now();
        let mut seen = Seen::default();
        let mut old = heard("desk", DESK, &[at(2)], mdns("desk"));
        old.same_version = false;
        seen.take(old.clone(), nobody, now);
        assert_eq!(seen.same_version(DESK), Some(false));
        assert!(seen.addrs(DESK).is_empty());
        assert_eq!(seen.others(nobody), [("desk", DESK, false)]);
        // Only said so by someone else: it is asked all the same.
        seen.take(heard("desk", DESK, &[at(3)], Source::Answer), nobody, now);
        assert_eq!(seen.addrs(DESK), [at(3)]);
        assert_eq!(seen.others(nobody), [("desk", DESK, true)]);
        // Brought to this version.
        seen.take(heard("desk", DESK, &[at(2)], mdns("desk")), nobody, now);
        assert_eq!(seen.addrs(DESK), [at(2), at(3)]);
    }

    #[test]
    fn of_two_machines_with_one_name_always_the_same_is_given() {
        let now = Instant::now();
        let mut seen = Seen::default();
        seen.take(heard("pc", LAPTOP, &[at(4)], Source::Hand), nobody, now);
        seen.take(heard("pc", DESK, &[at(2)], Source::Hand), nobody, now);
        assert_eq!(seen.others(nobody), [("pc", DESK, true)]);
        assert_eq!(seen.others(|h| h == DESK), [("pc", LAPTOP, true)]);
    }

    #[test]
    fn false_places_are_limited_and_keep_no_real_one_out() {
        let now = Instant::now();
        let later = |n: u8| now + Duration::from_secs(n.into());
        let answer = |addr| heard("desk", DESK, &[addr], Source::Answer);
        let mut seen = Seen::default();
        // One computer answers with many ports: its last one counts.
        for port in 1..=40 {
            let addr = SocketAddr::from(([192, 168, 0, 66], port));
            seen.take(answer(addr), nobody, now);
        }
        assert_eq!(seen.addrs(DESK).len(), 1);
        // It announces as many names with as many addresses.
        for n in 100..=140 {
            let false_one = heard("desk", DESK, &[at(n)], mdns(&format!("false-{n}")));
            seen.take(false_one, nobody, now);
        }
        assert_eq!(seen.addrs(DESK).len(), MAX_ADDRESSES + 1);
        assert!(seen.take(answer(at(2)), nobody, now));
        assert!(seen.addrs(DESK).contains(&at(2)));
        // Many answer: what was not heard of for the longest time goes.
        for n in 3..=40 {
            seen.take(answer(at(n)), nobody, later(n));
        }
        seen.take(answer(at(2)), nobody, later(41));
        assert!(seen.addrs(DESK).contains(&at(2)));
        assert_eq!(seen.addrs(DESK).len(), 2 * MAX_ADDRESSES);
    }
}
