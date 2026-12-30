//! The tray channel: one thread per connected tray app.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use channel::{Connection, Framed, Listener};
use core_protocol::ProtocolError;
use core_protocol::handshake::{Hello, HelloReply, Refusal, Role, check_hello};
use core_protocol::message::{
    FileAsk, FileReply, Query, Results, RowOpen, RowRange, ServiceReply, Source, TrayRequest,
};
use core_protocol::peer::{PeerInfo, PeerPolicy};

use crate::peers::Limits;
use crate::plugins::{Collect, Collected};
use crate::requests::{self, Ended, Prepared, Stop};
use crate::text_search::Looking;
use crate::{Shared, copies, drives, network, previews};

/// How long a new connection has to say hello.
const HELLO_WAIT: Duration = Duration::from_secs(5);

/// Pause between looks at a quiet connection.
const NAP: Duration = Duration::from_millis(10);

/// Tray connections served at once, at most. One user normally has one
/// tray app; a few users may share a machine.
const MAX_CONNECTIONS: usize = 32;

/// Messages read from one connection before they are answered, at most.
const MAX_WAITING: usize = 256;

/// Refused connections are logged at most this often, with a count.
const REFUSALS_LOGGED_EVERY: Duration = Duration::from_secs(60);

/// Counts refused connections and logs them now and then, so a flood of
/// them does not flood the log.
struct Refusals {
    count: u64,
    last_logged: Option<Instant>,
}

impl Refusals {
    fn note(&mut self, shared: &Shared, why: &str) {
        self.count += 1;
        if self
            .last_logged
            .is_none_or(|t| t.elapsed() >= REFUSALS_LOGGED_EVERY)
        {
            shared.log.warn(format!(
                "{} tray connection(s) refused, the last: {why}",
                self.count
            ));
            self.count = 0;
            self.last_logged = Some(Instant::now());
        }
    }
}

/// Accepts tray apps until the service stops, then waits for their
/// threads, so the channel is free again when the service has stopped.
/// A connection from another user than the service's own, or one past
/// [`MAX_CONNECTIONS`], is closed at once, before a thread is made for it.
pub(crate) fn listen(shared: Arc<Shared>, listener: Listener) {
    let mut served: Vec<thread::JoinHandle<()>> = Vec::new();
    let mut refusals = Refusals {
        count: 0,
        last_logged: None,
    };
    while !shared.stopping.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok(conn) => {
                if shared.stopping.load(Ordering::SeqCst) {
                    break;
                }
                served.retain(|t| !t.is_finished());
                if served.len() >= MAX_CONNECTIONS {
                    refusals.note(&shared, "too many connections");
                    continue;
                }
                if let Err(why) = user_allowed(&shared, &conn) {
                    refusals.note(&shared, &why);
                    continue;
                }
                let for_thread = shared.clone();
                match thread::Builder::new()
                    .name("tray-connection".into())
                    .spawn(move || serve(&for_thread, conn))
                {
                    Ok(t) => served.push(t),
                    Err(e) => shared.log.error(format!("tray connection not served: {e}")),
                }
            }
            Err(e) => {
                shared.log.error(format!("tray channel: {e}"));
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
    drop(listener);
    for t in served {
        let _ = t.join();
    }
}

/// Whether the other end is the user this service belongs to.
fn user_allowed(shared: &Shared, conn: &Connection) -> Result<PeerInfo, String> {
    let peer = conn.peer().map_err(|e| format!("not identified: {e}"))?;
    if peer.user != shared.user {
        return Err("another user".into());
    }
    Ok(peer)
}

/// Whether the other end is this service's user running the tray app; that
/// user's account when it is. The program is told by the process at the
/// other end, which its own user can change; the user is the boundary, the
/// program check keeps other programs of that user out by mistake, not by
/// force.
fn peer_allowed(shared: &Shared, conn: &Connection) -> Result<String, String> {
    let peer = user_allowed(shared, conn)?;
    PeerPolicy::new(peer.user.clone(), shared.tray_program.clone())
        .check(&peer)
        .map_err(|_| "not the tray app".to_owned())?;
    Ok(peer.user)
}

fn serve(shared: &Arc<Shared>, conn: Connection) {
    let mut hello_side: Framed<Hello> = Framed::new(conn);
    hello_side.set_write_limit(shared.timing.write_limit);
    hello_side.set_abort(shared.stopping.clone());
    let hello = match hello_side.wait(HELLO_WAIT) {
        Ok(h) => h,
        Err(_) => return,
    };
    let user = match check_hello(&hello, Role::Tray) {
        Err(r) => Err(r),
        Ok(()) => peer_allowed(shared, hello_side.connection()).map_err(|why| {
            shared.log.warn(format!("tray connection refused: {why}"));
            Refusal::PeerNotAllowed
        }),
    };
    let user = match user {
        Ok(u) => u,
        Err(r) => {
            if !matches!(r, Refusal::PeerNotAllowed) {
                shared
                    .log
                    .warn("tray connection refused: different version of CenterSearch");
            }
            let _ = hello_side.send(&HelloReply::Refused(r));
            return;
        }
    };
    if hello_side.send(&HelloReply::Accepted).is_err() {
        return;
    }
    let Ok(mut link) = hello_side.switch::<TrayRequest>() else {
        return;
    };
    // A service started before the sign-in reaches shares with the window's.
    #[cfg(windows)]
    {
        let lent = link.connection().sign_in().map_err(|e| e.to_string());
        let used = lent.and_then(|s| fs_network::use_sign_in(s).map_err(str::to_owned));
        if let Err(why) = used {
            shared.log.warn(format!(
                "the window's sign-in is not used for shares: {why}"
            ));
        }
    }
    let (tx, notices) = mpsc::channel();
    shared
        .notices
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(tx);
    for n in drives::forget_soon(shared) {
        if link.send(&ServiceReply::Notice(n)).is_err() {
            return;
        }
    }
    let _ = run(shared, &mut link, &notices, &user);
}

fn run(
    shared: &Arc<Shared>,
    link: &mut Framed<TrayRequest>,
    notices: &mpsc::Receiver<core_protocol::message::Notice>,
    user: &str,
) -> Result<(), ProtocolError> {
    let mut conn = Conn {
        last: None,
        plugins: None,
        plugin_text: None,
        peers: None,
        looking: Vec::new(),
        preview: None,
        copy: None,
        opening: Vec::new(),
        arrived: VecDeque::new(),
        excluded: HashMap::new(),
    };
    let r = talk(shared, link, notices, user, &mut conn);
    // However the connection ends, the plugins are told.
    if let Some(w) = conn.plugins.take() {
        w.cancel(shared);
    }
    drop(conn.preview.take());
    drop(std::mem::take(&mut conn.opening));
    if let Some((machine, copy)) = conn.copy.take()
        && !shared.stopping.load(Ordering::SeqCst)
    {
        copies::close(shared, &machine, copy);
    }
    for thread in conn.looking {
        let _ = thread.join();
    }
    r
}

/// What one tray connection keeps between requests.
struct Conn {
    last: Option<Prepared>,
    /// The search the plugins are still answering.
    plugins: Option<Waiting>,
    /// The text the plugins were last asked for on this connection. A
    /// search of the same text (a refresh, another order) does not ask
    /// them again: the window keeps their rows.
    plugin_text: Option<String>,
    /// The search the paired machines are still answering, and their
    /// answers.
    peers: Option<(u64, mpsc::Receiver<net_peer::Answered>)>,
    /// What the window waits for about the file in its preview pane.
    preview: Option<previews::Waiting>,
    /// The machine whose file is being copied, and the copy's number.
    copy: Option<(String, u64)>,
    /// The network folders being opened for this window.
    opening: Vec<network::Opening>,
    /// The threads that look files up by their text and that answer for the
    /// preview pane, ended ones too.
    looking: Vec<thread::JoinHandle<()>>,
    /// Requests that arrived while a search ran.
    arrived: VecDeque<TrayRequest>,
    /// The excluded folders of each source that the window knows of.
    excluded: requests::KnownExcluded,
}

impl Conn {
    /// Whether the files of this search are still looked up by their text.
    fn text_comes(&self, query: u64) -> bool {
        self.plugins
            .as_ref()
            .is_some_and(|w| w.query == query && w.found.is_some())
    }
}

/// Runs `work`, the search `query`, on a thread of its own while the
/// connection is read on. A newer search, a cancel, a closed connection or
/// the end of the service ends it early. What arrives is kept in `arrived`.
fn while_reading<T: Send>(
    stopping: &AtomicBool,
    link: &mut Framed<TrayRequest>,
    arrived: &mut VecDeque<TrayRequest>,
    query: u64,
    work: impl FnOnce(&Stop) -> T + Send,
) -> Result<T, ProtocolError> {
    let stop = Stop::new();
    let (tx, rx) = mpsc::channel();
    thread::scope(|s| {
        let stop = &stop;
        s.spawn(move || {
            let _ = tx.send(work(stop));
        });
        loop {
            match rx.recv_timeout(NAP) {
                Ok(done) => return Ok(done),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => panic!("a search failed"),
            }
            while arrived.len() < MAX_WAITING {
                let m = match link.poll() {
                    Ok(Some(m)) => m,
                    Ok(None) => break,
                    Err(e) => {
                        stop.tell();
                        return Err(e);
                    }
                };
                let over = match &m {
                    TrayRequest::Query(_) => true,
                    TrayRequest::Cancel { query: q } => *q == query,
                    _ => false,
                };
                if over {
                    stop.tell();
                }
                arrived.push_back(m);
            }
            if link.is_closed() || stopping.load(Ordering::SeqCst) {
                stop.tell();
            }
        }
    })
}

/// Rows `rows` of the search `p`: see [`while_reading`].
fn find(
    shared: &Shared,
    link: &mut Framed<TrayRequest>,
    arrived: &mut VecDeque<TrayRequest>,
    p: &Prepared,
    rows: RowRange,
) -> Result<Result<Results, Ended>, ProtocolError> {
    while_reading(&shared.stopping, link, arrived, p.id, |stop| {
        requests::results(shared, p, rows, stop)
    })
}

fn talk(
    shared: &Arc<Shared>,
    link: &mut Framed<TrayRequest>,
    notices: &mpsc::Receiver<core_protocol::message::Notice>,
    user: &str,
    conn: &mut Conn,
) -> Result<(), ProtocolError> {
    loop {
        if shared.stopping.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut waiting = Vec::from(std::mem::take(&mut conn.arrived));
        while waiting.len() < MAX_WAITING
            && let Some(m) = link.poll()?
        {
            waiting.push(m);
        }
        let mut busy = !waiting.is_empty();
        answer(shared, link, waiting, conn, user)?;
        busy |= pass_plugin_rows(shared, link, conn)?;
        busy |= pass_peer_rows(shared, link, conn)?;
        match conn.preview.as_ref().map(previews::Waiting::poll) {
            Some(Ok(Some(reply))) => {
                conn.preview = None;
                link.send(&reply)?;
                busy = true;
            }
            Some(Err(())) => conn.preview = None,
            Some(Ok(None)) | None => {}
        }
        for reply in network::Opening::poll(&mut conn.opening) {
            link.send(&reply)?;
            busy = true;
        }
        let mut told = false;
        while let Ok(n) = notices.try_recv() {
            link.send(&ServiceReply::Notice(n))?;
            told = true;
        }
        if link.is_closed() {
            return Ok(());
        }
        if !busy && !told {
            thread::sleep(NAP);
        }
    }
}

/// Asks the paired machines for the search `q` in place of the one before,
/// whose late answers are dropped as they arrive.
fn ask_peers(
    shared: &Shared,
    link: &mut Framed<TrayRequest>,
    conn: &mut Conn,
    q: &Query,
) -> Result<(), ProtocolError> {
    let limits = Limits::of(&shared.settings().settings);
    conn.peers = shared.peers.ask(q, limits.rows).map(|rx| (q.id, rx));
    if conn.peers.is_none() {
        link.send(&ServiceReply::AllDone { query: q.id })?;
    }
    Ok(())
}

/// Passes on the paired machines' answers: each answers once, or not at
/// all; `AllDone` once all have or are out of time. Whether anything was
/// sent.
fn pass_peer_rows(
    shared: &Shared,
    link: &mut Framed<TrayRequest>,
    conn: &mut Conn,
) -> Result<bool, ProtocolError> {
    let mut sent = false;
    while let Some((query, rx)) = &conn.peers {
        let query = *query;
        match rx.try_recv() {
            Ok(a) => {
                shared.peers.note_text(&a.machine, a.text);
                link.send(&ServiceReply::Results(requests::peer_results(query, a)))?;
            }
            Err(mpsc::TryRecvError::Empty) => break,
            Err(mpsc::TryRecvError::Disconnected) => {
                conn.peers = None;
                link.send(&ServiceReply::AllDone { query })?;
            }
        }
        sent = true;
    }
    Ok(sent)
}

/// A search still being answered: by the plugins, or by the text of files.
struct Waiting {
    query: u64,
    text: String,
    /// The plugins' part; `None` when no plugin answers searches.
    collect: Option<Collect>,
    /// The look-up by the text of files, and the rows asked for.
    found: Option<(Looking, RowRange)>,
}

impl Waiting {
    /// Tells the plugins the search is over.
    fn cancel(self, shared: &Shared) {
        if let Some(c) = self.collect {
            c.cancel(&shared.plugins);
        }
    }
}

/// Ends the plugins' part of a search: they are told, and the tray app
/// gets the search's `AllDone`.
fn close_plugins(
    shared: &Shared,
    link: &mut Framed<TrayRequest>,
    plugins: &mut Option<Waiting>,
) -> Result<(), ProtocolError> {
    if let Some(w) = plugins.take() {
        let query = w.query;
        w.cancel(shared);
        link.send(&ServiceReply::AllDone { query })?;
    }
    Ok(())
}

/// Passes on what the plugins sent and the files found by their text;
/// `AllDone` once all are in or out of time. Whether anything was sent.
fn pass_plugin_rows(
    shared: &Shared,
    link: &mut Framed<TrayRequest>,
    conn: &mut Conn,
) -> Result<bool, ProtocolError> {
    let Some(w) = conn.plugins.as_mut() else {
        return Ok(false);
    };
    let got = match w.collect.as_mut() {
        Some(c) => c.poll(&shared.plugins),
        None => Vec::new(),
    };
    let mut sent = !got.is_empty();
    if let Some((found, rows)) = w.found.as_ref().and_then(|(l, r)| Some((l.poll()?, *r))) {
        w.found = None;
        if let Some(p) = conn.last.as_mut().filter(|p| p.id == w.query) {
            p.text = found;
            match find(shared, link, &mut conn.arrived, p, rows)? {
                Ok(r) => link.send(&ServiceReply::Results(r))?,
                Err(Ended::TooLong) => link.send(&requests::too_long(p.id))?,
                Err(Ended::Told) => {}
            }
        }
        sent = true;
    }
    for c in got {
        match c {
            Collected::Rows {
                name,
                mut rows,
                first,
            } => {
                // A row may not open what lies in the plugins' own folders.
                for r in &mut rows {
                    if let RowOpen::Path(p) = &r.open
                        && shared.plugins.in_plugin_folders(p)
                    {
                        r.open = RowOpen::Nothing;
                    }
                }
                link.send(&ServiceReply::Results(requests::plugin_results(
                    w.query, name, rows, first,
                )))?;
            }
            Collected::Done { name } => link.send(&ServiceReply::SourceDone {
                query: w.query,
                source: Source::Plugin { name },
            })?,
        }
    }
    if w.collect.as_ref().is_none_or(Collect::is_over) && w.found.is_none() {
        let query = w.query;
        conn.plugins = None;
        link.send(&ServiceReply::AllDone { query })?;
        return Ok(true);
    }
    Ok(sent)
}

/// Gives the plugins the search `q`, or hands it the plugins' search of
/// the same text still running. Whether they answer it (its `AllDone`
/// then comes when they are done). Plugins get only a search's first rows,
/// not more rows as the window scrolls, and not a text they were last
/// asked for on this connection. The files found by their text (`found`)
/// are waited for with them.
fn ask_plugins(
    shared: &Shared,
    conn: &mut Conn,
    q: &Query,
    found: Option<(Looking, RowRange)>,
) -> bool {
    if q.rows.start != 0 {
        if found.is_none() {
            return false;
        }
        conn.plugins = Some(Waiting {
            query: q.id,
            text: q.text.clone(),
            collect: None,
            found,
        });
        return true;
    }
    if let Some(w) = conn.plugins.as_mut().filter(|w| w.text == q.text) {
        w.query = q.id;
        w.found = found;
        return true;
    }
    let collect = if conn.plugin_text.as_deref() == Some(q.text.as_str()) {
        None
    } else {
        conn.plugin_text = None;
        shared
            .plugins
            .search(&q.text)
            .map(|search| Collect { search })
    };
    if collect.is_none() && found.is_none() {
        return false;
    }
    if collect.is_some() {
        conn.plugin_text = Some(q.text.clone());
    }
    conn.plugins = Some(Waiting {
        query: q.id,
        text: q.text.clone(),
        collect,
        found,
    });
    true
}

/// Answers what arrived, in order. Of several searches waiting, only the
/// newest runs; the older ones are closed at once.
fn answer(
    shared: &Arc<Shared>,
    link: &mut Framed<TrayRequest>,
    waiting: Vec<TrayRequest>,
    conn: &mut Conn,
    user: &str,
) -> Result<(), ProtocolError> {
    let cancelled: HashSet<u64> = waiting
        .iter()
        .filter_map(|m| match m {
            TrayRequest::Cancel { query } => Some(*query),
            _ => None,
        })
        .collect();
    let newest = waiting
        .iter()
        .rposition(|m| matches!(m, TrayRequest::Query(_)));
    let newest_peers = waiting
        .iter()
        .rposition(|m| matches!(m, TrayRequest::AskPeers(_)));
    let newest_text = newest.and_then(|i| match &waiting[i] {
        TrayRequest::Query(q) if !cancelled.contains(&q.id) && q.rows.start == 0 => {
            Some(q.text.as_str())
        }
        _ => None,
    });
    // A newer search of the same text takes over the plugins' search
    // still running, rather than ending it.
    let carry_on = conn
        .plugins
        .as_ref()
        .is_some_and(|w| newest_text == Some(w.text.as_str()));
    if !carry_on
        && (conn
            .plugins
            .as_ref()
            .is_some_and(|w| cancelled.contains(&w.query))
            || newest.is_some())
    {
        close_plugins(shared, link, &mut conn.plugins)?;
    }
    for (i, m) in waiting.into_iter().enumerate() {
        match m {
            TrayRequest::Query(q) => {
                if cancelled.contains(&q.id) {
                    continue;
                }
                if Some(i) != newest {
                    link.send(&ServiceReply::AllDone { query: q.id })?;
                    continue;
                }
                match requests::prepare(shared, &q) {
                    Ok(p) => {
                        // Names are answered at once; the files found by
                        // their text join them in a second answer.
                        let found = p
                            .asked()
                            .and_then(|asked| Looking::start(shared, asked, &mut conn.looking))
                            .map(|looking| (looking, q.rows));
                        let mut r = match find(shared, link, &mut conn.arrived, &p, q.rows)? {
                            Ok(r) => r,
                            Err(why) => {
                                close_plugins(shared, link, &mut conn.plugins)?;
                                // The next search asks the plugins again,
                                // also one of the same text.
                                conn.plugin_text = None;
                                conn.last = None;
                                link.send(&match why {
                                    Ended::TooLong => requests::too_long(q.id),
                                    Ended::Told => ServiceReply::AllDone { query: q.id },
                                })?;
                                continue;
                            }
                        };
                        r.text_comes = found.is_some();
                        link.send(&ServiceReply::Results(r))?;
                        if !ask_plugins(shared, conn, &q, found) {
                            link.send(&ServiceReply::AllDone { query: q.id })?;
                        }
                        conn.last = Some(p);
                    }
                    Err(e) => {
                        close_plugins(shared, link, &mut conn.plugins)?;
                        link.send(&ServiceReply::QueryError {
                            query: q.id,
                            word: e.word,
                            message: e.message,
                        })?;
                        conn.last = None;
                    }
                }
            }
            TrayRequest::MoreRows { query, rows } => {
                if let Some(p) = conn.last.as_ref().filter(|p| p.id == query) {
                    match find(shared, link, &mut conn.arrived, p, rows)? {
                        Ok(mut r) => {
                            r.text_comes = conn.text_comes(query);
                            link.send(&ServiceReply::Results(r))?;
                        }
                        Err(Ended::TooLong) => link.send(&requests::too_long(query))?,
                        Err(Ended::Told) => {}
                    }
                }
                // While the plugins answer this search, its AllDone comes
                // when they are done.
                if conn.plugins.as_ref().is_none_or(|w| w.query != query) {
                    link.send(&ServiceReply::AllDone { query })?;
                }
            }
            TrayRequest::Cancel { query } => {
                if conn.peers.as_ref().is_some_and(|(q, _)| *q == query) {
                    conn.peers = None;
                    link.send(&ServiceReply::AllDone { query })?;
                }
            }
            TrayRequest::AskPeers(q) => {
                if Some(i) == newest_peers && !cancelled.contains(&q.id) {
                    ask_peers(shared, link, conn, &q)?;
                } else {
                    link.send(&ServiceReply::AllDone { query: q.id })?;
                }
            }
            TrayRequest::StopPreview { id } => {
                conn.preview = conn.preview.take().filter(|p| !p.is(id));
            }
            TrayRequest::File {
                id,
                machine,
                copy,
                ask,
            } => {
                let of = (machine, copy);
                let closes = matches!(ask, FileAsk::Close);
                let reply = while_reading(&shared.stopping, link, &mut conn.arrived, id, |stop| {
                    copies::ask(shared, &of.0, copy, ask, stop)
                });
                // Known before the reply is sent: the connection may be
                // gone by then.
                let over = closes || matches!(reply, Ok(FileReply::Refused(_)));
                conn.copy = (!over).then_some(of);
                link.send(&ServiceReply::File { id, reply: reply? })?;
            }
            asked @ (TrayRequest::PreviewText { .. }
            | TrayRequest::PreviewPage { .. }
            | TrayRequest::PreviewFrom { .. }
            | TrayRequest::ReadText { .. }) => {
                // The former one ends first.
                conn.preview = None;
                conn.preview = previews::Waiting::start(shared, asked, &mut conn.looking);
            }
            asked @ (TrayRequest::AddNetworkFolder { .. }
            | TrayRequest::SignInToNetworkFolder { .. }) => {
                let opening = network::Opening::start(shared, asked, user, &mut conn.looking);
                conn.opening.push(opening);
            }
            other => {
                if let Some(reply) = requests::command(shared, &other, &mut conn.excluded) {
                    link.send(&reply)?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Works until it is told to end; gives up after ten seconds.
    fn until_told(stop: &Stop) -> bool {
        let since = Instant::now();
        while !stop.is_due() {
            if since.elapsed() > Duration::from_secs(10) {
                return false;
            }
            thread::sleep(Duration::from_millis(1));
        }
        true
    }

    #[test]
    fn a_running_search_ends_when_it_is_cancelled_or_the_window_is_gone() {
        let name = if cfg!(windows) {
            format!(r"\\.\pipe\centersearch-test-search-{}", std::process::id())
        } else {
            let file = format!("centersearch-test-search-{}", std::process::id());
            std::env::temp_dir().join(file).display().to_string()
        };
        let listener = Listener::bind(&name, channel::Callers::OwnAccount).unwrap();
        let window = thread::spawn(move || channel::connect(&name).unwrap());
        let mut link: Framed<TrayRequest> = Framed::new(listener.accept().unwrap());
        let mut window: Framed<ServiceReply> = Framed::new(window.join().unwrap());
        let running = AtomicBool::new(false);
        let mut arrived = VecDeque::new();

        // Another search's cancel is only kept.
        window.send(&TrayRequest::Cancel { query: 6 }).unwrap();
        window.send(&TrayRequest::Cancel { query: 7 }).unwrap();
        let ended = while_reading(&running, &mut link, &mut arrived, 7, until_told);
        assert!(ended.unwrap());
        assert_eq!(arrived.len(), 2);

        // One that is done at once reads nothing.
        window.send(&TrayRequest::Cancel { query: 8 }).unwrap();
        let done = while_reading(&running, &mut link, &mut arrived, 8, |_| 5);
        assert_eq!((done.unwrap(), arrived.len()), (5, 2));

        drop(window);
        let ended = while_reading(&running, &mut link, &mut arrived, 9, until_told);
        assert!(ended.unwrap());
    }
}
