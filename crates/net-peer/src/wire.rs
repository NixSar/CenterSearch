//! One encrypted connection between two machines.
//!
//! The side that connects sends five bytes (`CSP`, the peer protocol
//! version, the kind of connection). On a search connection both then
//! run the Noise handshake `IK`: the connecting side knows the other's
//! key beforehand, and the answering side learns the connecting key and
//! decides whether it is known before it answers anything. After that
//! every message is a core-protocol frame, cut into pieces of at most
//! [`CHUNK`] bytes, each encrypted and sent with its two-byte length.
//!
//! On a pairing connection the two exchange a nonce and a point each,
//! get a key from the code (`pairing.rs`) and run the Noise handshake
//! `XXpsk3` with it, in which each learns the other's key.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use core_protocol::Validate;
use core_protocol::frame::{self, FrameDecoder};
use core_protocol::message::PEER_PROTOCOL_VERSION;
use serde::Serialize;
use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use crate::identity::{Identity, Key, NOISE_IK, key_hint};
use crate::node::plain_name;
use crate::pairing::{self, Code, NONCE, Point, Psk};

/// What a connection starts with; the last byte says "searches".
const HELLO: [u8; 5] = [b'C', b'S', b'P', PEER_PROTOCOL_VERSION, 1];

/// The same for a pairing connection; the last byte says "pairing".
const HELLO_PAIR: [u8; 5] = [b'C', b'S', b'P', PEER_PROTOCOL_VERSION, 2];

/// The handshake of a pairing connection: neither side knows the other's
/// key beforehand, and both prove the key they got from the code.
const NOISE_PAIR: &str = "Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s";

/// What the side that showed the code sends last, encrypted: it holds the
/// same key and has stored the other machine.
const PAIRED: &[u8] = b"paired";

/// What it sends in place of [`PAIRED`] when it has the most machines
/// paired: it has stored nothing.
const FULL: &[u8] = b"full";

/// What it sends in place of [`PAIRED`] when it holds a machine of that
/// name paired under another key: it has stored nothing.
const HELD: &[u8] = b"held";

/// What the answering side of a search connection sends with its handshake
/// message, encrypted, to a machine it does not hold paired. Only the
/// holder of its key can send it, and only a machine that knows that key
/// gets it.
const UNPAIRED: &[u8] = b"unpaired";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Search,
    Pair,
}

/// The longest Noise message.
const NOISE_MAX: usize = 65535;

/// Bytes of a frame in one Noise message.
const CHUNK: usize = 60_000;

/// The asking side of a pairing waits this long for the "paired" message
/// after its last handshake message, and the showing side has as long to
/// send it.
const PAIRED_LIMIT: Duration = Duration::from_secs(5);

/// The asking side of a pairing waits this long for the first answer.
const ANSWER_LIMIT: Duration = Duration::from_millis(1500);

/// A probe looks this often whether the node stops.
const STOP_LOOK: Duration = Duration::from_millis(50);

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;

pub(crate) struct Session {
    stream: TcpStream,
    noise: snow::TransportState,
    /// When reads and writes end; `None`: each waits as long as the
    /// stream's own limits say.
    deadline: Option<Instant>,
}

impl Session {
    fn new(stream: TcpStream, noise: snow::TransportState) -> Self {
        Self {
            stream,
            noise,
            deadline: None,
        }
    }
}

fn invalid(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// The time left until `deadline`, as the stream's limit for one read or
/// write; `None`: the stream's own limits stay.
fn time_left(deadline: Option<Instant>) -> io::Result<Option<Duration>> {
    let Some(deadline) = deadline else {
        return Ok(None);
    };
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(Some(left))
}

/// Fills `buf`, ending at `deadline` however slowly the bytes arrive.
fn read_all(s: &mut TcpStream, buf: &mut [u8], deadline: Option<Instant>) -> io::Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        if let Some(left) = time_left(deadline)? {
            s.set_read_timeout(Some(left))?;
        }
        match s.read(&mut buf[filled..]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Writes all of `bytes`, ending at `deadline` however slowly they are
/// taken.
fn write_all(s: &mut TcpStream, bytes: &[u8], deadline: Option<Instant>) -> io::Result<()> {
    let mut sent = 0;
    while sent < bytes.len() {
        if let Some(left) = time_left(deadline)? {
            s.set_write_timeout(Some(left))?;
        }
        match s.write(&bytes[sent..]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => sent += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn write_chunk(s: &mut TcpStream, bytes: &[u8], deadline: Option<Instant>) -> io::Result<()> {
    let mut out = Vec::with_capacity(2 + bytes.len());
    out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(bytes);
    write_all(s, &out, deadline)
}

fn read_chunk(s: &mut TcpStream, deadline: Option<Instant>) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 2];
    read_all(s, &mut len, deadline)?;
    let mut bytes = vec![0u8; usize::from(u16::from_be_bytes(len))];
    read_all(s, &mut bytes, deadline)?;
    Ok(bytes)
}

fn builder(me: &Identity) -> io::Result<snow::Builder<'_>> {
    snow::Builder::new(NOISE_IK.parse().map_err(io::Error::other)?)
        .local_private_key(&me.private)
        .map_err(io::Error::other)?
        .prologue(&HELLO)
        .map_err(io::Error::other)
}

/// Connects to all of `addrs` at the same time and does `then` with each
/// connection: what came of them, in the order they are done. One that is
/// not there or that a firewall keeps silent holds up none of the others.
/// Connecting ends after `limit` at the latest.
pub(crate) fn reach<T: Send + 'static>(
    addrs: &[SocketAddr],
    limit: Duration,
    then: impl Fn(TcpStream) -> io::Result<T> + Clone + Send + 'static,
) -> mpsc::Receiver<T> {
    let (tx, rx) = mpsc::channel();
    for &addr in addrs {
        let tx = tx.clone();
        let then = then.clone();
        // One that cannot be started is an address not reached.
        let _ = thread::Builder::new()
            .name("peer-connect".into())
            .spawn(move || {
                if let Ok(done) = TcpStream::connect_timeout(&addr, limit).and_then(then) {
                    let _ = tx.send(done);
                }
            });
    }
    rx
}

/// Connects to the machine that holds the key `their`, at whichever of
/// `addrs` it is reached. Fails when none of them holds it or it does not
/// know ours. All of it takes at most `limit`.
pub(crate) fn connect(
    addrs: &[SocketAddr],
    limit: Duration,
    me: &Identity,
    their: &Key,
) -> io::Result<Session> {
    let deadline = Some(Instant::now() + limit);
    let (me, their) = (me.clone(), *their);
    reach(addrs, limit, move |stream| {
        greet(stream, deadline, &me, &their)
    })
    .recv()
    .map_err(|_| io::ErrorKind::NotConnected.into())
}

/// How far a machine was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reached {
    /// It holds this machine paired.
    Yes,
    /// It says that it does not hold this machine paired.
    Unpaired,
    /// Nobody took a connection, or what took it did not prove the key.
    No,
}

/// What the connections of one probe share.
struct Probe {
    me: Identity,
    their: Key,
    /// Each once more, to end it; `None` once the probe is over.
    streams: Mutex<Option<Vec<TcpStream>>>,
}

impl Probe {
    fn streams(&self) -> MutexGuard<'_, Option<Vec<TcpStream>>> {
        self.streams.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn try_one(
        &self,
        stream: TcpStream,
        deadline: Option<Instant>,
        own_port: u16,
    ) -> io::Result<Reached> {
        let (to, from) = (stream.peer_addr()?, stream.local_addr()?);
        if to.ip() == from.ip() && to.port() == own_port {
            return Err(invalid("this machine"));
        }
        match self.streams().as_mut() {
            Some(all) => all.push(stream.try_clone()?),
            None => return Err(io::ErrorKind::Interrupted.into()),
        }
        match greet(stream, deadline, &self.me, &self.their) {
            Ok(_) => Ok(Reached::Yes),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok(Reached::Unpaired),
            Err(e) => Err(e),
        }
    }

    /// Ends what still runs.
    fn end(&self) {
        for s in self.streams().take().into_iter().flatten() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

/// Whether the machine that holds the key `their` is reached at one of
/// `addrs`. Takes at most `limit` to connect and prove the keys, and ends at
/// once when `stopping` is set. This computer may have one of the addresses
/// in a network of its own: a connection to its own address and `own_port`
/// does not count.
pub(crate) fn probe(
    addrs: &[SocketAddr],
    limit: Duration,
    me: &Identity,
    their: &Key,
    own_port: u16,
    stopping: &AtomicBool,
) -> Reached {
    let deadline = Some(Instant::now() + limit);
    let probe = Arc::new(Probe {
        me: me.clone(),
        their: *their,
        streams: Mutex::new(Some(Vec::new())),
    });
    // A connection made after the probe is over finds no keys and is closed.
    let weak = Arc::downgrade(&probe);
    let all = reach(addrs, limit, move |stream| match weak.upgrade() {
        Some(probe) => probe.try_one(stream, deadline, own_port),
        None => Err(io::ErrorKind::Interrupted.into()),
    });
    let reached = loop {
        if stopping.load(Ordering::SeqCst) {
            break Reached::No;
        }
        match all.recv_timeout(STOP_LOOK) {
            Ok(reached) => break reached,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break Reached::No,
        }
    };
    probe.end();
    reached
}

/// The asking side's handshake of a connection for searches. Fails with
/// `PermissionDenied` when the other side proves its key and says that it
/// does not hold this machine paired.
fn greet(
    mut stream: TcpStream,
    deadline: Option<Instant>,
    me: &Identity,
    their: &Key,
) -> io::Result<Session> {
    stream.set_nodelay(true)?;
    let mut hs = builder(me)?
        .remote_public_key(their)
        .map_err(io::Error::other)?
        .build_initiator()
        .map_err(io::Error::other)?;
    let mut buf = vec![0u8; NOISE_MAX];
    let n = hs.write_message(&[], &mut buf).map_err(io::Error::other)?;
    write_all(&mut stream, &HELLO, deadline)?;
    write_chunk(&mut stream, &buf[..n], deadline)?;
    let reply = read_chunk(&mut stream, deadline)?;
    let n = hs
        .read_message(&reply, &mut buf)
        .map_err(io::Error::other)?;
    match &buf[..n] {
        b"" => {}
        UNPAIRED => return Err(io::ErrorKind::PermissionDenied.into()),
        _ => return Err(invalid("not the end of a handshake")),
    }
    let noise = hs.into_transport_mode().map_err(io::Error::other)?;
    Ok(Session::new(stream, noise))
}

/// Takes a connection for searches: the session and the connecting
/// machine's key. A key `known` does not hold is told so and nothing else.
/// All of it takes at most `limit`.
#[cfg(test)]
pub(crate) fn accept(
    mut stream: TcpStream,
    limit: Duration,
    me: &Identity,
    known: impl Fn(&Key) -> bool,
) -> io::Result<(Session, Key)> {
    let deadline = Some(Instant::now() + limit);
    stream.set_nodelay(true)?;
    if hello(&mut stream, deadline)? != Kind::Search {
        return Err(invalid("not a connection for searches"));
    }
    accept_search(stream, deadline, me, known)
}

/// What a connection is for, by its first five bytes.
pub(crate) fn hello(stream: &mut TcpStream, deadline: Option<Instant>) -> io::Result<Kind> {
    let mut hello = [0u8; 5];
    read_all(stream, &mut hello, deadline)?;
    if hello == HELLO {
        Ok(Kind::Search)
    } else if hello == HELLO_PAIR {
        Ok(Kind::Pair)
    } else {
        Err(invalid("not a CenterSearch machine of this version"))
    }
}

/// [`accept`], after the hello.
pub(crate) fn accept_search(
    mut stream: TcpStream,
    deadline: Option<Instant>,
    me: &Identity,
    known: impl Fn(&Key) -> bool,
) -> io::Result<(Session, Key)> {
    let mut hs = builder(me)?.build_responder().map_err(io::Error::other)?;
    let first = read_chunk(&mut stream, deadline)?;
    let mut buf = vec![0u8; NOISE_MAX];
    hs.read_message(&first, &mut buf)
        .map_err(io::Error::other)?;
    let key: Key = hs
        .get_remote_static()
        .and_then(|k| k.try_into().ok())
        .ok_or_else(|| invalid("no key"))?;
    let known = known(&key);
    let says = if known { b"" } else { UNPAIRED };
    let n = hs.write_message(says, &mut buf).map_err(io::Error::other)?;
    write_chunk(&mut stream, &buf[..n], deadline)?;
    if !known {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "not a paired machine",
        ));
    }
    let noise = hs.into_transport_mode().map_err(io::Error::other)?;
    Ok((Session::new(stream, noise), key))
}

fn pair_builder<'a>(me: &'a Identity, psk: &'a Psk) -> io::Result<snow::Builder<'a>> {
    snow::Builder::new(NOISE_PAIR.parse().map_err(io::Error::other)?)
        .local_private_key(&me.private)
        .map_err(io::Error::other)?
        .prologue(&HELLO_PAIR)
        .map_err(io::Error::other)?
        .psk(3, psk)
        .map_err(io::Error::other)
}

fn remote_key(hs: &snow::HandshakeState) -> io::Result<Key> {
    hs.get_remote_static()
        .and_then(|k| k.try_into().ok())
        .ok_or_else(|| invalid("no key"))
}

/// The asking side's part of a pairing before anything is sent that proves
/// the code. Fails when the other side is not the machine of the key `hint`.
fn meet(
    stream: &mut TcpStream,
    deadline: Option<Instant>,
    me: &Identity,
    code: &str,
    hint: &str,
) -> io::Result<(snow::HandshakeState, Key)> {
    stream.set_nodelay(true)?;
    // One that says nothing leaves time for the machine's other addresses.
    let soon = || deadline.map(|d| d.min(Instant::now() + ANSWER_LIMIT));
    let mut nonce = [0u8; NONCE];
    nonce.copy_from_slice(&pairing::random()?[..NONCE]);
    let seed = pairing::random()?;
    let asking = pairing::ask_with(code, &nonce, &seed);
    let mut first = HELLO_PAIR.to_vec();
    first.extend_from_slice(&asking.nonce);
    first.extend_from_slice(&asking.point);
    let mut their: Point = [0; 32];
    let answer = soon();
    write_all(stream, &first, answer)?;
    read_all(stream, &mut their, answer)?;
    let psk = asking.finish(&their)?;
    let mut hs = pair_builder(me, &psk)?
        .build_initiator()
        .map_err(io::Error::other)?;
    let mut buf = vec![0u8; NOISE_MAX];
    let n = hs.write_message(&[], &mut buf).map_err(io::Error::other)?;
    let answer = soon();
    write_chunk(stream, &buf[..n], answer)?;
    let reply = read_chunk(stream, answer)?;
    hs.read_message(&reply, &mut buf)
        .map_err(io::Error::other)?;
    let key = remote_key(&hs)?;
    if key_hint(&key) != hint {
        return Err(invalid("another machine"));
    }
    Ok((hs, key))
}

/// Pairs over the connection `stream` with the machine that shows `code`:
/// its key, whose short form is `hint`. Fails when it holds another code or
/// none; the error is `NotConnected` when it gives no answer, as a machine
/// that shows no code, or is another machine: it is told nothing of the
/// code; `QuotaExceeded` when it holds the code and has the most machines
/// paired; `AlreadyExists` when it holds the code and has another machine
/// of this name paired. `name` is this machine's, sent encrypted.
pub(crate) fn pair_ask(
    mut stream: TcpStream,
    deadline: Option<Instant>,
    me: &Identity,
    name: &str,
    code: &str,
    hint: &str,
) -> io::Result<Key> {
    let (mut hs, key) = meet(&mut stream, deadline, me, code, hint)
        .map_err(|_| io::Error::from(io::ErrorKind::NotConnected))?;
    let mut buf = vec![0u8; NOISE_MAX];
    let n = hs
        .write_message(name.as_bytes(), &mut buf)
        .map_err(io::Error::other)?;
    write_chunk(&mut stream, &buf[..n], deadline)?;
    let mut noise = hs.into_transport_mode().map_err(io::Error::other)?;
    // Only a machine that got the same key from its code can send this.
    // It stores this machine before it sends it, so the wait has a limit
    // of its own and does not end with what is left of the handshake's.
    let wait = deadline.map(|_| Instant::now() + PAIRED_LIMIT);
    let last = read_chunk(&mut stream, wait)?;
    let n = noise
        .read_message(&last, &mut buf)
        .map_err(io::Error::other)?;
    match &buf[..n] {
        FULL => return Err(io::ErrorKind::QuotaExceeded.into()),
        HELD => return Err(io::ErrorKind::AlreadyExists.into()),
        _ => {}
    }
    if &buf[..n] != PAIRED {
        return Err(invalid("not the end of a pairing"));
    }
    Ok(key)
}

/// A pairing the other side has proven its code for; it waits for
/// [`Answered::confirm`].
pub(crate) struct Answered {
    stream: TcpStream,
    noise: snow::TransportState,
    deadline: Option<Instant>,
    pub key: Key,
    pub name: String,
}

/// Answers a pairing connection, after its hello. `take_code` gives the
/// code showing, for one of its attempts; without one (`PermissionDenied`)
/// nothing is answered. Any other error after the code was taken means the other
/// side did not hold it.
pub(crate) fn pair_answer(
    mut stream: TcpStream,
    deadline: Option<Instant>,
    me: &Identity,
    take_code: impl FnOnce() -> Option<Code>,
) -> io::Result<Answered> {
    let mut first = [0u8; NONCE + 32];
    read_all(&mut stream, &mut first, deadline)?;
    let mut nonce = [0u8; NONCE];
    nonce.copy_from_slice(&first[..NONCE]);
    let mut their: Point = [0; 32];
    their.copy_from_slice(&first[NONCE..]);
    let code = take_code().ok_or(io::ErrorKind::PermissionDenied)?;
    let seed = pairing::random()?;
    let (point, psk) = pairing::answer_with(&code, &nonce, &their, &seed)?;
    write_all(&mut stream, &point, deadline)?;
    let mut hs = pair_builder(me, &psk)?
        .build_responder()
        .map_err(io::Error::other)?;
    let mut buf = vec![0u8; NOISE_MAX];
    let msg = read_chunk(&mut stream, deadline)?;
    hs.read_message(&msg, &mut buf).map_err(io::Error::other)?;
    let n = hs.write_message(&[], &mut buf).map_err(io::Error::other)?;
    write_chunk(&mut stream, &buf[..n], deadline)?;
    let msg = read_chunk(&mut stream, deadline)?;
    // Fails unless the other side got the same key from its code.
    let n = hs.read_message(&msg, &mut buf).map_err(io::Error::other)?;
    let name = String::from_utf8(buf[..n].to_vec()).map_err(|_| invalid("a machine's name"))?;
    if !plain_name(&name) {
        return Err(invalid("a machine's name"));
    }
    let key = remote_key(&hs)?;
    let noise = hs.into_transport_mode().map_err(io::Error::other)?;
    Ok(Answered {
        stream,
        noise,
        deadline,
        key,
        name,
    })
}

impl Answered {
    /// Tells the other side that it is paired. The message has a time
    /// limit of its own, as the other side's wait for it has: storing the
    /// machine may have used up the handshake's.
    pub fn confirm(self) -> io::Result<()> {
        self.end(PAIRED)
    }

    /// Tells the other side that it is not paired, as the most are.
    pub fn refuse_full(self) -> io::Result<()> {
        self.end(FULL)
    }

    /// Tells the other side that it is not paired, as another machine of
    /// its name is.
    pub fn refuse_held(self) -> io::Result<()> {
        self.end(HELD)
    }

    fn end(mut self, word: &[u8]) -> io::Result<()> {
        let mut buf = vec![0u8; 64];
        let n = self
            .noise
            .write_message(word, &mut buf)
            .map_err(io::Error::other)?;
        let limit = self.deadline.map(|_| Instant::now() + PAIRED_LIMIT);
        write_chunk(&mut self.stream, &buf[..n], limit)
    }
}

impl Session {
    /// Reads and writes from now on end at `deadline`, however many
    /// pieces a message comes in.
    pub fn set_deadline(&mut self, deadline: Instant) {
        self.deadline = Some(deadline);
    }

    pub fn send<T: Serialize + Validate>(&mut self, msg: &T) -> io::Result<()> {
        let bytes = frame::encode(msg).map_err(io::Error::other)?;
        self.send_bytes(&bytes)
    }

    fn send_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut buf = vec![0u8; NOISE_MAX];
        for part in bytes.chunks(CHUNK) {
            let n = self
                .noise
                .write_message(part, &mut buf)
                .map_err(io::Error::other)?;
            write_chunk(&mut self.stream, &buf[..n], self.deadline)?;
        }
        self.stream.flush()
    }

    /// The next message. One larger than its type allows, or one that
    /// does not pass its checks, is an error; the connection is then over.
    pub fn recv<T: DeserializeOwned + Validate>(&mut self) -> io::Result<T> {
        let mut decoder = FrameDecoder::<T>::new();
        let mut buf = Zeroizing::new(vec![0u8; NOISE_MAX]);
        loop {
            let chunk = read_chunk(&mut self.stream, self.deadline)?;
            let n = self
                .noise
                .read_message(&chunk, &mut buf)
                .map_err(io::Error::other)?;
            decoder.push(&buf[..n]).map_err(io::Error::other)?;
            if let Some(m) = decoder.next_message().map_err(io::Error::other)? {
                if decoder.buffered() != 0 {
                    return Err(invalid("bytes after a message"));
                }
                return Ok(m);
            }
        }
    }
}
