//! Asking one paired machine, over the connection kept to it.

use std::io;
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use core_protocol::message::{PeerReply, PeerRequest};

use crate::Answered;
use crate::identity::Key;
use crate::node::{Inner, lock};
use crate::wire::{self, Session};

/// The machine's answer to `req`, or `None` when it gives none within
/// `limit`. The kept connection is used when there is one; when it has
/// gone stale (the other side closes a silent connection), a new one is
/// made once. A connection that answered is kept.
pub(crate) fn one(
    inner: &Inner,
    name: &str,
    key: &Key,
    addrs: &[SocketAddr],
    req: &PeerRequest,
    limit: Duration,
) -> Option<Answered> {
    match reply(inner, name, key, addrs, req, limit)? {
        PeerReply::Rows {
            total,
            rows,
            text,
            files,
            ..
        } => Some(Answered {
            machine: name.to_owned(),
            total,
            rows,
            text,
            files,
        }),
        _ => None,
    }
}

/// The machine's reply to `req`, as [`one`] gets it. Whether it came tells
/// the state of the machine.
pub(crate) fn reply(
    inner: &Inner,
    name: &str,
    key: &Key,
    addrs: &[SocketAddr],
    req: &PeerRequest,
    limit: Duration,
) -> Option<PeerReply> {
    let reply = exchanged(inner, name, key, addrs, req, limit);
    inner.heard(key, reply.is_some());
    reply
}

fn exchanged(
    inner: &Inner,
    name: &str,
    key: &Key,
    addrs: &[SocketAddr],
    req: &PeerRequest,
    limit: Duration,
) -> Option<PeerReply> {
    let deadline = Instant::now() + limit;
    // A copy does not take the connection of the searches.
    let place = match req {
        PeerRequest::File { .. } => &inner.kept_for_copies,
        _ => &inner.kept,
    };
    let mut kept = lock(place).remove(name);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let was_kept = kept.is_some();
        let session = match kept.take() {
            Some(s) => Ok(s),
            None => wire::connect(addrs, left, &inner.identity, key),
        };
        let answered = session.and_then(|mut s| {
            let reply = exchange(&mut s, req, deadline)?;
            Ok((s, reply))
        });
        match answered {
            Ok((s, reply)) => {
                // Kept only while the machine is still paired under this
                // name and key and the node runs.
                let still = lock(&inner.store)
                    .by_key(key)
                    .is_some_and(|p| p.name == name);
                if still && !inner.stopping.load(Ordering::SeqCst) {
                    lock(place).insert(name.to_owned(), s);
                }
                return Some(reply);
            }
            Err(_) if was_kept => {}
            Err(_) => {
                inner.failed.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        }
    }
}

/// Sends the request and waits for its answer, until `deadline`.
fn exchange(s: &mut Session, req: &PeerRequest, deadline: Instant) -> io::Result<PeerReply> {
    s.set_deadline(deadline);
    s.send(req)?;
    let reply: PeerReply = s.recv()?;
    let fits = match (req, &reply) {
        (PeerRequest::Search { id: asked, .. }, PeerReply::Rows { id: got, .. })
        | (PeerRequest::TextKey { id: asked, .. }, PeerReply::TextKey { id: got, .. })
        | (PeerRequest::Preview { id: asked, .. }, PeerReply::Preview { id: got, .. })
        | (PeerRequest::PreviewPage { id: asked, .. }, PeerReply::Marks { id: got, .. })
        | (PeerRequest::ReadText { id: asked, .. }, PeerReply::Text { id: got, .. })
        | (PeerRequest::File { id: asked, .. }, PeerReply::File { id: got, .. })
        | (PeerRequest::StopPreview { id: asked }, PeerReply::Stopped { id: got }) => asked == got,
        _ => false,
    };
    if !fits {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "an answer to another request",
        ));
    }
    Ok(reply)
}
