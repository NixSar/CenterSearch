//! Network sources: which can be reached now, and opening one before it is
//! added.
//!
//! A network source counts as there while its folder can be listed as its
//! owner (on Windows only while the owner is signed in). Then it is handed
//! to the drives code like a drive that arrived, so the scan, the change
//! following, the restarts and the offline handling are the same as for
//! drives. One not reached is tried again every `Timing::network_retry`;
//! one reached is checked as often, and soon after its indexer stopped,
//! and counts as gone after two failed checks in a row.
//!
//! Each check runs on a thread of its own and is given [`CHECK_LIMIT`]: a
//! server that does not answer (an NFS hard mount waits for ever) holds up
//! neither the other sources nor the service's stop. A source whose check
//! is still running gets no second one.
//!
//! A folder is opened before it is added, by a request of the window's
//! ([`Opening`]). A refused username or password is not tried again by
//! itself where this service signs in (Linux): accounts lock after several
//! wrong ones.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use core_protocol::message::{ServiceReply, ShareSignIn, TrayRequest};
use fs_generic::{DriveId, DriveInfo};
use fs_network::{Folder, Problem, SignIn};
use index_store::VolumeId;
use zeroize::Zeroizing;

use crate::Shared;
use crate::drives::{self, reconcile};
use crate::keystore::{self, KeyStore};
use crate::settings::Source;

/// How long opening a folder may take before it counts as not reached.
const CHECK_LIMIT: Duration = Duration::from_secs(15);

/// After a reached source's indexer stopped, checked again no sooner than
/// this (the restarts can keep it stopped for minutes).
const STOPPED_CHECK: Duration = Duration::from_secs(5);

/// Failed checks in a row before a reached source counts as gone.
const MISSES: u32 = 2;

/// How long the service's stop waits for shares being connected.
const STOP_WAIT: Duration = Duration::from_secs(3);

/// Whether another username or password may open the folder: not one the
/// system connected (Linux).
fn asks_sign_in(p: Problem, share: &str) -> bool {
    p.sign_in_may_help() && (cfg!(windows) || !share.is_empty())
}

/// Opens network folders. A test has its own.
pub trait Network: Send + Sync {
    /// See [`fs_network::open`]. Can wait long.
    fn open(
        &self,
        folder: &Folder,
        owner: &str,
        sign_in: Option<&SignIn>,
        again: bool,
        given_up: &AtomicBool,
    ) -> Result<bool, Problem>;

    /// See [`fs_network::close_others`].
    fn close_others(&self, keep: &[String]);
}

/// The system's network.
pub struct SystemNetwork;

impl Network for SystemNetwork {
    fn open(
        &self,
        folder: &Folder,
        owner: &str,
        sign_in: Option<&SignIn>,
        again: bool,
        given_up: &AtomicBool,
    ) -> Result<bool, Problem> {
        fs_network::open(folder, owner, sign_in, again, given_up)
    }

    fn close_others(&self, keep: &[String]) {
        fs_network::close_others(keep);
    }
}

/// What is known about the network sources. Its lock is taken after all
/// others and held for a moment only.
pub(crate) struct Net {
    network: Arc<dyn Network>,
    known: Mutex<Known>,
    keys: KeyStore,
    /// The key store seals here, so a password can be kept.
    keeps: AtomicBool,
    /// Threads that may be connecting a share.
    connecting: Arc<AtomicUsize>,
}

#[derive(Default)]
struct Known {
    /// The accounts in use, by source.
    sign_ins: HashMap<VolumeId, SignIn>,
    /// Why a source was not reached at its last check.
    problems: HashMap<VolumeId, Problem>,
    /// Signed in to again: checked at once.
    check_now: HashSet<VolumeId>,
    /// Where folders not added yet are being opened.
    opening: Vec<String>,
}

impl Net {
    pub fn new(network: Arc<dyn Network>, keys: KeyStore) -> Self {
        Self {
            keys,
            network,
            known: Mutex::default(),
            keeps: AtomicBool::new(false),
            connecting: Arc::default(),
        }
    }

    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The sources that another username or password may open.
    pub fn wants_sign_in(&self) -> HashSet<VolumeId> {
        let known = self.known();
        let wants = known.problems.iter().filter(|(_, p)| p.sign_in_may_help());
        wants.map(|(v, _)| *v).collect()
    }

    pub fn keeps(&self) -> bool {
        self.keeps.load(Ordering::Relaxed)
    }

    /// Ends every connection this service made, at its stop: one being made
    /// is waited for a moment, so it does not stay behind.
    pub fn close_all(&self) {
        let start = Instant::now();
        while self.connecting.load(Ordering::SeqCst) > 0 && start.elapsed() < STOP_WAIT {
            thread::sleep(Duration::from_millis(20));
        }
        self.network.close_others(&[]);
    }
}

fn folder_of(s: &Source) -> Folder {
    Folder {
        path: s.place.clone(),
        share: s.share.clone(),
    }
}

/// The password as the settings keep it, sealed; `None` where the key store
/// does not seal.
fn sealed(keys: &KeyStore, password: &str) -> Option<String> {
    let sealed = keys.seal(password.as_bytes()).ok()?;
    keystore::is_sealed(&sealed).then(|| keystore::hex(&sealed))
}

/// The account the settings keep for this source, if there is one and the
/// key store opens it.
fn remembered(keys: &KeyStore, s: &Source) -> Option<SignIn> {
    if s.user.is_empty() || s.password.is_empty() {
        return None;
    }
    let password = keys.unseal(&keystore::unhex(&s.password)?).ok()?;
    Some(SignIn {
        user: s.user.clone(),
        password: Zeroizing::new(std::str::from_utf8(&password).ok()?.to_owned()),
    })
}

/// A network folder being opened for a window, to be added or because of a
/// new sign-in.
pub(crate) struct Opening {
    answer: Receiver<ServiceReply>,
    /// Set once the window is gone or the time is up: nothing is connected
    /// or added any more.
    left: Arc<AtomicBool>,
}

impl Drop for Opening {
    fn drop(&mut self) {
        self.left.store(true, Ordering::SeqCst);
    }
}

impl Opening {
    pub fn start(
        shared: &Arc<Shared>,
        asked: TrayRequest,
        user: &str,
        threads: &mut Vec<thread::JoinHandle<()>>,
    ) -> Self {
        let (tx, answer) = mpsc::channel();
        let left = Arc::new(AtomicBool::new(false));
        let job = Job {
            shared: shared.clone(),
            user: user.to_owned(),
            left: left.clone(),
        };
        threads.retain(|t| !t.is_finished());
        let started = thread::Builder::new()
            .name("open network folder".into())
            .spawn(move || {
                let _ = tx.send(job.answer(asked));
            });
        threads.extend(started);
        Self { answer, left }
    }

    /// The answers that are there; what was answered is dropped.
    pub fn poll(all: &mut Vec<Self>) -> Vec<ServiceReply> {
        let mut replies = Vec::new();
        all.retain(|o| match o.answer.try_recv() {
            Ok(reply) => {
                replies.push(reply);
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => false,
        });
        replies
    }
}

struct Job {
    shared: Arc<Shared>,
    user: String,
    left: Arc<AtomicBool>,
}

/// Why a folder was not added or opened.
enum Refused {
    Open(Problem),
    /// It wants a username and password, or others.
    SignIn(Problem),
    Message(String),
}

impl From<String> for Refused {
    fn from(message: String) -> Self {
        Self::Message(message)
    }
}

impl Job {
    fn answer(&self, asked: TrayRequest) -> ServiceReply {
        let (id, given, done) = match asked {
            TrayRequest::AddNetworkFolder { id, path, sign_in } => {
                let done = self.add(&path, sign_in.as_ref());
                (id, sign_in.is_some(), done)
            }
            TrayRequest::SignInToNetworkFolder {
                id,
                volume,
                sign_in,
            } => {
                let done = self.sign_in(VolumeId(volume), sign_in.as_ref());
                (id, sign_in.is_some(), done)
            }
            _ => unreachable!("only these two open folders"),
        };
        match done {
            Ok(()) => ServiceReply::Done { id },
            Err(Refused::Message(message)) => ServiceReply::Refused { id, message },
            Err(Refused::SignIn(p)) => ServiceReply::SignInNeeded {
                id,
                message: if given || p == Problem::Denied {
                    p.text()
                } else {
                    String::new()
                },
            },
            Err(Refused::Open(p)) => ServiceReply::Refused {
                id,
                message: p.text(),
            },
        }
    }

    fn add(&self, path: &str, given: Option<&ShareSignIn>) -> Result<(), Refused> {
        let shared = &self.shared;
        let folder = fs_network::folder_at(path, &fs_network::system_mounts())?;
        {
            let settings = shared.settings();
            drives::may_add_network(&settings, &folder, &self.user)?;
            // Two windows may not open the same folder at once, or one inside
            // the other: the later one would end the other's connection.
            let mut known = shared.net.known();
            let key = fs_network::key_of(&folder.path);
            let meets = |p: &String| fs_network::overlap(&key, &fs_network::key_of(p)).is_some();
            if known.opening.iter().any(meets) {
                return Err(Refused::Message(
                    "That folder is already being added.".into(),
                ));
            }
            known.opening.push(folder.path.clone());
        }
        // A connection left by a source removed a moment ago is not used: it
        // may be another account's.
        let done = self
            .opened(&folder, &self.user, given, true)
            .and_then(|used| {
                let kept = to_keep(&shared.net.keys, &folder, given);
                let v = drives::add_network_folder(shared, &folder, &self.user, kept)?;
                if let Some(used) = used {
                    shared.net.known().sign_ins.insert(v, used);
                }
                Ok(())
            });
        shared.net.known().opening.retain(|p| *p != folder.path);
        done
    }

    fn sign_in(&self, v: VolumeId, given: Option<&ShareSignIn>) -> Result<(), Refused> {
        let shared = &self.shared;
        let source = shared
            .settings()
            .settings
            .sources
            .iter()
            .find(|s| s.volume == v.0 && s.is_network())
            .cloned()
            .ok_or_else(|| Refused::Message(drives::UNKNOWN.into()))?;
        if !source.owner.eq_ignore_ascii_case(&self.user) {
            return Err(Refused::Message(format!(
                "Only {} can sign in to that folder, because that account added it.",
                shared.owner_name(&source.owner)
            )));
        }
        let folder = folder_of(&source);
        let mut saved = Ok(());
        if let Some(used) = self.opened(&folder, &source.owner, given, given.is_some())? {
            let kept = to_keep(&shared.net.keys, &folder, given);
            let mut s = shared.settings();
            let at = s.settings.sources.iter().position(|x| x.volume == v.0);
            if let Some(at) = at {
                let src = &mut s.settings.sources[at];
                let before = (src.user.clone(), src.password.clone());
                (src.user, src.password) = kept;
                saved = drives::save(shared, &s);
                if saved.is_err() {
                    let src = &mut s.settings.sources[at];
                    (src.user, src.password) = before;
                }
            }
            drop(s);
            shared.net.known().sign_ins.insert(v, used);
        }
        shared.net.known().check_now.insert(v);
        Ok(saved?)
    }

    /// Opens the folder, waiting no longer than [`CHECK_LIMIT`]; the account
    /// it was opened with.
    fn opened(
        &self,
        folder: &Folder,
        owner: &str,
        given: Option<&ShareSignIn>,
        again: bool,
    ) -> Result<Option<SignIn>, Refused> {
        let sign_in = given.filter(|_| !folder.share.is_empty()).map(|g| SignIn {
            user: g.user.trim().to_owned(),
            password: Zeroizing::new(g.password.0.clone()),
        });
        let answer = start_check(
            &self.shared.net,
            folder.clone(),
            owner.to_owned(),
            sign_in.clone(),
            again,
            self.left.clone(),
        )
        .ok_or(Refused::Open(Problem::NoAnswer))?;
        let started = Instant::now();
        loop {
            if self.left.load(Ordering::SeqCst) || self.shared.stopping.load(Ordering::SeqCst) {
                self.left.store(true, Ordering::SeqCst);
                return Err(Refused::Open(Problem::NoAnswer));
            }
            match answer.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(_)) => return Ok(sign_in),
                Ok(Err(p)) if asks_sign_in(p, &folder.share) => return Err(Refused::SignIn(p)),
                Ok(Err(p)) => return Err(Refused::Open(p)),
                Err(RecvTimeoutError::Timeout) if started.elapsed() < CHECK_LIMIT => {}
                Err(_) => {
                    // Its thread connects nothing any more.
                    self.left.store(true, Ordering::SeqCst);
                    return Err(Refused::Open(Problem::NoAnswer));
                }
            }
        }
    }
}

/// The username and the sealed password for the settings; empty when they
/// are not to be kept.
fn to_keep(keys: &KeyStore, folder: &Folder, given: Option<&ShareSignIn>) -> (String, String) {
    given
        .filter(|g| g.remember && !folder.share.is_empty())
        .and_then(|g| Some((g.user.trim().to_owned(), sealed(keys, &g.password.0)?)))
        .unwrap_or_default()
}

/// A network source as the drives code sees it while it can be reached.
pub(crate) fn drive_info(key: &str, place: &str) -> DriveInfo {
    DriveInfo {
        root: PathBuf::from(place),
        id: DriveId {
            serial: fs_network::serial_of(key),
            size: 0,
        },
        file_system: fs_network::file_system(place),
        removable: false,
    }
}

/// A check running on its own thread.
struct Check {
    answer: Receiver<Result<bool, Problem>>,
    started: Instant,
    /// How often it counted as not reached; then its answer is not waited
    /// for.
    missed: u32,
}

/// Whether a check without an answer after `waited` counts as another miss,
/// having counted `missed` times: after [`CHECK_LIMIT`], then every `retry`.
fn misses_again(waited: Duration, missed: u32, retry: Duration) -> bool {
    waited >= CHECK_LIMIT.saturating_add(retry.saturating_mul(missed))
}

#[derive(Default)]
struct Watch {
    looked: Option<Instant>,
    misses: u32,
    check: Option<Check>,
}

/// Opens the folder on a thread of its own; its answer comes in here.
fn start_check(
    net: &Net,
    folder: Folder,
    owner: String,
    sign_in: Option<SignIn>,
    again: bool,
    given_up: Arc<AtomicBool>,
) -> Option<Receiver<Result<bool, Problem>>> {
    let (tx, answer) = mpsc::channel();
    let network = net.network.clone();
    let connecting = (!folder.share.is_empty()).then(|| Connecting::new(&net.connecting));
    thread::Builder::new()
        .name("network check".into())
        .spawn(move || {
            let done = network.open(&folder, &owner, sign_in.as_ref(), again, &given_up);
            drop(connecting);
            let _ = tx.send(done);
        })
        .ok()?;
    Some(answer)
}

/// Counts a thread that may be connecting a share, until dropped.
struct Connecting(Arc<AtomicUsize>);

impl Connecting {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count.clone())
    }
}

impl Drop for Connecting {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The network thread: runs until the service stops.
pub(crate) fn run(shared: Arc<Shared>) {
    let net = &shared.net;
    if cfg!(target_os = "linux") {
        net.keeps.store(
            sealed(&net.keys, "centersearch").is_some(),
            Ordering::Relaxed,
        );
    }
    let retry = shared.timing.network_retry;
    let mut watches: HashMap<VolumeId, Watch> = HashMap::new();
    let mut tidied: Option<Instant> = None;
    while !shared.stopping.load(Ordering::SeqCst) {
        if tidied.is_none_or(|t| t.elapsed() >= retry) {
            tidied = Some(Instant::now());
            tidy(&shared);
        }
        shared.peers.try_again(&shared);
        let sources: Vec<Source> = shared
            .settings()
            .settings
            .sources
            .iter()
            .filter(|s| s.is_network())
            .cloned()
            .collect();
        let is_source = |v: &VolumeId| sources.iter().any(|s| s.volume == v.0);
        watches.retain(|v, _| is_source(v));
        let mut changed = false;
        for source in &sources {
            let v = VolumeId(source.volume);
            let w = watches.entry(v).or_default();
            let (there, stopped) = {
                let d = shared.drives();
                (
                    d.network.contains_key(&v),
                    d.present.get(&v).is_some_and(|p| p.indexer.is_none()),
                )
            };
            let answer = match &mut w.check {
                Some(c) => match c.answer.try_recv() {
                    Err(TryRecvError::Empty)
                        if misses_again(c.started.elapsed(), c.missed, retry) =>
                    {
                        c.missed += 1;
                        Err(Problem::NoAnswer)
                    }
                    Err(TryRecvError::Empty) => continue,
                    answered => {
                        let late = c.missed > 0;
                        w.check = None;
                        let answer = answered.unwrap_or(Err(Problem::NoAnswer));
                        // A refused sign-in counts however late it comes: it
                        // is not to be tried again.
                        if late && !answer.is_err_and(|p| asks_sign_in(p, &source.share)) {
                            continue;
                        }
                        answer
                    }
                },
                None => {
                    if is_due(&shared, source, w, there, stopped) {
                        w.looked = Some(Instant::now());
                        w.check = check(&shared, source);
                    }
                    continue;
                }
            };
            let reached = answer.is_ok();
            match answer {
                Ok(_) => net.known().problems.remove(&v),
                Err(p) => net.known().problems.insert(v, p),
            };
            w.misses = if reached { 0 } else { w.misses + 1 };
            let refused = !source.share.is_empty() && answer.is_err_and(Problem::sign_in_may_help);
            let gone = !reached && (!there || refused || w.misses >= MISSES);
            // Connected anew under a running indexer: a scan may have missed
            // folders in between.
            if there && answer == Ok(true) {
                drives::rescan(&shared, v);
            }
            let mut d = shared.drives();
            // Removed meanwhile: left alone.
            let exists = || {
                shared
                    .settings()
                    .settings
                    .sources
                    .iter()
                    .any(|s| s.volume == v.0)
            };
            if reached && !there && exists() {
                d.network
                    .insert(v, drive_info(&source.drive, &source.place));
                shared
                    .log
                    .info(format!("{}: network folder reached", source.place));
                changed = true;
            } else if gone && there && exists() {
                d.network.remove(&v);
                shared
                    .log
                    .info(format!("{}: network folder not reached", source.place));
                changed = true;
            }
        }
        if changed {
            reconcile(&shared);
        }
        let round = Instant::now();
        while round.elapsed() < Duration::from_millis(200).min(retry)
            && !shared.stopping.load(Ordering::SeqCst)
        {
            thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Whether the source is checked now. `there`: it was reached at the last
/// check; `stopped`: its indexer stopped.
fn is_due(shared: &Shared, source: &Source, w: &Watch, there: bool, stopped: bool) -> bool {
    let v = VolumeId(source.volume);
    let retry = shared.timing.network_retry;
    let mut known = shared.net.known();
    if known.check_now.remove(&v) {
        return true;
    }
    let refused = known.problems.get(&v).is_some_and(|p| p.sign_in_may_help());
    if refused && !there && !source.share.is_empty() {
        return false;
    }
    let since = w.looked.map(|t| t.elapsed());
    since.is_none_or(|t| t >= retry || (there && stopped && t >= STOPPED_CHECK.min(retry)))
}

/// Starts a check of the source, with the account in use or remembered.
fn check(shared: &Shared, source: &Source) -> Option<Check> {
    let v = VolumeId(source.volume);
    let mut sign_in = shared.net.known().sign_ins.get(&v).cloned();
    if sign_in.is_none()
        && let Some(kept) = remembered(&shared.net.keys, source)
    {
        shared.net.known().sign_ins.insert(v, kept.clone());
        sign_in = Some(kept);
    }
    let answer = start_check(
        &shared.net,
        folder_of(source),
        source.owner.clone(),
        sign_in,
        false,
        shared.stopping.clone(),
    )?;
    Some(Check {
        answer,
        started: Instant::now(),
        missed: 0,
    })
}

/// Ends the connections no source uses, and forgets what was known about
/// sources that are gone.
fn tidy(shared: &Shared) {
    let keep = {
        let settings = shared.settings();
        // Both looked at together: a folder being added is in one of them.
        let mut keep = shared.net.known().opening.clone();
        let sources = settings.settings.sources.iter();
        let shares = sources.filter(|s| !s.share.is_empty());
        keep.extend(shares.map(|s| s.place.clone()));
        keep
    };
    shared.net.network.close_others(&keep);
    let settings = shared.settings();
    let sources = settings.settings.sources.iter();
    let volumes: HashSet<VolumeId> = sources.map(|s| VolumeId(s.volume)).collect();
    let mut known = shared.net.known();
    known.sign_ins.retain(|v, _| volumes.contains(v));
    known.problems.retain(|v, _| volumes.contains(v));
    known.check_now.retain(|v| volumes.contains(v));
}

/// The network sources reached at the last look, by volume.
pub(crate) type Reached = BTreeMap<VolumeId, DriveInfo>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_that_hangs_counts_as_missed_every_time() {
        let retry = Duration::from_secs(60);
        let after = |secs, missed| misses_again(Duration::from_secs(secs), missed, retry);
        assert!(!after(14, 0));
        assert!(after(15, 0));
        assert!(!after(74, 1));
        assert!(after(75, 1));
        assert!(!after(134, 2) && after(135, 2));
    }
}
