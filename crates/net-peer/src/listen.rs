//! Taking connections from other machines and answering them.

use std::cell::Cell;
use std::io;
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use core_protocol::message::{
    MAX_PEER_REPLY_FRAME, MAX_PEER_ROWS, PeerReply, PeerRequest, RowOpen,
};

use crate::node::{Caller, Inner, lock};
use crate::{Key, MAX_CONNECTIONS, PairOutcome, local, wire};

/// The hello and the handshake together take at most this long, however
/// slowly their bytes arrive.
pub(crate) const HANDSHAKE_LIMIT: Duration = Duration::from_secs(5);

/// Connections from one address that have not yet proven a paired key,
/// at most: one address cannot take every place.
pub(crate) const MAX_UNPROVEN_PER_ADDRESS: usize = 4;

/// Those of all addresses. They have places of their own: silent ones take
/// none of the [`MAX_CONNECTIONS`] from a paired machine.
const MAX_UNPROVEN: usize = MAX_CONNECTIONS;

/// A connection being served.
pub(crate) struct Conn {
    ip: IpAddr,
    /// The paired machine at the other end, once a request came that only
    /// the holder of its key can have made. The handshake does not tell: its
    /// first message can be sent again by whoever saw it.
    proven: Option<Key>,
    /// The stream once more, to end the connection when the node stops.
    stream: TcpStream,
}

/// Takes the connection out of the list when its thread ends, however it
/// ends.
struct Gone<'a>(&'a Inner, u64);

impl Drop for Gone<'_> {
    fn drop(&mut self) {
        lock(&self.0.conns).remove(&self.1);
    }
}

/// Accepts connections until the node stops. A connection from outside
/// the local network, one past [`MAX_UNPROVEN`] or one past
/// [`MAX_UNPROVEN_PER_ADDRESS`] is closed before a byte of it is read.
pub(crate) fn run(inner: &Arc<Inner>, listener: &TcpListener) {
    let mut next_id = 0u64;
    while !inner.stopping.load(Ordering::SeqCst) {
        let (stream, addr) = match listener.accept() {
            Ok(taken) => taken,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
                continue;
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let ip = addr.ip();
        let full = {
            let conns = lock(&inner.conns);
            let unproven = || conns.values().filter(|c| c.proven.is_none());
            unproven().count() >= MAX_UNPROVEN
                || unproven().filter(|c| c.ip == ip).count() >= MAX_UNPROVEN_PER_ADDRESS
        };
        if full || !local::is_local(ip) {
            inner.refused.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let Ok(again) = stream.try_clone() else {
            inner.failed.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        next_id += 1;
        let id = next_id;
        let conn = Conn {
            ip,
            proven: None,
            stream: again,
        };
        lock(&inner.conns).insert(id, conn);
        let for_thread = inner.clone();
        let spawned = thread::Builder::new()
            .name("peer-connection".into())
            .spawn(move || {
                let _gone = Gone(&for_thread, id);
                serve(&for_thread, id, stream);
            });
        if spawned.is_err() {
            lock(&inner.conns).remove(&id);
            inner.failed.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Ends every connection being served and waits a moment for their
/// threads. Called once the node is stopping.
pub(crate) fn close_all(inner: &Inner) {
    for c in lock(&inner.conns).values() {
        let _ = c.stream.shutdown(Shutdown::Both);
    }
    let start = Instant::now();
    while !lock(&inner.conns).is_empty() && start.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(10));
    }
}

/// Gives connection `id` to the paired machine with `key`, unless its place
/// is kept for another one.
fn take_place(inner: &Inner, id: u64, key: Key) -> bool {
    let paired: Vec<Key> = lock(&inner.store).peers().iter().map(|p| p.key).collect();
    let mut conns = lock(&inner.conns);
    let served: Vec<Key> = conns.values().filter_map(|c| c.proven).collect();
    let room = has_room(&served, &key, &paired);
    if room && let Some(c) = conns.get_mut(&id) {
        c.proven = Some(key);
    }
    room
}

/// Whether the machine with `key` may have another of the
/// [`MAX_CONNECTIONS`]. `served` holds the machine of each that is in use.
/// One is kept for every other paired machine that has none.
fn has_room(served: &[Key], key: &Key, paired: &[Key]) -> bool {
    if !served.contains(key) {
        return true;
    }
    let without = paired.iter().filter(|k| !served.contains(k));
    served.len() + without.count() < MAX_CONNECTIONS
}

/// One connection: the handshake, then a request and its answer at a
/// time, until the other side closes, stays silent for the idle time or
/// is no longer paired, or the node stops.
fn serve(inner: &Inner, id: u64, stream: TcpStream) {
    let paired = |key: &crate::Key| lock(&inner.store).by_key(key).is_some();
    let deadline = Some(Instant::now() + inner.idle.min(HANDSHAKE_LIMIT));
    let mut stream = stream;
    let kind = stream
        .set_nonblocking(false)
        .and_then(|()| stream.set_nodelay(true))
        .and_then(|()| wire::hello(&mut stream, deadline));
    let taken = match kind {
        Ok(wire::Kind::Pair) => return pair(inner, stream, deadline),
        Ok(wire::Kind::Search) => wire::accept_search(stream, deadline, &inner.identity, paired),
        Err(e) => Err(e),
    };
    let (mut session, key) = match taken {
        Ok(t) => t,
        Err(e) => {
            let count = if e.kind() == io::ErrorKind::PermissionDenied {
                &inner.refused
            } else {
                &inner.failed
            };
            count.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };
    let mut proven = false;
    loop {
        // A request arrives whole within the idle time, or not at all; the
        // first one at once.
        let limit = if proven {
            inner.idle
        } else {
            inner.idle.min(HANDSHAKE_LIMIT)
        };
        session.set_deadline(Instant::now() + limit);
        let req = match session.recv::<PeerRequest>() {
            Ok(req) => req,
            Err(e) => {
                // One that leaves after the handshake only checked whether
                // it is paired here.
                if !proven && e.kind() != io::ErrorKind::UnexpectedEof {
                    inner.failed.fetch_add(1, Ordering::Relaxed);
                }
                return;
            }
        };
        if !proven {
            proven = true;
            if !take_place(inner, id, key) {
                inner.refused.fetch_add(1, Ordering::Relaxed);
                return;
            }
            inner.taken.fetch_add(1, Ordering::Relaxed);
        }
        if inner.stopping.load(Ordering::SeqCst) {
            return;
        }
        // Unpaired since the connection was taken: no answer.
        let name = lock(&inner.store).by_key(&key).map(|p| p.name.clone());
        let Some(name) = name else {
            inner.refused.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let caller = Caller {
            name,
            key,
            store: &inner.store,
        };
        let Some(reply) = (inner.answer)(&caller, &req) else {
            return;
        };
        // Unpaired while it was answered: it is not sent.
        if !caller.is_paired() {
            inner.refused.fetch_add(1, Ordering::Relaxed);
            return;
        }
        session.set_deadline(Instant::now() + inner.idle);
        if session.send(&as_sent(&req, reply)).is_err() {
            inner.failed.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }
}

/// A pairing connection: answered only while a code shows, and one of the
/// attempts that code takes. The machine that proves the code is stored
/// and told so, which ends the code; one that does not leaves "did not
/// match" behind.
fn pair(inner: &Inner, stream: TcpStream, deadline: Option<Instant>) {
    // The number of the code this connection took, once it took one.
    let tried = Cell::new(None);
    let take_code = || {
        let (code, number) = inner.take_code()?;
        tried.set(Some(number));
        Some(code)
    };
    // The code was right and the machine is not paired all the same.
    let mut refused = None;
    // This connection is the one its code is paired with.
    let claimed = Cell::new(false);
    let done = wire::pair_answer(stream, deadline, &inner.identity, take_code).and_then(|a| {
        if a.key == inner.identity.public {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "this machine"));
        }
        let mut store = lock(&inner.store);
        if store.by_name(&a.name).is_some_and(|p| p.key != a.key) {
            drop(store);
            refused = Some(PairOutcome::NameTaken(a.name.clone()));
            let _ = a.refuse_held();
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the name"));
        }
        if inner.is_full(&store, |key| *key == a.key) {
            drop(store);
            refused = Some(PairOutcome::Full(a.name.clone()));
            let _ = a.refuse_full();
            return Err(io::ErrorKind::QuotaExceeded.into());
        }
        // The node is stopping, or another attempt on the same code was
        // paired first: nothing is stored.
        let stopping = inner.stopping.load(Ordering::SeqCst);
        if stopping || !tried.get().is_some_and(|n| lock(&inner.offer).claim(n)) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "the code"));
        }
        claimed.set(true);
        store.add(&a.name, &a.key)?;
        drop(store);
        inner.paired_anew(&a.name, &a.key);
        let name = a.name.clone();
        // Paired here from now on, whether or not this arrives.
        let _ = a.confirm();
        Ok(name)
    });
    let outcome = match done {
        Ok(name) => Some(PairOutcome::Paired(name)),
        Err(e) => {
            let count = if e.kind() == io::ErrorKind::PermissionDenied {
                &inner.refused
            } else {
                &inner.failed
            };
            count.fetch_add(1, Ordering::Relaxed);
            Some(refused.unwrap_or(PairOutcome::NoMatch))
        }
    };
    if let (Some(number), Some(outcome)) = (tried.get(), outcome) {
        lock(&inner.offer).end(number, outcome, claimed.get());
    }
}

/// Bytes one row takes beside its texts, at most.
const ROW_BYTES: usize = 512;

/// An answer as it leaves this machine: the rows asked for at most, as
/// many as one answer holds, none of which opens anything.
fn as_sent(req: &PeerRequest, reply: PeerReply) -> PeerReply {
    let PeerReply::Rows {
        id,
        total,
        mut rows,
        text,
        files,
    } = reply
    else {
        return reply;
    };
    let asked = match req {
        PeerRequest::Search { rows, .. } => (*rows).min(MAX_PEER_ROWS),
        _ => 0,
    };
    rows.truncate(asked as usize);
    let mut bytes = ROW_BYTES;
    let held = rows.iter().take_while(|r| {
        let line = r.line.as_ref().map_or(0, |l| l.text.len());
        bytes += ROW_BYTES + r.name.len() + r.folder.len() + line;
        bytes <= MAX_PEER_REPLY_FRAME
    });
    rows.truncate(held.count());
    for r in &mut rows {
        r.open = RowOpen::Nothing;
    }
    PeerReply::Rows {
        id,
        total: total.max(rows.len() as u64),
        rows,
        text,
        files,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_takes_every_connection_but_one_for_each_other_paired_one() {
        let (a, b, c) = ([1; 32], [2; 32], [3; 32]);
        let paired = [a, b, c];
        let free = |served: &[Key], key| has_room(served, &key, &paired);
        // Two others without a connection: two are kept for them.
        assert!(free(&[a; MAX_CONNECTIONS - 3], a));
        assert!(!free(&[a; MAX_CONNECTIONS - 2], a));
        // One of them has its own by now.
        let mut served = vec![a; MAX_CONNECTIONS - 3];
        served.push(b);
        assert!(free(&served, a));
        served.push(a);
        assert!(!free(&served, a));
        // The first one of a machine is the one kept for it.
        assert!(free(&served, c));
        // Alone, it takes all.
        assert!(has_room(&[a; MAX_CONNECTIONS - 1], &a, &[a]));
        assert!(!has_room(&[a; MAX_CONNECTIONS], &a, &[a]));
    }
}
