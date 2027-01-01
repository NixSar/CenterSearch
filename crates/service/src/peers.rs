//! Paired machines: the service's side of net-peer. Off until Settings >
//! Network turns it on; while off nothing listens, nothing is announced
//! and nothing is asked. Logs hold counts only: no machine names, no
//! addresses, no search text.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr};
use std::ops::RangeInclusive;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use core_protocol::message::{
    Filter, LastPairing, MAX_LABEL, MAX_MACHINES, MachineStatus, PEER_ROWS, PEER_ROWS_DEFAULT,
    PEERS_MOST, PEERS_MOST_DEFAULT, PeerReply, PeerRequest, PeersStatus, Query, RowOpen, RowRange,
};
use net_peer::{Answer, Answered, Caller, Key, Node, PairError, PairJob, PairOutcome};

use crate::settings::Settings;
use crate::{Shared, requests, sys};

/// How the service's node listens and whether it announces itself.
#[derive(Debug, Clone)]
pub struct PeerConfig {
    /// The address listened on: every address of the machine in a release.
    pub bind: IpAddr,
    /// The port listened on; `None`: the settings' (`peer_port`), or the first
    /// free one from [`net_peer::DEFAULT_PORT`] on.
    pub port: Option<u16>,
    /// Announce this machine on the network and look for others.
    pub announce: bool,
    /// The name shown on other machines; `None`: the host name and the
    /// account's.
    pub name: Option<String>,
}

impl Default for PeerConfig {
    /// A release's.
    fn default() -> Self {
        Self {
            bind: Ipv4Addr::UNSPECIFIED.into(),
            port: None,
            announce: true,
            name: None,
        }
    }
}

/// Ports looked at for a free one: each account of a computer needs its own.
const PORTS: u16 = 100;

pub(crate) const OFF: &str =
    "Sharing is turned off. Turn it on in Settings > Network on this computer.";
pub(crate) const NOT_PAIRED: &str = "That computer is not paired. Pair it in Settings > Network.";
pub(crate) const NOT_THERE: &str = "That computer is not on the network. CenterSearch must be \
     running there, with sharing turned on.";
pub(crate) const NO_ANSWER: &str = "That computer did not answer. Try again.";
const FULL: &str = "Pairing limit reached. Raise it or unpair a computer.";
const THEY_ARE_FULL: &str =
    "Pairing limit reached on the other computer. Raise it or unpair a computer there.";
const THEY_HAVE_ONE: &str =
    "The other computer still has this one paired. Unpair it there, then pair again.";
const NOT_TAKEN: &str = "The other computer did not accept this password or key file. Use the one set up there. After a wrong one, wait up to a minute before the next try.";
/// A machine whose password or key file did not open waits this long
/// before its next one is looked at, and twice as long after each further
/// one that did not open, up to [`WRONG_WAIT_MAX`].
const WRONG_WAIT: Duration = Duration::from_secs(1);
const WRONG_WAIT_MAX: Duration = Duration::from_secs(64);

/// How long a machine, or this computer, waits after `wrong` in a row did
/// not open.
pub(crate) fn wrong_wait(wrong: u32) -> Duration {
    (WRONG_WAIT * 2u32.pow(wrong.saturating_sub(1).min(6))).min(WRONG_WAIT_MAX)
}
/// How long a machine has to check a password or key file.
const KEY_LIMIT: Duration = Duration::from_secs(30);

/// A paired machine's search, answered from this machine's index: the
/// first rows and the count, online sources only, no row that opens
/// anything. A search term that cannot be read gets no answer.
///
/// Files found by their text are among the rows only for a machine that
/// gave this computer's password or key file ([`PeerRequest::TextKey`]);
/// any other gets what matches by name and nothing of the text.
fn answer(shared: &Shared, caller: &Caller, req: &PeerRequest) -> Option<PeerReply> {
    let (id, wanted, text, filters, shortcuts, sort) = match req {
        PeerRequest::Search {
            id,
            rows,
            text,
            filters,
            shortcuts,
            sort,
        } => (id, *rows, text, filters, shortcuts, sort),
        PeerRequest::TextKey {
            id,
            password,
            key_file,
        } => {
            let hash = key_file
                .as_ref()
                .and_then(|h| <&[u8; 64]>::try_from(h.0.as_slice()).ok());
            let opens = shared
                .peers
                .take_text_key(shared, caller, &password.0, hash);
            return Some(PeerReply::TextKey { id: *id, opens });
        }
        PeerRequest::Preview { .. }
        | PeerRequest::PreviewPage { .. }
        | PeerRequest::ReadText { .. }
        | PeerRequest::StopPreview { .. } => {
            return crate::previews::answer_peer(shared, caller, req);
        }
        PeerRequest::File { id, copy, ask } => {
            let reply = crate::copies::answer(shared, caller, *copy, ask);
            return Some(PeerReply::File { id: *id, reply });
        }
    };
    let with_text = shared.peers.gives_text(&caller.key);
    let q = Query {
        id: *id,
        text: text.clone(),
        filters: filters.clone(),
        shortcuts: shortcuts.clone(),
        sort: *sort,
        rows: RowRange {
            start: 0,
            end: wanted,
        },
        include_offline: false,
    };
    let mut prepared = requests::prepare(shared, &q).ok()?;
    if with_text && let Some(asked) = prepared.asked() {
        prepared.text = crate::text_search::find_for_peer(shared, asked);
    }
    let found = requests::results(shared, &prepared, q.rows, &requests::Stop::new()).ok()?;
    let mut rows = found.rows;
    for r in &mut rows {
        r.open = RowOpen::Nothing;
    }
    Some(PeerReply::Rows {
        id: *id,
        total: found.total,
        text: with_text,
        files: caller.may_copy(),
        rows,
    })
}

/// Settings > Network > "Share search with paired computers". Turned
/// on, the node must start before the setting is kept.
pub(crate) fn set_on(shared: &Shared, on: bool) -> Result<(), String> {
    {
        let s = shared.settings();
        if !s.is_writable() {
            return Err(s.not_writable());
        }
    }
    if on {
        shared.peers.start(shared).map_err(|e| {
            shared
                .log
                .error(format!("paired machines not started: {e}"));
            format!("Sharing could not be started: {e}.")
        })?;
    } else {
        shared.peers.stop(shared);
    }
    let saved = shared.settings().change(|s| s.peers_on = on);
    // Not saved: nothing listens while the setting says off.
    if saved.is_err() && on {
        shared.peers.stop(shared);
    }
    saved.map_err(|e| format!("The setting could not be saved: {e}. Check the free space on its drive, then try again."))
}

/// The two limits of Settings > Network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Limits {
    /// Paired machines, at most.
    pub most: u32,
    /// Rows asked of each.
    pub rows: u32,
}

impl Limits {
    /// The settings', each within its range whatever the file says.
    pub fn of(s: &Settings) -> Self {
        let within = |v: Option<u32>, range: RangeInclusive<u32>, default| {
            v.unwrap_or(default).clamp(*range.start(), *range.end())
        };
        Self {
            most: within(s.peers_max, PEERS_MOST, PEERS_MOST_DEFAULT),
            rows: within(s.peer_rows, PEER_ROWS, PEER_ROWS_DEFAULT),
        }
    }
}

/// Settings > Network > "Maximum paired computers" and "Maximum results per
/// computer". Machines paired already stay.
pub(crate) fn set_limits(shared: &Shared, limits: Limits) -> Result<(), String> {
    let saved = {
        let mut s = shared.settings();
        if !s.is_writable() {
            return Err(s.not_writable());
        }
        s.change(|s| {
            s.peers_max = Some(limits.most);
            s.peer_rows = Some(limits.rows);
        })
    };
    saved.map_err(|e| format!("The setting could not be saved: {e}. Check the free space on its drive, then try again."))?;
    shared.peers.with_node(|n| n.set_most(limits.most));
    Ok(())
}

/// Carries out a change on the running node; `Ok(false)` from it means
/// the machine is not paired.
fn change(shared: &Shared, f: impl FnOnce(&Node) -> std::io::Result<bool>) -> Result<(), String> {
    match shared.peers.with_node(f) {
        None => Err(OFF.into()),
        Some(Ok(true)) => Ok(()),
        Some(Ok(false)) => Err(NOT_PAIRED.into()),
        Some(Err(e)) => Err(format!(
            "The paired computers could not be saved: {e}. Check the free space on its drive, then try again."
        )),
    }
}

pub(crate) fn unpair(shared: &Shared, machine: &str) -> Result<(), String> {
    let key = shared.peers.with_node(|n| n.key_of(machine)).flatten();
    let done = change(shared, |n| n.unpair(machine));
    // After it is unpaired: what it gives from then on does not count.
    if done.is_ok()
        && let Some(key) = key
    {
        shared.peers.forget_machine(machine, &key);
        shared.previews.end_for(machine);
        shared.copies.end_for(&key);
    }
    done
}

/// Settings > Network > "Unlock text search…": sends a paired machine the
/// password, the key file or both that protect what its plugins keep.
/// The key file goes as its hash.
pub(crate) fn send_text_key(
    shared: &Shared,
    machine: &str,
    password: &str,
    key_file: &str,
) -> Result<(), String> {
    let key_file = if key_file.is_empty() {
        None
    } else {
        let bytes = crate::images::read_key_file(key_file)?;
        let hash = media_db::crypt::key_file_hash(&bytes).map_err(|e| e.to_string())?;
        Some(core_protocol::message::KeyFileHash(hash.to_vec()))
    };
    let req = PeerRequest::TextKey {
        id: 0,
        password: core_protocol::images::Password(password.to_owned()),
        key_file,
    };
    let job = match shared.peers.with_node(|n| n.ask_job(machine, &req)) {
        None => return Err(OFF.into()),
        Some(None) => return Err(NOT_THERE.into()),
        Some(Some(job)) => job,
    };
    match job.run(KEY_LIMIT) {
        Some(PeerReply::TextKey { opens: true, .. }) => {
            shared.peers.note_text(machine, true);
            Ok(())
        }
        Some(PeerReply::TextKey { opens: false, .. }) => {
            shared.peers.note_text(machine, false);
            Err(NOT_TAKEN.into())
        }
        _ => Err(NO_ANSWER.into()),
    }
}

pub(crate) fn set_machine_on(shared: &Shared, machine: &str, on: bool) -> Result<(), String> {
    change(shared, |n| n.set_on(machine, on))
}

/// "Allow opening and copying files". Turned off, what the machine copies
/// ends.
pub(crate) fn set_machine_files(shared: &Shared, machine: &str, on: bool) -> Result<(), String> {
    change(shared, |n| n.set_files(machine, on))?;
    if !on && let Some(key) = shared.peers.with_node(|n| n.key_of(machine)).flatten() {
        shared.copies.end_for(&key);
    }
    Ok(())
}

/// "Show pairing code": a new code shows on this machine.
pub(crate) fn show_code(shared: &Shared) -> Result<(), String> {
    let shown = shared
        .peers
        .with_node(|n| (!n.is_full()).then(|| n.show_code()));
    match shown {
        None => Err(OFF.into()),
        Some(None) => Err(FULL.into()),
        Some(Some(Ok(_))) => Ok(()),
        Some(Some(Err(e))) => Err(format!("A pairing code could not be made: {e}. Try again.")),
    }
}

/// "Pair…": pairs with the machine that shows `code`. The part that
/// takes time runs without the node's lock, so searches go on.
pub(crate) fn pair_with(shared: &Shared, machine: &str, code: &str) -> Result<(), String> {
    let Some(job) = shared.peers.with_node(|n| n.pair_job(machine, code)) else {
        return Err(OFF.into());
    };
    job.and_then(PairJob::run).map_err(|e| match e {
        PairError::BadCode => {
            "A pairing code is 8 digits. Type the code that the other computer shows.".into()
        }
        PairError::NotSeen => NOT_THERE.into(),
        PairError::Unreachable => {
            "That computer could not be reached. Its firewall must let CenterSearch through.".into()
        }
        PairError::NoMatch => {
            "The code did not match. Type the code that the other computer shows now.".into()
        }
        PairError::NameTaken => {
            "A computer with this name is already paired. Unpair it, then pair again.".into()
        }
        PairError::Full => FULL.into(),
        PairError::TheyAreFull => THEY_ARE_FULL.into(),
        PairError::TheyHaveOne => THEY_HAVE_ONE.into(),
        PairError::NotSaved(e) => format!("The paired computers could not be saved: {e}. Check the free space on its drive, then try again."),
    })
}

/// The name other machines show: two accounts of one computer are told
/// apart.
fn shown_name(host: &str, account: &str) -> String {
    let plain = |text: &str| -> String { text.chars().filter(|c| !c.is_control()).collect() };
    // Windows puts the computer or domain before it.
    let account = plain(account.rsplit('\\').next().unwrap_or_default());
    let mut name = plain(host);
    if name.is_empty() {
        name = "CenterSearch".to_owned();
    }
    if !account.is_empty() {
        name = format!("{name} ({account})");
    }
    name.truncate(name.floor_char_boundary(MAX_LABEL));
    name
}

/// Starts on the first port from `from` on that no other program has.
fn first_free<T>(from: u16, start: impl Fn(u16) -> std::io::Result<T>) -> std::io::Result<T> {
    let mut port = from;
    loop {
        match start(port) {
            // Windows keeps some ports from every program.
            Err(e) if is_taken(&e) && port < from + PORTS => port += 1,
            done => return done,
        }
    }
}

/// Whether another program, or Windows itself, has the port.
fn is_taken(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::AddrInUse | ErrorKind::PermissionDenied)
}

/// Starts on the port kept in the settings; without one, or when it is
/// taken, on the first free one from `from` on.
fn kept_or_free<T>(
    kept: Option<u16>,
    from: u16,
    start: impl Fn(u16) -> std::io::Result<T>,
) -> std::io::Result<T> {
    match kept.map(&start) {
        Some(Err(e)) if is_taken(&e) => first_free(from, start),
        Some(done) => done,
        None => first_free(from, start),
    }
}

pub(crate) struct Peers {
    config: PeerConfig,
    name: String,
    node: Mutex<Option<Node>>,
    /// Held while the node is started or stopped, which takes a while:
    /// `node` is free meanwhile. Taken before every other lock.
    changing: Mutex<()>,
    /// When starting it was last tried.
    tried: Mutex<Option<Instant>>,
    /// Why the node could not be started; empty while it runs or is off.
    problem: Mutex<String>,
    /// The service this belongs to, for answering other machines.
    shared: OnceLock<Weak<Shared>>,
    text: Mutex<Text>,
}

/// Who finds files by their text across machines. Kept while the service
/// runs: after a restart the password or key file is given again. What a
/// machine may see here belongs to its key and ends with its pairing.
#[derive(Default)]
struct Text {
    /// Paired machines that gave this computer's password or key file.
    given_by: HashSet<Key>,
    /// When a machine last gave one that did not open, and how many in a
    /// row did not.
    wrong: HashMap<Key, (Instant, u32)>,
    /// Machines whose password or key file is being checked now: one
    /// check at a time for each, by its number. A check that is no longer
    /// here does not count.
    checking: HashMap<Key, u64>,
    /// The number of the last check.
    checks: u64,
    /// Paired machines, by name, that took what this computer sent them.
    taken_by: HashSet<String>,
}

/// What came of a check.
#[derive(Debug, PartialEq, Eq)]
enum Checked {
    Opens,
    /// It did not open, as often in a row.
    Wrong(u32),
    /// The protection changed or the machine was unpaired meanwhile.
    Over,
}

impl Text {
    /// Begins a check; `None` while another one of the machine runs, or
    /// while it waits after a wrong one.
    fn begin(&mut self, key: &Key) -> Option<u64> {
        let wrong = self.wrong.get(key);
        let waits = wrong.is_some_and(|(at, wrong)| at.elapsed() < wrong_wait(*wrong));
        if waits || self.checking.contains_key(key) {
            return None;
        }
        self.checks += 1;
        self.checking.insert(*key, self.checks);
        Some(self.checks)
    }

    fn end(&mut self, key: &Key, number: u64, opens: bool, paired: bool) -> Checked {
        if self.checking.get(key) != Some(&number) {
            return Checked::Over;
        }
        self.checking.remove(key);
        if !paired {
            return Checked::Over;
        }
        if opens {
            self.wrong.remove(key);
            self.given_by.insert(*key);
            return Checked::Opens;
        }
        self.given_by.remove(key);
        let wrong = self.wrong.get(key).map_or(0, |w| w.1) + 1;
        self.wrong.insert(*key, (Instant::now(), wrong));
        Checked::Wrong(wrong)
    }

    /// The machine is no longer paired.
    fn forget(&mut self, key: &Key) {
        self.given_by.remove(key);
        self.wrong.remove(key);
        self.checking.remove(key);
    }

    /// Every machine gives it again.
    fn forget_all(&mut self) {
        self.given_by.clear();
        self.checking.clear();
    }
}

impl Peers {
    pub fn new(config: PeerConfig) -> Self {
        let name = config.name.clone().unwrap_or_else(|| {
            let user = channel::current_user().ok();
            let account = user.and_then(|user| fs_network::account_name(&user));
            shown_name(&sys::host_name(), &account.unwrap_or_default())
        });
        Self {
            config,
            name,
            node: Mutex::new(None),
            changing: Mutex::default(),
            tried: Mutex::default(),
            problem: Mutex::default(),
            shared: OnceLock::new(),
            text: Mutex::default(),
        }
    }

    fn text(&self) -> MutexGuard<'_, Text> {
        self.text.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the machine's searches find files by their text here.
    pub fn gives_text(&self, key: &Key) -> bool {
        self.text().given_by.contains(key)
    }

    /// A machine's password and key file: whether they open what plugins
    /// keep here. From then on its searches find files by their text.
    fn take_text_key(
        &self,
        shared: &Shared,
        caller: &Caller,
        password: &str,
        key_file: Option<&[u8; 64]>,
    ) -> bool {
        let Some(number) = self.text().begin(&caller.key) else {
            return false;
        };
        // The slow part runs without the lock.
        let opens = crate::images_requests::opens(shared, password, key_file);
        let checked = {
            let mut text = self.text();
            text.end(&caller.key, number, opens, caller.is_paired())
        };
        if let Checked::Wrong(wrong) = checked {
            shared.log.warn(format!(
                "a paired machine's password or key file for text did not open ({wrong} in a row)"
            ));
        }
        checked == Checked::Opens
    }

    /// The protection changed, or what plugins keep was deleted: every
    /// machine gives the password or key file again.
    pub fn forget_text_keys(&self) {
        self.text().forget_all();
    }

    fn forget_machine(&self, machine: &str, key: &Key) {
        let mut text = self.text();
        text.forget(key);
        text.taken_by.remove(machine);
    }

    /// A machine's answer says whether it finds files by their text for
    /// this computer.
    pub fn note_text(&self, machine: &str, text: bool) {
        let mut state = self.text();
        if text {
            state.taken_by.insert(machine.to_owned());
        } else {
            state.taken_by.remove(machine);
        }
    }

    fn node(&self) -> MutexGuard<'_, Option<Node>> {
        self.node.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Called once, when the service's shared state exists: starts the
    /// node when the settings say on.
    pub fn attach(&self, shared: &Arc<Shared>) {
        let _ = self.shared.set(Arc::downgrade(shared));
        if shared.settings().settings.peers_on
            && let Err(e) = self.start(shared)
        {
            shared
                .log
                .error(format!("paired machines not started: {e}"));
        }
    }

    /// The service this belongs to, for a thread that must not keep it.
    pub fn owner(&self) -> Weak<Shared> {
        self.shared.get().cloned().unwrap_or_default()
    }

    fn problem(&self) -> MutexGuard<'_, String> {
        self.problem.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn changing(&self) -> MutexGuard<'_, ()> {
        self.changing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start(&self, shared: &Shared) -> std::io::Result<()> {
        let _changing = self.changing();
        self.start_now(shared)
    }

    /// [`Peers::start`] with `changing` held.
    fn start_now(&self, shared: &Shared) -> std::io::Result<()> {
        let started = self.start_node(shared);
        *self.problem() = match &started {
            Ok(()) => String::new(),
            Err(e) => e.to_string(),
        };
        *self.tried.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
        started
    }

    /// Starts the node again that could not be started, while the setting
    /// says on: every `peers_retry` of the service's timing.
    pub fn try_again(&self, shared: &Shared) {
        let tried = *self.tried.lock().unwrap_or_else(PoisonError::into_inner);
        if tried.is_none_or(|t| t.elapsed() < shared.timing.peers_retry) {
            return;
        }
        let _changing = self.changing();
        let before = self.problem().clone();
        let on = shared.settings().settings.peers_on;
        if !on || before.is_empty() {
            return;
        }
        if let Err(e) = self.start_now(shared)
            && e.to_string() != before
        {
            shared
                .log
                .error(format!("paired machines not started: {e}"));
        }
    }

    fn start_node(&self, shared: &Shared) -> std::io::Result<()> {
        if shared.stopping.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("the service is stopping"));
        }
        if self.node().is_some() {
            return Ok(());
        }
        let (kept, limits) = {
            let s = shared.settings();
            (s.settings.peer_port, Limits::of(&s.settings))
        };
        let weak = self.owner();
        let answer: Answer = Arc::new(move |caller, req| {
            let shared = weak.upgrade()?;
            answer(&shared, caller, req)
        });
        let start = |port| {
            Node::start(net_peer::Config {
                name: self.name.clone(),
                folder: shared.folders.data.clone(),
                bind: self.config.bind,
                port,
                announce: self.config.announce,
                idle: net_peer::IDLE,
                check: Some(net_peer::CHECK),
                most: limits.most,
                answer: answer.clone(),
            })
        };
        let started = match self.config.port {
            Some(port) => start(port)?,
            None => kept_or_free(kept, net_peer::DEFAULT_PORT, start)?,
        };
        let port = started.port();
        *self.node() = Some(started);
        // The limit may have been changed while it started.
        let most = Limits::of(&shared.settings().settings).most;
        self.with_node(|n| n.set_most(most));
        // Kept, so other machines and a firewall find it there again.
        if self.config.port.is_none()
            && kept != Some(port)
            && let Err(e) = shared.settings().change(|s| s.peer_port = Some(port))
        {
            shared
                .log
                .warn(format!("the port for paired machines was not saved: {e}"));
        }
        shared.log.info("paired machines: listening");
        Ok(())
    }

    /// Stops the node, if it runs, and logs what it counted.
    pub fn stop(&self, shared: &Shared) {
        let ended = self.end_node(|| {
            shared.previews.end_all();
            shared.copies.end_all();
        });
        if let Some(c) = ended {
            shared.log.info(format!(
                "paired machines: stopped; connections taken {}, refused {}, failed {}",
                c.taken, c.refused, c.failed
            ));
        }
    }

    /// Ends what uses the node with `users`, then the node: what it counted.
    fn end_node(&self, users: impl FnOnce()) -> Option<net_peer::Counts> {
        let _changing = self.changing();
        // Taken out first: nobody waits for its end.
        let node = self.node().take();
        users();
        self.problem().clear();
        let node = node?;
        let counts = node.counts();
        node.stop();
        Some(counts)
    }

    /// For Settings > Network.
    pub fn status(&self, on: bool, limits: Limits) -> PeersStatus {
        let taken_by = self.text().taken_by.clone();
        let node = self.node();
        let Limits { most, rows } = limits;
        let Some(node) = node.as_ref() else {
            return PeersStatus {
                on,
                most,
                rows,
                problem: self.problem().clone(),
                ..PeersStatus::default()
            };
        };
        let pairing = node.pairing();
        PeersStatus {
            on,
            most,
            rows,
            problem: String::new(),
            name: self.name.clone(),
            code: pairing.code.unwrap_or_default(),
            code_seconds: pairing.seconds_left,
            last_pairing: match pairing.last {
                None => LastPairing::None,
                Some(PairOutcome::NoMatch) => LastPairing::NoMatch,
                Some(PairOutcome::Paired(machine)) => LastPairing::Paired { machine },
                Some(PairOutcome::NameTaken(machine)) => LastPairing::NameTaken { machine },
                Some(PairOutcome::Full(machine)) => LastPairing::Full { machine },
            },
            machines: node
                .machines()
                .into_iter()
                .filter(|m| !m.name.is_empty() && m.name.len() <= MAX_LABEL)
                .take(MAX_MACHINES)
                .map(|m| MachineStatus {
                    paired: m.paired,
                    state: m.state,
                    on: m.on,
                    text: m.paired && taken_by.contains(&m.name),
                    files: m.files,
                    name: m.name,
                })
                .collect(),
        }
    }

    /// Asks the paired machines for the search `q`; `None` when there is
    /// none to ask. The search's filter by kind of source is this
    /// machine's business, so it is not passed on.
    pub fn ask(&self, q: &Query, rows: u32) -> Option<Receiver<Answered>> {
        let req = PeerRequest::Search {
            id: q.id,
            rows,
            text: q.text.clone(),
            filters: q
                .filters
                .iter()
                .filter(|f| !matches!(f, Filter::Source(_)))
                .cloned()
                .collect(),
            shortcuts: q.shortcuts.clone(),
            sort: q.sort,
        };
        self.node().as_ref()?.ask(&req, net_peer::ASK_LIMIT)
    }

    /// The running node, for tests.
    pub fn with_node<T>(&self, f: impl FnOnce(&Node) -> T) -> Option<T> {
        self.node().as_ref().map(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_is_told_while_sharing_is_being_turned_off() {
        let top = std::env::temp_dir().join(format!("cs-peers-off-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&top);
        let (asked, was_asked) = std::sync::mpsc::channel();
        // Answering takes a while, and the node waits for it when it ends.
        let slow: Answer = Arc::new(move |_, _| {
            let _ = asked.send(());
            std::thread::sleep(Duration::from_millis(1500));
            None
        });
        let start = |name: &str| {
            let folder = top.join(name);
            std::fs::create_dir_all(&folder).unwrap();
            Node::start(net_peer::Config {
                name: name.into(),
                folder,
                bind: Ipv4Addr::LOCALHOST.into(),
                port: 0,
                announce: false,
                idle: net_peer::IDLE,
                check: None,
                most: 10,
                answer: slow.clone(),
            })
            .unwrap()
        };
        let (own, other) = (start("own"), start("other"));
        own.add_peer("other", &other.public_key()).unwrap();
        other.add_peer("own", &own.public_key()).unwrap();
        let at = (Ipv4Addr::LOCALHOST, own.port()).into();
        other.add_seen("own", at, &own.public_key());
        let job = other.ask_job("own", &PeerRequest::StopPreview { id: 1 });

        let peers = Peers::new(PeerConfig {
            name: Some("own".into()),
            ..PeerConfig::default()
        });
        *peers.node() = Some(own);
        let limits = Limits { most: 10, rows: 50 };
        assert_eq!(peers.status(true, limits).name, "own");
        std::thread::scope(|s| {
            s.spawn(|| job.unwrap().run(Duration::from_secs(5)));
            was_asked.recv_timeout(Duration::from_secs(5)).unwrap();
            let off = s.spawn(|| peers.end_node(|| ()));
            std::thread::sleep(Duration::from_millis(200));
            assert!(!off.is_finished(), "it ends at once: nothing is tested");
            assert_eq!(peers.status(true, limits).name, "");
            assert!(!off.is_finished(), "the status waited for the end");
            assert!(off.join().unwrap().is_some());
        });
        other.stop();
        let _ = std::fs::remove_dir_all(&top);
    }

    #[test]
    fn two_accounts_of_a_computer_have_two_names() {
        assert_eq!(shown_name("desk", "user-a"), "desk (user-a)");
        assert_eq!(shown_name("DESK", r"DESK\user-b"), "DESK (user-b)");
        assert_eq!(shown_name("desk", ""), "desk");
        assert_eq!(shown_name("", "\u{7}"), "CenterSearch");
        assert!(shown_name(&"é".repeat(200), "a").len() <= MAX_LABEL);
    }

    #[test]
    fn the_limits_stay_within_their_ranges_whatever_the_file_says() {
        let of = |peers_max, peer_rows| {
            let l = Limits::of(&Settings {
                peers_max,
                peer_rows,
                ..Settings::default()
            });
            (l.most, l.rows)
        };
        assert_eq!(of(None, None), (10, 50));
        assert_eq!(of(Some(3), Some(20)), (3, 20));
        assert_eq!(of(Some(0), Some(0)), (1, 10));
        assert_eq!(of(Some(900), Some(90_000)), (32, 1000));
    }

    #[test]
    fn a_port_another_account_has_is_passed_over() {
        let listen = |port| std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port));
        let taken = listen(0).unwrap();
        let from = taken.local_addr().unwrap().port().min(u16::MAX - PORTS);
        let taken = listen(from).unwrap_or(taken);
        let next = first_free(from, listen).unwrap();
        assert!(next.local_addr().unwrap().port() > from);
        drop(taken);
        let broken = |_| Err::<(), _>(std::io::Error::from(ErrorKind::NotFound));
        assert_eq!(
            first_free(1, broken).unwrap_err().kind(),
            ErrorKind::NotFound
        );
    }

    #[test]
    fn a_kept_port_that_is_taken_gives_way_to_a_free_one() {
        // Port 7 is another account's, 10 is the first free one from 8 on.
        let start = |port| match port {
            7..=9 => Err(std::io::Error::from(ErrorKind::AddrInUse)),
            5 => Err(ErrorKind::NotFound.into()),
            _ => Ok(port),
        };
        assert_eq!(kept_or_free(Some(20), 8, start).unwrap(), 20);
        assert_eq!(kept_or_free(None, 8, start).unwrap(), 10);
        assert_eq!(kept_or_free(Some(7), 8, start).unwrap(), 10);
        assert_eq!(
            kept_or_free(Some(5), 8, start).unwrap_err().kind(),
            ErrorKind::NotFound
        );
    }

    #[test]
    fn each_further_wrong_password_makes_a_machine_wait_twice_as_long() {
        assert_eq!(wrong_wait(1), Duration::from_secs(1));
        assert_eq!(wrong_wait(2), Duration::from_secs(2));
        assert_eq!(wrong_wait(5), Duration::from_secs(16));
        assert_eq!(wrong_wait(7), WRONG_WAIT_MAX);
        assert_eq!(wrong_wait(u32::MAX), WRONG_WAIT_MAX);
    }

    #[test]
    fn a_password_counts_for_the_key_and_ends_with_the_pairing() {
        let (one, two) = ([1; 32], [2; 32]);
        let mut text = Text::default();
        let check = text.begin(&one).unwrap();
        assert_eq!(text.begin(&one), None, "one check at a time");
        assert_eq!(text.end(&one, check, true, true), Checked::Opens);
        assert!(text.given_by.contains(&one) && !text.given_by.contains(&two));
        text.forget(&one);
        assert!(text.given_by.is_empty());

        // Unpaired while it is checked, and paired and checked again.
        let before = text.begin(&one).unwrap();
        text.forget(&one);
        let after = text.begin(&one).unwrap();
        assert_eq!(text.end(&one, before, true, true), Checked::Over);
        assert!(text.given_by.is_empty());
        assert_eq!(text.end(&one, after, true, false), Checked::Over);
        assert!(text.given_by.is_empty());

        // The protection changed meanwhile.
        let check = text.begin(&two).unwrap();
        text.forget_all();
        assert_eq!(text.end(&two, check, true, true), Checked::Over);
        let check = text.begin(&two).unwrap();
        assert_eq!(text.end(&two, check, false, true), Checked::Wrong(1));
        assert_eq!(text.begin(&two), None, "it waits");
    }
}
