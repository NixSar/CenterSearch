//! Asking the whole network who has CenterSearch.
//!
//! mDNS calls a group, and some networks do not carry those calls from the
//! cable to Wi-Fi. The same question sent to the broadcast address arrives
//! there. It goes out from a port other than mDNS's, so it is answered
//! directly to this machine: from the UDP port with the number of the TCP
//! port listened on, which a firewall can be told. What an answer says is
//! trusted no more than what is announced.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use core_protocol::message::PEER_PROTOCOL_VERSION;

use crate::local;

/// "Who has `_centersearch._tcp.local.`?" (PTR, IN).
const QUESTION: &[u8] =
    b"\0\0\0\0\0\x01\0\0\0\0\0\0\x0d_centersearch\x04_tcp\x05local\0\0\x0c\0\x01";

/// What a machine's mDNS name ends with.
const SERVICE: &str = "._centersearch._tcp.local";

const MDNS_PORT: u16 = 5353;

/// The longest mDNS message (RFC 6762, section 17).
const MAX_ANSWER: usize = 9000;

/// Records read of one answer, at most.
const MAX_RECORDS: usize = 64;

/// Answers read at a time, at most.
const MAX_ANSWERS: usize = 64;

/// Between two calls, at least.
const SHORTEST: Duration = Duration::from_secs(5);

/// A machine as its answer describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    pub name: String,
    pub hint: String,
    pub port: u16,
    /// It speaks this version of the peer protocol.
    pub same_version: bool,
}

/// When to call and whom, and the socket the answers come to.
pub(crate) struct Calls {
    /// What the socket is bound to; any port when that one is taken.
    from: SocketAddr,
    /// Where a call goes.
    to: fn() -> Vec<SocketAddr>,
    socket: Option<UdpSocket>,
    next: Instant,
    last: Option<Instant>,
    made: u8,
}

impl Calls {
    /// Calls from `port` to every local network.
    pub fn to_networks(port: u16, now: Instant) -> Self {
        Self::new((Ipv4Addr::UNSPECIFIED, port).into(), networks, now)
    }

    pub fn new(from: SocketAddr, to: fn() -> Vec<SocketAddr>, now: Instant) -> Self {
        Self {
            from,
            to,
            socket: None,
            next: now,
            last: None,
            made: 0,
        }
    }

    /// Calls now, or as soon as [`SHORTEST`] is over.
    pub fn soon(&mut self, now: Instant) {
        let soonest = self.last.map_or(now, |last| now.max(last + SHORTEST));
        self.next = self.next.min(soonest);
    }

    /// Whether it is time to call. Three calls are made in the first 5
    /// seconds, then one a minute.
    fn due(&mut self, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        let pause = match self.made {
            0 => 2,
            1 => 3,
            _ => 60,
        };
        self.made = self.made.saturating_add(1);
        self.last = Some(now);
        self.next = now + Duration::from_secs(pause);
        true
    }

    /// Calls when it is time. A call that cannot be made is left out.
    pub fn run(&mut self, now: Instant) {
        if !self.due(now) {
            return;
        }
        if self.socket.is_none() {
            let any = SocketAddr::new(self.from.ip(), 0);
            self.socket = open(self.from).or_else(|_| open(any)).ok();
        }
        if let Some(socket) = &self.socket {
            for to in (self.to)() {
                let _ = socket.send_to(QUESTION, to);
            }
        }
    }

    /// The answers that came since, each with the address it came from.
    pub fn answers(&self) -> Vec<(IpAddr, Found)> {
        let mut all = Vec::new();
        let Some(socket) = &self.socket else {
            return all;
        };
        // One byte more, by which a longer message is known.
        let mut data = [0; MAX_ANSWER + 1];
        for _ in 0..MAX_ANSWERS {
            match socket.recv_from(&mut data) {
                Ok((n, from)) if n <= MAX_ANSWER => {
                    all.extend(read(&data[..n]).into_iter().map(|f| (from.ip(), f)));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                // Too long, or Windows telling that a call reached nobody.
                _ => {}
            }
        }
        all
    }
}

/// A socket that may call whole networks.
fn open(from: SocketAddr) -> io::Result<UdpSocket> {
    let socket = UdpSocket::bind(from)?;
    socket.set_broadcast(true)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

/// The mDNS port at the broadcast address of each local network this
/// machine is in.
fn networks() -> Vec<SocketAddr> {
    let cards = if_addrs::get_if_addrs().unwrap_or_default();
    let all: BTreeSet<Ipv4Addr> = cards
        .iter()
        .filter(|card| card.is_oper_up() && !card.is_p2p())
        .filter_map(|card| match &card.addr {
            if_addrs::IfAddr::V4(at) => broadcast(at.ip, at.prefixlen),
            if_addrs::IfAddr::V6(_) => None,
        })
        .collect();
    all.into_iter().map(|ip| (ip, MDNS_PORT).into()).collect()
}

/// The broadcast address of the network of `ip`; `None` for one outside the
/// local network, this machine itself, and a network of one or two.
fn broadcast(ip: Ipv4Addr, prefix: u8) -> Option<Ipv4Addr> {
    let called = !ip.is_loopback() && local::is_local(IpAddr::V4(ip));
    (called && (1..=30).contains(&prefix))
        .then(|| Ipv4Addr::from(u32::from(ip) | u32::MAX >> prefix))
}

/// The machines an mDNS answer names. Nothing when it is broken, is none,
/// or speaks of other services.
fn read(data: &[u8]) -> Vec<Found> {
    let machines = records(data).unwrap_or_default();
    let found = |m: Machine| {
        Some(Found {
            port: m.port.filter(|port| *port != 0)?,
            same_version: *m.texts.get("v")? == PEER_PROTOCOL_VERSION.to_string(),
            name: m.texts.get("n")?.clone(),
            hint: m.texts.get("k")?.clone(),
        })
    };
    machines.into_values().filter_map(found).collect()
}

/// What an answer's records tell of one machine.
#[derive(Default)]
struct Machine {
    port: Option<u16>,
    texts: BTreeMap<String, String>,
}

/// The machines of our service in the answer `data`, by their mDNS names;
/// `None` when it is broken or no answer.
fn records(data: &[u8]) -> Option<BTreeMap<String, Machine>> {
    const TXT: u16 = 16;
    const SRV: u16 = 33;
    let mut all: BTreeMap<String, Machine> = BTreeMap::new();
    let mut r = Reader { data, at: 2 };
    if r.number()? & 0x8000 == 0 {
        return None;
    }
    let questions = usize::from(r.number()?);
    let mut count = 0;
    for _ in 0..3 {
        count += usize::from(r.number()?);
    }
    if questions > MAX_RECORDS || count > MAX_RECORDS {
        return None;
    }
    for _ in 0..questions {
        r.name()?;
        r.take(4)?;
    }
    for _ in 0..count {
        let name = r.name()?.to_ascii_lowercase();
        let kind = r.number()?;
        r.take(2)?;
        // A machine that signs off gives its records no time.
        let signs_off = r.take(4)? == [0; 4];
        let len = r.number()?;
        let value = r.take(len.into())?;
        if signs_off || !name.ends_with(SERVICE) {
            continue;
        }
        match kind {
            SRV => {
                let port = value.get(4..6)?;
                all.entry(name).or_default().port = Some(u16::from_be_bytes([port[0], port[1]]));
            }
            TXT => all.entry(name).or_default().texts = texts(value)?,
            _ => {}
        }
    }
    Some(all)
}

/// The `key=value` texts of a TXT record.
fn texts(value: &[u8]) -> Option<BTreeMap<String, String>> {
    let mut all = BTreeMap::new();
    let mut r = Reader { data: value, at: 0 };
    while r.at < value.len() {
        let len = r.take(1)?[0];
        let text = r.take(len.into())?;
        if let Ok(text) = std::str::from_utf8(text)
            && let Some((key, value)) = text.split_once('=')
        {
            // The first of a key counts (RFC 6763, section 6.4).
            all.entry(key.to_ascii_lowercase())
                .or_insert_with(|| value.to_owned());
        }
    }
    Some(all)
}

/// Reads a DNS message from front to back; `None` past its end.
struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let part = self.data.get(self.at..self.at + n)?;
        self.at += n;
        Some(part)
    }

    fn number(&mut self) -> Option<u16> {
        let b = self.take(2)?;
        Some(u16::from_be_bytes([b[0], b[1]]))
    }

    /// A name, its parts joined by dots. Its end may point back to an
    /// earlier name; each pointer must lead further back, so it ends.
    fn name(&mut self) -> Option<String> {
        let mut name = String::new();
        let mut r = Reader { ..*self };
        let mut after = None;
        let mut before = self.at;
        loop {
            let len = r.take(1)?[0];
            match len {
                0 => break,
                1..=63 => {
                    let part = std::str::from_utf8(r.take(len.into())?).ok()?;
                    if !name.is_empty() {
                        name.push('.');
                    }
                    name.push_str(part);
                    if name.len() > 255 {
                        return None;
                    }
                }
                0xc0.. => {
                    let to = usize::from(len & 0x3f) << 8 | usize::from(r.take(1)?[0]);
                    if to >= before {
                        return None;
                    }
                    after.get_or_insert(r.at);
                    before = to;
                    r.at = to;
                }
                _ => return None,
            }
        }
        self.at = after.unwrap_or(r.at);
        Some(name)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const PTR: u16 = 12;
    const TXT: u16 = 16;
    const SRV: u16 = 33;
    /// Where the service's name stands in [`answer`]: after the header.
    const TO_SERVICE: [u8; 2] = [0xc0, 12];

    fn record(out: &mut Vec<u8>, name: &[u8], kind: u16, ttl: u32, data: &[u8]) {
        out.extend(name);
        out.extend(kind.to_be_bytes());
        out.extend([0x80, 1]);
        out.extend(ttl.to_be_bytes());
        out.extend((data.len() as u16).to_be_bytes());
        out.extend(data);
    }

    /// An answer as `mdns-sd` sends it: the pointer to the machine, its port
    /// and its texts, with names that point back to earlier ones.
    fn answer(version: &str, ttl: u32) -> Vec<u8> {
        answer_of("0123456789abcdef", version, ttl)
    }

    /// The same for the machine with the key `hint`.
    pub(crate) fn answer_of(hint: &str, version: &str, ttl: u32) -> Vec<u8> {
        let mut out = b"\0\0\x84\0\0\0\0\x01\0\0\0\x02".to_vec();
        let service = b"\x0d_centersearch\x04_tcp\x05local\0";
        let machine = [b"\x04desk".as_slice(), &TO_SERVICE].concat();
        record(&mut out, service, PTR, ttl, &machine);
        // The machine's name is the last thing written.
        let at = (out.len() - machine.len()) as u16;
        let to_machine = (0xc000 | at).to_be_bytes();
        let srv = b"\0\0\0\0\xb9\x6e\x04desk\x05local\0";
        record(&mut out, &to_machine, SRV, ttl, srv);
        let mut txt = Vec::new();
        for t in ["n=desk", &format!("v={version}"), &format!("k={hint}")] {
            txt.push(t.len() as u8);
            txt.extend(t.as_bytes());
        }
        record(&mut out, &to_machine, TXT, ttl, &txt);
        out
    }

    pub(crate) fn now_version() -> String {
        PEER_PROTOCOL_VERSION.to_string()
    }

    #[test]
    fn an_answer_gives_name_key_and_port() {
        let desk = Found {
            name: "desk".into(),
            hint: "0123456789abcdef".into(),
            port: 47470,
            same_version: true,
        };
        assert_eq!(
            read(&answer(&now_version(), 120)),
            std::slice::from_ref(&desk)
        );
        let other = Found {
            same_version: false,
            ..desk
        };
        assert_eq!(read(&answer("1", 120)), [other]);
    }

    #[test]
    fn a_machine_signing_off_is_not_taken() {
        assert!(read(&answer(&now_version(), 0)).is_empty());
    }

    fn nobody() -> Vec<SocketAddr> {
        Vec::new()
    }

    fn calls(now: Instant) -> Calls {
        Calls::new((Ipv4Addr::LOCALHOST, 0).into(), nobody, now)
    }

    #[test]
    fn calls_come_from_the_port_given_or_from_any_when_it_is_taken() {
        let port = |calls: &Calls| calls.socket.as_ref().unwrap().local_addr().unwrap().port();
        let free = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let from = free.local_addr().unwrap();
        let now = Instant::now();
        let mut second = Calls::new(from, nobody, now);
        second.run(now);
        assert_ne!(port(&second), from.port());
        drop(free);
        let mut first = Calls::new(from, nobody, now);
        first.run(now);
        assert_eq!(port(&first), from.port());
    }

    #[test]
    fn a_question_or_an_answer_of_another_service_is_not_taken() {
        assert!(read(QUESTION).is_empty());
        let mut question = answer(&now_version(), 120);
        question[2] = 0;
        assert!(read(&question).is_empty());
        let mut other = answer(&now_version(), 120);
        other[14] = b'x';
        assert!(read(&other).is_empty());
    }

    #[test]
    fn an_answer_cut_off_anywhere_gives_nothing() {
        let whole = answer(&now_version(), 120);
        for n in 0..whole.len() {
            assert!(read(&whole[..n]).is_empty(), "{n}");
        }
    }

    #[test]
    fn a_name_that_points_to_itself_or_ahead_ends() {
        let header = b"\0\0\x84\0\0\0\0\x01\0\0\0\0";
        for to in [12, 14, 200] {
            let mut data = header.to_vec();
            record(&mut data, &[0xc0, to], PTR, 120, &[0xc0, to]);
            assert!(read(&data).is_empty());
        }
    }

    #[test]
    fn only_local_networks_are_called() {
        let of = |ip: &str, prefix| broadcast(ip.parse().unwrap(), prefix).map(|b| b.to_string());
        assert_eq!(of("192.168.0.101", 24).as_deref(), Some("192.168.0.255"));
        assert_eq!(of("172.18.16.1", 20).as_deref(), Some("172.18.31.255"));
        for (ip, prefix) in [
            ("127.0.0.1", 8),
            ("8.8.8.8", 24),
            ("10.1.2.3", 32),
            ("10.1.2.3", 31),
            ("10.1.2.3", 0),
            ("10.1.2.3", 33),
        ] {
            assert_eq!(of(ip, prefix), None, "{ip}/{prefix}");
        }
    }

    #[test]
    fn three_calls_come_at_the_start_then_one_a_minute() {
        let start = Instant::now();
        let mut calls = calls(start);
        let at: Vec<u64> = (0..=130)
            .filter(|s| calls.due(start + Duration::from_secs(*s)))
            .collect();
        assert_eq!(at, [0, 2, 5, 65, 125]);
    }

    #[test]
    fn a_call_wanted_soon_waits_for_the_shortest_time() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut calls = calls(start);
        for s in [0, 2, 5] {
            assert!(calls.due(at(s)));
        }
        calls.soon(at(6));
        assert!(!calls.due(at(9)));
        assert!(calls.due(at(10)));
        calls.soon(at(40));
        assert!(calls.due(at(40)));
    }
}
